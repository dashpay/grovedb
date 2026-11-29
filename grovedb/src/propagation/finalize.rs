//! Finalize: every subtree that a write stopped at is carried into the
//! element that hosts it, deepest first, up to the root of the grove
//! (`docs/lignindb/cost-model.md`, FZ1 to FZ4).

use std::{cmp::Reverse, collections::BTreeMap};

use grovedb_costs::{
    storage_cost::key_value_cost::KeyValueStorageCost, CostResult, CostsExt, OperationCost,
};
use grovedb_merk::{
    cost_model::{Carrier, FinalizeCharge},
    element::{
        costs::ElementCostExtensions, insert::ElementInsertToStorageExtensions,
        tree_type::ElementTreeTypeExtensions,
    },
    tree::AggregateData,
    CryptoHash,
};
use grovedb_path::SubtreePath;
use grovedb_version::version::GroveVersion;

use super::{
    boundary_at, marked_under, record::BOUNDARY_KEY, rules, segments, unmark, Boundary, Left, Path,
};
use crate::{
    batch::NonMerkTreeMeta, engine::SubtreeHandle, get_element_from_subtree,
    operations::indexed_tree::indexed_element_axes,
    update_indexed_tree_item_preserve_flag_into_batch_operations,
    update_tree_item_preserve_flag_into_batch_operations, util::compat::merk_optional_tx, Element,
    Engine, Error, GroveDb, Transaction,
};
use grovedb_storage::FlatStore;

/// What `host` names for the subtree it hosts, for a boundary that is
/// given before a write: the key of its root and its tree type, the keys
/// of the roots of the secondaries of an indexed tree, and the counts of a
/// tree that keeps its data flat. No hash and no aggregate: those are of a
/// write that stopped.
pub(crate) fn left_of_host(host: &Element) -> Result<Left, Error> {
    let not_a_tree =
        || Error::CorruptedPath("a subtree is given its boundary under no tree".to_owned());
    let (root_key, tree_type) = (host.clone())
        .root_key_and_tree_type_owned()
        .ok_or_else(not_a_tree)?;
    let axes = match tree_type.is_indexed_primary() {
        false => Vec::new(),
        true => indexed_element_axes(host)?
            .into_iter()
            .map(|(axis, root_key)| (axis.tag(), [0; 32], root_key))
            .collect(),
    };
    let counts = match host.underlying() {
        Element::MmrTree(mmr_size, _) => Some(NonMerkTreeMeta::MmrTree {
            mmr_size: *mmr_size,
        }),
        Element::BulkAppendTree(total_count, chunk_power, _) => {
            Some(NonMerkTreeMeta::BulkAppendTree {
                total_count: *total_count,
                chunk_power: *chunk_power,
            })
        }
        Element::DenseAppendOnlyFixedSizeTree(count, height, _) => {
            Some(NonMerkTreeMeta::DenseTree {
                count: *count,
                height: *height,
            })
        }
        Element::CommitmentTree(total_count, chunk_power, _) => {
            Some(NonMerkTreeMeta::CommitmentTree {
                total_count: *total_count,
                chunk_power: *chunk_power,
            })
        }
        Element::PrivateDocumentStore(total_count, entry_size, chunk_power, _) => {
            Some(NonMerkTreeMeta::PrivateDocumentStore {
                total_count: *total_count,
                entry_size: *entry_size,
                chunk_power: *chunk_power,
            })
        }
        _ => None,
    };
    Ok(Left {
        root_key,
        root_hash: [0; 32],
        aggregate: AggregateData::NoAggregateData,
        tree_type,
        axes,
        counts,
    })
}

/// The hosts that a finalize has still to rewrite: for each Merk that
/// holds one, the longest path first and then by the path, the keys of
/// the hosts in it with what each is to name.
type Pending = BTreeMap<(Reverse<usize>, Path), BTreeMap<Vec<u8>, Carried>>;

/// What a host is to name, and what the Merk above is held to have of it:
/// what it had when a write first stopped at the subtree, or when the
/// subtree was given its boundary ([`Boundary::under`]). `None` for a Merk
/// with no boundary that is carried because a host in it was rewritten:
/// it was opened for this finalize, by its host as it is.
type Carried = (Left, Option<CryptoHash>);

fn carried_into(pending: &mut Pending, below: &[Vec<u8>], left: Left, under: Option<CryptoHash>) {
    if let Some((key, host_path)) = below.split_last() {
        let hosts = (pending.entry((Reverse(host_path.len()), host_path.to_vec()))).or_default();
        // A Merk that a write stopped at and that a host was rewritten in
        // since is carried as it is now, into the host its boundary named.
        let under = under.or_else(|| hosts.remove(key).and_then(|(_, under)| under));
        hosts.insert(key.clone(), (left, under));
    }
}

/// The refusal of a finalize whose host is no longer the element it was
/// when the write stopped: another commit wrote it. It is the conflict
/// that a commit is refused for, made before anything is written, and
/// the transaction is as it was.
fn host_was_written_beside() -> Error {
    Error::StorageError(grovedb_storage::Error::Commit(
        grovedb_storage::error::CommitError::Conflict,
    ))
}

impl<E: Engine> GroveDb<E> {
    /// Carries every subtree that a write of `transaction` stopped at into
    /// the element that hosts it, and each Merk that holds such an element
    /// into its own host, deepest first, up to the root of the grove. Each
    /// host is rewritten once, however many writes changed what is under
    /// it. The marks and the boundaries of the transaction are removed.
    ///
    /// The cost returned is the cost of this call and of no write
    /// (`cost-model.md`, FZ1). It has no added and no removed bytes (FZ4),
    /// and it is nothing for a transaction with no mark. A finalize that
    /// fails returns the cost of what it did, and the marks stand.
    ///
    /// On a grove version whose writes carry to the root there is nothing
    /// to finalize: the call does nothing and costs nothing. Where a mark
    /// stands all the same, because the transaction was written on another
    /// grove version, it is refused.
    ///
    /// It is refused, for nothing, from inside a callback of a call on
    /// `transaction`: the callbacks of a batch and of a delete, and the
    /// sink of a dump. That call holds changes that are not applied, and
    /// would put them over what a finalize wrote.
    pub fn finalize<'db>(
        &'db self,
        transaction: &Transaction<'db, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        if super::callback_runs_on(transaction) {
            return Err(super::inside_a_callback()).wrap_with_cost(OperationCost::default());
        }
        finalize(&self.db, transaction, grove_version)
    }
}

/// [`GroveDb::finalize`], on the engine of a `GroveDb`.
pub(crate) fn finalize<'db, E: Engine>(
    db: &'db E,
    transaction: &Transaction<'db, E>,
    grove_version: &GroveVersion,
) -> CostResult<(), Error> {
    let mut charge = None;
    let finalized = finalize_into(db, &mut charge, transaction, grove_version);
    let cost = charge.map(FinalizeCharge::finish).unwrap_or_default();
    finalized.wrap_with_cost(cost)
}

fn finalize_into<'db, E: Engine>(
    db: &'db E,
    charge: &mut Option<FinalizeCharge>,
    transaction: &Transaction<'db, E>,
    grove_version: &GroveVersion,
) -> Result<(), Error> {
    let marked = marked_under(db, &[], transaction)?;
    if marked.is_empty() {
        return Ok(());
    }
    let model = rules(grove_version)?;
    if model.carrier() != Carrier::Finalize {
        return Err(Error::NotSupported(
            "a mark of a stop point stands, and this grove version has no finalize".to_owned(),
        ));
    }
    let charge = charge.insert(model.finalize().map_err(Error::MerkError)?);
    let mut pending = Pending::new();
    let batch = E::Batch::default();
    // The boundary is put as carried with the write that rewrites the
    // host, through a handle that names the host: an engine that keeps the
    // place of a hosted root in the host is told so there
    // (`engine::lignin::stopped`).
    let put_as_carried = |path: &Path, boundary: &Boundary| -> Result<(), Error> {
        let carried = Boundary {
            carried: true,
            ..boundary.clone()
        };
        let refs = segments(path);
        let storage = db
            .subtree(
                SubtreePath::from(refs.as_slice()),
                Some(&batch),
                transaction,
            )
            .unwrap();
        (storage.meta())
            .put(
                BOUNDARY_KEY,
                &carried.encode(),
                Some(KeyValueStorageCost::prepaid()),
            )
            .unwrap()?;
        Ok(())
    };
    // The boundaries that were given and that no write stopped at.
    let mut given = BTreeMap::new();
    for path in &marked {
        let Some(boundary) = boundary_at(db, path, transaction)? else {
            continue;
        };
        // A boundary that was given and that no write stopped at has
        // nothing to carry.
        if !boundary.stopped {
            if !boundary.carried {
                given.insert(path.clone(), boundary);
            }
            continue;
        }
        // One that says it was carried is of a finalize that rewrote its
        // host and failed before it took the record away: nothing is
        // carried for it, since what it holds is of before that carry,
        // and it is put again as it is, so that an engine which did not
        // come to hear of the carry hears of it now.
        put_as_carried(path, &boundary)?;
        if let Some(left) = boundary.left.filter(|_| !boundary.carried) {
            carried_into(&mut pending, path, left, boundary.under);
        }
    }
    // FZ2: the longest path first, and then by the path.
    while let Some(((_, host_path), hosts)) = pending.pop_first() {
        let mut cost = OperationCost::default();
        let carried = carry_into_hosts(
            db,
            &host_path,
            hosts,
            &batch,
            transaction,
            grove_version,
            &mut cost,
        );
        charge.event(cost).map_err(Error::MerkError)?;
        if let Some(left) = carried? {
            // A Merk whose boundary was given and that no write stopped at
            // is carried here because a host in it was rewritten. It was
            // opened by its record, at the root its host named when the
            // boundary was given, and its host is held to what the Merk
            // above had of it then, as the host of a stopped subtree is:
            // a commit beside that gave the Merk another root is a
            // conflict, and is not carried over. The record is put as
            // carried too: a write of the Merk after a finalize that did
            // not come to take the record away reads the host anew, as it
            // does where a write had stopped ([`super::stop_at`]).
            let under = match given.remove(&host_path) {
                Some(boundary) => {
                    put_as_carried(&host_path, &boundary)?;
                    boundary.under
                }
                None => None,
            };
            carried_into(&mut pending, &host_path, left, under);
            (charge.event(model.mark().map_err(Error::MerkError)?)).map_err(Error::MerkError)?;
        }
    }
    // What the engine charged is of the finalize whether or not it took
    // the batch.
    let applied = db.apply_batch(batch, transaction);
    let counted = charge.event(applied.cost).map_err(Error::MerkError);
    applied.value?;
    counted?;
    for path in &marked {
        unmark(db, path, transaction)?;
    }
    Ok(())
}

/// FZ2: rewrites the elements under the keys of `hosts` in the Merk at
/// `host_path`, each with what it is to name, in one application, and
/// answers what that Merk's own host is then to name. The root Merk has no
/// host, and nobody asks for its root.
fn carry_into_hosts<'a, 'db: 'a, E: Engine>(
    db: &'db E,
    host_path: &[Vec<u8>],
    hosts: BTreeMap<Vec<u8>, Carried>,
    batch: &'a E::Batch,
    transaction: &'a Transaction<'db, E>,
    grove_version: &GroveVersion,
    cost: &mut OperationCost,
) -> Result<Option<Left>, Error> {
    let refs = segments(host_path);
    let opened = merk_optional_tx(
        db,
        SubtreePath::from(refs.as_slice()),
        transaction,
        Some(batch),
        grove_version,
    )
    .unwrap_add_cost(cost);
    let mut merk = match opened {
        Ok(merk) => merk,
        // A Merk that no write stopped at is opened by its own host. Where
        // that host is no longer there, or is no tree, another commit took
        // the Merk away with the hosts in it, as it would have taken one of
        // them: the same conflict. A write of the transaction that removes a host
        // takes the marks under it (SP6), so no finalize of one
        // transaction alone comes here. Any other failure of the open is
        // its own.
        Err(error) => {
            return Err(
                match super::is_hosted(db, host_path, transaction, grove_version)? {
                    false => host_was_written_beside(),
                    true => error,
                },
            )
        }
    };
    let tree_type = merk.tree_type;
    if tree_type.is_indexed_primary() {
        return Err(Error::CorruptedCodeExecution(
            "a write stopped below the primary of an indexed tree",
        ));
    }
    let mut operations = Vec::new();
    for (key, (left, under)) in hosts {
        // The host is held to what the Merk above had of it when the
        // write stopped. One that another commit wrote, or took away,
        // names a subtree that what the write left was not made from. The
        // read is charged nothing: it is no part of what a finalize
        // writes. An error of it is its own, and no conflict.
        if let Some(under) = under {
            let stored = super::host_commitment(&merk.storage, &key, grove_version)?;
            if stored != Some(under) {
                return Err(host_was_written_beside());
            }
        }
        if left.tree_type.is_indexed_primary() {
            update_indexed_tree_item_preserve_flag_into_batch_operations(
                &merk,
                key,
                left.root_key,
                left.axes,
                left.aggregate,
                left.root_hash,
                &mut operations,
                grove_version,
            )
            .unwrap_add_cost(cost)?;
        } else if left.tree_type.uses_non_merk_data_storage() {
            // As a batch carries one: the element is read for its flags
            // and its wrapper, and made again from the counts.
            let existing =
                get_element_from_subtree(&merk, &key, grove_version).unwrap_add_cost(cost)?;
            let counts = left.counts.ok_or(Error::CorruptedCodeExecution(
                "a tree that keeps its data flat stopped with no counts",
            ))?;
            let wrapped = existing.is_non_counted();
            let host = GroveDb::rewrap_non_merk_tree_parent_element(
                counts.to_element(existing.get_flags_owned()),
                wrapped,
                grove_version,
            )?;
            let feature = host.get_feature_type(tree_type)?;
            host.insert_subtree_into_batch_operations(
                key,
                left.root_hash,
                true,
                &mut operations,
                feature,
                grove_version,
            )
            .unwrap_add_cost(cost)?;
        } else {
            update_tree_item_preserve_flag_into_batch_operations(
                &merk,
                key,
                left.root_key,
                left.root_hash,
                left.aggregate,
                &mut operations,
                grove_version,
            )
            .unwrap_add_cost(cost)?;
        }
    }
    merk.apply_with_specialized_costs::<_, Vec<u8>>(
        &operations,
        &[],
        None,
        &|key, value| {
            Element::specialized_costs_for_key_value(
                key,
                value,
                tree_type.inner_node_type(),
                grove_version,
            )
            .map_err(|error| grovedb_merk::Error::ClientCorruptionError(error.to_string()))
        },
        Some(&Element::value_defined_cost_for_serialized_value),
        grove_version,
    )
    .unwrap_add_cost(cost)?;
    if host_path.is_empty() {
        return Ok(None);
    }
    let (root_hash, root_key, aggregate) = merk
        .root_hash_key_and_aggregate_data()
        .unwrap_add_cost(cost)?;
    Ok(Some(Left {
        root_key,
        root_hash,
        aggregate,
        tree_type,
        axes: Vec::new(),
        counts: None,
    }))
}
