//! Average case costs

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
use grovedb_merk::estimated_costs::average_case_costs::{
    add_average_case_get_merk_node, add_average_case_merk_has_value, average_case_merk_propagate,
    EstimatedLayerInformation,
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
use integer_encoding::VarInt;
#[cfg(feature = "engine_generic")]
use itertools::Itertools;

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
    /// Get the estimated average case cost of the op. Calls a lower level
    /// function to calculate the estimate based on the type of op. Returns
    /// CostResult.
    fn average_case_cost(
        &self,
        // The op's own path: sizes the inverted-registration growth bound
        // (every `invert()` output is built from the origin's qualified
        // path).
        path: &KeyInfoPath,
        key: &KeyInfo,
        layer_element_estimates: &EstimatedLayerInformation,
        // The declared chunk power of the append-only tree this op targets
        // — a `CommitmentTreeInsert`'s commitment tree or a
        // `PrivateDocumentStoreInsert`'s store — read from that tree's own
        // layer in the estimation paths. Both types size their dense-recompute
        // and compaction terms by `2^chunk_power`, which the op itself does
        // not carry. Ignored by every other op type.
        append_tree_chunk_power: Option<u8>,
        // The op's own declaration about the value it displaces: participant
        // payloads charge the derived fan-out on GROVE_V4+ regardless, and a
        // plain write or delete charges the displaced-state bound only when
        // it declares `Check`.
        backwards_references: BackwardsReferences,
        propagate: bool,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        let in_tree_type = layer_element_estimates.tree_type;
        let propagate_if_input = || {
            if propagate {
                Some(layer_element_estimates)
            } else {
                None
            }
        };
        let fan_out_version = grove_version
            .grovedb_versions
            .operations
            .average_case
            .average_case_backward_references_fan_out;
        // The derived fan-out charged on top of an op's own model, per the
        // documented shape (see the model in `super`). `None` when the op
        // triggers no bookkeeping or the flag/version leaves it inactive.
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
                    Some(super::BackwardReferencesFanOut::average_reference(
                        entry_bound,
                    ))
                }
                // A backward-references ITEM write carries its own referrer
                // capacity (the apply path refuses it unless the carried-over
                // referrers fit), so the typical shape is capped by what it
                // declares.
                Some(
                    element @ (Element::ItemWithBackwardsReferences(..)
                    | Element::SumItemWithBackwardsReferences(..)
                    | Element::ItemWithSumItemWithBackwardsReferences(..)),
                ) => Some(super::BackwardReferencesFanOut::average_item_with_capacity(
                    element.max_incoming_references().unwrap_or(0),
                )),
                // A plain write or delete can only owe maintenance for the
                // participant it displaces, and the estimator cannot see
                // stored state: charge that bound only when the op declares
                // the displaced value may be a participant.
                Some(_) | None => backwards_references
                    .should_check()
                    .then(super::BackwardReferencesFanOut::average_item),
            }
        };
        let with_fan_out = |base: CostResult<(), Error>,
                            fan_out: Option<super::BackwardReferencesFanOut>|
         -> CostResult<(), Error> {
            let Some(fan_out) = fan_out else { return base };
            let mut extra = OperationCost::default();
            match add_average_case_backward_references_fan_out(
                &mut extra,
                fan_out,
                layer_element_estimates,
                grove_version,
            ) {
                Ok(()) => base.add_cost(extra),
                Err(e) => Err(e).wrap_with_cost(extra),
            }
        };
        // The flagged apply path probes a deleted tree's child subtree for
        // emptiness (a merk open and its root read) before admitting the
        // deletion — charged whenever the fan-out is active.
        // How long the keys of the layer are taken to be, by the rule of
        // the grove version.
        let key_width = match crate::estimated_costs::layer_key_size_of_a_batch(
            &layer_element_estimates.estimated_layer_sizes,
            grove_version,
        ) {
            Ok(key_width) => key_width,
            Err(e) => return Err(e).wrap_with_cost(OperationCost::default()),
        };
        let flagged_delete_probe = || {
            let mut probe = OperationCost::default();
            if fan_out_version != 0 && backwards_references.should_check() {
                let node_value_size = layer_element_estimates
                    .estimated_layer_sizes
                    .value_with_feature_and_flags_size(grove_version)
                    .unwrap_or(0);
                for _ in 0..2 {
                    let _ = add_average_case_get_merk_node(
                        &mut probe,
                        key_width,
                        node_value_size,
                        layer_element_estimates.tree_type.inner_node_type(),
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
                GroveDb::average_case_merk_replace_element(
                    key,
                    element,
                    in_tree_type,
                    propagate_if_input(),
                    grove_version,
                )
                .add_cost(combine_cost)
            }
            GroveOp::ReplaceTreeRootKey { aggregate_data, .. } => {
                GroveDb::average_case_merk_replace_tree(
                    key,
                    layer_element_estimates,
                    aggregate_data.parent_tree_type(),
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
            } => GroveDb::average_case_merk_insert_tree(
                key,
                flags,
                aggregate_data.parent_tree_type(),
                in_tree_type,
                // Account for the wrapper byte if the op rebuilds the
                // tree as `NonCounted(...)`, `NotSummed(...)`, or
                // `NotCountedOrSummed(...)`. They share the same +1
                // discriminant overhead and are mutually exclusive on
                // the rebuilt element.
                super::wrapper_overhead_for(*non_counted, *not_summed, *not_counted_or_summed),
                propagate_if_input(),
                grove_version,
            ),
            GroveOp::InsertOrReplace { element }
            | GroveOp::InsertOrReplaceDontCheckForBackwardsReferences { element }
            | GroveOp::InsertWithKnownToNotAlreadyExist { element } => with_fan_out(
                GroveDb::average_case_merk_insert_element(
                    key,
                    element,
                    in_tree_type,
                    propagate_if_input(),
                    grove_version,
                ),
                backward_references_fan_out(Some(element)),
            ),
            GroveOp::InsertIfNotExists { element, .. } => {
                // Same insert cost as InsertWithKnownToNotAlreadyExist, plus an
                // additional seek to check whether the key already exists.
                let estimated_element_size = match element.serialized_size(grove_version) {
                    Ok(size) => size as u32,
                    Err(e) => {
                        return Err(Error::InternalError(format!(
                            "unable to estimate element size: {e}"
                        )))
                        .wrap_with_cost(OperationCost::default())
                    }
                };
                let mut has_cost = OperationCost::default();
                add_average_case_merk_has_value(
                    &mut has_cost,
                    key.max_length() as u32,
                    estimated_element_size,
                );
                with_fan_out(
                    GroveDb::average_case_merk_insert_element(
                        key,
                        element,
                        in_tree_type,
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
                // Build the element shape the apply path will write,
                // so the cost estimator includes any wrapper byte.
                // Untrusted modes that preserve the on-disk sum use
                // 0 as the cost-only stand-in (actual on-disk sum is
                // not knowable here without a disk read; the wrapper
                // byte is what matters for the estimate).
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
                GroveDb::average_case_merk_replace_element(
                    key,
                    &element,
                    in_tree_type,
                    propagate_if_input(),
                    grove_version,
                )
            }
            GroveOp::Replace { element }
            | GroveOp::ReplaceDontCheckForBackwardsReferences { element } => with_fan_out(
                GroveDb::average_case_merk_replace_element(
                    key,
                    element,
                    in_tree_type,
                    propagate_if_input(),
                    grove_version,
                ),
                backward_references_fan_out(Some(element)),
            ),
            GroveOp::Patch {
                element,
                change_in_bytes,
            }
            | GroveOp::PatchDontCheckForBackwardsReferences {
                element,
                change_in_bytes,
            } => with_fan_out(
                GroveDb::average_case_merk_patch_element(
                    key,
                    element,
                    *change_in_bytes,
                    in_tree_type,
                    propagate_if_input(),
                    grove_version,
                ),
                backward_references_fan_out(Some(element)),
            ),
            GroveOp::Delete | GroveOp::DeleteDontCheckForBackwardsReferences => with_fan_out(
                GroveDb::average_case_merk_delete_element(
                    key,
                    layer_element_estimates,
                    propagate,
                    grove_version,
                ),
                backward_references_fan_out(None),
            )
            .add_cost(flagged_delete_probe()),
            GroveOp::DeleteTree(tree_type, _)
            | GroveOp::DeleteTreeDontCheckForBackwardsReferences(tree_type, _) => with_fan_out(
                GroveDb::average_case_merk_delete_tree(
                    key,
                    *tree_type,
                    layer_element_estimates,
                    propagate,
                    grove_version,
                ),
                backward_references_fan_out(None),
            )
            .add_cost(flagged_delete_probe()),
            GroveOp::CommitmentTreeInsert { payload, .. } => {
                Self::average_case_commitment_tree_insert(
                    payload,
                    key,
                    layer_element_estimates,
                    append_tree_chunk_power,
                    propagate,
                    grove_version,
                )
            }
            GroveOp::MmrTreeAppend { value } => {
                // Cost of updating parent element in the Merk
                let item_cost = GroveDb::average_case_merk_replace_tree(
                    key,
                    layer_element_estimates,
                    TreeType::MmrTree,
                    propagate,
                    grove_version,
                );
                // Additional cost: MMR node I/O in data storage.
                // push() writes 1 leaf + trailing_ones(leaf_count) internal
                // nodes. Average trailing_ones ≈ 1, so ~2 writes + 1 sibling
                // read for merging.
                use grovedb_costs::storage_cost::{removal::StorageRemovedBytes, StorageCost};
                // Internal node: 33 bytes (1 flag + 32 hash)
                const INTERNAL_NODE_SIZE: u32 = 33;
                // Leaf node: 37 + value_len (1 flag + 32 hash + 4 length + value)
                let leaf_node_size = 37 + value.len() as u32;
                // hash_count_for_push = 1 + trailing_ones. Average ≈ 2.
                const AVG_HASH_CALLS: u32 = 2;
                // Average writes: 2 (1 leaf + 1 internal merge). Reads: 1 sibling.
                const AVG_INTERNAL_WRITES: u32 = 1;
                const AVG_READS: u32 = 1;
                item_cost.add_cost(OperationCost {
                    seek_count: 1 + AVG_INTERNAL_WRITES + AVG_READS,
                    storage_cost: StorageCost {
                        added_bytes: leaf_node_size + INTERNAL_NODE_SIZE * AVG_INTERNAL_WRITES,
                        replaced_bytes: 0,
                        removed_bytes: StorageRemovedBytes::NoStorageRemoval,
                    },
                    storage_loaded_bytes: (INTERNAL_NODE_SIZE * AVG_READS) as u64,
                    hash_node_calls: AVG_HASH_CALLS,
                    sinsemilla_hash_calls: 0,
                })
            }
            GroveOp::BulkAppend { value } => {
                // Cost of updating parent element in the Merk
                let item_cost = GroveDb::average_case_merk_replace_tree(
                    key,
                    layer_element_estimates,
                    TreeType::BulkAppendTree(0),
                    propagate,
                    grove_version,
                );
                use grovedb_costs::storage_cost::{removal::StorageRemovedBytes, StorageCost};
                let entry_size = value.len() as u32;
                // The fixed per-append model (GROVE_V4 accounting, issue
                // #822): the value's chunk-blob share plus its share of the
                // blob framing and MMR nodes as added storage; its buffer
                // slot, path record and blob-rewrite part as churn; the
                // buffer's root-maintenance model and one amortized
                // compaction blake3 — at the tree's epoch scale when its own
                // layer is declared with `TreeType::BulkAppendTree(chunk_power)`,
                // at the physical ceiling otherwise.
                let chunk_power =
                    append_tree_chunk_power.unwrap_or(super::PHYSICAL_MAX_CHUNK_POWER);
                let paid_entry = entry_size.saturating_add(entry_size.required_space() as u32);
                let buffer = super::dense_buffer_model(chunk_power);
                // The compaction share shrinks with the epoch, so an
                // undeclared layer takes the largest share (epoch 2), not the
                // ceiling epoch's.
                let (amortized_compaction_added, amortized_compaction_hashes, amortized_seeks) =
                    match append_tree_chunk_power {
                        Some(chunk_power) => (
                            grovedb_bulk_append_tree::amortized_compaction_added_bytes(
                                1u64 << chunk_power.min(16) as u32,
                            ),
                            grovedb_bulk_append_tree::amortized_compaction_hashes(chunk_power),
                            grovedb_bulk_append_tree::amortized_compaction_seeks(chunk_power),
                        ),
                        None => (
                            super::max_amortized_compaction_added_bytes(),
                            grovedb_bulk_append_tree::max_amortized_compaction_hashes(),
                            grovedb_bulk_append_tree::max_amortized_compaction_seeks(),
                        ),
                    };
                // The preprocessing read of the stored element loads its
                // caller-supplied flags too; bound them with the parent
                // layer's declared flags size — the same metadata the
                // parent-node replace above uses.
                let element_flags_load_bound = match layer_element_estimates
                    .estimated_layer_sizes
                    .layered_flags_size()
                {
                    Ok(flags_size) => flags_size
                        .map(|f| f + f.required_space() as u32)
                        .unwrap_or_default(),
                    Err(e) => {
                        return Err(Error::MerkError(e)).wrap_with_cost(OperationCost::default())
                    }
                };
                let record_put = buffer
                    .record_len
                    .saturating_add(buffer.record_len.required_space() as u32);
                item_cost.add_cost(OperationCost {
                    // The stored element read by preprocessing + 1 buffer
                    // entry write + 1 path record write + the buffer model's
                    // record reads + the compaction's commit-time puts
                    // amortized over the epoch.
                    seek_count: 3u32
                        .saturating_add(buffer.cost.seek_count)
                        .saturating_add(amortized_seeks),
                    storage_cost: StorageCost {
                        // Chunk-blob share + the variable format's per-entry
                        // prefix (a generic bulk tree declares no entry
                        // size) + amortized framing and MMR node.
                        added_bytes: entry_size
                            .saturating_add(grovedb_bulk_append_tree::VARIABLE_ENTRY_FRAMING_BYTES)
                            .saturating_add(amortized_compaction_added),
                        // Slot and record (churn) + the value's part of the
                        // blob rewrite.
                        replaced_bytes: paid_entry
                            .saturating_add(record_put)
                            .saturating_add(entry_size),
                        removed_bytes: StorageRemovedBytes::NoStorageRemoval,
                    },
                    // The stored element (fixed fields + Merk framing, with
                    // the flags bound) read by preprocessing, and the buffer
                    // model's records.
                    storage_loaded_bytes: (super::CT_ELEMENT_LOAD_BASE + element_flags_load_bound)
                        as u64
                        + buffer.cost.storage_loaded_bytes,
                    // The buffer model, the amortized compaction, and the
                    // state root.
                    hash_node_calls: buffer
                        .cost
                        .hash_node_calls
                        .saturating_add(amortized_compaction_hashes)
                        .saturating_add(1),
                    sinsemilla_hash_calls: 0,
                })
            }
            GroveOp::PrivateDocumentStoreInsert { entry } => {
                // The record-maintenance and compaction terms scale with
                // `2^chunk_power`, which the op does not carry, so the
                // store's own layer MUST be declared with
                // `TreeType::PrivateDocumentStore(chunk_power)` — the same
                // declare-your-layers contract `CommitmentTreeInsert`
                // follows. A silent fallback would either under-bound or
                // grotesquely over-reserve; both are worse than a loud error
                // at integration time.
                let Some(chunk_power) = append_tree_chunk_power else {
                    return Err(Error::PathNotFoundInCacheForEstimatedCosts(
                        "PrivateDocumentStoreInsert estimation requires the store's own layer \
                         declared with TreeType::PrivateDocumentStore(chunk_power) in the \
                         estimated layer information"
                            .to_string(),
                    ))
                    .wrap_with_cost(OperationCost::default());
                };
                // The preprocessing read of the stored element loads its
                // caller-supplied flags too; bound them with the parent
                // layer's declared flags size — the same metadata the
                // parent-node replace below uses.
                let element_flags_load_bound = match layer_element_estimates
                    .estimated_layer_sizes
                    .layered_flags_size()
                {
                    Ok(flags_size) => flags_size
                        .map(|f| f + f.required_space() as u32)
                        .unwrap_or_default(),
                    Err(e) => {
                        return Err(Error::MerkError(e)).wrap_with_cost(OperationCost::default())
                    }
                };
                let item_cost = GroveDb::average_case_merk_replace_tree(
                    key,
                    layer_element_estimates,
                    TreeType::PrivateDocumentStore(chunk_power),
                    propagate,
                    grove_version,
                );
                // `entry.len()` IS the store's committed entry size — the
                // append path rejects any other length — so the byte terms
                // need no separate declaration. An upper bound at the
                // declared epoch scale, shared with the worst-case arm.
                item_cost.add_cost(super::private_document_store_insert_op_cost(
                    entry.len() as u32,
                    chunk_power,
                    element_flags_load_bound,
                    grovedb_bulk_append_tree::amortized_compaction_added_bytes(1u64 << chunk_power),
                ))
            }

            GroveOp::DenseTreeInsert { value } => {
                // Cost of updating parent element in the Merk
                let item_cost = GroveDb::average_case_merk_replace_tree(
                    key,
                    layer_element_estimates,
                    TreeType::DenseAppendOnlyFixedSizeTree(0),
                    propagate,
                    grove_version,
                );
                // A bound at the tree's declared height
                // (`TreeType::DenseAppendOnlyFixedSizeTree(height)` on its
                // own layer) — a full-buffer walk (the GROVE_V1..V3 root
                // recompute, and the one-time catch-up a buffer filled under
                // those versions pays at its first GROVE_V4 insert) plus the
                // GROVE_V4 hash-record maintenance; at the physical ceiling
                // when the layer is not declared.
                item_cost.add_cost(super::dense_tree_insert_op_cost(
                    value.len() as u32,
                    append_tree_chunk_power.unwrap_or(super::PHYSICAL_MAX_CHUNK_POWER),
                ))
            }
            GroveOp::ReplaceNonMerkTreeRoot { meta, .. } => {
                GroveDb::average_case_merk_replace_tree(
                    key,
                    layer_element_estimates,
                    meta.to_tree_type(),
                    propagate,
                    grove_version,
                )
            }
            GroveOp::InsertNonMerkTree {
                flags,
                meta,
                non_counted,
                ..
            } => GroveDb::average_case_merk_insert_tree(
                key,
                flags,
                meta.to_tree_type(),
                in_tree_type,
                // `InsertNonMerkTree` only carries `non_counted` (the
                // four non-Merk tree types are never sum-bearing, so
                // `NotSummed` / `NotCountedOrSummed` can't apply).
                if *non_counted { 1 } else { 0 },
                propagate_if_input(),
                grove_version,
            ),
            GroveOp::InsertAggregateIndexedTreeRootKeys { element, .. } => {
                // Insert-side counterpart of the replace arm below. The tree
                // type comes from the CARRIED element, not the aggregate: the
                // estimated execute returns `NoAggregateData`, whose
                // aggregate-derived fallback is NormalTree (cost size 3) —
                // 25 bytes under a PCPSIT's 28, which the fresh-path
                // ≥-actual contract test caught. Flags come off the element;
                // indexed elements cannot be wrapped, so no wrapper overhead.
                GroveDb::average_case_merk_insert_tree(
                    key,
                    element.get_flags(),
                    element.tree_type().unwrap_or(TreeType::NormalTree),
                    in_tree_type,
                    0,
                    propagate_if_input(),
                    grove_version,
                )
            }
            GroveOp::ReplaceAggregateIndexedTreeRootKeys {
                primary_aggregate_data,
                ..
            } => {
                // The parent-merk node update that recomputes the indexed
                // element's value_hash. The per-axis secondary Merk work is
                // charged at the PRIMARY's own level in `execute_ops_on_path`,
                // where the primary's layer information is in scope.
                //
                // The node must be sized as the INDEXED type: an indexed
                // element serializes its per-axis secondary state, so the
                // non-indexed type `parent_tree_type()` yields is smaller than
                // the element's own minimum payload. The fallback covers only
                // hand-built ops carrying a non-indexed aggregate, which
                // `execute_ops_on_path` never emits.
                GroveDb::average_case_merk_replace_tree(
                    key,
                    layer_element_estimates,
                    primary_aggregate_data
                        .indexed_parent_tree_type()
                        .unwrap_or_else(|| primary_aggregate_data.parent_tree_type()),
                    propagate,
                    grove_version,
                )
            }
        }
    }

    /// Versioned cost of a `CommitmentTreeInsert` op in the average-case
    /// estimator. Downstream the estimate is an admission bound, so
    /// historical blocks admitted under the legacy numbers must re-validate
    /// identically on replay — the model is dispatched on
    /// `average_case_commitment_tree_insert`.
    fn average_case_commitment_tree_insert(
        payload: &[u8],
        key: &KeyInfo,
        layer_element_estimates: &EstimatedLayerInformation,
        append_tree_chunk_power: Option<u8>,
        propagate: bool,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        match grove_version
            .grovedb_versions
            .operations
            .average_case
            .average_case_commitment_tree_insert
        {
            0 => Self::average_case_commitment_tree_insert_v0(
                payload,
                key,
                layer_element_estimates,
                propagate,
                grove_version,
            ),
            1 => Self::average_case_commitment_tree_insert_v1(
                payload,
                key,
                layer_element_estimates,
                append_tree_chunk_power,
                propagate,
                grove_version,
            ),
            version => Err(Error::VersionError(
                GroveVersionError::UnknownVersionMismatch {
                    method: "average_case_commitment_tree_insert".to_string(),
                    known_versions: vec![0, 1],
                    received: version,
                },
            ))
            .wrap_with_cost(OperationCost::default()),
        }
    }

    /// Legacy (V1..V3) model: averages, NOT upper bounds. Kept byte-for-byte
    /// for replay of historical admission decisions; unreachable from the
    /// batch estimation path on those versions (keyless ops are skipped
    /// there) but reachable through direct dispatch.
    fn average_case_commitment_tree_insert_v0(
        payload: &[u8],
        key: &KeyInfo,
        layer_element_estimates: &EstimatedLayerInformation,
        propagate: bool,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        let item_cost = GroveDb::average_case_merk_replace_tree(
            key,
            layer_element_estimates,
            TreeType::CommitmentTree(0),
            propagate,
            grove_version,
        );
        use grovedb_costs::storage_cost::{removal::StorageRemovedBytes, StorageCost};
        // Average frontier size with ~16 ommers:
        // 1 (flag) + 8 (position) + 32 (leaf) + 1 (count) + 16*32
        const AVG_FRONTIER_SIZE: u32 = 554;
        // Buffer entry: cmx (32) + rho (32) + cv_net (32) + payload
        let buffer_entry_size = 96 + payload.len() as u32;
        // 32 (root computation) + 1 (avg ommer updates) = 33
        const AVG_SINSEMILLA_HASHES: u32 = 33;
        // 1 blake3 for the running buffer hash
        const AVG_BLAKE3_HASHES: u32 = 1;
        item_cost.add_cost(OperationCost {
            seek_count: 3, // frontier load + frontier save + buffer write
            storage_cost: StorageCost {
                added_bytes: buffer_entry_size,
                replaced_bytes: AVG_FRONTIER_SIZE,
                removed_bytes: StorageRemovedBytes::NoStorageRemoval,
            },
            storage_loaded_bytes: AVG_FRONTIER_SIZE as u64,
            hash_node_calls: AVG_BLAKE3_HASHES,
            sinsemilla_hash_calls: AVG_SINSEMILLA_HASHES,
        })
    }

    /// V4+ model: in the apply path, preprocessing rewrites the op into
    /// ReplaceNonMerkTreeRoot. The base cost is a tree root key replacement
    /// in the parent Merk; the append work itself (frontier I/O, Sinsemilla
    /// hashing, note write, epoch compaction) is charged by the shared
    /// upper-bound model — deliberately NOT an average, since the append
    /// cost is position-dependent and the position is adversary-chosen. See
    /// `commitment_tree_insert_op_cost`.
    fn average_case_commitment_tree_insert_v1(
        payload: &[u8],
        key: &KeyInfo,
        layer_element_estimates: &EstimatedLayerInformation,
        append_tree_chunk_power: Option<u8>,
        propagate: bool,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        // The dense-recompute and compaction terms scale with 2^chunk_power,
        // which the op does not carry, so the tree's own layer MUST be
        // declared with `TreeType::CommitmentTree(chunk_power)` in the
        // estimation paths — the same declare-your-layers contract every
        // other estimated op follows. A silent fallback here would either
        // under-bound (too small) or grotesquely over-reserve (the physical
        // ceiling), both worse than a loud error at integration time.
        let Some(chunk_power) = append_tree_chunk_power else {
            return Err(Error::PathNotFoundInCacheForEstimatedCosts(
                "CommitmentTreeInsert estimation requires the commitment tree's own layer \
                 declared with TreeType::CommitmentTree(chunk_power) in the estimated layer \
                 information"
                    .to_string(),
            ))
            .wrap_with_cost(OperationCost::default());
        };
        // The preprocessing read of the stored element loads its
        // caller-supplied flags too; bound them with the parent layer's
        // declared flags size — the same metadata the parent-node replace
        // below uses, so an undeclared flag size undercounts both
        // consistently.
        let element_flags_load_bound = match layer_element_estimates
            .estimated_layer_sizes
            .layered_flags_size()
        {
            Ok(flags_size) => flags_size
                .map(|f| f + f.required_space() as u32)
                .unwrap_or_default(),
            Err(e) => return Err(Error::MerkError(e)).wrap_with_cost(OperationCost::default()),
        };
        GroveDb::average_case_merk_replace_tree(
            key,
            layer_element_estimates,
            TreeType::CommitmentTree(chunk_power),
            propagate,
            grove_version,
        )
        .add_cost(super::commitment_tree_insert_op_cost(
            payload.len() as u32,
            chunk_power,
            element_flags_load_bound,
            grovedb_bulk_append_tree::amortized_compaction_added_bytes(1u64 << chunk_power),
        ))
    }
}

#[cfg(feature = "engine_generic")]
/// The levels above the Merk a derived write is in that the average case
/// of the upkeep of backward references has for each subtree it writes.
///
/// Dispatches on `operations.average_case.average_case_backward_references_fan_out`:
/// `1` (V4, V5) is [`backward_references_ancestor_levels_v1`], `2` (V6) is
/// [`backward_references_ancestor_levels_v2`]. Version `0` (V1..V3) has no
/// upkeep to estimate, and is given the levels of version 1 as it was
/// before the versions were told apart here.
fn backward_references_ancestor_levels(grove_version: &GroveVersion) -> Result<u32, Error> {
    match grove_version
        .grovedb_versions
        .operations
        .average_case
        .average_case_backward_references_fan_out
    {
        0 | 1 => Ok(backward_references_ancestor_levels_v1()),
        2 => Ok(backward_references_ancestor_levels_v2()),
        version => Err(Error::VersionError(
            GroveVersionError::UnknownVersionMismatch {
                method: "average_case_backward_references_fan_out".to_string(),
                known_versions: vec![0, 1, 2],
                received: version,
            },
        )),
    }
}

#[cfg(feature = "engine_generic")]
/// Version 1: a derived write is carried to the root of the grove, and the
/// average case has a shallow walk above it.
fn backward_references_ancestor_levels_v1() -> u32 {
    super::BACKWARD_REFERENCES_AVERAGE_ANCESTOR_LEVELS
}

#[cfg(feature = "engine_generic")]
/// Version 2: a derived write stops at the subtree it is in, and the
/// levels above are a finalize's.
fn backward_references_ancestor_levels_v2() -> u32 {
    0
}

#[cfg(feature = "engine_generic")]
/// Charge the derived backward-references fan-out (see the model in
/// `super`): each rewrite is a node load plus a same-size node rewrite
/// with the family's hash calls, each resolution a node load, and each
/// propagation a replay of the layer's merk propagation — all sized from
/// the op's own declared layer, the model's documented proxy for the
/// component's subtrees.
fn add_average_case_backward_references_fan_out(
    cost: &mut OperationCost,
    fan_out: super::BackwardReferencesFanOut,
    layer_element_estimates: &EstimatedLayerInformation,
    grove_version: &GroveVersion,
) -> Result<(), Error> {
    let key_width = crate::estimated_costs::layer_key_size_of_a_batch(
        &layer_element_estimates.estimated_layer_sizes,
        grove_version,
    )?;
    let node_value_size = layer_element_estimates
        .estimated_layer_sizes
        .value_with_feature_and_flags_size(grove_version)
        .map_err(Error::MerkError)?;
    let node_type = layer_element_estimates.tree_type.inner_node_type();
    for _ in 0..fan_out.rewrites {
        add_average_case_get_merk_node(cost, key_width, node_value_size, node_type)
            .map_err(Error::MerkError)?;
        add_cost_case_merk_replace_same_size(
            cost,
            key_width,
            node_value_size,
            layer_element_estimates.tree_type,
        );
        cost.hash_node_calls = cost
            .hash_node_calls
            .saturating_add(super::BACKWARD_REFERENCES_REWRITE_HASH_CALLS);
    }
    for _ in 0..fan_out.resolution_loads {
        add_average_case_get_merk_node(cost, key_width, node_value_size, node_type)
            .map_err(Error::MerkError)?;
    }
    cost.storage_cost.added_bytes = cost
        .storage_cost
        .added_bytes
        .saturating_add(fan_out.registration_added_bytes);
    let ancestor_levels = backward_references_ancestor_levels(grove_version)?;
    for _ in 0..fan_out.propagations {
        average_case_merk_propagate(layer_element_estimates, grove_version)
            .unwrap_add_cost(cost)
            .map_err(Error::MerkError)?;
        // A derived write in a FOREIGN subtree also propagates up the
        // Grove: charge a typical shallow ancestor walk (the worst-case
        // model charges the full registration depth bound). Each level is
        // a parent-Merk open, the changed tree element's rewrite, and the
        // in-Merk propagation to that Merk's root.
        for _ in 0..ancestor_levels {
            add_average_case_get_merk_node(cost, key_width, node_value_size, node_type)
                .map_err(Error::MerkError)?;
            add_average_case_get_merk_node(cost, key_width, node_value_size, node_type)
                .map_err(Error::MerkError)?;
            add_cost_case_merk_replace_layered(
                cost,
                key_width,
                node_value_size,
                layer_element_estimates.tree_type,
            );
            average_case_merk_propagate(layer_element_estimates, grove_version)
                .unwrap_add_cost(cost)
                .map_err(Error::MerkError)?;
        }
    }
    Ok(())
}

#[cfg(feature = "engine_generic")]
/// Axes whose secondary Merks an indexed primary maintains.
///
/// A PCPSIT's configured axes are a 1..=3 subset carried by the element, which
/// the estimator cannot see, so the worst case (all three) is charged — the
/// estimate stays an upper bound.
fn indexed_axes_for_tree_type(tree_type: TreeType) -> Vec<grovedb_element::indexed::IndexAxis> {
    use grovedb_element::indexed::IndexAxis;
    match tree_type {
        TreeType::ProvableSumIndexedTree => vec![IndexAxis::Sum],
        TreeType::ProvableBigSumIndexedTree => vec![IndexAxis::BigSum],
        TreeType::ProvableCountProvableSumIndexedTree => {
            vec![IndexAxis::Count, IndexAxis::Sum, IndexAxis::Avg]
        }
        TreeType::ProvableCountProvableBigSumIndexedTree => {
            vec![IndexAxis::Count, IndexAxis::Avg, IndexAxis::BigSum]
        }
        _ => vec![IndexAxis::Count],
    }
}

#[cfg(feature = "engine_generic")]
/// The layer by which the rows of a touched entry of an indexed tree are
/// estimated, where the entry is under a key of `entry_key_len` bytes and
/// `primary` is the layer of the primary. A row is keyed by the key of its
/// entry and names it.
///
/// Dispatches on `apply_batch.indexed_mirror_row_key`: `0` (V1..V5) is
/// [`layer_of_the_rows_of_an_entry_v0`], `1` (V6) is
/// [`layer_of_the_rows_of_an_entry_v1`].
fn layer_of_the_rows_of_an_entry(
    primary: &EstimatedLayerInformation,
    entry_key_len: u8,
    grove_version: &GroveVersion,
) -> Result<EstimatedLayerInformation, Error> {
    match grove_version
        .grovedb_versions
        .apply_batch
        .indexed_mirror_row_key
    {
        0 => Ok(layer_of_the_rows_of_an_entry_v0(primary)),
        1 => Ok(layer_of_the_rows_of_an_entry_v1(primary, entry_key_len)),
        version => Err(Error::VersionError(
            GroveVersionError::UnknownVersionMismatch {
                method: "indexed_mirror_row_key".to_string(),
                known_versions: vec![0, 1],
                received: version,
            },
        )),
    }
}

#[cfg(feature = "engine_generic")]
/// Version 0 (V1..V5): the layer of the primary as it is given, so the rows
/// are sized by the keys it gives. An entry under a longer key has rows
/// estimated shorter than they are written.
fn layer_of_the_rows_of_an_entry_v0(
    primary: &EstimatedLayerInformation,
) -> EstimatedLayerInformation {
    EstimatedLayerInformation {
        tree_type: primary.tree_type,
        estimated_layer_count: primary.estimated_layer_count,
        estimated_layer_sizes: primary.estimated_layer_sizes,
    }
}

#[cfg(feature = "engine_generic")]
/// Version 1 (V6): a layer of the same entries whose keys are the longer
/// of those the layer of the primary gives and the key of the entry.
fn layer_of_the_rows_of_an_entry_v1(
    primary: &EstimatedLayerInformation,
    entry_key_len: u8,
) -> EstimatedLayerInformation {
    let of_the_layer = u8::try_from(crate::estimated_costs::layer_key_size(
        &primary.estimated_layer_sizes,
    ))
    .unwrap_or(u8::MAX);
    EstimatedLayerInformation {
        tree_type: primary.tree_type,
        estimated_layer_count: primary.estimated_layer_count,
        estimated_layer_sizes:
            grovedb_merk::estimated_costs::average_case_costs::EstimatedLayerSizes::AllItems(
                of_the_layer.max(entry_key_len),
                0,
                None,
            ),
    }
}

#[cfg(feature = "engine_generic")]
/// Primary node fetches reserved for the mirror's pre- and post-state reads
/// of one touched entry in a primary of `levels` estimated levels.
///
/// Dispatches on `apply_batch.indexed_mirror_entry_read`, the slot the reads
/// themselves follow, so the estimate cannot describe a read the batch does
/// not make: `0` (V1..V4) is [`indexed_mirror_entry_read_node_fetches_v0`],
/// `1` (V5+) is [`indexed_mirror_entry_read_node_fetches_v1`].
fn indexed_mirror_entry_read_node_fetches(
    levels: u32,
    grove_version: &GroveVersion,
) -> Result<u32, Error> {
    match grove_version
        .grovedb_versions
        .apply_batch
        .indexed_mirror_entry_read
    {
        0 => Ok(indexed_mirror_entry_read_node_fetches_v0()),
        1 => Ok(indexed_mirror_entry_read_node_fetches_v1(levels)),
        version => Err(Error::VersionError(
            GroveVersionError::UnknownVersionMismatch {
                method: "indexed_mirror_entry_read_node_fetches".to_string(),
                known_versions: vec![0, 1],
                received: version,
            },
        )),
    }
}

#[cfg(feature = "engine_generic")]
/// Version 0 (V1..V4): each read fetches the key directly, a `Merk::get`
/// and a `Merk::get_value_hash`, before and after the primary's apply. Four
/// fetches, whatever the tree's height. Frozen: shipped estimates come from
/// this figure.
fn indexed_mirror_entry_read_node_fetches_v0() -> u32 {
    4
}

#[cfg(feature = "engine_generic")]
/// Version 1 (V5+): each read walks the tree from its root. The pre-state
/// walk loads the path to the key. The post-state walk of a removed key runs
/// on to a missing edge, through nodes the removal did not load, so a
/// removal high in a deep tree fetches more than four nodes. Each walk is
/// reserved at the height propagation counts (`levels`, plus one above a
/// single level), and never below what version 0 reserves.
fn indexed_mirror_entry_read_node_fetches_v1(levels: u32) -> u32 {
    let walk_fetches = levels.saturating_add(u32::from(levels > 1));
    walk_fetches
        .saturating_mul(2)
        .max(indexed_mirror_entry_read_node_fetches_v0())
}

#[cfg(feature = "engine_generic")]
/// Cache for subtree paths for average case scenario costs.
pub(in crate::batch) struct AverageCaseTreeCacheKnownPaths {
    paths: HashMap<KeyInfoPath, EstimatedLayerInformation>,
    cached_merks: HashMap<KeyInfoPath, TreeType>,
    /// Paths whose layer is an indexed primary, so the bubble-up emits the
    /// same `ReplaceAggregateIndexedTreeRootKeys` op a real apply produces.
    pending_cidx_secondary: HashSet<Vec<Vec<u8>>>,
    /// The axes each pending path maintains, so the emitted op carries one
    /// entry per axis exactly as a real apply would.
    pending_cidx_axes: HashMap<Vec<Vec<u8>>, Vec<grovedb_element::indexed::IndexAxis>>,
    /// The rules by which a batch of the grove version that is estimated
    /// carries what it changes. Where its writes stop, the estimate stops
    /// where the batch does (`docs/lignindb/cost-model.md`, ES2).
    rules: PropagationCostModel,
    /// The levels above a derived write that the model of the upkeep of
    /// backward references has: read when the cache is made, so that a
    /// version of the model that is not known is refused.
    _fan_out_model: u32,
}

#[cfg(feature = "engine_generic")]
impl AverageCaseTreeCacheKnownPaths {
    /// Updates the cache to the default setting with the given subtree paths
    pub(in crate::batch) fn new_with_estimated_layer_information(
        paths: HashMap<KeyInfoPath, EstimatedLayerInformation>,
        grove_version: &GroveVersion,
    ) -> Result<Self, Error> {
        Ok(AverageCaseTreeCacheKnownPaths {
            paths,
            cached_merks: HashMap::default(),
            pending_cidx_secondary: HashSet::default(),
            pending_cidx_axes: HashMap::default(),
            rules: crate::propagation::rules(grove_version)?,
            // An estimate may have no operation that asks the model of the
            // upkeep of backward references: a version of it that is not
            // known is refused here, for every estimate.
            _fan_out_model: backward_references_ancestor_levels(grove_version)?,
        })
    }

    /// The tree type of every subtree on the way to the one at `path`, the
    /// root Merk first and that subtree last, as the layers of the estimate
    /// give them. A stop point is worked out from them (SP5), so an
    /// estimate that stops is given the layer of every subtree above a
    /// Merk it estimates, as an estimate that carries to the root is.
    fn merks_on_the_path(&self, path: &KeyInfoPath) -> Result<Vec<TreeType>, Error> {
        let mut on_the_path = Vec::with_capacity(path.0.len() + 1);
        // The root Merk has no host, and is a tree of the plain kind.
        on_the_path.push(TreeType::NormalTree);
        for depth in 1..=path.0.len() {
            let above = KeyInfoPath(path.0[..depth].to_vec());
            let layer = self.paths.get(&above).ok_or_else(|| {
                Error::PathNotFoundInCacheForEstimatedCosts(format!(
                    "the layer of a subtree on the path of a write that stops, which says whether \
                     it is the primary of an indexed tree: {}",
                    above.0.iter().map(|k| hex::encode(k.as_slice())).join("/")
                ))
            })?;
            on_the_path.push(layer.tree_type);
        }
        Ok(on_the_path)
    }

    /// The epoch of the tree that the append `op` writes, or for a dense
    /// tree its height, as the layer of the tree declares it: an append is
    /// sized by it, and does not carry it. `op` is at `path` under `key`,
    /// the key it was filed under for the estimate, which has the key of
    /// the tree.
    fn append_tree_chunk_power(
        &self,
        path: &KeyInfoPath,
        key: &KeyInfo,
        op: &GroveOp,
    ) -> Option<u8> {
        if !matches!(
            op,
            GroveOp::CommitmentTreeInsert { .. }
                | GroveOp::PrivateDocumentStoreInsert { .. }
                | GroveOp::BulkAppend { .. }
                | GroveOp::DenseTreeInsert { .. }
        ) {
            return None;
        }
        crate::batch::batch_structure::keyless_op_tree_key(key).and_then(|tree_key| {
            // Match the declared layer by KEY BYTES, not by
            // `KeyInfo` equality. A caller may legitimately declare a
            // layer with `KeyInfo::MaxKeySize { unique_id, .. }`, and
            // `KeyInfo`'s `PartialEq` deliberately reports
            // `KnownKey` and `MaxKeySize` as unequal — so an exact
            // `paths.get` with a synthesized `KnownKey` misses such a
            // declaration and the estimate then fails with
            // `PathNotFoundInCacheForEstimatedCosts` even though the
            // layer WAS declared. `KeyInfo::as_slice` yields the key
            // for `KnownKey` and the `unique_id` for `MaxKeySize`,
            // which is the identity callers declare with in both
            // cases.
            let parent_segments: Vec<&[u8]> = path.0.iter().map(|k| k.as_slice()).collect();
            self.paths
                .iter()
                .find(|(declared, _)| {
                    declared.0.len() == parent_segments.len() + 1
                        && declared
                            .0
                            .iter()
                            .map(|k| k.as_slice())
                            .zip(
                                parent_segments
                                    .iter()
                                    .copied()
                                    .chain(std::iter::once(tree_key)),
                            )
                            .all(|(a, b)| a == b)
                })
                .and_then(|(_, layer)| {
                    // The declared layer must be the RIGHT KIND of
                    // append tree for this op. Accepting either kind
                    // would let a store's epoch be estimated from a
                    // commitment tree's declaration (or vice versa),
                    // silently producing a confident but wrong
                    // figure; a mismatch should fall through to the
                    // loud "declare your layer" error instead.
                    let chunk_power = match (op, layer.tree_type) {
                        (GroveOp::CommitmentTreeInsert { .. }, TreeType::CommitmentTree(cp))
                        | (
                            GroveOp::PrivateDocumentStoreInsert { .. },
                            TreeType::PrivateDocumentStore(cp),
                        )
                        | (GroveOp::BulkAppend { .. }, TreeType::BulkAppendTree(cp)) => cp,
                        // The dense tree's height plays the same
                        // role as an epoch scale: its buffer holds
                        // `2^height - 1` positions.
                        (
                            GroveOp::DenseTreeInsert { .. },
                            TreeType::DenseAppendOnlyFixedSizeTree(cp),
                        ) => cp,
                        _ => return None,
                    };
                    // A declared chunk power outside the range the
                    // constructors accept cannot describe a real
                    // tree, so treat it as undeclared rather than
                    // estimating from it.
                    (1..=16).contains(&chunk_power).then_some(chunk_power)
                })
        })
    }

    /// The tree type of the Merk at `path`, and the bytes of the flags that
    /// its layer gives a tree it holds, with their length: what the read
    /// of the element of a tree in it loads beyond the element.
    fn layer_of_a_host(&self, path: &KeyInfoPath) -> Result<(TreeType, u32), Error> {
        let layer = self.paths.get(path).ok_or_else(|| {
            Error::PathNotFoundInCacheForEstimatedCosts(format!(
                "the layer of a Merk that holds a tree a batch appends to: {}",
                path.0.iter().map(|k| hex::encode(k.as_slice())).join("/")
            ))
        })?;
        // A layer gives the size of its flags in 32 bits, and any. The
        // carry of the tree adds the bytes of a node to them in 32 bits:
        // sizes that leave no room for those are refused, and those that
        // are left have room for the bytes of their length.
        self.sizes_of_a_level_can_be_counted(layer)?;
        let flags = layer
            .estimated_layer_sizes
            .layered_flags_size()
            .map_err(Error::MerkError)?
            .map(|flags| flags + flags.required_space() as u32)
            .unwrap_or_default();
        Ok((layer.tree_type, flags))
    }

    /// On a grove version whose writes stop, refuses a layer whose sizes
    /// leave no room in 32 bits for the bytes of a node, before an
    /// operation of the level is sized by them: the estimate of the nodes
    /// of the level refuses such a layer, and comes after the operations.
    /// On the grove versions before, the sizes are taken as they are
    /// given.
    fn sizes_of_a_level_can_be_counted(
        &self,
        layer: &EstimatedLayerInformation,
    ) -> Result<(), Error> {
        match self.rules.carrier() {
            Carrier::Write => Ok(()),
            Carrier::Finalize => layer
                .estimated_layer_sizes
                .check_sizes()
                .map_err(Error::MerkError),
        }
    }

    /// The lengths of the keys of the entries of a level whose rows a batch
    /// writes again. On a grove version whose writes carry to the root that
    /// is an entry for each operation that can change a count, and an
    /// append is none. On one whose writes stop, an appended tree is one
    /// too (`entries_whose_rows_are_written`).
    fn keys_of_the_touched_entries(&self, ops: &BTreeMap<KeyInfo, GroveOp>) -> Vec<u8> {
        match self.rules.carrier() {
            Carrier::Write => ops
                .iter()
                .filter(|(_, op)| op.can_mutate_child_count())
                .map(|(key, _)| key.max_length())
                .collect(),
            Carrier::Finalize => super::append_that_stops::entries_whose_rows_are_written(ops)
                .iter()
                .map(KeyInfo::max_length)
                .collect(),
        }
    }

    /// SP5: whether a write of the Merk at `path` stops at that Merk. Under
    /// an indexed tree it does not: the batch carries it up to the primary
    /// of the outermost one.
    fn stops_at(&self, path: &KeyInfoPath) -> Result<bool, Error> {
        let on_the_path = self.merks_on_the_path(path)?;
        Ok(self.rules.stop_point(&on_the_path) == path.0.len())
    }
}

#[cfg(feature = "engine_generic")]
impl fmt::Debug for AverageCaseTreeCacheKnownPaths {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TreeCacheKnownPaths").finish()
    }
}

#[cfg(feature = "engine_generic")]
impl<G, SR> TreeCache<G, SR> for AverageCaseTreeCacheKnownPaths {
    fn stops_at_stop_points(&self) -> bool {
        self.rules.carrier() == Carrier::Finalize
    }

    /// ES2: nothing is added for the stop itself. The hash of the root is
    /// among the hashes of the level, and the mark is free.
    fn leave_at_stop_point(
        &mut self,
        path: &KeyInfoPath,
        _root: &RootHashKeyAndAggregateData,
        _axes: &Option<Vec<crate::propagation::LeftAxis>>,
    ) -> CostResult<bool, Error> {
        self.stops_at(path).wrap_with_cost(OperationCost::default())
    }

    /// ES2, for a tree that keeps its data flat: an append that stops at
    /// its tree is taken out of the level with its own work. The element of
    /// the tree is no part of it: its read is the open of the tree, and its
    /// replacement is the finalize's. Under an indexed tree the append
    /// stays in its level, and is estimated with the carry into its
    /// element, as the batch makes it.
    fn leave_appended_trees(
        &mut self,
        path: &KeyInfoPath,
        ops_at_path_by_key: &mut BTreeMap<KeyInfo, GroveOp>,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        let mut cost = OperationCost::default();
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
        let on_the_path = cost_return_on_error_no_add!(cost, self.merks_on_the_path(path));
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
            let chunk_power = self.append_tree_chunk_power(path, &key, &op);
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
                op.average_case_append_that_stops(
                    &tree_path,
                    chunk_power,
                    first_of_its_tree,
                    grove_version,
                )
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
                // The tree type of the Merk of this level, and the bytes
                // of the flags its layer gives a tree, with their length:
                // asked for a carried tree alone, since a tree that stops
                // at itself is estimated with no layer of the Merk that
                // holds its element.
                let host_layer = cost_return_on_error_no_add!(cost, self.layer_of_a_host(path));
                if first_of_its_tree {
                    if let Some(carry) = op.carry_of_an_append(chunk_power) {
                        carries.push((
                            super::append_that_stops::key_of_the_appended_tree(&key),
                            carry,
                        ));
                    }
                    cost_return_on_error_no_add!(
                        cost,
                        GroveDb::add_average_case_get_merk_at_path_engine_free(
                            &mut cost,
                            path,
                            false,
                            host_layer.0,
                            grove_version,
                        )
                    );
                }
                op.average_case_append_that_is_carried(
                    &tree_path,
                    chunk_power,
                    first_of_its_tree,
                    host_layer.1,
                    grove_version,
                )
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
        Ok(()).wrap_with_cost(cost)
    }

    /// Report a secondary mirror for layers that are indexed primaries, so the
    /// bubble-up emits `ReplaceAggregateIndexedTreeRootKeys` — the op a real
    /// `apply_batch` produces — instead of a plain `ReplaceTreeRootKey`. The
    /// hash and root key are placeholders: the estimator only needs the op
    /// SHAPE to charge the right parent-node update.
    fn take_cidx_secondary_after_apply(
        &mut self,
        path: &[Vec<u8>],
    ) -> Option<Vec<(u8, grovedb_merk::CryptoHash, Option<Vec<u8>>)>> {
        if self.pending_cidx_secondary.remove(path) {
            // Placeholder per-axis state: the estimator only needs the op SHAPE
            // to charge the right parent-node update, not real hashes. One
            // entry per axis so the shape matches what a real apply produces.
            Some(
                self.pending_cidx_axes
                    .remove(path)
                    .unwrap_or_else(|| vec![grovedb_element::indexed::IndexAxis::Count])
                    .into_iter()
                    .map(|axis| (axis.tag(), [0u8; 32], None))
                    .collect(),
            )
        } else {
            None
        }
    }

    fn insert(
        &mut self,
        path: &KeyInfoPath,
        key: &KeyInfo,
        tree_type: TreeType,
    ) -> CostResult<Option<TreeType>, Error> {
        let mut average_case_cost = OperationCost::default();
        let mut inserted_path = path.clone();
        inserted_path.push(key.clone());
        // There is no need to pay for getting a merk, because we know the merk to be
        // empty at this point.
        // There is however a hash call that creates the prefix
        average_case_cost.hash_node_calls += 1;
        self.cached_merks.insert(inserted_path, tree_type);
        Ok(None).wrap_with_cost(average_case_cost)
    }

    fn get_batch_run_mode(&self) -> BatchRunMode {
        BatchRunMode::AverageCase(self.paths.clone())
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

        let layer_element_estimates = cost_return_on_error_no_add!(
            cost,
            self.paths.get(path).ok_or_else(|| {
                let paths = self
                    .paths
                    .keys()
                    .map(|k| k.0.iter().map(|k| hex::encode(k.as_slice())).join("/"))
                    .join(" | ");
                Error::PathNotFoundInCacheForEstimatedCosts(format!(
                    "required path {} not found in paths {}",
                    path.0.iter().map(|k| hex::encode(k.as_slice())).join("/"),
                    paths
                ))
            })
        );

        cost_return_on_error_no_add!(
            cost,
            self.sizes_of_a_level_can_be_counted(layer_element_estimates)
        );

        let layer_should_be_empty = layer_element_estimates
            .estimated_layer_count
            .estimated_to_be_empty();

        // Then we have to get the tree
        if !self.cached_merks.contains_key(path) {
            let layer_info = cost_return_on_error_no_add!(
                cost,
                self.paths.get(path).ok_or_else(|| {
                    let paths = self
                        .paths
                        .keys()
                        .map(|k| k.0.iter().map(|k| hex::encode(k.as_slice())).join("/"))
                        .join(" | ");
                    Error::PathNotFoundInCacheForEstimatedCosts(format!(
                        "required path for estimated merk caching {} not found in paths {}",
                        path.0.iter().map(|k| hex::encode(k.as_slice())).join("/"),
                        paths
                    ))
                })
            );
            cost_return_on_error_no_add!(
                cost,
                GroveDb::add_average_case_get_merk_at_path_engine_free(
                    &mut cost,
                    path,
                    layer_should_be_empty,
                    layer_info.tree_type,
                    grove_version,
                )
            );
            self.cached_merks.insert(path.clone(), layer_info.tree_type);
        }

        // How many keys at this level the mirror will actually rewrite. The
        // real mirror (`apply_cidx_secondary_mirror_post_apply`) does one
        // delete+insert per captured key, so charging a single key's worth
        // per level undercharges in proportion to batch width.
        let mirrored_keys: Vec<u8> = self.keys_of_the_touched_entries(&ops_at_path_by_key);

        for (key, op) in ops_at_path_by_key.into_iter() {
            // A CommitmentTreeInsert arrives under a synthetic key carrying
            // the real tree key (see `keyless_op_synthetic_key`). When the
            // caller declared the tree's own layer with
            // `TreeType::CommitmentTree(chunk_power)` — as Dash Platform
            // does — the estimate uses the tree's ACTUAL epoch scale
            // instead of the constructor-enforced cap.
            let append_tree_chunk_power = self.append_tree_chunk_power(path, &key, &op);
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
                crate::operations::delete::flat_drop::add_flat_drop_record_put_estimate(
                    &mut cost, path, &key, tree_type,
                );
            }
            cost_return_on_error!(
                &mut cost,
                op.average_case_cost(
                    path,
                    &key,
                    layer_element_estimates,
                    append_tree_chunk_power,
                    op.backwards_references(),
                    false,
                    grove_version
                )
            );
            // The look that an option of the batch gives a put, on a grove
            // version whose writes stop.
            cost += cost_return_on_error_no_add!(
                cost,
                super::look_before_a_put::average_case_look_by_the_option(
                    &op,
                    &key,
                    batch_apply_options,
                    self.rules.carrier(),
                    grove_version,
                )
            );
        }

        cost_return_on_error!(
            &mut cost,
            average_case_merk_propagate(layer_element_estimates, grove_version)
                .map_err(Error::MerkError)
        );

        // An indexed primary also maintains one secondary Merk per axis. Those
        // live at derived prefixes (`Blake3(primary_prefix ‖ axis_tag)`) which
        // are not GroveDB paths, so they never appear in `self.paths` and no
        // layer charges them — but this IS the primary's level, so its layer
        // information is right here and the secondary's shape follows from it.
        //
        // Recording the path additionally makes `take_cidx_secondary_after_apply`
        // report a mirror, so the bubble-up emits
        // `ReplaceAggregateIndexedTreeRootKeys` exactly as a real apply_batch
        // does. Without it the estimator emitted a plain `ReplaceTreeRootKey`
        // and the indexed arm of `average_case_cost` was unreachable.
        if layer_element_estimates.tree_type.is_indexed_primary() {
            let axes = indexed_axes_for_tree_type(layer_element_estimates.tree_type);
            // The mirror brackets the primary apply with a pre- and a
            // post-state read of each touched entry
            // (`read_entry_aggregates`, pre and post) on the primary node —
            // the node's STORED hash is what the row must bind, and for
            // tree- or reference-shaped entries it is a combined hash that
            // cannot be recomputed from the element bytes. How many nodes
            // the two reads fetch follows the read's version
            // (`indexed_mirror_entry_read_node_fetches`): four per touched
            // key while the key is read directly, two walks of the tree
            // once it is walked. Charged at the uncached bound (a read
            // often hits the in-memory tree, so this leans over rather
            // than under). Charged HERE and not inside
            // `average_case_indexed_secondary_mirror` because the reads
            // are per-key while that function is per-axis additive — one
            // capture feeds every axis's rewrite.
            let primary_key_width = cost_return_on_error_no_add!(
                cost,
                crate::estimated_costs::layer_key_size_of_a_batch(
                    &layer_element_estimates.estimated_layer_sizes,
                    grove_version,
                )
            );
            let primary_element_size = cost_return_on_error_no_add!(
                cost,
                layer_element_estimates
                    .estimated_layer_sizes
                    .value_with_feature_and_flags_size(grove_version)
                    .map_err(Error::MerkError)
            );
            let entry_read_node_fetches = cost_return_on_error_no_add!(
                cost,
                indexed_mirror_entry_read_node_fetches(
                    layer_element_estimates
                        .estimated_layer_count
                        .estimate_levels(),
                    grove_version,
                )
            );
            // Once per mutated key, not once per level: the mirror rewrites
            // every captured key's row on every axis.
            for entry_key_len in mirrored_keys {
                for _ in 0..entry_read_node_fetches {
                    cost_return_on_error_no_add!(
                        cost,
                        add_average_case_get_merk_node(
                            &mut cost,
                            primary_key_width,
                            primary_element_size,
                            layer_element_estimates.tree_type.inner_node_type(),
                        )
                        .map_err(Error::MerkError)
                    );
                }
                let layer_of_the_rows = cost_return_on_error_no_add!(
                    cost,
                    layer_of_the_rows_of_an_entry(
                        layer_element_estimates,
                        entry_key_len,
                        grove_version
                    )
                );
                cost_return_on_error!(
                    &mut cost,
                    GroveDb::average_case_indexed_secondary_mirror(
                        path,
                        &layer_of_the_rows,
                        &axes,
                        grove_version,
                    )
                );
            }
            self.pending_cidx_secondary.insert(path.to_path());
            self.pending_cidx_axes.insert(path.to_path(), axes.clone());
        }

        // Return an aggregate whose KIND matches the layer's tree type, so
        // the bubble-up ops built from this return size the parent node as
        // the right element: `NoAggregateData` maps to NormalTree (cost size
        // 3), silently under-sizing an indexed parent's 13/28 bytes in the
        // Replace/Insert aggregate arms. Values are zero — only the variant
        // drives estimator sizing.
        let aggregate_kind = match grove_version
            .grovedb_versions
            .operations
            .average_case
            .average_case_propagated_aggregate_kind
        {
            // Indexed trees only: a sum, count or count-sum tree is sized as
            // a plain one, short of its 9 bytes per aggregate axis.
            0 => match layer_element_estimates.tree_type {
                TreeType::ProvableCountIndexedTree => AggregateData::ProvableCount(0),
                TreeType::ProvableSumIndexedTree => AggregateData::ProvableSum(0),
                TreeType::ProvableCountProvableSumIndexedTree => {
                    AggregateData::ProvableCountAndProvableSum(0, 0)
                }
                _ => AggregateData::NoAggregateData,
            },
            // Every tree type, the indexed ones mapping as above.
            1 => AggregateData::from(layer_element_estimates.tree_type.empty_tree_feature_type()),
            version => {
                return Err(Error::VersionError(
                    GroveVersionError::UnknownVersionMismatch {
                        method: "average_case_propagated_aggregate_kind".to_string(),
                        known_versions: vec![0, 1],
                        received: version,
                    },
                ))
                .wrap_with_cost(cost)
            }
        };
        Ok(([0u8; 32], None, aggregate_kind)).wrap_with_cost(cost)
    }

    // Clippy's suggestion doesn't respect ownership in this case
    #[allow(clippy::map_entry)]
    fn update_base_merk_root_key(
        &mut self,
        _root_key: Option<Vec<u8>>,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        let mut cost = OperationCost::default();
        cost.seek_count += 1;
        let base_path = KeyInfoPath(vec![]);
        if let Some(estimated_layer_info) = self.paths.get(&base_path)
            && !self.cached_merks.contains_key(&base_path)
        {
            // Then we have to get the tree
            cost_return_on_error_no_add!(
                cost,
                GroveDb::add_average_case_get_merk_at_path_engine_free(
                    &mut cost,
                    &base_path,
                    estimated_layer_info
                        .estimated_layer_count
                        .estimated_to_be_empty(),
                    estimated_layer_info.tree_type,
                    grove_version
                )
            );
            self.cached_merks
                .insert(base_path, estimated_layer_info.tree_type);
        }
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
    use grovedb_merk::{
        estimated_costs::average_case_costs::{
            EstimatedLayerCount::{ApproximateElements, EstimatedLevel, PotentiallyAtMaxElements},
            EstimatedLayerInformation,
            EstimatedLayerSizes::{AllItems, AllSubtrees},
            EstimatedSumTrees::{NoSumTrees, SomeSumTrees},
        },
        tree_type::TreeType,
    };
    #[cfg(grovedb_test_engine)]
    use grovedb_version::version::v6::GROVE_V6;
    use grovedb_version::{
        error::GroveVersionError,
        version::{v4::GROVE_V4, v5::GROVE_V5, GroveVersion},
    };

    use grovedb_merk::tree::AggregateData;

    use super::indexed_mirror_entry_read_node_fetches;
    #[cfg(grovedb_test_engine)]
    use crate::tests::{common::EMPTY_PATH, make_empty_grovedb};
    use crate::{
        batch::{
            estimated_costs::EstimatedCostsType::AverageCaseCostsType, key_info::KeyInfo, GroveOp,
            KeyInfoPath, NonMerkTreeMeta, QualifiedGroveDbOp, SubelementsDeletionBehavior,
        },
        reference_path::ReferencePathType,
        Element, Error, GroveDb,
    };

    #[cfg(grovedb_test_engine)]
    #[test]
    fn test_batch_root_one_tree_insert_op_average_case_costs() {
        let grove_version = &GROVE_V5;
        let db = make_empty_grovedb();
        let tx = db.start_transaction();

        let ops = dont_check(vec![QualifiedGroveDbOp::insert_or_replace_op(
            vec![],
            b"key1".to_vec(),
            Element::empty_tree(),
        )]);
        let mut paths = HashMap::new();
        paths.insert(
            KeyInfoPath(vec![]),
            EstimatedLayerInformation {
                tree_type: TreeType::NormalTree,
                estimated_layer_count: ApproximateElements(0),
                estimated_layer_sizes: AllSubtrees(4, NoSumTrees, None),
            },
        );
        let average_case_cost = GroveDb::estimated_case_operations_for_batch(
            AverageCaseCostsType(paths),
            ops.clone(),
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("expected to get average case costs");

        let cost = db.apply_batch(ops, None, Some(&tx), grove_version).cost;
        assert!(
            average_case_cost.eq(&cost),
            "average cost not eq {:?} \n to cost {:?}",
            average_case_cost,
            cost
        );
        // because we know the object we are inserting we can know the average
        // case cost if it doesn't already exist
        assert_eq!(
            cost.storage_cost.added_bytes,
            average_case_cost.storage_cost.added_bytes
        );

        // Hash node calls
        // 1 for the tree insert
        // 2 for the node hash
        // 1 for the value hash
        // 1 for the combine hash
        // 1 kv_digest_to_kv_hash

        assert_eq!(
            average_case_cost,
            OperationCost {
                seek_count: 3,
                storage_cost: StorageCost {
                    added_bytes: 115,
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
    fn test_batch_root_one_tree_with_flags_insert_op_average_case_costs() {
        let grove_version = &GROVE_V5;
        let db = make_empty_grovedb();
        let tx = db.start_transaction();

        let ops = dont_check(vec![QualifiedGroveDbOp::insert_or_replace_op(
            vec![],
            b"key1".to_vec(),
            Element::empty_tree_with_flags(Some(b"cat".to_vec())),
        )]);
        let mut paths = HashMap::new();
        paths.insert(
            KeyInfoPath(vec![]),
            EstimatedLayerInformation {
                tree_type: TreeType::NormalTree,
                estimated_layer_count: EstimatedLevel(0, true),
                estimated_layer_sizes: AllSubtrees(4, NoSumTrees, Some(3)),
            },
        );
        paths.insert(
            KeyInfoPath(vec![KeyInfo::KnownKey(b"key1".to_vec())]),
            EstimatedLayerInformation {
                tree_type: TreeType::NormalTree,
                estimated_layer_count: EstimatedLevel(0, true),
                estimated_layer_sizes: AllSubtrees(4, NoSumTrees, None),
            },
        );
        let average_case_cost = GroveDb::estimated_case_operations_for_batch(
            AverageCaseCostsType(paths),
            ops.clone(),
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("expected to get average case costs");

        let cost = db.apply_batch(ops, None, Some(&tx), grove_version).cost;
        assert!(
            average_case_cost.worse_or_eq_than(&cost),
            "not worse {:?} \n than {:?}",
            average_case_cost,
            cost
        );
        // because we know the object we are inserting we can know the average
        // case cost if it doesn't already exist
        assert_eq!(cost, average_case_cost);

        assert_eq!(
            average_case_cost,
            OperationCost {
                seek_count: 3,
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
    fn test_batch_root_one_item_insert_op_average_case_costs() {
        let grove_version = &GROVE_V5;
        let db = make_empty_grovedb();
        let tx = db.start_transaction();

        let ops = dont_check(vec![QualifiedGroveDbOp::insert_or_replace_op(
            vec![],
            b"key1".to_vec(),
            Element::new_item(b"cat".to_vec()),
        )]);
        let mut paths = HashMap::new();
        paths.insert(
            KeyInfoPath(vec![]),
            EstimatedLayerInformation {
                tree_type: TreeType::NormalTree,
                estimated_layer_count: EstimatedLevel(0, true),
                estimated_layer_sizes: AllItems(4, 3, None),
            },
        );
        let average_case_cost = GroveDb::estimated_case_operations_for_batch(
            AverageCaseCostsType(paths),
            ops.clone(),
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("expected to get average case costs");

        let cost = db.apply_batch(ops, None, Some(&tx), grove_version).cost;
        // because we know the object we are inserting we can know the average
        // case cost if it doesn't already exist
        assert_eq!(
            cost, average_case_cost,
            "cost not same {:?} \n as average case {:?}",
            cost, average_case_cost
        );

        // 4 Hash calls
        // 1 value hash
        // 1 kv_digest_to_kv_hash
        // 2 node hash

        assert_eq!(
            average_case_cost,
            OperationCost {
                seek_count: 3,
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
    fn test_batch_root_one_tree_insert_op_under_element_average_case_costs() {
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
        paths.insert(
            KeyInfoPath(vec![]),
            EstimatedLayerInformation {
                tree_type: TreeType::NormalTree,
                estimated_layer_count: EstimatedLevel(1, false),
                estimated_layer_sizes: AllSubtrees(1, NoSumTrees, None),
            },
        );

        let average_case_cost = GroveDb::estimated_case_operations_for_batch(
            AverageCaseCostsType(paths),
            ops.clone(),
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("expected to get average case costs");

        let cost = db.apply_batch(ops, None, Some(&tx), grove_version).cost;
        // because we know the object we are inserting we can know the average
        // case cost if it doesn't already exist
        assert_eq!(cost.storage_cost, average_case_cost.storage_cost);
        assert_eq!(cost.hash_node_calls, average_case_cost.hash_node_calls);
        assert_eq!(cost.seek_count, average_case_cost.seek_count);

        // Seek Count explanation (this isn't 100% sure - needs to be verified)
        // 1 to get root merk
        // 1 to load root tree
        // 1 to get previous element
        // 1 to insert
        // 1 to insert node above

        // Replaced parent Value -> 76
        //   1 for the flag option (but no flags)
        //   1 for the enum type
        //   1 for an empty option
        // 32 for node hash
        // 32 for value hash
        // 1 byte for the value_size (required space for 75)

        // Loaded
        // For root key 1 byte
        // For root tree item 69 bytes

        assert_eq!(
            average_case_cost,
            OperationCost {
                seek_count: 5, // todo: why is this 5
                storage_cost: StorageCost {
                    added_bytes: 115,
                    replaced_bytes: 75,
                    removed_bytes: NoStorageRemoval,
                },
                storage_loaded_bytes: 109,
                hash_node_calls: 8,
                sinsemilla_hash_calls: 0,
            }
        );
    }

    #[cfg(grovedb_test_engine)]
    #[test]
    fn test_batch_root_one_tree_insert_op_in_sub_tree_average_case_costs() {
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
        paths.insert(
            KeyInfoPath(vec![]),
            EstimatedLayerInformation {
                tree_type: TreeType::NormalTree,
                estimated_layer_count: EstimatedLevel(0, false),
                estimated_layer_sizes: AllSubtrees(1, NoSumTrees, None),
            },
        );

        paths.insert(
            KeyInfoPath(vec![KeyInfo::KnownKey(b"0".to_vec())]),
            EstimatedLayerInformation {
                tree_type: TreeType::NormalTree,
                estimated_layer_count: EstimatedLevel(0, true),
                estimated_layer_sizes: AllSubtrees(4, NoSumTrees, None),
            },
        );

        let average_case_cost = GroveDb::estimated_case_operations_for_batch(
            AverageCaseCostsType(paths),
            ops.clone(),
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("expected to get average case costs");

        let cost = db.apply_batch(ops, None, Some(&tx), grove_version).cost;
        assert!(
            average_case_cost.worse_or_eq_than(&cost),
            "not worse {:?} \n than {:?}",
            average_case_cost,
            cost
        );
        assert_eq!(
            average_case_cost.storage_cost, cost.storage_cost,
            "average case storage not eq {:?} \n to cost {:?}",
            average_case_cost.storage_cost, cost.storage_cost
        );
        assert_eq!(average_case_cost.hash_node_calls, cost.hash_node_calls);
        assert_eq!(average_case_cost.seek_count, cost.seek_count);

        //// Seek Count explanation

        // 1 to insert new item
        // 1 to get merk at lower level
        // 1 to get root merk
        // 1 to load root tree
        // 1 to replace parent tree
        // 1 to update root

        assert_eq!(
            average_case_cost,
            OperationCost {
                seek_count: 6,
                storage_cost: StorageCost {
                    added_bytes: 115,
                    replaced_bytes: 75,
                    removed_bytes: NoStorageRemoval,
                },
                storage_loaded_bytes: 173,
                hash_node_calls: 12,
                sinsemilla_hash_calls: 0,
            }
        );
    }

    /// The sum tree's replaced root key is sized as a sum tree from V4, 9
    /// replaced bytes above the plain-tree sizing V3 keeps
    /// (`average_case_propagated_aggregate_kind`).
    #[test]
    fn test_batch_root_one_sum_item_replace_op_average_case_costs() {
        use grovedb_version::version::v3::GROVE_V3;
        assert_eq!(
            sum_item_replace_op_average_case_cost(&GROVE_V3)
                .storage_cost
                .replaced_bytes,
            5594
        );
        assert_eq!(
            sum_item_replace_op_average_case_cost(&GROVE_V5),
            OperationCost {
                seek_count: 41,
                storage_cost: StorageCost {
                    added_bytes: 0,
                    replaced_bytes: 5603,
                    removed_bytes: NoStorageRemoval,
                },
                storage_loaded_bytes: 7669,
                hash_node_calls: 79,
                sinsemilla_hash_calls: 0,
            }
        );
    }

    fn sum_item_replace_op_average_case_cost(grove_version: &GroveVersion) -> OperationCost {
        let ops = dont_check(vec![QualifiedGroveDbOp::replace_op(
            vec![vec![7]],
            hex::decode("46447a3b4c8939fd4cf8b610ba7da3d3f6b52b39ab2549bf91503b9b07814055")
                .unwrap(),
            Element::new_sum_item(500),
        )]);
        let mut paths = HashMap::new();
        paths.insert(
            KeyInfoPath(vec![]),
            EstimatedLayerInformation {
                tree_type: TreeType::NormalTree,
                estimated_layer_count: EstimatedLevel(1, false),
                estimated_layer_sizes: AllSubtrees(
                    1,
                    SomeSumTrees {
                        sum_trees_weight: 1,
                        big_sum_trees_weight: 0,
                        count_trees_weight: 0,
                        count_sum_trees_weight: 0,
                        non_sum_trees_weight: 1,
                        provable_sum_trees_weight: 0,
                        provable_count_trees_weight: 0,
                        provable_count_sum_trees_weight: 0,
                        provable_count_provable_sum_trees_weight: 0,
                        provable_count_provable_big_sum_trees_weight: 0,
                        count_big_sum_trees_weight: 0,
                        provable_big_sum_trees_weight: 0,
                    },
                    None,
                ),
            },
        );
        paths.insert(
            KeyInfoPath::from_known_owned_path(vec![vec![7]]),
            EstimatedLayerInformation {
                tree_type: TreeType::SumTree,
                estimated_layer_count: PotentiallyAtMaxElements,
                estimated_layer_sizes: AllItems(32, 8, None),
            },
        );
        let average_case_cost = GroveDb::estimated_case_operations_for_batch(
            AverageCaseCostsType(paths),
            ops,
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("expected to get average case costs");

        // because we know the object we are inserting we can know the average
        // case cost if it doesn't already exist
        assert_eq!(average_case_cost.storage_cost.added_bytes, 0);
        average_case_cost
    }

    #[cfg(grovedb_test_engine)]
    #[test]
    fn test_batch_average_case_costs() {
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
        paths.insert(
            KeyInfoPath(vec![]),
            EstimatedLayerInformation {
                tree_type: TreeType::NormalTree,
                estimated_layer_count: EstimatedLevel(1, false),
                estimated_layer_sizes: AllSubtrees(4, NoSumTrees, None),
            },
        );

        paths.insert(
            KeyInfoPath(vec![KeyInfo::KnownKey(b"0".to_vec())]),
            EstimatedLayerInformation {
                tree_type: TreeType::NormalTree,
                estimated_layer_count: EstimatedLevel(0, true),
                estimated_layer_sizes: AllSubtrees(4, NoSumTrees, None),
            },
        );

        let average_case_cost = GroveDb::estimated_case_operations_for_batch(
            AverageCaseCostsType(paths),
            ops.clone(),
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("expected to estimate costs");
        let cost = db.apply_batch(ops, None, Some(&tx), grove_version).cost;
        // at the moment we just check the added bytes are the same
        assert_eq!(
            average_case_cost.storage_cost.added_bytes,
            cost.storage_cost.added_bytes
        );
    }

    #[cfg(grovedb_test_engine)]
    #[test]
    fn test_batch_root_one_dense_tree_insert_op_average_case_costs() {
        let grove_version = &GROVE_V5;
        let db = make_empty_grovedb();
        let tx = db.start_transaction();

        let ops = dont_check(vec![QualifiedGroveDbOp::insert_or_replace_op(
            vec![],
            b"key1".to_vec(),
            Element::empty_dense_tree(3),
        )]);
        let mut paths = HashMap::new();
        paths.insert(
            KeyInfoPath(vec![]),
            EstimatedLayerInformation {
                tree_type: TreeType::NormalTree,
                estimated_layer_count: ApproximateElements(0),
                estimated_layer_sizes: AllSubtrees(4, NoSumTrees, None),
            },
        );
        let average_case_cost = GroveDb::estimated_case_operations_for_batch(
            AverageCaseCostsType(paths),
            ops.clone(),
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("expected to get average case costs for dense tree insert");

        let cost = db.apply_batch(ops, None, Some(&tx), grove_version).cost;
        assert!(
            average_case_cost.eq(&cost),
            "average cost not eq {:?} \n to cost {:?}",
            average_case_cost,
            cost
        );
        assert_eq!(
            cost.storage_cost.added_bytes,
            average_case_cost.storage_cost.added_bytes
        );
    }

    #[test]
    fn test_refresh_reference_average_case_cost() {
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
        paths.insert(
            KeyInfoPath(vec![]),
            EstimatedLayerInformation {
                tree_type: TreeType::NormalTree,
                estimated_layer_count: EstimatedLevel(1, false),
                estimated_layer_sizes: AllSubtrees(1, NoSumTrees, None),
            },
        );
        paths.insert(
            KeyInfoPath::from_known_owned_path(vec![vec![7]]),
            EstimatedLayerInformation {
                tree_type: TreeType::NormalTree,
                estimated_layer_count: PotentiallyAtMaxElements,
                estimated_layer_sizes: AllItems(32, 64, None),
            },
        );
        let result = GroveDb::estimated_case_operations_for_batch(
            AverageCaseCostsType(paths),
            ops,
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("expected to get average case costs for refresh reference");
        // RefreshReference delegates to average_case_merk_replace_element, so there
        // should be seeks for getting the merk and replacing the element plus
        // hash calls for propagation.
        assert!(
            result.seek_count > 0,
            "expected seek_count > 0, got {}",
            result.seek_count
        );
        assert!(
            result.hash_node_calls > 0,
            "expected hash_node_calls > 0, got {}",
            result.hash_node_calls
        );
    }

    #[test]
    fn test_refresh_reference_with_sum_item_average_case_cost() {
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
        paths.insert(
            KeyInfoPath(vec![]),
            EstimatedLayerInformation {
                tree_type: TreeType::NormalTree,
                estimated_layer_count: EstimatedLevel(1, false),
                estimated_layer_sizes: AllSubtrees(1, NoSumTrees, None),
            },
        );
        paths.insert(
            KeyInfoPath::from_known_owned_path(vec![vec![7]]),
            EstimatedLayerInformation {
                tree_type: TreeType::SumTree,
                estimated_layer_count: PotentiallyAtMaxElements,
                estimated_layer_sizes: AllItems(32, 64, None),
            },
        );
        let result = GroveDb::estimated_case_operations_for_batch(
            AverageCaseCostsType(paths),
            ops,
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("expected average case costs for refresh reference with sum item");
        // Same dispatch as `RefreshReference` but the rebuilt element carries
        // an extra i64 sum, so the byte estimate is ~8 bytes larger.
        assert!(
            result.seek_count > 0,
            "expected seek_count > 0, got {}",
            result.seek_count
        );
        assert!(
            result.hash_node_calls > 0,
            "expected hash_node_calls > 0, got {}",
            result.hash_node_calls
        );
    }

    #[test]
    fn test_refresh_reference_with_sum_item_non_counted_average_case_cost() {
        // Coverage for the `non_counted = true` branch of the
        // RefreshReferenceWithSumItem cost arm. The estimator must
        // build the same NonCounted(...) shape that execution writes,
        // otherwise the serialized value is undercounted by the
        // wrapper byte.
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
        paths.insert(
            KeyInfoPath(vec![]),
            EstimatedLayerInformation {
                tree_type: TreeType::NormalTree,
                estimated_layer_count: EstimatedLevel(1, false),
                estimated_layer_sizes: AllSubtrees(1, NoSumTrees, None),
            },
        );
        paths.insert(
            KeyInfoPath::from_known_owned_path(vec![vec![7]]),
            EstimatedLayerInformation {
                tree_type: TreeType::CountSumTree,
                estimated_layer_count: PotentiallyAtMaxElements,
                estimated_layer_sizes: AllItems(32, 64, None),
            },
        );
        let nc_cost = GroveDb::estimated_case_operations_for_batch(
            AverageCaseCostsType(paths.clone()),
            nc_ops,
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("expected average case costs for non-counted refresh");
        let bare_cost = GroveDb::estimated_case_operations_for_batch(
            AverageCaseCostsType(paths),
            bare_ops,
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("expected average case costs for bare refresh");

        // The NonCounted-wrapped variant has at least one extra byte on
        // the wire (the wrapper discriminant), so its cost estimate
        // must be strictly larger than the bare variant (at least the
        // +1 wrapper-discriminant byte). Strict `>` makes the test
        // load-bearing: an undercount regression that produced an
        // identical (under-counted) estimate — the exact bug being
        // pinned — would fail this assertion.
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
    fn test_patch_average_case_cost() {
        let grove_version = GroveVersion::latest();
        let ops = dont_check(vec![QualifiedGroveDbOp::patch_op(
            vec![vec![7]],
            b"patch_key".to_vec(),
            Element::new_item(b"patched_value".to_vec()),
            5, // change_in_bytes
        )]);
        let mut paths = HashMap::new();
        paths.insert(
            KeyInfoPath(vec![]),
            EstimatedLayerInformation {
                tree_type: TreeType::NormalTree,
                estimated_layer_count: EstimatedLevel(1, false),
                estimated_layer_sizes: AllSubtrees(1, NoSumTrees, None),
            },
        );
        paths.insert(
            KeyInfoPath::from_known_owned_path(vec![vec![7]]),
            EstimatedLayerInformation {
                tree_type: TreeType::NormalTree,
                estimated_layer_count: PotentiallyAtMaxElements,
                estimated_layer_sizes: AllItems(32, 64, None),
            },
        );
        let result = GroveDb::estimated_case_operations_for_batch(
            AverageCaseCostsType(paths),
            ops,
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("expected to get average case costs for patch");
        // Patch delegates to average_case_merk_patch_element which performs
        // seeks and hash calls.
        assert!(
            result.seek_count > 0,
            "expected seek_count > 0, got {}",
            result.seek_count
        );
        assert!(
            result.hash_node_calls > 0,
            "expected hash_node_calls > 0, got {}",
            result.hash_node_calls
        );
    }

    #[test]
    fn test_delete_average_case_cost() {
        let grove_version = GroveVersion::latest();
        let ops = dont_check(vec![QualifiedGroveDbOp::delete_op(
            vec![vec![7]],
            b"del_key".to_vec(),
        )]);
        let mut paths = HashMap::new();
        paths.insert(
            KeyInfoPath(vec![]),
            EstimatedLayerInformation {
                tree_type: TreeType::NormalTree,
                estimated_layer_count: EstimatedLevel(1, false),
                estimated_layer_sizes: AllSubtrees(1, NoSumTrees, None),
            },
        );
        paths.insert(
            KeyInfoPath::from_known_owned_path(vec![vec![7]]),
            EstimatedLayerInformation {
                tree_type: TreeType::NormalTree,
                estimated_layer_count: PotentiallyAtMaxElements,
                estimated_layer_sizes: AllItems(32, 64, None),
            },
        );
        let result = GroveDb::estimated_case_operations_for_batch(
            AverageCaseCostsType(paths),
            ops,
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("expected to get average case costs for delete");
        // Delete delegates to average_case_merk_delete_element which requires
        // seeks to find and remove the element.
        assert!(
            result.seek_count > 0,
            "expected seek_count > 0, got {}",
            result.seek_count
        );
        assert!(
            result.hash_node_calls > 0,
            "expected hash_node_calls > 0, got {}",
            result.hash_node_calls
        );
    }

    #[test]
    fn test_delete_tree_average_case_cost() {
        let grove_version = GroveVersion::latest();
        let ops = dont_check(vec![QualifiedGroveDbOp::delete_tree_op(
            vec![vec![7]],
            b"tree_key".to_vec(),
            TreeType::NormalTree,
            SubelementsDeletionBehavior::Error,
        )]);
        let mut paths = HashMap::new();
        paths.insert(
            KeyInfoPath(vec![]),
            EstimatedLayerInformation {
                tree_type: TreeType::NormalTree,
                estimated_layer_count: EstimatedLevel(1, false),
                estimated_layer_sizes: AllSubtrees(1, NoSumTrees, None),
            },
        );
        paths.insert(
            KeyInfoPath::from_known_owned_path(vec![vec![7]]),
            EstimatedLayerInformation {
                tree_type: TreeType::NormalTree,
                estimated_layer_count: PotentiallyAtMaxElements,
                estimated_layer_sizes: AllSubtrees(32, NoSumTrees, None),
            },
        );
        let result = GroveDb::estimated_case_operations_for_batch(
            AverageCaseCostsType(paths),
            ops,
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("expected to get average case costs for delete tree");
        // DeleteTree delegates to average_case_merk_delete_tree which requires
        // seeks and hash calls.
        assert!(
            result.seek_count > 0,
            "expected seek_count > 0, got {}",
            result.seek_count
        );
        assert!(
            result.hash_node_calls > 0,
            "expected hash_node_calls > 0, got {}",
            result.hash_node_calls
        );
    }

    // Direct average_case_cost tests for keyless/internal GroveOp variants.
    // These ops are either skipped by from_ops (key=None) or are internal-only,
    // so we call average_case_cost() directly on the GroveOp instance.

    #[test]
    fn test_commitment_tree_insert_average_case_cost_direct() {
        let grove_version = GroveVersion::latest();
        let op = GroveOp::CommitmentTreeInsert {
            cmx: [1u8; 32],
            rho: [2u8; 32],
            cv_net: [3u8; 32],
            payload: vec![0u8; 100],
        };
        let key = KeyInfo::KnownKey(b"tree_key".to_vec());
        let layer_info = EstimatedLayerInformation {
            tree_type: TreeType::NormalTree,
            estimated_layer_count: ApproximateElements(10),
            estimated_layer_sizes: AllSubtrees(4, NoSumTrees, None),
        };
        // The V4+ model requires the tree's chunk power (normally read from
        // the tree's own declared layer); an undeclared dispatch errors.
        assert!(op
            .average_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                &layer_info,
                None,
                BackwardsReferences::DontCheck,
                false,
                grove_version
            )
            .cost_as_result()
            .is_err());
        let cost = op
            .average_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                &layer_info,
                Some(10),
                BackwardsReferences::DontCheck,
                false,
                grove_version,
            )
            .cost_as_result()
            .expect("expected cost for commitment tree insert");
        // CommitmentTreeInsert includes frontier I/O and buffer writes plus
        // Sinsemilla hashing for the commitment tree anchor.
        assert!(
            cost.seek_count > 0,
            "expected seek_count > 0, got {}",
            cost.seek_count
        );
        assert!(
            cost.sinsemilla_hash_calls > 0,
            "expected sinsemilla_hash_calls > 0, got {}",
            cost.sinsemilla_hash_calls
        );
        assert!(
            cost.hash_node_calls > 0,
            "expected hash_node_calls > 0, got {}",
            cost.hash_node_calls
        );
        // Buffer entry size = 96 + payload.len() = 196
        // Frontier replaced bytes = 554
        assert!(
            cost.storage_cost.added_bytes > 0,
            "expected added_bytes > 0, got {}",
            cost.storage_cost.added_bytes
        );
        assert!(
            cost.storage_cost.replaced_bytes > 0,
            "expected replaced_bytes > 0, got {}",
            cost.storage_cost.replaced_bytes
        );
    }

    #[test]
    fn test_mmr_tree_append_average_case_cost_direct() {
        let grove_version = GroveVersion::latest();
        let op = GroveOp::MmrTreeAppend {
            value: vec![42u8; 64],
        };
        let key = KeyInfo::KnownKey(b"mmr_key".to_vec());
        let layer_info = EstimatedLayerInformation {
            tree_type: TreeType::NormalTree,
            estimated_layer_count: ApproximateElements(5),
            estimated_layer_sizes: AllSubtrees(4, NoSumTrees, None),
        };
        let cost = op
            .average_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                &layer_info,
                None,
                BackwardsReferences::DontCheck,
                false,
                grove_version,
            )
            .cost_as_result()
            .expect("expected cost for mmr tree append");
        // MmrTreeAppend includes parent replace cost plus MMR node I/O.
        assert!(
            cost.seek_count > 0,
            "expected seek_count > 0, got {}",
            cost.seek_count
        );
        assert!(
            cost.hash_node_calls > 0,
            "expected hash_node_calls > 0, got {}",
            cost.hash_node_calls
        );
        // Leaf node + internal node writes
        assert!(
            cost.storage_cost.added_bytes > 0,
            "expected added_bytes > 0, got {}",
            cost.storage_cost.added_bytes
        );
        // Sibling read for merging
        assert!(
            cost.storage_loaded_bytes > 0,
            "expected storage_loaded_bytes > 0, got {}",
            cost.storage_loaded_bytes
        );
    }

    #[test]
    fn test_bulk_append_average_case_cost_direct() {
        let grove_version = GroveVersion::latest();
        let op = GroveOp::BulkAppend {
            value: vec![99u8; 50],
        };
        let key = KeyInfo::KnownKey(b"bulk_key".to_vec());
        let layer_info = EstimatedLayerInformation {
            tree_type: TreeType::NormalTree,
            estimated_layer_count: ApproximateElements(5),
            estimated_layer_sizes: AllSubtrees(4, NoSumTrees, None),
        };
        let cost = op
            .average_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                &layer_info,
                None,
                BackwardsReferences::DontCheck,
                false,
                grove_version,
            )
            .cost_as_result()
            .expect("expected cost for bulk append");
        // BulkAppend includes parent replace cost plus buffer write + running
        // hash.
        assert!(
            cost.seek_count > 0,
            "expected seek_count > 0, got {}",
            cost.seek_count
        );
        assert!(
            cost.hash_node_calls > 0,
            "expected hash_node_calls > 0, got {}",
            cost.hash_node_calls
        );
        // Buffer entry write adds bytes equal to value length
        assert!(
            cost.storage_cost.added_bytes > 0,
            "expected added_bytes > 0, got {}",
            cost.storage_cost.added_bytes
        );
    }

    #[test]
    fn test_private_document_store_insert_average_case_cost_direct() {
        let grove_version = GroveVersion::latest();
        let op = GroveOp::PrivateDocumentStoreInsert {
            entry: vec![42u8; 64],
        };
        let key = KeyInfo::KnownKey(b"pds_key".to_vec());
        let layer_info = EstimatedLayerInformation {
            tree_type: TreeType::NormalTree,
            estimated_layer_count: ApproximateElements(5),
            estimated_layer_sizes: AllSubtrees(4, NoSumTrees, None),
        };
        let cost = op
            .average_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                &layer_info,
                Some(4),
                BackwardsReferences::DontCheck,
                false,
                grove_version,
            )
            .cost_as_result()
            .expect("expected cost for private document store insert");
        // PrivateDocumentStoreInsert mirrors BulkAppend: parent replace cost
        // plus buffer write + running hash; added bytes are entry-size
        // parametrized (the entry length is the committed entry_size).
        assert!(
            cost.seek_count > 0,
            "expected seek_count > 0, got {}",
            cost.seek_count
        );
        assert!(
            cost.hash_node_calls > 0,
            "expected hash_node_calls > 0, got {}",
            cost.hash_node_calls
        );
        assert!(
            cost.storage_cost.added_bytes >= 64,
            "expected added_bytes >= entry size, got {}",
            cost.storage_cost.added_bytes
        );

        // Entry-size parametrization: doubling the entry length grows the
        // added bytes by exactly the difference.
        let op_large = GroveOp::PrivateDocumentStoreInsert {
            entry: vec![42u8; 128],
        };
        let cost_large = op_large
            .average_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                &layer_info,
                Some(4),
                BackwardsReferences::DontCheck,
                false,
                grove_version,
            )
            .cost_as_result()
            .expect("expected cost for larger entry");

        // Undeclared layer must fail loudly rather than silently guessing a
        // chunk power, matching the CommitmentTreeInsert contract.
        assert!(
            op.average_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                &layer_info,
                None,
                BackwardsReferences::DontCheck,
                false,
                grove_version
            )
            .cost_as_result()
            .is_err(),
            "estimation without a declared PrivateDocumentStore layer must error"
        );

        // The estimate tracks the declared chunk power: a larger epoch means
        // a deeper dense-buffer model (more record reads and hashes) and a
        // smaller amortized compaction share — the hash figure is exactly
        // the model's plus the compaction bound plus the three roots.
        let small = op
            .average_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                &layer_info,
                Some(2),
                BackwardsReferences::DontCheck,
                false,
                grove_version,
            )
            .cost_as_result()
            .expect("cost at chunk_power 2");
        let big = op
            .average_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                &layer_info,
                Some(10),
                BackwardsReferences::DontCheck,
                false,
                grove_version,
            )
            .cost_as_result()
            .expect("cost at chunk_power 10");
        let own_hashes = |chunk_power: u8| {
            super::super::dense_buffer_model(chunk_power)
                .cost
                .hash_node_calls
                + grovedb_bulk_append_tree::amortized_compaction_hashes(chunk_power)
                + 3
        };
        // What remains is the parent Merk's own hashing, the same at both.
        assert!(small.hash_node_calls >= own_hashes(2));
        assert_eq!(
            small.hash_node_calls - own_hashes(2),
            big.hash_node_calls - own_hashes(10),
            "the append's own hashes are the model's plus the compaction bound plus the roots"
        );
        assert!(
            big.storage_loaded_bytes > small.storage_loaded_bytes,
            "a larger declared epoch reads more records ({} vs {})",
            big.storage_loaded_bytes,
            small.storage_loaded_bytes
        );
        // An entry's ADDED storage is its long-term footprint — its share
        // of the chunk blob; the buffer slot it passes through is churn
        // (replaced). So doubling the entry grows added_bytes by 64, and
        // replaced_bytes by the slot's growth.
        assert_eq!(
            cost_large.storage_cost.added_bytes - cost.storage_cost.added_bytes,
            64
        );
        assert!(cost_large.storage_cost.replaced_bytes > cost.storage_cost.replaced_bytes);
    }

    #[test]
    fn test_dense_tree_insert_average_case_cost_direct() {
        let grove_version = GroveVersion::latest();
        let op = GroveOp::DenseTreeInsert {
            value: vec![77u8; 32],
        };
        let key = KeyInfo::KnownKey(b"dense_key".to_vec());
        let layer_info = EstimatedLayerInformation {
            tree_type: TreeType::NormalTree,
            estimated_layer_count: ApproximateElements(5),
            estimated_layer_sizes: AllSubtrees(4, NoSumTrees, None),
        };
        let cost = op
            .average_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                &layer_info,
                None,
                BackwardsReferences::DontCheck,
                false,
                grove_version,
            )
            .cost_as_result()
            .expect("expected cost for dense tree insert");
        // DenseTreeInsert includes parent replace cost plus value write and
        // full root recomputation (AVG_COUNT reads + hashes).
        assert!(
            cost.seek_count > 0,
            "expected seek_count > 0, got {}",
            cost.seek_count
        );
        assert!(
            cost.hash_node_calls > 0,
            "expected hash_node_calls > 0, got {}",
            cost.hash_node_calls
        );
        assert!(
            cost.storage_cost.added_bytes > 0,
            "expected added_bytes > 0, got {}",
            cost.storage_cost.added_bytes
        );
        assert!(
            cost.storage_loaded_bytes > 0,
            "expected storage_loaded_bytes > 0, got {}",
            cost.storage_loaded_bytes
        );
    }

    #[test]
    fn test_replace_non_merk_tree_root_average_case_cost_direct() {
        let grove_version = GroveVersion::latest();
        let op = GroveOp::ReplaceNonMerkTreeRoot {
            hash: [0xABu8; 32],
            meta: NonMerkTreeMeta::CommitmentTree {
                total_count: 100,
                chunk_power: 4,
            },
        };
        let key = KeyInfo::KnownKey(b"nmerk_key".to_vec());
        let layer_info = EstimatedLayerInformation {
            tree_type: TreeType::NormalTree,
            estimated_layer_count: ApproximateElements(5),
            estimated_layer_sizes: AllSubtrees(4, NoSumTrees, None),
        };
        let cost = op
            .average_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                &layer_info,
                None,
                BackwardsReferences::DontCheck,
                false,
                grove_version,
            )
            .cost_as_result()
            .expect("expected cost for replace non-merk tree root");
        // ReplaceNonMerkTreeRoot delegates to average_case_merk_replace_tree.
        assert!(
            cost.seek_count > 0,
            "expected seek_count > 0, got {}",
            cost.seek_count
        );
        assert!(
            cost.hash_node_calls > 0,
            "expected hash_node_calls > 0, got {}",
            cost.hash_node_calls
        );
    }

    #[test]
    fn test_insert_non_merk_tree_average_case_cost_direct() {
        let grove_version = GroveVersion::latest();
        let op = GroveOp::InsertNonMerkTree {
            hash: [0xCDu8; 32],
            root_key: None,
            flags: None,
            aggregate_data: AggregateData::NoAggregateData,
            meta: NonMerkTreeMeta::MmrTree { mmr_size: 50 },

            non_counted: false,
        };
        let key = KeyInfo::KnownKey(b"inmerk_key".to_vec());
        let layer_info = EstimatedLayerInformation {
            tree_type: TreeType::NormalTree,
            estimated_layer_count: ApproximateElements(0),
            estimated_layer_sizes: AllSubtrees(4, NoSumTrees, None),
        };
        let cost = op
            .average_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                &layer_info,
                None,
                BackwardsReferences::DontCheck,
                false,
                grove_version,
            )
            .cost_as_result()
            .expect("expected cost for insert non-merk tree");
        // InsertNonMerkTree delegates to average_case_merk_insert_tree.
        assert!(
            cost.seek_count > 0,
            "expected seek_count > 0, got {}",
            cost.seek_count
        );
        assert!(
            cost.hash_node_calls > 0,
            "expected hash_node_calls > 0, got {}",
            cost.hash_node_calls
        );
        // Inserting a new tree adds bytes.
        assert!(
            cost.storage_cost.added_bytes > 0,
            "expected added_bytes > 0, got {}",
            cost.storage_cost.added_bytes
        );
    }

    /// Covers the wrapper-byte accounting in
    /// `GroveOp::InsertTreeWithRootHash::average_case_cost`. Each
    /// wrapper bit (`non_counted` / `not_summed` /
    /// `not_counted_or_summed`) prepends one bincode discriminant byte
    /// to the rebuilt tree element; the cost estimator must include it
    /// in `value_len`. Before the fix the arm dropped the wrapper byte
    /// entirely. The three bits are mutually exclusive on any element
    /// — we vary one at a time.
    #[test]
    fn test_insert_tree_with_root_hash_wrapper_bits_average_case_cost_direct() {
        let grove_version = GroveVersion::latest();
        let key = KeyInfo::KnownKey(b"merk_key".to_vec());
        let layer_info = EstimatedLayerInformation {
            tree_type: TreeType::NormalTree,
            estimated_layer_count: ApproximateElements(0),
            estimated_layer_sizes: AllSubtrees(4, NoSumTrees, None),
        };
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
            op.average_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                &layer_info,
                None,
                BackwardsReferences::DontCheck,
                false,
                grove_version,
            )
            .cost_as_result()
            .expect("expected cost for InsertTreeWithRootHash")
        };
        let bare = cost_for(false, false, false);
        let nc = cost_for(true, false, false);
        let ns = cost_for(false, true, false);
        let ncs = cost_for(false, false, true);
        // Each wrapper bit must increase the estimated value_len by at
        // least the +1 wrapper byte. We use `>=` because `add_bytes`
        // can also pick up the varint-required-space overhead at
        // payload-size boundaries.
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
    /// `GroveOp::InsertNonMerkTree::average_case_cost`. Non-Merk trees
    /// only carry the `non_counted` wrapper bit (they're never
    /// sum-bearing).
    #[test]
    fn test_insert_non_merk_tree_non_counted_average_case_cost_direct() {
        let grove_version = GroveVersion::latest();
        let key = KeyInfo::KnownKey(b"inmerk_key".to_vec());
        let layer_info = EstimatedLayerInformation {
            tree_type: TreeType::NormalTree,
            estimated_layer_count: ApproximateElements(0),
            estimated_layer_sizes: AllSubtrees(4, NoSumTrees, None),
        };
        let cost_for = |non_counted: bool| {
            let op = GroveOp::InsertNonMerkTree {
                hash: [0xCDu8; 32],
                root_key: None,
                flags: None,
                aggregate_data: AggregateData::NoAggregateData,
                meta: NonMerkTreeMeta::MmrTree { mmr_size: 50 },
                non_counted,
            };
            op.average_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                &layer_info,
                None,
                BackwardsReferences::DontCheck,
                false,
                grove_version,
            )
            .cost_as_result()
            .expect("expected cost for InsertNonMerkTree")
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

    /// Covers the `GroveOp::ReplaceAggregateIndexedTreeRootKeys` arm in
    /// `average_case_cost`. Cost shape is equivalent to
    /// `ReplaceTreeRootKey` at this level (the dual-Merk update on the
    /// secondary is accounted for at the cidx primary level inside
    /// `execute_ops_on_path`, not here).
    #[test]
    fn test_replace_aggregate_indexed_tree_root_keys_average_case_cost_direct() {
        let grove_version = GroveVersion::latest();
        let key = KeyInfo::KnownKey(b"agg_idx".to_vec());
        let layer_info = EstimatedLayerInformation {
            tree_type: TreeType::NormalTree,
            estimated_layer_count: ApproximateElements(8),
            estimated_layer_sizes: AllSubtrees(4, NoSumTrees, None),
        };

        // Both AggregateData::Count and AggregateData::ProvableCount
        // route through the same `worst_case_merk_replace_tree` shape;
        // here we just confirm the arm yields a non-trivial cost.
        let op_count = GroveOp::ReplaceAggregateIndexedTreeRootKeys {
            primary_hash: [0xCDu8; 32],
            primary_root_key: Some(b"prk".to_vec()),
            primary_aggregate_data: AggregateData::Count(123),
            axes: vec![(0u8, [0xEFu8; 32], Some(b"srk".to_vec()))],
        };
        let cost_count = op_count
            .average_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                &layer_info,
                None,
                BackwardsReferences::DontCheck,
                false,
                grove_version,
            )
            .cost_as_result()
            .expect("expected average case cost for Count cidx replace");
        assert!(cost_count.seek_count > 0 || cost_count.hash_node_calls > 0);

        let op_pcount = GroveOp::ReplaceAggregateIndexedTreeRootKeys {
            primary_hash: [9u8; 32],
            primary_root_key: None,
            primary_aggregate_data: AggregateData::ProvableCount(11),
            axes: vec![(0u8, [8u8; 32], None)],
        };
        let cost_pcount = op_pcount
            .average_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                &layer_info,
                None,
                BackwardsReferences::DontCheck,
                true,
                grove_version,
            )
            .cost_as_result()
            .expect("expected average case cost for ProvableCount cidx replace (propagate)");
        assert!(
            cost_pcount.seek_count >= cost_count.seek_count
                || cost_pcount.hash_node_calls >= cost_count.hash_node_calls,
            "propagate=true cost should be >= non-propagate baseline; pcount={:?}, count={:?}",
            cost_pcount,
            cost_count,
        );
    }

    #[cfg(grovedb_test_engine)]
    /// The estimator must not UNDER-report an indexed-tree batch.
    ///
    /// The per-axis secondary Merk work (open + delete-old + insert-new +
    /// re-root) is charged from the primary's layer information; before that
    /// it was charged nowhere, so the estimate came in well under actual on
    /// exactly the ops a fee reservation is computed from. Estimates for
    /// indexed trees are an upper bound rather than an equality (the axis set
    /// of a PCPSIT is not visible to the estimator, so the worst case of three
    /// axes is charged), hence >= rather than the eq() other tests use.
    #[test]
    fn test_batch_indexed_tree_insert_average_case_cost_is_not_under_actual() {
        let grove_version = GroveVersion::latest();
        let db = make_empty_grovedb();
        let tx = db.start_transaction();

        // A PCIT holding one item.
        db.insert(
            EMPTY_PATH,
            b"cidx",
            Element::empty_provable_count_indexed_tree(),
            None,
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("create pcit");

        let ops = dont_check(vec![QualifiedGroveDbOp::insert_or_replace_op(
            vec![b"cidx".to_vec()],
            b"k1".to_vec(),
            Element::new_item(b"v1".to_vec()),
        )]);

        let mut paths = HashMap::new();
        paths.insert(
            KeyInfoPath(vec![]),
            EstimatedLayerInformation {
                tree_type: TreeType::NormalTree,
                estimated_layer_count: ApproximateElements(1),
                estimated_layer_sizes: AllSubtrees(4, NoSumTrees, None),
            },
        );
        // The PRIMARY's layer — this is what the secondary's shape is derived
        // from.
        paths.insert(
            KeyInfoPath(vec![KeyInfo::KnownKey(b"cidx".to_vec())]),
            EstimatedLayerInformation {
                tree_type: TreeType::ProvableCountIndexedTree,
                estimated_layer_count: ApproximateElements(1),
                estimated_layer_sizes: AllItems(2, 2, None),
            },
        );

        let average_case_cost = GroveDb::estimated_case_operations_for_batch(
            AverageCaseCostsType(paths),
            ops.clone(),
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("expected to get average case costs");

        let cost = db
            .apply_batch(ops, None, Some(&tx), grove_version)
            .cost_as_result()
            .expect("expected to apply batch");

        assert!(
            average_case_cost.seek_count >= cost.seek_count,
            "estimated seeks {} must not be under actual {}",
            average_case_cost.seek_count,
            cost.seek_count
        );
        assert!(
            average_case_cost.storage_cost.added_bytes >= cost.storage_cost.added_bytes,
            "estimated added_bytes {} must not be under actual {}",
            average_case_cost.storage_cost.added_bytes,
            cost.storage_cost.added_bytes
        );
        assert!(
            average_case_cost.hash_node_calls >= cost.hash_node_calls,
            "estimated hash_node_calls {} must not be under actual {}",
            average_case_cost.hash_node_calls,
            cost.hash_node_calls
        );
    }

    #[cfg(grovedb_test_engine)]
    /// The spec's intentional write amplification, measured: a VALUE-ONLY
    /// update — same count, same sum, different bytes — still rewrites the
    /// canonical row, because the row binds the primary node's commitment
    /// and that moved. This is the case the estimate is most tempted to
    /// skip ("aggregates unchanged ⇒ no secondary write"), so it gets its
    /// own estimated-vs-actual fixture rather than riding on the insert
    /// ones above.
    ///
    /// `storage_loaded_bytes` is asserted here and not in the insert tests:
    /// an update is where the mirror's bracketing primary reads (pre- and
    /// post-state, each a node get plus a value-hash get) actually hit
    /// existing nodes, so this is the fixture that would catch those reads
    /// going uncharged. Write bytes are asserted as added+replaced
    /// combined: the estimator models the row rewrite as delete+insert
    /// (added), the real apply as an in-place replace (replaced), so the
    /// per-dimension split differs by construction while the total must
    /// not come in under.
    #[test]
    fn test_batch_indexed_value_only_update_average_case_cost_is_not_under_actual() {
        let grove_version = GroveVersion::latest();
        let db = make_empty_grovedb();
        let tx = db.start_transaction();

        db.insert(
            EMPTY_PATH,
            b"cidx",
            Element::empty_provable_count_indexed_tree(),
            None,
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("create pcit");
        db.insert_into_count_indexed_tree(
            [b"cidx".as_ref()].as_ref(),
            b"k1",
            Element::new_item(b"v1".to_vec()),
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("seed entry");

        // Same key, same count contribution, different bytes.
        let ops = dont_check(vec![QualifiedGroveDbOp::replace_op(
            vec![b"cidx".to_vec()],
            b"k1".to_vec(),
            Element::new_item(b"v2".to_vec()),
        )]);

        let mut paths = HashMap::new();
        paths.insert(
            KeyInfoPath(vec![]),
            EstimatedLayerInformation {
                tree_type: TreeType::NormalTree,
                estimated_layer_count: ApproximateElements(1),
                estimated_layer_sizes: AllSubtrees(4, NoSumTrees, None),
            },
        );
        paths.insert(
            KeyInfoPath(vec![KeyInfo::KnownKey(b"cidx".to_vec())]),
            EstimatedLayerInformation {
                tree_type: TreeType::ProvableCountIndexedTree,
                estimated_layer_count: ApproximateElements(1),
                estimated_layer_sizes: AllItems(2, 2, None),
            },
        );

        let est = GroveDb::estimated_case_operations_for_batch(
            AverageCaseCostsType(paths),
            ops.clone(),
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("estimate");

        let actual = db
            .apply_batch(ops, None, Some(&tx), grove_version)
            .cost_as_result()
            .expect("apply value-only update");

        assert!(
            est.seek_count >= actual.seek_count,
            "estimated seeks {} must not be under actual {}",
            est.seek_count,
            actual.seek_count
        );
        assert!(
            est.storage_loaded_bytes >= actual.storage_loaded_bytes,
            "estimated storage_loaded_bytes {} must not be under actual {}",
            est.storage_loaded_bytes,
            actual.storage_loaded_bytes
        );
        assert!(
            est.storage_cost.added_bytes >= actual.storage_cost.added_bytes,
            "estimated added_bytes {} must not be under actual {}",
            est.storage_cost.added_bytes,
            actual.storage_cost.added_bytes
        );
        let est_written =
            est.storage_cost.added_bytes as u64 + est.storage_cost.replaced_bytes as u64;
        let actual_written =
            actual.storage_cost.added_bytes as u64 + actual.storage_cost.replaced_bytes as u64;
        assert!(
            est_written >= actual_written,
            "estimated written bytes {est_written} (added+replaced) must not be under actual \
             {actual_written}"
        );
        assert!(
            est.hash_node_calls >= actual.hash_node_calls,
            "estimated hash_node_calls {} must not be under actual {}",
            est.hash_node_calls,
            actual.hash_node_calls
        );
    }

    #[cfg(grovedb_test_engine)]
    /// The multi-axis form of the value-only fixture above: a PCPSIT
    /// rewrites the row on EVERY configured axis when the entry's
    /// commitment moves, so the amplification is per-axis and the estimate
    /// must scale with it. Same-sum, same-count, different bytes — sort
    /// keys stay put on all three axes and only the bound commitment moves.
    #[test]
    fn test_batch_pcpsit_value_only_update_average_case_cost_is_not_under_actual() {
        let grove_version = GroveVersion::latest();
        let db = make_empty_grovedb();
        let tx = db.start_transaction();

        db.insert(
            EMPTY_PATH,
            b"idx",
            Element::empty_provable_count_provable_sum_indexed_tree(vec![
                (0u8, None),
                (1u8, None),
                (2u8, None),
            ])
            .expect("canonical axes"),
            None,
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("create pcpsit");
        db.insert_into_provable_count_provable_sum_indexed_tree(
            [b"idx".as_ref()].as_ref(),
            b"k1",
            Element::new_item_with_sum_item(b"v1".to_vec(), 777),
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("seed entry");

        let ops = dont_check(vec![QualifiedGroveDbOp::replace_op(
            vec![b"idx".to_vec()],
            b"k1".to_vec(),
            Element::new_item_with_sum_item(b"v2".to_vec(), 777),
        )]);

        let mut paths = HashMap::new();
        paths.insert(
            KeyInfoPath(vec![]),
            EstimatedLayerInformation {
                tree_type: TreeType::NormalTree,
                estimated_layer_count: ApproximateElements(1),
                estimated_layer_sizes: AllSubtrees(3, NoSumTrees, None),
            },
        );
        paths.insert(
            KeyInfoPath(vec![KeyInfo::KnownKey(b"idx".to_vec())]),
            EstimatedLayerInformation {
                tree_type: TreeType::ProvableCountProvableSumIndexedTree,
                estimated_layer_count: ApproximateElements(1),
                estimated_layer_sizes:
                    grovedb_merk::estimated_costs::average_case_costs::EstimatedLayerSizes::AllItemsWithSumItem(2, 2, None),
            },
        );

        let est = GroveDb::estimated_case_operations_for_batch(
            AverageCaseCostsType(paths),
            ops.clone(),
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("estimate");

        let actual = db
            .apply_batch(ops, None, Some(&tx), grove_version)
            .cost_as_result()
            .expect("apply value-only update");

        assert!(
            est.seek_count >= actual.seek_count,
            "estimated seeks {} must not be under actual {}",
            est.seek_count,
            actual.seek_count
        );
        assert!(
            est.storage_loaded_bytes >= actual.storage_loaded_bytes,
            "estimated storage_loaded_bytes {} must not be under actual {}",
            est.storage_loaded_bytes,
            actual.storage_loaded_bytes
        );
        assert!(
            est.storage_cost.added_bytes >= actual.storage_cost.added_bytes,
            "estimated added_bytes {} must not be under actual {}",
            est.storage_cost.added_bytes,
            actual.storage_cost.added_bytes
        );
        let est_written =
            est.storage_cost.added_bytes as u64 + est.storage_cost.replaced_bytes as u64;
        let actual_written =
            actual.storage_cost.added_bytes as u64 + actual.storage_cost.replaced_bytes as u64;
        assert!(
            est_written >= actual_written,
            "estimated written bytes {est_written} (added+replaced) must not be under actual \
             {actual_written}"
        );
        assert!(
            est.hash_node_calls >= actual.hash_node_calls,
            "estimated hash_node_calls {} must not be under actual {}",
            est.hash_node_calls,
            actual.hash_node_calls
        );
    }

    #[cfg(grovedb_test_engine)]
    /// The mirror charge must scale with the number of keys a batch mutates
    /// in an indexed primary, not be a flat per-level constant.
    ///
    /// The real mirror does one delete+insert per captured key on every axis,
    /// so a flat charge undercharges in proportion to batch width — the exact
    /// direction that lets an attacker buy unpaid work.
    #[test]
    fn test_batch_indexed_tree_mirror_cost_scales_with_batch_width() {
        let grove_version = GroveVersion::latest();

        let estimate_for = |n: usize| {
            let db = make_empty_grovedb();
            let tx = db.start_transaction();
            db.insert(
                EMPTY_PATH,
                b"cidx",
                Element::empty_provable_count_indexed_tree(),
                None,
                Some(&tx),
                grove_version,
            )
            .unwrap()
            .expect("create pcit");

            let ops: Vec<_> = (0..n)
                .map(|i| {
                    QualifiedGroveDbOp::insert_or_replace_op(
                        vec![b"cidx".to_vec()],
                        vec![b'k', i as u8],
                        Element::new_item(b"v".to_vec()),
                    )
                })
                .collect();

            let mut paths = HashMap::new();
            paths.insert(
                KeyInfoPath(vec![]),
                EstimatedLayerInformation {
                    tree_type: TreeType::NormalTree,
                    estimated_layer_count: ApproximateElements(1),
                    estimated_layer_sizes: AllSubtrees(4, NoSumTrees, None),
                },
            );
            paths.insert(
                KeyInfoPath(vec![KeyInfo::KnownKey(b"cidx".to_vec())]),
                EstimatedLayerInformation {
                    tree_type: TreeType::ProvableCountIndexedTree,
                    estimated_layer_count: ApproximateElements(n as u32),
                    estimated_layer_sizes: AllItems(2, 2, None),
                },
            );

            GroveDb::estimated_case_operations_for_batch(
                AverageCaseCostsType(paths),
                ops,
                None,
                |_cost, _old_flags, _new_flags| Ok(false),
                |_flags, _removed_key_bytes, _removed_value_bytes| {
                    Ok((NoStorageRemoval, NoStorageRemoval))
                },
                grove_version,
            )
            .cost_as_result()
            .expect("expected average case costs")
        };

        let one = estimate_for(1);
        let four = estimate_for(4);

        assert!(
            four.storage_cost.added_bytes > one.storage_cost.added_bytes,
            "a 4-key batch must be charged more mirror work than a 1-key batch \
             (1-key: {one:?}, 4-key: {four:?})"
        );
        assert!(
            four.seek_count > one.seek_count,
            "seek count must scale with the number of mirrored keys \
             (1-key: {}, 4-key: {})",
            one.seek_count,
            four.seek_count
        );
    }

    #[cfg(grovedb_test_engine)]
    /// The ≥-actual contract must hold for the MULTI-axis variant, not just
    /// PCIT. The sum and avg axes' secondary rows (`SumItem`,
    /// `ItemWithSumItem`) are larger than the count axis's empty `Item`;
    /// sizing all three as an empty item put the PCPSIT estimate ~25 bytes
    /// per key UNDER actual `added_bytes` — and the PCIT-only test above
    /// could never see it because there the shapes coincide.
    ///
    /// The inserted elements carry worst-width sums (9-byte varint) on
    /// purpose: `average_case_merk_insert_element` sizes non-tree elements by
    /// their actual serialized size while the real charge always uses the
    /// fixed worst-case sum width, a PRE-EXISTING gap shared with live sum
    /// trees that this PR neither introduced nor may change (live estimator
    /// outputs feed fees). Worst-width sums make actual serialized size equal
    /// the charged width, so what this test pins is the indexed machinery's
    /// own contract, not that unrelated gap.
    #[test]
    fn test_batch_pcpsit_insert_average_case_cost_is_not_under_actual() {
        let grove_version = GroveVersion::latest();
        // Worst varint width, but small enough that eight of them cannot
        // overflow the primary's i64 sum aggregate.
        let worst_width_sum = i64::MAX >> 8;
        for n in [1usize, 4, 8] {
            let db = make_empty_grovedb();
            let tx = db.start_transaction();
            db.insert(
                EMPTY_PATH,
                b"idx",
                Element::empty_provable_count_provable_sum_indexed_tree(vec![
                    (0u8, None),
                    (1u8, None),
                    (2u8, None),
                ])
                .expect("canonical axes"),
                None,
                Some(&tx),
                grove_version,
            )
            .unwrap()
            .expect("create pcpsit");

            let ops: Vec<_> = (0..n)
                .map(|i| {
                    QualifiedGroveDbOp::insert_or_replace_op(
                        vec![b"idx".to_vec()],
                        vec![b'k', i as u8],
                        Element::new_item_with_sum_item(b"v".to_vec(), worst_width_sum - i as i64),
                    )
                })
                .collect();

            let mut paths = HashMap::new();
            paths.insert(
                KeyInfoPath(vec![]),
                EstimatedLayerInformation {
                    tree_type: TreeType::NormalTree,
                    estimated_layer_count: ApproximateElements(1),
                    estimated_layer_sizes: AllSubtrees(3, NoSumTrees, None),
                },
            );
            paths.insert(
                KeyInfoPath(vec![KeyInfo::KnownKey(b"idx".to_vec())]),
                EstimatedLayerInformation {
                    tree_type: TreeType::ProvableCountProvableSumIndexedTree,
                    estimated_layer_count: ApproximateElements(n as u32),
                    estimated_layer_sizes:
                        grovedb_merk::estimated_costs::average_case_costs::EstimatedLayerSizes::AllItemsWithSumItem(2, 2, None),
                },
            );

            let est = GroveDb::estimated_case_operations_for_batch(
                AverageCaseCostsType(paths),
                ops.clone(),
                None,
                |_cost, _old_flags, _new_flags| Ok(false),
                |_flags, _removed_key_bytes, _removed_value_bytes| {
                    Ok((NoStorageRemoval, NoStorageRemoval))
                },
                grove_version,
            )
            .cost_as_result()
            .expect("estimate");

            let actual = db
                .apply_batch(ops, None, Some(&tx), grove_version)
                .cost_as_result()
                .expect("apply");

            assert!(
                est.storage_cost.added_bytes >= actual.storage_cost.added_bytes,
                "n={n}: estimated added_bytes {} must not be under actual {}",
                est.storage_cost.added_bytes,
                actual.storage_cost.added_bytes
            );
            assert!(
                est.seek_count >= actual.seek_count,
                "n={n}: estimated seeks {} must not be under actual {}",
                est.seek_count,
                actual.seek_count
            );
            assert!(
                est.hash_node_calls >= actual.hash_node_calls,
                "n={n}: estimated hash_node_calls {} must not be under actual {}",
                est.hash_node_calls,
                actual.hash_node_calls
            );
            assert!(
                est.storage_loaded_bytes >= actual.storage_loaded_bytes,
                "n={n}: estimated storage_loaded_bytes {} must not be under actual {}",
                est.storage_loaded_bytes,
                actual.storage_loaded_bytes
            );
        }
    }

    #[cfg(grovedb_test_engine)]
    /// The ≥-actual contract must also hold for the FRESH path: a batch that
    /// CREATES the indexed primary and populates it in one go exercises
    /// `InsertAggregateIndexedTreeRootKeys` (the insert-side bubble-up arm)
    /// instead of the replace arm the other contract tests reach.
    ///
    /// Worst-width sums for the same reason as the PCPSIT test above.
    #[test]
    fn test_batch_fresh_pcpsit_create_and_populate_average_case_cost_is_not_under_actual() {
        let grove_version = GroveVersion::latest();
        let worst_width_sum = i64::MAX >> 8;
        let db = make_empty_grovedb();
        let tx = db.start_transaction();

        let mut ops = vec![QualifiedGroveDbOp::insert_or_replace_op(
            vec![],
            b"idx".to_vec(),
            Element::empty_provable_count_provable_sum_indexed_tree(vec![
                (0u8, None),
                (1u8, None),
                (2u8, None),
            ])
            .expect("canonical axes"),
        )];
        ops.extend((0..4usize).map(|i| {
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"idx".to_vec()],
                vec![b'k', i as u8],
                Element::new_item_with_sum_item(b"v".to_vec(), worst_width_sum - i as i64),
            )
        }));

        let mut paths = HashMap::new();
        paths.insert(
            KeyInfoPath(vec![]),
            EstimatedLayerInformation {
                tree_type: TreeType::NormalTree,
                estimated_layer_count: ApproximateElements(1),
                estimated_layer_sizes: AllSubtrees(3, NoSumTrees, None),
            },
        );
        paths.insert(
            KeyInfoPath(vec![KeyInfo::KnownKey(b"idx".to_vec())]),
            EstimatedLayerInformation {
                tree_type: TreeType::ProvableCountProvableSumIndexedTree,
                estimated_layer_count: ApproximateElements(4),
                estimated_layer_sizes:
                    grovedb_merk::estimated_costs::average_case_costs::EstimatedLayerSizes::AllItemsWithSumItem(2, 2, None),
            },
        );

        let est = GroveDb::estimated_case_operations_for_batch(
            AverageCaseCostsType(paths),
            ops.clone(),
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("estimate");

        let actual = db
            .apply_batch(ops, None, Some(&tx), grove_version)
            .cost_as_result()
            .expect("apply");

        assert!(
            est.storage_cost.added_bytes >= actual.storage_cost.added_bytes,
            "estimated added_bytes {} must not be under actual {}",
            est.storage_cost.added_bytes,
            actual.storage_cost.added_bytes
        );
        assert!(
            est.seek_count >= actual.seek_count,
            "estimated seeks {} must not be under actual {}",
            est.seek_count,
            actual.seek_count
        );
        assert!(
            est.hash_node_calls >= actual.hash_node_calls,
            "estimated hash_node_calls {} must not be under actual {}",
            est.hash_node_calls,
            actual.hash_node_calls
        );
        assert!(
            est.storage_loaded_bytes >= actual.storage_loaded_bytes,
            "estimated storage_loaded_bytes {} must not be under actual {}",
            est.storage_loaded_bytes,
            actual.storage_loaded_bytes
        );
    }

    /// Replay guarantee: the V1..V3 average-case CommitmentTreeInsert arm
    /// must keep producing the LEGACY numbers byte-for-byte — 33 Sinsemilla
    /// hashes, a 554-byte frontier charged as replaced and loaded bytes,
    /// 1 blake3, 3 seeks on top of the parent-node replace — because
    /// historical admission bounds were computed with them. The upper-bound
    /// model is gated to V4+ (`average_case_commitment_tree_insert`).
    #[test]
    fn test_commitment_tree_insert_average_case_cost_pinned_before_v4() {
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
        let layer_info = EstimatedLayerInformation {
            tree_type: TreeType::NormalTree,
            estimated_layer_count: EstimatedLevel(1, false),
            estimated_layer_sizes: AllSubtrees(4, NoSumTrees, None),
        };

        let arm_cost = op
            .average_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                &layer_info,
                None,
                BackwardsReferences::DontCheck,
                false,
                grove_version,
            )
            .cost_as_result()
            .expect("expected V3 average case cost");
        // A declared chunk power must not change the V3 output — the
        // declared-layer machinery is part of the V4+ model only.
        let arm_cost_with_declared_chunk_power = op
            .average_case_cost(
                &KeyInfoPath(vec![]),
                &key,
                &layer_info,
                Some(4),
                BackwardsReferences::DontCheck,
                false,
                grove_version,
            )
            .cost_as_result()
            .expect("expected V3 average case cost with declared chunk power");
        assert_eq!(arm_cost, arm_cost_with_declared_chunk_power);

        let replace_part = GroveDb::average_case_merk_replace_tree(
            &key,
            &layer_info,
            grovedb_merk::tree_type::TreeType::CommitmentTree(0),
            false,
            grove_version,
        )
        .cost_as_result()
        .expect("expected replace-tree part");
        let legacy_flat = OperationCost {
            seek_count: 3,
            storage_cost: StorageCost {
                added_bytes: 96 + payload_len,
                replaced_bytes: 554,
                removed_bytes: NoStorageRemoval,
            },
            storage_loaded_bytes: 554,
            hash_node_calls: 1,
            sinsemilla_hash_calls: 33,
        };
        assert_eq!(
            arm_cost,
            replace_part + legacy_flat,
            "V3 average-case CommitmentTreeInsert output changed — this breaks replay of \
             historical admission bounds",
        );
    }

    /// One batch creating an aggregating tree together with one child, and
    /// the layer information describing it.
    fn aggregate_tree_created_with_child(
        tree_type: TreeType,
        tree: Element,
    ) -> (
        Vec<QualifiedGroveDbOp>,
        HashMap<KeyInfoPath, EstimatedLayerInformation>,
    ) {
        // A plain item, which every aggregating tree accepts: the case under
        // test is the tree element, not its child.
        let ops = dont_check(vec![
            QualifiedGroveDbOp::insert_or_replace_op(vec![], b"agg".to_vec(), tree),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"agg".to_vec()],
                b"k1".to_vec(),
                Element::new_item(b"v1".to_vec()),
            ),
        ]);

        let mut paths = HashMap::new();
        paths.insert(
            KeyInfoPath(vec![]),
            EstimatedLayerInformation {
                tree_type: TreeType::NormalTree,
                estimated_layer_count: ApproximateElements(1),
                estimated_layer_sizes: AllSubtrees(3, NoSumTrees, None),
            },
        );
        paths.insert(
            KeyInfoPath(vec![KeyInfo::KnownKey(b"agg".to_vec())]),
            EstimatedLayerInformation {
                tree_type,
                estimated_layer_count: ApproximateElements(1),
                estimated_layer_sizes: AllItems(2, 2, None),
            },
        );
        (ops, paths)
    }

    /// The average-case added bytes of [`aggregate_tree_created_with_child`].
    fn aggregate_tree_created_with_child_estimated_added_bytes(
        tree_type: TreeType,
        tree: Element,
        grove_version: &GroveVersion,
    ) -> u32 {
        let (ops, paths) = aggregate_tree_created_with_child(tree_type, tree);
        GroveDb::estimated_case_operations_for_batch(
            AverageCaseCostsType(paths),
            ops,
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("expected to get average case costs")
        .storage_cost
        .added_bytes
    }

    /// Every aggregating tree created in the same batch as its contents, with
    /// the bytes its aggregate adds to the tree element (its cost size above
    /// a plain tree's).
    fn aggregate_trees_with_aggregate_bytes() -> Vec<(TreeType, Element, u32)> {
        vec![
            (TreeType::SumTree, Element::empty_sum_tree(), 9),
            (TreeType::BigSumTree, Element::empty_big_sum_tree(), 16),
            (TreeType::CountTree, Element::empty_count_tree(), 9),
            (TreeType::CountSumTree, Element::empty_count_sum_tree(), 18),
            (
                TreeType::ProvableCountTree,
                Element::empty_provable_count_tree(),
                9,
            ),
            (
                TreeType::ProvableCountSumTree,
                Element::empty_provable_count_sum_tree(),
                18,
            ),
            (
                TreeType::ProvableSumTree,
                Element::empty_provable_sum_tree(),
                9,
            ),
            (
                TreeType::ProvableCountProvableSumTree,
                Element::empty_provable_count_provable_sum_tree(),
                18,
            ),
        ]
    }

    #[cfg(grovedb_test_engine)]
    /// A sum, count or count-sum tree inserted in the same batch as its
    /// contents is written as `InsertTreeWithRootHash`, which the estimator
    /// sizes by the aggregate the tree's level reports. From V4 every level
    /// reports the aggregate of its own type, so the estimate's added bytes
    /// are the applied ones for every aggregating tree type.
    #[test]
    fn test_batch_aggregate_tree_created_with_contents_average_case_added_bytes_match_actual() {
        let grove_version = GroveVersion::latest();
        for (tree_type, tree, _) in aggregate_trees_with_aggregate_bytes() {
            let estimated = aggregate_tree_created_with_child_estimated_added_bytes(
                tree_type,
                tree.clone(),
                grove_version,
            );
            let (ops, _) = aggregate_tree_created_with_child(tree_type, tree);
            let applied = make_empty_grovedb()
                .apply_batch(ops, None, None, grove_version)
                .cost_as_result()
                .expect("expected to apply batch")
                .storage_cost
                .added_bytes;
            assert_eq!(
                estimated, applied,
                "{tree_type}: estimated added_bytes must be the applied ones",
            );
        }
    }

    /// Replay guarantee: before V4 the estimator sizes these trees as plain
    /// ones, short of exactly their aggregate bytes, because historical
    /// admission bounds were computed that way
    /// (`average_case_propagated_aggregate_kind`).
    #[test]
    fn test_batch_aggregate_tree_created_with_contents_average_case_pinned_before_v4() {
        use grovedb_version::version::v3::GROVE_V3;
        let grove_version = GroveVersion::latest();
        for (tree_type, tree, aggregate_bytes) in aggregate_trees_with_aggregate_bytes() {
            let estimated_v4 = aggregate_tree_created_with_child_estimated_added_bytes(
                tree_type,
                tree.clone(),
                grove_version,
            );
            let estimated_v3 =
                aggregate_tree_created_with_child_estimated_added_bytes(tree_type, tree, &GROVE_V3);
            assert_eq!(
                estimated_v4 - estimated_v3,
                aggregate_bytes,
                "{tree_type}: V3 must size the tree as a plain one",
            );
        }
    }

    #[test]
    fn test_average_case_propagated_aggregate_kind_unknown_version_is_refused() {
        use grovedb_version::version::v4::GROVE_V4;

        let mut unknown = GROVE_V4.clone();
        unknown
            .grovedb_versions
            .operations
            .average_case
            .average_case_propagated_aggregate_kind = 9;
        let (ops, paths) =
            aggregate_tree_created_with_child(TreeType::SumTree, Element::empty_sum_tree());
        let result = GroveDb::estimated_case_operations_for_batch(
            AverageCaseCostsType(paths),
            ops,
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
                assert_eq!(method, "average_case_propagated_aggregate_kind");
                assert_eq!(known_versions, vec![0, 1]);
                assert_eq!(received, 9);
            }
            other => panic!("expected an unknown version error, got {other:?}"),
        }
    }

    /// Sum-bearing items, each with the aggregating tree it is placed under:
    /// a sum needs a sum-carrying parent, and `NonCounted` only changes
    /// anything under a count tree.
    fn sum_bearing_children() -> Vec<(TreeType, Element, Element)> {
        let flags = Some(vec![1, 2, 3]);
        let non_counted = |element| {
            Element::new_non_counted(element).expect("expected a sum item to wrap as non-counted")
        };
        vec![
            (
                TreeType::SumTree,
                Element::empty_sum_tree(),
                Element::new_sum_item(-3),
            ),
            (
                TreeType::SumTree,
                Element::empty_sum_tree(),
                Element::new_sum_item_with_flags(-3, flags.clone()),
            ),
            (
                TreeType::SumTree,
                Element::empty_sum_tree(),
                Element::new_item_with_sum_item(b"v1".to_vec(), -3),
            ),
            (
                TreeType::SumTree,
                Element::empty_sum_tree(),
                Element::new_item_with_sum_item_with_flags(b"v1".to_vec(), -3, flags),
            ),
            (
                TreeType::CountSumTree,
                Element::empty_count_sum_tree(),
                non_counted(Element::new_sum_item(-3)),
            ),
            (
                TreeType::CountSumTree,
                Element::empty_count_sum_tree(),
                non_counted(Element::new_item_with_sum_item(b"v1".to_vec(), -3)),
            ),
        ]
    }

    /// The average-case cost of `ops`, described by `paths`.
    fn average_case_cost(
        paths: HashMap<KeyInfoPath, EstimatedLayerInformation>,
        ops: Vec<QualifiedGroveDbOp>,
        grove_version: &GroveVersion,
    ) -> OperationCost {
        GroveDb::estimated_case_operations_for_batch(
            AverageCaseCostsType(paths),
            ops,
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            grove_version,
        )
        .cost_as_result()
        .expect("expected to get average case costs")
    }

    #[cfg(grovedb_test_engine)]
    /// The average-case and applied costs of one batch creating an
    /// aggregating tree `agg` together with its only child `k1`, on an empty
    /// db.
    fn child_created_with_its_tree_costs(
        tree_type: TreeType,
        tree: Element,
        child: Element,
        grove_version: &GroveVersion,
    ) -> (OperationCost, OperationCost) {
        let (_, paths) = aggregate_tree_created_with_child(tree_type, tree.clone());
        let ops = dont_check(vec![
            QualifiedGroveDbOp::insert_or_replace_op(vec![], b"agg".to_vec(), tree),
            QualifiedGroveDbOp::insert_or_replace_op(vec![b"agg".to_vec()], b"k1".to_vec(), child),
        ]);
        let estimated = average_case_cost(paths, ops.clone(), grove_version);
        let applied = make_empty_grovedb()
            .apply_batch(ops, None, None, grove_version)
            .cost_as_result()
            .expect("expected to apply batch");
        (estimated, applied)
    }

    #[cfg(grovedb_test_engine)]
    /// The average-case and applied costs of a batch replacing `child`, the
    /// only child `k1` of an aggregating tree `agg`, with itself.
    fn child_replaced_costs(
        tree_type: TreeType,
        tree: Element,
        child: Element,
        grove_version: &GroveVersion,
    ) -> (OperationCost, OperationCost) {
        let (_, paths) = aggregate_tree_created_with_child(tree_type, tree.clone());
        let db = make_empty_grovedb();
        db.insert(EMPTY_PATH, b"agg", tree, None, None, grove_version)
            .unwrap()
            .expect("expected to insert the tree");
        db.insert(
            [b"agg".as_slice()].as_ref(),
            b"k1",
            child.clone(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("expected to insert the child");
        let ops = dont_check(vec![QualifiedGroveDbOp::replace_op(
            vec![b"agg".to_vec()],
            b"k1".to_vec(),
            child,
        )]);
        let estimated = average_case_cost(paths, ops.clone(), grove_version);
        let applied = db
            .apply_batch(ops, None, None, grove_version)
            .cost_as_result()
            .expect("expected to apply batch");
        (estimated, applied)
    }

    #[cfg(grovedb_test_engine)]
    /// The apply writes a sum-bearing item with its specialized cost, which
    /// charges the sum value at its fixed 9-byte width. From V4 the estimate
    /// sizes it the same way, so the estimate's added bytes are the applied
    /// ones (`average_case_sum_item_cost_size`).
    #[test]
    fn test_batch_sum_bearing_item_created_with_its_tree_average_case_added_bytes_match_actual() {
        let grove_version = GroveVersion::latest();
        for (tree_type, tree, child) in sum_bearing_children() {
            let (estimated, applied) =
                child_created_with_its_tree_costs(tree_type, tree, child.clone(), grove_version);
            assert_eq!(
                estimated.storage_cost.added_bytes, applied.storage_cost.added_bytes,
                "{child}: estimated added_bytes must be the applied ones",
            );
        }
    }

    #[cfg(grovedb_test_engine)]
    /// A replace estimate over-counts its propagation, so only the replaced
    /// element's own share can be compared with the apply: replacing a
    /// sum-bearing item rather than a plain one must raise the estimate's
    /// replaced bytes by what it raises the applied ones. From V4 an
    /// `ItemWithSumItem` is sized by its specialized cost, as a `SumItem`
    /// already was (`average_case_sum_item_cost_size`).
    #[test]
    fn test_batch_sum_bearing_item_replace_average_case_replaced_bytes_track_actual() {
        let grove_version = GroveVersion::latest();
        for (tree_type, tree, child) in sum_bearing_children() {
            let (item_estimated, item_applied) = child_replaced_costs(
                tree_type,
                tree.clone(),
                Element::new_item(b"v1".to_vec()),
                grove_version,
            );
            let (estimated, applied) =
                child_replaced_costs(tree_type, tree, child.clone(), grove_version);
            assert_eq!(
                estimated.storage_cost.replaced_bytes - item_estimated.storage_cost.replaced_bytes,
                applied.storage_cost.replaced_bytes - item_applied.storage_cost.replaced_bytes,
                "{child}: estimated replaced_bytes must rise over a plain item's as the applied \
                 ones do",
            );
            assert!(
                estimated.storage_cost.replaced_bytes >= applied.storage_cost.replaced_bytes,
                "{child}: estimated replaced_bytes must cover the applied ones",
            );
        }
    }

    #[cfg(grovedb_test_engine)]
    /// Replay guarantee: before V4 a sum-bearing item is sized by its
    /// serialized size on insert, and an `ItemWithSumItem` on replace, as
    /// historical admission bounds were computed. Pinned to the figures from
    /// before `average_case_sum_item_cost_size` existed.
    #[test]
    fn test_batch_sum_bearing_item_average_case_pinned_before_v4() {
        use grovedb_version::version::v3::GROVE_V3;
        // (insert added_bytes, replace replaced_bytes), per child.
        let pinned = [
            (271, 442),
            (275, 446),
            (274, 437),
            (278, 441),
            (288, 475),
            (291, 470),
        ];
        for ((tree_type, tree, child), (added_bytes, replaced_bytes)) in
            sum_bearing_children().into_iter().zip(pinned)
        {
            let (inserted, _) = child_created_with_its_tree_costs(
                tree_type,
                tree.clone(),
                child.clone(),
                &GROVE_V3,
            );
            assert_eq!(
                inserted.storage_cost.added_bytes, added_bytes,
                "{child}: V3 insert estimate must not move",
            );
            let (replaced, _) = child_replaced_costs(tree_type, tree, child.clone(), &GROVE_V3);
            assert_eq!(
                replaced.storage_cost.replaced_bytes, replaced_bytes,
                "{child}: V3 replace estimate must not move",
            );
        }
    }

    #[test]
    fn test_average_case_sum_item_cost_size_unknown_version_is_refused() {
        use grovedb_version::version::v4::GROVE_V4;

        let mut unknown = GROVE_V4.clone();
        unknown
            .grovedb_versions
            .operations
            .average_case
            .average_case_sum_item_cost_size = 9;
        let (_, paths) =
            aggregate_tree_created_with_child(TreeType::SumTree, Element::empty_sum_tree());
        let insert = QualifiedGroveDbOp::insert_or_replace_op(
            vec![b"agg".to_vec()],
            b"k1".to_vec(),
            Element::new_sum_item(-3),
        );
        let replace = QualifiedGroveDbOp::replace_op(
            vec![b"agg".to_vec()],
            b"k1".to_vec(),
            Element::new_sum_item(-3),
        );
        for op in [insert, replace] {
            let result = GroveDb::estimated_case_operations_for_batch(
                AverageCaseCostsType(paths.clone()),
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
                    assert_eq!(method, "average_case_sum_item_cost_size");
                    assert_eq!(known_versions, vec![0, 1]);
                    assert_eq!(received, 9);
                }
                other => panic!("expected an unknown version error, got {other:?}"),
            }
        }
    }

    /// Empty trees in each wrapper, each with the aggregating tree it is
    /// placed under and the same tree without its wrapper: `NonCounted` needs
    /// a count-carrying parent, `NotSummed` a sum-carrying one and
    /// `NotCountedOrSummed` one carrying both.
    fn wrapped_empty_tree_children() -> Vec<(TreeType, Element, Element, Element)> {
        let flags = Some(vec![1, 2, 3]);
        let non_counted = |element: Element| {
            Element::new_non_counted(element).expect("expected a tree to wrap as non-counted")
        };
        let not_summed = |element: Element| {
            Element::new_not_summed(element).expect("expected a sum tree to wrap as not-summed")
        };
        let not_counted_or_summed = |element: Element| {
            Element::new_not_counted_or_summed(element)
                .expect("expected a sum tree to wrap as not-counted-or-summed")
        };
        let count_tree = || (TreeType::CountTree, Element::empty_count_tree());
        let sum_tree = || (TreeType::SumTree, Element::empty_sum_tree());
        let count_sum_tree = || (TreeType::CountSumTree, Element::empty_count_sum_tree());
        let case =
            |(tree_type, tree): (TreeType, Element),
             wrap: &dyn Fn(Element) -> Element,
             child: Element| { (tree_type, tree, wrap(child.clone()), child) };
        vec![
            case(count_tree(), &non_counted, Element::empty_tree()),
            case(
                count_tree(),
                &non_counted,
                Element::empty_tree_with_flags(flags.clone()),
            ),
            case(count_tree(), &non_counted, Element::empty_count_tree()),
            case(count_sum_tree(), &non_counted, Element::empty_sum_tree()),
            case(
                count_sum_tree(),
                &non_counted,
                Element::empty_provable_count_sum_tree(),
            ),
            case(sum_tree(), &not_summed, Element::empty_sum_tree()),
            case(
                sum_tree(),
                &not_summed,
                Element::empty_big_sum_tree_with_flags(flags.clone()),
            ),
            case(
                count_sum_tree(),
                &not_summed,
                Element::empty_count_sum_tree(),
            ),
            case(
                count_sum_tree(),
                &not_counted_or_summed,
                Element::empty_sum_tree(),
            ),
            case(
                count_sum_tree(),
                &not_counted_or_summed,
                Element::empty_count_sum_tree_with_flags(flags),
            ),
        ]
    }

    #[cfg(grovedb_test_engine)]
    /// The apply charges a wrapped tree the byte of its wrapper
    /// (`NonCounted`, `NotSummed` or `NotCountedOrSummed`) on top of the
    /// tree's own size. From V5 the element estimate sizes it the same way,
    /// so the estimate's added bytes are the applied ones, one above the
    /// same tree without its wrapper (issue #911).
    #[test]
    fn test_batch_wrapped_empty_tree_insert_average_case_added_bytes_match_actual() {
        let grove_version = GroveVersion::latest();
        for (tree_type, tree, wrapped, bare) in wrapped_empty_tree_children() {
            let (estimated, applied) = child_created_with_its_tree_costs(
                tree_type,
                tree.clone(),
                wrapped.clone(),
                grove_version,
            );
            assert_eq!(
                estimated.storage_cost.added_bytes, applied.storage_cost.added_bytes,
                "{wrapped}: estimated added_bytes must be the applied ones",
            );
            let (bare_estimated, bare_applied) =
                child_created_with_its_tree_costs(tree_type, tree, bare, grove_version);
            assert_eq!(
                bare_estimated.storage_cost.added_bytes, bare_applied.storage_cost.added_bytes,
                "{wrapped}: without its wrapper, estimated added_bytes must be the applied ones",
            );
            assert_eq!(
                estimated.storage_cost.added_bytes,
                bare_estimated.storage_cost.added_bytes + 1,
                "{wrapped}: the wrapper must be estimated at exactly one byte",
            );
        }
    }

    #[cfg(grovedb_test_engine)]
    /// Replay guarantee: `GROVE_V4` is live, and its element estimate sizes a
    /// wrapped tree without its wrapper's byte, one below what the apply
    /// charges. Pinned to the figures from before the byte was added.
    #[test]
    fn test_batch_wrapped_empty_tree_insert_average_case_pinned_on_grove_v4() {
        // The estimate's added_bytes for the whole batch, per child.
        let pinned = [249, 253, 258, 283, 292, 258, 269, 292, 283, 296];
        let cases = wrapped_empty_tree_children();
        assert_eq!(
            cases.len(),
            pinned.len(),
            "every wrapped tree needs a pinned V4 figure",
        );
        for ((tree_type, tree, wrapped, bare), added_bytes) in cases.into_iter().zip(pinned) {
            let (estimated, applied) = child_created_with_its_tree_costs(
                tree_type,
                tree.clone(),
                wrapped.clone(),
                &GROVE_V4,
            );
            assert_eq!(
                estimated.storage_cost.added_bytes, added_bytes,
                "{wrapped}: V4 insert estimate must not move",
            );
            assert_eq!(
                estimated.storage_cost.added_bytes + 1,
                applied.storage_cost.added_bytes,
                "{wrapped}: V4 estimates the tree without its wrapper's byte",
            );
            let (bare_estimated, _) =
                child_created_with_its_tree_costs(tree_type, tree, bare, &GROVE_V4);
            assert_eq!(
                estimated.storage_cost.added_bytes, bare_estimated.storage_cost.added_bytes,
                "{wrapped}: V4 estimates the tree as it does without its wrapper",
            );
        }
    }

    #[cfg(grovedb_test_engine)]
    /// Estimate and actual cost of removing each entry, one at a time, from
    /// a full indexed primary of `2^height - 1` large items. Returns the
    /// estimate (the same for every key) and the costliest removal seen in
    /// each dimension.
    fn indexed_single_delete_estimate_and_costliest_actual(
        height: u32,
        value_len: usize,
        grove_version: &GroveVersion,
    ) -> (OperationCost, OperationCost) {
        let entry_count = (1u32 << height) - 1;
        let db = make_empty_grovedb();
        db.insert(
            EMPTY_PATH,
            b"cidx",
            Element::empty_provable_count_indexed_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("create pcit");
        for i in 0..entry_count {
            db.insert_into_count_indexed_tree(
                [b"cidx".as_ref()].as_ref(),
                format!("k{i:04}").as_bytes(),
                Element::new_item(vec![7u8; value_len]),
                None,
                grove_version,
            )
            .unwrap()
            .expect("seed entry");
        }

        let mut paths = HashMap::new();
        paths.insert(
            KeyInfoPath(vec![]),
            EstimatedLayerInformation {
                tree_type: TreeType::NormalTree,
                estimated_layer_count: ApproximateElements(1),
                estimated_layer_sizes: AllSubtrees(4, NoSumTrees, None),
            },
        );
        paths.insert(
            KeyInfoPath(vec![KeyInfo::KnownKey(b"cidx".to_vec())]),
            EstimatedLayerInformation {
                tree_type: TreeType::ProvableCountIndexedTree,
                estimated_layer_count: ApproximateElements(entry_count),
                // A serialized item is its bytes behind a variant byte, a
                // length varint and a flags byte.
                estimated_layer_sizes: AllItems(5, value_len as u32 + 4, None),
            },
        );

        let mut estimate = OperationCost::default();
        let mut costliest = OperationCost::default();
        for i in 0..entry_count {
            let ops = dont_check(vec![QualifiedGroveDbOp::delete_op(
                vec![b"cidx".to_vec()],
                format!("k{i:04}").into_bytes(),
            )]);
            estimate = GroveDb::estimated_case_operations_for_batch(
                AverageCaseCostsType(paths.clone()),
                ops.clone(),
                None,
                |_cost, _old_flags, _new_flags| Ok(false),
                |_flags, _removed_key_bytes, _removed_value_bytes| {
                    Ok((NoStorageRemoval, NoStorageRemoval))
                },
                grove_version,
            )
            .cost_as_result()
            .expect("estimate");
            // Each removal runs in its own transaction, dropped afterwards,
            // so every one meets the same full tree with nothing in memory.
            let tx = db.start_transaction();
            let actual = db
                .apply_batch(ops, None, Some(&tx), grove_version)
                .cost_as_result()
                .expect("apply delete");
            drop(tx);
            costliest.seek_count = costliest.seek_count.max(actual.seek_count);
            costliest.storage_loaded_bytes = costliest
                .storage_loaded_bytes
                .max(actual.storage_loaded_bytes);
            costliest.hash_node_calls = costliest.hash_node_calls.max(actual.hash_node_calls);
        }
        (estimate, costliest)
    }

    #[cfg(grovedb_test_engine)]
    /// From `GROVE_V5` the mirror reads an entry by walking the primary, and
    /// the walk that finds a removed key gone runs through nodes the removal
    /// did not load. How many depends on the tree's height, so the fixtures
    /// above, a handful of entries each, cannot show an estimate that
    /// reserves a fixed four fetches falling short. This one removes every
    /// entry of a nine-level primary of large items in turn and holds the
    /// estimate above the costliest of them.
    #[test]
    fn test_batch_indexed_delete_average_case_cost_is_not_under_actual_in_a_deep_primary() {
        let (est, costliest) =
            indexed_single_delete_estimate_and_costliest_actual(9, 2000, &GROVE_V5);

        assert!(
            est.seek_count >= costliest.seek_count,
            "estimated seeks {} must not be under actual {}",
            est.seek_count,
            costliest.seek_count
        );
        assert!(
            est.storage_loaded_bytes >= costliest.storage_loaded_bytes,
            "estimated storage_loaded_bytes {} must not be under actual {}",
            est.storage_loaded_bytes,
            costliest.storage_loaded_bytes
        );
        assert!(
            est.hash_node_calls >= costliest.hash_node_calls,
            "estimated hash_node_calls {} must not be under actual {}",
            est.hash_node_calls,
            costliest.hash_node_calls
        );
        // The costliest removal fetches more than the four direct reads
        // would reserve: the bound is the walk's, not a coincidence of slack.
        assert_eq!(
            (costliest.seek_count, costliest.storage_loaded_bytes),
            (54, 38523)
        );
    }

    #[cfg(grovedb_test_engine)]
    /// The same removals on grove version 6, where a write under an indexed
    /// tree stops at the primary of the tree: the estimate has no level
    /// above the primary and holds over the costliest removal all the same.
    /// That removal is charged seven seeks and 284 loaded bytes less than
    /// on grove version 5, which are the carry into the root Merk.
    #[test]
    fn test_batch_indexed_delete_average_case_cost_is_not_under_actual_in_a_deep_primary_on_grove_v6(
    ) {
        let (est, costliest) =
            indexed_single_delete_estimate_and_costliest_actual(9, 2000, &GROVE_V6);

        assert!(
            est.seek_count >= costliest.seek_count,
            "estimated seeks {} must not be under actual {}",
            est.seek_count,
            costliest.seek_count
        );
        assert!(
            est.storage_loaded_bytes >= costliest.storage_loaded_bytes,
            "estimated storage_loaded_bytes {} must not be under actual {}",
            est.storage_loaded_bytes,
            costliest.storage_loaded_bytes
        );
        assert!(
            est.hash_node_calls >= costliest.hash_node_calls,
            "estimated hash_node_calls {} must not be under actual {}",
            est.hash_node_calls,
            costliest.hash_node_calls
        );
        assert_eq!(
            (costliest.seek_count, costliest.storage_loaded_bytes),
            (47, 38239)
        );
    }

    #[cfg(grovedb_test_engine)]
    /// `GROVE_V4` reads the key directly, so its estimate keeps the four
    /// fetches it has always reserved: the figures a shipped version
    /// produces do not move.
    #[test]
    fn test_batch_indexed_delete_average_case_cost_is_unchanged_on_grove_v4() {
        let (est, costliest) =
            indexed_single_delete_estimate_and_costliest_actual(9, 2000, &GROVE_V4);

        assert_eq!((est.seek_count, est.storage_loaded_bytes), (46, 35385));
        assert!(est.storage_loaded_bytes >= costliest.storage_loaded_bytes);
    }

    /// The reserved fetches follow the version of the read they describe.
    #[test]
    fn test_indexed_mirror_entry_read_node_fetches_follow_the_read_version() {
        let mut version = GroveVersion::latest().clone();

        version
            .grovedb_versions
            .apply_batch
            .indexed_mirror_entry_read = 0;
        for levels in [0, 1, 9, 32] {
            assert_eq!(
                indexed_mirror_entry_read_node_fetches(levels, &version).expect("version 0"),
                4
            );
        }

        version
            .grovedb_versions
            .apply_batch
            .indexed_mirror_entry_read = 1;
        for (levels, fetches) in [(0, 4), (1, 4), (2, 6), (9, 20), (32, 66)] {
            assert_eq!(
                indexed_mirror_entry_read_node_fetches(levels, &version).expect("version 1"),
                fetches
            );
        }

        version
            .grovedb_versions
            .apply_batch
            .indexed_mirror_entry_read = 2;
        assert!(matches!(
            indexed_mirror_entry_read_node_fetches(9, &version),
            Err(Error::VersionError(
                GroveVersionError::UnknownVersionMismatch { received: 2, .. }
            ))
        ));
    }
}
