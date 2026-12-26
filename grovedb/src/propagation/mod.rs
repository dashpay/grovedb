//! Stop points and finalize: what a write and a finalize of grove version 6
//! do above the subtree a write changed.
//!
//! On grove versions 1 to 5 a write carries every subtree it changed into
//! the element that hosts it, up to the root of the grove, before it
//! returns. From grove version 6 a write stops at its stop points
//! (`PropagationCostModel::stop_point`) and leaves the hosts above them
//! behind, and [`GroveDb::finalize`] carries every stopped subtree up to
//! the root once. `docs/lignindb/stop-points.md` says what each does, and
//! `docs/lignindb/cost-model.md`, section 16, what each is charged.
//!
//! # What a transaction keeps between a write and a finalize
//!
//! Two kinds of record, and nothing in memory:
//!
//! - **The boundary of a subtree**, under [`record::BOUNDARY_KEY`] in the
//!   subtree's own meta column: where a write of the subtree stops, and
//!   what its host is to name. A write that stops at a subtree puts it
//!   there with what it left: the key of the root, its hash and its
//!   aggregate, for an indexed tree the roots of its secondaries, and for
//!   a tree that keeps its data flat its counts. While a host is behind,
//!   the subtree is opened by this record and not by its host.
//! - **The marks**, in the meta column of the root subtree: one for each
//!   subtree that has a boundary, under a key that names its path
//!   ([`record::mark_key`]).
//!
//! Both are records of the transaction. A rollback to a savepoint, of a
//! write scope or of the transaction takes them back with the writes that
//! made them. A finalize removes every one, and a root hash, a proof and a
//! commit are refused while a mark stands, so no committed state holds
//! either.
//!
//! They are read and removed through immediate handles and put with a
//! prepaid cost, which the storage rules charge nothing (`cost-model.md`
//! R2, M1 and W4), and whatever else such a call would be charged is taken
//! off by the rules that say a mark and the lookup of a subtree's entry
//! are free (SP2, SP3, SP6).

mod carry;
mod finalize;
pub(crate) mod in_flight;
#[cfg(test)]
pub(crate) mod observed;
pub(crate) mod operations;
pub(crate) mod record;
#[cfg(test)]
pub(crate) mod seam;
#[cfg(all(test, feature = "full", grovedb_test_engine))]
mod sequence_tests;
#[cfg(all(test, feature = "full", grovedb_test_engine))]
mod tests;

use std::sync::atomic::{AtomicBool, Ordering};

use grovedb_costs::{
    cost_return_on_error, cost_return_on_error_no_add,
    storage_cost::key_value_cost::KeyValueStorageCost, CostResult, CostsExt, OperationCost,
};
use grovedb_element::indexed::IndexAxis;
use grovedb_merk::{
    cost_model::{propagation_cost_model, Carrier, PropagationCostModel},
    element::{
        costs::ElementCostExtensions, get::ElementFetchFromStorageExtensions,
        tree_type::ElementTreeTypeExtensions,
    },
    store::NodeStore,
    tree_type::TreeType,
    CryptoHash, Merk,
};
use grovedb_path::SubtreePath;
use grovedb_storage::{FlatStore, RawIterator};
use grovedb_version::version::GroveVersion;

#[cfg(test)]
pub(crate) use self::finalize::left_of_host;
#[cfg(feature = "lignin_storage")]
pub(crate) use self::in_flight::runs_at as callback_runs_at;
use self::record::{mark_key, marked_path, BOUNDARY_KEY};
pub(crate) use self::{
    finalize::finalize,
    in_flight::{inside, runs_on as callback_runs_on, CallsBack},
    record::{Boundary, Left, LeftAxis},
};
use crate::{engine::SubtreeHandle, Element, Engine, Error, GroveDb, Transaction, TransactionArg};

/// The path of a subtree, owned.
pub(crate) type Path = Vec<Vec<u8>>;

/// What is refused from inside a callback, and why.
pub(crate) const INSIDE_A_CALLBACK: &str =
    "from inside a callback of a call on a transaction, the \
                                            transaction is not written, finalized or rolled \
                                            back, and no write scope is opened on it: the call \
                                            holds changes that are not applied";

/// The refusal of a write, a finalize or a rollback from inside a callback.
pub(crate) fn inside_a_callback() -> Error {
    Error::NotSupported(INSIDE_A_CALLBACK.to_owned())
}

fn segments(path: &[Vec<u8>]) -> Vec<&[u8]> {
    path.iter().map(Vec::as_slice).collect()
}

/// The rules of `grove_version` for what a write carries.
pub(crate) fn rules(grove_version: &GroveVersion) -> Result<PropagationCostModel, Error> {
    propagation_cost_model(grove_version).map_err(Error::MerkError)
}

/// What [`Error::NotFinalized`] names for a write of a grove version whose
/// writes carry to the root, asked of a transaction in which a mark stands.
pub(crate) const A_WRITE_THAT_CARRIES_TO_THE_ROOT: &str =
    "a write of a grove version whose writes carry to the root";

/// Whether a write of `grove_version` stops at a stop point and leaves the
/// carry above it to a finalize.
pub(crate) fn writes_stop(grove_version: &GroveVersion) -> Result<bool, Error> {
    Ok(rules(grove_version)?.carrier() == Carrier::Finalize)
}

/// Whether a mark was put in this process: a write stopped, or a boundary
/// was given. It is never taken back. A mark is of a transaction, which is
/// of one process, so while this says no there is no transaction with a
/// mark, and a write of a grove version whose writes carry to the root
/// reads nothing to learn that ([`GroveDb::refuse_a_write`]), and neither
/// does a commit ([`GroveDb::refuse_a_commit`]).
static A_MARK_WAS_PUT: AtomicBool = AtomicBool::new(false);

/// Whether a mark was ever put in this process ([`A_MARK_WAS_PUT`]).
pub(crate) fn a_mark_was_put() -> bool {
    #[cfg(test)]
    if seam::before_any_mark() {
        return false;
    }
    A_MARK_WAS_PUT.load(Ordering::SeqCst)
}

/// Whether `path` has a segment that is longer than a key can be. No
/// subtree is at or under such a path, so it has no boundary and no mark,
/// and whoever opens it refuses it as it did before there were either.
fn names_no_subtree(path: &[Vec<u8>]) -> bool {
    path.iter()
        .any(|segment| segment.len() > crate::util::MAX_KEY_LENGTH)
}

/// The boundary of the subtree at `path` as `transaction` holds it. The
/// root Merk has none.
pub(crate) fn boundary_at<E: Engine>(
    db: &E,
    path: &[Vec<u8>],
    transaction: &Transaction<'_, E>,
) -> Result<Option<Boundary>, Error> {
    // A path with a segment that is longer than a key names no subtree.
    if path.is_empty() || names_no_subtree(path) {
        return Ok(None);
    }
    let refs = segments(path);
    // The lookup of a subtree's own entry is charged nothing (SP2).
    let handle = db
        .immediate_subtree(SubtreePath::from(refs.as_slice()), transaction)
        .unwrap();
    let record = handle.meta().get(BOUNDARY_KEY).unwrap()?;
    record.as_deref().map(Boundary::decode).transpose()
}

/// The counts of the tree that keeps its data flat at `path`, where its
/// host is behind or is not to be read: those its boundary names, which a
/// write that stopped at the tree left or which were given before a
/// write. `None` for a tree with no boundary, whose counts are those of
/// its element.
pub(crate) fn counts_left<E: Engine>(
    db: &E,
    path: &[Vec<u8>],
    transaction: &Transaction<'_, E>,
    grove_version: &GroveVersion,
) -> Result<Option<crate::batch::NonMerkTreeMeta>, Error> {
    if !writes_stop(grove_version)? {
        return Ok(None);
    }
    Ok(boundary_at(db, path, transaction)?
        .and_then(|boundary| boundary.left)
        .and_then(|left| left.counts))
}

/// What the Merk above commits to of the element under `key`, in the
/// subtree of `storage`: the value hash of its node, which is of the
/// element as it is stored and of the root it names. `None` where no
/// element is under the key. An error of the read is the read's.
pub(crate) fn host_commitment<'db, S: NodeStore<'db>>(
    storage: &S,
    key: &[u8],
    grove_version: &GroveVersion,
) -> Result<Option<CryptoHash>, Error> {
    let node = storage
        .get_node(
            key,
            Some(&Element::value_defined_cost_for_serialized_value),
            grove_version,
        )
        .unwrap()
        .map_err(Error::MerkError)?;
    Ok(node.map(|node| *node.value_hash()))
}

/// [`host_commitment`] of the element that hosts the subtree at `path`,
/// as `transaction` holds it.
fn commitment_of_host<E: Engine>(
    db: &E,
    path: &[Vec<u8>],
    transaction: &Transaction<'_, E>,
    grove_version: &GroveVersion,
) -> Result<CryptoHash, Error> {
    let (key, parent) = path
        .split_last()
        .ok_or(Error::CorruptedCodeExecution("the root Merk has no host"))?;
    let refs = segments(parent);
    let storage = db
        .subtree(SubtreePath::from(refs.as_slice()), None, transaction)
        .unwrap();
    host_commitment(&storage, key, grove_version)?.ok_or_else(|| {
        Error::PathParentLayerNotFound(
            "no element hosts a subtree that a write stops at".to_owned(),
        )
    })
}

/// Whether a tree is under the key that hosts the subtree at `path`, as
/// `transaction` holds it. An element that is no tree hosts no subtree, as
/// no element does. The root Merk has no host and is always there. An
/// error of the read is the read's.
pub(crate) fn is_hosted<E: Engine>(
    db: &E,
    path: &[Vec<u8>],
    transaction: &Transaction<'_, E>,
    grove_version: &GroveVersion,
) -> Result<bool, Error> {
    let Some((key, parent)) = path.split_last() else {
        return Ok(true);
    };
    let refs = segments(parent);
    let storage = db
        .subtree(SubtreePath::from(refs.as_slice()), None, transaction)
        .unwrap();
    let node = storage
        .get_node(
            key,
            Some(&Element::value_defined_cost_for_serialized_value),
            grove_version,
        )
        .unwrap()
        .map_err(Error::MerkError)?;
    let Some(node) = node else {
        return Ok(false);
    };
    let host = Element::deserialize(node.value_as_slice(), grove_version)?;
    Ok(host.tree_type().is_some())
}

/// The tree type of the subtree at `path`, from the element that hosts it.
/// A host that is behind names the tree type it had: no write changes the
/// tree type of a subtree and keeps the subtree.
fn hosted_tree_type<E: Engine>(
    db: &E,
    path: &[Vec<u8>],
    transaction: &Transaction<'_, E>,
    grove_version: &GroveVersion,
) -> Result<TreeType, Error> {
    let Some((key, parent)) = path.split_last() else {
        return Ok(TreeType::NormalTree);
    };
    let refs = segments(parent);
    let storage = db
        .subtree(SubtreePath::from(refs.as_slice()), None, transaction)
        .unwrap();
    let host = Element::get_from_storage(&storage, key, grove_version)
        .unwrap()
        .map_err(|error| {
            Error::PathParentLayerNotFound(format!(
                "the element that hosts a subtree on the path of a write: {error}"
            ))
        })?;
    host.tree_type().ok_or_else(|| {
        Error::CorruptedPath("a subtree on the path of a write is hosted by no tree".to_owned())
    })
}

/// SP5: the number of segments of the path of the subtree that a write of
/// the subtree at `path` stops at.
///
/// A subtree that was given its boundary, or that a write stopped at, has
/// it in its own record. For any other it is worked out from the tree type
/// of every subtree on the path, each read from its host. That reads
/// above the stop point, charged to nobody: a caller that must not read
/// there gives the boundary before it writes ([`GroveDb::give_boundary`]).
pub(crate) fn stop_depth<E: Engine>(
    db: &E,
    path: &[Vec<u8>],
    transaction: &Transaction<'_, E>,
    grove_version: &GroveVersion,
) -> Result<usize, Error> {
    if let Some(boundary) = boundary_at(db, path, transaction)? {
        return Ok(boundary.stop_depth as usize);
    }
    let mut on_the_path = Vec::with_capacity(path.len() + 1);
    for depth in 0..=path.len() {
        on_the_path.push(hosted_tree_type(
            db,
            &path[..depth],
            transaction,
            grove_version,
        )?);
    }
    Ok(rules(grove_version)?.stop_point(&on_the_path))
}

/// SP3: leaves the subtree at `path` as a write that stops at it does. Its
/// boundary, with `left`, is staged in `batch` with the write, and so is
/// its mark, unless the boundary was given: a given boundary has its mark
/// from whoever gave it. What the write is charged for the mark is
/// returned: nothing.
///
/// `storage` is a handle of the subtree that stages into `batch`.
pub(crate) fn stop_at<'a, E: Engine>(
    db: &'a E,
    storage: &E::Subtree<'a>,
    path: &[Vec<u8>],
    left: Left,
    batch: &'a E::Batch,
    transaction: &'a Transaction<'_, E>,
    grove_version: &GroveVersion,
) -> CostResult<(), Error> {
    let stopped = || -> Result<OperationCost, Error> {
        let mark = rules(grove_version)?.mark().map_err(Error::MerkError)?;
        A_MARK_WAS_PUT.store(true, Ordering::SeqCst);
        let held = boundary_at(db, path, transaction)?;
        let given = held.as_ref().is_some_and(|boundary| boundary.given);
        // What the write leaves was made from the subtree as its host
        // named it. What the Merk above holds of the host is kept from
        // the first stop, when no write has left the host behind yet, for
        // the finalize to hold the host it rewrites to
        // (`finalize::carry_into_hosts`). The read is of the host the
        // subtree was opened by, and is charged nothing (SP2). A record
        // that says it was carried is of a finalize that rewrote the host
        // and did not come to take the record away: the host is exact
        // again, as that finalize left it, and is read anew, also where
        // the boundary was given: the one read above a stop point that a
        // write of a given boundary makes (`stop-points.md`, section 7).
        let under = match held.filter(|held| !held.carried) {
            Some(held) => held.under,
            None => Some(commitment_of_host(db, path, transaction, grove_version)?),
        };
        let boundary = Boundary {
            stop_depth: path.len() as u32,
            given,
            stopped: true,
            carried: false,
            under,
            left: Some(left),
        };
        (storage.meta())
            .put(
                BOUNDARY_KEY,
                &boundary.encode(),
                Some(KeyValueStorageCost::prepaid()),
            )
            .unwrap()?;
        // The mark is put with every write that stops, also where one is
        // there: the two are staged and applied together, so no subtree
        // has the boundary of a write and no mark, whatever became of the
        // marks before the write was applied. A subtree whose boundary was
        // given has its mark from whoever gave it, and the write leaves
        // the marks, which are one unit, alone.
        if !given {
            let root = db
                .subtree(SubtreePath::empty(), Some(batch), transaction)
                .unwrap();
            (root.meta())
                .put(mark_key(path), &[], Some(KeyValueStorageCost::prepaid()))
                .unwrap()?;
        }
        Ok(mark)
    };
    match stopped() {
        Ok(mark) => Ok(()).wrap_with_cost(mark),
        Err(error) => Err(error).wrap_with_cost(OperationCost::default()),
    }
}

/// Leaves the Merk at `path` as a write that stops at it does
/// ([`stop_at`]): the Merk is asked for its root, which the write is
/// charged (SP3). `axes` are the roots of the secondaries of an indexed
/// tree, and empty for any other.
pub(crate) fn stop_at_merk<'a, E: Engine>(
    db: &'a E,
    merk: &Merk<E::Subtree<'a>>,
    path: &[Vec<u8>],
    axes: Vec<LeftAxis>,
    batch: &'a E::Batch,
    transaction: &'a Transaction<'_, E>,
    grove_version: &GroveVersion,
) -> CostResult<(), Error> {
    let mut cost = OperationCost::default();
    let (root_hash, root_key, aggregate) = cost_return_on_error!(
        &mut cost,
        merk.root_hash_key_and_aggregate_data()
            .map_err(Error::MerkError)
    );
    let left = Left {
        root_key,
        root_hash,
        aggregate,
        tree_type: merk.tree_type,
        axes,
        counts: None,
    };
    let stopped = stop_at(
        db,
        &merk.storage,
        path,
        left,
        batch,
        transaction,
        grove_version,
    );
    #[cfg(test)]
    observed::stopped(path, &cost, &stopped.cost);
    stopped.add_cost(cost)
}

/// The paths of the subtrees at and under `path` that have a mark, in the
/// order of their keys.
pub(crate) fn marked_under<E: Engine>(
    db: &E,
    path: &[Vec<u8>],
    transaction: &Transaction<'_, E>,
) -> Result<Vec<Path>, Error> {
    // The key of a mark has each segment behind its length in one byte.
    if names_no_subtree(path) {
        return Ok(Vec::new());
    }
    #[cfg(test)]
    seam::looked();
    let root = db
        .immediate_subtree(SubtreePath::empty(), transaction)
        .unwrap();
    let meta = root.meta();
    let mut cursor = FlatStore::cursor(&meta);
    let under = mark_key(path);
    cursor.seek(&under).unwrap();
    let mut marked = Vec::new();
    while cursor.valid().unwrap() {
        let Some(key) = cursor.key().unwrap() else {
            break;
        };
        if !key.starts_with(&under) {
            break;
        }
        marked.push(marked_path(key)?);
        cursor.next().unwrap();
    }
    cursor.status()?;
    Ok(marked)
}

/// Takes the boundary and the mark of the subtree at `path` away.
fn unmark<E: Engine>(
    db: &E,
    path: &[Vec<u8>],
    transaction: &Transaction<'_, E>,
) -> Result<(), Error> {
    let refs = segments(path);
    let handle = db
        .immediate_subtree(SubtreePath::from(refs.as_slice()), transaction)
        .unwrap();
    handle.meta().delete(BOUNDARY_KEY, None).unwrap()?;
    let root = db
        .immediate_subtree(SubtreePath::empty(), transaction)
        .unwrap();
    root.meta().delete(mark_key(path), None).unwrap()?;
    Ok(())
}

/// Takes the marks of the subtrees at `marked` away, with their
/// boundaries.
///
/// The boundaries are removed by a batch of their own, through handles
/// that name the hosts: an engine that keeps a mark of its own on a host
/// that is behind takes it off there (`engine::lignin::stopped`), and one
/// on which a subtree leaves with its host is asked to remove nothing from
/// a subtree that is gone. What an engine charges the batch is no charge
/// of the write: the marks go for nothing (SP6). What it charged a batch
/// that it refused is returned with the refusal.
fn take_marks<E: Engine>(
    db: &E,
    marked: &[Path],
    transaction: &Transaction<'_, E>,
) -> CostResult<(), Error> {
    let free = OperationCost::default();
    if marked.is_empty() {
        return Ok(()).wrap_with_cost(free);
    }
    let batch = E::Batch::default();
    for marked in marked {
        let refs = segments(marked);
        let storage = db
            .subtree(
                SubtreePath::from(refs.as_slice()),
                Some(&batch),
                transaction,
            )
            .unwrap();
        if let Err(error) = storage.meta().delete(BOUNDARY_KEY, None).unwrap() {
            return Err(error.into()).wrap_with_cost(free);
        }
    }
    let applied = db.apply_batch(batch, transaction);
    if let Err(error) = applied.value {
        return Err(error.into()).wrap_with_cost(applied.cost);
    }
    let root = db
        .immediate_subtree(SubtreePath::empty(), transaction)
        .unwrap();
    for marked in marked {
        if let Err(error) = root.meta().delete(mark_key(marked), None).unwrap() {
            return Err(error.into()).wrap_with_cost(free);
        }
    }
    Ok(()).wrap_with_cost(free)
}

/// SP6: takes the marks under `path` away, with their boundaries, and with
/// `at_it_too` the mark of the subtree at `path` itself. What the write is
/// charged for it is returned: nothing.
fn take_marks_from<E: Engine>(
    db: &E,
    path: &[Vec<u8>],
    at_it_too: bool,
    transaction: &Transaction<'_, E>,
    grove_version: &GroveVersion,
) -> CostResult<(), Error> {
    let mut refused = OperationCost::default();
    let mut taken = || -> Result<OperationCost, Error> {
        let model = rules(grove_version)?;
        if model.carrier() != Carrier::Finalize {
            return Ok(OperationCost::default());
        }
        let mut marked = marked_under(db, path, transaction)?;
        marked.retain(|marked| at_it_too || marked.len() > path.len());
        take_marks(db, &marked, transaction).unwrap_add_cost(&mut refused)?;
        let charged = model
            .marks_under_a_removed_host()
            .map_err(Error::MerkError)?;
        #[cfg(test)]
        if !marked.is_empty() {
            observed::took(path, marked.len(), &charged);
        }
        Ok(charged)
    };
    match taken() {
        Ok(cost) => Ok(()).wrap_with_cost(cost),
        Err(error) => Err(error).wrap_with_cost(refused),
    }
}

/// SP6: takes the marks at and under `path` away, with their boundaries.
/// A write that removes the element that hosts the subtree at `path`, or
/// puts another in its place, calls it once that write is applied. What
/// the write is charged for it is returned: nothing.
pub(crate) fn take_marks_under<E: Engine>(
    db: &E,
    path: &[Vec<u8>],
    transaction: &Transaction<'_, E>,
    grove_version: &GroveVersion,
) -> CostResult<(), Error> {
    take_marks_from(db, path, true, transaction, grove_version)
}

/// SP6, for a clear of the Merk at `path`, which removes every host in it:
/// takes the marks under `path` and leaves the one at it, which is of the
/// cleared Merk itself. Called once the clear is applied.
pub(crate) fn take_marks_inside<E: Engine>(
    db: &E,
    path: &[Vec<u8>],
    transaction: &Transaction<'_, E>,
    grove_version: &GroveVersion,
) -> CostResult<(), Error> {
    take_marks_from(db, path, false, transaction, grove_version)
}

impl<E: Engine> GroveDb<E> {
    /// Refuses a write of `transaction` from inside a callback of a call
    /// on it ([`in_flight`]), whatever the grove version of the write: a
    /// transaction is noted by a call of a grove version whose writes
    /// stop, and what is refused from inside its callbacks is any write. A
    /// transaction that no such call is open on is noted nowhere, and a
    /// write of it asks one count and goes on as it did.
    pub(crate) fn refuse_inside_a_callback(
        &self,
        transaction: TransactionArg<'_, '_, E>,
    ) -> Result<(), Error> {
        match transaction {
            Some(transaction) if callback_runs_on(transaction) => Err(inside_a_callback()),
            _ => Ok(()),
        }
    }

    /// Refuses a write of the trees through `transaction`, before it reads
    /// or takes up anything: from inside a callback of a call on the
    /// transaction ([`Self::refuse_inside_a_callback`]), and, on a grove
    /// version whose writes carry to the root, where a mark stands in the
    /// transaction.
    ///
    /// Such a write would open a subtree by its host, which is behind
    /// where a write stopped, and carry its own root into that host and up
    /// to the root of the grove, while the boundary keeps the root of the
    /// write that stopped. A finalize cannot tell every such write from
    /// none: one that puts back what the subtree held leaves the host as
    /// it was. So a transaction is written on one grove version from a
    /// stop to the finalize after it, and the write that would break that
    /// is refused where it is made.
    ///
    /// The marks are read for it, charged to nobody, only in a process in
    /// which a mark was ever put: one that writes on grove versions 1 to
    /// 5 alone asks one flag and reads nothing.
    pub(crate) fn refuse_a_write(
        &self,
        transaction: TransactionArg<'_, '_, E>,
        grove_version: &GroveVersion,
    ) -> Result<(), Error> {
        self.refuse_inside_a_callback(transaction)?;
        self.refuse_over_a_stop(transaction, grove_version)
    }

    /// Refuses a write of the trees through `transaction` on a grove
    /// version whose writes carry to the root, where a mark stands in the
    /// transaction ([`Self::refuse_a_write`], which asks this at the start
    /// of a write).
    ///
    /// A write that runs code of its caller asks it once more when that
    /// code has run and before it applies anything: the callbacks of a
    /// batch and of a delete, and the source of a load. On those grove
    /// versions a callback may write the transaction, and a write of it
    /// that stops puts a mark that was not there at the start.
    pub(crate) fn refuse_over_a_stop(
        &self,
        transaction: TransactionArg<'_, '_, E>,
        grove_version: &GroveVersion,
    ) -> Result<(), Error> {
        let Some(transaction) = transaction else {
            return Ok(());
        };
        if !a_mark_was_put() || writes_stop(grove_version)? {
            return Ok(());
        }
        self.refuse_not_finalized(transaction, A_WRITE_THAT_CARRIES_TO_THE_ROOT)
    }

    /// Refuses the commit of a transaction that is not finalized.
    ///
    /// A commit is given no grove version to know by that its transaction
    /// has no mark. It asks the flag of the process, as a write of a grove
    /// version that carries to the root does: in a process in which no
    /// mark was ever put it reads nothing. Elsewhere it reads the marks of
    /// the transaction, one seek that is charged to nobody.
    pub(crate) fn refuse_a_commit(&self, transaction: &Transaction<'_, E>) -> Result<(), Error> {
        match a_mark_was_put() {
            false => Ok(()),
            true => self.refuse_not_finalized(transaction, "a commit"),
        }
    }

    /// `transaction`, for a call on it that calls its caller back: the
    /// call notes it while the caller's code runs ([`inside`]). `None`
    /// for a call with a transaction of its own, which its caller has no
    /// hold of, and on a grove version whose writes carry to the root. The
    /// call is a write or a dump itself, and is refused from inside a
    /// callback as one, on every grove version.
    pub(crate) fn calling_back(
        &self,
        transaction: TransactionArg<'_, '_, E>,
        grove_version: &GroveVersion,
    ) -> Result<Option<CallsBack>, Error> {
        self.refuse_inside_a_callback(transaction)?;
        Ok(match (transaction, rules(grove_version)?.carrier()) {
            (Some(transaction), Carrier::Finalize) => Some(in_flight::calling_back(transaction)),
            _ => None,
        })
    }

    /// Whether every write of `transaction` is carried to the root of the
    /// grove: no write stopped at a stop point since the last
    /// [`Self::finalize`], and no boundary that was given is left. A root
    /// hash, a proof and a commit are refused of a transaction that is
    /// not. Without a transaction the answer is of the committed state,
    /// which every commit through [`Self::commit_transaction`] leaves
    /// finalized: nothing is read for it, so a mark that came into the
    /// committed state past that commit is not seen without a
    /// transaction. With one, the marks are read whatever this process
    /// wrote, and the answer is also of such a mark, which a commit of a
    /// process that put no mark is taken over all the same
    /// ([`Self::commit_transaction`]).
    pub fn is_finalized(&self, transaction: TransactionArg<'_, '_, E>) -> Result<bool, Error> {
        match transaction {
            None => Ok(true),
            Some(transaction) => Ok(marked_under(&self.db, &[], transaction)?.is_empty()),
        }
    }

    /// [`Self::refuse_not_finalized`], for a call that is given its grove
    /// version. On one whose writes carry to the root of the grove no
    /// write leaves a mark, and nothing is read: the call is as it was
    /// before there were stop points.
    pub(crate) fn refuse_not_finalized_on(
        &self,
        transaction: &Transaction<'_, E>,
        asked: &'static str,
        grove_version: &GroveVersion,
    ) -> Result<(), Error> {
        match rules(grove_version)?.carrier() {
            Carrier::Write => Ok(()),
            Carrier::Finalize => self.refuse_not_finalized(transaction, asked),
        }
    }

    /// Refuses a transaction that is not finalized, for `asked`.
    pub(crate) fn refuse_not_finalized(
        &self,
        transaction: &Transaction<'_, E>,
        asked: &'static str,
    ) -> Result<(), Error> {
        match marked_under(&self.db, &[], transaction)?.is_empty() {
            true => Ok(()),
            false => Err(Error::NotFinalized(asked)),
        }
    }

    /// Gives the subtree at `path` its boundary, before a write of it: the
    /// subtree a write of it stops at, and for that subtree what its host
    /// names. A write of a subtree that has its boundary reads no host at
    /// or above its stop point, so it claims no unit there.
    ///
    /// It reads the hosts on the path, which is why it is called before a
    /// write scope is open: a read through a transaction outside a scope
    /// keeps no claim. It is charged nothing. A subtree that a write
    /// stopped at keeps what the write left, as a given boundary.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "called before a write scope is opened, which no operation of GroveDB does \
                      before parallel writes (GROVE-12); the tests of scopes side by side call it"
        )
    )]
    pub(crate) fn give_boundary(
        &self,
        path: &[Vec<u8>],
        transaction: &Transaction<'_, E>,
        grove_version: &GroveVersion,
    ) -> Result<(), Error> {
        self.refuse_inside_a_callback(Some(transaction))?;
        // The root Merk has no host. On a grove version whose writes carry
        // to the root no write stops, and a boundary and its mark would
        // stand with no finalize to take them away.
        if path.is_empty() || !writes_stop(grove_version)? {
            return Ok(());
        }
        let boundary = match boundary_at(&self.db, path, transaction)? {
            Some(given) if given.given => return Ok(()),
            // A write stopped at the subtree before: what it left is given
            // as it stands, and the writes after it leave the marks alone.
            Some(left_by_a_write) => Boundary {
                given: true,
                ..left_by_a_write
            },
            None => {
                let depth = stop_depth(&self.db, path, transaction, grove_version)?;
                let (under, left) = match depth == path.len() {
                    false => (None, None),
                    true => {
                        let host = commitment_of_host(&self.db, path, transaction, grove_version)?;
                        let left = self.named_by_host(path, transaction, grove_version)?;
                        (Some(host), Some(left))
                    }
                };
                Boundary {
                    stop_depth: depth as u32,
                    given: true,
                    stopped: false,
                    carried: false,
                    under,
                    left,
                }
            }
        };
        A_MARK_WAS_PUT.store(true, Ordering::SeqCst);
        // The boundary is put by a batch, through a handle that names the
        // host: an engine that keeps an entry of each subtree in use
        // enters one that nothing was written into with it, which a write
        // through a scope would otherwise read the host for. The mark is
        // put by the same batch: a subtree has both or neither.
        let batch = E::Batch::default();
        let refs = segments(path);
        {
            let handle = (self.db)
                .subtree(
                    SubtreePath::from(refs.as_slice()),
                    Some(&batch),
                    transaction,
                )
                .unwrap();
            (handle.meta())
                .put(BOUNDARY_KEY, &boundary.encode(), None)
                .unwrap()?;
            let root = (self.db)
                .subtree(SubtreePath::empty(), Some(&batch), transaction)
                .unwrap();
            root.meta().put(mark_key(path), &[], None).unwrap()?;
        }
        self.db.apply_batch(batch, transaction).unwrap()?;
        Ok(())
    }

    /// The axes of the indexed tree under `indexed_key` of the Merk at
    /// `container_path`, each with the key of the root of its secondary,
    /// and whether the tree is one that names its axes, for a write that
    /// carries into the tree's primary and has its rows to write.
    ///
    /// On grove versions 1 to 5 they are read from the element of the
    /// tree, through the Merk that holds it, and the write is charged the
    /// open and the read. From grove version 6 a secondary is opened by
    /// its own root and the host is not read for it (`cost-model.md`,
    /// SP2): the axes are those the tree's boundary names, where a write
    /// stopped at it or it was given one, and otherwise those of its
    /// element, read for nothing.
    pub(crate) fn axes_of_indexed_tree_for_carry<'a, 'db: 'a, 'b, B: AsRef<[u8]>>(
        &'db self,
        container_path: SubtreePath<'b, B>,
        indexed_key: &[u8],
        not_indexed: &'static str,
        transaction: &'a Transaction<'db, E>,
        batch: &'a E::Batch,
        grove_version: &GroveVersion,
    ) -> CostResult<(Vec<(u8, Option<Vec<u8>>)>, bool), Error> {
        let mut cost = OperationCost::default();
        let stops = cost_return_on_error_no_add!(cost, writes_stop(grove_version));
        let named = |element: &Element| match element.underlying() {
            Element::ProvableCountIndexedTree(_, secondary, ..) => {
                Ok((vec![(IndexAxis::Count.tag(), secondary.clone())], false))
            }
            Element::ProvableSumIndexedTree(_, secondary, ..) => {
                Ok((vec![(IndexAxis::Sum.tag(), secondary.clone())], false))
            }
            Element::ProvableBigSumIndexedTree(_, secondary, ..) => {
                Ok((vec![(IndexAxis::BigSum.tag(), secondary.clone())], false))
            }
            Element::ProvableCountProvableSumIndexedTree(_, _, _, axes, _)
            | Element::ProvableCountProvableBigSumIndexedTree(_, _, _, axes, _) => {
                Ok((axes.clone(), true))
            }
            _ => Err(Error::CorruptedData(not_indexed.to_string())),
        };
        if !stops {
            let container = cost_return_on_error!(
                &mut cost,
                self.open_transactional_merk_at_path(
                    container_path,
                    transaction,
                    Some(batch),
                    grove_version,
                )
            );
            let indexed_element = cost_return_on_error!(
                &mut cost,
                Element::get(&container, indexed_key, true, grove_version)
                    .map_err(Error::MerkError)
            );
            return named(&indexed_element).wrap_with_cost(cost);
        }
        let mut primary = container_path.to_vec();
        primary.push(indexed_key.to_vec());
        let left = cost_return_on_error_no_add!(cost, boundary_at(&self.db, &primary, transaction))
            .and_then(|boundary| boundary.left);
        if let Some(left) = left {
            let names_its_axes = matches!(
                left.tree_type,
                TreeType::ProvableCountProvableSumIndexedTree
                    | TreeType::ProvableCountProvableBigSumIndexedTree
            );
            let axes = left
                .axes
                .into_iter()
                .map(|(tag, _, root_key)| (tag, root_key));
            return Ok((axes.collect(), names_its_axes)).wrap_with_cost(cost);
        }
        let storage = (self.db)
            .subtree(container_path, None, transaction)
            .unwrap();
        let host = Element::get_from_storage(&storage, indexed_key, grove_version)
            .unwrap()
            .map_err(Error::MerkError);
        let host = cost_return_on_error_no_add!(cost, host);
        named(&host).wrap_with_cost(cost)
    }

    /// The roots of the secondaries of the subtree that a write stops at,
    /// for its boundary: none for a subtree that is no primary of an
    /// indexed tree, and for a primary those the walk of the write staged
    /// when it wrote the rows, or with none staged those of the
    /// secondaries as they stand.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn axes_left_at_a_stop<'a, 'db: 'a, 'b, B: AsRef<[u8]>>(
        &'db self,
        stopped: &Merk<E::Subtree<'a>>,
        path: &SubtreePath<'b, B>,
        staged_secondary: Option<(grovedb_merk::CryptoHash, Option<Vec<u8>>)>,
        staged_axes: Option<Vec<LeftAxis>>,
        transaction: &'a Transaction<'db, E>,
        batch: &'a E::Batch,
        grove_version: &GroveVersion,
    ) -> CostResult<Vec<LeftAxis>, Error> {
        let mut cost = OperationCost::default();
        if !stopped.tree_type.is_indexed_primary() {
            return match staged_secondary.is_some() || staged_axes.is_some() {
                false => Ok(Vec::new()),
                true => Err(Error::CorruptedCodeExecution(
                    "the roots of secondaries were staged for a subtree that is no indexed tree",
                )),
            }
            .wrap_with_cost(cost);
        }
        if let Some(staged) = staged_axes {
            return Ok(staged).wrap_with_cost(cost);
        }
        if let Some((root_hash, root_key)) = staged_secondary {
            let axis = match stopped.tree_type {
                TreeType::ProvableCountIndexedTree => IndexAxis::Count,
                TreeType::ProvableSumIndexedTree => IndexAxis::Sum,
                TreeType::ProvableBigSumIndexedTree => IndexAxis::BigSum,
                _ => {
                    return Err(Error::CorruptedCodeExecution(
                        "one secondary was staged for an indexed tree that names its axes",
                    ))
                    .wrap_with_cost(cost)
                }
            };
            return Ok(vec![(axis.tag(), root_hash, root_key)]).wrap_with_cost(cost);
        }
        let Some((container_path, indexed_key)) = path.derive_parent() else {
            return Err(Error::CorruptedCodeExecution(
                "the primary of an indexed tree has an element that hosts it",
            ))
            .wrap_with_cost(cost);
        };
        let (axes, _) = cost_return_on_error!(
            &mut cost,
            self.axes_of_indexed_tree_for_carry(
                container_path,
                indexed_key,
                "the primary of an indexed tree is hosted by no indexed tree",
                transaction,
                batch,
                grove_version,
            )
        );
        let mut left = Vec::with_capacity(axes.len());
        for (tag, root_key) in axes {
            let axis = cost_return_on_error_no_add!(
                cost,
                IndexAxis::try_from_tag(tag).map_err(|error| Error::CorruptedData(format!(
                    "the axis of an indexed tree at a stop point: {error}"
                )))
            );
            let secondary = cost_return_on_error!(
                &mut cost,
                self.open_indexed_secondary_at_path(
                    path.clone(),
                    axis,
                    root_key,
                    transaction,
                    Some(batch),
                    grove_version,
                )
            );
            let (root_hash, root_key, _) = cost_return_on_error!(
                &mut cost,
                secondary
                    .root_hash_key_and_aggregate_data()
                    .map_err(Error::MerkError)
            );
            left.push((tag, root_hash, root_key));
        }
        Ok(left).wrap_with_cost(cost)
    }

    /// What the host of the subtree at `path` names for it, read from the
    /// host.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "called by `give_boundary` alone")
    )]
    fn named_by_host(
        &self,
        path: &[Vec<u8>],
        transaction: &Transaction<'_, E>,
        grove_version: &GroveVersion,
    ) -> Result<Left, Error> {
        let (key, parent) = path.split_last().ok_or(Error::CorruptedCodeExecution(
            "the root Merk has no host to name it",
        ))?;
        let refs = segments(parent);
        let storage = (self.db)
            .subtree(SubtreePath::from(refs.as_slice()), None, transaction)
            .unwrap();
        let host = Element::get_from_storage(&storage, key, grove_version)
            .unwrap()
            .map_err(|error| {
                Error::PathParentLayerNotFound(format!(
                    "the element that hosts a subtree that is given its boundary: {error}"
                ))
            })?;
        finalize::left_of_host(&host)
    }
}
