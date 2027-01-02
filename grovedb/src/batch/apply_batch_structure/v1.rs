//! The walk of a batch that leaves each Merk it changed at its stop point,
//! for a finalize to carry from (`docs/lignindb/cost-model.md`, SP1 to SP6):
//! grove version 6.

use std::{
    collections::{btree_map::Entry, BTreeMap},
    ops::AddAssign,
};

use grovedb_costs::{
    cost_return_on_error, cost_return_on_error_no_add,
    storage_cost::{removal::StorageRemovedBytes, transition::ElementFlagsUpdate, StorageCost},
    CostResult, CostsExt, OperationCost,
};
use grovedb_version::{check_grovedb_v0_with_cost, version::GroveVersion};

use super::super::{
    aggregate_above_level,
    batch_structure::{BatchStructure, OpsByLevelPath},
    captures_of, has_an_op_at_a_host_above, insert_op_with_propagated_root,
    key_info::KeyInfo,
    move_element, BatchApplyCaptures, BatchApplyOptions, GroveOp, KeyInfoPath, TreeCache,
};
use crate::{ElementFlags, Error, GroveDb};

impl GroveDb {
    /// [`GroveDb::apply_batch_structure`] for a tree cache that stops at
    /// stop points.
    pub(super) fn apply_batch_structure_v1<C: TreeCache<F, SR>, F, SR>(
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
        check_grovedb_v0_with_cost!(
            "apply_batch_structure",
            grove_version
                .grovedb_versions
                .apply_batch
                .apply_batch_structure
        );
        let mut cost = OperationCost::default();
        let BatchStructure {
            mut ops_by_level_paths,
            ops_by_qualified_paths,
            mut merk_tree_cache,
            mut flags_update,
            mut split_removal_bytes,
            last_level,
        } = batch_structure;
        let mut current_level = last_level;

        let batch_apply_options = batch_apply_options.unwrap_or_default();
        let stop_level = batch_apply_options.batch_pause_height.unwrap_or_default() as u32;

        // We will update up the tree
        loop {
            // A batch that stops has no operation at a level above its stop
            // points, and may have some further up.
            let ops_at_level = ops_by_level_paths.remove(current_level).unwrap_or_default();
            for (path, mut ops_at_path) in ops_at_level.into_iter() {
                // The batch carries a Merk itself where it has an operation
                // at the element that hosts it, or at one above: a tree it
                // puts takes the root of what the batch put in it, and one
                // it removes is held to be empty. Any other Merk is left at
                // its stop point, and nothing is added to the level above
                // for it.
                let leaves = !has_an_op_at_a_host_above(&ops_by_qualified_paths, &path);
                if leaves {
                    cost_return_on_error!(
                        &mut cost,
                        merk_tree_cache.leave_appended_trees(
                            &path,
                            &mut ops_at_path,
                            grove_version
                        )
                    );
                    // Its Merk has nothing to run, and is not opened.
                    if ops_at_path.is_empty() {
                        continue;
                    }
                }
                if current_level == 0 {
                    // execute the ops at this path
                    // ignoring sum as root tree cannot be summed
                    let (_root_hash, calculated_root_key, _sum) = cost_return_on_error!(
                        &mut cost,
                        merk_tree_cache.execute_ops_on_path(
                            &path,
                            ops_at_path,
                            &ops_by_qualified_paths,
                            &batch_apply_options,
                            &mut flags_update,
                            &mut split_removal_bytes,
                            grove_version,
                        )
                    );
                    if batch_apply_options.base_root_storage_is_free {
                        // the base root is free
                        let mut update_root_cost = cost_return_on_error_no_add!(
                            cost,
                            merk_tree_cache
                                .update_base_merk_root_key(calculated_root_key, grove_version)
                                .cost_as_result()
                        );
                        update_root_cost.storage_cost = StorageCost::default();
                        cost.add_assign(update_root_cost);
                    } else {
                        cost_return_on_error!(
                            &mut cost,
                            merk_tree_cache
                                .update_base_merk_root_key(calculated_root_key, grove_version)
                        );
                    }
                } else {
                    let root = cost_return_on_error!(
                        &mut cost,
                        merk_tree_cache.execute_ops_on_path(
                            &path,
                            ops_at_path,
                            &ops_by_qualified_paths,
                            &batch_apply_options,
                            &mut flags_update,
                            &mut split_removal_bytes,
                            grove_version,
                        )
                    );

                    // If the just-finished level was a cidx primary,
                    // pull the post-mirror secondary state from the
                    // side-channel set by execute_ops_on_path so the
                    // bubble-up can carry it.
                    let cidx_secondary_state =
                        merk_tree_cache.take_cidx_secondary_after_apply(&path.to_path());
                    if leaves
                        && cost_return_on_error!(
                            &mut cost,
                            merk_tree_cache.leave_at_stop_point(
                                &path,
                                &root,
                                &cidx_secondary_state
                            )
                        )
                    {
                        continue;
                    }
                    let (root_hash, calculated_root_key, aggregate_data) = root;
                    if current_level > 0 {
                        // We need to propagate up this root hash, this means adding grove_db
                        // operations up for the level above
                        if let Some((key, parent_path)) = path.split_last() {
                            if let Some(ops_at_level_above) =
                                ops_by_level_paths.get_mut(current_level - 1)
                            {
                                // todo: fix this hack
                                let parent_path = KeyInfoPath(parent_path.to_vec());
                                if let Some(ops_on_path) = ops_at_level_above.get_mut(&parent_path)
                                {
                                    match ops_on_path.entry(key.clone()) {
                                        Entry::Vacant(vacant_entry) => {
                                            if let Some(axes) = cidx_secondary_state {
                                                vacant_entry.insert(
                                                    GroveOp::ReplaceAggregateIndexedTreeRootKeys {
                                                        primary_hash: root_hash,
                                                        primary_root_key: calculated_root_key,
                                                        primary_aggregate_data: aggregate_data,
                                                        axes,
                                                    },
                                                );
                                            } else {
                                                vacant_entry.insert(GroveOp::ReplaceTreeRootKey {
                                                    hash: root_hash,
                                                    root_key: calculated_root_key,
                                                    aggregate_data,
                                                });
                                            }
                                        }
                                        Entry::Occupied(occupied_entry) => {
                                            let mutable_occupied_entry = occupied_entry.into_mut();
                                            match mutable_occupied_entry {
                                                GroveOp::ReplaceTreeRootKey {
                                                    hash,
                                                    root_key,
                                                    aggregate_data: aggregate_data_entry,
                                                } => {
                                                    if let Some(axes) = cidx_secondary_state {
                                                        // Upgrade to the indexed variant so
                                                        // the parent merk's value_hash
                                                        // is recomputed via H1-A.
                                                        *mutable_occupied_entry =
                                                            GroveOp::ReplaceAggregateIndexedTreeRootKeys {
                                                                primary_hash: root_hash,
                                                                primary_root_key:
                                                                    calculated_root_key,
                                                                primary_aggregate_data:
                                                                    aggregate_data,
                                                                axes,
                                                            };
                                                    } else {
                                                        *hash = root_hash;
                                                        *root_key = calculated_root_key;
                                                        *aggregate_data_entry = aggregate_data;
                                                    }
                                                }
                                                GroveOp::ReplaceNonMerkTreeRoot {
                                                    hash, ..
                                                } => {
                                                    // Non-Merk tree root update: just
                                                    // update the hash, meta is preserved
                                                    // from preprocessing.
                                                    *hash = root_hash;
                                                }
                                                GroveOp::InsertTreeWithRootHash { .. }
                                                | GroveOp::InsertNonMerkTree { .. }
                                                | GroveOp::ReplaceAggregateIndexedTreeRootKeys {
                                                    ..
                                                }
                                                | GroveOp::InsertAggregateIndexedTreeRootKeys {
                                                    ..
                                                } => {
                                                    return Err(Error::CorruptedCodeExecution(
                                                        "we can not do this operation twice",
                                                    ))
                                                    .wrap_with_cost(cost);
                                                }
                                                GroveOp::InsertOrReplace { element }
                                                | GroveOp::InsertOrReplaceDontCheckForBackwardsReferences { element }
                                                | GroveOp::InsertWithKnownToNotAlreadyExist {
                                                    element,
                                                }
                                                | GroveOp::Replace { element }
                                                | GroveOp::ReplaceDontCheckForBackwardsReferences { element }
                                                | GroveOp::Patch { element, .. }
                                                | GroveOp::PatchDontCheckForBackwardsReferences { element, .. } => {
                                                    let aggregate_data = cost_return_on_error_no_add!(
                                                        cost,
                                                        aggregate_above_level(
                                                            element,
                                                            aggregate_data,
                                                            grove_version,
                                                        )
                                                    );
                                                    *mutable_occupied_entry = cost_return_on_error_no_add!(
                                                        cost,
                                                        insert_op_with_propagated_root(
                                                            element,
                                                            root_hash,
                                                            calculated_root_key,
                                                            aggregate_data,
                                                            cidx_secondary_state,
                                                        )
                                                    );
                                                }
                                                // A conditional insert with operations under
                                                // its tree is not resolved against the stored
                                                // element: the tree is written whether or not
                                                // the key holds one. Its level's aggregate is
                                                // used as reported on every version, so
                                                // `aggregate_above_level` does not let the
                                                // op's type replace an existing empty tree's.
                                                GroveOp::InsertIfNotExists { element, .. } => {
                                                    *mutable_occupied_entry = cost_return_on_error_no_add!(
                                                        cost,
                                                        insert_op_with_propagated_root(
                                                            element,
                                                            root_hash,
                                                            calculated_root_key,
                                                            aggregate_data,
                                                            cidx_secondary_state,
                                                        )
                                                    );
                                                }
                                                GroveOp::ReplaceBackwardReferenceFamilyMember {
                                                    ..
                                                } => {
                                                    return Err(Error::InvalidBatchOperation(
                                                        "backward-references family members are \
                                                         not trees and cannot receive child \
                                                         propagation",
                                                    ))
                                                    .wrap_with_cost(cost);
                                                }
                                                GroveOp::RefreshReference { .. } => {
                                                    return Err(Error::InvalidBatchOperation(
                                                        "insertion of element under a refreshed \
                                                         reference",
                                                    ))
                                                    .wrap_with_cost(cost);
                                                }
                                                GroveOp::Delete
                                                | GroveOp::DeleteDontCheckForBackwardsReferences
                                                | GroveOp::DeleteTree(..)
                                                | GroveOp::DeleteTreeDontCheckForBackwardsReferences(..) => {
                                                    if calculated_root_key.is_some() {
                                                        return Err(Error::InvalidBatchOperation(
                                                            "modification of tree when it will be \
                                                             deleted",
                                                        ))
                                                        .wrap_with_cost(cost);
                                                    }
                                                }
                                                GroveOp::CommitmentTreeInsert { .. } => {
                                                    return Err(Error::InvalidBatchOperation(
                                                        "CommitmentTree ops should have been \
                                                         preprocessed",
                                                    ))
                                                    .wrap_with_cost(cost);
                                                }
                                                GroveOp::MmrTreeAppend { .. } => {
                                                    return Err(Error::InvalidBatchOperation(
                                                        "MmrTree ops should have been preprocessed",
                                                    ))
                                                    .wrap_with_cost(cost);
                                                }
                                                GroveOp::BulkAppend { .. } => {
                                                    return Err(Error::InvalidBatchOperation(
                                                        "BulkAppend ops should have been \
                                                         preprocessed",
                                                    ))
                                                    .wrap_with_cost(cost);
                                                }
                                                GroveOp::DenseTreeInsert { .. } => {
                                                    return Err(Error::InvalidBatchOperation(
                                                        "DenseTreeInsert ops should have been \
                                                         preprocessed",
                                                    ))
                                                    .wrap_with_cost(cost);
                                                }
                                                GroveOp::PrivateDocumentStoreInsert { .. } => {
                                                    return Err(Error::InvalidBatchOperation(
                                                        "PrivateDocumentStoreInsert ops should \
                                                         have been preprocessed",
                                                    ))
                                                    .wrap_with_cost(cost);
                                                }
                                                // `validate_move_ops` keeps every op
                                                // out from under a moved key.
                                                GroveOp::Move { .. } => {
                                                    return Err(
                                                        move_element::unrefused_move_error(),
                                                    )
                                                    .wrap_with_cost(cost);
                                                }
                                            }
                                        }
                                    }
                                } else {
                                    let mut ops_on_path: BTreeMap<KeyInfo, GroveOp> =
                                        BTreeMap::new();
                                    let new_op = if let Some(axes) = cidx_secondary_state {
                                        GroveOp::ReplaceAggregateIndexedTreeRootKeys {
                                            primary_hash: root_hash,
                                            primary_root_key: calculated_root_key,
                                            primary_aggregate_data: aggregate_data,
                                            axes,
                                        }
                                    } else {
                                        GroveOp::ReplaceTreeRootKey {
                                            hash: root_hash,
                                            root_key: calculated_root_key,
                                            aggregate_data,
                                        }
                                    };
                                    ops_on_path.insert(key.clone(), new_op);
                                    ops_at_level_above.insert(parent_path, ops_on_path);
                                }
                            } else {
                                let mut ops_on_path: BTreeMap<KeyInfo, GroveOp> = BTreeMap::new();
                                let new_op = if let Some(axes) = cidx_secondary_state {
                                    GroveOp::ReplaceAggregateIndexedTreeRootKeys {
                                        primary_hash: root_hash,
                                        primary_root_key: calculated_root_key,
                                        primary_aggregate_data: aggregate_data,
                                        axes,
                                    }
                                } else {
                                    GroveOp::ReplaceTreeRootKey {
                                        hash: root_hash,
                                        root_key: calculated_root_key,
                                        aggregate_data,
                                    }
                                };
                                ops_on_path.insert(key.clone(), new_op);
                                let mut ops_on_level: BTreeMap<
                                    KeyInfoPath,
                                    BTreeMap<KeyInfo, GroveOp>,
                                > = BTreeMap::new();
                                ops_on_level.insert(KeyInfoPath(parent_path.to_vec()), ops_on_path);
                                ops_by_level_paths.insert(current_level - 1, ops_on_level);
                            }
                        }
                    }
                }
            }
            if current_level == stop_level {
                // we need to pause the batch execution
                let captures = captures_of::<C, F, SR>(&mut merk_tree_cache);
                return Ok((
                    Some(ops_by_level_paths),
                    captures,
                    merk_tree_cache,
                    ops_by_qualified_paths,
                ))
                .wrap_with_cost(cost);
            }
            // The root Merk is the last level there is.
            if current_level == 0 {
                break;
            }
            current_level -= 1;
        }
        let captures = captures_of::<C, F, SR>(&mut merk_tree_cache);
        Ok((None, captures, merk_tree_cache, ops_by_qualified_paths)).wrap_with_cost(cost)
    }
}
