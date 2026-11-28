//! Where a batch stops from grove version 6.
//!
//! On grove versions 1 to 5 a batch carries every Merk it changed into the
//! element that hosts it, level by level, up to the root of the grove. From
//! grove version 6 it leaves a changed subtree at its stop point, and a
//! finalize carries from there (`docs/lignindb/cost-model.md`, SP1 to SP6).
//!
//! The walk of a batch asks its tree cache where it stops. The cache of an
//! apply asks the [`StopPoints`] of the transaction it writes, which this
//! module has.

use std::collections::HashMap;

use grovedb_costs::CostResult;
use grovedb_merk::{
    element::tree_type::ElementTreeTypeExtensions, tree::AggregateData, CryptoHash,
};
use grovedb_path::SubtreePath;
use grovedb_version::version::GroveVersion;

use super::NonMerkTreeMeta;
use crate::{
    propagation::{self, Left},
    Element, Engine, Error, Transaction,
};

/// The root key the boundary of the subtree at `path` names.
fn root_key_of_the_boundary<E: Engine>(
    db: &E,
    path: &[Vec<u8>],
    transaction: &Transaction<'_, E>,
) -> Result<Option<Option<Vec<u8>>>, Error> {
    Ok(propagation::boundary_at(db, path, transaction)?
        .and_then(|boundary| boundary.left)
        .map(|left| left.root_key))
}

/// The root key a write that stopped at the subtree at `path` left it
/// with. `None` where none did: the element that hosts the subtree names
/// its root then.
pub(super) fn root_key_left<E: Engine>(
    db: &E,
    path: &[Vec<u8>],
    transaction: &Transaction<'_, E>,
    grove_version: &GroveVersion,
) -> Result<Option<Option<Vec<u8>>>, Error> {
    if !propagation::writes_stop(grove_version)? {
        return Ok(None);
    }
    root_key_of_the_boundary(db, path, transaction)
}

/// Whether `host` hosts a Merk that has a node. `left` is the root key the
/// Merk was left with ([`root_key_left`]): while a host is behind, the root
/// key it names is the one the Merk had.
pub(super) fn hosts_a_merk_with_a_node(host: &Element, left: Option<Option<Vec<u8>>>) -> bool {
    if !host.is_any_tree() || host.uses_non_merk_data_storage() {
        return false;
    }
    match left {
        Some(root_key) => root_key.is_some(),
        None => host
            .root_key_and_tree_type()
            .is_some_and(|(root_key, _)| root_key.is_some()),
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

    /// [`root_key_left`] of the subtree at `path`.
    fn root_key_left(&self, path: &[Vec<u8>]) -> Result<Option<Option<Vec<u8>>>, Error>;
}

/// The stop points of a batch that is applied to `transaction`. What it
/// leaves at one is staged in `batch`, with the batch's own writes.
pub(super) struct TransactionStopPoints<'a, 'db, E: Engine> {
    db: &'db E,
    batch: &'a E::Batch,
    transaction: &'a Transaction<'db, E>,
    grove_version: &'a GroveVersion,
    stops: bool,
    /// Whether a subtree stops at itself, by its path. A path is resolved
    /// once for the batch: to resolve one reads a host for each of its
    /// segments.
    resolved: HashMap<Vec<Vec<u8>>, bool>,
}

impl<'a, 'db, E: Engine> TransactionStopPoints<'a, 'db, E> {
    pub(super) fn new(
        db: &'db E,
        batch: &'a E::Batch,
        transaction: &'a Transaction<'db, E>,
        grove_version: &'a GroveVersion,
    ) -> Result<Self, Error> {
        Ok(Self {
            db,
            batch,
            transaction,
            grove_version,
            stops: propagation::writes_stop(grove_version)?,
            resolved: HashMap::new(),
        })
    }
}

impl<'a, 'db: 'a, E: Engine> StopPoints<E::Subtree<'a>> for TransactionStopPoints<'a, 'db, E> {
    fn stops(&self) -> bool {
        self.stops
    }

    fn stops_at(&mut self, path: &[Vec<u8>]) -> Result<bool, Error> {
        if !self.stops {
            return Ok(false);
        }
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

    fn root_key_left(&self, path: &[Vec<u8>]) -> Result<Option<Option<Vec<u8>>>, Error> {
        if !self.stops {
            return Ok(None);
        }
        root_key_of_the_boundary(self.db, path, self.transaction)
    }
}
