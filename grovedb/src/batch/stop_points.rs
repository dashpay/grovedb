//! Where a batch stops from grove version 6.
//!
//! On grove versions 1 to 5 a batch carries every Merk it changed into the
//! element that hosts it, level by level, up to the root of the grove. From
//! grove version 6 it leaves a changed subtree at its stop point, and a
//! finalize carries from there (`docs/lignindb/cost-model.md`, SP1 to SP6).
//!
//! The walk of a batch asks its tree cache where it stops. The cache of an
//! apply asks the [`StopPoints`] of the transaction it writes, which this
//! module has: one type for a batch that carries to the root
//! ([`CarriesToTheRoot`]) and one for a batch that stops
//! ([`StopsAtStopPoints`]), chosen once by the rules of the grove version
//! ([`TransactionStopPoints::new`]).

use std::collections::{BTreeSet, HashMap};

use grovedb_costs::{CostResult, CostsExt, OperationCost};
use grovedb_merk::{
    cost_model::Carrier, element::tree_type::ElementTreeTypeExtensions, tree::AggregateData,
    CryptoHash,
};
use grovedb_path::SubtreePath;
use grovedb_version::version::GroveVersion;

use super::NonMerkTreeMeta;
use crate::{
    propagation::{self, Left},
    Element, Engine, Error, Transaction,
};

/// Whether the tree element `host` names a root for the Merk it hosts.
fn names_a_root(host: &Element) -> bool {
    host.root_key_and_tree_type()
        .is_some_and(|(root, _)| root.is_some())
}

/// Whether the Merk at `path` has a node, where a write may have stopped at
/// it: while its host is behind, the root key the host names is the one the
/// Merk had, and the boundary of the Merk names the one it has.
fn has_a_node_at_a_stop<E: Engine>(
    db: &E,
    host: &Element,
    path: &[Vec<u8>],
    transaction: &Transaction<'_, E>,
) -> Result<bool, Error> {
    let left = propagation::boundary_at(db, path, transaction)?.and_then(|boundary| boundary.left);
    Ok(match left {
        Some(left) => left.root_key.is_some(),
        None => names_a_root(host),
    })
}

/// Whether the tree element `host`, which hosts the Merk at `path`, hosts
/// one that has a node. `host` is a tree that keeps its elements in a Merk.
///
/// On a grove version whose writes carry to the root the host says so.
/// Where writes stop, the boundary of the Merk does while there is one.
pub(super) fn hosts_a_merk_with_a_node<E: Engine>(
    db: &E,
    host: &Element,
    path: &[Vec<u8>],
    transaction: &Transaction<'_, E>,
    grove_version: &GroveVersion,
) -> Result<bool, Error> {
    match propagation::rules(grove_version)?.carrier() {
        Carrier::Write => Ok(names_a_root(host)),
        Carrier::Finalize => has_a_node_at_a_stop(db, host, path, transaction),
    }
}

/// The marks of `transaction` before a batch in two segments calls its
/// caller, for [`refuse_marks_taken_by_the_caller`]. On a grove version
/// whose writes carry to the root there are none to take, and nothing is
/// read.
pub(super) fn marks_before_the_caller<E: Engine>(
    db: &E,
    transaction: &Transaction<'_, E>,
    grove_version: &GroveVersion,
) -> Result<Option<Vec<propagation::Path>>, Error> {
    match propagation::rules(grove_version)?.carrier() {
        Carrier::Write => Ok(None),
        Carrier::Finalize => propagation::marked_under(db, &[], transaction).map(Some),
    }
}

/// Refuses a batch in two segments whose caller took a mark away between
/// the two, as a finalize does.
///
/// The first segment is not applied when the caller is called. A finalize
/// there carries the writes before the batch through the Merks above them
/// as the transaction has them, and the batch would then put the nodes it
/// changed in those Merks over what the finalize wrote: a host that is
/// behind again, with no mark.
pub(super) fn refuse_marks_taken_by_the_caller<E: Engine>(
    db: &E,
    before: Option<Vec<propagation::Path>>,
    transaction: &Transaction<'_, E>,
) -> Result<(), Error> {
    let Some(before) = before.filter(|before| !before.is_empty()) else {
        return Ok(());
    };
    let after: BTreeSet<_> = propagation::marked_under(db, &[], transaction)?
        .into_iter()
        .collect();
    match before.iter().all(|marked| after.contains(marked)) {
        true => Ok(()),
        false => Err(Error::InvalidBatchOperation(
            "the transaction was finalized between the two segments of the batch, which is \
             not applied",
        )),
    }
}

/// The stop points of the subtrees one batch changes, for a tree cache
/// whose Merks are on handles `S`.
pub(super) trait StopPoints<S> {
    /// Whether the batch leaves the subtrees it changed at their stop
    /// points. Where it does not, it carries every one to the root of the
    /// grove.
    fn stops(&self) -> bool;

    /// SP5: whether a write of the subtree at `path` stops at that subtree.
    /// Under an indexed tree it does not: the batch carries the subtree up
    /// to the primary of the outermost one.
    fn stops_at(&mut self, path: &[Vec<u8>]) -> Result<bool, Error>;

    /// SP3: leaves the subtree at `path`, whose handle is `storage`, with
    /// `left`.
    fn leave(&self, storage: &S, path: &[Vec<u8>], left: Left) -> CostResult<(), Error>;

    /// SP3, for a tree that keeps its data flat: leaves the tree at `path`
    /// with the state root and the counts an append gave it.
    fn leave_flat_tree(
        &self,
        path: &[Vec<u8>],
        state_root: CryptoHash,
        counts: NonMerkTreeMeta,
    ) -> CostResult<(), Error>;

    /// Whether the tree element `host`, which hosts the Merk at `path`,
    /// hosts one that has a node. `host` is a tree that keeps its elements
    /// in a Merk.
    fn hosts_a_merk_with_a_node(&self, host: &Element, path: &[Vec<u8>]) -> Result<bool, Error>;
}

/// The stop points of a batch that carries every subtree it changed to the
/// root of the grove: it has none, and leaves nothing.
pub(super) struct CarriesToTheRoot;

impl CarriesToTheRoot {
    fn leaves_nothing() -> CostResult<(), Error> {
        Err(Error::CorruptedCodeExecution(
            "a batch that carries to the root of the grove leaves no subtree at a stop point",
        ))
        .wrap_with_cost(OperationCost::default())
    }
}

impl<S> StopPoints<S> for CarriesToTheRoot {
    fn stops(&self) -> bool {
        false
    }

    fn stops_at(&mut self, _path: &[Vec<u8>]) -> Result<bool, Error> {
        Ok(false)
    }

    fn leave(&self, _storage: &S, _path: &[Vec<u8>], _left: Left) -> CostResult<(), Error> {
        Self::leaves_nothing()
    }

    fn leave_flat_tree(
        &self,
        _path: &[Vec<u8>],
        _state_root: CryptoHash,
        _counts: NonMerkTreeMeta,
    ) -> CostResult<(), Error> {
        Self::leaves_nothing()
    }

    fn hosts_a_merk_with_a_node(&self, host: &Element, _path: &[Vec<u8>]) -> Result<bool, Error> {
        Ok(names_a_root(host))
    }
}

/// The stop points of a batch that stops, applied to `transaction`. What it
/// leaves at one is staged in `batch`, with the batch's own writes.
pub(super) struct StopsAtStopPoints<'a, 'db, E: Engine> {
    db: &'db E,
    batch: &'a E::Batch,
    transaction: &'a Transaction<'db, E>,
    grove_version: &'a GroveVersion,
    /// Whether a subtree stops at itself, by its path. A path is resolved
    /// once for the batch: to resolve one reads a host for each of its
    /// segments.
    resolved: HashMap<Vec<Vec<u8>>, bool>,
}

impl<'a, 'db: 'a, E: Engine> StopPoints<E::Subtree<'a>> for StopsAtStopPoints<'a, 'db, E> {
    fn stops(&self) -> bool {
        true
    }

    fn stops_at(&mut self, path: &[Vec<u8>]) -> Result<bool, Error> {
        if let Some(stops_at) = self.resolved.get(path) {
            return Ok(*stops_at);
        }
        let depth = propagation::stop_depth(self.db, path, self.transaction, self.grove_version)?;
        let stops_at = depth == path.len();
        self.resolved.insert(path.to_vec(), stops_at);
        Ok(stops_at)
    }

    fn leave(
        &self,
        storage: &E::Subtree<'a>,
        path: &[Vec<u8>],
        left: Left,
    ) -> CostResult<(), Error> {
        propagation::stop_at(
            self.db,
            storage,
            path,
            left,
            self.batch,
            self.transaction,
            self.grove_version,
        )
    }

    fn leave_flat_tree(
        &self,
        path: &[Vec<u8>],
        state_root: CryptoHash,
        counts: NonMerkTreeMeta,
    ) -> CostResult<(), Error> {
        let segments: Vec<&[u8]> = path.iter().map(Vec::as_slice).collect();
        // The handle is opened for the tree's boundary alone, and to leave
        // a subtree at its stop point is charged nothing (SP3).
        let storage = (self.db)
            .subtree(
                SubtreePath::from(segments.as_slice()),
                Some(self.batch),
                self.transaction,
            )
            .unwrap();
        let left = Left {
            root_key: None,
            root_hash: state_root,
            aggregate: AggregateData::NoAggregateData,
            tree_type: counts.to_tree_type(),
            axes: Vec::new(),
            counts: Some(counts),
        };
        self.leave(&storage, path, left)
    }

    fn hosts_a_merk_with_a_node(&self, host: &Element, path: &[Vec<u8>]) -> Result<bool, Error> {
        has_a_node_at_a_stop(self.db, host, path, self.transaction)
    }
}

/// The stop points of a batch that is applied to a transaction: those of
/// the way its grove version carries.
pub(super) enum TransactionStopPoints<'a, 'db, E: Engine> {
    Carries(CarriesToTheRoot),
    Stops(StopsAtStopPoints<'a, 'db, E>),
}

impl<'a, 'db, E: Engine> TransactionStopPoints<'a, 'db, E> {
    pub(super) fn new(
        db: &'db E,
        batch: &'a E::Batch,
        transaction: &'a Transaction<'db, E>,
        grove_version: &'a GroveVersion,
    ) -> Result<Self, Error> {
        Ok(match propagation::rules(grove_version)?.carrier() {
            Carrier::Write => Self::Carries(CarriesToTheRoot),
            Carrier::Finalize => Self::Stops(StopsAtStopPoints {
                db,
                batch,
                transaction,
                grove_version,
                resolved: HashMap::new(),
            }),
        })
    }
}

impl<'a, 'db: 'a, E: Engine> StopPoints<E::Subtree<'a>> for TransactionStopPoints<'a, 'db, E> {
    fn stops(&self) -> bool {
        match self {
            Self::Carries(carries) => StopPoints::<E::Subtree<'a>>::stops(carries),
            Self::Stops(stops) => stops.stops(),
        }
    }

    fn stops_at(&mut self, path: &[Vec<u8>]) -> Result<bool, Error> {
        match self {
            Self::Carries(carries) => StopPoints::<E::Subtree<'a>>::stops_at(carries, path),
            Self::Stops(stops) => stops.stops_at(path),
        }
    }

    fn leave(
        &self,
        storage: &E::Subtree<'a>,
        path: &[Vec<u8>],
        left: Left,
    ) -> CostResult<(), Error> {
        match self {
            Self::Carries(carries) => carries.leave(storage, path, left),
            Self::Stops(stops) => stops.leave(storage, path, left),
        }
    }

    fn leave_flat_tree(
        &self,
        path: &[Vec<u8>],
        state_root: CryptoHash,
        counts: NonMerkTreeMeta,
    ) -> CostResult<(), Error> {
        match self {
            Self::Carries(carries) => {
                StopPoints::<E::Subtree<'a>>::leave_flat_tree(carries, path, state_root, counts)
            }
            Self::Stops(stops) => stops.leave_flat_tree(path, state_root, counts),
        }
    }

    fn hosts_a_merk_with_a_node(&self, host: &Element, path: &[Vec<u8>]) -> Result<bool, Error> {
        match self {
            Self::Carries(carries) => {
                StopPoints::<E::Subtree<'a>>::hosts_a_merk_with_a_node(carries, host, path)
            }
            Self::Stops(stops) => stops.hosts_a_merk_with_a_node(host, path),
        }
    }
}
