//! Worst case costs

#[cfg(feature = "engine_generic")]
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt,
};

#[cfg(feature = "engine_generic")]
use grovedb_costs::{
    cost_return_on_error, cost_return_on_error_no_add, CostResult, CostsExt, OperationCost,
};
#[cfg(feature = "engine_generic")]
use grovedb_merk::cost_model::{Carrier, PropagationCostModel};
#[cfg(feature = "engine_generic")]
use grovedb_merk::estimated_costs::worst_case_costs::{
    add_worst_case_get_merk_node, add_worst_case_merk_has_value,
    add_worst_case_merk_propagate_versioned, WorstCaseLayerInformation, MERK_BIGGEST_KEY_SIZE,
    MERK_BIGGEST_VALUE_SIZE,
};
#[cfg(feature = "engine_generic")]
use grovedb_merk::estimated_costs::{
    add_cost_case_merk_replace_layered, add_cost_case_merk_replace_same_size,
};
use grovedb_merk::{
    element::tree_type::ElementTreeTypeExtensions, tree::AggregateData, tree_type::TreeType,
    RootHashKeyAndAggregateData,
};
#[cfg(feature = "engine_generic")]
use grovedb_storage::worst_case_costs::WorstKeyLength;
use grovedb_version::{error::GroveVersionError, version::GroveVersion};
#[cfg(feature = "engine_generic")]
use itertools::Itertools;

#[cfg(feature = "engine_generic")]
use crate::estimated_costs::axes_of_an_indexed_tree;
#[cfg(feature = "engine_generic")]
use crate::{
    batch::{
        key_info::KeyInfo, mode::BatchRunMode, BatchApplyOptions, GroveOp, KeyInfoPath,
        RefreshReferenceMode, TreeCache,
    },
    Error, GroveDb,
};
use crate::{BackwardsReferences, Element};

#[cfg(feature = "engine_generic")]
impl GroveOp {
    /// Refuses an operation that writes an element which declares more
    /// referrers than an element may, or carries more than it declares:
    /// what the element is refused with where it is written. The worst
    /// case of the upkeep of backward references is a sum over what the
    /// element declares, and is not worked out for such a one.
    fn referrers_it_declares_can_be_counted(&self) -> Result<(), Error> {
        match self {
            GroveOp::InsertOrReplace { element }
            | GroveOp::InsertOrReplaceDontCheckForBackwardsReferences { element }
            | GroveOp::InsertWithKnownToNotAlreadyExist { element }
            | GroveOp::InsertIfNotExists { element, .. }
            | GroveOp::Replace { element }
            | GroveOp::ReplaceDontCheckForBackwardsReferences { element }
            | GroveOp::Patch { element, .. }
            | GroveOp::PatchDontCheckForBackwardsReferences { element, .. } => element
                .validate_backward_references_limits()
                .map_err(Error::ElementError),
            _ => Ok(()),
        }
    }

    fn worst_case_cost(
        &self,
        // The op's own path: sizes the inverted-registration growth bound
        // (every `invert()` output is built from the origin's qualified
        // path).
        path: &KeyInfoPath,
        key: &KeyInfo,
        in_parent_tree_type: TreeType,
        worst_case_layer_element_estimates: &WorstCaseLayerInformation,
        // The op's own declaration about the value it displaces: participant
        // payloads charge the derived fan-out on GROVE_V4+ regardless, and a
        // plain write or delete charges the displaced-state bound only when
        // it declares `Check`.
        backwards_references: BackwardsReferences,
        propagate: bool,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        let propagate_if_input = || {
            if propagate {
                Some(worst_case_layer_element_estimates)
            } else {
                None
            }
        };
        let fan_out_version = grove_version
            .grovedb_versions
            .operations
            .worst_case
            .worst_case_backward_references_fan_out;
        // The derived fan-out charged on top of an op's own model, per the
        // documented worst-case bounds (see the model in `super`).
        let backward_references_fan_out = |element: Option<&Element>| {
            if fan_out_version == 0 {
                return None;
            }
            match element {
                Some(Element::BidirectionalReference(..)) => {
                    // The registration entry appended to the target: an
                    // inverted path built from the referrer's qualified
                    // origin (this op's path segments plus its key — an
                    // absolute inversion serializes them all), the cascade
                    // flag, and framing.
                    let origin_bytes: u32 = path
                        .0
                        .iter()
                        .map(|segment| 4 + segment.max_length() as u32)
                        .sum::<u32>()
                        .saturating_add(4 + key.max_length() as u32);
                    let entry_bound = origin_bytes.saturating_add(16);
                    Some(super::BackwardReferencesFanOut::worst_reference(
                        entry_bound,
                    ))
                }
                // A backward-references ITEM write carries its own referrer
                // capacity, and the apply path refuses it unless the
                // referrers carried over from the displaced element fit
                // that capacity — so its fan-out is bounded by what it
                // DECLARES, not by the protocol ceiling.
                Some(
                    element @ (Element::ItemWithBackwardsReferences(..)
                    | Element::SumItemWithBackwardsReferences(..)
                    | Element::ItemWithSumItemWithBackwardsReferences(..)),
                ) => Some(super::BackwardReferencesFanOut::worst_item_with_capacity(
                    element.max_incoming_references().unwrap_or(0),
                )),
                // The estimator cannot see the STORED element the op
                // displaces (or deletes): any other write can land on a
                // registered family element whose propagation/cascade work
                // is the full item bound at the protocol ceiling.
                // A plain write or delete can only owe maintenance for the
                // participant it displaces, and the estimator cannot see
                // stored state: charge that bound only when the op declares
                // the displaced value may be a participant.
                Some(_) | None => backwards_references
                    .should_check()
                    .then(super::BackwardReferencesFanOut::worst_item),
            }
        };
        let with_fan_out = |base: CostResult<(), Error>,
                            fan_out: Option<super::BackwardReferencesFanOut>|
         -> CostResult<(), Error> {
            let Some(fan_out) = fan_out else { return base };
            let mut extra = OperationCost::default();
            match add_worst_case_backward_references_fan_out(
                &mut extra,
                fan_out,
                in_parent_tree_type,
                worst_case_layer_element_estimates,
                grove_version,
            ) {
                Ok(()) => base.add_cost(extra),
                Err(e) => Err(e).wrap_with_cost(extra),
            }
        };
        // The flagged apply path probes a deleted tree's child subtree for
        // emptiness (a merk open and its root read) before admitting the
        // deletion — charged whenever the fan-out is active.
        let flagged_delete_probe = || {
            let mut probe = OperationCost::default();
            if fan_out_version != 0 && backwards_references.should_check() {
                for _ in 0..2 {
                    let _ = add_worst_case_get_merk_node(
                        &mut probe,
                        MERK_BIGGEST_KEY_SIZE,
                        MERK_BIGGEST_VALUE_SIZE,
                        in_parent_tree_type.inner_node_type(),
                    );
                }
            }
            probe
        };
        match self {
            // `estimated_case_operations_for_batch` refuses moves first.
            GroveOp::Move { .. } => Err(crate::batch::move_element::unrefused_move_error())
                .wrap_with_cost(OperationCost::default()),
            // The internal derived rewrite: a same-size element replace
            // whose node hash is provided precombined — the standard
            // replace model plus the two combine calls.
            GroveOp::ReplaceBackwardReferenceFamilyMember { element, .. } => {
                if fan_out_version == 0 {
                    return Err(Error::NotSupported(
                        "estimated costs for backward-references batch operations require \
                         GROVE_V4+"
                            .to_owned(),
                    ))
                    .wrap_with_cost(OperationCost::default());
                }
                let combine_cost = OperationCost {
                    hash_node_calls: 2,
                    ..Default::default()
                };
                GroveDb::worst_case_merk_replace_element(
                    key,
                    element,
                    in_parent_tree_type,
                    propagate_if_input(),
                    grove_version,
                )
                .add_cost(combine_cost)
            }
            GroveOp::ReplaceTreeRootKey { aggregate_data, .. } => {
                GroveDb::worst_case_merk_replace_tree(
                    key,
                    aggregate_data.parent_tree_type(),
                    in_parent_tree_type,
                    worst_case_layer_element_estimates,
                    propagate,
                    grove_version,
                )
            }
            GroveOp::InsertTreeWithRootHash {
                flags,
                aggregate_data,
                non_counted,
                not_summed,
                not_counted_or_summed,
                ..
            } => GroveDb::worst_case_merk_insert_tree(
                key,
                flags,
                aggregate_data.parent_tree_type(),
                in_parent_tree_type,
                // See the comment in the corresponding average-case arm.
                super::wrapper_overhead_for(*non_counted, *not_summed, *not_counted_or_summed),
                propagate_if_input(),
                grove_version,
            ),
            GroveOp::InsertOrReplace { element }
            | GroveOp::InsertOrReplaceDontCheckForBackwardsReferences { element }
            | GroveOp::InsertWithKnownToNotAlreadyExist { element } => with_fan_out(
                GroveDb::worst_case_merk_insert_element(
                    key,
                    element,
                    in_parent_tree_type,
                    propagate_if_input(),
                    grove_version,
                ),
                backward_references_fan_out(Some(element)),
            ),
            GroveOp::InsertIfNotExists { element, .. } => {
                // Same insert cost as InsertWithKnownToNotAlreadyExist, plus an
                // additional seek to check whether the key already exists.
                // Use MERK_BIGGEST_VALUE_SIZE for the existing value size since
                // the value already stored could be larger than the element
                // being inserted.
                let mut has_cost = OperationCost::default();
                add_worst_case_merk_has_value(
                    &mut has_cost,
                    key.max_length() as u32,
                    MERK_BIGGEST_VALUE_SIZE,
                );
                with_fan_out(
                    GroveDb::worst_case_merk_insert_element(
                        key,
                        element,
                        in_parent_tree_type,
                        propagate_if_input(),
                        grove_version,
                    ),
                    backward_references_fan_out(Some(element)),
                )
                .add_cost(has_cost)
            }
            GroveOp::RefreshReference {
                reference_path_type,
                max_reference_hop,
                mode,
                flags,
                non_counted,
                ..
            } => {
                // Build the element shape the apply path will write —
                // see the corresponding comment in the average-case
                // estimator.
                let inner = match mode {
                    RefreshReferenceMode::PlainReferenceTrusted
                    | RefreshReferenceMode::PlainReferenceUntrusted => Element::Reference(
                        reference_path_type.clone(),
                        *max_reference_hop,
                        flags.clone(),
                    ),
                    RefreshReferenceMode::SumItemReferenceTrusted(sum)
                    | RefreshReferenceMode::SumItemReferenceUntrustedValueUpdate(sum) => {
                        Element::ReferenceWithSumItem(
                            reference_path_type.clone(),
                            *max_reference_hop,
                            *sum,
                            flags.clone(),
                        )
                    }
                    RefreshReferenceMode::SumItemReferenceUntrustedNoValueUpdate => {
                        Element::ReferenceWithSumItem(
                            reference_path_type.clone(),
                            *max_reference_hop,
                            0,
                            flags.clone(),
                        )
                    }
                };
                let element = if *non_counted {
                    Element::NonCounted(Box::new(inner))
                } else {
                    inner
                };
                GroveDb::worst_case_merk_replace_element(
                    key,
                    &element,
                    in_parent_tree_type,
                    propagate_if_input(),
                    grove_version,
                )
            }
            GroveOp::Replace { element }
            | GroveOp::ReplaceDontCheckForBackwardsReferences { element } => with_fan_out(
                GroveDb::worst_case_merk_replace_element(
                    key,
                    element,
                    in_parent_tree_type,
                    propagate_if_input(),
                    grove_version,
                ),
                backward_references_fan_out(Some(element)),
            ),
            GroveOp::Patch {
                element,
                change_in_bytes: _,
            }
            | GroveOp::PatchDontCheckForBackwardsReferences {
                element,
                change_in_bytes: _,
            } => with_fan_out(
                GroveDb::worst_case_merk_replace_element(
                    key,
                    element,
                    in_parent_tree_type,
                    propagate_if_input(),
                    grove_version,
                ),
                backward_references_fan_out(Some(element)),
            ),
            GroveOp::Delete | GroveOp::DeleteDontCheckForBackwardsReferences => with_fan_out(
                GroveDb::worst_case_merk_delete_element(
                    key,
                    worst_case_layer_element_estimates,
                    propagate,
                    grove_version,
                ),
                backward_references_fan_out(None),
            )
            .add_cost(flagged_delete_probe()),
            GroveOp::DeleteTree(tree_type, _)
            | GroveOp::DeleteTreeDontCheckForBackwardsReferences(tree_type, _) => with_fan_out(
                GroveDb::worst_case_merk_delete_tree(
                    key,
                    *tree_type,
                    worst_case_layer_element_estimates,
                    propagate,
                    grove_version,
                ),
                backward_references_fan_out(None),
            )
            .add_cost(flagged_delete_probe()),
            GroveOp::CommitmentTreeInsert { payload, .. } => {
                Self::worst_case_commitment_tree_insert(
                    payload,
                    key,
                    in_parent_tree_type,
                    worst_case_layer_element_estimates,
                    propagate,
                    grove_version,
                )
            }
            GroveOp::MmrTreeAppend { value } => {
                // Cost of updating parent element in the Merk
                let item_cost = GroveDb::worst_case_merk_replace_tree(
                    key,
                    TreeType::MmrTree,
                    in_parent_tree_type,
                    worst_case_layer_element_estimates,
                    propagate,
                    grove_version,
                );
                // Worst-case data I/O: push writes 1 + trailing_ones(leaf_count)
                // nodes. Maximum trailing_ones for u64 is 64 (at 2^64-1 leaves).
                // Each merge reads 1 sibling.
                use grovedb_costs::storage_cost::{removal::StorageRemovedBytes, StorageCost};
                // Internal node: 33 bytes (1 flag + 32 hash)
                const INTERNAL_NODE_SIZE: u32 = 33;
                // Leaf node: 37 + value_len (1 flag + 32 hash + 4 length + value)
                let leaf_node_size = 37 + value.len() as u32;
                // hash_count_for_push = 1 + trailing_ones. Max = 65.
                const MAX_HASH_CALLS: u32 = 65;
                // Max writes: 1 leaf + 64 internal = 65
                const MAX_INTERNAL_WRITES: u32 = 64;
                // Max reads: 64 sibling reads for merges
                const MAX_NODE_READS: u32 = 64;
                item_cost.add_cost(OperationCost {
                    seek_count: 1 + MAX_INTERNAL_WRITES + MAX_NODE_READS,
                    storage_cost: StorageCost {
                        added_bytes: leaf_node_size + INTERNAL_NODE_SIZE * MAX_INTERNAL_WRITES,
                        replaced_bytes: 0,
                        removed_bytes: StorageRemovedBytes::NoStorageRemoval,
                    },
                    storage_loaded_bytes: (INTERNAL_NODE_SIZE * MAX_NODE_READS) as u64,
                    hash_node_calls: MAX_HASH_CALLS,
                    sinsemilla_hash_calls: 0,
                })
            }
            GroveOp::BulkAppend { value } => {
                // Cost of updating parent element in the Merk
                let item_cost = GroveDb::worst_case_merk_replace_tree(
                    key,
                    TreeType::BulkAppendTree(0),
                    in_parent_tree_type,
                    worst_case_layer_element_estimates,
                    propagate,
                    grove_version,
                );
                // The fixed per-append model at the physical ceiling (the op
                // carries only the value): the buffer's root-maintenance
                // model, the amortized compaction, the value's chunk-blob
                // share and its churn — plus the compacting append's puts as
                // a bound, the one position-dependent residual.
                use grovedb_costs::storage_cost::{removal::StorageRemovedBytes, StorageCost};
                let value_size = value.len() as u32;
                let buffer = super::dense_buffer_model(super::PHYSICAL_MAX_CHUNK_POWER);
                // The compaction share shrinks with the epoch: the smallest
                // epoch is the bound.
                let amortized_compaction_added = super::max_amortized_compaction_added_bytes();
                const PER_PUT_KEY_AND_LENGTHS: u32 = 50;
                let paid_value = value_size.saturating_add(5); // + the value-length varint
                item_cost.add_cost(OperationCost {
                    // The stored element read, the slot and record writes, the
                    // model's record reads, the compaction's commit-time puts
                    // amortized at the smallest epoch.
                    seek_count: 3u32
                        .saturating_add(buffer.cost.seek_count)
                        .saturating_add(grovedb_bulk_append_tree::max_amortized_compaction_seeks()),
                    storage_cost: StorageCost {
                        // Value + the variable format's per-entry prefix +
                        // the compaction share.
                        added_bytes: value_size
                            .saturating_add(grovedb_bulk_append_tree::VARIABLE_ENTRY_FRAMING_BYTES)
                            .saturating_add(amortized_compaction_added),
                        // Slot (key included as a bound), record, and the
                        // value's part of the blob rewrite.
                        replaced_bytes: paid_value
                            .saturating_add(PER_PUT_KEY_AND_LENGTHS)
                            .saturating_add(buffer.record_len)
                            .saturating_add(PER_PUT_KEY_AND_LENGTHS)
                            .saturating_add(value_size),
                        removed_bytes: StorageRemovedBytes::NoStorageRemoval,
                    },
                    // The stored element with the largest flags a Merk node
                    // can hold, and the model's records.
                    storage_loaded_bytes: (super::CT_ELEMENT_LOAD_BASE + MERK_BIGGEST_VALUE_SIZE)
                        as u64
                        + buffer.cost.storage_loaded_bytes,
                    hash_node_calls: buffer.cost.hash_node_calls
                        + grovedb_bulk_append_tree::max_amortized_compaction_hashes()
                        + 1,
                    sinsemilla_hash_calls: 0,
                })
            }
            GroveOp::PrivateDocumentStoreInsert { entry } => {
                // Cost of updating parent element in the Merk.
                let item_cost = GroveDb::worst_case_merk_replace_tree(
                    key,
                    TreeType::PrivateDocumentStore(0),
                    in_parent_tree_type,
                    worst_case_layer_element_estimates,
                    propagate,
                    grove_version,
                );
                // A genuine UPPER BOUND over every configuration the type
                // permits, not a typical-case figure: `chunk_power` is
                // validated to 1..=16, so the model is charged at the
                // physical ceiling. This deliberately OVER-estimates smaller
                // configurations — a `chunk_power = 4` store pays the
                // `chunk_power = 16` bound — because the op carries only the
                // entry, not the store's committed config, and the config is
                // not knowable here. Over-estimating is the safe direction
                // for a fee admission bound (an under-estimate makes a
                // legitimate block fail replay). Threading the committed
                // `{entry_size, chunk_power}` into the estimate is the way
                // to tighten this; it needs the op or the layer estimate to
                // carry the config. Caller-supplied element flags have no
                // declared bound in the worst-case paths — charge the
                // largest value a Merk node can store.
                item_cost.add_cost(super::private_document_store_insert_op_cost(
                    entry.len() as u32,
                    super::PHYSICAL_MAX_CHUNK_POWER,
                    MERK_BIGGEST_VALUE_SIZE,
                    super::max_amortized_compaction_added_bytes(),
                ))
            }
            GroveOp::DenseTreeInsert { value } => {
                // Cost of updating parent element in the Merk
                let item_cost = GroveDb::worst_case_merk_replace_tree(
                    key,
                    TreeType::DenseAppendOnlyFixedSizeTree(0),
                    in_parent_tree_type,
                    worst_case_layer_element_estimates,
                    propagate,
                    grove_version,
                );
                // The op carries only the value, not the tree's height, so
                // the bound is taken at the physical ceiling: a full-buffer
                // walk (the GROVE_V1..V3 root recompute, and the one-time
                // catch-up a buffer filled under those versions pays at its
                // first GROVE_V4 insert) plus the GROVE_V4 hash-record
                // maintenance. Over-estimating smaller trees is the safe
                // direction for an admission bound.
                item_cost.add_cost(super::dense_tree_insert_op_cost(
                    value.len() as u32,
                    super::PHYSICAL_MAX_CHUNK_POWER,
                ))
            }
            GroveOp::ReplaceNonMerkTreeRoot { meta, .. } => GroveDb::worst_case_merk_replace_tree(
                key,
                meta.to_tree_type(),
                in_parent_tree_type,
                worst_case_layer_element_estimates,
                propagate,
                grove_version,
            ),
            GroveOp::InsertNonMerkTree {
                flags,
                meta,
                non_counted,
                ..
            } => GroveDb::worst_case_merk_insert_tree(
                key,
                flags,
                meta.to_tree_type(),
                in_parent_tree_type,
                // Non-Merk trees are never sum-bearing, so only the
                // NonCounted wrapper applies.
                if *non_counted { 1 } else { 0 },
                propagate_if_input(),
                grove_version,
            ),
            // KNOWN GAP: this covers only the parent-merk node update that
            // recomputes the indexed element's value_hash; the per-axis
            // secondary Merk work is not charged.
            //
            // The average-case estimator DOES charge it (see
            // `average_case_indexed_secondary_mirror`), deriving the
            // secondary's shape from the primary's `EstimatedLayerInformation`.
            // That is not possible here: `WorstCaseLayerInformation` carries
            // only `MaxElementsNumber` / `NumberOfLevels` — no tree type (so an
            // indexed primary cannot even be identified) and no key/value sizes
            // (so a secondary row cannot be sized). Closing this needs that
            // public type extended, which is a breaking change for callers
            // that construct it. Worst-case fee reservation for indexed-tree
            // ops must not rely on this number until then.
            GroveOp::InsertAggregateIndexedTreeRootKeys { element, .. } => {
                // Insert-side counterpart of the replace arm below. Sized
                // from the CARRIED element's own tree type — the aggregate a
                // worst-case estimate carries is `NoAggregateData`, whose
                // fallback under-sizes an indexed parent. Flags come off the
                // element; indexed elements cannot be wrapped.
                GroveDb::worst_case_merk_insert_tree(
                    key,
                    element.get_flags(),
                    element.tree_type().unwrap_or(TreeType::NormalTree),
                    in_parent_tree_type,
                    0,
                    propagate_if_input(),
                    grove_version,
                )
            }
            GroveOp::ReplaceAggregateIndexedTreeRootKeys {
                primary_aggregate_data,
                ..
            } => GroveDb::worst_case_merk_replace_tree(
                key,
                // Sized as the INDEXED type — see the note on
                // `indexed_parent_tree_type`; the non-indexed type is smaller
                // than the indexed element's own minimum payload.
                primary_aggregate_data
                    .indexed_parent_tree_type()
                    .unwrap_or_else(|| primary_aggregate_data.parent_tree_type()),
                in_parent_tree_type,
                worst_case_layer_element_estimates,
                propagate,
                grove_version,
            ),
        }
    }

    /// Versioned cost of a `CommitmentTreeInsert` op in the worst-case
    /// estimator. Downstream the estimate is an admission bound, so
    /// historical blocks admitted under the legacy numbers must re-validate
    /// identically on replay — the model is dispatched on
    /// `worst_case_commitment_tree_insert`.
    fn worst_case_commitment_tree_insert(
        payload: &[u8],
        key: &KeyInfo,
        in_parent_tree_type: TreeType,
        worst_case_layer_element_estimates: &WorstCaseLayerInformation,
        propagate: bool,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        match grove_version
            .grovedb_versions
            .operations
            .worst_case
            .worst_case_commitment_tree_insert
        {
            0 => Self::worst_case_commitment_tree_insert_v0(
                payload,
                key,
                in_parent_tree_type,
                worst_case_layer_element_estimates,
                propagate,
                grove_version,
            ),
            1 => Self::worst_case_commitment_tree_insert_v1(
                payload,
                key,
                in_parent_tree_type,
                worst_case_layer_element_estimates,
                propagate,
                grove_version,
            ),
            version => Err(Error::VersionError(
                GroveVersionError::UnknownVersionMismatch {
                    method: "worst_case_commitment_tree_insert".to_string(),
                    known_versions: vec![0, 1],
                    received: version,
                },
            ))
            .wrap_with_cost(OperationCost::default()),
        }
    }

    /// Legacy (V1..V3) model: depth-correct Sinsemilla and frontier bounds
    /// but no dense-buffer recompute or epoch compaction. Kept byte-for-byte
    /// for replay of historical admission decisions; unreachable from the
    /// batch estimation path on those versions (keyless ops are skipped
    /// there) but reachable through direct dispatch.
    fn worst_case_commitment_tree_insert_v0(
        payload: &[u8],
        key: &KeyInfo,
        in_parent_tree_type: TreeType,
        worst_case_layer_element_estimates: &WorstCaseLayerInformation,
        propagate: bool,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        let item_cost = GroveDb::worst_case_merk_replace_tree(
            key,
            TreeType::CommitmentTree(0),
            in_parent_tree_type,
            worst_case_layer_element_estimates,
            propagate,
            grove_version,
        );
        use grovedb_costs::storage_cost::{removal::StorageRemovedBytes, StorageCost};
        // 1 (flag) + 8 (position) + 32 (leaf) + 1 (count) + 32*32
        const MAX_FRONTIER_SIZE: u32 = 1066;
        // Buffer entry: cmx (32) + rho (32) + cv_net (32) + payload
        let buffer_entry_size = 96 + payload.len() as u32;
        // 32 (root computation) + 32 (all ommers cascade) = 64
        const MAX_SINSEMILLA_HASHES: u32 = 64;
        // 1 blake3 for the running buffer hash
        const MAX_BLAKE3_HASHES: u32 = 1;
        item_cost.add_cost(OperationCost {
            seek_count: 3, // frontier load + frontier save + buffer write
            storage_cost: StorageCost {
                added_bytes: buffer_entry_size,
                replaced_bytes: MAX_FRONTIER_SIZE,
                removed_bytes: StorageRemovedBytes::NoStorageRemoval,
            },
            storage_loaded_bytes: MAX_FRONTIER_SIZE as u64,
            hash_node_calls: MAX_BLAKE3_HASHES,
            sinsemilla_hash_calls: MAX_SINSEMILLA_HASHES,
        })
    }

    /// V4+ model: in the apply path, preprocessing rewrites the op into
    /// ReplaceNonMerkTreeRoot. The base cost is a tree root key replacement
    /// in the parent Merk; the append work itself (frontier I/O, Sinsemilla
    /// hashing, note write, epoch compaction) is charged by the shared
    /// upper-bound model with constants derived from the frontier depth. The
    /// epoch scale is the PHYSICAL ceiling (2^16, the dense buffer's u16
    /// count limit — no tree beyond it can function): unlike the
    /// average-case paths, `WorstCaseLayerInformation` carries no tree type,
    /// so the tree's actual chunk power cannot be declared here. See
    /// `commitment_tree_insert_op_cost`.
    fn worst_case_commitment_tree_insert_v1(
        payload: &[u8],
        key: &KeyInfo,
        in_parent_tree_type: TreeType,
        worst_case_layer_element_estimates: &WorstCaseLayerInformation,
        propagate: bool,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        GroveDb::worst_case_merk_replace_tree(
            key,
            TreeType::CommitmentTree(0),
            in_parent_tree_type,
            worst_case_layer_element_estimates,
            propagate,
            grove_version,
        )
        .add_cost(super::commitment_tree_insert_op_cost(
            payload.len() as u32,
            super::PHYSICAL_MAX_CHUNK_POWER,
            // Caller-supplied element flags have no declared bound in the
            // worst-case paths — charge the largest value a Merk node can
            // store, consistent with the rest of the worst-case machinery.
            MERK_BIGGEST_VALUE_SIZE,
            // The buffer model grows with the height, the compaction share
            // shrinks with the epoch: each at its own worst.
            super::max_amortized_compaction_added_bytes(),
        ))
    }
}

#[cfg(feature = "engine_generic")]
/// The worst case of the nodes a write rewrites on the way to a key of one
/// Merk, as `grove_version` estimates it. Grove versions 1 to 5 estimate it
/// by `worst_case_merk_propagate`, which takes no version and is what
/// `add_worst_case_merk_propagate_versioned` gives for them.
fn worst_case_propagate_of_a_level(
    layer: &WorstCaseLayerInformation,
    grove_version: &GroveVersion,
) -> CostResult<(), grovedb_merk::Error> {
    let mut cost = OperationCost::default();
    add_worst_case_merk_propagate_versioned(&mut cost, layer, grove_version).wrap_with_cost(cost)
}

#[cfg(feature = "engine_generic")]
/// The most levels a Merk of `layer` can have, or a refusal for a height no
/// Merk can have.
fn most_levels_of(layer: &WorstCaseLayerInformation) -> Result<u32, Error> {
    match layer {
        WorstCaseLayerInformation::MaxElementsNumber(elements) => {
            Ok(grovedb_merk::estimated_costs::most_levels(*elements))
        }
        WorstCaseLayerInformation::NumberOfLevels(levels) => {
            grovedb_merk::estimated_costs::checked_levels(*levels).map_err(Error::MerkError)
        }
    }
}

#[cfg(feature = "engine_generic")]
/// The nodes that the estimate of a level has for one way to the root of a
/// Merk of `levels` levels: five for each level and one, and none for a
/// Merk with no node. That is what version 1 of
/// `add_worst_case_merk_propagate_versioned` counts, which
/// [`worst_case_propagate_of_a_level`] asks. A version of it that counts
/// otherwise is refused here, so that the two stay together.
fn nodes_of_one_way(levels: u32, grove_version: &GroveVersion) -> Result<u64, Error> {
    match grove_version
        .merk_versions
        .worst_case_costs
        .add_worst_case_merk_propagate
    {
        1 => Ok(u64::from(levels) * 5 + u64::from(levels > 0)),
        version => Err(Error::VersionError(
            GroveVersionError::UnknownVersionMismatch {
                method: "worst_case_propagate_of_operations".to_string(),
                known_versions: vec![1],
                received: version,
            },
        )),
    }
}

#[cfg(feature = "engine_generic")]
/// The worst case of the nodes that `operations` operations of one Merk
/// rewrite between them, on a grove version whose writes stop.
///
/// One operation rewrites the nodes of one way to the root of the Merk,
/// which the estimate of a level has: five for each level and one
/// ([`worst_case_propagate_of_a_level`]). Operations at keys far apart
/// share only the top of their ways, so several rewrite at the most that
/// many nodes each, and never more nodes than the Merk has when they are
/// applied: its elements and one for each operation, or for a Merk given
/// by its levels a full tree of them and one for each operation. A node is
/// fetched and put once however many operations pass it.
fn worst_case_propagate_of_operations(
    layer: &WorstCaseLayerInformation,
    operations: usize,
    grove_version: &GroveVersion,
) -> Result<OperationCost, Error> {
    let of_one = worst_case_propagate_of_a_level(layer, grove_version)
        .cost_as_result()
        .map_err(Error::MerkError)?;
    let levels = most_levels_of(layer)?;
    let nodes_of_one = nodes_of_one_way(levels, grove_version)?;
    if nodes_of_one == 0 || operations <= 1 {
        return Ok(of_one);
    }
    let operations = operations as u64;
    let nodes_of_the_merk = match layer {
        WorstCaseLayerInformation::MaxElementsNumber(elements) => {
            u64::from(*elements).saturating_add(operations)
        }
        WorstCaseLayerInformation::NumberOfLevels(levels) if *levels < 63 => {
            ((1u64 << levels) - 1).saturating_add(operations)
        }
        WorstCaseLayerInformation::NumberOfLevels(_) => u64::MAX,
    };
    let nodes = nodes_of_one
        .saturating_mul(operations)
        .min(nodes_of_the_merk)
        .max(nodes_of_one);
    // Every field of the estimate of one way is so much for a node.
    let overflow = || Error::Overflow("overflow for the nodes the operations of a level rewrite");
    let scaled_u32 = |of_one: u32| -> Result<u32, Error> {
        let scaled = u128::from(of_one) * u128::from(nodes) / u128::from(nodes_of_one);
        u32::try_from(scaled).map_err(|_| overflow())
    };
    let scaled_u64 = |of_one: u64| -> Result<u64, Error> {
        let scaled = u128::from(of_one) * u128::from(nodes) / u128::from(nodes_of_one);
        u64::try_from(scaled).map_err(|_| overflow())
    };
    Ok(OperationCost {
        seek_count: scaled_u32(of_one.seek_count)?,
        storage_cost: grovedb_costs::storage_cost::StorageCost {
            added_bytes: scaled_u32(of_one.storage_cost.added_bytes)?,
            replaced_bytes: scaled_u32(of_one.storage_cost.replaced_bytes)?,
            removed_bytes: of_one.storage_cost.removed_bytes,
        },
        storage_loaded_bytes: scaled_u64(of_one.storage_loaded_bytes)?,
        hash_node_calls: scaled_u32(of_one.hash_node_calls)?,
        sinsemilla_hash_calls: scaled_u32(of_one.sinsemilla_hash_calls)?,
    })
}

#[cfg(feature = "engine_generic")]
/// Charge the derived backward-references fan-out at its worst (see the
/// model in `super`): each rewrite is a biggest-node load plus a same-size
/// biggest-node rewrite with the family's hash calls, each resolution a
/// biggest-node load, and each propagation a replay of the layer's merk
/// propagation.
fn add_worst_case_backward_references_fan_out(
    cost: &mut OperationCost,
    fan_out: super::BackwardReferencesFanOut,
    in_parent_tree_type: TreeType,
    worst_case_layer_element_estimates: &WorstCaseLayerInformation,
    grove_version: &GroveVersion,
) -> Result<(), Error> {
    let node_type = in_parent_tree_type.inner_node_type();
    for _ in 0..fan_out.rewrites {
        add_worst_case_get_merk_node(
            cost,
            MERK_BIGGEST_KEY_SIZE,
            MERK_BIGGEST_VALUE_SIZE,
            node_type,
        )
        .map_err(Error::MerkError)?;
        add_cost_case_merk_replace_same_size(
            cost,
            MERK_BIGGEST_KEY_SIZE,
            MERK_BIGGEST_VALUE_SIZE,
            in_parent_tree_type,
        );
        cost.hash_node_calls = cost
            .hash_node_calls
            .saturating_add(super::BACKWARD_REFERENCES_REWRITE_HASH_CALLS);
    }
    for _ in 0..fan_out.resolution_loads {
        add_worst_case_get_merk_node(
            cost,
            MERK_BIGGEST_KEY_SIZE,
            MERK_BIGGEST_VALUE_SIZE,
            node_type,
        )
        .map_err(Error::MerkError)?;
    }
    cost.storage_cost.added_bytes = cost
        .storage_cost
        .added_bytes
        .saturating_add(fan_out.registration_added_bytes);
    for _ in 0..fan_out.propagations {
        worst_case_propagate_of_a_level(worst_case_layer_element_estimates, grove_version)
            .unwrap_add_cost(cost)
            .map_err(Error::MerkError)?;
    }
    // A derived write in a FOREIGN subtree also propagates up the Grove.
    // Per ancestor level (the registration rule bounds every
    // bidirectional-edge position to
    // `MAX_BACKWARD_REFERENCES_GROVE_DEPTH` levels), actual bubbling
    // opens the parent Merk, rewrites the changed tree element, and
    // propagates it THROUGH that Merk to its root — height-dependent
    // work, charged as the declared layer's full worst-case propagation
    // per level. The declared layer must therefore dominate every Merk
    // in the component, ancestor Merks of referrer subtrees included
    // (see the model contract in `super`). The per-level unit is
    // computed once and scaled saturatingly: at full fan-out the true
    // bound exceeds the u32 cost domain, which no real batch can reach.
    let mut level_cost = OperationCost::default();
    // The parent-Merk open (its root node load)…
    add_worst_case_get_merk_node(
        &mut level_cost,
        MERK_BIGGEST_KEY_SIZE,
        MERK_BIGGEST_VALUE_SIZE,
        node_type,
    )
    .map_err(Error::MerkError)?;
    // …the changed tree element's load and layered rewrite…
    add_worst_case_get_merk_node(
        &mut level_cost,
        MERK_BIGGEST_KEY_SIZE,
        MERK_BIGGEST_VALUE_SIZE,
        node_type,
    )
    .map_err(Error::MerkError)?;
    add_cost_case_merk_replace_layered(
        &mut level_cost,
        MERK_BIGGEST_KEY_SIZE,
        MERK_BIGGEST_VALUE_SIZE,
        in_parent_tree_type,
    );
    // …and the in-Merk propagation to that Merk's root.
    worst_case_propagate_of_a_level(worst_case_layer_element_estimates, grove_version)
        .unwrap_add_cost(&mut level_cost)
        .map_err(Error::MerkError)?;
    super::add_saturating_scaled(
        cost,
        &level_cost,
        fan_out.propagations as u64
            * crate::bidirectional_references::MAX_BACKWARD_REFERENCES_GROVE_DEPTH as u64,
    );
    Ok(())
}

#[cfg(feature = "engine_generic")]
/// Cache for subtree paths for worst case scenario costs.
pub(in crate::batch) struct WorstCaseTreeCacheKnownPaths {
    paths: HashMap<KeyInfoPath, WorstCaseLayerInformation>,
    cached_merks: HashSet<KeyInfoPath>,
    /// The rules by which a batch of the grove version that is estimated
    /// carries what it changes.
    rules: PropagationCostModel,
    /// The tree type of each Merk, where the estimate is told them. With
    /// them it stops where a batch of a grove version whose writes stop
    /// does (`docs/lignindb/cost-model.md`, ES2). Without them it cannot
    /// tell where that is, since a write under an indexed tree is carried
    /// up to its primary, and it estimates a batch that carries every
    /// Merk it changes to the root of the grove, on every grove version.
    tree_types: Option<HashMap<KeyInfoPath, TreeType>>,
    /// The primaries of indexed trees whose level was estimated and that
    /// are still to be carried, each by the bytes of its path with its
    /// tree type: a carry of one is sized as an indexed tree.
    indexed_primaries: HashMap<Vec<Vec<u8>>, TreeType>,
    /// What the estimate that is told the tree types has added up so far,
    /// over every level: a sum that does not fit a cost is refused, where
    /// the walk of a batch adds up to the most a field holds and stops.
    estimated: OperationCost,
}

#[cfg(feature = "engine_generic")]
impl WorstCaseTreeCacheKnownPaths {
    /// Updates the cache with the default settings and the given paths
    pub(in crate::batch) fn new_with_worst_case_layer_information(
        paths: HashMap<KeyInfoPath, WorstCaseLayerInformation>,
        grove_version: &GroveVersion,
    ) -> Result<Self, Error> {
        Ok(WorstCaseTreeCacheKnownPaths {
            paths,
            cached_merks: HashSet::default(),
            rules: crate::propagation::rules(grove_version)?,
            tree_types: None,
            indexed_primaries: HashMap::default(),
            estimated: OperationCost::default(),
        })
    }

    /// The cache of an estimate that is told the tree type of each Merk,
    /// and stops where the batch stops. It is of a grove version whose
    /// writes stop.
    pub(in crate::batch) fn new_with_tree_types(
        layers: HashMap<KeyInfoPath, (TreeType, WorstCaseLayerInformation)>,
        grove_version: &GroveVersion,
    ) -> Result<Self, Error> {
        let rules = crate::propagation::rules(grove_version)?;
        if rules.carrier() != Carrier::Finalize {
            return Err(Error::NotSupported(
                "the worst case of a batch with the tree types of its layers is of a grove \
                 version whose writes stop at stop points"
                    .to_owned(),
            ));
        }
        let mut paths = HashMap::with_capacity(layers.len());
        let mut tree_types = HashMap::with_capacity(layers.len());
        for (path, (tree_type, layer)) in layers {
            tree_types.insert(path.clone(), tree_type);
            paths.insert(path, layer);
        }
        Ok(WorstCaseTreeCacheKnownPaths {
            paths,
            cached_merks: HashSet::default(),
            rules,
            tree_types: Some(tree_types),
            indexed_primaries: HashMap::default(),
            estimated: OperationCost::default(),
        })
    }

    /// Counts `part`, which the estimate that is told the tree types hands
    /// to the walk of its batch, into what it has added up, or refuses.
    /// The costs of the operations of a level, of their rows and of the
    /// upkeep of backward references are added up to the most a field
    /// holds, so a field of `part` that is at its most is a sum that did
    /// not fit; and the walk adds the parts the same way, so the total is
    /// kept here, added in full. The estimate that is told no tree type
    /// returns what it adds up, at the most a field holds, as on the grove
    /// versions before.
    fn counted(&mut self, part: &OperationCost) -> Result<(), Error> {
        if self.tree_types.is_none() {
            return Ok(());
        }
        let overflow = || Error::Overflow("overflow for the worst case of a batch");
        let at_its_most = part.seek_count == u32::MAX
            || part.hash_node_calls == u32::MAX
            || part.sinsemilla_hash_calls == u32::MAX
            || part.storage_cost.added_bytes == u32::MAX
            || part.storage_cost.replaced_bytes == u32::MAX
            || part.storage_loaded_bytes == u64::MAX;
        if at_its_most {
            return Err(overflow());
        }
        let total = &mut self.estimated;
        total.seek_count = total
            .seek_count
            .checked_add(part.seek_count)
            .ok_or_else(overflow)?;
        total.hash_node_calls = total
            .hash_node_calls
            .checked_add(part.hash_node_calls)
            .ok_or_else(overflow)?;
        total.sinsemilla_hash_calls = total
            .sinsemilla_hash_calls
            .checked_add(part.sinsemilla_hash_calls)
            .ok_or_else(overflow)?;
        total.storage_loaded_bytes = total
            .storage_loaded_bytes
            .checked_add(part.storage_loaded_bytes)
            .ok_or_else(overflow)?;
        total.storage_cost.added_bytes = total
            .storage_cost
            .added_bytes
            .checked_add(part.storage_cost.added_bytes)
            .ok_or_else(overflow)?;
        total.storage_cost.replaced_bytes = total
            .storage_cost
            .replaced_bytes
            .checked_add(part.storage_cost.replaced_bytes)
            .ok_or_else(overflow)?;
        Ok(())
    }

    /// The tree type of the Merk at `path`, where the estimate is told the
    /// tree types. The root Merk has no host, and is a tree of the plain
    /// kind.
    fn tree_type_at(
        tree_types: &HashMap<KeyInfoPath, TreeType>,
        path: &KeyInfoPath,
    ) -> Result<TreeType, Error> {
        if path.0.is_empty() {
            return Ok(TreeType::NormalTree);
        }
        tree_types.get(path).copied().ok_or_else(|| {
            Error::PathNotFoundInCacheForEstimatedCosts(format!(
                "the layer of a subtree on the path of a write that stops, which says whether \
                 it is the primary of an indexed tree: {}",
                path.0.iter().map(|k| hex::encode(k.as_slice())).join("/")
            ))
        })
    }

    /// The tree type of every subtree on the way to the one at `path`, the
    /// root Merk first and that subtree last (SP5).
    fn merks_on_the_path(
        tree_types: &HashMap<KeyInfoPath, TreeType>,
        path: &KeyInfoPath,
    ) -> Result<Vec<TreeType>, Error> {
        (0..=path.0.len())
            .map(|depth| Self::tree_type_at(tree_types, &KeyInfoPath(path.0[..depth].to_vec())))
            .collect()
    }
}

#[cfg(feature = "engine_generic")]
impl fmt::Debug for WorstCaseTreeCacheKnownPaths {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TreeCacheKnownPaths").finish()
    }
}

#[cfg(feature = "engine_generic")]
impl<G, SR> TreeCache<G, SR> for WorstCaseTreeCacheKnownPaths {
    /// An estimate that is told the tree types stops where the batch
    /// stops. One that is not carries to the root of the grove.
    fn stops_at_stop_points(&self) -> bool {
        self.tree_types.is_some()
    }

    /// ES2, for a tree that keeps its data flat: an append that stops at
    /// its tree is taken out of the level with its own work, and the
    /// element of its tree is the finalize's. Under an indexed tree the
    /// append stays in its level, and is estimated with the carry into its
    /// element, as the batch makes it (SP5).
    fn leave_appended_trees(
        &mut self,
        path: &KeyInfoPath,
        ops_at_path_by_key: &mut BTreeMap<KeyInfo, GroveOp>,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        let mut cost = OperationCost::default();
        let Some(tree_types) = &self.tree_types else {
            return Ok(()).wrap_with_cost(cost);
        };
        let appended: Vec<(KeyInfo, TreeType)> = ops_at_path_by_key
            .iter()
            .filter_map(|(key, op)| match op {
                GroveOp::ReplaceNonMerkTreeRoot { meta, .. } => {
                    Some((key.clone(), meta.to_tree_type()))
                }
                op => op.appended_tree_type().map(|tree| (key.clone(), tree)),
            })
            .collect();
        if appended.is_empty() {
            return Ok(()).wrap_with_cost(cost);
        }
        let on_the_path =
            cost_return_on_error_no_add!(cost, Self::merks_on_the_path(tree_types, path));
        let mut appended_trees: HashSet<Vec<u8>> = HashSet::new();
        // The carries of the trees that do not stop at themselves. They go
        // into the level when every append is out of it: the key of a
        // tree is told apart from the keys the appends are filed under.
        let mut carries: Vec<(KeyInfo, GroveOp)> = Vec::new();
        for (key, tree_type) in appended {
            // SP5: the stop point of the tree, with every subtree above it.
            let mut to_the_tree = on_the_path.clone();
            to_the_tree.push(tree_type);
            let stops_at_the_tree = self.rules.stop_point(&to_the_tree) == path.0.len() + 1;
            // A carry by itself: the finalize's, in full, where the tree
            // stops at itself, and the batch's where it does not.
            if matches!(
                ops_at_path_by_key.get(&key),
                Some(GroveOp::ReplaceNonMerkTreeRoot { .. })
            ) {
                if stops_at_the_tree {
                    ops_at_path_by_key.remove(&key);
                }
                continue;
            }
            let Some(op) = ops_at_path_by_key.remove(&key) else {
                continue;
            };
            // The key an append is filed under for an estimate is as long
            // as the key of its tree.
            let mut tree_path = path.clone();
            tree_path.push(key.clone());
            // What a batch does once for a tree is in the estimate of
            // its first append.
            let tree_key = crate::batch::batch_structure::keyless_op_tree_key(&key)
                .map_or_else(|| key.as_slice().to_vec(), <[u8]>::to_vec);
            let first_of_its_tree = appended_trees.insert(tree_key);
            let own_work = if stops_at_the_tree {
                op.worst_case_append_that_stops(&tree_path, first_of_its_tree, grove_version)
            } else {
                // Under an indexed tree the batch carries the tree into
                // its element, which is an entry whose rows follow it: the
                // carry takes the place of the append in its level, once
                // for a tree however many appends it has. The element is
                // read before the append, in the Merk of this level,
                // which is opened for that read as for any other. That
                // open is the append's, made before the walk of the
                // batch, and the walk opens the Merk again for the carry:
                // the apply opens it twice, and so does the estimate, here
                // and where the level is run.
                if first_of_its_tree {
                    if let Some(carry) = op.carry_of_an_append(None) {
                        carries.push((
                            super::append_that_stops::key_of_the_appended_tree(&key),
                            carry,
                        ));
                    }
                    let host_tree_type =
                        cost_return_on_error_no_add!(cost, Self::tree_type_at(tree_types, path));
                    cost_return_on_error_no_add!(
                        cost,
                        GroveDb::add_worst_case_get_merk_at_path_engine_free(
                            &mut cost,
                            path,
                            host_tree_type,
                            grove_version,
                        )
                    );
                }
                op.worst_case_append_that_is_carried(&tree_path, first_of_its_tree, grove_version)
            };
            let own_work = cost_return_on_error_no_add!(cost, own_work);
            cost_return_on_error_no_add!(
                cost,
                crate::estimated_costs::add_in_full(&mut cost, own_work)
            );
        }
        for (tree_key, carry) in carries {
            ops_at_path_by_key.entry(tree_key).or_insert(carry);
        }
        cost_return_on_error_no_add!(cost, self.counted(&cost));
        Ok(()).wrap_with_cost(cost)
    }

    /// ES2: nothing is added for the stop itself. SP5: a Merk under an
    /// indexed tree is not left, and is carried up to the primary of the
    /// outermost one.
    fn leave_at_stop_point(
        &mut self,
        path: &KeyInfoPath,
        _root: &RootHashKeyAndAggregateData,
        _axes: &Option<Vec<crate::propagation::LeftAxis>>,
    ) -> CostResult<bool, Error> {
        let cost = OperationCost::default();
        let Some(tree_types) = &self.tree_types else {
            return Ok(false).wrap_with_cost(cost);
        };
        let on_the_path =
            cost_return_on_error_no_add!(cost, Self::merks_on_the_path(tree_types, path));
        Ok(self.rules.stop_point(&on_the_path) == path.0.len()).wrap_with_cost(cost)
    }

    /// The primary of an indexed tree is carried as one: with a root for
    /// each of its axes, so that the carry is sized as an indexed tree.
    fn take_cidx_secondary_after_apply(
        &mut self,
        path: &[Vec<u8>],
    ) -> Option<Vec<(u8, grovedb_merk::CryptoHash, Option<Vec<u8>>)>> {
        // By the bytes of the path, as the walk names it: a layer that was
        // declared under a key of the longest length is found so too.
        let tree_type = self.indexed_primaries.remove(path)?;
        Some(
            axes_of_an_indexed_tree(tree_type)
                .iter()
                .map(|axis| (axis.tag(), [0u8; 32], None))
                .collect(),
        )
    }

    fn insert(
        &mut self,
        path: &KeyInfoPath,
        key: &KeyInfo,
        _tree_type: TreeType,
    ) -> CostResult<Option<TreeType>, Error> {
        let mut worst_case_cost = OperationCost::default();
        let mut inserted_path = path.clone();
        inserted_path.push(key.clone());
        // There is no need to pay for getting a merk, because we know the merk to be
        // empty at this point.
        // There is however a hash call that creates the prefix
        worst_case_cost.hash_node_calls += 1;
        self.cached_merks.insert(inserted_path);
        cost_return_on_error_no_add!(worst_case_cost, self.counted(&worst_case_cost));
        Ok(None).wrap_with_cost(worst_case_cost)
    }

    fn get_batch_run_mode(&self) -> BatchRunMode {
        BatchRunMode::WorstCase(self.paths.clone())
    }

    fn execute_ops_on_path(
        &mut self,
        path: &KeyInfoPath,
        ops_at_path_by_key: BTreeMap<KeyInfo, GroveOp>,
        _ops_by_qualified_paths: &BTreeMap<Vec<Vec<u8>>, GroveOp>,
        batch_apply_options: &BatchApplyOptions,
        _flags_update: &mut G,
        _split_removal_bytes: &mut SR,
        grove_version: &GroveVersion,
    ) -> CostResult<RootHashKeyAndAggregateData, Error> {
        let mut cost = OperationCost::default();

        let worst_case_layer_element_estimates = cost_return_on_error_no_add!(
            cost,
            self.paths
                .get(path)
                .ok_or_else(|| Error::PathNotFoundInCacheForEstimatedCosts(format!(
                    "inserting into worst case costs path: {}",
                    path.0.iter().map(|k| hex::encode(k.as_slice())).join("/")
                )))
        );

        // The tree type of the Merk: its own where the estimate is told
        // it, and the plain kind otherwise.
        let in_tree_type = match &self.tree_types {
            Some(tree_types) => {
                cost_return_on_error_no_add!(cost, Self::tree_type_at(tree_types, path))
            }
            None => TreeType::NormalTree,
        };

        // Then we have to get the tree
        if !self.cached_merks.contains(path) {
            cost_return_on_error_no_add!(
                cost,
                GroveDb::add_worst_case_get_merk_at_path_engine_free(
                    &mut cost,
                    path,
                    in_tree_type,
                    grove_version,
                )
            );
            self.cached_merks.insert(path.clone());
        }

        let operations = ops_at_path_by_key.len();
        // The entries of the primary of an indexed tree that the batch
        // touches: each has rows in every axis, which follow it.
        let touched_entries = if in_tree_type.is_indexed_primary() {
            super::append_that_stops::entries_whose_rows_are_written(&ops_at_path_by_key).len()
        } else {
            0
        };

        for (key, op) in ops_at_path_by_key.into_iter() {
            // A flat drop additionally stages a redo record (issue #848);
            // charged here because the record's size depends on the op's
            // full path, which the per-op dispatch below does not see.
            if let GroveOp::DeleteTree(
                tree_type,
                crate::batch::SubelementsDeletionBehavior::DropFlat,
            )
            | GroveOp::DeleteTreeDontCheckForBackwardsReferences(
                tree_type,
                crate::batch::SubelementsDeletionBehavior::DropFlat,
            ) = &op
            {
                if self.tree_types.is_some() {
                    // By itself, and then added in full: the cost of the
                    // operations before it may be at the most a field
                    // holds, and the estimate that is told the tree types
                    // refuses a sum that does not fit.
                    let mut record = OperationCost::default();
                    crate::operations::delete::flat_drop::add_flat_drop_record_put_estimate(
                        &mut record,
                        path,
                        &key,
                        tree_type,
                    );
                    cost_return_on_error_no_add!(
                        cost,
                        crate::estimated_costs::add_in_full(&mut cost, record)
                    );
                } else {
                    // Into the cost of the level itself, as on every grove
                    // version in force: the record counts on from what the
                    // operations before it came to, whatever that is.
                    crate::operations::delete::flat_drop::add_flat_drop_record_put_estimate(
                        &mut cost, path, &key, tree_type,
                    );
                }
            }
            if self.tree_types.is_some() {
                // An element that declares more referrers than an element
                // may is refused before its upkeep is worked out: the
                // upkeep is a sum over what the element declares.
                cost_return_on_error_no_add!(cost, op.referrers_it_declares_can_be_counted());
            }
            cost_return_on_error!(
                &mut cost,
                op.worst_case_cost(
                    path,
                    &key,
                    in_tree_type,
                    worst_case_layer_element_estimates,
                    op.backwards_references(),
                    false,
                    grove_version
                )
            );
            // The look that an option of the batch gives a put, on a grove
            // version whose writes stop.
            cost += super::look_before_a_put::worst_case_look_by_the_option(
                &op,
                &key,
                batch_apply_options,
                self.rules.carrier(),
            );
        }

        if self.tree_types.is_none() {
            // Told no tree type: the nodes of one way to the root of the
            // Merk, however many operations the batch has in it, as on the
            // grove versions before.
            cost_return_on_error!(
                &mut cost,
                worst_case_propagate_of_a_level(worst_case_layer_element_estimates, grove_version)
                    .map_err(Error::MerkError)
            );
            return Ok(([0u8; 32], None, AggregateData::NoAggregateData)).wrap_with_cost(cost);
        }
        // The nodes that the operations of the level rewrite between them.
        let nodes = cost_return_on_error_no_add!(
            cost,
            worst_case_propagate_of_operations(
                worst_case_layer_element_estimates,
                operations,
                grove_version
            )
        );
        cost_return_on_error_no_add!(cost, crate::estimated_costs::add_in_full(&mut cost, nodes));
        if in_tree_type.is_indexed_primary() {
            // The reads of a touched entry before and after, each a walk
            // from the root of the primary to its last level, and its
            // rows in every axis the tree can have.
            let levels = cost_return_on_error_no_add!(
                cost,
                most_levels_of(worst_case_layer_element_estimates)
            );
            // The reads of one entry, by themselves: they are added to a
            // cost that may be at the most a field holds, and a sum that
            // does not fit is refused.
            let mut reads_of_an_entry = OperationCost::default();
            for _ in 0..levels.saturating_mul(2) {
                cost_return_on_error_no_add!(
                    cost,
                    add_worst_case_get_merk_node(
                        &mut reads_of_an_entry,
                        MERK_BIGGEST_KEY_SIZE,
                        MERK_BIGGEST_VALUE_SIZE,
                        in_tree_type.inner_node_type(),
                    )
                    .map_err(Error::MerkError)
                );
            }
            for _ in 0..touched_entries {
                cost_return_on_error_no_add!(
                    cost,
                    crate::estimated_costs::add_in_full(&mut cost, reads_of_an_entry.clone())
                );
                cost_return_on_error!(
                    &mut cost,
                    GroveDb::worst_case_indexed_secondary_mirror(
                        path,
                        in_tree_type,
                        worst_case_layer_element_estimates,
                        grove_version,
                    )
                );
            }
            self.indexed_primaries.insert(path.to_path(), in_tree_type);
        }
        cost_return_on_error_no_add!(cost, self.counted(&cost));
        // An aggregate of the kind of the Merk, so that a carry of it is
        // sized as the tree it is.
        let aggregate = AggregateData::from(in_tree_type.empty_tree_feature_type());
        Ok(([0u8; 32], None, aggregate)).wrap_with_cost(cost)
    }

    fn update_base_merk_root_key(
        &mut self,
        _root_key: Option<Vec<u8>>,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        let mut cost = OperationCost::default();
        cost.seek_count += 1;
        let base_path = KeyInfoPath(vec![]);
        if let Some(_estimated_layer_info) = self.paths.get(&base_path)
            && !self.cached_merks.contains(&base_path)
        {
            // Then we have to get the tree
            cost_return_on_error_no_add!(
                cost,
                GroveDb::add_worst_case_get_merk_at_path_engine_free(
                    &mut cost,
                    &base_path,
                    TreeType::NormalTree,
                    grove_version,
                )
            );
            self.cached_merks.insert(base_path);
        }
        cost_return_on_error_no_add!(cost, self.counted(&cost));
        Ok(()).wrap_with_cost(cost)
    }
}

#[cfg(feature = "engine_generic")]
#[cfg(test)]
mod tests {
    /// The estimator charges the displaced-participant fan-out only for ops
    /// that declare `Check`; these plain-write pins declare none.
    fn dont_check(ops: Vec<QualifiedGroveDbOp>) -> Vec<QualifiedGroveDbOp> {
        ops.into_iter()
            .map(|op| op.dont_check_for_backwards_references())
            .collect()
    }

    use crate::BackwardsReferences;
    use std::collections::HashMap;

    use grovedb_costs::{
        storage_cost::{removal::StorageRemovedBytes::NoStorageRemoval, StorageCost},
        OperationCost,
    };
    #[rustfmt::skip]
    use grovedb_merk::estimated_costs::worst_case_costs::WorstCaseLayerInformation::MaxElementsNumber;
    use grovedb_merk::estimated_costs::worst_case_costs::WorstCaseLayerInformation;
    use grovedb_merk::tree_type::TreeType;
    #[cfg(grovedb_test_engine)]
    use grovedb_version::version::v5::GROVE_V5;
    use grovedb_version::version::GroveVersion;

    #[cfg(grovedb_test_engine)]
    use crate::tests::{common::EMPTY_PATH, make_empty_grovedb};
    use crate::{
        batch::{
            estimated_costs::EstimatedCostsType::WorstCaseCostsType, key_info::KeyInfo, GroveOp,
            KeyInfoPath, NonMerkTreeMeta, QualifiedGroveDbOp, SubelementsDeletionBehavior,
        },
        reference_path::ReferencePathType,
        Element, GroveDb,
    };

    #[cfg(grovedb_test_engine)]
    #[test]
    fn test_batch_root_one_tree_insert_op_worst_case_costs() {
        let grove_version = &GROVE_V5;
        let db = make_empty_grovedb();
        let tx = db.start_transaction();

        let ops = dont_check(vec![QualifiedGroveDbOp::insert_or_replace_op(
            vec![],
            b"key1".to_vec(),
            Element::empty_tree(),
        )]);
        let mut paths = HashMap::new();
        paths.insert(KeyInfoPath(vec![]), MaxElementsNumber(1));
        let worst_case_cost = GroveDb::estimated_case_operations_for_batch(
            WorstCaseCostsType(paths),
            ops.clone(),
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("expected to get worst case costs");

        let cost = db.apply_batch(ops, None, Some(&tx), grove_version).cost;
        assert!(
            worst_case_cost.worse_or_eq_than(&cost),
            "not worse {:?} \n than {:?}",
            worst_case_cost,
            cost
        );
        // because we know the object we are inserting we can know the worst
        // case cost if it doesn't already exist
        assert_eq!(
            cost.storage_cost.added_bytes,
            worst_case_cost.storage_cost.added_bytes
        );

        assert_eq!(
            worst_case_cost,
            OperationCost {
                seek_count: 5,
                storage_cost: StorageCost {
                    added_bytes: 115,
                    replaced_bytes: 65535, // todo: verify
                    removed_bytes: NoStorageRemoval,
                },
                storage_loaded_bytes: 65791,
                hash_node_calls: 8, // todo: verify why
                sinsemilla_hash_calls: 0,
            }
        );
    }

    #[cfg(grovedb_test_engine)]
    #[test]
    fn test_batch_root_one_tree_with_flags_insert_op_worst_case_costs() {
        let grove_version = &GROVE_V5;
        let db = make_empty_grovedb();
        let tx = db.start_transaction();

        let ops = dont_check(vec![QualifiedGroveDbOp::insert_or_replace_op(
            vec![],
            b"key1".to_vec(),
            Element::empty_tree_with_flags(Some(b"cat".to_vec())),
        )]);
        let mut paths = HashMap::new();
        paths.insert(KeyInfoPath(vec![]), MaxElementsNumber(0));
        let worst_case_cost = GroveDb::estimated_case_operations_for_batch(
            WorstCaseCostsType(paths),
            ops.clone(),
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("expected to get worst case costs");

        let cost = db.apply_batch(ops, None, Some(&tx), grove_version).cost;
        assert!(
            worst_case_cost.worse_or_eq_than(&cost),
            "not worse {:?} \n than {:?}",
            worst_case_cost,
            cost
        );
        // because we know the object we are inserting we can know the worst
        // case cost if it doesn't already exist
        assert_eq!(
            cost.storage_cost.added_bytes,
            worst_case_cost.storage_cost.added_bytes
        );

        assert_eq!(
            worst_case_cost,
            OperationCost {
                seek_count: 4,
                storage_cost: StorageCost {
                    added_bytes: 119,
                    replaced_bytes: 0,
                    removed_bytes: NoStorageRemoval,
                },
                storage_loaded_bytes: 0,
                hash_node_calls: 6,
                sinsemilla_hash_calls: 0,
            }
        );
    }

    #[cfg(grovedb_test_engine)]
    #[test]
    fn test_batch_root_one_item_insert_op_worst_case_costs() {
        let grove_version = &GROVE_V5;
        let db = make_empty_grovedb();
        let tx = db.start_transaction();

        let ops = dont_check(vec![QualifiedGroveDbOp::insert_or_replace_op(
            vec![],
            b"key1".to_vec(),
            Element::new_item(b"cat".to_vec()),
        )]);
        let mut paths = HashMap::new();
        paths.insert(KeyInfoPath(vec![]), MaxElementsNumber(0));
        let worst_case_cost = GroveDb::estimated_case_operations_for_batch(
            WorstCaseCostsType(paths),
            ops.clone(),
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("expected to get worst case costs");

        let cost = db.apply_batch(ops, None, Some(&tx), grove_version).cost;
        assert!(
            worst_case_cost.worse_or_eq_than(&cost),
            "not worse {:?} \n than {:?}",
            worst_case_cost,
            cost
        );
        // because we know the object we are inserting we can know the worst
        // case cost if it doesn't already exist
        assert_eq!(
            cost.storage_cost.added_bytes,
            worst_case_cost.storage_cost.added_bytes
        );

        assert_eq!(
            worst_case_cost,
            OperationCost {
                seek_count: 4,
                storage_cost: StorageCost {
                    added_bytes: 149,
                    replaced_bytes: 0,
                    removed_bytes: NoStorageRemoval,
                },
                storage_loaded_bytes: 0,
                hash_node_calls: 4,
                sinsemilla_hash_calls: 0,
            }
        );
    }

    #[cfg(grovedb_test_engine)]
    #[test]
    fn test_batch_root_one_tree_insert_op_under_element_worst_case_costs() {
        let grove_version = &GROVE_V5;
        let db = make_empty_grovedb();
        let tx = db.start_transaction();

        db.insert(
            EMPTY_PATH,
            b"0",
            Element::empty_tree(),
            None,
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("successful root tree leaf insert");

        let ops = dont_check(vec![QualifiedGroveDbOp::insert_or_replace_op(
            vec![],
            b"key1".to_vec(),
            Element::empty_tree(),
        )]);
        let mut paths = HashMap::new();
        paths.insert(KeyInfoPath(vec![]), MaxElementsNumber(u32::MAX));
        let worst_case_cost = GroveDb::estimated_case_operations_for_batch(
            WorstCaseCostsType(paths),
            ops.clone(),
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("expected to get worst case costs");

        let cost = db.apply_batch(ops, None, Some(&tx), grove_version).cost;
        assert!(
            worst_case_cost.worse_or_eq_than(&cost),
            "not worse {:?} \n than {:?}",
            worst_case_cost,
            cost
        );
        // because we know the object we are inserting we can know the worst
        // case cost if it doesn't already exist
        assert_eq!(
            cost.storage_cost.added_bytes,
            worst_case_cost.storage_cost.added_bytes
        );

        assert_eq!(
            worst_case_cost,
            OperationCost {
                seek_count: 38,
                storage_cost: StorageCost {
                    added_bytes: 115,
                    replaced_bytes: 2228190, // todo: verify
                    removed_bytes: NoStorageRemoval,
                },
                storage_loaded_bytes: 2236894,
                hash_node_calls: 74,
                sinsemilla_hash_calls: 0,
            }
        );
    }

    #[cfg(grovedb_test_engine)]
    #[test]
    fn test_batch_root_one_tree_insert_op_in_sub_tree_worst_case_costs() {
        let grove_version = &GROVE_V5;
        let db = make_empty_grovedb();
        let tx = db.start_transaction();

        db.insert(
            EMPTY_PATH,
            b"0",
            Element::empty_tree(),
            None,
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("successful root tree leaf insert");

        let ops = dont_check(vec![QualifiedGroveDbOp::insert_or_replace_op(
            vec![b"0".to_vec()],
            b"key1".to_vec(),
            Element::empty_tree(),
        )]);
        let mut paths = HashMap::new();
        paths.insert(KeyInfoPath(vec![]), MaxElementsNumber(1));
        paths.insert(
            KeyInfoPath(vec![KeyInfo::KnownKey(b"0".to_vec())]),
            MaxElementsNumber(0),
        );
        let worst_case_cost = GroveDb::estimated_case_operations_for_batch(
            WorstCaseCostsType(paths),
            ops.clone(),
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("expected to get worst case costs");

        let cost = db.apply_batch(ops, None, Some(&tx), grove_version).cost;
        assert!(
            worst_case_cost.worse_or_eq_than(&cost),
            "not worse {:?} \n than {:?}",
            worst_case_cost,
            cost
        );

        assert_eq!(
            worst_case_cost,
            OperationCost {
                seek_count: 7,
                storage_cost: StorageCost {
                    added_bytes: 115,
                    replaced_bytes: 81996,
                    removed_bytes: NoStorageRemoval,
                },
                storage_loaded_bytes: 65964,
                hash_node_calls: 266,
                sinsemilla_hash_calls: 0,
            }
        );
    }

    #[cfg(grovedb_test_engine)]
    #[test]
    fn test_batch_worst_case_costs() {
        let grove_version = GroveVersion::latest();
        let db = make_empty_grovedb();
        let tx = db.start_transaction();

        db.insert(
            EMPTY_PATH,
            b"keyb",
            Element::empty_tree(),
            None,
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("successful root tree leaf insert");

        let ops = dont_check(vec![QualifiedGroveDbOp::insert_or_replace_op(
            vec![],
            b"key1".to_vec(),
            Element::empty_tree(),
        )]);
        let mut paths = HashMap::new();
        paths.insert(KeyInfoPath(vec![]), MaxElementsNumber(u32::MAX));
        let worst_case_cost_result = GroveDb::estimated_case_operations_for_batch(
            WorstCaseCostsType(paths),
            ops.clone(),
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        );
        assert!(worst_case_cost_result.value.is_ok());
        let cost = db.apply_batch(ops, None, Some(&tx), grove_version).cost;
        // at the moment we just check the added bytes are the same
        assert_eq!(
            worst_case_cost_result.cost.storage_cost.added_bytes,
            cost.storage_cost.added_bytes
        );
    }

    // ---------------------------------------------------------------
    // Tests for previously uncovered GroveOp match arms in worst_case_cost
    // ---------------------------------------------------------------

    // Approach 1: Tests via estimated_case_operations_for_batch (keyed ops)

    #[test]
    fn test_refresh_reference_worst_case_cost() {
        let grove_version = GroveVersion::latest();
        let ops = dont_check(vec![QualifiedGroveDbOp::refresh_reference_op(
            vec![vec![7]],
            b"ref_key".to_vec(),
            ReferencePathType::AbsolutePathReference(vec![b"target".to_vec()]),
            Some(5),
            None,
            /* non_counted = */ false,
            true,
        )]);
        let mut paths = HashMap::new();
        paths.insert(KeyInfoPath(vec![]), MaxElementsNumber(1));
        paths.insert(
            KeyInfoPath::from_known_owned_path(vec![vec![7]]),
            MaxElementsNumber(100),
        );
        let cost = GroveDb::estimated_case_operations_for_batch(
            WorstCaseCostsType(paths),
            ops,
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("expected worst case costs for refresh reference");
        assert!(cost.seek_count > 0);
        assert!(cost.hash_node_calls > 0);
    }

    #[test]
    fn test_refresh_reference_with_sum_item_worst_case_cost() {
        let grove_version = GroveVersion::latest();
        let ops = dont_check(vec![
            QualifiedGroveDbOp::refresh_reference_with_sum_item_op(
                vec![vec![7]],
                b"ref_key".to_vec(),
                ReferencePathType::AbsolutePathReference(vec![b"target".to_vec()]),
                Some(5),
                42,    // sum_value
                None,  // flags
                false, // non_counted
                true,  // trust_refresh_reference
            ),
        ]);
        let mut paths = HashMap::new();
        paths.insert(KeyInfoPath(vec![]), MaxElementsNumber(1));
        paths.insert(
            KeyInfoPath::from_known_owned_path(vec![vec![7]]),
            MaxElementsNumber(100),
        );
        let cost = GroveDb::estimated_case_operations_for_batch(
            WorstCaseCostsType(paths),
            ops,
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("expected worst case costs for refresh reference with sum item");
        assert!(cost.seek_count > 0);
        assert!(cost.hash_node_calls > 0);
    }

    #[test]
    fn test_refresh_reference_with_sum_item_non_counted_worst_case_cost() {
        // Symmetric to the average-case test: verify the non_counted=true
        // variant's worst-case estimate is at least as large as the
        // bare variant. Before the fix the estimator dropped the
        // NonCounted wrapper byte from the cost model.
        let grove_version = GroveVersion::latest();
        let nc_ops = vec![QualifiedGroveDbOp::refresh_reference_with_sum_item_op(
            vec![vec![7]],
            b"ref_key".to_vec(),
            ReferencePathType::AbsolutePathReference(vec![b"target".to_vec()]),
            Some(5),
            42,
            None,
            /* non_counted = */ true,
            /* trust_refresh_reference = */ true,
        )];
        let bare_ops = vec![QualifiedGroveDbOp::refresh_reference_with_sum_item_op(
            vec![vec![7]],
            b"ref_key".to_vec(),
            ReferencePathType::AbsolutePathReference(vec![b"target".to_vec()]),
            Some(5),
            42,
            None,
            /* non_counted = */ false,
            /* trust_refresh_reference = */ true,
        )];
        let mut paths = HashMap::new();
        paths.insert(KeyInfoPath(vec![]), MaxElementsNumber(1));
        paths.insert(
            KeyInfoPath::from_known_owned_path(vec![vec![7]]),
            MaxElementsNumber(100),
        );
        let nc_cost = GroveDb::estimated_case_operations_for_batch(
            WorstCaseCostsType(paths.clone()),
            nc_ops,
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("expected worst case costs for non-counted refresh");
        let bare_cost = GroveDb::estimated_case_operations_for_batch(
            WorstCaseCostsType(paths),
            bare_ops,
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("expected worst case costs for bare refresh");

        // Strict `>`: NonCounted-wrapped element must be at least one
        // wrapper-discriminant byte larger than the bare variant. The
        // bug we're pinning is an undercount that produces an
        // *identical* estimate, so equality must fail this check.
        assert!(
            nc_cost.storage_cost.added_bytes + nc_cost.storage_cost.replaced_bytes
                > bare_cost.storage_cost.added_bytes + bare_cost.storage_cost.replaced_bytes,
            "non_counted=true cost must be strictly greater than bare cost; nc={:?}, bare={:?}",
            nc_cost,
            bare_cost,
        );
        assert!(nc_cost.seek_count > 0);
        assert!(nc_cost.hash_node_calls > 0);
    }

    #[test]
    fn test_patch_worst_case_cost() {
        let grove_version = GroveVersion::latest();
        let ops = dont_check(vec![QualifiedGroveDbOp::patch_op(
            vec![vec![7]],
            b"patch_key".to_vec(),
            Element::new_item(b"patched_value".to_vec()),
            5,
        )]);
        let mut paths = HashMap::new();
        paths.insert(KeyInfoPath(vec![]), MaxElementsNumber(1));
        paths.insert(
            KeyInfoPath::from_known_owned_path(vec![vec![7]]),
            MaxElementsNumber(100),
        );
        let cost = GroveDb::estimated_case_operations_for_batch(
            WorstCaseCostsType(paths),
            ops,
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("expected worst case costs for patch");
        assert!(cost.seek_count > 0);
        assert!(cost.hash_node_calls > 0);
    }

    #[test]
    fn test_delete_worst_case_cost() {
        let grove_version = GroveVersion::latest();
        let ops = dont_check(vec![QualifiedGroveDbOp::delete_op(
            vec![vec![7]],
            b"del_key".to_vec(),
        )]);
        let mut paths = HashMap::new();
        paths.insert(KeyInfoPath(vec![]), MaxElementsNumber(1));
        paths.insert(
            KeyInfoPath::from_known_owned_path(vec![vec![7]]),
            MaxElementsNumber(100),
        );
        let cost = GroveDb::estimated_case_operations_for_batch(
            WorstCaseCostsType(paths),
            ops,
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("expected worst case costs for delete");
        assert!(cost.seek_count > 0);
    }

    #[test]
    fn test_delete_tree_worst_case_cost() {
        let grove_version = GroveVersion::latest();
        let ops = dont_check(vec![QualifiedGroveDbOp::delete_tree_op(
            vec![vec![7]],
            b"tree_key".to_vec(),
            TreeType::NormalTree,
            SubelementsDeletionBehavior::Error,
        )]);
        let mut paths = HashMap::new();
        paths.insert(KeyInfoPath(vec![]), MaxElementsNumber(1));
        paths.insert(
            KeyInfoPath::from_known_owned_path(vec![vec![7]]),
            MaxElementsNumber(100),
        );
        let cost = GroveDb::estimated_case_operations_for_batch(
            WorstCaseCostsType(paths),
            ops,
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("expected worst case costs for delete tree");
        assert!(cost.seek_count > 0);
    }

    // Approach 2: Direct worst_case_cost() tests (keyless/internal ops)

    #[test]
    fn test_commitment_tree_insert_worst_case_cost_direct() {
        let grove_version = GroveVersion::latest();
        let op = GroveOp::CommitmentTreeInsert {
            cmx: [1u8; 32],
            rho: [2u8; 32],
            cv_net: [3u8; 32],
            payload: vec![0u8; 100],
        };
        let key = KeyInfo::KnownKey(b"tree_key".to_vec());
        let cost = op
            .worst_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                TreeType::NormalTree,
                &MaxElementsNumber(100),
                BackwardsReferences::DontCheck,
                false,
                grove_version,
            )
            .cost_as_result()
            .expect("expected worst case cost for commitment tree insert");
        assert!(cost.seek_count > 0);
        assert!(cost.sinsemilla_hash_calls > 0);
    }

    #[test]
    fn test_commitment_tree_insert_worst_case_cost_with_propagate() {
        let grove_version = GroveVersion::latest();
        let op = GroveOp::CommitmentTreeInsert {
            cmx: [1u8; 32],
            rho: [2u8; 32],
            cv_net: [3u8; 32],
            payload: vec![0u8; 50],
        };
        let key = KeyInfo::KnownKey(b"tree_key".to_vec());
        let cost = op
            .worst_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                TreeType::NormalTree,
                &MaxElementsNumber(100),
                BackwardsReferences::DontCheck,
                true,
                grove_version,
            )
            .cost_as_result()
            .expect("expected worst case cost for commitment tree insert with propagate");
        assert!(cost.seek_count > 0);
        assert!(cost.sinsemilla_hash_calls > 0);
        // propagate adds additional hash calls for merk propagation
        assert!(cost.hash_node_calls > 0);
    }

    #[test]
    fn test_mmr_tree_append_worst_case_cost_direct() {
        let grove_version = GroveVersion::latest();
        let op = GroveOp::MmrTreeAppend {
            value: vec![0u8; 64],
        };
        let key = KeyInfo::KnownKey(b"mmr_key".to_vec());
        let cost = op
            .worst_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                TreeType::NormalTree,
                &MaxElementsNumber(100),
                BackwardsReferences::DontCheck,
                false,
                grove_version,
            )
            .cost_as_result()
            .expect("expected worst case cost for mmr tree append");
        assert!(cost.seek_count > 0);
        assert!(cost.hash_node_calls > 0);
        // MMR append uses blake3, not sinsemilla
        assert_eq!(cost.sinsemilla_hash_calls, 0);
    }

    #[test]
    fn test_bulk_append_worst_case_cost_direct() {
        let grove_version = GroveVersion::latest();
        let op = GroveOp::BulkAppend {
            value: vec![0u8; 128],
        };
        let key = KeyInfo::KnownKey(b"bulk_key".to_vec());
        let cost = op
            .worst_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                TreeType::NormalTree,
                &MaxElementsNumber(100),
                BackwardsReferences::DontCheck,
                false,
                grove_version,
            )
            .cost_as_result()
            .expect("expected worst case cost for bulk append");
        assert!(cost.seek_count > 0);
        assert!(cost.hash_node_calls > 0);
        assert_eq!(cost.sinsemilla_hash_calls, 0);
    }

    #[test]
    fn test_private_document_store_insert_worst_case_cost_direct() {
        let grove_version = GroveVersion::latest();
        let op = GroveOp::PrivateDocumentStoreInsert {
            entry: vec![0u8; 128],
        };
        let key = KeyInfo::KnownKey(b"pds_key".to_vec());
        let cost = op
            .worst_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                TreeType::NormalTree,
                &MaxElementsNumber(100),
                BackwardsReferences::DontCheck,
                false,
                grove_version,
            )
            .cost_as_result()
            .expect("expected worst case cost for private document store insert");
        assert!(cost.seek_count > 0);
        assert!(cost.hash_node_calls > 0);
        // The worst case includes the entry-size-parametrized compaction
        // blob at the physical ceiling — reported as a replacement of the
        // epoch's prepaid entry bytes (GROVE_V4 accounting, issue #822) —
        // plus the per-append slot write and chunk-blob share as added.
        // The fixed model: the entry's slot and blob-rewrite part replaced,
        // its share added; nothing scales with the epoch any more.
        assert!(cost.storage_cost.replaced_bytes >= 2 * 128);
        assert!(cost.storage_cost.replaced_bytes < 128 * 65536);
        assert!(cost.storage_cost.added_bytes > 128);
        // The compaction's read-back is amortized into the model: no
        // epoch-sized seek count any more.
        assert!(cost.seek_count < 65535);
        assert_eq!(cost.sinsemilla_hash_calls, 0);
    }

    #[test]
    fn test_dense_tree_insert_worst_case_cost_direct() {
        let grove_version = GroveVersion::latest();
        let op = GroveOp::DenseTreeInsert {
            value: vec![0u8; 32],
        };
        let key = KeyInfo::KnownKey(b"dense_key".to_vec());
        let cost = op
            .worst_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                TreeType::NormalTree,
                &MaxElementsNumber(100),
                BackwardsReferences::DontCheck,
                false,
                grove_version,
            )
            .cost_as_result()
            .expect("expected worst case cost for dense tree insert");
        assert!(cost.seek_count > 0);
        assert!(cost.hash_node_calls > 0);
        assert_eq!(cost.sinsemilla_hash_calls, 0);
    }

    #[test]
    fn test_replace_non_merk_tree_root_worst_case_cost_direct() {
        let grove_version = GroveVersion::latest();
        let op = GroveOp::ReplaceNonMerkTreeRoot {
            hash: [3u8; 32],
            meta: NonMerkTreeMeta::CommitmentTree {
                total_count: 10,
                chunk_power: 4,
            },
        };
        let key = KeyInfo::KnownKey(b"nmerk_key".to_vec());
        let cost = op
            .worst_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                TreeType::NormalTree,
                &MaxElementsNumber(100),
                BackwardsReferences::DontCheck,
                true,
                grove_version,
            )
            .cost_as_result()
            .expect("expected worst case cost for replace non-merk tree root");
        // With propagation the merk replace tree operation produces seeks
        assert!(cost.seek_count > 0 || cost.hash_node_calls > 0);
    }

    #[test]
    fn test_replace_non_merk_tree_root_mmr_worst_case_cost_direct() {
        let grove_version = GroveVersion::latest();
        let op = GroveOp::ReplaceNonMerkTreeRoot {
            hash: [4u8; 32],
            meta: NonMerkTreeMeta::MmrTree { mmr_size: 100 },
        };
        let key = KeyInfo::KnownKey(b"nmerk_mmr".to_vec());
        let cost = op
            .worst_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                TreeType::NormalTree,
                &MaxElementsNumber(50),
                BackwardsReferences::DontCheck,
                true,
                grove_version,
            )
            .cost_as_result()
            .expect("expected worst case cost for replace non-merk mmr tree root");
        assert!(cost.seek_count > 0);
    }

    #[test]
    fn test_insert_non_merk_tree_worst_case_cost_direct() {
        let grove_version = GroveVersion::latest();
        use grovedb_merk::tree::AggregateData;
        let op = GroveOp::InsertNonMerkTree {
            hash: [5u8; 32],
            root_key: None,
            flags: None,
            aggregate_data: AggregateData::NoAggregateData,
            meta: NonMerkTreeMeta::DenseTree {
                count: 0,
                height: 8,
            },

            non_counted: false,
        };
        let key = KeyInfo::KnownKey(b"new_dense".to_vec());
        let cost = op
            .worst_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                TreeType::NormalTree,
                &MaxElementsNumber(100),
                BackwardsReferences::DontCheck,
                false,
                grove_version,
            )
            .cost_as_result()
            .expect("expected worst case cost for insert non-merk tree");
        assert!(cost.seek_count > 0);
    }

    #[test]
    fn test_insert_non_merk_tree_with_flags_worst_case_cost_direct() {
        let grove_version = GroveVersion::latest();
        use grovedb_merk::tree::AggregateData;
        let op = GroveOp::InsertNonMerkTree {
            hash: [6u8; 32],
            root_key: Some(b"rk".to_vec()),
            flags: Some(b"flag_data".to_vec()),
            aggregate_data: AggregateData::NoAggregateData,
            meta: NonMerkTreeMeta::BulkAppendTree {
                total_count: 0,
                chunk_power: 3,
            },

            non_counted: false,
        };
        let key = KeyInfo::KnownKey(b"new_bulk".to_vec());
        let cost = op
            .worst_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                TreeType::NormalTree,
                &MaxElementsNumber(100),
                BackwardsReferences::DontCheck,
                true,
                grove_version,
            )
            .cost_as_result()
            .expect("expected worst case cost for insert non-merk tree with flags");
        assert!(cost.seek_count > 0);
        assert!(cost.hash_node_calls > 0);
    }

    /// Covers the wrapper-byte accounting in
    /// `GroveOp::InsertTreeWithRootHash::worst_case_cost`. The three
    /// wrapper bits (`non_counted` / `not_summed` /
    /// `not_counted_or_summed`) each prepend one bincode discriminant
    /// byte to the rebuilt tree element; the cost estimator must
    /// include it in `value_len`. Mirror of the average-case test.
    #[test]
    fn test_insert_tree_with_root_hash_wrapper_bits_worst_case_cost_direct() {
        let grove_version = GroveVersion::latest();
        use grovedb_merk::tree::AggregateData;
        let key = KeyInfo::KnownKey(b"merk_key".to_vec());
        let cost_for = |non_counted: bool, not_summed: bool, not_counted_or_summed: bool| {
            let op = GroveOp::InsertTreeWithRootHash {
                hash: [0xAAu8; 32],
                root_key: None,
                flags: None,
                aggregate_data: AggregateData::NoAggregateData,
                non_counted,
                not_summed,
                not_counted_or_summed,
            };
            op.worst_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                TreeType::NormalTree,
                &MaxElementsNumber(100),
                BackwardsReferences::DontCheck,
                false,
                grove_version,
            )
            .cost_as_result()
            .expect("expected worst case cost for InsertTreeWithRootHash")
        };
        let bare = cost_for(false, false, false);
        let nc = cost_for(true, false, false);
        let ns = cost_for(false, true, false);
        let ncs = cost_for(false, false, true);
        assert!(
            nc.storage_cost.added_bytes > bare.storage_cost.added_bytes,
            "non_counted should add wrapper byte; nc={:?}, bare={:?}",
            nc,
            bare,
        );
        assert!(
            ns.storage_cost.added_bytes > bare.storage_cost.added_bytes,
            "not_summed should add wrapper byte; ns={:?}, bare={:?}",
            ns,
            bare,
        );
        assert!(
            ncs.storage_cost.added_bytes > bare.storage_cost.added_bytes,
            "not_counted_or_summed should add wrapper byte; ncs={:?}, bare={:?}",
            ncs,
            bare,
        );
    }

    /// Covers the wrapper-byte accounting in
    /// `GroveOp::InsertNonMerkTree::worst_case_cost`. Non-Merk trees
    /// only carry `non_counted`.
    #[test]
    fn test_insert_non_merk_tree_non_counted_worst_case_cost_direct() {
        let grove_version = GroveVersion::latest();
        use grovedb_merk::tree::AggregateData;
        let key = KeyInfo::KnownKey(b"new_dense".to_vec());
        let cost_for = |non_counted: bool| {
            let op = GroveOp::InsertNonMerkTree {
                hash: [5u8; 32],
                root_key: None,
                flags: None,
                aggregate_data: AggregateData::NoAggregateData,
                meta: NonMerkTreeMeta::DenseTree {
                    count: 0,
                    height: 8,
                },
                non_counted,
            };
            op.worst_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                TreeType::NormalTree,
                &MaxElementsNumber(100),
                BackwardsReferences::DontCheck,
                false,
                grove_version,
            )
            .cost_as_result()
            .expect("expected worst case cost for InsertNonMerkTree")
        };
        let bare = cost_for(false);
        let nc = cost_for(true);
        assert!(
            nc.storage_cost.added_bytes > bare.storage_cost.added_bytes,
            "InsertNonMerkTree non_counted should add wrapper byte; nc={:?}, bare={:?}",
            nc,
            bare,
        );
    }

    #[test]
    fn test_replace_worst_case_cost() {
        let grove_version = GroveVersion::latest();
        let ops = dont_check(vec![QualifiedGroveDbOp::replace_op(
            vec![vec![7]],
            b"key1".to_vec(),
            Element::new_item(b"val".to_vec()),
        )]);
        let mut paths = HashMap::new();
        paths.insert(KeyInfoPath(vec![]), MaxElementsNumber(1));
        paths.insert(
            KeyInfoPath::from_known_owned_path(vec![vec![7]]),
            MaxElementsNumber(100),
        );
        let cost = GroveDb::estimated_case_operations_for_batch(
            WorstCaseCostsType(paths),
            ops,
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("expected worst case costs for replace");
        assert!(cost.seek_count > 0);
        assert!(cost.hash_node_calls > 0);
    }

    /// Covers the `GroveOp::ReplaceAggregateIndexedTreeRootKeys` arm in
    /// `worst_case_cost`. The op is emitted by `execute_ops_on_path` when
    /// a level's path resolves to a Count/ProvableCount-indexed primary
    /// — the worst-case path here just delegates to
    /// `worst_case_merk_replace_tree` with the indexed tree type derived
    /// from the carried `primary_aggregate_data`.
    #[test]
    fn test_replace_aggregate_indexed_tree_root_keys_worst_case_cost_direct() {
        let grove_version = GroveVersion::latest();
        use grovedb_merk::tree::AggregateData;
        let key = KeyInfo::KnownKey(b"agg_idx".to_vec());

        let op_count = GroveOp::ReplaceAggregateIndexedTreeRootKeys {
            primary_hash: [1u8; 32],
            primary_root_key: Some(b"prk".to_vec()),
            primary_aggregate_data: AggregateData::ProvableCount(42),
            axes: vec![(0u8, [2u8; 32], Some(b"srk".to_vec()))],
        };
        let cost_count = op_count
            .worst_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                TreeType::NormalTree,
                &MaxElementsNumber(100),
                BackwardsReferences::DontCheck,
                false,
                grove_version,
            )
            .cost_as_result()
            .expect("expected worst case cost for ReplaceAggregateIndexedTreeRootKeys (Count)");
        assert!(
            cost_count.seek_count > 0
                || cost_count.storage_loaded_bytes > 0
                || cost_count.hash_node_calls > 0,
            "expected non-trivial cost; got {:?}",
            cost_count
        );

        // Also exercise the propagate=true path.
        let op_pcount = GroveOp::ReplaceAggregateIndexedTreeRootKeys {
            primary_hash: [3u8; 32],
            primary_root_key: None,
            primary_aggregate_data: AggregateData::ProvableCount(7),
            axes: vec![(0u8, [4u8; 32], None)],
        };
        let cost_pcount = op_pcount
            .worst_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                TreeType::NormalTree,
                &MaxElementsNumber(100),
                BackwardsReferences::DontCheck,
                true,
                grove_version,
            )
            .cost_as_result()
            .expect(
                "expected worst case cost for ReplaceAggregateIndexedTreeRootKeys (ProvableCount)",
            );
        assert!(
            cost_pcount.seek_count >= cost_count.seek_count
                || cost_pcount.hash_node_calls >= cost_count.hash_node_calls,
            "propagate should not reduce cost below non-propagate baseline; pcount={:?}, \
             count={:?}",
            cost_pcount,
            cost_count,
        );
    }

    /// Replay guarantee: the V1..V3 worst-case CommitmentTreeInsert arm
    /// must keep producing the LEGACY numbers byte-for-byte — 64 Sinsemilla
    /// hashes, a 1066-byte frontier charged as replaced and loaded bytes,
    /// 1 blake3, 3 seeks on top of the parent-node replace, no epoch
    /// compaction — because historical admission bounds were computed with
    /// them. The upper-bound model is gated to V4+
    /// (`worst_case_commitment_tree_insert`).
    #[test]
    fn test_commitment_tree_insert_worst_case_cost_pinned_before_v4() {
        use grovedb_costs::{
            storage_cost::{removal::StorageRemovedBytes::NoStorageRemoval, StorageCost},
            OperationCost,
        };
        use grovedb_version::version::v3::GROVE_V3;
        let grove_version = &GROVE_V3;

        let payload_len: u32 = 216;
        let op = GroveOp::CommitmentTreeInsert {
            cmx: [1u8; 32],
            rho: [2u8; 32],
            cv_net: [3u8; 32],
            payload: vec![0u8; payload_len as usize],
        };
        let key = KeyInfo::KnownKey(b"pool".to_vec());
        let layer_info = MaxElementsNumber(100);

        let arm_cost = op
            .worst_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                TreeType::NormalTree,
                &layer_info,
                BackwardsReferences::DontCheck,
                false,
                grove_version,
            )
            .cost_as_result()
            .expect("expected V3 worst case cost");

        let replace_part = GroveDb::worst_case_merk_replace_tree(
            &key,
            grovedb_merk::tree_type::TreeType::CommitmentTree(0),
            TreeType::NormalTree,
            &layer_info,
            false,
            grove_version,
        )
        .cost_as_result()
        .expect("expected replace-tree part");
        let legacy_flat = OperationCost {
            seek_count: 3,
            storage_cost: StorageCost {
                added_bytes: 96 + payload_len,
                replaced_bytes: 1066,
                removed_bytes: NoStorageRemoval,
            },
            storage_loaded_bytes: 1066,
            hash_node_calls: 1,
            sinsemilla_hash_calls: 64,
        };
        assert_eq!(
            arm_cost,
            replace_part + legacy_flat,
            "V3 worst-case CommitmentTreeInsert output changed — this breaks replay of \
             historical admission bounds",
        );
    }

    /// Boundary test for the saturating epoch arithmetic: a hand-built op
    /// with an oversized payload (the op type is public; the apply path only
    /// rejects wrong-sized payloads later) drives the physical-ceiling epoch
    /// term past u32. The estimate must saturate at u32::MAX — never panic
    /// in debug builds nor wrap in release builds, since a wrapped figure
    /// would silently UNDER-estimate. The epoch term is the compaction
    /// blob, which the V4 accounting reports as replaced (issue #822).
    #[test]
    fn test_commitment_tree_insert_worst_case_cost_oversized_payload_saturates() {
        let grove_version = GroveVersion::latest();
        let op = GroveOp::CommitmentTreeInsert {
            cmx: [1u8; 32],
            rho: [2u8; 32],
            cv_net: [3u8; 32],
            // 2^16 epoch x (96 + 70_000 + 16) bytes ≈ 4.6e9 > u32::MAX.
            payload: vec![0u8; 70_000],
        };
        let key = KeyInfo::KnownKey(b"tree_key".to_vec());
        let cost = op
            .worst_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                TreeType::NormalTree,
                &MaxElementsNumber(100),
                BackwardsReferences::DontCheck,
                false,
                grove_version,
            )
            .cost_as_result()
            .expect("expected worst case cost for oversized payload");
        // The epoch no longer multiplies anything: the compaction is
        // amortized into the per-note model, so the figure is finite and
        // per-note — the u64 sums exist for hand-built payloads only.
        assert!(
            cost.storage_cost.replaced_bytes < u32::MAX,
            "the per-note estimate does not scale with the epoch: {cost:?}",
        );
        assert!(cost.storage_cost.replaced_bytes >= 2 * (96 + 70_000));
        // The per-note added term (slot + blob share + frontier + framing)
        // is epoch-independent and stays far from saturation.
        assert!(
            cost.storage_cost.added_bytes < 1_000_000,
            "added_bytes is per-note, not epoch-scaled: {}",
            cost.storage_cost.added_bytes
        );
    }

    /// Sum-bearing items, each with the plain item its sizing is measured
    /// against: a wrapped item against a plain item in the same wrapper.
    fn sum_bearing_items_with_baselines() -> Vec<(Element, Element)> {
        let flags = Some(vec![1, 2, 3]);
        let non_counted = |element| {
            Element::new_non_counted(element).expect("expected an item to wrap as non-counted")
        };
        let item = || Element::new_item(b"v1".to_vec());
        vec![
            (Element::new_sum_item(-3), item()),
            (Element::new_sum_item_with_flags(-3, flags.clone()), item()),
            (Element::new_item_with_sum_item(b"v1".to_vec(), -3), item()),
            (
                Element::new_item_with_sum_item_with_flags(b"v1".to_vec(), -3, flags),
                item(),
            ),
            (non_counted(Element::new_sum_item(-3)), non_counted(item())),
            (
                non_counted(Element::new_item_with_sum_item(b"v1".to_vec(), -3)),
                non_counted(item()),
            ),
        ]
    }

    /// The worst-case cost of `ops`, described by `paths`.
    fn batch_worst_case_cost(
        paths: HashMap<KeyInfoPath, WorstCaseLayerInformation>,
        ops: Vec<QualifiedGroveDbOp>,
        grove_version: &GroveVersion,
    ) -> OperationCost {
        GroveDb::estimated_case_operations_for_batch(
            WorstCaseCostsType(paths),
            ops,
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("expected to get worst case costs")
    }

    #[cfg(grovedb_test_engine)]
    /// The worst-case and applied costs of inserting `element` at the root of
    /// an empty db, a normal tree.
    fn root_insert_costs(
        element: Element,
        grove_version: &GroveVersion,
    ) -> (OperationCost, OperationCost) {
        let ops = dont_check(vec![QualifiedGroveDbOp::insert_or_replace_op(
            vec![],
            b"k1".to_vec(),
            element,
        )]);
        let mut paths = HashMap::new();
        paths.insert(KeyInfoPath(vec![]), MaxElementsNumber(0));
        let worst_case = batch_worst_case_cost(paths, ops.clone(), grove_version);
        let applied = make_empty_grovedb()
            .apply_batch(ops, None, None, grove_version)
            .cost_as_result()
            .expect("expected to apply batch");
        (worst_case, applied)
    }

    #[cfg(grovedb_test_engine)]
    /// The worst-case and applied costs of a batch writing `element` as the
    /// only child `k1` of a count-sum tree `agg`: inserting it into the empty
    /// tree, or, with `replace`, replacing it with itself.
    fn count_sum_tree_child_costs(
        element: Element,
        replace: bool,
        grove_version: &GroveVersion,
    ) -> (OperationCost, OperationCost) {
        let db = make_empty_grovedb();
        let mut setup = vec![QualifiedGroveDbOp::insert_or_replace_op(
            vec![],
            b"agg".to_vec(),
            Element::empty_count_sum_tree(),
        )];
        if replace {
            setup.push(QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"agg".to_vec()],
                b"k1".to_vec(),
                element.clone(),
            ));
        }
        db.apply_batch(setup, None, None, grove_version)
            .cost_as_result()
            .expect("expected to set up the tree");
        let op = if replace {
            QualifiedGroveDbOp::replace_op(vec![b"agg".to_vec()], b"k1".to_vec(), element)
        } else {
            QualifiedGroveDbOp::insert_or_replace_op(vec![b"agg".to_vec()], b"k1".to_vec(), element)
        };
        let ops = dont_check(vec![op]);
        let mut paths = HashMap::new();
        paths.insert(KeyInfoPath(vec![]), MaxElementsNumber(1));
        paths.insert(
            KeyInfoPath::from_known_owned_path(vec![b"agg".to_vec()]),
            MaxElementsNumber(1),
        );
        let worst_case = batch_worst_case_cost(paths, ops.clone(), grove_version);
        let applied = db
            .apply_batch(ops, None, None, grove_version)
            .cost_as_result()
            .expect("expected to apply batch");
        (worst_case, applied)
    }

    /// Bytes a cost writes, added or replaced: the worst-case replace arms
    /// split them differently (a fixed-size `SumItem` all replaced, any other
    /// element its value added), the total is comparable.
    fn written_bytes(cost: &OperationCost) -> i64 {
        cost.storage_cost.added_bytes as i64 + cost.storage_cost.replaced_bytes as i64
    }

    #[cfg(grovedb_test_engine)]
    /// The apply writes a sum-bearing item with its specialized cost, which
    /// charges the sum value at its fixed 9-byte width. From V4 the worst
    /// case sizes it the same way, so inserting one into a normal tree is
    /// estimated at exactly its applied added bytes, and the estimate covers
    /// the applied cost (`worst_case_sum_item_cost_size`). The wrapped items
    /// only go under a count tree, which `sizing_tracks_actual` covers.
    #[test]
    fn test_batch_sum_bearing_item_insert_worst_case_covers_actual() {
        let grove_version = GroveVersion::latest();
        for (element, _) in sum_bearing_items_with_baselines()
            .into_iter()
            .filter(|(element, _)| !element.is_wrapped())
        {
            let (worst_case, applied) = root_insert_costs(element.clone(), grove_version);
            assert_eq!(
                worst_case.storage_cost.added_bytes, applied.storage_cost.added_bytes,
                "{element}: worst-case added_bytes must be the applied ones",
            );
            assert!(
                worst_case.worse_or_eq_than(&applied),
                "{element}: worst case {worst_case:?} must cover applied {applied:?}",
            );
        }
    }

    #[cfg(grovedb_test_engine)]
    /// The worst-case batch charges every op as if its parent were a normal
    /// tree, so under a count-sum tree its totals are short of the applied
    /// ones whatever the element; the element's own sizing is what can be
    /// compared there. Writing a sum-bearing item rather than a plain one
    /// must raise the worst case by what it raises the apply, wrapped items
    /// included, for an insert (added bytes) and a replace (bytes written).
    /// From V4 both arms size the item by its specialized cost
    /// (`worst_case_sum_item_cost_size`).
    #[test]
    fn test_batch_sum_bearing_item_worst_case_sizing_tracks_actual() {
        let grove_version = &GROVE_V5;
        for (element, baseline) in sum_bearing_items_with_baselines() {
            let (worst_case, applied) =
                count_sum_tree_child_costs(element.clone(), false, grove_version);
            let (baseline_worst_case, baseline_applied) =
                count_sum_tree_child_costs(baseline.clone(), false, grove_version);
            assert_eq!(
                worst_case.storage_cost.added_bytes as i64
                    - baseline_worst_case.storage_cost.added_bytes as i64,
                applied.storage_cost.added_bytes as i64
                    - baseline_applied.storage_cost.added_bytes as i64,
                "{element}: inserting it rather than {baseline} must raise the worst-case \
                 added_bytes as it raises the applied ones",
            );

            let (worst_case, applied) =
                count_sum_tree_child_costs(element.clone(), true, grove_version);
            let (baseline_worst_case, baseline_applied) =
                count_sum_tree_child_costs(baseline.clone(), true, grove_version);
            assert_eq!(
                written_bytes(&worst_case) - written_bytes(&baseline_worst_case),
                written_bytes(&applied) - written_bytes(&baseline_applied),
                "{element}: replacing with it rather than {baseline} must raise the worst-case \
                 bytes written as it raises the applied ones",
            );
        }
    }

    #[cfg(grovedb_test_engine)]
    /// Replay guarantee: before V4 a sum-bearing item is sized by its
    /// serialized size on insert, an `ItemWithSumItem` that way on replace and
    /// a wrapped `SumItem` without its wrapper byte, as historical admission
    /// bounds were computed. Pinned to the figures from before
    /// `worst_case_sum_item_cost_size` existed.
    #[test]
    fn test_batch_sum_bearing_item_worst_case_pinned_before_v4() {
        use grovedb_version::version::v3::GROVE_V3;
        // Per item: (root insert added_bytes, count-sum tree insert
        // added_bytes, count-sum tree replace bytes written); the wrapped
        // items have no root insert.
        let pinned = [
            (Some(142), 142, 147_683),
            (Some(146), 146, 147_687),
            (Some(145), 145, 147_678),
            (Some(149), 149, 147_682),
            (None, 143, 147_683),
            (None, 146, 147_679),
        ];
        for ((element, _), (root_added, added, written)) in
            sum_bearing_items_with_baselines().into_iter().zip(pinned)
        {
            if let Some(root_added) = root_added {
                let (worst_case, _) = root_insert_costs(element.clone(), &GROVE_V3);
                assert_eq!(
                    worst_case.storage_cost.added_bytes, root_added,
                    "{element}: V3 root insert worst case must not move",
                );
            }
            let (worst_case, _) = count_sum_tree_child_costs(element.clone(), false, &GROVE_V3);
            assert_eq!(
                worst_case.storage_cost.added_bytes, added,
                "{element}: V3 insert worst case must not move",
            );
            let (worst_case, _) = count_sum_tree_child_costs(element.clone(), true, &GROVE_V3);
            assert_eq!(
                written_bytes(&worst_case),
                written,
                "{element}: V3 replace worst case must not move",
            );
        }
    }

    #[test]
    fn test_worst_case_sum_item_cost_size_unknown_version_is_refused() {
        use grovedb_version::version::v4::GROVE_V4;

        let mut unknown = GROVE_V4.clone();
        unknown
            .grovedb_versions
            .operations
            .worst_case
            .worst_case_sum_item_cost_size = 9;
        let insert = QualifiedGroveDbOp::insert_or_replace_op(
            vec![],
            b"k1".to_vec(),
            Element::new_sum_item(-3),
        );
        let replace =
            QualifiedGroveDbOp::replace_op(vec![], b"k1".to_vec(), Element::new_sum_item(-3));
        for op in [insert, replace] {
            let mut paths = HashMap::new();
            paths.insert(KeyInfoPath(vec![]), MaxElementsNumber(1));
            let result = GroveDb::estimated_case_operations_for_batch(
                WorstCaseCostsType(paths),
                dont_check(vec![op]),
                None,
                |_cost, _old_flags, _new_flags| Ok(false),
                |_flags, _removed_key_bytes, _removed_value_bytes| {
                    Ok((NoStorageRemoval, NoStorageRemoval))
                },
                &unknown,
            )
            .cost_as_result();
            match result {
                Err(crate::Error::VersionError(
                    grovedb_version::error::GroveVersionError::UnknownVersionMismatch {
                        method,
                        known_versions,
                        received,
                    },
                )) => {
                    assert_eq!(method, "worst_case_sum_item_cost_size");
                    assert_eq!(known_versions, vec![0, 1]);
                    assert_eq!(received, 9);
                }
                other => panic!("expected an unknown version error, got {other:?}"),
            }
        }
    }
}
