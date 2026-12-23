//! Estimated costs

#[cfg(feature = "engine_generic")]
use std::collections::HashMap;

#[cfg(feature = "engine_generic")]
use grovedb_costs::{
    storage_cost::{removal::StorageRemovedBytes, StorageCost},
    OperationCost,
};
#[cfg(feature = "engine_generic")]
use grovedb_merk::{
    estimated_costs::{
        average_case_costs::EstimatedLayerInformation, worst_case_costs::WorstCaseLayerInformation,
    },
    tree_type::TreeType,
};

#[cfg(feature = "engine_generic")]
use crate::batch::KeyInfoPath;

#[cfg(feature = "engine_generic")]
mod append_that_stops;
#[cfg(feature = "engine_generic")]
pub mod average_case_costs;
#[cfg(feature = "engine_generic")]
mod look_before_a_put;
#[cfg(feature = "engine_generic")]
pub mod worst_case_costs;

/// Cost-overhead in serialized bytes when a tree element will be
/// rebuilt wrapped in `Element::NonCounted`, `Element::NotSummed`, or
/// `Element::NotCountedOrSummed`. Each wrapper prepends one
/// discriminant byte to the on-disk payload. The three wrappers are
/// mutually exclusive on any element, so at most one of the input
/// flags is ever true.
#[cfg(feature = "engine_generic")]
#[inline]
pub(in crate::batch) fn wrapper_overhead_for(
    non_counted: bool,
    not_summed: bool,
    not_counted_or_summed: bool,
) -> u32 {
    if non_counted || not_summed || not_counted_or_summed {
        1
    } else {
        0
    }
}

// ── Backward-references fan-out estimation model ────────────────────────
//
// Under `BatchApplyOptions::backwards_references` (GROVE_V4+), a
// single op can expand into derived operations in OTHER subtrees:
// registering on a target, rewriting every referrer chain with a new end
// hash, cascading deletions through referrer chains. The estimator cannot
// see the stored referrer graph, so the models charge counts derived from
// the apply path's hard budgets (an item DECLARES how many referrers it
// accepts, at most `MAX_BACKWARD_REFERENCES` = 256; 1 per reference;
// `MAX_REFERENCE_HOPS` = 10 per component):
//
// - A write of a backward-references ITEM carries its declared capacity,
//   and the apply path refuses the write unless every referrer carried
//   over from the displaced element fits it — so that write's fan-out is
//   bounded by the DECLARED capacity (plus the de-registration a displaced
//   reference owes), and an item declaring four referrers pays for four.
// - The estimator cannot see the STORED element any OTHER op displaces
//   (a plain payload, a reference, a delete), so those charge the
//   displaced-state bound at the protocol ceiling — a plain payload can
//   land on a registered family element whose bookkeeping the
//   preprocessor must perform.
// - WORST case charges the full bound — an item's referrer graph is at
//   most `capacity` chains of at most `MAX_REFERENCE_HOPS` nodes each,
//   every one rewritten (or cascaded away); a reference insertion
//   additionally touches its target, its old target, and its single
//   upstream chain.
// - AVERAGE case charges a small typical shape (one referrer chain of two
//   for the displaced state, registration + removal + one propagation for
//   references) — like the MMR model's trailing-ones average, this is a
//   calibration constant, not a bound.
// - A reference insertion's registration GROWS the target element by a
//   `BackwardReference` entry: the inverted path re-anchors at the
//   referrer's qualified position, so the bound is sized from the op's
//   OWN path and key (every `invert()` output is built from subsets of
//   the origin's qualified path plus small scalars).
//
// Each derived rewrite is charged as a node load + a node rewrite + a merk
// propagation, all sized from the op's OWN declared layer — referrer
// subtrees are not GroveDB-declarable here, so the model assumes the
// component's nodes are shaped like the declared layer. Callers must
// declare a layer that dominates every Merk in the component — the
// referrer subtrees AND their ancestor Merks (whose in-Merk propagation
// the ancestor walk below charges from the same declared shape).
//
// Each derived propagation additionally charges the GROVE-DEPTH ancestor
// walk of its foreign subtree: registration enforces
// `MAX_BACKWARD_REFERENCES_GROVE_DEPTH` on every bidirectional-edge
// position, so the worst model charges exactly that many ancestor levels
// per propagation (without the registration bound this walk would be
// unboundable — a referrer parked arbitrarily deep would out-cost any
// fixed estimate). Each level is a full step of the actual bubbling: the
// parent-Merk open, the changed tree element's biggest-node rewrite, and
// that Merk's own worst-case propagation to its root.

/// Worst-case number of derived node rewrites (or cascade deletions) an
/// overwrite/delete of a backward-references ITEM can trigger: every entry
/// heads a referrer chain bounded by the component hop budget.
#[cfg(feature = "engine_generic")]
pub(in crate::batch) const BACKWARD_REFERENCES_WORST_ITEM_FAN_OUT: u32 =
    grovedb_element::MAX_BACKWARD_REFERENCES as u32
        * crate::operations::get::MAX_REFERENCE_HOPS as u32;

/// Worst-case number of derived node rewrites a bidirectional-reference
/// insertion can trigger: the registration on the new target, the
/// registration removal on the old target, and the upstream propagation
/// along the reference's single referrer chain.
#[cfg(feature = "engine_generic")]
pub(in crate::batch) const BACKWARD_REFERENCES_WORST_REFERENCE_FAN_OUT: u32 =
    2 + (crate::operations::get::MAX_REFERENCE_HOPS as u32 - 1);

/// Worst-case number of chain-resolution element loads a
/// bidirectional-reference insertion performs (the new and the old forward
/// chains, each bounded by the hop budget).
#[cfg(feature = "engine_generic")]
pub(in crate::batch) const BACKWARD_REFERENCES_WORST_REFERENCE_RESOLUTION_LOADS: u32 =
    2 * crate::operations::get::MAX_REFERENCE_HOPS as u32;

/// Average-case derived rewrites for an ITEM overwrite/delete: one
/// referrer chain of two.
#[cfg(feature = "engine_generic")]
pub(in crate::batch) const BACKWARD_REFERENCES_AVERAGE_ITEM_FAN_OUT: u32 = 2;

/// Average-case derived rewrites for a reference insertion: the
/// registration, one superseded-registration removal, one propagation.
#[cfg(feature = "engine_generic")]
pub(in crate::batch) const BACKWARD_REFERENCES_AVERAGE_REFERENCE_FAN_OUT: u32 = 3;

/// Average-case chain-resolution loads for a reference insertion.
#[cfg(feature = "engine_generic")]
pub(in crate::batch) const BACKWARD_REFERENCES_AVERAGE_REFERENCE_RESOLUTION_LOADS: u32 = 4;

/// Average-case ancestor levels a derived foreign-subtree propagation
/// walks (worst case charges the full
/// `MAX_BACKWARD_REFERENCES_GROVE_DEPTH` registration bound).
#[cfg(feature = "engine_generic")]
pub(in crate::batch) const BACKWARD_REFERENCES_AVERAGE_ANCESTOR_LEVELS: u32 = 2;

/// Hash calls charged per derived family rewrite: a fixed allowance that
/// does not scale with the payload, so it is not a bound for a large one
/// (a value hash costs one call per 64-byte block). It was sized as one
/// call each for the stripped value hash, the referrer-list hash, its
/// combine, the end-hash combine, the kv digest and the node hash. The
/// list hash and its combine are no longer computed; the allowance is kept
/// so estimates are unchanged.
#[cfg(feature = "engine_generic")]
pub(in crate::batch) const BACKWARD_REFERENCES_REWRITE_HASH_CALLS: u32 = 6;

/// Merge `unit × times` into `cost` with saturating arithmetic. The
/// worst-case ancestor-walk bound can exceed the u32 cost domain
/// (hundreds of derived propagations × the full registration depth ×
/// biggest-node in-Merk propagation); any REAL batch's actual cost must
/// itself fit that domain, so a saturated estimate still dominates every
/// actual — while ordinary `+=` would panic on overflow in debug builds.
#[cfg(feature = "engine_generic")]
pub(in crate::batch) fn add_saturating_scaled(
    cost: &mut OperationCost,
    unit: &OperationCost,
    times: u64,
) {
    let clamp_u32 = |value: u64| -> u32 { value.min(u32::MAX as u64) as u32 };
    let scale_u32 = |base: u32, unit: u32| -> u32 {
        clamp_u32(base as u64 + (unit as u64).saturating_mul(times).min(u32::MAX as u64))
    };
    cost.seek_count = scale_u32(cost.seek_count, unit.seek_count);
    cost.hash_node_calls = scale_u32(cost.hash_node_calls, unit.hash_node_calls);
    cost.storage_cost.added_bytes =
        scale_u32(cost.storage_cost.added_bytes, unit.storage_cost.added_bytes);
    cost.storage_cost.replaced_bytes = scale_u32(
        cost.storage_cost.replaced_bytes,
        unit.storage_cost.replaced_bytes,
    );
    cost.storage_loaded_bytes = cost
        .storage_loaded_bytes
        .saturating_add(unit.storage_loaded_bytes.saturating_mul(times));
}

/// The derived fan-out shape of a batch op under the backward-references
/// flag: how many derived node rewrites, chain-resolution loads, and
/// subtree propagations to charge.
#[cfg(feature = "engine_generic")]
#[derive(Clone, Copy)]
pub(in crate::batch) struct BackwardReferencesFanOut {
    /// Derived node rewrites (registrations, propagation rewrites, cascade
    /// deletions), each charged as load + rewrite.
    pub rewrites: u32,
    /// Chain-resolution element loads (no writes).
    pub resolution_loads: u32,
    /// Distinct referrer subtrees whose merk root paths re-propagate.
    pub propagations: u32,
    /// Node GROWTH from registering on the target: the target's element
    /// gains a `BackwardReference` entry (the inverted reference path plus
    /// the cascade flag), which is added — not replaced — bytes. Every
    /// `invert()` output is built from subsets of the referrer's qualified
    /// origin path plus small scalars, so the caller sizes this bound from
    /// the op's own path segments and key.
    pub registration_added_bytes: u32,
}

#[cfg(feature = "engine_generic")]
impl BackwardReferencesFanOut {
    /// The worst-case fan-out of any overwrite-capable op (or delete)
    /// under the flag. The estimator cannot see the STORED element the op
    /// displaces: a plain payload can still land on a registered family
    /// element, whose propagation/cascade work is the full item bound —
    /// so every write and delete charges it. Every rewrite may live in
    /// its own subtree, so each charges a propagation. Propagation
    /// rewrites and cascade deletions never grow nodes.
    pub(in crate::batch) fn worst_item() -> Self {
        Self {
            rewrites: BACKWARD_REFERENCES_WORST_ITEM_FAN_OUT,
            resolution_loads: BACKWARD_REFERENCES_WORST_ITEM_FAN_OUT,
            propagations: BACKWARD_REFERENCES_WORST_ITEM_FAN_OUT,
            registration_added_bytes: 0,
        }
    }

    /// The worst-case fan-out of a write of a backward-references ITEM
    /// declaring `max_incoming` referrers. The write carries its own
    /// declaration, and the apply path refuses it unless every referrer
    /// carried over from the displaced element fits that capacity, so the
    /// propagation it can trigger is bounded by the DECLARED capacity
    /// rather than the protocol ceiling: at most `max_incoming` chains of
    /// `MAX_REFERENCE_HOPS` nodes. Displacing a bidirectional reference
    /// additionally removes its registration from its old target (one
    /// rewrite, one chain resolution).
    pub(in crate::batch) fn worst_item_with_capacity(max_incoming: u16) -> Self {
        let hops = crate::operations::get::MAX_REFERENCE_HOPS as u32;
        let chains = max_incoming as u32 * hops;
        Self {
            rewrites: chains + 1,
            resolution_loads: chains + hops,
            propagations: chains + 1,
            registration_added_bytes: 0,
        }
    }

    /// The worst-case fan-out of a `BidirectionalReference` insertion:
    /// its own registration/propagation terms PLUS the displaced-state
    /// item bound (the reference can overwrite a registered family
    /// element, cascading its referrers).
    pub(in crate::batch) fn worst_reference(registration_added_bytes: u32) -> Self {
        Self {
            rewrites: BACKWARD_REFERENCES_WORST_ITEM_FAN_OUT
                + BACKWARD_REFERENCES_WORST_REFERENCE_FAN_OUT,
            resolution_loads: BACKWARD_REFERENCES_WORST_ITEM_FAN_OUT
                + BACKWARD_REFERENCES_WORST_REFERENCE_RESOLUTION_LOADS,
            propagations: BACKWARD_REFERENCES_WORST_ITEM_FAN_OUT
                + BACKWARD_REFERENCES_WORST_REFERENCE_FAN_OUT,
            registration_added_bytes,
        }
    }

    /// The average-case fan-out of any overwrite-capable op (or delete)
    /// under the flag: the displaced element is unseen, so every write
    /// charges the typical item shape.
    pub(in crate::batch) fn average_item() -> Self {
        Self {
            rewrites: BACKWARD_REFERENCES_AVERAGE_ITEM_FAN_OUT,
            resolution_loads: BACKWARD_REFERENCES_AVERAGE_ITEM_FAN_OUT,
            propagations: 1,
            registration_added_bytes: 0,
        }
    }

    /// The average-case fan-out of a write of a backward-references ITEM
    /// declaring `max_incoming` referrers: the typical item shape, never
    /// more than the declared worst case (an item declaring no referrers
    /// can only owe the de-registration of a displaced reference).
    pub(in crate::batch) fn average_item_with_capacity(max_incoming: u16) -> Self {
        let worst = Self::worst_item_with_capacity(max_incoming);
        Self {
            rewrites: BACKWARD_REFERENCES_AVERAGE_ITEM_FAN_OUT.min(worst.rewrites),
            resolution_loads: BACKWARD_REFERENCES_AVERAGE_ITEM_FAN_OUT.min(worst.resolution_loads),
            propagations: 1.min(worst.propagations),
            registration_added_bytes: 0,
        }
    }

    /// The average-case fan-out of a `BidirectionalReference` insertion:
    /// reference terms plus the typical displaced-item shape.
    pub(in crate::batch) fn average_reference(registration_added_bytes: u32) -> Self {
        Self {
            rewrites: BACKWARD_REFERENCES_AVERAGE_ITEM_FAN_OUT
                + BACKWARD_REFERENCES_AVERAGE_REFERENCE_FAN_OUT,
            resolution_loads: BACKWARD_REFERENCES_AVERAGE_ITEM_FAN_OUT
                + BACKWARD_REFERENCES_AVERAGE_REFERENCE_RESOLUTION_LOADS,
            propagations: 1,
            registration_added_bytes,
        }
    }
}

// ── CommitmentTreeInsert estimation model ───────────────────────────────
//
// Every constant below is an UPPER BOUND, not an average. Downstream
// consumers (Dash Platform admission control) use the estimate as the
// bound that decides whether a transaction is adequately funded, then
// re-meter with the real cost during execution; `estimated >= actual`
// is the invariant they rely on. The expensive appends are not a rare
// tail: the Sinsemilla ommer cascade is maximal exactly at positions
// 2^k - 1 and epoch compaction fires exactly every 2^chunk_power-th
// append, both deterministic and cheaply reachable by an adversary
// choosing when to append. See issue #812.

/// Depth of the Sinsemilla note-commitment frontier (Orchard's
/// `NOTE_COMMITMENT_TREE_DEPTH`, 32). All frontier-related bounds are
/// derived from this so a depth change cannot silently reintroduce an
/// estimation gap.
#[cfg(feature = "engine_generic")]
const FRONTIER_DEPTH: u32 = grovedb_commitment_tree::NOTE_COMMITMENT_TREE_DEPTH as u32;

/// Upper bound on Sinsemilla hash calls for a single append:
/// `FRONTIER_DEPTH` for the leaf-to-root walk plus up to
/// `FRONTIER_DEPTH` ommer merges (`trailing_ones(position)`, maximal at
/// positions `2^k - 1`).
#[cfg(feature = "engine_generic")]
pub const MAX_SINSEMILLA_HASHES_PER_APPEND: u32 = FRONTIER_DEPTH + FRONTIER_DEPTH;

/// Upper bound on the serialized frontier size:
/// 1 (flag) + 8 (position) + 32 (leaf) + 1 (ommer count) + 32 bytes per
/// ommer, with at most `FRONTIER_DEPTH` ommers.
#[cfg(feature = "engine_generic")]
pub const MAX_FRONTIER_SIZE: u32 = 1 + 8 + 32 + 1 + FRONTIER_DEPTH * 32;

/// Physical ceiling on `chunk_power`: the dense buffer's `u16` count
/// limits the underlying tree height to 16, and `BulkAppendTree`
/// construction rejects anything larger, so no tree beyond this can
/// function on disk. The worst-case estimator (which has no channel for
/// the tree's declared shape) charges this ceiling, and declared chunk
/// powers are clamped here to keep the `1 << chunk_power` epoch
/// arithmetic in range.
#[cfg(feature = "engine_generic")]
pub const PHYSICAL_MAX_CHUNK_POWER: u8 = 16;

/// Per-put storage overhead charged on data-storage writes: the 32-byte
/// blake3 path prefix, the logical key (dense positions, MMR indices,
/// `__ct_data__`), and the key/value varint length prefixes.
#[cfg(feature = "engine_generic")]
const PER_PUT_OVERHEAD: u32 = 50;

/// The dense buffer's fixed per-insert root-maintenance charge under
/// GROVE_V4 (`dense_tree_versions.root_maintenance = 1`) for a tree of
/// `height` (`chunk_power` for the append-only family, the element's height
/// for a `DenseAppendOnlyFixedSizeTree`): what every insert is billed for
/// the buffer — the blake3 calls and path-record reads, averaged over a full
/// buffer and rounded up — whatever its position. Exactly the figure the
/// dense tree returns (`v1_insert_model_cost`), so an estimate built on it
/// is tight, not a bound; the slot and record puts the insert issues are
/// real writes sized by the owner's accounting (see the callers).
///
/// A buffer filled under GROVE_V1..V3 is caught up from its values by its
/// first V4 inserts; that work is real but billed the same model, so no
/// estimator needs a full-buffer walk any more.
#[cfg(feature = "engine_generic")]
pub(in crate::batch) struct DenseBufferModel {
    /// The model: record reads (seeks + loaded bytes) and blake3 calls.
    pub cost: OperationCost,
    /// Bytes of one path record for this height: what the insert's record
    /// put writes.
    pub record_len: u32,
}

#[cfg(feature = "engine_generic")]
pub(in crate::batch) fn dense_buffer_model(height: u8) -> DenseBufferModel {
    use grovedb_dense_fixed_sized_merkle_tree::V1InsertModel;
    let model = V1InsertModel::for_height(height.clamp(1, PHYSICAL_MAX_CHUNK_POWER));
    DenseBufferModel {
        cost: model.cost(),
        record_len: model.record_len,
    }
}

/// Bytes loaded when reading the stored `CommitmentTree` element sans
/// flags: the serialized fields (variant, varint total count, chunk
/// power, flags option) plus the Merk node framing (hashes, key,
/// length prefixes) — measured ~87, with margin. Caller-supplied flags
/// are bounded separately via `element_flags_load_bound`. The
/// `BulkAppendTree` and `PrivateDocumentStore` elements are no larger
/// (the store adds a 4-byte entry size), so their arms reuse it.
#[cfg(feature = "engine_generic")]
const CT_ELEMENT_LOAD_BASE: u32 = 256;

/// Upper-bound cost of the append work a single `CommitmentTreeInsert`
/// performs outside the parent Merk (which is charged separately via
/// `average/worst_case_merk_replace_tree`): frontier I/O and Sinsemilla
/// hashing, the note write into the dense buffer with the buffer's fixed
/// root-maintenance model, and a full epoch compaction (chunk-blob write
/// plus MMR merge cascade).
///
/// `chunk_power` is the tree's epoch scale: the average-case estimator
/// requires it declared in the tree's own layer in the estimation paths
/// (`TreeType::CommitmentTree(chunk_power)`) and errors when it is
/// missing; the worst-case estimator, which has no declaration channel,
/// passes [`PHYSICAL_MAX_CHUNK_POWER`]. Values above the physical
/// ceiling are clamped to it.
///
/// `element_flags_load_bound` bounds the caller-supplied flags on the
/// stored `CommitmentTree` element, which the preprocessing read loads:
/// the average-case estimator derives it from the parent layer's
/// declared flags size (the same metadata the parent-node replace
/// uses), the worst-case estimator passes the largest Merk value size.
///
/// Used by BOTH the average-case and the worst-case estimators. The
/// append cost is position-dependent and the position is
/// adversary-controlled, so an "average" here is not a meaningful
/// bound; making the two estimators differ would make them silently
/// non-interchangeable, which is a consensus fault for admission
/// control (see issue #812).
///
/// The storage terms follow the GROVE_V4 accounting of the append-only
/// family (issue #822): a note's ADDED storage is its long-term footprint —
/// its share of the chunk blob (prepaid at its append), the blob's framing
/// and the MMR nodes, amortized — while the dense buffer (slot and path
/// record, a fixed per-tree scratch area rewritten every epoch) and the
/// frontier are churn, reported as REPLACED bytes only.
#[cfg(feature = "engine_generic")]
pub(in crate::batch) fn commitment_tree_insert_op_cost(
    payload_len: u32,
    chunk_power: u8,
    element_flags_load_bound: u32,
    amortized_compaction_added: u32,
) -> OperationCost {
    // A stored note entry: cmx (32) || rho (32) || cv_net (32) || payload.
    let entry_size = 96u64 + payload_len as u64;

    // The dense buffer's fixed root-maintenance charge, billed by the
    // commitment tree's append through `storage_accounting_cost`.
    let buffer = dense_buffer_model(chunk_power);
    // The compaction, amortized over the epoch (bulk-append tree fixed
    // model): one blake3 per append, and — `amortized_compaction_added`,
    // supplied by the caller: the declared epoch's share, or the largest
    // share the type permits for a bound — the blob framing and MMR nodes
    // as added storage.
    // The frontier's fixed model: the depth-deep root walk plus the average
    // ommer merge, and the average serialized frontier loaded and replaced.
    let frontier_len = grovedb_commitment_tree::MODEL_FRONTIER_SERIALIZED_LEN;

    // Added storage — the note's long-term footprint: its share of the
    // eventual chunk blob (its own bytes), charged at every append so the
    // blob is prepaid when it lands, plus its share of the blob framing and
    // the MMR nodes. The buffer slot, the path record and the frontier are
    // churn: never added.
    let added_bytes_u64: u64 = entry_size + amortized_compaction_added as u64;
    // Replaced storage — churn:
    // - the note's buffer slot (every epoch, epoch 1 included),
    // - the path record the insert writes (fixed size for the height),
    // - the note's own bytes again, as its part of the blob rewrite the
    //   epoch's compaction performs,
    // - the re-serialized frontier, at the model size.
    let replaced_bytes_u64: u64 = (entry_size + PER_PUT_OVERHEAD as u64)
        + (buffer.record_len as u64 + PER_PUT_OVERHEAD as u64)
        + entry_size
        + (frontier_len as u64 + PER_PUT_OVERHEAD as u64);

    OperationCost {
        // 2 reads (CommitmentTree element, frontier) + the buffer model's
        // record reads, 3 writes (note entry, path record, frontier), and
        // the compaction's commit-time puts amortized over the epoch (its
        // puts are prepaid, so this is the whole of their charge).
        seek_count: 5
            + buffer.cost.seek_count
            + grovedb_bulk_append_tree::amortized_compaction_seeks(chunk_power),
        storage_cost: StorageCost {
            added_bytes: u32::try_from(added_bytes_u64).unwrap_or(u32::MAX),
            // The parent-Merk node replacement is charged by the
            // replace_tree part; this is the append's own churn.
            replaced_bytes: u32::try_from(replaced_bytes_u64).unwrap_or(u32::MAX),
            removed_bytes: StorageRemovedBytes::NoStorageRemoval,
        },
        // Reads: the stored CommitmentTree element (fixed serialized
        // fields + Merk node framing, plus the caller-supplied flags
        // bound) + the model-sized frontier + the buffer model's records.
        storage_loaded_bytes: (CT_ELEMENT_LOAD_BASE + element_flags_load_bound + frontier_len)
            as u64
            + buffer.cost.storage_loaded_bytes,
        // Blake3: the buffer model, the amortized compaction, the bulk
        // state root and the ct_state binding hash — the same at every
        // position.
        hash_node_calls: buffer.cost.hash_node_calls
            + grovedb_bulk_append_tree::amortized_compaction_hashes(chunk_power)
            + 2,
        sinsemilla_hash_calls: grovedb_commitment_tree::MODEL_FRONTIER_APPEND_SINSEMILLA_HASHES,
    }
}

/// Upper-bound cost of the append work a single `PrivateDocumentStoreInsert`
/// performs outside the parent Merk (charged separately via
/// `average/worst_case_merk_replace_tree`): the entry write into the dense
/// buffer with the buffer's fixed root-maintenance model (GROVE_V4; the
/// store activates in V4, so every store's buffer has records), and a full
/// epoch compaction (the epoch read back position by position, the chunk
/// blob written and pushed through the MMR, the blob read back as a peak
/// when the MMR root is bagged).
///
/// `chunk_power` is the store's epoch scale: the average-case estimator
/// requires it declared in the store's own layer
/// (`TreeType::PrivateDocumentStore(chunk_power)`), the worst-case estimator
/// passes [`PHYSICAL_MAX_CHUNK_POWER`]. `entry_size` is the committed entry
/// size — `entry.len()` IS it, the append path rejects any other length.
/// `element_flags_load_bound` bounds the caller-supplied flags the
/// preprocessing read of the stored element loads (the average-case
/// estimator derives it from the parent layer's declared flags size, the
/// worst-case estimator passes the largest Merk value size).
///
/// A genuine UPPER BOUND over every position, shared by both estimators for
/// the same reason as [`commitment_tree_insert_op_cost`]: the expensive
/// position (the compaction) is deterministic and adversary-reachable, so
/// an "average" is not a meaningful bound, and two differing models would
/// be silently non-interchangeable (issue #812). A buffered append is billed
/// the buffer model and writes no MMR node; a compacting append reads the
/// epoch back and writes no slot or record — never both, summed here.
///
/// Storage follows the GROVE_V4 accounting: the entry's added bytes are its
/// long-term footprint (its chunk-blob share, the blob framing and MMR nodes
/// amortized); the buffer slot and path record are churn, replaced only.
#[cfg(feature = "engine_generic")]
pub(in crate::batch) fn private_document_store_insert_op_cost(
    entry_size: u32,
    chunk_power: u8,
    element_flags_load_bound: u32,
    amortized_compaction_added: u32,
) -> OperationCost {
    let chunk_power = chunk_power.clamp(1, PHYSICAL_MAX_CHUNK_POWER);
    let buffer = dense_buffer_model(chunk_power);
    /// Bulk state root + composite pds_state root + the committed-config
    /// hash paid when the store is opened.
    const ROOT_AND_CONFIG_HASHES: u32 = 3;
    // A NonCounted-wrapped store serializes one byte wider, and the apply
    // path preserves that wrapper. Neither the op nor the declared layer
    // records whether this store is wrapped, so charge the byte
    // unconditionally.
    const NON_COUNTED_WRAPPER_BYTE: u32 = 1;
    OperationCost {
        // Reads: the stored element, the state root's two fixed reads (the
        // persisted MMR root and the last insert's record), the buffer
        // model's record reads; writes: the buffer entry and its path
        // record; plus the compaction's commit-time puts amortized over the
        // epoch.
        seek_count: 3u32
            .saturating_add(buffer.cost.seek_count)
            .saturating_add(2)
            .saturating_add(grovedb_bulk_append_tree::amortized_compaction_seeks(
                chunk_power,
            )),
        storage_cost: StorageCost {
            // The entry's chunk-blob share plus its share of the blob
            // framing and MMR nodes (GROVE_V4 accounting, issue #822), and
            // the wrapper byte.
            added_bytes: entry_size
                .saturating_add(amortized_compaction_added)
                .saturating_add(NON_COUNTED_WRAPPER_BYTE),
            // The buffer slot and the path record (churn, every epoch), and
            // the entry's own bytes as its part of the blob rewrite.
            replaced_bytes: entry_size
                .saturating_add(PER_PUT_OVERHEAD)
                .saturating_add(buffer.record_len)
                .saturating_add(PER_PUT_OVERHEAD)
                .saturating_add(entry_size),
            removed_bytes: StorageRemovedBytes::NoStorageRemoval,
        },
        // The stored element (fixed fields + Merk framing, with the flags
        // bound), the buffer model's records, the persisted MMR root and
        // the root record.
        storage_loaded_bytes: (CT_ELEMENT_LOAD_BASE + element_flags_load_bound) as u64
            + buffer.cost.storage_loaded_bytes
            + 32
            + buffer.record_len as u64,
        // The buffer model, the amortized compaction, and the roots — the
        // same at every position.
        hash_node_calls: buffer.cost.hash_node_calls
            + grovedb_bulk_append_tree::amortized_compaction_hashes(chunk_power)
            + ROOT_AND_CONFIG_HASHES,
        sinsemilla_hash_calls: 0,
    }
}

/// Cost of the work a single `DenseTreeInsert` performs outside the parent
/// Merk (charged separately via `average/worst_case_merk_replace_tree`) on a
/// `DenseAppendOnlyFixedSizeTree` of `height`: the value write, the path
/// record write, and the buffer's fixed root-maintenance model (GROVE_V4),
/// which the insert bills in full (its append returns the whole cost). A
/// standalone dense tree's buffer IS its long-term storage, so its slot and
/// record are new storage (the record's key is the inserting position's,
/// written once; a catch-up of a buffer filled under GROVE_V1..V3 may
/// rewrite one, bounded by a second record as replaced).
///
/// `height` is the tree's declared height (`TreeType::DenseAppendOnlyFixedSizeTree(height)`
/// on the tree's own layer, average case) or [`PHYSICAL_MAX_CHUNK_POWER`]
/// (worst case, and when undeclared); clamped to the constructor's range.
#[cfg(feature = "engine_generic")]
pub(in crate::batch) fn dense_tree_insert_op_cost(value_size: u32, height: u8) -> OperationCost {
    let buffer = dense_buffer_model(height);
    let record_put = buffer.record_len.saturating_add(PER_PUT_OVERHEAD);
    OperationCost {
        // The stored element read by preprocessing, the value write, the
        // record write, and the model's record reads.
        seek_count: 3u32.saturating_add(buffer.cost.seek_count),
        storage_cost: StorageCost {
            // The value (key included) and the record: new storage.
            added_bytes: value_size
                .saturating_add(PER_PUT_OVERHEAD)
                .saturating_add(record_put),
            replaced_bytes: record_put,
            removed_bytes: StorageRemovedBytes::NoStorageRemoval,
        },
        // The stored element and the model's records.
        storage_loaded_bytes: CT_ELEMENT_LOAD_BASE as u64 + buffer.cost.storage_loaded_bytes,
        hash_node_calls: buffer.cost.hash_node_calls,
        sinsemilla_hash_calls: 0,
    }
}

/// The largest per-append share of the compaction overhead the type
/// permits — the smallest epoch (`chunk_power` 1) — for the worst-case
/// estimators, which have no declaration channel. The share shrinks as the
/// epoch grows, so the ceiling epoch is NOT the bound here. (The hash and
/// seek shares have the same property; see
/// `grovedb_bulk_append_tree::max_amortized_compaction_{hashes,seeks}`.)
#[cfg(feature = "engine_generic")]
pub(in crate::batch) fn max_amortized_compaction_added_bytes() -> u32 {
    grovedb_bulk_append_tree::amortized_compaction_added_bytes(2)
}

/// Estimated costs types
#[cfg(feature = "engine_generic")]
pub enum EstimatedCostsType {
    /// Average cast estimated costs type
    AverageCaseCostsType(HashMap<KeyInfoPath, EstimatedLayerInformation>),
    /// Worst case estimated costs type
    ///
    /// It is told the tree type of no Merk, so it cannot tell where a
    /// batch stops: a write under an indexed tree carries up to its
    /// primary. It estimates a batch that carries every Merk it changes
    /// to the root of the grove, on every grove version, and it has
    /// nothing for the rows of an indexed tree.
    ///
    /// It carries with the models of a level of the grove version it is
    /// asked for. So on a grove version whose writes stop it does not give
    /// the numbers of the grove version before for the same batch and the
    /// same layers: the open of a Merk, and the put, the replacement and
    /// the patch of an element are that version's; the nodes of a level
    /// are five for each level and one; and a Merk that is given more than
    /// 91 levels is refused, where the grove version before returns a
    /// number.
    ///
    /// On a grove version whose writes stop it is held to be no less than
    /// the write and the finalize after it together for a put into a
    /// plain tree, and for an append of a few bytes to a tree that keeps
    /// its data flat. It is no bound of an append in general, on the
    /// grove versions that estimate an append in a batch, which are 4, 5
    /// and 6: its model of an append to an MMR has no read of a leaf back
    /// for the root, so an append of a long value loads more than it has.
    /// `docs/lignindb/cost-model.md`, section 16.5, has the shapes and the
    /// numbers.
    WorstCaseCostsType(HashMap<KeyInfoPath, WorstCaseLayerInformation>),
    /// Worst case estimated costs type, with the tree type of each Merk,
    /// for a grove version whose writes stop at stop points.
    ///
    /// The estimate stops where the batch stops, so it is given the layer
    /// of every subtree on the path of a Merk the batch writes, and has no
    /// level above a stop point: `GroveDb::worst_case_finalize` has those.
    /// A level is sized by its own tree type, and the primary of an
    /// indexed tree with the rows of each entry the batch touches
    /// (`GroveDb::worst_case_indexed_secondary_mirror`). A grove version
    /// whose writes carry to the root is refused, and so is an estimate
    /// that does not fit a cost.
    ///
    /// Like every worst case of a batch it is told the length of no value
    /// that is stored, and takes each at `MERK_BIGGEST_VALUE_SIZE`, 65,535
    /// bytes: a node of a Merk, and a leaf of an MMR that an append reads
    /// beside its own. A grove that holds a longer one loads more bytes
    /// than this for it.
    WorstCaseCostsTypeWithTreeTypes(HashMap<KeyInfoPath, (TreeType, WorstCaseLayerInformation)>),
}
