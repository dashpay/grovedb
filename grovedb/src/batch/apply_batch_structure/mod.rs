//! The walk of a batch: its operations run level by level, deepest first,
//! and each Merk they changed is carried towards the root of the grove.
//!
//! There are two walks, and the tree cache of the batch says which one it
//! is given (`TreeCache::stops_at_stop_points`):
//!
//! - v0 carries every changed Merk into the element that hosts it, up to
//!   the root of the grove. Grove versions 1 to 5 apply a batch so and
//!   estimate one so. The worst case of a batch that is told no tree type
//!   is estimated so on every grove version: it cannot tell where a batch
//!   stops.
//! - v1 leaves a changed Merk at its stop point, for a finalize to carry
//!   from. Grove version 6 applies a batch so, and estimates one so in
//!   the average case and in the worst case that is told the tree types.

mod v0;
mod v1;

use std::collections::BTreeMap;

use grovedb_costs::{
    storage_cost::{removal::StorageRemovedBytes, transition::ElementFlagsUpdate, StorageCost},
    CostResult,
};
use grovedb_version::version::GroveVersion;

use super::{
    batch_structure::{BatchStructure, OpsByLevelPath},
    BatchApplyCaptures, BatchApplyOptions, GroveOp, TreeCache,
};
use crate::{ElementFlags, Error, GroveDb};

impl GroveDb {
    /// Method to propagate updated subtree root hashes up to GroveDB root
    /// If the stop level is set in the apply options the remaining operations
    /// are returned
    /// Runs the level-by-level batch propagation.
    ///
    /// Returns `(leftover_ops, captures, merk_tree_cache,
    /// ops_by_qualified_paths)`:
    ///   - `leftover_ops` is `Some(...)` only if a `batch_pause_height`
    ///     was set and pruning paused before reaching the root.
    ///   - `merk_tree_cache` is the cache the body ran against, handed back
    ///     so a paused apply can be continued on the same live Merks (see
    ///     `continue_partial_apply_body`).
    ///   - `ops_by_qualified_paths` is the reference-resolution map the body
    ///     ran against, handed back so a continuation's reference ops can
    ///     resolve this body's in-batch targets like one combined batch.
    ///   - `captures` is the [`BatchApplyCaptures`] collected while the
    ///     body applied, for the caller's post-apply cleanup passes:
    ///     `cidx_overwrite_cleanup_paths` lists the cidx primary paths
    ///     whose old storage (primary subtree + secondary namespaces)
    ///     must be cleared because of a safe-subset cidx-overwrite (see
    ///     `execute_ops_on_path`), and `deleted_tree_actual_types` maps
    ///     each really-deleted `DeleteTree` target to its ACTUAL stored
    ///     tree type so cleanup namespaces follow the truth rather than
    ///     the op's declaration. Both are empty on V1..V3.
    pub(super) fn apply_batch_structure<C: TreeCache<F, SR>, F, SR>(
        batch_structure: BatchStructure<C, F, SR>,
        batch_apply_options: Option<BatchApplyOptions>,
        grove_version: &GroveVersion,
    ) -> CostResult<
        (
            Option<OpsByLevelPath>,
            BatchApplyCaptures,
            C,
            BTreeMap<Vec<Vec<u8>>, GroveOp>,
        ),
        Error,
    >
    where
        F: FnMut(
            &StorageCost,
            Option<ElementFlags>,
            &mut ElementFlags,
        ) -> Result<ElementFlagsUpdate, Error>,
        SR: FnMut(
            &mut ElementFlags,
            u32,
            u32,
        ) -> Result<(StorageRemovedBytes, StorageRemovedBytes), Error>,
    {
        match batch_structure.merk_tree_cache.stops_at_stop_points() {
            false => {
                Self::apply_batch_structure_v0(batch_structure, batch_apply_options, grove_version)
            }
            true => {
                Self::apply_batch_structure_v1(batch_structure, batch_apply_options, grove_version)
            }
        }
    }
}
