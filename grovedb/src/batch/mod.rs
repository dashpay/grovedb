//! Apply multiple GroveDB operations atomically.

mod backward_references;
mod batch_structure;

/// The cross-segment consistency gate of `apply_partial_batch`: what the
/// initial segment wrote and deleted, so add-on ops that cannot be applied
/// coherently after it are refused (issue #842).
mod initial_segment_footprint;

/// Indexed-tree helpers for the batch apply pipeline (pre-apply
/// aggregate capture + post-apply secondary mirror) — covers
/// `ProvableCountIndexedTree`, `ProvableSumIndexedTree`, and
/// `ProvableCountProvableSumIndexedTree`. Extracted from `mod.rs` to
/// keep the propagation pattern self-contained.
mod indexed_tree;

#[cfg(feature = "estimated_costs")]
pub mod estimated_costs;

pub mod key_info;

mod conditional_insert_target;
mod filled_tree_insert_checks;
mod mode;
mod move_element;
#[cfg(all(test, grovedb_test_engine))]
mod multi_insert_cost_tests;

#[cfg(all(test, grovedb_test_engine))]
mod just_in_time_cost_tests;
/// Just-in-time reference update handling for batch operations.
pub mod just_in_time_reference_update;
mod just_in_time_value_update;
mod options;
mod refresh_reference_mode;
#[cfg(all(test, grovedb_test_engine))]
mod replacement_accounting_cost_tests;
#[cfg(all(test, grovedb_test_engine))]
pub(crate) mod replacement_test_support;
#[cfg(all(test, grovedb_test_engine))]
mod same_batch_reference_prediction_tests;
#[cfg(all(test, grovedb_test_engine))]
mod single_deletion_cost_tests;
#[cfg(all(test, grovedb_test_engine))]
mod single_insert_cost_tests;
#[cfg(all(test, grovedb_test_engine))]
mod single_sum_item_deletion_cost_tests;
#[cfg(all(test, grovedb_test_engine))]
mod single_sum_item_insert_cost_tests;
/// Where a batch stops from grove version 6, and what it leaves there.
mod stop_points;

use crate::{bidirectional_references::batch_maintains_backward_references, BackwardsReferences};
use core::fmt;
use std::{
    cell::Cell,
    cmp::Ordering,
    collections::{btree_map::Entry, hash_map::Entry as HashMapEntry, BTreeMap, HashMap, HashSet},
    hash::{Hash, Hasher},
    ops::{Add, AddAssign},
    slice::Iter,
    vec::IntoIter,
};

#[cfg(feature = "estimated_costs")]
use estimated_costs::{
    average_case_costs::AverageCaseTreeCacheKnownPaths,
    worst_case_costs::WorstCaseTreeCacheKnownPaths,
};
use grovedb_costs::{
    cost_return_on_error, cost_return_on_error_into, cost_return_on_error_into_no_add,
    cost_return_on_error_no_add,
    storage_cost::{
        removal::{StorageRemovedBytes, StorageRemovedBytes::BasicStorageRemoval},
        transition::ElementFlagsUpdate,
        StorageCost,
    },
    CostResult, CostsExt, OperationCost,
};
use grovedb_element::ElementType;
use grovedb_merk::{
    cost_model::{Carrier, PropagationCostModel},
    element::{
        costs::ElementCostExtensions, delete::ElementDeleteFromStorageExtensions,
        exists::ElementExistsInStorageExtensions, get::ElementFetchFromStorageExtensions,
        insert::ElementInsertToStorageExtensions, tree_type::ElementTreeTypeExtensions,
    },
    store::NodeStore,
    tree::{value_hash, AggregateData, NULL_HASH},
    tree_type::TreeType,
    CryptoHash, Error as MerkError, Merk, MerkType, OldValueDisposition, Op,
    RootHashKeyAndAggregateData,
};
use grovedb_path::SubtreePath;
use grovedb_storage::{
    flat::{pending_prefix_drops_namespace, stage_pending_prefix_drop, PendingPrefixDropRecord},
    FlatStore,
};
use grovedb_version::{
    check_grovedb_v0_with_cost, error::GroveVersionError, version::GroveVersion,
};
use grovedb_visualize::{Drawer, Visualize};
use initial_segment_footprint::InitialSegmentFootprint;
use itertools::Itertools;
use key_info::{KeyInfo, KeyInfo::KnownKey};
pub use options::BatchApplyOptions;
pub use refresh_reference_mode::RefreshReferenceMode;

use self::stop_points::{StopPoints, TransactionStopPoints};
pub use crate::batch::batch_structure::{OpsByLevelPath, OpsByPath};
#[cfg(feature = "estimated_costs")]
use crate::batch::estimated_costs::EstimatedCostsType;
use crate::{
    batch::{batch_structure::BatchStructure, mode::BatchRunMode},
    bidirectional_references::BidirectionalReference,
    element::{MaxReferenceHop, SumValue},
    engine::{EngineBatch, SubtreeHandle, WriteGroup},
    operations::{
        delete::DeleteOptions, get::MAX_REFERENCE_HOPS, insert::check_wide_sum_tree_creation,
        proof::util::hex_to_ascii,
    },
    propagation::{self, Left, LeftAxis},
    reference_path::{
        path_from_reference_path_type, path_from_reference_qualified_path_type, ReferencePathType,
    },
    util::{validate_path_segment_lengths, TxRef},
    Element, ElementFlags, Engine, Error, GroveDb, Transaction, TransactionArg,
};

/// Controls how a `DeleteTree` operation handles non-empty subtrees.
///
/// This enum is attached to each `DeleteTree` operation individually,
/// replacing the old batch-level `allow_deleting_non_empty_trees` /
/// `deleting_non_empty_trees_returns_error` flags on `BatchApplyOptions`.
///
/// The variants differ along two axes — whether emptiness is checked at
/// apply time, and what happens to the subtree's storage:
///
/// | variant | assumes | emptiness check | contents' storage |
/// |---|---|---|---|
/// | `DontCheckWithNoCleanup` | already empty | skipped (proven earlier) | none exist |
/// | `Error` | may be non-empty | yes → error | delete only proceeds when empty; defensive sweep |
/// | `Skip` | may be non-empty | yes → skip op | delete only proceeds when empty; defensive sweep |
/// | `DeleteChildren` | may be non-empty | skipped | cleaned up recursively, O(contents) |
/// | `DropFlat` | populated, **no child subtrees** | skipped | range-tombstoned via redo record, O(1) |
#[derive(Debug, PartialEq, Eq, Hash, Clone, Copy)]
pub enum SubelementsDeletionBehavior {
    /// **Assumes the subtree is already empty.** Skips the apply-time
    /// emptiness check and the post-apply storage cleanup: the tree
    /// element is removed from the parent Merk unconditionally, and no
    /// child storage is touched — because for an empty tree there is
    /// nothing to clean, skipping is free, not a feature.
    ///
    /// This is an I/O optimization for callers that have *just proven*
    /// emptiness, not a way to abandon contents. The canonical producer is
    /// GroveDB's own op generation (`delete_operation_for_delete_internal`,
    /// reached via `delete_operations_for_delete_up_tree_while_empty`),
    /// which emits this variant only inside its `is_empty` branch — a
    /// check that also counts same-batch deletes as removed and same-batch
    /// inserts as making the tree non-empty. From `GROVE_V4` it does not
    /// count a same-batch `DeleteTree` with [`Self::Skip`], as the apply path
    /// does not: the batch drops that delete when its child is not empty, so
    /// counting it would abandon the child. The window between that check
    /// and apply is covered by `verify_consistency_of_operations` (on by
    /// default), which rejects batches inserting under a deleted path.
    ///
    /// Misuse — applying this to a tree that still has contents — removes
    /// the element anyway and silently orphans the contents' storage:
    /// unreachable, un-tracked (nothing records the abandoned prefix), and
    /// permanently leaked, with the stale bytes poisoning the identical
    /// re-derived prefix if the path is ever re-created. To deliberately
    /// drop a *populated* tree, use [`Self::DropFlat`] (no child subtrees,
    /// O(1), storage reclaimed) or [`Self::DeleteChildren`] (recursive
    /// cleanup, O(contents)).
    ///
    /// Under `BackwardsReferences::Check` (`GROVE_V4`+) the
    /// declaration also stands in for the removed subtree's
    /// backward-reference participant scan: every element the batch removed
    /// beneath the tree passed through the old-value observer (or the full
    /// batch's preparation), so nothing unobserved can remain and nothing is
    /// read. A false declaration therefore also strands the registrations of
    /// any participant it leaks, exactly like the storage.
    ///
    /// One exception to "touches no child storage": an indexed primary
    /// still gets its per-axis secondary namespaces swept, because those
    /// live outside the primary's prefix and can hold stale rows even when
    /// the primary is empty. On an empty tree that sweep is a no-op.
    ///
    /// Note the non-batching path (`apply_operations_without_batching`)
    /// maps this to `allow_deleting_non_empty_trees: true`, i.e. a full
    /// recursive delete — the no-cleanup semantics only hold on the real
    /// batch path.
    DontCheckWithNoCleanup,
    /// Check emptiness at apply time. If the subtree is non-empty, return
    /// `Error::DeletingNonEmptyTree` and fail the batch.
    Error,
    /// Do not check whether the subtree is empty before deleting, but
    /// still perform post-apply storage cleanup to remove the child
    /// subtree's storage (and any nested subtrees), walking the structure
    /// via `find_subtrees` — O(contents). Use this when the subtree may
    /// contain children that should be recursively cleaned up. Under
    /// `BackwardsReferences::Check` the contents are also scanned
    /// for backward-reference participants before commit.
    DeleteChildren,
    /// Check emptiness at apply time. If the subtree is non-empty,
    /// silently skip this `DeleteTree` operation (no error, no deletion).
    Skip,
    /// Flat-subtree drop (issue #848, `GROVE_V4`+): delete the tree
    /// element from its parent Merk unconditionally — no emptiness check,
    /// no content sweep, O(1) in the subtree's size — and stage the
    /// subtree's storage prefixes (primary plus, for indexed primaries,
    /// all three axis secondaries) in a durable redo record committed
    /// atomically with the batch. Storage is reclaimed outside consensus
    /// by DB-level range tombstones: immediately after the commit when
    /// GroveDB owns the transaction, at the caller's next
    /// `flush_pending_prefix_drops` otherwise.
    ///
    /// Requires the `DeleteTreeDontCheckForBackwardsReferences` twin; the checked `DeleteTree` is
    /// refused before reading anything.
    /// The caller declares the subtree contains **no child subtrees**; a
    /// false declaration leaks the children's storage (unreachable,
    /// invisible to hashes/proofs/sync) but never corrupts state. The
    /// dropped path must not be re-created before its record drains. See
    /// `operations::delete::flat_drop` for the full contract.
    ///
    /// This is the only variant whose contract permits contents: unlike
    /// [`Self::DontCheckWithNoCleanup`] ("already empty, skip the
    /// redundant check"), `DropFlat` means "full, drop it anyway — and
    /// physically reclaim the storage, tracked and crash-safe".
    DropFlat,
}

/// Metadata for non-Merk tree types, carrying tree-type-specific state
/// through the batch system.
#[derive(Debug, PartialEq, Eq, Hash, Clone)]
pub enum NonMerkTreeMeta {
    /// CommitmentTree state: total_count and chunk_power.
    CommitmentTree {
        /// Total number of entries appended so far.
        total_count: u64,
        /// Power-of-2 chunk size for the bulk append layer.
        chunk_power: u8,
    },
    /// MmrTree state: mmr_size.
    MmrTree {
        /// MMR size (number of nodes, not leaves).
        mmr_size: u64,
    },
    /// BulkAppendTree state: total_count and chunk_power.
    BulkAppendTree {
        /// Total number of entries appended so far.
        total_count: u64,
        /// Power-of-2 chunk size for epochs.
        chunk_power: u8,
    },
    /// DenseAppendOnlyFixedSizeTree state: count and height.
    DenseTree {
        /// Number of entries inserted so far.
        count: u16,
        /// Fixed height of the dense Merkle tree.
        height: u8,
    },
    /// PrivateDocumentStore state: total_count plus the committed config
    /// {entry_size, chunk_power}.
    PrivateDocumentStore {
        /// Total number of entries appended so far.
        total_count: u64,
        /// Committed byte length of every entry.
        entry_size: u32,
        /// Power-of-2 chunk size for epochs.
        chunk_power: u8,
    },
}

impl NonMerkTreeMeta {
    /// Returns the `TreeType` corresponding to this metadata.
    pub fn to_tree_type(&self) -> TreeType {
        match self {
            NonMerkTreeMeta::CommitmentTree { chunk_power, .. } => {
                TreeType::CommitmentTree(*chunk_power)
            }
            NonMerkTreeMeta::MmrTree { .. } => TreeType::MmrTree,
            NonMerkTreeMeta::BulkAppendTree { chunk_power, .. } => {
                TreeType::BulkAppendTree(*chunk_power)
            }
            NonMerkTreeMeta::DenseTree { height, .. } => {
                TreeType::DenseAppendOnlyFixedSizeTree(*height)
            }
            NonMerkTreeMeta::PrivateDocumentStore { chunk_power, .. } => {
                TreeType::PrivateDocumentStore(*chunk_power)
            }
        }
    }

    /// Constructs an `Element` from this metadata with the given flags.
    pub fn to_element(&self, flags: Option<ElementFlags>) -> Element {
        match self {
            NonMerkTreeMeta::CommitmentTree {
                total_count,
                chunk_power,
            } => Element::new_commitment_tree(*total_count, *chunk_power, flags),
            NonMerkTreeMeta::MmrTree { mmr_size } => Element::new_mmr_tree(*mmr_size, flags),
            NonMerkTreeMeta::BulkAppendTree {
                total_count,
                chunk_power,
            } => Element::new_bulk_append_tree(*total_count, *chunk_power, flags),
            NonMerkTreeMeta::DenseTree { count, height } => {
                Element::new_dense_tree(*count, *height, flags)
            }
            NonMerkTreeMeta::PrivateDocumentStore {
                total_count,
                entry_size,
                chunk_power,
            } => {
                Element::new_private_document_store(*total_count, *entry_size, *chunk_power, flags)
            }
        }
    }

    /// Extracts the count field used in `execute_ops_on_path`.
    pub fn count(&self) -> u64 {
        match self {
            NonMerkTreeMeta::CommitmentTree { total_count, .. } => *total_count,
            NonMerkTreeMeta::MmrTree { mmr_size } => *mmr_size,
            NonMerkTreeMeta::BulkAppendTree { total_count, .. } => *total_count,
            NonMerkTreeMeta::DenseTree { count, .. } => *count as u64,
            NonMerkTreeMeta::PrivateDocumentStore { total_count, .. } => *total_count,
        }
    }
}

/// Operations for batch processing.
///
/// User-facing variants: `InsertWithKnownToNotAlreadyExist`, `InsertIfNotExists`,
/// `InsertOrReplace`, `Replace`, `Patch`, `RefreshReference`, `Delete`,
/// `DeleteTree`, `CommitmentTreeInsert`, `MmrTreeAppend`, `BulkAppend`,
/// `DenseTreeInsert`.
///
/// Internal variants (`ReplaceTreeRootKey`, `InsertTreeWithRootHash`,
/// `ReplaceNonMerkTreeRoot`, `InsertNonMerkTree`) are marked
/// `#[non_exhaustive]` so they **cannot be constructed by external crates**.
/// They are produced solely by batch propagation / preprocessing within
/// this crate.
#[derive(Debug, PartialEq, Eq, Hash, Clone)]
pub enum GroveOp {
    /// **Internal only — do not construct directly.**
    /// Replace tree root key for standard Merk trees.
    ///
    /// Used by propagation to update an existing Merk tree's root hash
    /// and aggregate data. For non-Merk trees, see `ReplaceNonMerkTreeRoot`.
    ///
    /// This variant is `#[non_exhaustive]` and cannot be constructed outside
    /// of this crate.
    #[non_exhaustive]
    ReplaceTreeRootKey {
        /// Hash
        hash: [u8; 32],
        /// Root key
        root_key: Option<Vec<u8>>,
        /// Aggregate data
        aggregate_data: AggregateData,
    },
    /// Inserts an element that the caller knows does not yet exist.
    /// This is a performance optimization hint — no existence check is
    /// performed. The caller asserts the key is new.
    InsertWithKnownToNotAlreadyExist {
        /// Element
        element: Element,
    },
    /// Inserts an element only if the key does not already exist.
    /// An existence check is performed; if the key is found the behaviour
    /// depends on `error_if_exists`:
    /// - `true`: the operation is rejected with an error (default).
    /// - `false`: the insert is silently skipped.
    InsertIfNotExists {
        /// Element
        element: Element,
        /// If true, return an error when the key already exists.
        /// If false, silently skip the insert.
        error_if_exists: bool,
    },
    /// Inserts or Replaces an element
    InsertOrReplace {
        /// Element
        element: Element,
    },
    /// [`InsertOrReplace`](Self::InsertOrReplace) that declares the value it
    /// displaces takes no part in backward references: no maintenance is
    /// planned for it, the estimator charges no displaced-participant
    /// fan-out, and a populated subtree it replaces is not scanned. GroveDB
    /// still reads the displaced value for the write, so a value that does
    /// participate is refused rather than left with stale references.
    InsertOrReplaceDontCheckForBackwardsReferences {
        /// Element
        element: Element,
    },
    /// Replace
    Replace {
        /// Element
        element: Element,
    },
    /// [`Replace`](Self::Replace) with the same declaration as
    /// [`InsertOrReplaceDontCheckForBackwardsReferences`](Self::InsertOrReplaceDontCheckForBackwardsReferences).
    ReplaceDontCheckForBackwardsReferences {
        /// Element
        element: Element,
    },
    /// Patch
    Patch {
        /// Element
        element: Element,
        /// Byte change
        change_in_bytes: i32,
    },
    /// [`Patch`](Self::Patch) with the same declaration as
    /// [`InsertOrReplaceDontCheckForBackwardsReferences`](Self::InsertOrReplaceDontCheckForBackwardsReferences).
    PatchDontCheckForBackwardsReferences {
        /// Element
        element: Element,
        /// Byte change
        change_in_bytes: i32,
    },
    /// **Internal only — do not construct directly.**
    /// Insert tree with root hash for standard Merk trees.
    ///
    /// Created during batch propagation from an `InsertOrReplace`/`InsertWithKnownToNotAlreadyExist`/`InsertIfNotExists`
    /// occupied entry when a child subtree's root hash is propagated upward.
    /// For non-Merk trees, see `InsertNonMerkTree`.
    ///
    /// This variant is `#[non_exhaustive]` and cannot be constructed outside
    /// of this crate.
    #[non_exhaustive]
    InsertTreeWithRootHash {
        /// Hash
        hash: [u8; 32],
        /// Root key
        root_key: Option<Vec<u8>>,
        /// Flags
        flags: Option<ElementFlags>,
        /// Aggregate Data such as sum
        aggregate_data: AggregateData,
        /// True if the original element was wrapped in `Element::NonCounted`.
        /// Set during propagation; on execution the reconstructed tree
        /// element is re-wrapped so the on-disk bytes preserve the wrapper
        /// and the parent count tree's aggregate excludes the subtree.
        non_counted: bool,
        /// True if the original element was wrapped in `Element::NotSummed`.
        /// Set during propagation; on execution the reconstructed
        /// sum-tree element is re-wrapped so the on-disk bytes preserve
        /// the wrapper and the parent sum tree's running sum excludes
        /// the subtree.
        not_summed: bool,
        /// True if the original element was wrapped in
        /// `Element::NotCountedOrSummed`. Set during propagation; on
        /// execution the reconstructed sum-bearing-tree element is
        /// re-wrapped so the on-disk bytes preserve the wrapper, and the
        /// parent's running count AND sum both exclude the subtree.
        not_counted_or_summed: bool,
    },
    /// **Internal only — do not construct directly.**
    /// Replace root hash for a non-Merk tree (CommitmentTree, MmrTree,
    /// BulkAppendTree, DenseTree). Produced by preprocessing functions.
    ///
    /// This variant is `#[non_exhaustive]` and cannot be constructed outside
    /// of this crate.
    #[non_exhaustive]
    ReplaceNonMerkTreeRoot {
        /// New root hash (sinsemilla root, MMR root, state root, dense root).
        hash: [u8; 32],
        /// Tree-type-specific metadata (count, chunk_power, height, etc.).
        meta: NonMerkTreeMeta,
    },
    /// **Internal only — do not construct directly.**
    /// Insert a non-Merk tree with root hash during propagation.
    ///
    /// Created when propagation encounters an occupied entry that is a
    /// non-Merk tree element (CommitmentTree, MmrTree, BulkAppendTree,
    /// DenseTree).
    ///
    /// This variant is `#[non_exhaustive]` and cannot be constructed outside
    /// of this crate.
    #[non_exhaustive]
    InsertNonMerkTree {
        /// Hash
        hash: [u8; 32],
        /// Root key
        root_key: Option<Vec<u8>>,
        /// Flags
        flags: Option<ElementFlags>,
        /// Aggregate data (always NoAggregateData for non-Merk trees)
        aggregate_data: AggregateData,
        /// Tree-type-specific metadata.
        meta: NonMerkTreeMeta,
        /// True if the original element was wrapped in `Element::NonCounted`.
        /// On execution the reconstructed element is re-wrapped to preserve
        /// the wrapper byte on disk.
        non_counted: bool,
    },
    /// **Internal only — do not construct directly.**
    /// Replace both primary and secondary root keys for an aggregate-
    /// indexed tree element (e.g. `CountIndexedTree`, and the planned
    /// `SumIndexedTree` / other aggregate-indexed shapes) after batch ops
    /// mutated its primary Merk. Carries both child Merks' new
    /// `(root_hash, root_key)` plus the primary's aggregate value; the
    /// parent merk node uses these in `combine_hash_three` (H1-A) to
    /// recompute its value_hash via
    /// `Op::ReplaceLayeredCountIndexedReference` (and its future
    /// aggregate-shape siblings).
    ///
    /// The op is aggregate-agnostic: `primary_aggregate_data` is an
    /// `AggregateData` enum, so the same propagation op works for Count,
    /// ProvableCount, and any future Sum / BigSum / ProvableSum / etc.
    /// secondary-indexed variants. Today this is produced only by
    /// `execute_ops_on_path` when a level's path resolves to a
    /// CountIndexedTree primary; consumed at the parent level to update
    /// the cidx (or future aggregate-cidx) element bytes consistently
    /// with both child Merks.
    ///
    /// This variant is `#[non_exhaustive]` and cannot be constructed outside
    /// of this crate.
    #[non_exhaustive]
    ReplaceAggregateIndexedTreeRootKeys {
        /// Primary Merk's new root hash.
        primary_hash: [u8; 32],
        /// Primary Merk's new root key.
        primary_root_key: Option<Vec<u8>>,
        /// Primary Merk's new aggregate, whichever the indexed variant
        /// carries — count for PCIT, sum for PSIT, count-and-sum for PCPSIT.
        primary_aggregate_data: AggregateData,
        /// Every configured axis's new state, as
        /// `(axis_tag, root_hash, root_key)`, in the element's canonical axis
        /// order. One entry for the single-axis variants (PCIT, PSIT); up to
        /// three for a PCPSIT indexing count, sum and avg.
        ///
        /// The consumer rebuilds the element from these and derives the second
        /// input to the H1-A `combine_hash_three`: the single axis's root hash
        /// directly for PCIT/PSIT, or `axes_digest` over all of them for
        /// PCPSIT.
        axes: Vec<(u8, [u8; 32], Option<Vec<u8>>)>,
    },
    /// Insert-side counterpart of [`Self::ReplaceAggregateIndexedTreeRootKeys`]
    /// for an indexed primary CREATED in this same batch: there is no stored
    /// element to read during propagation, so the op carries the caller's
    /// element itself (root keys unset — enforced by the rootless-aggregate
    /// rule) alongside the computed primary and per-axis secondary state.
    /// Internal: emitted by the bubble-up when a deeper level finishes under
    /// a freshly-inserted indexed element; rejected in user-supplied batches.
    InsertAggregateIndexedTreeRootKeys {
        /// The freshly created indexed element as the caller supplied it.
        element: Element,
        /// Root hash of the indexed primary Merk after this batch's ops.
        primary_hash: CryptoHash,
        /// Root key of the indexed primary Merk after this batch's ops.
        primary_root_key: Option<Vec<u8>>,
        /// The primary's aggregate data after this batch's ops.
        primary_aggregate_data: AggregateData,
        /// Post-mirror per-axis state, in the element's canonical axis
        /// order: `(axis_tag, secondary_root_hash, secondary_root_key)`.
        axes: Vec<(u8, CryptoHash, Option<Vec<u8>>)>,
    },
    /// Refresh a reference. The full op shape (which on-disk variant,
    /// trust mode, sum-update behavior) lives in `mode` — see
    /// [`RefreshReferenceMode`] for the per-variant contract.
    ///
    /// `non_counted` declares whether the rebuilt element is wrapped
    /// in `NonCounted` (suppresses the count contribution in a
    /// count-bearing parent). Under trusted variants it is written at
    /// face value; under untrusted variants it is cross-checked
    /// against on-disk and a mismatch is rejected (a silent wrapper
    /// drop would corrupt the parent's count aggregate).
    ///
    /// Under trusted variants, the apply path writes the op's payload
    /// (`reference_path_type`, `max_reference_hop`, `flags`, and the
    /// mode's contained sum if any) verbatim. If on-disk has a
    /// different variant or wrapper, it gets silently coerced — the
    /// parent's count/sum aggregate may become inconsistent, caller's
    /// responsibility.
    ///
    /// Under untrusted variants, the apply path reads on-disk,
    /// cross-checks variant and wrapper, and writes back with the
    /// on-disk path / max-hop / flags / wrapper. For
    /// `SumItemReferenceUntrustedValueUpdate(v)` the op's `v`
    /// overrides the on-disk sum; the other untrusted variants write
    /// the on-disk element back verbatim. Op fields
    /// `reference_path_type`, `max_reference_hop`, and `flags` are
    /// used only for the average / worst case cost models in
    /// untrusted mode.
    /// INTERNAL — derived by the backward-references batch preprocessor,
    /// never accepted from callers. Writes `element` with the explicitly
    /// provided node value hash, already computed per the family's rule.
    /// With `inner` the hash of the element's serialization with its
    /// referrer list emptied, a referrer rewrite carries
    /// `combine(inner, end_hash)` and a lazy referrer-list cleanup carries
    /// the cleaned element's `inner`, which the cleanup does not change.
    #[non_exhaustive]
    ReplaceBackwardReferenceFamilyMember {
        /// The full family element to store (referrer lists included).
        element: Element,
        /// The node value hash the write installs.
        node_value_hash: CryptoHash,
        /// The resolved end-of-chain hash a bidirectional reference commits
        /// to (`None` for the item variants); lets merk recompute the node
        /// value hash if a flags-update callback rewrites the stored bytes.
        end_hash: Option<CryptoHash>,
    },
    /// Re-resolves and rewrites a stored reference's value hash. See
    /// [`RefreshReferenceMode`] for the per-variant contract.
    RefreshReference {
        /// The reference path written under trusted variants. Under
        /// untrusted variants the on-disk path is preserved; this
        /// field is consulted only for the cost estimate.
        reference_path_type: ReferencePathType,
        /// Max hops written under trusted variants. Same trust-mode
        /// semantics as `reference_path_type`.
        max_reference_hop: MaxReferenceHop,
        /// Fully specifies the op: on-disk variant, trust mode, and
        /// sum-update behavior. See [`RefreshReferenceMode`].
        mode: RefreshReferenceMode,
        /// Element flags written under trusted variants. Same
        /// trust-mode semantics as `reference_path_type`.
        flags: Option<ElementFlags>,
        /// Declares whether the rebuilt element is wrapped in
        /// `NonCounted`. Trusted variants write at face value;
        /// untrusted cross-check against on-disk.
        non_counted: bool,
    },
    /// Delete
    Delete,
    /// [`Delete`](Self::Delete) that declares the deleted value takes no part
    /// in backward references: no cascade is planned for it, the estimator
    /// charges no displaced-participant fan-out or delete probe, and a
    /// populated subtree it removes is not scanned. GroveDB still reads the
    /// value for the delete, so a value that does participate is refused.
    DeleteDontCheckForBackwardsReferences,
    /// Delete tree
    DeleteTree(TreeType, SubelementsDeletionBehavior),
    /// [`DeleteTree`](Self::DeleteTree) with the same declaration as
    /// [`DeleteDontCheckForBackwardsReferences`](Self::DeleteDontCheckForBackwardsReferences): the subtree's contents are
    /// declared free of participants. Recursive removals still check that
    /// on the cleanup walk they make anyway; a flat drop requires it.
    DeleteTreeDontCheckForBackwardsReferences(TreeType, SubelementsDeletionBehavior),
    /// Insert a note commitment + payload into a CommitmentTree
    CommitmentTreeInsert {
        /// 32-byte note commitment (must be a valid Pallas field element)
        cmx: [u8; 32],
        /// 32-byte nullifier (rho) of the spent note
        rho: [u8; 32],
        /// 32-byte value commitment (cv_net) of the note. Stored unencrypted;
        /// required for outgoing-note (OVK) recovery.
        cv_net: [u8; 32],
        /// Payload data (typically encrypted note)
        payload: Vec<u8>,
    },
    /// Append a value to an MmrTree
    MmrTreeAppend {
        /// Value to append (will be Blake3-hashed for the leaf)
        value: Vec<u8>,
    },
    /// Append a value to a BulkAppendTree
    BulkAppend {
        /// Value to append
        value: Vec<u8>,
    },
    /// Insert a value into a DenseAppendOnlyFixedSizeTree
    DenseTreeInsert {
        /// Value to insert
        value: Vec<u8>,
    },
    /// Append a fixed-size entry to a PrivateDocumentStore. The entry's
    /// length must equal the store's committed `entry_size`; the append is
    /// rejected otherwise.
    PrivateDocumentStoreInsert {
        /// Entry to append (exactly `entry_size` bytes)
        entry: Vec<u8>,
    },
    /// Move the element at this op's key to `new_key` in the same subtree,
    /// keeping its stored bytes and, for a tree, the stored nodes of
    /// everything under it. See [`QualifiedGroveDbOp::move_op`] for the
    /// rules.
    Move {
        /// The key the element moves to.
        new_key: Vec<u8>,
    },
}

impl GroveOp {
    /// Whether the op removes the element at its key whenever the batch
    /// holding it applies.
    ///
    /// True for every delete except a `DeleteTree` with
    /// [`SubelementsDeletionBehavior::Skip`]: the batch drops that op when the
    /// tree it names is not empty, and the element stays. Emptiness checks
    /// that count a batch's deletes as removing their keys count only these.
    pub(crate) fn always_removes_its_key(&self) -> bool {
        match self {
            GroveOp::Delete | GroveOp::DeleteDontCheckForBackwardsReferences => true,
            GroveOp::DeleteTree(_, behavior)
            | GroveOp::DeleteTreeDontCheckForBackwardsReferences(_, behavior) => {
                !matches!(behavior, SubelementsDeletionBehavior::Skip)
            }
            _ => false,
        }
    }

    /// Whether this is a `DontCheckForBackwardsReferences` twin: the op declares that the value it
    /// displaces takes no part in backward references.
    pub fn is_dont_check_for_backwards_references(&self) -> bool {
        matches!(
            self,
            GroveOp::InsertOrReplaceDontCheckForBackwardsReferences { .. }
                | GroveOp::ReplaceDontCheckForBackwardsReferences { .. }
                | GroveOp::PatchDontCheckForBackwardsReferences { .. }
                | GroveOp::DeleteDontCheckForBackwardsReferences
                | GroveOp::DeleteTreeDontCheckForBackwardsReferences(..)
        )
    }

    /// What the op declares about the value it displaces: a `DontCheckForBackwardsReferences` twin
    /// declares [`BackwardsReferences::DontCheck`], every other op
    /// [`BackwardsReferences::Check`].
    pub fn backwards_references(&self) -> BackwardsReferences {
        if self.is_dont_check_for_backwards_references() {
            BackwardsReferences::DontCheck
        } else {
            BackwardsReferences::Check
        }
    }

    /// The `DontCheckForBackwardsReferences` twin of a displacing op (`InsertOrReplace`, `Replace`,
    /// `Patch`, `Delete`, `DeleteTree`); every other op is returned as is.
    pub fn dont_check_for_backwards_references(self) -> Self {
        match self {
            GroveOp::InsertOrReplace { element } => {
                GroveOp::InsertOrReplaceDontCheckForBackwardsReferences { element }
            }
            GroveOp::Replace { element } => {
                GroveOp::ReplaceDontCheckForBackwardsReferences { element }
            }
            GroveOp::Patch {
                element,
                change_in_bytes,
            } => GroveOp::PatchDontCheckForBackwardsReferences {
                element,
                change_in_bytes,
            },
            GroveOp::Delete => GroveOp::DeleteDontCheckForBackwardsReferences,
            GroveOp::DeleteTree(tree_type, behavior) => {
                GroveOp::DeleteTreeDontCheckForBackwardsReferences(tree_type, behavior)
            }
            other => other,
        }
    }

    /// The checked variant of a `DontCheckForBackwardsReferences` twin; every other op is returned
    /// as is. Execution paths that do not care about the declaration
    /// normalise through this after reading it.
    pub fn checked(self) -> Self {
        match self {
            GroveOp::InsertOrReplaceDontCheckForBackwardsReferences { element } => {
                GroveOp::InsertOrReplace { element }
            }
            GroveOp::ReplaceDontCheckForBackwardsReferences { element } => {
                GroveOp::Replace { element }
            }
            GroveOp::PatchDontCheckForBackwardsReferences {
                element,
                change_in_bytes,
            } => GroveOp::Patch {
                element,
                change_in_bytes,
            },
            GroveOp::DeleteDontCheckForBackwardsReferences => GroveOp::Delete,
            GroveOp::DeleteTreeDontCheckForBackwardsReferences(tree_type, behavior) => {
                GroveOp::DeleteTree(tree_type, behavior)
            }
            other => other,
        }
    }

    /// Stable per-variant sort tag used by [`Ord::cmp`] and exposed
    /// `pub(crate)` so tests can pin the exact value (not just relative
    /// ordering). Changing any of these numbers is observable to
    /// downstream sort-order assumptions in the batch pipeline; the
    /// associated tests are intentionally strict.
    pub(crate) fn to_u8(&self) -> u8 {
        match self {
            // A `DontCheckForBackwardsReferences` twin sorts with its checked variant; `Ord` breaks
            // the tie on the declaration so it stays consistent with `Eq`.
            GroveOp::DeleteTree(..) | GroveOp::DeleteTreeDontCheckForBackwardsReferences(..) => 0,
            // 1 used to be used for the DeleteSumTree
            GroveOp::Delete | GroveOp::DeleteDontCheckForBackwardsReferences => 2,
            GroveOp::InsertTreeWithRootHash { .. } => 3,
            GroveOp::ReplaceTreeRootKey { .. } => 4,
            GroveOp::RefreshReference { .. } => 5,
            GroveOp::Replace { .. } | GroveOp::ReplaceDontCheckForBackwardsReferences { .. } => 6,
            GroveOp::Patch { .. } | GroveOp::PatchDontCheckForBackwardsReferences { .. } => 7,
            GroveOp::InsertOrReplace { .. }
            | GroveOp::InsertOrReplaceDontCheckForBackwardsReferences { .. } => 8,
            GroveOp::InsertWithKnownToNotAlreadyExist { .. } => 9,
            GroveOp::InsertIfNotExists { .. } => 10,
            GroveOp::CommitmentTreeInsert { .. } => 11,
            GroveOp::MmrTreeAppend { .. } => 12,
            GroveOp::BulkAppend { .. } => 13,
            GroveOp::DenseTreeInsert { .. } => 14,
            GroveOp::ReplaceNonMerkTreeRoot { .. } => 15,
            GroveOp::InsertNonMerkTree { .. } => 16,
            GroveOp::ReplaceAggregateIndexedTreeRootKeys { .. } => 17,
            GroveOp::InsertAggregateIndexedTreeRootKeys { .. } => 18,
            GroveOp::PrivateDocumentStoreInsert { .. } => 19,
            GroveOp::ReplaceBackwardReferenceFamilyMember { .. } => 20,
            GroveOp::Move { .. } => 21,
        }
    }

    /// True if and only if this op, when applied at a cidx primary's path, can
    /// change the `count_value` (or absence) of the element at the
    /// op's key — and therefore requires the cidx primary's secondary
    /// mirror to be updated for that key.
    ///
    /// Used by `execute_ops_on_path`'s pre-state capture pass: only
    /// ops that may change a key's count_value are read from disk
    /// before apply, so the post-apply mirror knows the (old, new)
    /// count delta.
    ///
    /// # Single source of truth — keep in sync with `GroveOp` variants
    ///
    /// This method uses an **exhaustive `match`** with no wildcard
    /// arm. Adding a new `GroveOp` variant forces an explicit decision
    /// here; the compiler will refuse to compile until the variant is
    /// classified. This is the guard that prevents the nested-cidx
    /// mirror-bug class (commit a8bb34fb) from recurring: that bug
    /// existed because the original inline `matches!()` was a
    /// non-exhaustive check, so the newly added
    /// `ReplaceAggregateIndexedTreeRootKeys` variant silently fell through
    /// to "doesn't mutate" and the outer's secondary stayed stale.
    #[cfg_attr(not(feature = "estimated_costs"), allow(dead_code))]
    pub(crate) fn can_mutate_child_count(&self) -> bool {
        match self {
            // User-facing leaf-level mutations: insert/replace/patch
            // all set a new (or unchanged) count_value on the affected
            // key; delete removes it. All require secondary mirror.
            GroveOp::InsertWithKnownToNotAlreadyExist { .. }
            | GroveOp::InsertIfNotExists { .. }
            | GroveOp::ReplaceBackwardReferenceFamilyMember { .. }
            | GroveOp::InsertOrReplace { .. }
            | GroveOp::InsertOrReplaceDontCheckForBackwardsReferences { .. }
            | GroveOp::Replace { .. }
            | GroveOp::ReplaceDontCheckForBackwardsReferences { .. }
            | GroveOp::Patch { .. }
            | GroveOp::PatchDontCheckForBackwardsReferences { .. }
            | GroveOp::Delete
            | GroveOp::DeleteDontCheckForBackwardsReferences
            | GroveOp::DeleteTree(..)
            | GroveOp::DeleteTreeDontCheckForBackwardsReferences(..)
            | GroveOp::RefreshReference { .. }
            // Removes the element from its key and writes it at another.
            | GroveOp::Move { .. } => true,

            // Bubble-up ops emitted by propagation. Each updates the
            // child element's bytes at the parent level — for
            // count-bearing trees this changes the aggregated
            // count_value, which is the secondary's sort key. Without
            // this arm, nested-cidx bubble-up silently leaves the
            // outer's secondary stale (commit a8bb34fb).
            GroveOp::ReplaceTreeRootKey { .. }
            | GroveOp::InsertTreeWithRootHash { .. }
            | GroveOp::ReplaceNonMerkTreeRoot { .. }
            | GroveOp::InsertNonMerkTree { .. }
            | GroveOp::ReplaceAggregateIndexedTreeRootKeys { .. }
            | GroveOp::InsertAggregateIndexedTreeRootKeys { .. } => true,

            // Non-Merk-tree leaf inserts (commitment/MMR/bulk-append/
            // dense) don't change count_value for their own entries
            // because these trees use non-Merk storage and don't
            // contribute counts to a parent cidx the same way. Their
            // own internal aggregation is handled by the tree-specific
            // propagation; they do NOT need a per-entry cidx secondary
            // mirror at the leaf level.
            GroveOp::CommitmentTreeInsert { .. }
            | GroveOp::MmrTreeAppend { .. }
            | GroveOp::BulkAppend { .. }
            | GroveOp::DenseTreeInsert { .. }
            | GroveOp::PrivateDocumentStoreInsert { .. } => false,
        }
    }

    /// Whether this op is a pending ancestor update: an internal variant
    /// that propagation (or non-Merk preprocessing) filed at the parent
    /// level to carry a child tree's new root hash, root key, aggregate
    /// and metadata up the grove.
    ///
    /// A partial batch pauses with these still queued. An add-on op from
    /// the callback that lands on the same `(path, key)` must be composed
    /// with — or refused against — the state such an op carries, never
    /// filed over it (issue #708); see
    /// `batch_structure::merge_add_on_op_over_pending`.
    pub(crate) fn is_pending_ancestor_update(&self) -> bool {
        matches!(
            self,
            GroveOp::ReplaceTreeRootKey { .. }
                | GroveOp::InsertTreeWithRootHash { .. }
                | GroveOp::ReplaceNonMerkTreeRoot { .. }
                | GroveOp::InsertNonMerkTree { .. }
                | GroveOp::ReplaceAggregateIndexedTreeRootKeys { .. }
                | GroveOp::InsertAggregateIndexedTreeRootKeys { .. }
        )
    }

    /// Whether an op can move an indexed primary entry's canonical
    /// secondary ROW — a strictly wider question than
    /// [`Self::can_mutate_child_count`].
    ///
    /// A canonical row binds the primary node's committed value hash as
    /// well as its `(count, sum)`, so any op that rewrites the entry at
    /// all can staleness the row. The non-Merk append ops are exactly the
    /// difference: an `MmrTreeAppend` leaves `(count, sum)` untouched but
    /// writes a new non-Merk root into the entry, which moves its
    /// commitment. Capturing on `can_mutate_child_count` left those rows
    /// bound to a hash that no longer existed, which `verify_grovedb`
    /// then reported as a stale target.
    ///
    /// EXHAUSTIVE on purpose — no `_` arm — so a new op variant is a
    /// compile error here rather than a silently unmirrored mutation.
    /// That is the same technique `can_mutate_child_count` uses, for the
    /// same bug class.
    pub(crate) fn can_mutate_indexed_secondary_row(&self) -> bool {
        match self {
            GroveOp::InsertWithKnownToNotAlreadyExist { .. }
            | GroveOp::InsertIfNotExists { .. }
            | GroveOp::ReplaceBackwardReferenceFamilyMember { .. }
            | GroveOp::InsertOrReplace { .. }
            | GroveOp::InsertOrReplaceDontCheckForBackwardsReferences { .. }
            | GroveOp::Replace { .. }
            | GroveOp::ReplaceDontCheckForBackwardsReferences { .. }
            | GroveOp::Patch { .. }
            | GroveOp::PatchDontCheckForBackwardsReferences { .. }
            | GroveOp::Delete
            | GroveOp::DeleteDontCheckForBackwardsReferences
            | GroveOp::DeleteTree(..)
            | GroveOp::DeleteTreeDontCheckForBackwardsReferences(..)
            | GroveOp::RefreshReference { .. }
            | GroveOp::Move { .. }
            | GroveOp::ReplaceTreeRootKey { .. }
            | GroveOp::InsertTreeWithRootHash { .. }
            | GroveOp::ReplaceNonMerkTreeRoot { .. }
            | GroveOp::InsertNonMerkTree { .. }
            | GroveOp::ReplaceAggregateIndexedTreeRootKeys { .. }
            | GroveOp::InsertAggregateIndexedTreeRootKeys { .. }
            // The four that `can_mutate_child_count` excludes: they
            // rewrite the entry's non-Merk root, hence its commitment.
            | GroveOp::CommitmentTreeInsert { .. }
            | GroveOp::MmrTreeAppend { .. }
            | GroveOp::BulkAppend { .. }
            | GroveOp::DenseTreeInsert { .. }
            // `preprocess_private_document_store_ops` rewrites this into
            // `ReplaceNonMerkTreeRoot` before the level executor runs, so
            // this arm is unreachable in the current pipeline. It answers
            // the same as what the op becomes, which keeps it correct if
            // that preprocessing is ever reordered or removed.
            | GroveOp::PrivateDocumentStoreInsert { .. } => true,
        }
    }
}

impl PartialOrd for GroveOp {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for GroveOp {
    fn cmp(&self, other: &Self) -> Ordering {
        self.to_u8().cmp(&other.to_u8()).then(
            self.is_dont_check_for_backwards_references()
                .cmp(&other.is_dont_check_for_backwards_references()),
        )
    }
}

/// Known keys path
#[derive(Eq, Clone, Debug)]
pub struct KnownKeysPath(Vec<Vec<u8>>);

impl Hash for KnownKeysPath {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash(state)
    }
}

impl PartialEq for KnownKeysPath {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl PartialEq<KeyInfoPath> for KnownKeysPath {
    fn eq(&self, other: &KeyInfoPath) -> bool {
        self.0 == other.to_path_refs()
    }
}

impl PartialEq<Vec<Vec<u8>>> for KnownKeysPath {
    fn eq(&self, other: &Vec<Vec<u8>>) -> bool {
        self.0 == other.as_slice()
    }
}

/// Key info path
#[derive(PartialOrd, Ord, Eq, Clone, Debug, Default)]
pub struct KeyInfoPath(pub Vec<KeyInfo>);

impl Hash for KeyInfoPath {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash(state)
    }
}

impl PartialEq for KeyInfoPath {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl PartialEq<Vec<Vec<u8>>> for KeyInfoPath {
    fn eq(&self, other: &Vec<Vec<u8>>) -> bool {
        if self.len() != other.len() as u32 {
            return false;
        }
        self.0.iter().zip(other.iter()).all(|(a, b)| a == b)
    }
}

impl PartialEq<Vec<&[u8]>> for KeyInfoPath {
    fn eq(&self, other: &Vec<&[u8]>) -> bool {
        if self.len() != other.len() as u32 {
            return false;
        }
        self.0.iter().zip(other.iter()).all(|(a, b)| a == b)
    }
}

impl<const N: usize> PartialEq<[&[u8]; N]> for KeyInfoPath {
    fn eq(&self, other: &[&[u8]; N]) -> bool {
        if self.len() != N as u32 {
            return false;
        }
        self.0.iter().zip(other.iter()).all(|(a, b)| a == b)
    }
}

impl Visualize for KeyInfoPath {
    fn visualize<W: std::io::Write>(&self, mut drawer: Drawer<W>) -> std::io::Result<Drawer<W>> {
        drawer.write(b"path: ")?;
        let mut path_out = Vec::new();
        let mut path_drawer = Drawer::new(&mut path_out);
        for k in &self.0 {
            path_drawer = k.visualize(path_drawer)?;
            path_drawer.write(b" ")?;
        }
        drawer.write(path_out.as_slice())?;
        Ok(drawer)
    }
}

impl KeyInfoPath {
    /// From a vector
    pub fn from_vec(vec: Vec<KeyInfo>) -> Self {
        KeyInfoPath(vec)
    }

    /// From a known path
    pub fn from_known_path<'p, P>(path: P) -> Self
    where
        P: IntoIterator<Item = &'p [u8]>,
        <P as IntoIterator>::IntoIter: ExactSizeIterator + DoubleEndedIterator + Clone,
    {
        KeyInfoPath(path.into_iter().map(|k| KnownKey(k.to_vec())).collect())
    }

    /// From a known owned path
    pub fn from_known_owned_path<P>(path: P) -> Self
    where
        P: IntoIterator<Item = Vec<u8>>,
        <P as IntoIterator>::IntoIter: ExactSizeIterator + DoubleEndedIterator + Clone,
    {
        KeyInfoPath(path.into_iter().map(KnownKey).collect())
    }

    /// To a path and consume
    pub fn to_path_consume(self) -> Vec<Vec<u8>> {
        self.0.into_iter().map(|k| k.get_key()).collect()
    }

    /// To a path
    pub fn to_path(&self) -> Vec<Vec<u8>> {
        self.0.iter().map(|k| k.get_key_clone()).collect()
    }

    /// Compare with a byte-vector path without allocating
    pub fn eq_path_vec(&self, other: &[Vec<u8>]) -> bool {
        self.0.len() == other.len()
            && self
                .0
                .iter()
                .zip(other.iter())
                .all(|(a, b)| a.as_slice() == b.as_slice())
    }

    /// To a path of refs
    pub fn to_path_refs(&self) -> Vec<&[u8]> {
        self.0.iter().map(|k| k.as_slice()).collect()
    }

    /// Return the last and all the other elements split
    pub fn split_last(&self) -> Option<(&KeyInfo, &[KeyInfo])> {
        self.0.split_last()
    }

    /// Return the last element
    pub fn last(&self) -> Option<&KeyInfo> {
        self.0.last()
    }

    /// As vector
    pub fn as_vec(&self) -> &Vec<KeyInfo> {
        &self.0
    }

    /// Check if it's empty
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Return length
    pub fn len(&self) -> u32 {
        self.0.len() as u32
    }

    /// Push a KeyInfo to self
    pub fn push(&mut self, k: KeyInfo) {
        self.0.push(k);
    }

    /// Iterate KeyInfo
    pub fn iterator(&self) -> Iter<'_, KeyInfo> {
        self.0.iter()
    }

    /// Into iterator
    pub fn into_iterator(self) -> IntoIter<KeyInfo> {
        self.0.into_iter()
    }
}

/// The positions a batch deletes explicitly (`Delete` / `DeleteTree` and
/// their `DontCheckForBackwardsReferences` twins), keyed by qualified path: a participant found
/// under a removed subtree at one of them is accounted for.
fn explicitly_deleted_positions(ops: &[QualifiedGroveDbOp]) -> HashSet<Vec<Vec<u8>>> {
    ops.iter()
        .filter(|op| {
            matches!(
                op.op,
                GroveOp::Delete
                    | GroveOp::DeleteDontCheckForBackwardsReferences
                    | GroveOp::DeleteTree(..)
                    | GroveOp::DeleteTreeDontCheckForBackwardsReferences(..)
            )
        })
        .filter_map(|op| {
            op.key.as_ref().map(|key| {
                let mut qualified = op.path.to_path();
                qualified.push(key.get_key_clone());
                qualified
            })
        })
        .collect()
}

/// Batch operation
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct QualifiedGroveDbOp {
    /// Path to a subtree - subject to an operation
    pub path: KeyInfoPath,
    /// Key of an element in the subtree.
    /// `None` for append-only tree ops (CommitmentTreeInsert, MmrTreeAppend,
    /// BulkAppend, DenseTreeInsert) where the tree key is the last segment
    /// of `path` instead.
    pub key: Option<KeyInfo>,
    /// Operation to perform on the key
    pub op: GroveOp,
}

impl QualifiedGroveDbOp {
    /// The key this op removes from the tree at `tree_path` whenever the batch
    /// holding it applies: its key if it is at that path and
    /// [`GroveOp::always_removes_its_key`], `None` otherwise.
    pub(crate) fn key_always_removed_at(&self, tree_path: &[Vec<u8>]) -> Option<&[u8]> {
        if self.op.always_removes_its_key() && self.path.eq_path_vec(tree_path) {
            self.key.as_ref().map(KeyInfo::as_slice)
        } else {
            None
        }
    }
}

impl fmt::Debug for QualifiedGroveDbOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut path_out = Vec::new();
        let path_drawer = Drawer::new(&mut path_out);
        self.path.visualize(path_drawer).unwrap();
        let key_display = if let Some(ref key) = self.key {
            let mut key_out = Vec::new();
            let key_drawer = Drawer::new(&mut key_out);
            key.visualize(key_drawer).unwrap();
            String::from_utf8_lossy(&key_out).into_owned()
        } else {
            "(keyless)".to_string()
        };

        let op_dbg = match &self.op {
            GroveOp::InsertOrReplace { element } => format!("Insert Or Replace {:?}", element),
            GroveOp::InsertOrReplaceDontCheckForBackwardsReferences { element } => {
                format!(
                    "Insert Or Replace (dont check for backwards references) {:?}",
                    element
                )
            }
            GroveOp::InsertWithKnownToNotAlreadyExist { element } => {
                format!("Insert With Known To Not Already Exist {:?}", element)
            }
            GroveOp::InsertIfNotExists {
                element,
                error_if_exists,
            } => {
                if *error_if_exists {
                    format!("Insert If Not Exists (error on existing) {:?}", element)
                } else {
                    format!("Insert If Not Exists (skip on existing) {:?}", element)
                }
            }
            GroveOp::Replace { element } => format!("Replace {:?}", element),
            GroveOp::ReplaceDontCheckForBackwardsReferences { element } => format!(
                "Replace (dont check for backwards references) {:?}",
                element
            ),
            GroveOp::Patch { element, .. } => format!("Patch {:?}", element),
            GroveOp::PatchDontCheckForBackwardsReferences { element, .. } => {
                format!("Patch (dont check for backwards references) {:?}", element)
            }
            GroveOp::RefreshReference {
                reference_path_type,
                max_reference_hop,
                mode,
                non_counted,
                ..
            } => {
                let (label, mode_render) = match mode {
                    RefreshReferenceMode::PlainReferenceTrusted => {
                        ("Refresh Reference", "PlainReferenceTrusted".to_string())
                    }
                    RefreshReferenceMode::PlainReferenceUntrusted => {
                        ("Refresh Reference", "PlainReferenceUntrusted".to_string())
                    }
                    RefreshReferenceMode::SumItemReferenceTrusted(sum) => (
                        "Refresh Reference With Sum Item",
                        format!("SumItemReferenceTrusted({sum})"),
                    ),
                    RefreshReferenceMode::SumItemReferenceUntrustedValueUpdate(sum) => (
                        "Refresh Reference With Sum Item",
                        format!("SumItemReferenceUntrustedValueUpdate({sum})"),
                    ),
                    RefreshReferenceMode::SumItemReferenceUntrustedNoValueUpdate => (
                        "Refresh Reference With Sum Item",
                        "SumItemReferenceUntrustedNoValueUpdate".to_string(),
                    ),
                };
                format!(
                    "{label}: path {:?}, max_hop {:?}, mode {}, non_counted {} ",
                    reference_path_type, max_reference_hop, mode_render, non_counted,
                )
            }
            GroveOp::ReplaceBackwardReferenceFamilyMember {
                element,
                node_value_hash,
                ..
            } => format!(
                "Replace Backward-Reference Family Member {:?} (value hash {})",
                element,
                hex::encode(node_value_hash)
            ),
            GroveOp::Delete => "Delete".to_string(),
            GroveOp::DeleteDontCheckForBackwardsReferences => {
                "Delete (dont check for backwards references)".to_string()
            }
            GroveOp::DeleteTree(tree_type, check) => {
                format!("Delete Tree {} ({:?})", tree_type, check)
            }
            GroveOp::DeleteTreeDontCheckForBackwardsReferences(tree_type, check) => {
                format!(
                    "Delete Tree (dont check for backwards references) {} ({:?})",
                    tree_type, check
                )
            }
            GroveOp::ReplaceTreeRootKey { .. } => "Replace Tree Hash and Root Key".to_string(),
            GroveOp::InsertTreeWithRootHash { .. } => "Insert Tree Hash and Root Key".to_string(),
            GroveOp::ReplaceNonMerkTreeRoot { meta, .. } => {
                format!("Replace Non-Merk Tree Root ({:?})", meta)
            }
            GroveOp::InsertNonMerkTree { meta, .. } => {
                format!("Insert Non-Merk Tree ({:?})", meta)
            }
            GroveOp::CommitmentTreeInsert { cmx, rho, .. } => {
                format!(
                    "Commitment Tree Insert (cmx={}, rho={})",
                    hex::encode(&cmx[..4]),
                    hex::encode(&rho[..4])
                )
            }
            GroveOp::MmrTreeAppend { .. } => "MMR Tree Append".to_string(),
            GroveOp::BulkAppend { .. } => "Bulk Append".to_string(),
            GroveOp::DenseTreeInsert { .. } => "Dense Tree Insert".to_string(),
            GroveOp::PrivateDocumentStoreInsert { .. } => {
                "Private Document Store Insert".to_string()
            }
            GroveOp::ReplaceAggregateIndexedTreeRootKeys { .. } => {
                "Replace CountIndexedTree primary+secondary roots".to_string()
            }
            GroveOp::InsertAggregateIndexedTreeRootKeys { .. } => {
                "Insert fresh indexed tree with primary+secondary roots".to_string()
            }
            GroveOp::Move { new_key } => format!("Move to {}", hex::encode(new_key)),
        };

        f.debug_struct("GroveDbOp")
            .field("path", &String::from_utf8_lossy(&path_out))
            .field("key", &key_display)
            .field("op", &op_dbg)
            .finish()
    }
}

impl QualifiedGroveDbOp {
    /// The same op with its `DontCheckForBackwardsReferences` twin: the declaration that the value
    /// it displaces takes no part in backward references. Ops without a twin
    /// are returned as is.
    pub fn dont_check_for_backwards_references(mut self) -> Self {
        self.op = self.op.dont_check_for_backwards_references();
        self
    }

    /// The same op carrying `backwards_references` as its declaration: the
    /// `DontCheckForBackwardsReferences` twin for [`BackwardsReferences::DontCheck`], the checked
    /// op for [`BackwardsReferences::Check`]. Ops without a twin are
    /// returned as is.
    pub fn with_backwards_references(mut self, backwards_references: BackwardsReferences) -> Self {
        self.op = match backwards_references {
            BackwardsReferences::Check => self.op.checked(),
            BackwardsReferences::DontCheck => self.op.dont_check_for_backwards_references(),
        };
        self
    }

    /// An insert op using a known owned path and known key.
    /// The caller asserts the key is new — no existence check is performed.
    /// This is a performance optimization hint.
    pub fn insert_only_known_to_not_already_exist_op(
        path: Vec<Vec<u8>>,
        key: Vec<u8>,
        element: Element,
    ) -> Self {
        let path = KeyInfoPath::from_known_owned_path(path);
        Self {
            path,
            key: Some(KnownKey(key)),
            op: GroveOp::InsertWithKnownToNotAlreadyExist { element },
        }
    }

    #[deprecated(
        note = "use insert_only_known_to_not_already_exist_op or insert_if_not_exists_op instead"
    )]
    /// Deprecated: use `insert_only_known_to_not_already_exist_op` instead.
    pub fn insert_only_op(path: Vec<Vec<u8>>, key: Vec<u8>, element: Element) -> Self {
        Self::insert_only_known_to_not_already_exist_op(path, key, element)
    }

    /// An insert op that checks if the key already exists and rejects
    /// the operation if it does, enforcing uniqueness.
    pub fn insert_if_not_exists_op(path: Vec<Vec<u8>>, key: Vec<u8>, element: Element) -> Self {
        let path = KeyInfoPath::from_known_owned_path(path);
        Self {
            path,
            key: Some(KnownKey(key)),
            op: GroveOp::InsertIfNotExists {
                element,
                error_if_exists: true,
            },
        }
    }

    /// An insert op that checks if the key already exists and silently
    /// skips the insert when it does (no error).
    pub fn insert_if_not_exists_or_skip_op(
        path: Vec<Vec<u8>>,
        key: Vec<u8>,
        element: Element,
    ) -> Self {
        let path = KeyInfoPath::from_known_owned_path(path);
        Self {
            path,
            key: Some(KnownKey(key)),
            op: GroveOp::InsertIfNotExists {
                element,
                error_if_exists: false,
            },
        }
    }

    /// An insert op using a known owned path and known key
    pub fn insert_or_replace_op(path: Vec<Vec<u8>>, key: Vec<u8>, element: Element) -> Self {
        let path = KeyInfoPath::from_known_owned_path(path);
        Self {
            path,
            key: Some(KnownKey(key)),
            op: GroveOp::InsertOrReplace { element },
        }
    }

    /// An insert op
    pub fn insert_estimated_op(path: KeyInfoPath, key: KeyInfo, element: Element) -> Self {
        Self {
            path,
            key: Some(key),
            op: GroveOp::InsertOrReplace { element },
        }
    }

    /// A replace op using a known owned path and known key
    pub fn replace_op(path: Vec<Vec<u8>>, key: Vec<u8>, element: Element) -> Self {
        let path = KeyInfoPath::from_known_owned_path(path);
        Self {
            path,
            key: Some(KnownKey(key)),
            op: GroveOp::Replace { element },
        }
    }

    /// A replace op
    pub fn replace_estimated_op(path: KeyInfoPath, key: KeyInfo, element: Element) -> Self {
        Self {
            path,
            key: Some(key),
            op: GroveOp::Replace { element },
        }
    }

    /// A patch op using a known owned path and known key
    pub fn patch_op(
        path: Vec<Vec<u8>>,
        key: Vec<u8>,
        element: Element,
        change_in_bytes: i32,
    ) -> Self {
        let path = KeyInfoPath::from_known_owned_path(path);
        Self {
            path,
            key: Some(KnownKey(key)),
            op: GroveOp::Patch {
                element,
                change_in_bytes,
            },
        }
    }

    /// A patch op
    pub fn patch_estimated_op(
        path: KeyInfoPath,
        key: KeyInfo,
        element: Element,
        change_in_bytes: i32,
    ) -> Self {
        Self {
            path,
            key: Some(key),
            op: GroveOp::Patch {
                element,
                change_in_bytes,
            },
        }
    }

    /// Construct a [`GroveOp::RefreshReference`] op for a plain
    /// [`Element::Reference`] (no carried sum-item). Thin wrapper
    /// that builds the unified `GroveOp::RefreshReference` with
    /// `mode = PlainReferenceTrusted` or `PlainReferenceUntrusted`
    /// based on `trust_refresh_reference`.
    ///
    /// `non_counted` declares whether the rebuilt element is wrapped
    /// in `Element::NonCounted` (suppresses the count contribution
    /// in a count-bearing parent). Under trusted mode it's written
    /// at face value; under untrusted mode it's cross-checked
    /// against the on-disk wrapper and a mismatch is rejected.
    ///
    /// See the [`RefreshReferenceMode`] doc for the trust-mode
    /// contract.
    ///
    /// For sum-item-carrying references, use
    /// [`Self::refresh_reference_with_sum_item_op`] (override the
    /// sum) or [`Self::refresh_reference_with_sum_item_keep_sum_op`]
    /// (preserve the on-disk sum).
    pub fn refresh_reference_op(
        path: Vec<Vec<u8>>,
        key: Vec<u8>,
        reference_path_type: ReferencePathType,
        max_reference_hop: MaxReferenceHop,
        flags: Option<ElementFlags>,
        non_counted: bool,
        trust_refresh_reference: bool,
    ) -> Self {
        let mode = if trust_refresh_reference {
            RefreshReferenceMode::PlainReferenceTrusted
        } else {
            RefreshReferenceMode::PlainReferenceUntrusted
        };
        let path = KeyInfoPath::from_known_owned_path(path);
        Self {
            path,
            key: Some(KnownKey(key)),
            op: GroveOp::RefreshReference {
                reference_path_type,
                max_reference_hop,
                mode,
                flags,
                non_counted,
            },
        }
    }

    /// Construct a [`GroveOp::RefreshReference`] op for an
    /// [`Element::ReferenceWithSumItem`] that **overrides** the
    /// carried sum with the given `sum_value`. Thin wrapper that
    /// builds the unified `GroveOp::RefreshReference` with `mode =
    /// SumItemReferenceTrusted(sum_value)` or
    /// `SumItemReferenceUntrustedValueUpdate(sum_value)` based on
    /// `trust_refresh_reference`.
    ///
    /// See the [`RefreshReferenceMode`] doc for the trust-mode
    /// contract.
    ///
    /// To refresh a `ReferenceWithSumItem`'s `value_hash` *without*
    /// changing its carried sum, use
    /// [`Self::refresh_reference_with_sum_item_keep_sum_op`].
    pub fn refresh_reference_with_sum_item_op(
        path: Vec<Vec<u8>>,
        key: Vec<u8>,
        reference_path_type: ReferencePathType,
        max_reference_hop: MaxReferenceHop,
        sum_value: SumValue,
        flags: Option<ElementFlags>,
        non_counted: bool,
        trust_refresh_reference: bool,
    ) -> Self {
        let mode = if trust_refresh_reference {
            RefreshReferenceMode::SumItemReferenceTrusted(sum_value)
        } else {
            RefreshReferenceMode::SumItemReferenceUntrustedValueUpdate(sum_value)
        };
        let path = KeyInfoPath::from_known_owned_path(path);
        Self {
            path,
            key: Some(KnownKey(key)),
            op: GroveOp::RefreshReference {
                reference_path_type,
                max_reference_hop,
                mode,
                flags,
                non_counted,
            },
        }
    }

    /// Construct a [`GroveOp::RefreshReference`] op for an
    /// [`Element::ReferenceWithSumItem`] that **preserves** the
    /// on-disk carried sum (no value update). Thin wrapper that
    /// builds the unified `GroveOp::RefreshReference` with `mode =
    /// SumItemReferenceUntrustedNoValueUpdate`.
    ///
    /// This op is **always untrusted** — under trusted mode the
    /// apply path would have no sum to write without reading disk,
    /// so the type system makes that combination unrepresentable
    /// (there is no `SumItemReferenceTrustedNoValueUpdate` variant).
    /// The on-disk element must be a `ReferenceWithSumItem`
    /// (verified at apply); a plain `Reference` or any other variant
    /// is rejected.
    ///
    /// Use this for the "I want to refresh my value_hash, leaving
    /// the carried sum alone" case — caller doesn't need to know the
    /// current sum.
    pub fn refresh_reference_with_sum_item_keep_sum_op(
        path: Vec<Vec<u8>>,
        key: Vec<u8>,
        reference_path_type: ReferencePathType,
        max_reference_hop: MaxReferenceHop,
        flags: Option<ElementFlags>,
        non_counted: bool,
    ) -> Self {
        let path = KeyInfoPath::from_known_owned_path(path);
        Self {
            path,
            key: Some(KnownKey(key)),
            op: GroveOp::RefreshReference {
                reference_path_type,
                max_reference_hop,
                mode: RefreshReferenceMode::SumItemReferenceUntrustedNoValueUpdate,
                flags,
                non_counted,
            },
        }
    }

    /// A move op: the element at `path` / `key` moves to `path` / `new_key`,
    /// a rename within its parent (issue #1014). Batches accept it from the
    /// grove version that enables `apply_batch.move_element` (`GROVE_V4`).
    ///
    /// - **Element**: written at `new_key` with the same bytes (flags
    ///   included) and the same node value hash (a reference's can be
    ///   recomputed, see below), and removed from `key`. The parent Merk
    ///   changes like a delete plus an insert; aggregates propagate up as
    ///   usual.
    /// - **Subtrees**: for a tree, every record it stores — its Merk's nodes,
    ///   a non-Merk tree's data, an indexed tree's secondary Merks, and the
    ///   same for every nested subtree — is copied byte for byte to the
    ///   storage prefixes of the new path, and the old prefixes are cleared.
    ///   Root hashes, aggregates and Merk shapes below the moved key do not
    ///   change. Below it, each Merk record's type byte is read, to find
    ///   nested trees and refuse backward-reference participants; only a
    ///   nested tree, or a reference directly under the moved element, is
    ///   decoded, and nothing is re-hashed.
    /// - **References** are copied as stored and resolve from where they now
    ///   are. A moved reference must still resolve from `new_key`, through
    ///   no key the batch moves and without a cycle. When its path reaches
    ///   something the batch writes, it commits, like a reference the batch
    ///   writes, to the value it reaches there after the batch, so a target
    ///   the same batch replaces is reflected in its value hash; otherwise
    ///   it keeps the hash it was stored with. Its target is checked where
    ///   it lies: one under a tree the same batch deletes or replaces is not
    ///   refused, keeps its stored hash and dangles afterwards, as a
    ///   reference to it the batch writes would. One inside the moved
    ///   subtree whose path stays inside it (any relative reference that
    ///   does not climb above the moved element) still reaches the element
    ///   it did. One whose path names `key` — an absolute path into the
    ///   subtree, or an upstream reference that climbs above the moved
    ///   element and comes back through `key` — keeps the value hash it was
    ///   stored with but now reaches whatever is at `key` after the batch:
    ///   nothing after a plain move, like a reference to a
    ///   deleted element, or the element another move brings there in a swap
    ///   or a chain. That element can be the reference itself, or one leading
    ///   back to it: reads of the reference, proofs through it,
    ///   `verify_grovedb` with `verify_references` and state-sync
    ///   finalization then fail with `CyclicReference`, as they fail for a
    ///   dangling one. References from
    ///   outside into the subtree behave the same way. GroveDB does not
    ///   follow them; keeping them valid is the caller's job, as for a
    ///   delete.
    /// - **Refused**: a missing source; `new_key` equal to `key`; a target
    ///   that exists and that the batch does not move away; an element or
    ///   subtree holding a backward-reference participant; a moved reference
    ///   that resolves through its own key (cousin and removed-cousin
    ///   references) or no longer resolves from `new_key` (it would reach a
    ///   key the batch moves, close a cycle, or find no target before the
    ///   batch or at a key the batch deletes); a reference stored
    ///   directly under the moved element whose path ends with its parent's
    ///   key (`UpstreamRootHeightWithParentPathAdditionReference`), which the
    ///   move would retarget; a move inside an indexed tree, whose secondary
    ///   rows are keyed by the primary key; a move of an element with flags
    ///   to a key of another length, since its flags may count its stored
    ///   bytes and a move does not rewrite them.
    /// - **In a batch**: a target occupied before the batch is accepted only
    ///   when the same batch moves its element away, so a swap (A to B and B
    ///   to A) or a chain works in one batch. No other op may touch the
    ///   target key or anything under the source or the target, nor delete
    ///   an ancestor of the moved element, and no reference the batch
    ///   resolves may lead to or under a moved key or a target. Partial
    ///   batches and estimated costs refuse moves.
    /// - **Costs**: a move is billed as storage that stays where it is. The
    ///   element's node counts as replaced at the size it had under `key`,
    ///   plus added bytes when `new_key` is longer, or removed bytes when it
    ///   is shorter (only an element without flags changes key length). Each
    ///   record copied below it counts as replaced at its stored size, and
    ///   clearing the old prefixes bills nothing. A moved reference also pays
    ///   for resolving its path, and for re-hashing its value when it is
    ///   recommitted. The flags-update
    ///   callback is not called for anything the move carries (ancestors
    ///   updated by propagation go through it as in any batch). Reads and
    ///   writes are charged as seeks and loaded bytes; the records stream
    ///   into the storage batch, which is the only thing that grows with the
    ///   subtree's size (the copy holds one scan per level of its depth).
    pub fn move_op(path: Vec<Vec<u8>>, key: Vec<u8>, new_key: Vec<u8>) -> Self {
        let path = KeyInfoPath::from_known_owned_path(path);
        Self {
            path,
            key: Some(KnownKey(key)),
            op: GroveOp::Move { new_key },
        }
    }

    /// A delete op using a known owned path and known key
    pub fn delete_op(path: Vec<Vec<u8>>, key: Vec<u8>) -> Self {
        let path = KeyInfoPath::from_known_owned_path(path);
        Self {
            path,
            key: Some(KnownKey(key)),
            op: GroveOp::Delete,
        }
    }

    /// A delete tree op using a known owned path and known key
    pub fn delete_tree_op(
        path: Vec<Vec<u8>>,
        key: Vec<u8>,
        tree_type: TreeType,
        subelements_deletion_behavior: SubelementsDeletionBehavior,
    ) -> Self {
        let path = KeyInfoPath::from_known_owned_path(path);
        Self {
            path,
            key: Some(KnownKey(key)),
            op: GroveOp::DeleteTree(tree_type, subelements_deletion_behavior),
        }
    }

    /// A delete op
    pub fn delete_estimated_op(path: KeyInfoPath, key: KeyInfo) -> Self {
        Self {
            path,
            key: Some(key),
            op: GroveOp::Delete,
        }
    }

    /// A delete tree op
    pub fn delete_estimated_tree_op(
        path: KeyInfoPath,
        key: KeyInfo,
        tree_type: TreeType,
        subelements_deletion_behavior: SubelementsDeletionBehavior,
    ) -> Self {
        Self {
            path,
            key: Some(key),
            op: GroveOp::DeleteTree(tree_type, subelements_deletion_behavior),
        }
    }

    /// A commitment tree insert op. `path` includes the tree key as its last
    /// segment (e.g. `vec![b"pool".to_vec()]` for a tree at key `b"pool"` in
    /// the root subtree).
    pub fn commitment_tree_insert_op(
        path: Vec<Vec<u8>>,
        cmx: [u8; 32],
        rho: [u8; 32],
        cv_net: [u8; 32],
        payload: Vec<u8>,
    ) -> Self {
        let path = KeyInfoPath::from_known_owned_path(path);
        Self {
            path,
            key: None,
            op: GroveOp::CommitmentTreeInsert {
                cmx,
                rho,
                cv_net,
                payload,
            },
        }
    }

    /// A typed commitment tree insert op. Serializes the ciphertext and
    /// delegates to
    /// [`commitment_tree_insert_op`](Self::commitment_tree_insert_op).
    pub fn commitment_tree_insert_op_typed<M: grovedb_commitment_tree::MemoSize>(
        path: Vec<Vec<u8>>,
        cmx: [u8; 32],
        rho: [u8; 32],
        cv_net: [u8; 32],
        ciphertext: &grovedb_commitment_tree::TransmittedNoteCiphertext<M>,
    ) -> Self {
        let payload = grovedb_commitment_tree::serialize_ciphertext(ciphertext);
        Self::commitment_tree_insert_op(path, cmx, rho, cv_net, payload)
    }

    /// An MMR tree append op. `path` includes the tree key as its last segment.
    pub fn mmr_tree_append_op(path: Vec<Vec<u8>>, value: Vec<u8>) -> Self {
        let path = KeyInfoPath::from_known_owned_path(path);
        Self {
            path,
            key: None,
            op: GroveOp::MmrTreeAppend { value },
        }
    }

    /// A bulk append op. `path` includes the tree key as its last segment.
    pub fn bulk_append_op(path: Vec<Vec<u8>>, value: Vec<u8>) -> Self {
        let path = KeyInfoPath::from_known_owned_path(path);
        Self {
            path,
            key: None,
            op: GroveOp::BulkAppend { value },
        }
    }

    /// A dense tree insert op. `path` includes the tree key as its last
    /// segment.
    pub fn dense_tree_insert_op(path: Vec<Vec<u8>>, value: Vec<u8>) -> Self {
        let path = KeyInfoPath::from_known_owned_path(path);
        Self {
            path,
            key: None,
            op: GroveOp::DenseTreeInsert { value },
        }
    }

    /// A private document store insert op. `path` includes the store key as
    /// its last segment. The entry must be exactly the store's committed
    /// `entry_size` bytes; the batch preprocessor rejects any other length.
    pub fn private_document_store_insert_op(path: Vec<Vec<u8>>, entry: Vec<u8>) -> Self {
        let path = KeyInfoPath::from_known_owned_path(path);
        Self {
            path,
            key: None,
            op: GroveOp::PrivateDocumentStoreInsert { entry },
        }
    }

    /// Verify consistency of operations, by the rules `grove_version` selects
    /// through `grovedb_versions.apply_batch.keyless_append_repeats`: `0`
    /// (V1..V4) counts every operation for repeats, `1` (V5) counts keyed
    /// operations only (see [`Self::repeated_keyed_ops_v1`]). Every other check
    /// is the same on every version. A slot value it does not know is an
    /// error.
    pub fn verify_consistency_of_operations(
        ops: &[QualifiedGroveDbOp],
        grove_version: &GroveVersion,
    ) -> Result<GroveDbOpConsistencyResults, Error> {
        let repeated_ops = match grove_version
            .grovedb_versions
            .apply_batch
            .keyless_append_repeats
        {
            0 => Self::repeated_ops_v0(ops),
            1 => Self::repeated_keyed_ops_v1(ops),
            version => {
                return Err(GroveVersionError::UnknownVersionMismatch {
                    method: "verify_consistency_of_operations".to_string(),
                    known_versions: vec![0, 1],
                    received: version,
                }
                .into())
            }
        };
        Ok(Self::consistency_results_with_repeats(ops, repeated_ops))
    }

    /// The operations a batch carries more than once, with their counts,
    /// counting every operation (V1..V4): a keyless append repeated is
    /// refused like any other repeated operation. Frozen.
    fn repeated_ops_v0(ops: &[QualifiedGroveDbOp]) -> Vec<(QualifiedGroveDbOp, u16)> {
        let mut op_counts: HashMap<&QualifiedGroveDbOp, u16> = HashMap::new();
        for op in ops.iter() {
            *op_counts.entry(op).or_insert(0) += 1;
        }
        op_counts
            .into_iter()
            .filter(|(_, count)| *count > 1)
            .map(|(op, count)| (op.clone(), count))
            .collect()
    }

    /// The keyed operations a batch carries more than once, with their counts
    /// (V5). Keyless operations (the append family: `CommitmentTreeInsert`,
    /// `MmrTreeAppend`, `BulkAppend`, `DenseTreeInsert`,
    /// `PrivateDocumentStoreInsert`) are left out: each appends at its tree's
    /// next position, so two identical ones are two appends, as the same
    /// appends applied one by one are, and the batch preprocessing keeps every
    /// one of them in order (issue #1031).
    fn repeated_keyed_ops_v1(ops: &[QualifiedGroveDbOp]) -> Vec<(QualifiedGroveDbOp, u16)> {
        let mut op_counts: HashMap<&QualifiedGroveDbOp, u16> = HashMap::new();
        for op in ops.iter().filter(|op| op.key.is_some()) {
            *op_counts.entry(op).or_insert(0) += 1;
        }
        op_counts
            .into_iter()
            .filter(|(_, count)| *count > 1)
            .map(|(op, count)| (op.clone(), count))
            .collect()
    }

    /// The consistency checks every version makes, with `repeated_ops`, the
    /// repeats the caller's version counted.
    fn consistency_results_with_repeats(
        ops: &[QualifiedGroveDbOp],
        repeated_ops: Vec<(QualifiedGroveDbOp, u16)>,
    ) -> GroveDbOpConsistencyResults {
        // Reject internal-only ops that should never appear in user-submitted
        // batches. These are produced by preprocessing or propagation only.
        let internal_only_ops: Vec<(QualifiedGroveDbOp, u16)> = ops
            .iter()
            .filter(|op| {
                matches!(
                    op.op,
                    GroveOp::ReplaceTreeRootKey { .. }
                        | GroveOp::ReplaceNonMerkTreeRoot { .. }
                        | GroveOp::InsertTreeWithRootHash { .. }
                        | GroveOp::InsertNonMerkTree { .. }
                )
            })
            .map(|op| (op.clone(), 1))
            .collect();

        // Operations should not have any duplicates; the caller's version
        // counted them.
        let mut internal_and_repeated_ops = internal_only_ops;
        internal_and_repeated_ops.extend(repeated_ops);
        let repeated_ops = internal_and_repeated_ops;

        // No double insert or delete of same key in same path — O(n) via HashMap.
        // Keyless ops (append-only tree ops) can't conflict — skip them.
        let mut same_path_key_ops = vec![];
        {
            let mut path_key_ops: HashMap<(&KeyInfoPath, &KeyInfo), Vec<&GroveOp>> = HashMap::new();
            for op in ops.iter() {
                if let Some(ref key) = op.key {
                    path_key_ops
                        .entry((&op.path, key))
                        .or_default()
                        .push(&op.op);
                }
            }
            for ((path, key), op_list) in path_key_ops {
                if op_list.len() > 1 {
                    same_path_key_ops.push((
                        path.clone(),
                        Some(key.clone()),
                        op_list.into_iter().cloned().collect(),
                    ));
                }
            }
        }

        let mut append_keyed_conflicts = vec![];
        {
            // Detect conflicts between keyless append ops and keyed ops
            // targeting the same tree element. Keyless ops encode the tree as
            // the last path segment; keyed ops use (parent_path, key).
            // Collect (parent_path, tree_key) for every keyless op.
            let mut keyless_tree_ids: HashMap<(Vec<Vec<u8>>, Vec<u8>), usize> = HashMap::new();
            for (i, op) in ops.iter().enumerate() {
                if op.key.is_none() {
                    let full = op.path.to_path();
                    if let Some((tree_key, parent)) = full.split_last() {
                        keyless_tree_ids
                            .entry((parent.to_vec(), tree_key.clone()))
                            .or_insert(i);
                    }
                }
            }
            // Check all keyed ops for conflicts.
            for op in ops.iter() {
                if let Some(ref key_info) = op.key {
                    let parent = op.path.to_path();
                    let key = key_info.get_key_clone();
                    if let Some(&idx) = keyless_tree_ids.get(&(parent, key)) {
                        append_keyed_conflicts.push((ops[idx].clone(), op.clone()));
                    }
                }
            }
        }

        // No inserts under a deleted path
        // Build a map of deleted_qualified_path -> indices of delete ops
        let mut deleted_path_to_op_indices: HashMap<KeyInfoPath, Vec<usize>> = HashMap::new();
        for (idx, op) in ops.iter().enumerate() {
            if matches!(
                op.op,
                GroveOp::Delete
                    | GroveOp::DeleteDontCheckForBackwardsReferences
                    | GroveOp::DeleteTree(..)
                    | GroveOp::DeleteTreeDontCheckForBackwardsReferences(..)
            ) {
                let Some(ref key) = op.key else {
                    continue;
                };
                let mut qualified_path = op.path.clone();
                qualified_path.push(key.clone());
                deleted_path_to_op_indices
                    .entry(qualified_path)
                    .or_default()
                    .push(idx);
            }
        }

        // For each insert, check if any prefix of its path is a deleted path
        let mut conflicts: HashMap<KeyInfoPath, Vec<usize>> = HashMap::new();
        for (idx, op) in ops.iter().enumerate() {
            match op.op {
                GroveOp::InsertWithKnownToNotAlreadyExist { .. }
                | GroveOp::InsertIfNotExists { .. }
                | GroveOp::InsertOrReplace { .. }
                | GroveOp::InsertOrReplaceDontCheckForBackwardsReferences { .. }
                | GroveOp::Replace { .. }
                | GroveOp::ReplaceDontCheckForBackwardsReferences { .. }
                | GroveOp::Patch { .. }
                | GroveOp::PatchDontCheckForBackwardsReferences { .. } => {}
                _ => continue,
            }
            for prefix_len in 1..=op.path.len() as usize {
                let prefix = KeyInfoPath(op.path.iterator().take(prefix_len).cloned().collect());
                if deleted_path_to_op_indices.contains_key(&prefix) {
                    conflicts.entry(prefix).or_default().push(idx);
                    break;
                }
            }
        }

        // Build output (clone only conflicting ops)
        let mut insert_ops_below_deleted_ops = Vec::new();
        for (deleted_path, insert_indices) in conflicts {
            let inserts: Vec<QualifiedGroveDbOp> =
                insert_indices.iter().map(|&i| ops[i].clone()).collect();
            for &del_idx in &deleted_path_to_op_indices[&deleted_path] {
                insert_ops_below_deleted_ops.push((ops[del_idx].clone(), inserts.clone()));
            }
        }

        GroveDbOpConsistencyResults {
            repeated_ops,
            same_path_key_ops,
            insert_ops_below_deleted_ops,
            append_keyed_conflicts,
        }
    }
}

/// Results of a consistency check on an operation batch
#[derive(Debug)]
pub struct GroveDbOpConsistencyResults {
    /// Repeated Ops, the second u16 element represents the count
    repeated_ops: Vec<(QualifiedGroveDbOp, u16)>,
    /// The same path key ops
    same_path_key_ops: Vec<(KeyInfoPath, Option<KeyInfo>, Vec<GroveOp>)>,
    /// This shows issues when we delete a tree but insert under the deleted
    /// tree Deleted ops are first, with inserts under them in a tree
    insert_ops_below_deleted_ops: Vec<(QualifiedGroveDbOp, Vec<QualifiedGroveDbOp>)>,
    /// Conflicts between keyless append ops and keyed ops targeting the same
    /// tree element. Tuple is (append_op, keyed_op).
    append_keyed_conflicts: Vec<(QualifiedGroveDbOp, QualifiedGroveDbOp)>,
}

impl GroveDbOpConsistencyResults {
    /// Check if results are empty
    pub fn is_empty(&self) -> bool {
        self.repeated_ops.is_empty()
            && self.same_path_key_ops.is_empty()
            && self.insert_ops_below_deleted_ops.is_empty()
            && self.append_keyed_conflicts.is_empty()
    }
}

/// Cache for Merk trees by their paths.
struct TreeCacheMerkByPath<S, F, F2, P> {
    /// Where the Merks the batch changes stop, and what leaves them there.
    stop_points: P,
    /// The subtrees whose host the levels executed so far removed, or put
    /// another element over. Their marks are taken once the batch is
    /// applied (`cost-model.md`, SP6). Empty on a grove version whose
    /// writes carry to the root.
    removed_hosts: Vec<Vec<Vec<u8>>>,
    backward_references_prepared: bool,
    /// The bytes each backward-references item the batch writes over a
    /// stored value finally stores, as the preprocessor predicted them
    /// (keyed by qualified path). Same-batch plain references to those items
    /// hash these; the apply checks the stored bytes against them.
    landed_backward_references_items: backward_references::LandedItems,
    /// Populated Merk subtrees the observer saw removed or replaced, each
    /// with the declaration of the op that displaced it.
    unprepared_subtree_removals: Vec<(Vec<Vec<u8>>, BackwardsReferences)>,
    merks: HashMap<Vec<Vec<u8>>, Merk<S>>,
    /// Empty Merks reserved while scanning tree insertions, with no path
    /// operations applied yet. A skipped insertion must not carry its
    /// unused placeholder into a continuation as if it were the stored tree.
    unused_new_merks: HashSet<Vec<Vec<u8>>>,
    /// The tree type the first tree insert at each qualified path asked for.
    /// A later insert at that key reuses the Merk already cached there, be it
    /// the one that first insert reserved or one a read opened before it, so
    /// this is what tells a later insert of another tree type apart
    /// (`apply_batch.same_key_tree_type_conflict`).
    requested_tree_types: HashMap<Vec<Vec<u8>>, TreeType>,
    /// Conditional insertions that emitted no Merk write. Their proposed
    /// elements must not seed reference resolution in the next segment.
    skipped_insert_paths: HashSet<Vec<Vec<u8>>>,
    /// Every axis secondary opened for an indexed primary, keyed by the
    /// primary's path, in the element's canonical axis order. A primary's
    /// secondaries are opened once and then reused for the life of the
    /// cache — a partial batch's continuation mirrors into the very Merks
    /// the initial segment already moved rows in (their pending root keys
    /// exist only in memory and in the initial segment's leftover
    /// propagation op), never into a copy reopened from committed state.
    secondary_merks: HashMap<Vec<Vec<u8>>, Vec<(grovedb_element::indexed::IndexAxis, Merk<S>)>>,
    /// Indexed-tree elements this batch INSERTS, keyed by their qualified
    /// path. An indexed primary created in-batch has no stored element for
    /// the secondary opener to read, so its axes come from here. Populated
    /// while the ops are scanned (`remember_indexed_element`), which is
    /// what lets a partial batch's continuation populate an indexed tree
    /// the initial segment created: the creating op is no longer among the
    /// continuation's own ops, and the parent Merk's copy of the element is
    /// only pending.
    pending_indexed_elements: HashMap<Vec<Vec<u8>>, Element>,
    get_merk_fn: F,
    /// Opens EVERY configured axis secondary for an indexed primary, given
    /// the primary's path. Used when ops mutate an indexed primary so the
    /// mirrors stay in sync at apply time. The closure reads the indexed
    /// element from the parent merk to learn the configured axes and each
    /// axis's current root key, then opens one secondary per axis at its
    /// derived prefix. PCIT/PSIT yield one; a PCPSIT indexing count+sum+avg
    /// yields three.
    get_secondary_merks_fn: F2,
    /// Per-indexed-primary captured secondary state after apply, keyed by the
    /// primary's path, as `(axis_tag, root_hash, root_key)` in the element's
    /// canonical axis order. Populated by `execute_ops_on_path` when the
    /// path's merk is an indexed primary; consumed by the bubble-up code so a
    /// `ReplaceAggregateIndexedTreeRootKeys` op can be emitted on the parent
    /// level carrying the primary plus every axis's state — one entry for
    /// PCIT/PSIT, up to three for PCPSIT.
    indexed_secondary_after_apply: HashMap<Vec<Vec<u8>>, Vec<(u8, CryptoHash, Option<Vec<u8>>)>>,
    /// Cidx primary paths whose old storage (primary subtree + secondary
    /// namespace) must be cleaned up at apply_batch's post-apply phase
    /// because an InsertOrReplace / Replace / Patch op replaced the
    /// cidx with either a non-cidx element OR an empty cidx. These are
    /// the SAFE-SUBSET overwrites — cidx → non-empty cidx is rejected
    /// at validation time because the storage-pointer semantics are
    /// ambiguous. See the cidx-overwrite handling in
    /// `execute_ops_on_path`.
    cidx_overwrite_cleanup_paths: Vec<Vec<Vec<u8>>>,
    /// Qualified path → ACTUAL stored tree type of every `DeleteTree` target
    /// this apply deleted, captured (V4+ only) from the old element bytes the
    /// merk delete surfaces through the old-value observer. Consumed by
    /// `apply_batch`'s post-apply phase to select cleanup namespaces from
    /// what was really stored rather than what the op declared.
    deleted_tree_actual_types: Vec<(Vec<Vec<u8>>, TreeType, SubelementsDeletionBehavior)>,
    /// Total secondary-mirror re-key churn bytes accumulated across every
    /// indexed primary this apply mirrored. Consumed by `apply_batch`'s
    /// commit-time cost assembly, which rebills this many bytes out of the
    /// added and unattributed-removal lanes into `replaced_bytes` — a row
    /// move is physically a delete plus an insert but logically an update.
    indexed_mirror_rekey_churn_bytes: u32,
    /// Trees moved by the levels executed so far, for the post-apply
    /// storage copy.
    moved_subtrees: Vec<move_element::MovedSubtree>,
    /// The qualified path of every moved key and every move target in the
    /// batch; references the batch resolves may not lead to or under them.
    moved_positions: move_element::MovedPositions,
    /// Pending `InsertIfNotExists` positions reference resolution found
    /// already holding an element: the insert writes nothing there, so a
    /// moved reference through one does not reach a write.
    kept_by_conditional_insert: HashSet<Vec<Vec<u8>>>,
    /// The qualified paths of the targets this pass has already written. A
    /// same-batch reference to one of them commits to the bytes it now
    /// stores instead of predicting them (from
    /// `apply_batch.same_batch_reference_target_prediction` version 1).
    written_qualified_paths: HashSet<Vec<Vec<u8>>>,
    /// The bytes predicted for a pending item write that a same-batch
    /// reference points at, by the target's qualified path, so references
    /// sharing a target predict it once (from
    /// `apply_batch.same_batch_reference_target_prediction` version 1).
    predicted_reference_targets: HashMap<Vec<Vec<u8>>, Vec<u8>>,
}

/// Whether a same-batch reference to the target `op` writes predicts that
/// target: a flagged `Item`, `SumItem` or `ItemWithSumItem` (through any
/// wrapper) written by an insert-or-replace, a replace or a patch. Such a
/// reference reads whether the pass has already written the target, so only
/// these targets are recorded in `written_qualified_paths`; the reference arm
/// of `follow_reference_get_value_hash` predicts exactly the targets this
/// accepts.
fn writes_a_predicted_reference_target(op: &GroveOp) -> bool {
    match op {
        GroveOp::InsertOrReplace { element }
        | GroveOp::InsertOrReplaceDontCheckForBackwardsReferences { element }
        | GroveOp::Replace { element }
        | GroveOp::ReplaceDontCheckForBackwardsReferences { element }
        | GroveOp::Patch { element, .. }
        | GroveOp::PatchDontCheckForBackwardsReferences { element, .. } => {
            matches!(
                element.underlying(),
                Element::Item(..) | Element::SumItem(..) | Element::ItemWithSumItem(..)
            ) && element.get_flags().is_some()
        }
        _ => false,
    }
}

impl<S, F, F2, P> fmt::Debug for TreeCacheMerkByPath<S, F, F2, P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TreeCacheMerkByPath").finish()
    }
}

/// V4 cleanup data collected while the batch body applied, handed from
/// `apply_batch_structure` back to the outer `apply_batch*` functions, which
/// run the corresponding post-apply storage cleanup passes. Both vecs are
/// empty on V1..V3.
#[derive(Default)]
struct BatchApplyCaptures {
    unprepared_subtree_removals: Vec<(Vec<Vec<u8>>, BackwardsReferences)>,
    /// Cidx primary paths displaced by a safe-subset overwrite; their old
    /// primary subtree storage + per-axis secondary namespaces get cleared.
    cidx_overwrite_cleanup_paths: Vec<Vec<Vec<u8>>>,
    /// `(qualified_path, ACTUAL stored tree type, deletion behavior)` of
    /// every `DeleteTree` target that was really deleted; cleanup namespaces
    /// are selected from the actual type, not the declared one, and the
    /// behavior is the one of the op that performed the deletion, so a
    /// later op at the same path (another partial-batch segment) cannot
    /// change how this deletion is cleaned up.
    deleted_tree_actual_types: Vec<(Vec<Vec<u8>>, TreeType, SubelementsDeletionBehavior)>,
    /// Total secondary-mirror re-key churn bytes; rebilled as
    /// `replaced_bytes` at commit-time cost assembly.
    indexed_mirror_rekey_churn_bytes: u32,
    /// Trees the batch moved; their storage is copied to the new prefixes
    /// after the apply.
    moved_subtrees: Vec<move_element::MovedSubtree>,
    /// The subtrees whose host the batch removed or put another element
    /// over; the marks at and under each are taken once the batch is
    /// applied (`cost-model.md`, SP6). Empty on grove versions 1 to 5.
    removed_hosts: Vec<Vec<Vec<u8>>>,
}

/// What the caches hand back for the caller's passes after the apply.
fn captures_of<C: TreeCache<G, SR>, G, SR>(merk_tree_cache: &mut C) -> BatchApplyCaptures {
    BatchApplyCaptures {
        unprepared_subtree_removals: merk_tree_cache.take_unprepared_subtree_removals(),
        cidx_overwrite_cleanup_paths: merk_tree_cache.take_cidx_overwrite_cleanup_paths(),
        deleted_tree_actual_types: merk_tree_cache.take_deleted_tree_actual_types(),
        indexed_mirror_rekey_churn_bytes: merk_tree_cache.take_indexed_mirror_rekey_churn_bytes(),
        moved_subtrees: merk_tree_cache.take_moved_subtrees(),
        removed_hosts: merk_tree_cache.take_removed_hosts(),
    }
}

/// Whether the batch has an operation at the element that hosts the Merk at
/// `path`, or at one that hosts a Merk above it: a tree the batch puts,
/// which takes the root of what the batch put in it, or one it removes,
/// which is held to be empty. The batch carries the Merk towards that
/// element itself, level by level, and the walk meets the operation there
/// as on the grove versions before.
///
/// `ops_by_qualified_paths` has the operations of the batch, each by the
/// path of the element it is at, which is the path of the subtree that
/// element hosts. Those of the first segment of a partial batch are among
/// them in its second: a tree the first segment put is in no state but the
/// batch's own until the batch is applied.
fn has_an_op_at_a_host_above(
    ops_by_qualified_paths: &BTreeMap<Vec<Vec<u8>>, GroveOp>,
    path: &KeyInfoPath,
) -> bool {
    let path = path.to_path();
    (1..=path.len()).any(|len| ops_by_qualified_paths.contains_key(&path[..len]))
}

/// Whether `op` carries a subtree into the element that hosts it and leaves
/// that element in its place: the tree it names is the one that was there.
fn carries_into_its_host(op: &GroveOp) -> bool {
    matches!(
        op,
        GroveOp::ReplaceTreeRootKey { .. }
            | GroveOp::ReplaceNonMerkTreeRoot { .. }
            | GroveOp::ReplaceAggregateIndexedTreeRootKeys { .. }
    )
}

/// Rebill secondary-mirror re-key churn as the update it logically is.
///
/// A mirrored row MOVE is physically a delete at the old sort key plus an
/// insert at the new one, so the raw commit accounting reports the old
/// row's bytes as removed and the new row's as added — perpetual-storage
/// price for churn that does not grow the store, with the removal
/// unattributable (mirror rows carry no flags, so it lands in the
/// unattributed lane: `BasicStorageRemoval`, or the
/// `(Identifier::default(), UNKNOWN_EPOCH)` bucket once merged into a
/// sectioned removal). This moves `churn_bytes` out of both lanes into
/// `replaced_bytes`.
///
/// `churn_bytes` is a per-pair min of element-level charged sizes (see
/// `build_axis_mirror_batch`), a conservative lower bound on both lanes'
/// real contributions — and the caps below make the subtraction safe even
/// if that ever ceased to hold: nothing is rebilled that the lanes cannot
/// cover, and flagged (refundable) removal buckets are never touched.
pub(crate) fn reclassify_indexed_mirror_rekey_churn(
    storage_cost: &mut StorageCost,
    churn_bytes: u32,
) {
    use grovedb_costs::storage_cost::removal::{Identifier, StorageRemovedBytes::*, UNKNOWN_EPOCH};
    if churn_bytes == 0 {
        return;
    }
    let unattributed_removal = match &storage_cost.removed_bytes {
        NoStorageRemoval => 0,
        BasicStorageRemoval(bytes) => *bytes,
        SectionedStorageRemoval(by_identifier) => by_identifier
            .get(&Identifier::default())
            .and_then(|by_epoch| by_epoch.get(UNKNOWN_EPOCH))
            .copied()
            .unwrap_or(0),
    };
    let net = churn_bytes
        .min(storage_cost.added_bytes)
        .min(unattributed_removal);
    if net == 0 {
        return;
    }
    storage_cost.added_bytes -= net;
    storage_cost.replaced_bytes += net;
    match &mut storage_cost.removed_bytes {
        NoStorageRemoval => unreachable!("net is capped by the unattributed removal"),
        BasicStorageRemoval(bytes) => {
            *bytes -= net;
            if *bytes == 0 {
                storage_cost.removed_bytes = NoStorageRemoval;
            }
        }
        SectionedStorageRemoval(by_identifier) => {
            let identifier = Identifier::default();
            if let Some(by_epoch) = by_identifier.get_mut(&identifier) {
                let remaining = by_epoch.get(UNKNOWN_EPOCH).copied().unwrap_or(0) - net;
                if remaining == 0 {
                    by_epoch.remove(UNKNOWN_EPOCH);
                } else {
                    by_epoch.insert(UNKNOWN_EPOCH, remaining);
                }
                if by_epoch.is_empty() {
                    by_identifier.remove(&identifier);
                }
            }
            if by_identifier.is_empty() {
                storage_cost.removed_bytes = NoStorageRemoval;
            }
        }
    }
}

/// Result of the pre-apply `DeleteTree` scan shared by
/// `apply_batch_with_element_flags_update` and
/// `apply_partial_batch_with_element_flags_update`.
#[derive(Default)]
struct DeleteTreePreScan {
    /// Deleted non-merk-tree paths whose data namespace gets cleared
    /// post-apply. Filled pre-apply from DECLARED types on V1..V3 only; on
    /// V4+ it starts empty and `classify_captured_delete_trees` fills it
    /// from the captured ACTUAL types.
    non_merk_delete_paths: Vec<Vec<Vec<u8>>>,
    /// Deleted merk-tree paths for the recursive `find_subtrees` clear.
    /// Same V1..V3 / V4+ split as above.
    merk_delete_paths: Vec<Vec<Vec<u8>>>,
    /// Deleted indexed-primary paths for the per-axis secondary sweep.
    /// Same V1..V3 / V4+ split as above.
    cidx_primary_delete_paths: Vec<Vec<Vec<u8>>>,
    /// Paths whose `Skip`-behavior `DeleteTree` found a non-empty tree;
    /// their ops are filtered out of the batch before `apply_body`.
    skipped_delete_paths: HashSet<Vec<Vec<u8>>>,
}

/// V4+ post-apply classification: fold the `(qualified_path, ACTUAL stored
/// tree type, deletion behavior)` triples captured by the merk old-value
/// observer into the cleanup lists. Each capture carries the behavior of the
/// op that performed the deletion, so two partial-batch segments deleting
/// the same path each get the cleanup they asked for. On V1..V3 the
/// captures are empty and this is a no-op — the lists were already built
/// pre-apply from the declared types, exactly as released.
fn classify_captured_delete_trees(
    captures: Vec<(Vec<Vec<u8>>, TreeType, SubelementsDeletionBehavior)>,
    non_merk_delete_paths: &mut Vec<Vec<Vec<u8>>>,
    merk_delete_paths: &mut Vec<Vec<Vec<u8>>>,
    cidx_primary_delete_paths: &mut Vec<Vec<Vec<u8>>>,
    flat_drop_records: &mut Vec<(Vec<Vec<u8>>, TreeType)>,
) {
    for (qualified_path, actual_tree_type, behavior) in captures {
        match behavior {
            SubelementsDeletionBehavior::DontCheckWithNoCleanup => {
                // No primary storage cleanup — but an indexed primary still
                // needs its secondary namespaces cleared, because they live
                // outside the primary's prefix and are invisible to
                // find_subtrees. is_indexed_primary() (not
                // is_count_indexed_primary): PSIT and PCPSIT must also queue
                // for the all-axis sweep, which clears all three axis tags
                // unconditionally and so is correct for every variant.
                if actual_tree_type.is_indexed_primary() {
                    cidx_primary_delete_paths.push(qualified_path);
                }
            }
            SubelementsDeletionBehavior::DeleteChildren
            | SubelementsDeletionBehavior::Error
            | SubelementsDeletionBehavior::Skip => {
                if actual_tree_type.uses_non_merk_data_storage() {
                    non_merk_delete_paths.push(qualified_path);
                } else {
                    // is_indexed_primary(): PSIT/PCPSIT primaries also need
                    // their path queued for the all-axis secondary sweep.
                    if actual_tree_type.is_indexed_primary() {
                        cidx_primary_delete_paths.push(qualified_path.clone());
                    }
                    merk_delete_paths.push(qualified_path);
                }
            }
            SubelementsDeletionBehavior::DropFlat => {
                // No in-batch storage cleanup at all: the drop stages a
                // durable redo record instead, and reclamation happens
                // outside consensus via range tombstones. The ACTUAL type
                // decides whether the record also dooms the per-axis
                // secondary prefixes.
                flat_drop_records.push((qualified_path, actual_tree_type));
            }
        }
    }
}

#[allow(dead_code)] // get_batch_run_mode is defined for future use
trait TreeCache<G, SR> {
    /// Called for every tree element the batch inserts at `path`/`key`,
    /// while its operations are scanned. Returns the tree type an earlier
    /// insert of this batch asked for at that key, when the cache keeps
    /// track of it (the estimated-cost caches do not).
    fn insert(
        &mut self,
        path: &KeyInfoPath,
        key: &KeyInfo,
        tree_type: TreeType,
    ) -> CostResult<Option<TreeType>, Error>;

    fn get_batch_run_mode(&self) -> BatchRunMode;

    /// Called for every indexed-tree element the batch inserts, before any
    /// level executes. Caches that open secondaries keep the element so the
    /// primary's axes are known even when no stored element exists yet.
    fn remember_indexed_element(
        &mut self,
        _path: &KeyInfoPath,
        _key: &KeyInfo,
        _element: &Element,
    ) {
    }

    /// Called for every move the batch files, before any level executes.
    /// Caches that resolve references keep the moved key and its target so
    /// no reference the batch resolves leads to or under either.
    fn remember_move(&mut self, _path: &KeyInfoPath, _key: &KeyInfo, _new_key: &[u8]) {}

    /// We will also be returning an op mode, this is to be used in propagation
    fn execute_ops_on_path(
        &mut self,
        path: &KeyInfoPath,
        ops_at_path_by_key: BTreeMap<KeyInfo, GroveOp>,
        ops_by_qualified_paths: &BTreeMap<Vec<Vec<u8>>, GroveOp>,
        batch_apply_options: &BatchApplyOptions,
        flags_update: &mut G,
        split_removal_bytes: &mut SR,
        grove_version: &GroveVersion,
    ) -> CostResult<RootHashKeyAndAggregateData, Error>;

    fn update_base_merk_root_key(
        &mut self,
        root_key: Option<Vec<u8>>,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error>;

    /// After a level's `execute_ops_on_path` returns, the bubble-up code
    /// calls this to retrieve the cidx-secondary state captured by that
    /// level (if the level was a cidx primary). Default impl returns
    /// `None` for caches that do not support cidx primary mutations.
    fn take_cidx_secondary_after_apply(
        &mut self,
        _path: &[Vec<u8>],
    ) -> Option<Vec<(u8, CryptoHash, Option<Vec<u8>>)>> {
        None
    }

    /// After all level processing completes, `apply_batch` calls this
    /// to retrieve the list of cidx primary paths whose OLD storage
    /// (primary subtree + secondary namespace) must be cleaned up
    /// because a safe-subset overwrite replaced them with a non-cidx
    /// element or an empty cidx. Default impl returns an empty Vec.
    fn take_unprepared_subtree_removals(&mut self) -> Vec<(Vec<Vec<u8>>, BackwardsReferences)> {
        Vec::new()
    }

    fn take_cidx_overwrite_cleanup_paths(&mut self) -> Vec<Vec<Vec<u8>>> {
        Vec::new()
    }

    /// After all level processing completes, `apply_batch` calls this to
    /// retrieve the `(qualified_path, actual_tree_type)` pairs captured
    /// (V4+ only) for the `DeleteTree` targets that were really deleted, so
    /// the post-apply cleanup can classify namespaces by the ACTUAL stored
    /// type. Default impl returns an empty Vec.
    fn take_deleted_tree_actual_types(
        &mut self,
    ) -> Vec<(Vec<Vec<u8>>, TreeType, SubelementsDeletionBehavior)> {
        Vec::new()
    }

    /// After all level processing completes, `apply_batch` calls this to
    /// retrieve the total secondary-mirror re-key churn bytes for the
    /// commit-time cost reclassification. Default impl returns 0.
    fn take_indexed_mirror_rekey_churn_bytes(&mut self) -> u32 {
        0
    }

    /// After all level processing completes, `apply_batch` calls this to
    /// retrieve the trees the batch moved, whose storage it then copies to
    /// their new prefixes. Default impl returns an empty Vec.
    fn take_moved_subtrees(&mut self) -> Vec<move_element::MovedSubtree> {
        Vec::new()
    }

    /// Whether the walk leaves the Merks the batch changed at their stop
    /// points, as an apply does from grove version 6. Where it does not,
    /// every changed Merk is carried into the element that hosts it, up to
    /// the root of the grove, so the batch has operations at every level
    /// above one it ran, and the two methods below are not called.
    fn stops_at_stop_points(&self) -> bool {
        false
    }

    /// Called with the operations of `path` before they run, where the
    /// batch has no operation at the element that hosts the Merk at `path`
    /// or at one above it. Takes out every carry of a tree that keeps its
    /// data flat whose tree stops at itself, and leaves that tree with what
    /// the carry has: the element that hosts it is for a finalize to
    /// rewrite.
    fn leave_appended_trees(
        &mut self,
        _path: &KeyInfoPath,
        _ops_at_path_by_key: &mut BTreeMap<KeyInfo, GroveOp>,
    ) -> CostResult<(), Error> {
        Ok(()).wrap_with_cost(OperationCost::default())
    }

    /// Called for the Merk at `path` once its operations ran, where the
    /// batch has no operation at the element that hosts it or at one above
    /// it. `root` is what the Merk was left as, and `axes` the roots of its
    /// secondaries where it is the primary of an indexed tree. Leaves the
    /// Merk at its stop point if that is the Merk itself, and says whether
    /// it did. A Merk that is not left is carried into its host.
    fn leave_at_stop_point(
        &mut self,
        _path: &KeyInfoPath,
        _root: &RootHashKeyAndAggregateData,
        _axes: &Option<Vec<LeftAxis>>,
    ) -> CostResult<bool, Error> {
        Ok(false).wrap_with_cost(OperationCost::default())
    }

    /// After all level processing completes, `apply_batch` calls this to
    /// retrieve the subtrees whose host the batch removed or put another
    /// element over. Default impl returns an empty Vec.
    fn take_removed_hosts(&mut self) -> Vec<Vec<Vec<u8>>> {
        Vec::new()
    }
}

impl<'db, S, F, F2, P> TreeCacheMerkByPath<S, F, F2, P>
where
    F: FnMut(&[Vec<u8>], bool) -> CostResult<Merk<S>, Error>,
    F2: FnMut(
        &[Vec<u8>],
        Option<&Element>,
    ) -> CostResult<Vec<(grovedb_element::indexed::IndexAxis, Merk<S>)>, Error>,
    S: NodeStore<'db>,
{
    /// Processes a reference, determining whether it can be retrieved from a
    /// batch operation.
    ///
    /// This function performs the processing for a reference when it does not
    /// change in the same batch. It distinguishes between two cases:
    ///
    /// 1. When the hop count is exactly 1, it tries to directly extract the
    ///    value hash from the reference element.
    ///
    /// 2. When the hop count is greater than 1, it retrieves the referenced
    ///    element and then determines the next step based on the type of the
    ///    element.
    ///
    /// # Arguments
    ///
    /// * `qualified_path`: The path to the referenced element. It should be
    ///   already checked to be a valid path.
    /// * `recursions_allowed`: The maximum allowed hop count to reach the
    ///   target element.
    ///
    /// # Returns
    ///
    /// * `Ok(CryptoHash)`: Returns the crypto hash of the referenced element
    ///   wrapped in the associated cost, if successful.
    ///
    /// * `Err(Error)`: Returns an error if there is an issue with the
    ///   operation, such as missing reference, corrupted data, or invalid batch
    ///   operation.
    ///
    /// # Errors
    ///
    /// This function will return `Err(Error)` if there are any issues
    /// encountered while processing the reference. Possible errors include:
    ///
    /// * `Error::MissingReference`: If a direct or indirect reference to the
    ///   target element is missing in the batch.
    /// * `Error::CorruptedData`: If there is an issue while retrieving or
    ///   deserializing the referenced element.
    /// * `Error::InvalidBatchOperation`: If the referenced element points to a
    ///   tree being updated.
    fn process_reference<'a, G, SR>(
        &'a mut self,
        qualified_path: &[Vec<u8>],
        ops_by_qualified_paths: &'a BTreeMap<Vec<Vec<u8>>, GroveOp>,
        recursions_allowed: u8,
        intermediate_reference_info: Option<&'a ReferencePathType>,
        flags_update: &mut G,
        split_removal_bytes: &mut SR,
        visited: &mut HashSet<Vec<Vec<u8>>>,
        grove_version: &GroveVersion,
    ) -> CostResult<CryptoHash, Error>
    where
        G: FnMut(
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
        let mut cost = OperationCost::default();
        let (key, reference_path) = qualified_path
            .split_last()
            .expect("follow_reference_get_value_hash refuses an empty path");

        // Fast path: `recursions_allowed == 1` means the user-declared
        // `max_reference_hop` budget allows exactly one more hop. Under
        // the well-formed-user contract, that one hop must land on an
        // `Item` (or `SumItem` / `ItemWithSumItem`) terminal — pointing
        // at another `Reference` would violate the user's own budget.
        //
        // For an `Item` terminal the merk-stored `value_hash` IS the
        // terminal's simple hash `H(serialize(item))`, which is exactly
        // what `insert_reference` bakes into the dependent ref via
        // `Op::PutCombinedReference`. So we can skip a full element
        // decode and read the value_hash directly.
        //
        // Ill-formed input (`max_hop = 1` pointing at a `Reference`)
        // is out of scope: this fast path would return the target's
        // merk-combined hash as if it were a simple hash, producing a
        // hash mismatch that `verify_grovedb` later reports. The
        // contract is the user's to uphold; we don't pay the price of
        // an extra dispatch on every well-formed hop=1 ref.
        //
        // That contract governs ORDINARY user references only. Indexed
        // secondary rows are also one-hop, and for them binding the
        // immediate target's merk-stored hash — whatever its shape — is
        // the CANONICAL rule, not an ill-formed state: a row is meant to
        // commit its primary entry's node, so a tree- or
        // reference-shaped primary is expected, and
        // `verify_indexed_axis_content` checks rows against that rule
        // instead of the terminal-reference one. Indexed rows are
        // written by the mirror through its own path, so they do not
        // travel through here; the two rules stay separate, and neither
        // is ever inferred from `max_reference_hop == 1` alone.
        if recursions_allowed == 1 {
            let merk = match self.merks.entry(reference_path.to_vec()) {
                HashMapEntry::Occupied(o) => o.into_mut(),
                HashMapEntry::Vacant(v) => v.insert(cost_return_on_error!(
                    &mut cost,
                    (self.get_merk_fn)(reference_path, false)
                )),
            };

            let referenced_value_and_hash_opt = cost_return_on_error!(
                &mut cost,
                merk.get_value_and_value_hash(
                    key.as_ref(),
                    true,
                    Some(Element::value_defined_cost_for_serialized_value),
                    grove_version,
                )
                .map_err(|e| Error::CorruptedData(e.to_string()))
            );

            let (referenced_value, referenced_element_value_hash) = cost_return_on_error!(
                &mut cost,
                referenced_value_and_hash_opt
                    .ok_or({
                        let reference_string = reference_path
                            .iter()
                            .map(hex::encode)
                            .collect::<Vec<String>>()
                            .join("/");
                        Error::MissingReference(format!(
                            "direct reference to path:`{}` key:`{}` in batch is missing",
                            reference_string,
                            hex::encode(key)
                        ))
                    })
                    .wrap_with_cost(OperationCost::default())
            );

            // A backward-references item terminal needs no special case:
            // its stored value hash is the hash of its serialization with
            // the referrer list emptied, which is what every reference in a
            // chain commits to.
            // A bidirectional reference here means the declared hop budget
            // ran out one hop short of a terminal: its stored hash folds in
            // the end of its own chain, and is never the terminal hash a
            // dependent reference commits to. Fail closed rather than bake
            // a hash that verify_grovedb will report as corrupt. (Plain
            // references keep the long-standing documented contract: an
            // ill-formed hop-1 chain surfaces at verification instead.)
            if matches!(
                ElementType::from_serialized_value(&referenced_value).map(|et| et.base()),
                Ok(ElementType::BidirectionalReference)
            ) {
                return Err(Error::InvalidBatchOperation(
                    "reference hop budget exhausted on a bidirectional reference; the chain \
                     needs at least one more hop to reach its terminal",
                ))
                .wrap_with_cost(cost);
            }

            return Ok(referenced_element_value_hash).wrap_with_cost(cost);
        }

        // Slow path: `recursions_allowed > 1`. Dispatch on whether the
        // target is being modified in this same batch. Neither branch
        // needs the merk handle here — the helpers open (or reuse the
        // cached) merk themselves via `self.merks.entry(..)`.
        if let Some(referenced_path) = intermediate_reference_info {
            // Target is in batch (refresh). Hop through the op's new
            // path; budget decrements by one for this hop.
            let path = cost_return_on_error_into_no_add!(
                cost,
                path_from_reference_qualified_path_type(referenced_path.clone(), qualified_path)
            );
            self.follow_reference_get_value_hash(
                path.as_slice(),
                ops_by_qualified_paths,
                recursions_allowed - 1,
                flags_update,
                split_removal_bytes,
                visited,
                grove_version,
            )
        } else {
            // Target is not in batch. Read the on-disk element and
            // dispatch by type (Item terminals return their simple
            // hash; References recurse).
            self.process_reference_with_hop_count_greater_than_one(
                key,
                reference_path,
                qualified_path,
                ops_by_qualified_paths,
                recursions_allowed,
                flags_update,
                split_removal_bytes,
                visited,
                grove_version,
            )
        }
    }

    /// Retrieves and deserializes the referenced element from the Merk tree.
    ///
    /// This function is responsible for fetching the referenced element using
    /// the provided key and reference path, deserializing it into an
    /// `Element`. It handles potential errors that can occur during these
    /// operations, such as missing references or corrupted data.
    ///
    /// # Arguments
    ///
    /// * `key` - The key associated with the referenced element within the Merk
    ///   tree.
    /// * `reference_path` - The path to the referenced element, used to locate
    ///   it in the Merk tree.
    /// * `grove_version` - The current version of the GroveDB being used for
    ///   serialization and deserialization operations.
    ///
    /// # Returns
    ///
    /// * `Ok((Element, Vec<u8>, TreeType))` - Returns the deserialized
    ///   `Element` and the serialized counterpart if the retrieval and
    ///   deserialization are successful, wrapped in the associated cost. Also
    ///   returns if the merk of the element is a sum tree as a TreeType.
    /// * `Err(Error)` - Returns an error if any issue occurs during the
    ///   retrieval or deserialization of the referenced element.
    ///
    /// # Errors
    ///
    /// This function may return the following errors:
    ///
    /// * `Error::MissingReference` - If the referenced element is missing from
    ///   the Merk tree.
    /// * `Error::CorruptedData` - If the referenced element cannot be
    ///   deserialized due to corrupted data.
    fn get_and_deserialize_referenced_element(
        &mut self,
        key: &[u8],
        reference_path: &[Vec<u8>],
        grove_version: &GroveVersion,
    ) -> CostResult<Option<(Element, Vec<u8>, TreeType)>, Error> {
        let mut cost = OperationCost::default();

        let referenced_element = cost_return_on_error!(
            &mut cost,
            self.get_referenced_element_bytes(key, reference_path, grove_version)
        );

        if let Some((referenced_element, tree_type)) = referenced_element {
            let element = cost_return_on_error_no_add!(
                cost,
                Element::deserialize(referenced_element.as_slice(), grove_version).map_err(|e| {
                    Error::CorruptedData(format!("unable to deserialize element: {e}"))
                })
            );

            Ok(Some((element, referenced_element, tree_type))).wrap_with_cost(cost)
        } else {
            Ok(None).wrap_with_cost(cost)
        }
    }

    /// The serialized bytes of the element at `key` under `reference_path`
    /// as the Merk cache holds them, and the type of the tree holding it;
    /// [`Self::get_and_deserialize_referenced_element`] without the decode.
    fn get_referenced_element_bytes(
        &mut self,
        key: &[u8],
        reference_path: &[Vec<u8>],
        grove_version: &GroveVersion,
    ) -> CostResult<Option<(Vec<u8>, TreeType)>, Error> {
        let mut cost = OperationCost::default();

        let merk = match self.merks.entry(reference_path.to_vec()) {
            HashMapEntry::Occupied(o) => o.into_mut(),
            HashMapEntry::Vacant(v) => v.insert(cost_return_on_error!(
                &mut cost,
                (self.get_merk_fn)(reference_path, false)
            )),
        };

        let referenced_element = cost_return_on_error!(
            &mut cost,
            merk.get(
                key.as_ref(),
                true,
                Some(Element::value_defined_cost_for_serialized_value),
                grove_version
            )
            .map_err(|e| Error::CorruptedData(e.to_string()))
        );

        let tree_type = merk.tree_type;

        Ok(referenced_element.map(|referenced_element| (referenced_element, tree_type)))
            .wrap_with_cost(cost)
    }

    /// Processes a reference with a hop count greater than one, handling the
    /// retrieval and further processing of the referenced element.
    ///
    /// This function is used when the hop count is greater than 1, meaning that
    /// the reference points to another element that may also be a reference.
    /// It handles retrieving the referenced element, deserializing it, and
    /// determining the appropriate action based on the type of the element.
    ///
    /// # Arguments
    ///
    /// * `key` - The key corresponding to the referenced element in the current
    ///   Merk tree.
    /// * `reference_path` - The path to the referenced element within the
    ///   current batch of operations.
    /// * `qualified_path` - The fully qualified path to the reference, already
    ///   validated as a valid path.
    /// * `ops_by_qualified_paths` - A map of qualified paths to their
    ///   corresponding batch operations. Used to track and manage updates
    ///   within the batch.
    /// * `recursions_allowed` - The maximum allowed hop count to reach the
    ///   final target element. Each recursive call reduces this by one.
    /// * `flags_update` - A mutable closure that handles updating element flags
    ///   during the processing of the reference.
    /// * `split_removal_bytes` - A mutable closure that handles splitting and
    ///   managing the removal of bytes during the processing of the reference.
    /// * `grove_version` - The current version of the GroveDB being used for
    ///   serialization and deserialization operations.
    ///
    /// # Returns
    ///
    /// * `Ok(CryptoHash)` - Returns the crypto hash of the referenced element
    ///   if successful, wrapped in the associated cost.
    /// * `Err(Error)` - Returns an error if there is an issue with the
    ///   operation, such as a missing reference, corrupted data, or an invalid
    ///   batch operation.
    ///
    /// # Errors
    ///
    /// This function will return `Err(Error)` if any issues are encountered
    /// during the processing of the reference. Possible errors include:
    ///
    /// * `Error::MissingReference` - If a direct or indirect reference to the
    ///   target element is missing in the batch.
    /// * `Error::CorruptedData` - If there is an issue while retrieving or
    ///   deserializing the referenced element.
    /// * `Error::InvalidBatchOperation` - If the referenced element points to a
    ///   tree being updated, which is not allowed.
    fn process_reference_with_hop_count_greater_than_one<'a, G, SR>(
        &'a mut self,
        key: &[u8],
        reference_path: &[Vec<u8>],
        qualified_path: &[Vec<u8>],
        ops_by_qualified_paths: &'a BTreeMap<Vec<Vec<u8>>, GroveOp>,
        recursions_allowed: u8,
        flags_update: &mut G,
        split_removal_bytes: &mut SR,
        visited: &mut HashSet<Vec<Vec<u8>>>,
        grove_version: &GroveVersion,
    ) -> CostResult<CryptoHash, Error>
    where
        G: FnMut(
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
        let mut cost = OperationCost::default();

        let Some((element, ..)) = cost_return_on_error!(
            &mut cost,
            self.get_and_deserialize_referenced_element(key, reference_path, grove_version)
        ) else {
            let reference_string = reference_path
                .iter()
                .map(hex::encode)
                .collect::<Vec<String>>()
                .join("/");
            return Err(Error::MissingReference(format!(
                "reference to path:`{}` key:`{}` in batch is missing",
                reference_string,
                hex::encode(key)
            )))
            .wrap_with_cost(cost);
        };

        // Dispatch on the underlying element type but compute the value hash
        // from the OUTER element's serialized bytes. Storage keeps the
        // wrapper byte; the on-disk value hash must reflect that.
        match element.underlying() {
            Element::Item(..) | Element::SumItem(..) | Element::ItemWithSumItem(..) => {
                let serialized =
                    cost_return_on_error_into_no_add!(cost, element.serialize(grove_version));
                let val_hash = value_hash(&serialized).unwrap_add_cost(&mut cost);
                Ok(val_hash).wrap_with_cost(cost)
            }
            // A chain terminal with backward references: every reference in
            // a chain commits to the target's LOGICAL (stripped) hash — the
            // referrer list is excluded so registrations never ripple
            // through chains. (These elements reject aggregation wrappers,
            // so the outer element IS the underlying one.)
            Element::ItemWithBackwardsReferences(..)
            | Element::SumItemWithBackwardsReferences(..)
            | Element::ItemWithSumItemWithBackwardsReferences(..) => {
                let serialized = cost_return_on_error_into_no_add!(
                    cost,
                    element
                        .stripped_of_backward_references()
                        .serialize(grove_version)
                );
                let val_hash = value_hash(&serialized).unwrap_add_cost(&mut cost);
                Ok(val_hash).wrap_with_cost(cost)
            }
            // All reference variants follow the same chain-resolution path
            // to compute their effective value hash. A pre-existing
            // `BidirectionalReference` (inserted through the non-batch
            // path) resolves through its forward path like any reference.
            Element::Reference(path, ..)
            | Element::ReferenceWithSumItem(path, ..)
            | Element::BidirectionalReference(
                BidirectionalReference {
                    forward_reference_path: path,
                    ..
                },
                _,
            ) => {
                let path = cost_return_on_error_into_no_add!(
                    cost,
                    path_from_reference_qualified_path_type(path.clone(), qualified_path)
                );
                self.follow_reference_get_value_hash(
                    path.as_slice(),
                    ops_by_qualified_paths,
                    recursions_allowed - 1,
                    flags_update,
                    split_removal_bytes,
                    visited,
                    grove_version,
                )
            }
            Element::Tree(..)
            | Element::SumTree(..)
            | Element::BigSumTree(..)
            | Element::CountTree(..)
            | Element::CountSumTree(..)
            | Element::CountBigSumTree(..)
            | Element::ProvableCountTree(..)
            | Element::ProvableCountSumTree(..)
            | Element::ProvableSumTree(..)
            | Element::ProvableBigSumTree(..)
            | Element::ProvableCountProvableSumTree(..)
            | Element::ProvableCountProvableBigSumTree(..)
            | Element::CommitmentTree(..)
            | Element::MmrTree(..)
            | Element::BulkAppendTree(..)
            | Element::DenseAppendOnlyFixedSizeTree(..)
            | Element::ProvableSumIndexedTree(..)
            | Element::ProvableBigSumIndexedTree(..)
            | Element::ProvableCountIndexedTree(..)
            | Element::ProvableCountProvableSumIndexedTree(..)
            | Element::ProvableCountProvableBigSumIndexedTree(..)
            | Element::PrivateDocumentStore(..) => Err(Error::InvalidBatchOperation(
                "references can not point to trees being updated",
            ))
            .wrap_with_cost(cost),
            // underlying() unwraps a single level; the constructor and
            // (de)serializer reject nested wrappers, so these are
            // unreachable by construction.
            Element::NonCounted(_) | Element::NotSummed(_) | Element::NotCountedOrSummed(_) => {
                unreachable!("wrappers may not nest")
            }
        }
    }

    /// A reference assumes the value hash of the base item it points to.
    /// In a reference chain base_item -> ref_1 -> ref_2 e.t.c.
    /// all references in that chain (ref_1, ref_2) assume the value hash of the
    /// base_item. The goal of this function is to figure out what the
    /// value_hash of a reference chain is. If we want to insert ref_3 to the
    /// chain above and nothing else changes, we can get the value_hash from
    /// ref_2. But when dealing with batches, you can have an operation to
    /// insert ref_3 and another operation to change something in the
    /// reference chain in the same batch.
    /// All these has to be taken into account.
    fn follow_reference_get_value_hash<'a, G, SR>(
        &'a mut self,
        qualified_path: &[Vec<u8>],
        ops_by_qualified_paths: &'a BTreeMap<Vec<Vec<u8>>, GroveOp>,
        recursions_allowed: u8,
        flags_update: &mut G,
        split_removal_bytes: &mut SR,
        visited: &mut HashSet<Vec<Vec<u8>>>,
        grove_version: &GroveVersion,
    ) -> CostResult<CryptoHash, Error>
    where
        G: FnMut(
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
        let mut cost = OperationCost::default();
        // Cap recursion depth to MAX_REFERENCE_HOPS to prevent excessive stack
        // depth even if the user-provided element_max_reference_hop is larger.
        let recursions_allowed = recursions_allowed.min(MAX_REFERENCE_HOPS as u8);
        if recursions_allowed == 0 {
            return Err(Error::ReferenceLimit).wrap_with_cost(cost);
        }
        // Every hop enters here, so this is the one place an empty path is
        // refused. The apply arms check only the reference they are
        // processing; a hop can still land on another pending reference
        // whose path resolves to `[]` before that op's own check runs.
        // Everything below (`process_reference` and the flagged-item arm)
        // splits the path and relies on this check.
        if qualified_path.is_empty() {
            return Err(Error::InvalidBatchOperation(
                "reference chain resolves to an empty path",
            ))
            .wrap_with_cost(cost);
        }
        let path_vec = qualified_path.to_vec();
        if !visited.insert(path_vec) {
            return Err(Error::CyclicReference).wrap_with_cost(cost);
        }
        // Every hop of every reference the batch resolves passes here, so
        // this one check keeps them all out of every moved key and every
        // move target, and out of everything under them.
        cost_return_on_error_no_add!(
            cost,
            move_element::refuse_reference_into_moved_element(
                qualified_path,
                &self.moved_positions
            )
        );
        // If the element being referenced changes in the same batch
        // we need to set the value_hash based on the new change and not the old state.

        // However the operation might either be merged or unmerged, if it is unmerged
        // we need to merge it with the state first
        if let Some(op) = ops_by_qualified_paths.get(qualified_path) {
            // the path is being modified, inserted or deleted in the batch of operations
            match op {
                // A derived backward-references rewrite: dependent chains
                // commit to the LOGICAL (stripped) hash of item terminals
                // and follow bidirectional references through their forward
                // path, exactly like the on-disk dispatch below.
                GroveOp::ReplaceBackwardReferenceFamilyMember { element, .. } => match element {
                    Element::ItemWithBackwardsReferences(..)
                    | Element::SumItemWithBackwardsReferences(..)
                    | Element::ItemWithSumItemWithBackwardsReferences(..) => self
                        .landed_backward_references_item_value_hash(
                            qualified_path,
                            element,
                            grove_version,
                        )
                        .add_cost(cost),
                    Element::BidirectionalReference(reference, _) => {
                        let path = cost_return_on_error_into_no_add!(
                            cost,
                            path_from_reference_qualified_path_type(
                                reference.forward_reference_path.clone(),
                                qualified_path
                            )
                        );
                        self.follow_reference_get_value_hash(
                            path.as_slice(),
                            ops_by_qualified_paths,
                            recursions_allowed - 1,
                            flags_update,
                            split_removal_bytes,
                            visited,
                            grove_version,
                        )
                    }
                    _ => Err(Error::CorruptedCodeExecution(
                        "derived backward-references op carries a non-family element",
                    ))
                    .wrap_with_cost(cost),
                },
                GroveOp::ReplaceTreeRootKey { .. }
                | GroveOp::InsertTreeWithRootHash { .. }
                | GroveOp::ReplaceNonMerkTreeRoot { .. }
                | GroveOp::InsertNonMerkTree { .. }
                | GroveOp::ReplaceAggregateIndexedTreeRootKeys { .. }
                | GroveOp::InsertAggregateIndexedTreeRootKeys { .. }
                | GroveOp::CommitmentTreeInsert { .. }
                | GroveOp::MmrTreeAppend { .. }
                | GroveOp::BulkAppend { .. }
                | GroveOp::DenseTreeInsert { .. }
                | GroveOp::PrivateDocumentStoreInsert { .. } => Err(Error::InvalidBatchOperation(
                    "references can not point to trees being updated",
                ))
                .wrap_with_cost(cost),
                GroveOp::InsertOrReplace { element }
                | GroveOp::InsertOrReplaceDontCheckForBackwardsReferences { element }
                | GroveOp::Replace { element }
                | GroveOp::ReplaceDontCheckForBackwardsReferences { element }
                | GroveOp::Patch { element, .. }
                | GroveOp::PatchDontCheckForBackwardsReferences { element, .. } => {
                    // Look through NonCounted for dispatch; serialize the outer
                    // wrapper for hashing so the value hash matches storage.
                    match element.underlying() {
                        Element::Item(..) | Element::SumItem(..) | Element::ItemWithSumItem(..) => {
                            // The same predicate decides which targets the pass
                            // records as written, so every target predicted here
                            // is recorded.
                            if !writes_a_predicted_reference_target(op) {
                                // There are no storage flags, we can just hash new element
                                let serialized = cost_return_on_error_into_no_add!(
                                    cost,
                                    element.serialize(grove_version)
                                );
                                let val_hash = value_hash(&serialized).unwrap_add_cost(&mut cost);
                                Ok(val_hash).wrap_with_cost(cost)
                            } else {
                                // it can be unmerged, let's get the value on disk
                                let (key, reference_path) = qualified_path
                                    .split_last()
                                    .expect("empty path refused at the top of this function");
                                let serialized_element_result = cost_return_on_error!(
                                    &mut cost,
                                    self.get_referenced_element_bytes(
                                        key,
                                        reference_path,
                                        grove_version
                                    )
                                );
                                if let Some((old_serialized_element, is_in_sum_tree)) =
                                    serialized_element_result
                                {
                                    let target_written =
                                        self.written_qualified_paths.contains(qualified_path);
                                    // Only the version 1 prediction reads it.
                                    let runs_value_update =
                                        !Self::tracks_written_targets(grove_version)
                                            || self.merks.get(reference_path).is_none_or(|merk| {
                                                merk.replacement_runs_value_update(key)
                                            });
                                    let value_hash = cost_return_on_error!(
                                        &mut cost,
                                        Self::process_old_element_flags(
                                            key,
                                            qualified_path,
                                            element,
                                            old_serialized_element,
                                            is_in_sum_tree,
                                            target_written,
                                            runs_value_update,
                                            &mut self.predicted_reference_targets,
                                            flags_update,
                                            split_removal_bytes,
                                            grove_version,
                                        )
                                    );
                                    Ok(value_hash).wrap_with_cost(cost)
                                } else {
                                    let serialized = cost_return_on_error_into_no_add!(
                                        cost,
                                        element.serialize(grove_version)
                                    );
                                    let value_hash =
                                        value_hash(&serialized).unwrap_add_cost(&mut cost);
                                    Ok(value_hash).wrap_with_cost(cost)
                                }
                            }
                        }
                        // A pending write of a chain terminal with backward
                        // references: dependent references commit to the
                        // LOGICAL (stripped) hash — the referrer list is
                        // excluded so registrations never ripple through
                        // chains — of the bytes the apply will actually
                        // write. (These elements reject aggregation
                        // wrappers, so the outer element IS the underlying
                        // one.)
                        Element::ItemWithBackwardsReferences(..)
                        | Element::SumItemWithBackwardsReferences(..)
                        | Element::ItemWithSumItemWithBackwardsReferences(..) => self
                            .landed_backward_references_item_value_hash(
                                qualified_path,
                                element,
                                grove_version,
                            )
                            .add_cost(cost),
                        // A pending bidirectional reference resolves through
                        // its forward path like any reference. (Under the
                        // backward-references flag the preprocessor converts
                        // these ops into the derived form, handled above;
                        // this arm keeps the dispatch total.)
                        Element::BidirectionalReference(reference, _) => {
                            let path = cost_return_on_error_into_no_add!(
                                cost,
                                path_from_reference_qualified_path_type(
                                    reference.forward_reference_path.clone(),
                                    qualified_path
                                )
                            );
                            self.follow_reference_get_value_hash(
                                path.as_slice(),
                                ops_by_qualified_paths,
                                recursions_allowed - 1,
                                flags_update,
                                split_removal_bytes,
                                visited,
                                grove_version,
                            )
                        }
                        // Both reference variants follow the same chain.
                        Element::Reference(path, ..) | Element::ReferenceWithSumItem(path, ..) => {
                            let path = cost_return_on_error_into_no_add!(
                                cost,
                                path_from_reference_qualified_path_type(
                                    path.clone(),
                                    qualified_path
                                )
                            );
                            self.follow_reference_get_value_hash(
                                path.as_slice(),
                                ops_by_qualified_paths,
                                recursions_allowed - 1,
                                flags_update,
                                split_removal_bytes,
                                visited,
                                grove_version,
                            )
                        }
                        Element::Tree(..)
                        | Element::SumTree(..)
                        | Element::BigSumTree(..)
                        | Element::CountTree(..)
                        | Element::CountSumTree(..)
                        | Element::CountBigSumTree(..)
                        | Element::ProvableCountTree(..)
                        | Element::ProvableCountSumTree(..)
                        | Element::ProvableSumTree(..)
                        | Element::ProvableBigSumTree(..)
                        | Element::ProvableCountProvableSumTree(..)
                        | Element::ProvableCountProvableBigSumTree(..)
                        | Element::CommitmentTree(..)
                        | Element::MmrTree(..)
                        | Element::BulkAppendTree(..)
                        | Element::DenseAppendOnlyFixedSizeTree(..)
                        | Element::ProvableSumIndexedTree(..)
                        | Element::ProvableBigSumIndexedTree(..)
                        | Element::ProvableCountIndexedTree(..)
                        | Element::ProvableCountProvableSumIndexedTree(..)
                        | Element::ProvableCountProvableBigSumIndexedTree(..)
                        | Element::PrivateDocumentStore(..) => Err(Error::InvalidBatchOperation(
                            "references can not point to trees being updated",
                        ))
                        .wrap_with_cost(cost),
                        // Only a nested wrapper reaches here, and
                        // `reject_backward_references_elements_in_batch`
                        // refuses one before execution.
                        Element::NonCounted(_)
                        | Element::NotSummed(_)
                        | Element::NotCountedOrSummed(_) => {
                            unreachable!("unwrapped above")
                        }
                    }
                }
                GroveOp::InsertWithKnownToNotAlreadyExist { element }
                | GroveOp::InsertIfNotExists { element, .. } => match element.underlying() {
                    // A conditional insert over a key that already holds an
                    // element writes nothing; from V4 the reference reaches
                    // the element that stays.
                    _ if matches!(op, GroveOp::InsertIfNotExists { .. })
                        && cost_return_on_error!(
                            &mut cost,
                            self.conditional_insert_keeps_stored_element(
                                qualified_path,
                                element,
                                grove_version
                            )
                        ) =>
                    {
                        self.kept_by_conditional_insert
                            .insert(qualified_path.to_vec());
                        self.process_reference(
                            qualified_path,
                            ops_by_qualified_paths,
                            recursions_allowed,
                            None,
                            flags_update,
                            split_removal_bytes,
                            visited,
                            grove_version,
                        )
                        .add_cost(cost)
                    }
                    Element::Item(..) | Element::SumItem(..) | Element::ItemWithSumItem(..) => {
                        let serialized = cost_return_on_error_into_no_add!(
                            cost,
                            element.serialize(grove_version)
                        );
                        let val_hash = value_hash(&serialized).unwrap_add_cost(&mut cost);
                        Ok(val_hash).wrap_with_cost(cost)
                    }
                    // Same chain-hash convention as the InsertOrReplace
                    // group above: item terminals commit the stripped
                    // logical hash; a pending bidirectional reference
                    // resolves through its forward path.
                    Element::ItemWithBackwardsReferences(..)
                    | Element::SumItemWithBackwardsReferences(..)
                    | Element::ItemWithSumItemWithBackwardsReferences(..) => {
                        let serialized = cost_return_on_error_into_no_add!(
                            cost,
                            element
                                .stripped_of_backward_references()
                                .serialize(grove_version)
                        );
                        let val_hash = value_hash(&serialized).unwrap_add_cost(&mut cost);
                        Ok(val_hash).wrap_with_cost(cost)
                    }
                    Element::BidirectionalReference(reference, _) => {
                        let path = cost_return_on_error_into_no_add!(
                            cost,
                            path_from_reference_qualified_path_type(
                                reference.forward_reference_path.clone(),
                                qualified_path
                            )
                        );
                        self.follow_reference_get_value_hash(
                            path.as_slice(),
                            ops_by_qualified_paths,
                            recursions_allowed - 1,
                            flags_update,
                            split_removal_bytes,
                            visited,
                            grove_version,
                        )
                    }
                    Element::Reference(path, ..) | Element::ReferenceWithSumItem(path, ..) => {
                        let path = cost_return_on_error_into_no_add!(
                            cost,
                            path_from_reference_qualified_path_type(path.clone(), qualified_path)
                        );
                        self.follow_reference_get_value_hash(
                            path.as_slice(),
                            ops_by_qualified_paths,
                            recursions_allowed - 1,
                            flags_update,
                            split_removal_bytes,
                            visited,
                            grove_version,
                        )
                    }
                    Element::Tree(..)
                    | Element::SumTree(..)
                    | Element::BigSumTree(..)
                    | Element::CountTree(..)
                    | Element::CountSumTree(..)
                    | Element::CountBigSumTree(..)
                    | Element::ProvableCountTree(..)
                    | Element::ProvableCountSumTree(..)
                    | Element::ProvableSumTree(..)
                    | Element::ProvableBigSumTree(..)
                    | Element::ProvableCountProvableSumTree(..)
                    | Element::ProvableCountProvableBigSumTree(..)
                    | Element::CommitmentTree(..)
                    | Element::MmrTree(..)
                    | Element::BulkAppendTree(..)
                    | Element::DenseAppendOnlyFixedSizeTree(..)
                    | Element::ProvableSumIndexedTree(..)
                    | Element::ProvableBigSumIndexedTree(..)
                    | Element::ProvableCountIndexedTree(..)
                    | Element::ProvableCountProvableSumIndexedTree(..)
                    | Element::ProvableCountProvableBigSumIndexedTree(..)
                    | Element::PrivateDocumentStore(..) => Err(Error::InvalidBatchOperation(
                        "references can not point to trees being updated",
                    ))
                    .wrap_with_cost(cost),
                    // Only a nested wrapper reaches here, and
                    // `reject_backward_references_elements_in_batch`
                    // refuses one before execution.
                    Element::NonCounted(_)
                    | Element::NotSummed(_)
                    | Element::NotCountedOrSummed(_) => {
                        unreachable!("unwrapped above")
                    }
                },
                GroveOp::RefreshReference {
                    reference_path_type,
                    mode,
                    ..
                } => {
                    // We are pointing towards a reference that will
                    // be refreshed in this batch. The dependent
                    // ref's value hash must be computed against
                    // whatever the apply path will write — which
                    // depends on the trust mode encoded in `mode`:
                    //
                    // * Trusted variants: apply writes the op's
                    //   payload (`reference_path_type`). Thread it
                    //   through so dependent refs resolve against
                    //   the post-batch path.
                    //
                    // * Untrusted variants: apply keeps the on-disk
                    //   path (sum-item updates only override the
                    //   carried sum; the path is preserved). Pass
                    //   `None` so `process_reference` resolves
                    //   through the (unchanged) on-disk path.
                    let reference_info = if mode.is_trusted() {
                        Some(reference_path_type)
                    } else {
                        None
                    };
                    self.process_reference(
                        qualified_path,
                        ops_by_qualified_paths,
                        recursions_allowed,
                        reference_info,
                        flags_update,
                        split_removal_bytes,
                        visited,
                        grove_version,
                    )
                }
                GroveOp::Delete
                | GroveOp::DeleteDontCheckForBackwardsReferences
                | GroveOp::DeleteTree(..)
                | GroveOp::DeleteTreeDontCheckForBackwardsReferences(..) => {
                    Err(Error::InvalidBatchOperation(
                        "references can not point to something currently being deleted",
                    ))
                    .wrap_with_cost(cost)
                }
                // `refuse_reference_into_moved_element` refused it above.
                GroveOp::Move { .. } => {
                    Err(move_element::unrefused_move_error()).wrap_with_cost(cost)
                }
            }
        } else {
            self.process_reference(
                qualified_path,
                ops_by_qualified_paths,
                recursions_allowed,
                None,
                flags_update,
                split_removal_bytes,
                visited,
                grove_version,
            )
        }
    }
}

impl<'db, S, F, F2, P, G, SR> TreeCache<G, SR> for TreeCacheMerkByPath<S, F, F2, P>
where
    G: FnMut(
        &StorageCost,
        Option<ElementFlags>,
        &mut ElementFlags,
    ) -> Result<ElementFlagsUpdate, Error>,
    SR: FnMut(
        &mut ElementFlags,
        u32,
        u32,
    ) -> Result<(StorageRemovedBytes, StorageRemovedBytes), Error>,
    F: FnMut(&[Vec<u8>], bool) -> CostResult<Merk<S>, Error>,
    F2: FnMut(
        &[Vec<u8>],
        Option<&Element>,
    ) -> CostResult<Vec<(grovedb_element::indexed::IndexAxis, Merk<S>)>, Error>,
    P: StopPoints<S>,
    S: NodeStore<'db>,
{
    fn stops_at_stop_points(&self) -> bool {
        self.stop_points.stops()
    }

    fn leave_appended_trees(
        &mut self,
        path: &KeyInfoPath,
        ops_at_path_by_key: &mut BTreeMap<KeyInfo, GroveOp>,
    ) -> CostResult<(), Error> {
        let mut cost = OperationCost::default();
        let appended_trees: Vec<KeyInfo> = ops_at_path_by_key
            .iter()
            .filter(|(_, op)| matches!(op, GroveOp::ReplaceNonMerkTreeRoot { .. }))
            .map(|(key, _)| key.clone())
            .collect();
        for key in appended_trees {
            let mut tree_path = path.to_path();
            tree_path.push(key.get_key_clone());
            // Under an indexed tree the carry stays, and runs with the
            // other operations of its Merk.
            if !cost_return_on_error_no_add!(cost, self.stop_points.stops_at(&tree_path)) {
                continue;
            }
            if let Some(GroveOp::ReplaceNonMerkTreeRoot { hash, meta }) =
                ops_at_path_by_key.remove(&key)
            {
                cost_return_on_error!(
                    &mut cost,
                    self.stop_points.leave_flat_tree(&tree_path, hash, meta)
                );
            }
        }
        Ok(()).wrap_with_cost(cost)
    }

    fn leave_at_stop_point(
        &mut self,
        path: &KeyInfoPath,
        root: &RootHashKeyAndAggregateData,
        axes: &Option<Vec<LeftAxis>>,
    ) -> CostResult<bool, Error> {
        let cost = OperationCost::default();
        let path = path.to_path();
        if !cost_return_on_error_no_add!(cost, self.stop_points.stops_at(&path)) {
            return Ok(false).wrap_with_cost(cost);
        }
        let Some(merk) = self.merks.get(&path) else {
            return Err(Error::CorruptedCodeExecution(
                "a Merk whose operations ran is not in the cache of its batch",
            ))
            .wrap_with_cost(cost);
        };
        if merk.tree_type.is_indexed_primary() != axes.is_some() {
            return Err(Error::CorruptedCodeExecution(
                "the roots of secondaries are those of the primary of an indexed tree, and of \
                 no other Merk",
            ))
            .wrap_with_cost(cost);
        }
        // The Merk was asked for its root when its operations ran, and the
        // batch was charged for it then (SP3).
        let (root_hash, root_key, aggregate) = root.clone();
        let left = Left {
            root_key,
            root_hash,
            aggregate,
            tree_type: merk.tree_type,
            axes: axes.clone().unwrap_or_default(),
            counts: None,
        };
        self.stop_points
            .leave(&merk.storage, &path, left)
            .map_ok(|()| true)
            .add_cost(cost)
    }

    fn take_removed_hosts(&mut self) -> Vec<Vec<Vec<u8>>> {
        std::mem::take(&mut self.removed_hosts)
    }

    fn insert(
        &mut self,
        path: &KeyInfoPath,
        key: &KeyInfo,
        tree_type: TreeType,
    ) -> CostResult<Option<TreeType>, Error> {
        let mut cost = OperationCost::default();

        let mut inserted_path = path.to_path();
        inserted_path.push(key.get_key_clone());
        let earlier_tree_type = self.requested_tree_types.get(&inserted_path).copied();
        if earlier_tree_type.is_none() {
            self.requested_tree_types
                .insert(inserted_path.clone(), tree_type);
        }
        if !self.merks.contains_key(&inserted_path) {
            let mut merk =
                cost_return_on_error!(&mut cost, (self.get_merk_fn)(&inserted_path, true));
            merk.tree_type = tree_type;
            self.merks.insert(inserted_path.clone(), merk);
            self.unused_new_merks.insert(inserted_path);
        }

        Ok(earlier_tree_type).wrap_with_cost(cost)
    }

    fn take_cidx_secondary_after_apply(
        &mut self,
        path: &[Vec<u8>],
    ) -> Option<Vec<(u8, CryptoHash, Option<Vec<u8>>)>> {
        self.indexed_secondary_after_apply.remove(path)
    }

    fn remember_move(&mut self, path: &KeyInfoPath, key: &KeyInfo, new_key: &[u8]) {
        self.moved_positions
            .insert_move(&path.to_path(), key.as_slice(), new_key);
    }

    fn remember_indexed_element(&mut self, path: &KeyInfoPath, key: &KeyInfo, element: &Element) {
        let mut qualified_path = path.to_path();
        qualified_path.push(key.get_key_clone());
        self.pending_indexed_elements
            .insert(qualified_path, element.clone());
    }

    fn take_unprepared_subtree_removals(&mut self) -> Vec<(Vec<Vec<u8>>, BackwardsReferences)> {
        std::mem::take(&mut self.unprepared_subtree_removals)
    }

    fn take_cidx_overwrite_cleanup_paths(&mut self) -> Vec<Vec<Vec<u8>>> {
        std::mem::take(&mut self.cidx_overwrite_cleanup_paths)
    }

    fn take_deleted_tree_actual_types(
        &mut self,
    ) -> Vec<(Vec<Vec<u8>>, TreeType, SubelementsDeletionBehavior)> {
        std::mem::take(&mut self.deleted_tree_actual_types)
    }

    fn take_indexed_mirror_rekey_churn_bytes(&mut self) -> u32 {
        std::mem::take(&mut self.indexed_mirror_rekey_churn_bytes)
    }

    fn take_moved_subtrees(&mut self) -> Vec<move_element::MovedSubtree> {
        std::mem::take(&mut self.moved_subtrees)
    }

    fn update_base_merk_root_key(
        &mut self,
        root_key: Option<Vec<u8>>,
        _grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        let mut cost = OperationCost::default();
        let base_path = vec![];

        let merk = match self.merks.entry(base_path.clone()) {
            HashMapEntry::Occupied(o) => o.into_mut(),
            HashMapEntry::Vacant(v) => v.insert(cost_return_on_error!(
                &mut cost,
                (self.get_merk_fn)(&base_path, false)
            )),
        };

        merk.set_base_root_key(root_key)
            .add_cost(cost)
            .map_err(|e| Error::InternalError(format!("unable to set base root key: {e}")))
    }

    fn execute_ops_on_path(
        &mut self,
        path: &KeyInfoPath,
        ops_at_path_by_key: BTreeMap<KeyInfo, GroveOp>,
        ops_by_qualified_paths: &BTreeMap<Vec<Vec<u8>>, GroveOp>,
        batch_apply_options: &BatchApplyOptions,
        flags_update: &mut G,
        split_removal_bytes: &mut SR,
        grove_version: &GroveVersion,
    ) -> CostResult<RootHashKeyAndAggregateData, Error> {
        let mut cost = OperationCost::default();
        // todo: fix this
        let p = path.to_path();
        let path = &p;
        self.unused_new_merks.remove(path);
        // The targets this path writes that a same-batch reference may
        // predict, recorded as written once it has applied them (only read by
        // the version 1 target prediction).
        let written_qualified_paths: Vec<Vec<Vec<u8>>> =
            if Self::tracks_written_targets(grove_version) {
                ops_at_path_by_key
                    .iter()
                    .filter(|(_, op)| writes_a_predicted_reference_target(op))
                    .map(|(key_info, _)| {
                        let mut qualified_path = path.to_vec();
                        qualified_path.push(key_info.get_key_clone());
                        qualified_path
                    })
                    .collect()
            } else {
                Vec::new()
            };

        // This also populates Merk trees cache
        let in_tree_type = {
            let merk = match self.merks.entry(path.to_vec()) {
                HashMapEntry::Occupied(o) => o.into_mut(),
                HashMapEntry::Vacant(v) => v.insert(cost_return_on_error!(
                    &mut cost,
                    (self.get_merk_fn)(path, false)
                )),
            };
            merk.tree_type
        };

        // Every op at this level executes through Merk dispatch against the
        // parent's Merk namespace. Non-Merk data trees keep their state in
        // the data namespace and commit a typed root instead: letting a Merk
        // root form here would propagate it into the parent element's hash
        // while the element keeps its typed metadata and no root key — an
        // acknowledged write that typed readers never see, unreachable rows,
        // and a verify_grovedb failure (issue #900). This catches parents
        // that already exist (the open above derives the tree type from the
        // stored element) and parents created in this same batch (the batch
        // structure registers them in the cache with their real tree type).
        // Typed appends never reach this path: preprocessing rewrites them
        // into ReplaceNonMerkTreeRoot ops at the PARENT level.
        if in_tree_type.uses_non_merk_data_storage()
            && grove_version
                .grovedb_versions
                .apply_batch
                .non_merk_parent_keyed_ops_rejection
                >= 1
        {
            return Err(Error::InvalidBatchOperation(
                "non-Merk trees (CommitmentTree, MmrTree, BulkAppendTree, DenseTree, \
                 PrivateDocumentStore) cannot hold keyed child elements; entries are added \
                 through their typed operations",
            ))
            .wrap_with_cost(cost);
        }

        // For cidx primaries, capture the pre-apply count value of every
        // key that this level's ops will mutate. After
        // `merk.apply_with_specialized_costs` runs we re-read each
        // key's post-apply element and use the (old, new) count pair to
        // mirror the change in the secondary Merk. Then we store the
        // post-mirror secondary state in `cidx_secondary_after_apply`
        // so the bubble-up code can emit
        // `ReplaceAggregateIndexedTreeRootKeys` instead of the standard
        // `ReplaceTreeRootKey`. `ReplaceTreeRootKey` ops on a cidx
        // primary level represent a child subtree's bubble-up — the
        // child's element bytes have a new aggregate count, so its
        // secondary entry needs to move; we capture it here too.
        let indexed_pre_state: Option<
            BTreeMap<Vec<u8>, Option<crate::operations::indexed_tree::IndexedEntryState>>,
        > = if in_tree_type.is_indexed_primary() {
            let merk = self.merks.get(path).expect("the Merk is cached");
            Some(cost_return_on_error!(
                &mut cost,
                indexed_tree::capture_indexed_pre_state(merk, &ops_at_path_by_key, grove_version,)
            ))
        } else {
            None
        };

        // V4 gates: keys whose ops need the OLD element they displace. The
        // merk apply surfaces those bytes for free through the old-value
        // observer below — the walker fetched the node anyway to rewrite or
        // delete it — so no dedicated stored-element read (and no extra
        // tracked cost) is issued. On V1..V3 both maps stay empty.
        let mut pending_overwrite_inspections: BTreeMap<Vec<u8>, Element> = BTreeMap::new();
        let mut pending_delete_tree_checks: BTreeMap<
            Vec<u8>,
            (TreeType, SubelementsDeletionBehavior),
        > = BTreeMap::new();

        // Derive skipped insertions from the writes actually emitted below,
        // covering every element variant without another existence read.
        let mut skipped_insert_keys: HashSet<Vec<u8>> = ops_at_path_by_key
            .iter()
            .filter(|(_, op)| {
                matches!(
                    op,
                    GroveOp::InsertIfNotExists {
                        error_if_exists: false,
                        ..
                    }
                )
            })
            .map(|(key, _)| key.get_key_clone())
            .collect();
        let mut batch_operations: Vec<(Vec<u8>, Op)> = vec![];
        // From V5 a tree the batch created and filled, which reaches this
        // level as its propagated root state, is held to the parent's rules
        // an insert of it meets.
        let holds_filled_trees_to_insert_checks = cost_return_on_error_no_add!(
            cost,
            filled_tree_insert_checks::holds_filled_trees_to_insert_checks(grove_version)
        );
        // Keys whose op is a `DontCheckForBackwardsReferences` twin: their declaration about the
        // value they displace, consulted by the old-value observer below.
        let dont_check_for_backwards_references_keys: HashSet<Vec<u8>> = ops_at_path_by_key
            .iter()
            .filter(|(_, op)| op.is_dont_check_for_backwards_references())
            .map(|(key, _)| key.get_key_clone())
            .collect();
        // From grove version 6 a tree that an op removes or writes over
        // loses the marks at and under it (`cost-model.md`, SP6). An op that
        // only carries a subtree into the tree that hosts it leaves that
        // tree where it is: its keys are set apart for the old-value
        // observer below.
        let takes_marks = self.stop_points.stops();
        let carried_into_keys: HashSet<Vec<u8>> = ops_at_path_by_key
            .iter()
            .filter(|(_, op)| takes_marks && carries_into_its_host(op))
            .map(|(key, _)| key.get_key_clone())
            .collect();
        // Backward-references items at this path whose final bytes the
        // preprocessor predicted; the apply must store exactly those.
        let predicted_landed_items: Vec<(Vec<u8>, Element)> =
            if self.landed_backward_references_items.is_empty() {
                Vec::new()
            } else {
                ops_at_path_by_key
                    .keys()
                    .filter_map(|key_info| {
                        let key = key_info.get_key_clone();
                        let mut qualified = path.to_vec();
                        qualified.push(key.clone());
                        self.landed_backward_references_items
                            .get(&qualified)
                            .map(|landed| (key, landed.clone()))
                    })
                    .collect()
            };
        // `(key, new_key)` of every move at this level, planned together once
        // the loop has seen them all: a swap's two moves free each other's
        // targets.
        let mut level_moves: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        for (key_info, op) in ops_at_path_by_key.into_iter() {
            match op {
                GroveOp::Move { new_key } => {
                    level_moves.push((key_info.get_key(), new_key));
                }
                // Derived by the backward-references preprocessor: write the
                // full element with its precomputed node value hash (the
                // hash of the element with its referrer list emptied; for
                // referrer rewrites combined with the resolved end hash).
                GroveOp::ReplaceBackwardReferenceFamilyMember {
                    element,
                    node_value_hash,
                    end_hash,
                } => {
                    use grovedb_merk::element::insert::ElementInsertToStorageExtensions;
                    // The same host-tree rules as direct insertion apply
                    // (a sum item needs a sum-bearing host, and so on).
                    cost_return_on_error_into!(
                        &mut cost,
                        element
                            .validate_insertable_into(in_tree_type)
                            .wrap_with_cost(OperationCost::default())
                    );
                    let serialized = cost_return_on_error_into!(
                        &mut cost,
                        element
                            .serialize(grove_version)
                            .wrap_with_cost(OperationCost::default())
                    );
                    let merk_feature_type = cost_return_on_error_into!(
                        &mut cost,
                        element
                            .get_feature_type(in_tree_type)
                            .wrap_with_cost(OperationCost::default())
                    );
                    batch_operations.push((
                        key_info.get_key(),
                        Op::PutWithProvidedValueHash(
                            serialized,
                            node_value_hash,
                            end_hash,
                            merk_feature_type,
                        ),
                    ));
                }
                op_ref @ (GroveOp::InsertWithKnownToNotAlreadyExist { .. }
                | GroveOp::InsertIfNotExists { .. }
                | GroveOp::InsertOrReplace { .. }
                | GroveOp::InsertOrReplaceDontCheckForBackwardsReferences { .. }
                | GroveOp::Replace { .. }
                | GroveOp::ReplaceDontCheckForBackwardsReferences { .. }
                | GroveOp::Patch { .. }
                | GroveOp::PatchDontCheckForBackwardsReferences { .. }) => {
                    let (is_insert_if_not_exists, error_if_exists) = match &op_ref {
                        GroveOp::InsertIfNotExists {
                            error_if_exists, ..
                        } => (true, *error_if_exists),
                        _ => (false, false),
                    };
                    let op_could_overwrite = matches!(
                        &op_ref,
                        GroveOp::InsertOrReplace { .. }
                            | GroveOp::InsertOrReplaceDontCheckForBackwardsReferences { .. }
                            | GroveOp::Replace { .. }
                            | GroveOp::ReplaceDontCheckForBackwardsReferences { .. }
                            | GroveOp::Patch { .. }
                            | GroveOp::PatchDontCheckForBackwardsReferences { .. }
                    );
                    let element = match op_ref {
                        GroveOp::InsertWithKnownToNotAlreadyExist { element }
                        | GroveOp::InsertIfNotExists { element, .. }
                        | GroveOp::InsertOrReplace { element }
                        | GroveOp::InsertOrReplaceDontCheckForBackwardsReferences { element }
                        | GroveOp::Replace { element }
                        | GroveOp::ReplaceDontCheckForBackwardsReferences { element }
                        | GroveOp::Patch { element, .. }
                        | GroveOp::PatchDontCheckForBackwardsReferences { element, .. } => element,
                        // Structurally unreachable: the enclosing arm already
                        // constrained op_ref to exactly these five variants.
                        // Fail gracefully instead of panicking if a refactor
                        // ever widens the outer pattern.
                        _ => {
                            return Err(Error::CorruptedCodeExecution(
                                "execute_ops_on_path: op matched an insert/replace/patch \
                                 variant in the outer arm but not when extracting its element",
                            ))
                            .wrap_with_cost(cost);
                        }
                    };

                    // Check tree-override protection for all non-reference elements.
                    // `is_reference()` looks through `NonCounted` and recognizes
                    // both `Element::Reference` and `Element::ReferenceWithSumItem`,
                    // so wrapped or sum-bearing references receive the same
                    // exemption as plain references.
                    if batch_apply_options.validate_insertion_does_not_override_tree
                        && !element.is_reference()
                    {
                        let merk = self.merks.get_mut(path).expect("the Merk is cached");
                        let maybe_existing = cost_return_on_error_into!(
                            &mut cost,
                            merk.get(
                                key_info.get_key_clone().as_slice(),
                                true,
                                Some(&Element::value_defined_cost_for_serialized_value,),
                                grove_version,
                            )
                            .map_err(|e| {
                                Error::CorruptedData(format!(
                                    "unable to check for existing tree: {e}"
                                ))
                            })
                        );
                        if let Some(existing_bytes) = maybe_existing {
                            let existing_element = cost_return_on_error_no_add!(
                                cost,
                                Element::deserialize(existing_bytes.as_slice(), grove_version)
                                    .map_err(|_| {
                                        Error::CorruptedData(
                                            "unable to deserialize existing element".to_string(),
                                        )
                                    })
                            );
                            if existing_element.is_any_tree() {
                                return Err(Error::InvalidBatchOperation(
                                    "attempting to overwrite a tree",
                                ))
                                .wrap_with_cost(cost);
                            }
                        }
                    } else if op_could_overwrite
                        && grove_version
                            .grovedb_versions
                            .apply_batch
                            .overwrite_indexed_cleanup_inspection
                            >= 1
                    {
                        // Register the key so the merk old-value observer can
                        // classify what this op displaces (safe subset →
                        // schedule cleanup, ambiguous → err, non-indexed →
                        // no-op). The observer only fires when the key
                        // actually exists, and the bytes it sees are the node
                        // the merk walk fetched anyway — so unlike the
                        // pre-V4 shape of this gate, no dedicated
                        // stored-element read is issued and V4 charges
                        // exactly the V1..V3 cost for every
                        // overwrite-capable op.
                        //
                        // Bare `Reference` overwrites are included: with the
                        // read gone there is no cost argument for leaving a
                        // reference that overwrites an indexed tree unswept.
                        pending_overwrite_inspections
                            .insert(key_info.get_key_clone(), element.clone());
                    }

                    // Mirror the per-merk insert guard: wrapper children are
                    // only valid inside the matching aggregate-bearing parents.
                    // Without these checks, batch users could persist
                    // wrapped elements into the wrong tree types and silently
                    // violate the wrapper invariant.
                    if matches!(in_tree_type, TreeType::PrivateDocumentStore(_)) {
                        return Err(Error::InvalidBatchOperation(
                            "private document stores cannot hold child elements; entries are \
                             appended via the PrivateDocumentStoreInsert operation",
                        ))
                        .wrap_with_cost(cost);
                    }
                    cost_return_on_error_no_add!(
                        cost,
                        filled_tree_insert_checks::check_wrapper_against_parent(
                            &element,
                            in_tree_type,
                        )
                    );
                    // A grove version that predates a tree with a 128-bit
                    // provable or counted sum refuses to create one, as the
                    // direct path does.
                    cost_return_on_error_no_add!(
                        cost,
                        check_wide_sum_tree_creation(&element, "batch insert", grove_version,)
                    );
                    // What an indexed tree or a private document store must
                    // look like to be created by a batch.
                    cost_return_on_error_no_add!(
                        cost,
                        filled_tree_insert_checks::check_inserted_tree_element(
                            &element,
                            grove_version,
                        )
                    );
                    // Look through NonCounted; methods called on `element`
                    // (serialize, get_feature_type, insert_*_into_batch_operations,
                    // element_at_key_already_exists) are wrapper-aware via the
                    // helper methods updated in grovedb-element.
                    match element.underlying() {
                        // Both reference variants share this batch-insert
                        // path. `ReferenceWithSumItem` has a 4-tuple shape
                        // (path, max_hop, sum_value, flags); we only bind
                        // the path and the max-hop here — the sum value is
                        // included in the element's serialized bytes via
                        // `insert_reference_into_batch_operations` and is
                        // picked up by `get_feature_type` for the parent's
                        // sum aggregation.
                        Element::Reference(path_reference, element_max_reference_hop, _)
                        | Element::ReferenceWithSumItem(
                            path_reference,
                            element_max_reference_hop,
                            _,
                            _,
                        ) => {
                            // Check existence for InsertIfNotExists on references
                            if is_insert_if_not_exists
                                || batch_apply_options.validate_insertion_does_not_override
                            {
                                let merk = self.merks.get_mut(path).expect("the Merk is cached");
                                let existing = cost_return_on_error_into!(
                                    &mut cost,
                                    element.element_at_key_already_exists(
                                        merk,
                                        key_info.get_key_clone().as_slice(),
                                        grove_version,
                                    )
                                );
                                if existing {
                                    if error_if_exists
                                        || batch_apply_options.validate_insertion_does_not_override
                                    {
                                        return Err(Error::InvalidBatchOperation(
                                            "attempting to insert reference that already exists",
                                        ))
                                        .wrap_with_cost(cost);
                                    }
                                    continue;
                                }
                            }

                            let merk_feature_type = cost_return_on_error_into!(
                                &mut cost,
                                element
                                    .get_feature_type(in_tree_type)
                                    .wrap_with_cost(OperationCost::default())
                            );
                            let path_reference = cost_return_on_error_into!(
                                &mut cost,
                                path_from_reference_path_type(
                                    path_reference.clone(),
                                    path,
                                    Some(key_info.as_slice())
                                )
                                .wrap_with_cost(OperationCost::default())
                            );
                            if path_reference.is_empty() {
                                return Err(Error::InvalidBatchOperation(
                                    "attempting to insert an empty reference",
                                ))
                                .wrap_with_cost(cost);
                            }

                            let referenced_element_value_hash = cost_return_on_error!(
                                &mut cost,
                                self.follow_reference_get_value_hash(
                                    path_reference.as_slice(),
                                    ops_by_qualified_paths,
                                    element_max_reference_hop.unwrap_or(MAX_REFERENCE_HOPS as u8),
                                    flags_update,
                                    split_removal_bytes,
                                    &mut HashSet::new(),
                                    grove_version,
                                )
                            );

                            cost_return_on_error_into!(
                                &mut cost,
                                element.insert_reference_into_batch_operations(
                                    key_info.get_key_clone(),
                                    referenced_element_value_hash,
                                    &mut batch_operations,
                                    merk_feature_type,
                                    grove_version,
                                )
                            );
                        }
                        // CountIndexedTree / ProvableCountIndexedTree own two
                        // child Merks (primary + secondary). For the batch
                        // path we accept only the empty-creation case here:
                        // both root keys = None, count = 0. This is
                        // sufficient to create the element bytes correctly
                        // (with the H1-A three-input combine and both
                        // child hashes = NULL_HASH); subsequent item-level
                        // mutations into the primary still need the
                        // dedicated `insert_into_count_indexed_tree` /
                        // `delete_from_count_indexed_tree` APIs because
                        // the batch propagation pass does not yet cascade
                        // through the secondary.
                        Element::ProvableCountIndexedTree(..) => {
                            // Check existence for InsertIfNotExists.
                            if is_insert_if_not_exists
                                || batch_apply_options.validate_insertion_does_not_override
                            {
                                let merk = self.merks.get_mut(path).expect("the Merk is cached");
                                let existing = cost_return_on_error_into!(
                                    &mut cost,
                                    element.element_at_key_already_exists(
                                        merk,
                                        key_info.get_key_clone().as_slice(),
                                        grove_version,
                                    )
                                );
                                if existing {
                                    if error_if_exists
                                        || batch_apply_options.validate_insertion_does_not_override
                                    {
                                        return Err(Error::InvalidBatchOperation(
                                            "attempting to insert CountIndexedTree element that \
                                             already exists",
                                        ))
                                        .wrap_with_cost(cost);
                                    }
                                    continue;
                                }
                            }

                            let merk_feature_type = cost_return_on_error_into!(
                                &mut cost,
                                element
                                    .get_feature_type(in_tree_type)
                                    .wrap_with_cost(OperationCost::default())
                            );
                            cost_return_on_error_into!(
                                &mut cost,
                                element.insert_count_indexed_subtree_into_batch_operations(
                                    key_info.get_key_clone(),
                                    NULL_HASH,
                                    NULL_HASH,
                                    false,
                                    &mut batch_operations,
                                    merk_feature_type,
                                    grove_version,
                                )
                            );
                        }
                        // ProvableSumIndexedTree empty-creation: same
                        // shape as PCIT — both root keys must be None
                        // and sum_value = 0, then we write the element
                        // via insert_count_indexed_subtree_into_batch_operations
                        // (the merk-side helper now accepts all three
                        // indexed-tree variants).
                        //
                        // A ProvableBigSumIndexedTree is created the same
                        // way.
                        Element::ProvableSumIndexedTree(..)
                        | Element::ProvableBigSumIndexedTree(..) => {
                            if is_insert_if_not_exists
                                || batch_apply_options.validate_insertion_does_not_override
                            {
                                let merk = self.merks.get_mut(path).expect("the Merk is cached");
                                let existing = cost_return_on_error_into!(
                                    &mut cost,
                                    element.element_at_key_already_exists(
                                        merk,
                                        key_info.get_key_clone().as_slice(),
                                        grove_version,
                                    )
                                );
                                if existing {
                                    if error_if_exists
                                        || batch_apply_options.validate_insertion_does_not_override
                                    {
                                        let message = if matches!(
                                            element.underlying(),
                                            Element::ProvableBigSumIndexedTree(..)
                                        ) {
                                            "attempting to insert ProvableBigSumIndexedTree \
                                             element that already exists"
                                        } else {
                                            "attempting to insert ProvableSumIndexedTree element \
                                             that already exists"
                                        };
                                        return Err(Error::InvalidBatchOperation(message))
                                            .wrap_with_cost(cost);
                                    }
                                    continue;
                                }
                            }
                            let merk_feature_type = cost_return_on_error_into!(
                                &mut cost,
                                element
                                    .get_feature_type(in_tree_type)
                                    .wrap_with_cost(OperationCost::default())
                            );
                            cost_return_on_error_into!(
                                &mut cost,
                                element.insert_count_indexed_subtree_into_batch_operations(
                                    key_info.get_key_clone(),
                                    NULL_HASH,
                                    NULL_HASH,
                                    false,
                                    &mut batch_operations,
                                    merk_feature_type,
                                    grove_version,
                                )
                            );
                        }
                        // ProvableCountProvableSumIndexedTree empty-creation:
                        // primary_root_key = None, count = 0, sum = 0,
                        // and every axis slot's secondary_root_key =
                        // None (the axes list carries the configured
                        // schema and is non-empty). Each axis slot
                        // contributes NULL_HASH to the axes_digest.
                        //
                        // A ProvableCountProvableBigSumIndexedTree is created
                        // the same way.
                        Element::ProvableCountProvableSumIndexedTree(.., axes, _)
                        | Element::ProvableCountProvableBigSumIndexedTree(.., axes, _) => {
                            if is_insert_if_not_exists
                                || batch_apply_options.validate_insertion_does_not_override
                            {
                                let merk = self.merks.get_mut(path).expect("the Merk is cached");
                                let existing = cost_return_on_error_into!(
                                    &mut cost,
                                    element.element_at_key_already_exists(
                                        merk,
                                        key_info.get_key_clone().as_slice(),
                                        grove_version,
                                    )
                                );
                                if existing {
                                    if error_if_exists
                                        || batch_apply_options.validate_insertion_does_not_override
                                    {
                                        let message = if matches!(
                                            element.underlying(),
                                            Element::ProvableCountProvableBigSumIndexedTree(..)
                                        ) {
                                            "attempting to insert \
                                             ProvableCountProvableBigSumIndexedTree element that \
                                             already exists"
                                        } else {
                                            "attempting to insert \
                                             ProvableCountProvableSumIndexedTree element that \
                                             already exists"
                                        };
                                        return Err(Error::InvalidBatchOperation(message))
                                            .wrap_with_cost(cost);
                                    }
                                    continue;
                                }
                            }
                            let merk_feature_type = cost_return_on_error_into!(
                                &mut cost,
                                element
                                    .get_feature_type(in_tree_type)
                                    .wrap_with_cost(OperationCost::default())
                            );
                            // For an empty PCPSIT each configured axis
                            // contributes NULL_HASH to the digest. The
                            // merk-side helper takes a single second
                            // hash (axes_digest in this case).
                            let zero_axes: Vec<(u8, grovedb_merk::CryptoHash)> =
                                axes.iter().map(|(t, _)| (*t, NULL_HASH)).collect();
                            let empty_axes_digest = grovedb_merk::tree::axes_digest(&zero_axes)
                                .unwrap_add_cost(&mut cost);
                            cost_return_on_error_into!(
                                &mut cost,
                                element.insert_count_indexed_subtree_into_batch_operations(
                                    key_info.get_key_clone(),
                                    NULL_HASH,
                                    empty_axes_digest,
                                    false,
                                    &mut batch_operations,
                                    merk_feature_type,
                                    grove_version,
                                )
                            );
                        }
                        Element::Tree(..)
                        | Element::SumTree(..)
                        | Element::BigSumTree(..)
                        | Element::CountTree(..)
                        | Element::CountSumTree(..)
                        | Element::CountBigSumTree(..)
                        | Element::ProvableCountTree(..)
                        | Element::ProvableCountSumTree(..)
                        | Element::ProvableSumTree(..)
                        | Element::ProvableBigSumTree(..)
                        | Element::ProvableCountProvableSumTree(..)
                        | Element::ProvableCountProvableBigSumTree(..)
                        | Element::MmrTree(..)
                        | Element::BulkAppendTree(..)
                        | Element::DenseAppendOnlyFixedSizeTree(..) => {
                            // Check existence for InsertIfNotExists on subtrees
                            if is_insert_if_not_exists
                                || batch_apply_options.validate_insertion_does_not_override
                            {
                                let merk = self.merks.get_mut(path).expect("the Merk is cached");
                                let existing = cost_return_on_error_into!(
                                    &mut cost,
                                    element.element_at_key_already_exists(
                                        merk,
                                        key_info.get_key_clone().as_slice(),
                                        grove_version,
                                    )
                                );
                                if existing {
                                    if error_if_exists
                                        || batch_apply_options.validate_insertion_does_not_override
                                    {
                                        return Err(Error::InvalidBatchOperation(
                                            "attempting to insert subtree that already exists",
                                        ))
                                        .wrap_with_cost(cost);
                                    }
                                    continue;
                                }
                            }

                            let merk_feature_type = cost_return_on_error_into!(
                                &mut cost,
                                element
                                    .get_feature_type(in_tree_type)
                                    .wrap_with_cost(OperationCost::default())
                            );
                            cost_return_on_error_into!(
                                &mut cost,
                                element.insert_subtree_into_batch_operations(
                                    key_info.get_key_clone(),
                                    NULL_HASH,
                                    false,
                                    &mut batch_operations,
                                    merk_feature_type,
                                    grove_version,
                                )
                            );
                        }
                        Element::CommitmentTree(..) => {
                            let merk_feature_type = cost_return_on_error_into!(
                                &mut cost,
                                element
                                    .get_feature_type(in_tree_type)
                                    .wrap_with_cost(OperationCost::default())
                            );
                            cost_return_on_error_into!(
                                &mut cost,
                                element.insert_subtree_into_batch_operations(
                                    key_info.get_key_clone(),
                                    grovedb_commitment_tree::EMPTY_COMMITMENT_TREE_STATE_ROOT,
                                    false,
                                    &mut batch_operations,
                                    merk_feature_type,
                                    grove_version,
                                )
                            );
                        }
                        Element::PrivateDocumentStore(_, entry_size, chunk_power, _) => {
                            // A private document store is write-once, so
                            // creating one over an existing element is
                            // ALWAYS rejected — not just under
                            // `InsertIfNotExists` or
                            // `validate_insertion_does_not_override`.
                            //
                            // Without this, a plain `InsertOrReplace` of a
                            // fresh (total_count = 0) store over a populated
                            // one is accepted with default options: the
                            // element resets to empty and re-binds the empty
                            // state root while the old chunk blobs, MMR nodes
                            // and buffer entries stay behind in the subtree's
                            // data namespace. That both leaks storage and
                            // breaks the type's central promise, since a
                            // wholesale overwrite is a delete of every entry.
                            // Replacing a store means deleting it first,
                            // which clears the data namespace.
                            let merk = self.merks.get_mut(path).expect("the Merk is cached");
                            let existing = cost_return_on_error_into!(
                                &mut cost,
                                element.element_at_key_already_exists(
                                    merk,
                                    key_info.get_key_clone().as_slice(),
                                    grove_version,
                                )
                            );
                            if existing {
                                if is_insert_if_not_exists && !error_if_exists {
                                    // `InsertIfNotExists` semantics: not an
                                    // error, just nothing to do.
                                    continue;
                                }
                                return Err(Error::InvalidBatchOperation(
                                    "a PrivateDocumentStore already exists at this key; it is \
                                     append-only and cannot be overwritten \u{2014} delete it \
                                     first, which clears its data namespace",
                                ))
                                .wrap_with_cost(cost);
                            }
                            let merk_feature_type = cost_return_on_error_into!(
                                &mut cost,
                                element
                                    .get_feature_type(in_tree_type)
                                    .wrap_with_cost(OperationCost::default())
                            );
                            // Deriving the empty root performs two blake3
                            // calls — the committed-config hash and the
                            // composite `pds_state` hash — neither of which
                            // the helper can bill, since it returns a bare
                            // array. Charge them here so creating a store
                            // through a batch matches the direct path.
                            cost.hash_node_calls = cost.hash_node_calls.saturating_add(2);
                            cost_return_on_error_into!(
                                &mut cost,
                                element.insert_subtree_into_batch_operations(
                                    key_info.get_key_clone(),
                                    grovedb_private_document_store::empty_private_document_store_state_root(
                                        *entry_size,
                                        *chunk_power,
                                    ),
                                    false,
                                    &mut batch_operations,
                                    merk_feature_type,
                                    grove_version,
                                )
                            );
                        }
                        // Unreachable backstop: unflagged batches reject
                        // bidirectional-reference ops at every entry point,
                        // and under the flag the preprocessor converts them
                        // into `ReplaceBackwardReferenceFamilyMember` (a
                        // reference's node hash needs its resolved end hash,
                        // which this generic path does not carry).
                        Element::BidirectionalReference(..) => {
                            return Err(Error::NotSupported(
                                "BidirectionalReference ops must go through the \
                                 backward-references batch preprocessor"
                                    .to_owned(),
                            ))
                            .wrap_with_cost(cost);
                        }
                        // Backward-references items store the hash of
                        // their serialization with the referrer list
                        // emptied; the preprocessor has already replaced
                        // the caller-supplied referrer list with the
                        // stored one.
                        Element::ItemWithBackwardsReferences(..)
                        | Element::SumItemWithBackwardsReferences(..)
                        | Element::ItemWithSumItemWithBackwardsReferences(..) => {
                            // The same host-tree rules the live
                            // `Element::insert` applies.
                            {
                                use grovedb_merk::element::insert::ElementInsertToStorageExtensions;
                                cost_return_on_error_into!(
                                    &mut cost,
                                    element
                                        .validate_insertable_into(in_tree_type)
                                        .wrap_with_cost(OperationCost::default())
                                );
                            }
                            let merk_feature_type = cost_return_on_error_into!(
                                &mut cost,
                                element
                                    .get_feature_type(in_tree_type)
                                    .wrap_with_cost(OperationCost::default())
                            );
                            if is_insert_if_not_exists
                                || batch_apply_options.validate_insertion_does_not_override
                            {
                                let merk = self.merks.get_mut(path).expect("the Merk is cached");
                                let exists = cost_return_on_error_into!(
                                    &mut cost,
                                    element.element_at_key_already_exists(
                                        merk,
                                        key_info.as_slice(),
                                        grove_version
                                    )
                                );
                                if exists
                                    && (error_if_exists
                                        || batch_apply_options.validate_insertion_does_not_override)
                                {
                                    return Err(Error::InvalidBatchOperation(
                                        "attempting to insert element that already exists",
                                    ))
                                    .wrap_with_cost(cost);
                                }
                                if exists {
                                    // InsertIfNotExists over an existing key
                                    // writes nothing.
                                    continue;
                                }
                            }
                            let serialized = cost_return_on_error_into!(
                                &mut cost,
                                element
                                    .serialize(grove_version)
                                    .wrap_with_cost(OperationCost::default())
                            );
                            // The node value hash is taken over the
                            // serialization with the referrer list emptied.
                            let value_hash = {
                                use grovedb_merk::element::ElementExt;
                                cost_return_on_error_into!(
                                    &mut cost,
                                    element.logical_value_hash(grove_version)
                                )
                            };
                            batch_operations.push((
                                key_info.get_key(),
                                Op::PutWithProvidedValueHash(
                                    serialized,
                                    value_hash,
                                    None,
                                    merk_feature_type,
                                ),
                            ));
                        }
                        Element::Item(..) | Element::SumItem(..) | Element::ItemWithSumItem(..) => {
                            let merk_feature_type = cost_return_on_error_into!(
                                &mut cost,
                                element
                                    .get_feature_type(in_tree_type)
                                    .wrap_with_cost(OperationCost::default())
                            );
                            if is_insert_if_not_exists
                                || batch_apply_options.validate_insertion_does_not_override
                            {
                                let merk = self.merks.get_mut(path).expect("the Merk is cached");

                                let inserted = cost_return_on_error_into!(
                                    &mut cost,
                                    element.insert_if_not_exists_into_batch_operations(
                                        merk,
                                        key_info.get_key(),
                                        &mut batch_operations,
                                        merk_feature_type,
                                        grove_version,
                                    )
                                );
                                if !inserted
                                    && (error_if_exists
                                        || batch_apply_options.validate_insertion_does_not_override)
                                {
                                    return Err(Error::InvalidBatchOperation(
                                        "attempting to insert element that already exists",
                                    ))
                                    .wrap_with_cost(cost);
                                }
                            } else {
                                cost_return_on_error_into!(
                                    &mut cost,
                                    element.insert_into_batch_operations(
                                        key_info.get_key(),
                                        &mut batch_operations,
                                        merk_feature_type,
                                        grove_version,
                                    )
                                );
                            }
                        }
                        // Only a nested wrapper reaches here, and
                        // `reject_backward_references_elements_in_batch`
                        // refuses one before execution.
                        Element::NonCounted(_)
                        | Element::NotSummed(_)
                        | Element::NotCountedOrSummed(_) => {
                            unreachable!("unwrapped above")
                        }
                    }
                }
                GroveOp::RefreshReference {
                    reference_path_type,
                    max_reference_hop,
                    mode,
                    flags,
                    non_counted,
                } => {
                    // Five-way dispatch on the mode variant. Trust
                    // mode is encoded in the variant name — see
                    // `RefreshReferenceMode` for the per-variant
                    // contract.
                    let wrap_if_non_counted = |inner: Element| -> Result<Element, Error> {
                        if non_counted {
                            Element::new_non_counted(inner).map_err(|e| {
                                Error::CorruptedData(format!(
                                    "failed to wrap refreshed reference in NonCounted: {e}"
                                ))
                            })
                        } else {
                            Ok(inner)
                        }
                    };
                    let element = match mode {
                        // ---------- Trusted variants ----------
                        // Build the element from op fields verbatim,
                        // no disk read. If on-disk has a different
                        // variant or wrapper, it gets silently
                        // coerced — caller-asserted shape.
                        RefreshReferenceMode::PlainReferenceTrusted => {
                            let inner =
                                Element::Reference(reference_path_type, max_reference_hop, flags);
                            cost_return_on_error_no_add!(cost, wrap_if_non_counted(inner))
                        }
                        RefreshReferenceMode::SumItemReferenceTrusted(sum) => {
                            let inner = Element::ReferenceWithSumItem(
                                reference_path_type,
                                max_reference_hop,
                                sum,
                                flags,
                            );
                            cost_return_on_error_no_add!(cost, wrap_if_non_counted(inner))
                        }
                        // ---------- Untrusted variants ----------
                        // Read on-disk, cross-check variant +
                        // wrapper, then either write back verbatim
                        // or override the sum.
                        RefreshReferenceMode::PlainReferenceUntrusted
                        | RefreshReferenceMode::SumItemReferenceUntrustedValueUpdate(_)
                        | RefreshReferenceMode::SumItemReferenceUntrustedNoValueUpdate => {
                            let merk = self.merks.get(path).expect("the Merk is cached");
                            let value = cost_return_on_error!(
                                &mut cost,
                                merk.get(
                                    key_info.as_slice(),
                                    true,
                                    Some(Element::value_defined_cost_for_serialized_value),
                                    grove_version
                                )
                                .map(|result_value| result_value
                                    .map_err(Error::MerkError)
                                    .and_then(|maybe_value| maybe_value.ok_or(
                                        Error::InvalidInput(
                                            "trying to refresh a non existing reference",
                                        )
                                    )))
                            );
                            let on_disk = cost_return_on_error_no_add!(
                                cost,
                                Element::deserialize(value.as_slice(), grove_version).map_err(
                                    |e| {
                                        Error::CorruptedData(format!(
                                            "unable to deserialize element: {e}"
                                        ))
                                    }
                                )
                            );
                            if on_disk.is_non_counted() != non_counted {
                                return Err(Error::InvalidInput(
                                    "RefreshReference non_counted flag disagrees with on-disk \
                                     wrapper",
                                ))
                                .wrap_with_cost(cost);
                            }
                            match (mode, on_disk.underlying()) {
                                (
                                    RefreshReferenceMode::PlainReferenceUntrusted,
                                    Element::Reference(..),
                                )
                                | (
                                    RefreshReferenceMode::SumItemReferenceUntrustedNoValueUpdate,
                                    Element::ReferenceWithSumItem(..),
                                ) => on_disk,
                                (
                                    RefreshReferenceMode::SumItemReferenceUntrustedValueUpdate(sum),
                                    Element::ReferenceWithSumItem(
                                        disk_path,
                                        disk_max_hop,
                                        _disk_sum,
                                        disk_flags,
                                    ),
                                ) => {
                                    let rebuilt_inner = Element::ReferenceWithSumItem(
                                        disk_path.clone(),
                                        *disk_max_hop,
                                        sum,
                                        disk_flags.clone(),
                                    );
                                    cost_return_on_error_no_add!(
                                        cost,
                                        wrap_if_non_counted(rebuilt_inner)
                                    )
                                }
                                (RefreshReferenceMode::PlainReferenceUntrusted, _) => {
                                    return Err(Error::InvalidInput(
                                        "RefreshReference PlainReferenceUntrusted applied to \
                                         non-plain-Reference on disk",
                                    ))
                                    .wrap_with_cost(cost);
                                }
                                (
                                    RefreshReferenceMode::SumItemReferenceUntrustedValueUpdate(_),
                                    _,
                                )
                                | (
                                    RefreshReferenceMode::SumItemReferenceUntrustedNoValueUpdate,
                                    _,
                                ) => {
                                    return Err(Error::InvalidInput(
                                        "RefreshReference SumItem-untrusted mode applied to \
                                         non-RefWithSumItem on disk",
                                    ))
                                    .wrap_with_cost(cost);
                                }
                                // Trusted variants are handled in
                                // the outer match and never reach
                                // this point.
                                (
                                    RefreshReferenceMode::PlainReferenceTrusted
                                    | RefreshReferenceMode::SumItemReferenceTrusted(_),
                                    _,
                                ) => unreachable!("trusted modes handled in outer match"),
                            }
                        }
                    };

                    // Mirror the per-merk wrapper invariant enforced
                    // for direct inserts: a NonCounted-wrapped element
                    // may only live in a non-provable count-bearing
                    // parent (`CountTree` or `CountSumTree`). Without
                    // this guard a trusted refresh with
                    // `non_counted=true` could persist a NonCounted
                    // wrapper into a parent that doesn't accept it —
                    // including any `Provable*` count tree where the
                    // count is cryptographically committed.
                    if matches!(in_tree_type, TreeType::PrivateDocumentStore(_)) {
                        return Err(Error::InvalidBatchOperation(
                            "private document stores cannot hold child elements; entries are \
                             appended via the PrivateDocumentStoreInsert operation",
                        ))
                        .wrap_with_cost(cost);
                    }
                    if element.is_non_counted() && !in_tree_type.accepts_non_counted_children() {
                        return Err(Error::InvalidBatchOperation(
                            "RefreshReference with non_counted=true requires a non-provable \
                             count-bearing parent (CountTree or CountSumTree)",
                        ))
                        .wrap_with_cost(cost);
                    }

                    let (path_reference, max_reference_hop) = match element.underlying() {
                        Element::Reference(path, max_hop, _) => (path.clone(), *max_hop),
                        Element::ReferenceWithSumItem(path, max_hop, _, _) => {
                            (path.clone(), *max_hop)
                        }
                        _ => {
                            // Unreachable: branches above always
                            // produce one of these two variants
                            // (possibly NonCounted-wrapped).
                            return Err(Error::InvalidInput(
                                "internal: refresh did not produce a reference variant",
                            ))
                            .wrap_with_cost(cost);
                        }
                    };

                    let merk_feature_type = cost_return_on_error_into!(
                        &mut cost,
                        element
                            .get_feature_type(in_tree_type)
                            .wrap_with_cost(OperationCost::default())
                    );

                    let path_reference = cost_return_on_error_into!(
                        &mut cost,
                        path_from_reference_path_type(
                            path_reference,
                            path,
                            Some(key_info.as_slice())
                        )
                        .wrap_with_cost(OperationCost::default())
                    );
                    if path_reference.is_empty() {
                        return Err(Error::CorruptedReferencePathNotFound(
                            "attempting to refresh an empty reference".to_string(),
                        ))
                        .wrap_with_cost(cost);
                    }

                    let referenced_element_value_hash = cost_return_on_error!(
                        &mut cost,
                        self.follow_reference_get_value_hash(
                            path_reference.as_slice(),
                            ops_by_qualified_paths,
                            max_reference_hop.unwrap_or(MAX_REFERENCE_HOPS as u8),
                            flags_update,
                            split_removal_bytes,
                            &mut HashSet::new(),
                            grove_version
                        )
                    );

                    cost_return_on_error_into!(
                        &mut cost,
                        element.insert_reference_into_batch_operations(
                            key_info.get_key_clone(),
                            referenced_element_value_hash,
                            &mut batch_operations,
                            merk_feature_type,
                            grove_version
                        )
                    );
                }
                GroveOp::Delete | GroveOp::DeleteDontCheckForBackwardsReferences => {
                    cost_return_on_error_into!(
                        &mut cost,
                        Element::delete_into_batch_operations(
                            key_info.get_key(),
                            false,
                            in_tree_type, /* we are in a sum tree, this might or might not be a
                                           * sum item */
                            &mut batch_operations,
                            grove_version
                        )
                    );
                }
                GroveOp::DeleteTree(tree_type, deletion_behavior)
                | GroveOp::DeleteTreeDontCheckForBackwardsReferences(
                    tree_type,
                    deletion_behavior,
                ) => {
                    // CountIndexedTree owns two child Merks (primary +
                    // secondary). The standard DeleteTree path runs
                    // find_subtrees on the primary's prefix and clears
                    // each subtree's storage, but it doesn't know about
                    // the cidx secondary's storage namespace
                    // (Blake3(primary_prefix ‖ 0x01)). The dedicated
                    // post-apply secondary cleanup pass that runs in
                    // apply_batch detects cidx primary deletes by
                    // tree_type and clears the secondary prefix there;
                    // here we just emit the merk-level delete the same
                    // way as for any other tree.
                    //
                    // On V4+ the declared type is a checked claim, not
                    // authority: register the key so the old-value observer
                    // can validate the declaration against the stored
                    // element the merk delete surfaces, and capture the
                    // ACTUAL type for the post-apply cleanup-namespace
                    // classification.
                    if grove_version
                        .grovedb_versions
                        .apply_batch
                        .delete_tree_cleanup_type_source
                        >= 1
                    {
                        pending_delete_tree_checks
                            .insert(key_info.get_key_clone(), (tree_type, deletion_behavior));
                    }
                    cost_return_on_error_into!(
                        &mut cost,
                        Element::delete_into_batch_operations(
                            key_info.get_key(),
                            true,
                            in_tree_type, /* use parent tree type, not the deleted subtree's type */
                            &mut batch_operations,
                            grove_version
                        )
                    );
                }
                GroveOp::ReplaceTreeRootKey {
                    hash,
                    root_key,
                    aggregate_data,
                } => {
                    let merk = self.merks.get(path).expect("the Merk is cached");
                    cost_return_on_error!(
                        &mut cost,
                        crate::update_tree_item_preserve_flag_into_batch_operations(
                            merk,
                            key_info.get_key(),
                            root_key,
                            hash,
                            aggregate_data,
                            &mut batch_operations,
                            grove_version
                        )
                    );
                }
                GroveOp::ReplaceNonMerkTreeRoot { hash, meta } => {
                    // Read existing element to preserve flags (and its
                    // NonCounted wrapper, where the grove version calls for
                    // that).
                    let merk = self.merks.get(path).expect("the Merk is cached");
                    let existing = cost_return_on_error!(
                        &mut cost,
                        crate::get_element_from_subtree(merk, key_info.as_slice(), grove_version)
                    );
                    let existing_non_counted = existing.is_non_counted();
                    let existing_flags = existing.get_flags_owned();

                    let element = meta.to_element(existing_flags);
                    // `meta.to_element` always builds a BARE element, so a
                    // stored `NonCounted(tree)` would come back counted and
                    // change its parent count tree's aggregate — and with it
                    // the root hash. Restore the wrapper if the grove
                    // version calls for it: GROVE_V4+ restores it for every
                    // family, while V1..V3 restore it for
                    // PrivateDocumentStore alone and keep the released
                    // wrapper drop for CommitmentTree / MmrTree /
                    // BulkAppendTree / DenseTree (consensus-gated — see
                    // `rewrap_non_merk_tree_parent_element`). The element
                    // was already read above, so this costs nothing extra.
                    let element = cost_return_on_error_no_add!(
                        cost,
                        GroveDb::rewrap_non_merk_tree_parent_element(
                            element,
                            existing_non_counted,
                            grove_version,
                        )
                    );
                    let merk_feature_type = cost_return_on_error_into_no_add!(
                        cost,
                        element.get_feature_type(in_tree_type)
                    );

                    cost_return_on_error_into!(
                        &mut cost,
                        element.insert_subtree_into_batch_operations(
                            key_info.get_key_clone(),
                            hash,
                            true,
                            &mut batch_operations,
                            merk_feature_type,
                            grove_version
                        )
                    );
                }
                GroveOp::InsertTreeWithRootHash {
                    hash,
                    root_key,
                    flags,
                    aggregate_data,
                    non_counted,
                    not_summed,
                    not_counted_or_summed,
                } => {
                    // Standard Merk trees — infer element from aggregate_data
                    let element = merk_tree_from_aggregate(root_key, flags, aggregate_data);
                    // Re-wrap if the original element was wrapped, so the
                    // on-disk bytes preserve the wrapper and the parent's
                    // aggregate excludes this subtree from the right
                    // dimension. The three flags are mutually exclusive —
                    // set only one during propagation. The `element` here is
                    // a freshly-constructed bare tree built from
                    // `aggregate_data` above, so the conditional wrappers
                    // should never see a pre-existing wrapper input — but
                    // surface a typed error rather than panic if the
                    // invariant is ever violated by a future change.
                    let element = if non_counted {
                        element.into_non_counted().map_err(|_| {
                            Error::CorruptedCodeExecution(
                                "into_non_counted called on a wrapped element during \
                                 InsertTreeWithRootHash propagation",
                            )
                        })
                    } else if not_summed {
                        element.into_not_summed().map_err(|_| {
                            Error::CorruptedCodeExecution(
                                "into_not_summed called on a non-sum-tree or wrapped element \
                                 during InsertTreeWithRootHash propagation",
                            )
                        })
                    } else if not_counted_or_summed {
                        element.into_not_counted_or_summed().map_err(|_| {
                            Error::CorruptedCodeExecution(
                                "into_not_counted_or_summed called on a non-sum-tree or \
                                 wrapped element during InsertTreeWithRootHash propagation",
                            )
                        })
                    } else {
                        Ok(element)
                    };
                    let element = cost_return_on_error_no_add!(cost, element);
                    // A tree the batch created and filled never reached the
                    // insert arm, where the parent's rules for a wrapper are
                    // checked. From V5 it is held to them here; V1..V4 keep
                    // the behaviour they shipped with. The one check covers
                    // every pairing, those with a `CountBigSumTree`, a
                    // `ProvableBigSumTree` or a
                    // `ProvableCountProvableBigSumTree` as the tree or its
                    // parent included: these trees can be created only from
                    // V5, where the slot is on, so they need no condition of
                    // their own.
                    if holds_filled_trees_to_insert_checks {
                        cost_return_on_error_no_add!(
                            cost,
                            filled_tree_insert_checks::check_wrapper_against_parent(
                                &element,
                                in_tree_type,
                            )
                        );
                    }
                    let merk_feature_type = cost_return_on_error_into_no_add!(
                        cost,
                        element.get_feature_type(in_tree_type)
                    );

                    cost_return_on_error_into!(
                        &mut cost,
                        element.insert_subtree_into_batch_operations(
                            key_info.get_key_clone(),
                            hash,
                            false,
                            &mut batch_operations,
                            merk_feature_type,
                            grove_version
                        )
                    );
                }
                GroveOp::InsertNonMerkTree {
                    hash,
                    flags,
                    meta,
                    non_counted,
                    ..
                } => {
                    let element = meta.to_element(flags);
                    // Re-wrap as above for the non-Merk tree path. `element`
                    // is freshly built from `meta.to_element(...)` so it is
                    // never a pre-existing wrapper — surface a typed error
                    // if a future change ever violates that.
                    let element = if non_counted {
                        let wrapped = element.into_non_counted().map_err(|_| {
                            Error::CorruptedCodeExecution(
                                "into_non_counted called on a wrapped element during \
                                 InsertNonMerkTree propagation",
                            )
                        });
                        cost_return_on_error_no_add!(cost, wrapped)
                    } else {
                        element
                    };
                    // As for a Merk tree above.
                    if holds_filled_trees_to_insert_checks {
                        cost_return_on_error_no_add!(
                            cost,
                            filled_tree_insert_checks::check_wrapper_against_parent(
                                &element,
                                in_tree_type,
                            )
                        );
                    }
                    let merk_feature_type = cost_return_on_error_into_no_add!(
                        cost,
                        element.get_feature_type(in_tree_type)
                    );

                    cost_return_on_error_into!(
                        &mut cost,
                        element.insert_subtree_into_batch_operations(
                            key_info.get_key_clone(),
                            hash,
                            false,
                            &mut batch_operations,
                            merk_feature_type,
                            grove_version
                        )
                    );
                }
                GroveOp::CommitmentTreeInsert { .. } => {
                    return Err(Error::InvalidBatchOperation(
                        "CommitmentTreeInsert should have been preprocessed before batch execution",
                    ))
                    .wrap_with_cost(cost);
                }
                GroveOp::MmrTreeAppend { .. } => {
                    return Err(Error::InvalidBatchOperation(
                        "MmrTreeAppend should have been preprocessed before batch execution",
                    ))
                    .wrap_with_cost(cost);
                }
                GroveOp::BulkAppend { .. } => {
                    return Err(Error::InvalidBatchOperation(
                        "BulkAppend should have been preprocessed before batch execution",
                    ))
                    .wrap_with_cost(cost);
                }
                GroveOp::DenseTreeInsert { .. } => {
                    return Err(Error::InvalidBatchOperation(
                        "DenseTreeInsert should have been preprocessed before batch execution",
                    ))
                    .wrap_with_cost(cost);
                }
                GroveOp::PrivateDocumentStoreInsert { .. } => {
                    return Err(Error::InvalidBatchOperation(
                        "PrivateDocumentStoreInsert should have been preprocessed before batch \
                         execution",
                    ))
                    .wrap_with_cost(cost);
                }
                GroveOp::ReplaceAggregateIndexedTreeRootKeys {
                    primary_hash,
                    primary_root_key,
                    primary_aggregate_data,
                    axes,
                } => {
                    // Bubble-up from an indexed primary's level. The `path`
                    // here is the parent merk where the indexed ELEMENT lives;
                    // key_info points at that element. Recompute its
                    // value_hash via H1-A from the primary's new root hash and
                    // the axes' new state — the single axis's root hash for
                    // PCIT/PSIT, the axes digest for PCPSIT.
                    let merk = self.merks.get(path).expect("the Merk is cached");
                    cost_return_on_error!(
                        &mut cost,
                        crate::update_indexed_tree_item_preserve_flag_into_batch_operations(
                            merk,
                            key_info.get_key(),
                            primary_root_key,
                            axes,
                            primary_aggregate_data,
                            primary_hash,
                            &mut batch_operations,
                            grove_version,
                        )
                    );
                }
                GroveOp::InsertAggregateIndexedTreeRootKeys {
                    element,
                    primary_hash,
                    primary_root_key,
                    primary_aggregate_data,
                    axes,
                } => {
                    // Bubble-up from an indexed primary CREATED in this same
                    // batch: there is no stored element to read, so the op
                    // carries it. Build the parent-merk INSERT with the same
                    // H1-A value hash composition the replace arm uses.
                    cost_return_on_error!(
                        &mut cost,
                        crate::insert_indexed_tree_item_into_batch_operations(
                            element,
                            in_tree_type,
                            key_info.get_key(),
                            primary_root_key,
                            axes,
                            primary_aggregate_data,
                            primary_hash,
                            &mut batch_operations,
                            grove_version,
                        )
                    );
                }
            }
        }

        if !level_moves.is_empty() {
            let merk = self.merks.get(path).expect("the Merk is cached");
            let planned = cost_return_on_error!(
                &mut cost,
                move_element::plan_level_moves(merk, path, level_moves, grove_version)
            );
            // A moved reference resolves from its new key as a reference the
            // batch writes does: through no key the batch moves and without
            // closing a cycle. When its path passes a position the batch
            // writes, it commits to the value it reaches there after the
            // batch; otherwise the hash it was stored with still holds, and
            // keeping it leaves the reference as its own write committed it
            // (the batch's hop rules differ from the stored ones for a
            // hop-limited chain).
            let (merk_ops, moved_subtrees) = cost_return_on_error!(
                &mut cost,
                planned.into_ops(|reference| {
                    let mut cost = OperationCost::default();
                    let target = cost_return_on_error_into_no_add!(
                        cost,
                        path_from_reference_path_type(
                            reference.path.clone(),
                            path,
                            Some(reference.new_key.as_slice())
                        )
                    );
                    let mut own_position = path.clone();
                    own_position.push(reference.new_key.clone());
                    let mut visited = HashSet::from([own_position.clone()]);
                    let referenced_value_hash = cost_return_on_error!(
                        &mut cost,
                        self.follow_reference_get_value_hash(
                            target.as_slice(),
                            ops_by_qualified_paths,
                            reference.max_hop.unwrap_or(MAX_REFERENCE_HOPS as u8),
                            flags_update,
                            split_removal_bytes,
                            &mut visited,
                            grove_version,
                        )
                    );
                    // Every hop the follow took is in `visited`. The
                    // reference's own position may hold another move's op,
                    // and a conditional insert that keeps the stored element
                    // writes nothing.
                    let reaches_a_write = visited.iter().any(|hop| {
                        *hop != own_position
                            && ops_by_qualified_paths.contains_key(hop)
                            && !self.kept_by_conditional_insert.contains(hop)
                    });
                    Ok(reaches_a_write.then_some(referenced_value_hash)).wrap_with_cost(cost)
                })
            );
            batch_operations.extend(merk_ops);
            batch_operations.sort_by(|(left, _), (right, _)| left.cmp(right));
            // `validate_move_ops` leaves a move's keys to the moves alone; a
            // second op on one of them would break the Merk batch's contract.
            if batch_operations
                .windows(2)
                .any(|pair| pair[0].0 == pair[1].0)
            {
                return Err(Error::CorruptedCodeExecution(
                    "a moved key met another operation at its level",
                ))
                .wrap_with_cost(cost);
            }
            self.moved_subtrees.extend(moved_subtrees);
        }

        for (key, _) in &batch_operations {
            skipped_insert_keys.remove(key);
        }
        self.skipped_insert_paths
            .extend(skipped_insert_keys.into_iter().map(|key| {
                let mut qualified_path = path.clone();
                qualified_path.push(key);
                qualified_path
            }));

        let merk = self.merks.get_mut(path).expect("the Merk is cached");

        // V4 gate results collected by the old-value observer while the merk
        // apply runs. The observer is infallible, so rejections are stashed
        // here and returned right after the apply — nothing has been
        // committed at that point (the level's writes only live in the
        // pending storage batch, which the caller discards on error).
        let mut old_value_gate_error: Option<Error> = None;
        let mut cidx_overwrite_cleanups: Vec<Vec<Vec<u8>>> = vec![];
        let mut deleted_tree_captures: Vec<(Vec<u8>, TreeType, SubelementsDeletionBehavior)> =
            vec![];
        let mut removed_host_keys: Vec<Vec<u8>> = vec![];
        let mut old_value_observer =
            |key: &[u8], old_value: &[u8], disposition: OldValueDisposition| {
                if old_value_gate_error.is_some() {
                    return;
                }
                if takes_marks
                    && !carried_into_keys.contains(key)
                    && ElementType::from_serialized_value(old_value)
                        .is_ok_and(|element_type| element_type.is_tree())
                {
                    removed_host_keys.push(key.to_vec());
                }
                if !self.backward_references_prepared
                    && batch_maintains_backward_references(grove_version)
                {
                    match Element::deserialize(old_value, grove_version) {
                        Ok(element) => {
                            if element.supports_backward_references() {
                                old_value_gate_error = Some(Error::NotSupported(
                                    "partial batches cannot mutate backward-reference participants; use a full batch".to_owned(),
                                ));
                                return;
                            }
                            // A `DeleteTree` removal is never queued for the
                            // post-apply participant scan: `DeleteChildren`,
                            // `Error` and `Skip` are checked on the cleanup
                            // walk, which decodes the contents anyway, and
                            // `DontCheckWithNoCleanup` declares that the
                            // batch's own deletes, each gated here, emptied
                            // the subtree. Decided from the op this level
                            // applies, so a `DeleteTree` at the same path in
                            // another segment cannot exempt a replacement.
                            let removed_by_delete_tree =
                                matches!(disposition, OldValueDisposition::Deleted)
                                    && pending_delete_tree_checks.contains_key(key);
                            if element.is_any_tree()
                                && !element.uses_non_merk_data_storage()
                                && (matches!(disposition, OldValueDisposition::Deleted)
                                    || pending_overwrite_inspections.contains_key(key))
                                && !removed_by_delete_tree
                            {
                                let mut qualified = path.clone();
                                qualified.push(key.to_vec());
                                // While the element is behind a write that
                                // stopped at its Merk, the root key it names
                                // is the one the Merk had.
                                let root_key_left = match self.stop_points.root_key_left(&qualified)
                                {
                                    Ok(root_key_left) => root_key_left,
                                    Err(error) => {
                                        old_value_gate_error = Some(error);
                                        return;
                                    }
                                };
                                if stop_points::hosts_a_merk_with_a_node(&element, root_key_left) {
                                    // The declaration of the op displacing
                                    // this tree, read off the op this level
                                    // applies so a later op at the same path
                                    // (another segment) cannot speak for it.
                                    let declared =
                                        if dont_check_for_backwards_references_keys.contains(key) {
                                            BackwardsReferences::DontCheck
                                        } else {
                                            BackwardsReferences::Check
                                        };
                                    self.unprepared_subtree_removals.push((qualified, declared));
                                }
                            }
                        }
                        Err(error) => {
                            old_value_gate_error = Some(error.into());
                            return;
                        }
                    }
                }
                match disposition {
                    OldValueDisposition::Replaced => {
                        let Some(new_element) = pending_overwrite_inspections.get(key) else {
                            return;
                        };
                        match indexed_tree::classify_cidx_overwrite(
                            old_value,
                            path,
                            key,
                            new_element,
                            ops_by_qualified_paths,
                            grove_version,
                        ) {
                            Ok(Some(cidx_path)) => cidx_overwrite_cleanups.push(cidx_path),
                            Ok(None) => {}
                            Err(e) => old_value_gate_error = Some(e),
                        }
                    }
                    OldValueDisposition::Deleted => {
                        let Some((declared_tree_type, deletion_behavior)) =
                            pending_delete_tree_checks.get(key)
                        else {
                            return;
                        };
                        let outcome = Element::deserialize(old_value, grove_version)
                            .map_err(|_| {
                                Error::CorruptedData(
                                    "unable to deserialize deleted element".to_string(),
                                )
                            })
                            .and_then(|stored_element| {
                                indexed_tree::validate_delete_tree_type(
                                    &stored_element,
                                    *declared_tree_type,
                                )
                            });
                        match outcome {
                            Ok(actual_tree_type) => deleted_tree_captures.push((
                                key.to_vec(),
                                actual_tree_type,
                                *deletion_behavior,
                            )),
                            Err(e) => old_value_gate_error = Some(e),
                        }
                    }
                }
            };

        cost_return_on_error!(
            &mut cost,
            merk.apply_unchecked_with_old_value_observer::<_, Vec<u8>, _, _, _, _, _, _>(
                &batch_operations,
                &[],
                Some(batch_apply_options.as_merk_options()),
                &|key, value| {
                    just_in_time_value_update::old_specialized_cost(
                        key,
                        value,
                        in_tree_type,
                        grove_version,
                    )
                },
                Some(&Element::value_defined_cost_for_serialized_value),
                &|old_value, new_value| {
                    just_in_time_value_update::new_value_with_old_flags(
                        old_value,
                        new_value,
                        grove_version,
                    )
                },
                &mut |storage_costs, old_value, new_value| {
                    just_in_time_value_update::update_value_flags_based_on_costs(
                        flags_update,
                        storage_costs,
                        old_value,
                        new_value,
                        grove_version,
                    )
                },
                &mut |value, removed_key_bytes, removed_value_bytes| {
                    just_in_time_value_update::section_removal_bytes(
                        split_removal_bytes,
                        value,
                        removed_key_bytes,
                        removed_value_bytes,
                        grove_version,
                    )
                },
                &mut old_value_observer,
                grove_version,
            )
            .map_err(|e| Error::CorruptedData(e.to_string()))
        );

        // Surface any V4 gate rejection the observer recorded. The apply's
        // cost has been charged (the batch fails as a whole, and none of its
        // storage writes commit), which mirrors how every other mid-apply
        // rejection behaves.
        if let Some(gate_error) = old_value_gate_error {
            return Err(gate_error).wrap_with_cost(cost);
        }
        // The referrers of each predicted item were committed to its
        // predicted bytes. A flags callback that answers the apply otherwise
        // (one that is not a pure function of its inputs) would leave them
        // bound to bytes the item does not hold: refuse the batch instead.
        for (key, landed) in predicted_landed_items {
            let stored = cost_return_on_error!(
                &mut cost,
                merk.get(
                    &key,
                    true,
                    Some(&Element::value_defined_cost_for_serialized_value),
                    grove_version,
                )
                .map_err(|e| Error::CorruptedData(e.to_string()))
            );
            let expected = cost_return_on_error_into_no_add!(cost, landed.serialize(grove_version));
            if stored.as_deref() != Some(expected.as_slice()) {
                return Err(Error::JustInTimeElementFlagsClientError(
                    "the flags update callback gave a backward-references item different \
                     flags when the batch was applied than when it was planned; the \
                     callbacks must be deterministic"
                        .to_owned(),
                ))
                .wrap_with_cost(cost);
            }
        }
        self.cidx_overwrite_cleanup_paths
            .extend(cidx_overwrite_cleanups);
        self.removed_hosts
            .extend(removed_host_keys.into_iter().map(|key| {
                let mut qualified_path = path.to_vec();
                qualified_path.push(key);
                qualified_path
            }));
        for (key, actual_tree_type, deletion_behavior) in deleted_tree_captures {
            let mut qualified_path = path.to_vec();
            qualified_path.push(key);
            self.deleted_tree_actual_types.push((
                qualified_path,
                actual_tree_type,
                deletion_behavior,
            ));
        }

        // Post-apply: if this level was a cidx primary, mirror each
        // mutation to the secondary and capture the secondary's
        // post-mirror state into `cidx_secondary_after_apply` so the
        // bubble-up can emit `ReplaceAggregateIndexedTreeRootKeys`.
        if let Some(pre) = indexed_pre_state {
            // Open every configured axis secondary via the closure (it does the
            // parent merk lookup to learn the axes and their current root
            // keys), then mirror each one from the same captured pre-state.
            // A freshly-created indexed primary has no stored element for the
            // opener to read — the batch op that creates it carries the
            // element, so hand it over. `None` for an existing primary keeps
            // the read-from-parent path. Overwrite-with-descendants is
            // rejected in preflight, so an in-batch insert op at this exact
            // path means the element is fresh.
            let fresh_indexed_element = ops_by_qualified_paths
                .get(path)
                .and_then(|op| match op {
                    GroveOp::InsertOrReplace { element } | GroveOp::InsertOrReplaceDontCheckForBackwardsReferences { element }
                    | GroveOp::InsertWithKnownToNotAlreadyExist { element }
                    | GroveOp::InsertIfNotExists { element, .. }
                    | GroveOp::Replace { element } | GroveOp::ReplaceDontCheckForBackwardsReferences { element }
                    | GroveOp::Patch { element, .. } | GroveOp::PatchDontCheckForBackwardsReferences { element, .. }
                        if element.is_indexed_tree() =>
                    {
                        Some(element)
                    }
                    _ => None,
                })
                // The creating op may belong to an earlier segment of a
                // partial batch (see `pending_indexed_elements`).
                .or_else(|| self.pending_indexed_elements.get(path));
            let secondaries = match self.secondary_merks.entry(path.to_vec()) {
                HashMapEntry::Occupied(o) => o.into_mut(),
                HashMapEntry::Vacant(v) => v.insert(cost_return_on_error!(
                    &mut cost,
                    (self.get_secondary_merks_fn)(path, fresh_indexed_element)
                )),
            };
            let primary_merk = self.merks.get(path).expect("the Merk is cached");
            // One post-state read per captured key, shared by every axis: the
            // (count, sum) transitions are axis-independent, only the sort-key
            // encoding differs. Reading inside the per-axis call charged a
            // PCPSIT batch three primary reads per key where one suffices.
            let transitions = cost_return_on_error!(
                &mut cost,
                indexed_tree::read_post_apply_transitions(primary_merk, &pre, grove_version)
            );
            let mut per_axis = Vec::with_capacity(secondaries.len());
            for (axis, secondary_merk) in secondaries.iter_mut() {
                let (sec_hash, sec_root_key, rekey_churn_bytes) = cost_return_on_error!(
                    &mut cost,
                    indexed_tree::apply_indexed_secondary_mirror_post_apply(
                        &transitions,
                        *axis,
                        secondary_merk,
                        grove_version,
                    )
                );
                self.indexed_mirror_rekey_churn_bytes = self
                    .indexed_mirror_rekey_churn_bytes
                    .saturating_add(rekey_churn_bytes);
                per_axis.push((axis.tag(), sec_hash, sec_root_key));
            }
            self.indexed_secondary_after_apply
                .insert(path.to_vec(), per_axis);
        }

        for qualified_path in written_qualified_paths {
            // A reference to a written target hashes the bytes it stores
            // and never reads its prediction again, so the prediction can
            // go. A reference resolved before the write committed to the
            // prediction, so the write must have stored exactly those bytes:
            // refuse the batch otherwise, as for a backward-references item.
            // The read is of the node this pass just wrote and is not
            // charged, so the check changes no cost.
            if let (Some(predicted), Some(key)) = (
                self.predicted_reference_targets.remove(&qualified_path),
                qualified_path.last(),
            ) {
                let merk = self.merks.get_mut(path).expect("the Merk is cached");
                let stored = cost_return_on_error_no_add!(
                    cost,
                    merk.get(
                        key,
                        true,
                        Some(&Element::value_defined_cost_for_serialized_value),
                        grove_version,
                    )
                    .unwrap()
                    .map_err(|e| Error::CorruptedData(e.to_string()))
                );
                if stored.as_deref() != Some(predicted.as_slice()) {
                    return Err(Error::JustInTimeElementFlagsClientError(
                        "a pending item write stored other bytes than the ones predicted \
                         for a reference to it in the same batch; the flags callbacks must \
                         be deterministic"
                            .to_owned(),
                    ))
                    .wrap_with_cost(cost);
                }
            }
            self.written_qualified_paths.insert(qualified_path);
        }
        let merk = self.merks.get_mut(path).expect("the Merk is cached");
        let root = merk
            .root_hash_key_and_aggregate_data()
            .map_err(Error::MerkError);
        // The root Merk has no host, so no element is to name its root: a
        // write that stops is not charged for it (`cost-model.md`, SP3).
        // The walk takes the key of the root from here all the same.
        if path.is_empty() && self.stop_points.stops() {
            return root.unwrap().wrap_with_cost(cost);
        }
        root.add_cost(cost)
    }

    fn get_batch_run_mode(&self) -> BatchRunMode {
        BatchRunMode::Execute
    }
}

/// The Merk tree element an [`GroveOp::InsertTreeWithRootHash`] writes: its
/// type is the one `aggregate_data` names, since the op carries no element.
/// The wrappers the op records are applied by the caller.
#[cfg(feature = "engine_generic")]
pub(in crate::batch) fn merk_tree_from_aggregate(
    root_key: Option<Vec<u8>>,
    flags: Option<ElementFlags>,
    aggregate_data: AggregateData,
) -> Element {
    match aggregate_data {
        AggregateData::NoAggregateData => Element::new_tree_with_flags(root_key, flags),
        AggregateData::Sum(sum_value) => {
            Element::new_sum_tree_with_flags_and_sum_value(root_key, sum_value, flags)
        }
        AggregateData::BigSum(sum_value) => {
            Element::new_big_sum_tree_with_flags_and_sum_value(root_key, sum_value, flags)
        }
        AggregateData::Count(count_value) => {
            Element::new_count_tree_with_flags_and_count_value(root_key, count_value, flags)
        }
        AggregateData::CountAndSum(count_value, sum_value) => {
            Element::new_count_sum_tree_with_flags_and_sum_and_count_value(
                root_key,
                count_value,
                sum_value,
                flags,
            )
        }
        AggregateData::ProvableCount(count_value) => {
            Element::new_provable_count_tree_with_flags_and_count_value(
                root_key,
                count_value,
                flags,
            )
        }
        AggregateData::ProvableCountAndSum(count_value, sum_value) => {
            Element::ProvableCountSumTree(root_key, count_value, sum_value, flags)
        }
        AggregateData::ProvableSum(sum_value) => {
            Element::new_provable_sum_tree_with_flags_and_sum_value(root_key, sum_value, flags)
        }
        AggregateData::ProvableCountAndProvableSum(count_value, sum_value) => {
            Element::new_provable_count_provable_sum_tree_with_flags_and_sum_and_count_value(
                root_key,
                count_value,
                sum_value,
                flags,
            )
        }
        AggregateData::ProvableCountAndProvableBigSum(count_value, sum_value) => {
            Element::new_provable_count_provable_big_sum_tree_with_flags_and_sum_and_count_value(
                root_key,
                count_value,
                sum_value,
                flags,
            )
        }
        AggregateData::CountAndBigSum(count_value, sum_value) => {
            Element::new_count_big_sum_tree_with_flags_and_sum_and_count_value(
                root_key,
                count_value,
                sum_value,
                flags,
            )
        }
        AggregateData::ProvableBigSum(sum_value) => {
            Element::new_provable_big_sum_tree_with_flags_and_sum_value(root_key, sum_value, flags)
        }
    }
}

/// Merge a user-facing insert of `element` at a position whose subtree this
/// batch has already executed with that subtree's propagated root state.
///
/// The element bytes (type, flags, wrapper) come from the user op, the root
/// hash / root key / aggregate from the batch: a Merk tree becomes
/// `InsertTreeWithRootHash`, a non-Merk tree `InsertNonMerkTree`, an indexed
/// primary `InsertAggregateIndexedTreeRootKeys` carrying the per-axis state
/// the mirror just computed. Anything that is not a tree cannot sit above an
/// executed subtree and is refused.
///
/// Used by upward propagation (an in-batch insert of a tree whose children
/// the same batch wrote) and by the partial-batch continuation, where an
/// add-on op from the callback lands on a key whose propagation is still
/// pending (issue #708).
///
/// A Merk aggregate tree is rebuilt at apply from `aggregate_data` alone, so
/// the caller passes the aggregate that names the element's own type: the
/// propagation resolves a level that reports none through
/// [`aggregate_above_level`], and the continuation refuses an add-on whose
/// type the pending aggregate does not name.
#[cfg(feature = "engine_generic")]
pub(in crate::batch) fn insert_op_with_propagated_root(
    element: &Element,
    root_hash: CryptoHash,
    root_key: Option<Vec<u8>>,
    aggregate_data: AggregateData,
    cidx_secondary_state: Option<Vec<(u8, CryptoHash, Option<Vec<u8>>)>>,
) -> Result<GroveOp, Error> {
    // Look through wrappers: a wrapped tree still needs to be converted into
    // the appropriate InsertTreeWithRootHash / InsertNonMerkTree variant.
    // Capture wrapper status so execution can re-wrap the reconstructed
    // element — otherwise the wrapper byte would be silently dropped from
    // storage and the parent's aggregate would include a value it should
    // not. The three wrappers are mutually exclusive (constructors reject
    // nesting), so at most one flag is true here.
    let non_counted = element.is_non_counted();
    let not_summed = element.is_not_summed();
    let not_counted_or_summed = element.is_not_counted_or_summed();
    let element = element.underlying();

    let merk_tree = |flags: &Option<ElementFlags>, aggregate_data: AggregateData| {
        GroveOp::InsertTreeWithRootHash {
            hash: root_hash,
            root_key: root_key.clone(),
            flags: flags.clone(),
            aggregate_data,
            non_counted,
            not_summed,
            not_counted_or_summed,
        }
    };
    // Non-Merk trees are never NotSummed / NotCountedOrSummed — they aren't
    // sum-tree variants.
    let non_merk_tree =
        |flags: &Option<ElementFlags>, meta: NonMerkTreeMeta| GroveOp::InsertNonMerkTree {
            hash: root_hash,
            root_key: root_key.clone(),
            flags: flags.clone(),
            aggregate_data,
            meta,
            non_counted,
        };

    match element {
        // A plain tree carries no aggregate.
        Element::Tree(_, flags) => Ok(merk_tree(flags, AggregateData::NoAggregateData)),
        Element::SumTree(.., flags)
        | Element::BigSumTree(.., flags)
        | Element::CountTree(.., flags)
        | Element::CountSumTree(.., flags)
        | Element::CountBigSumTree(.., flags)
        | Element::ProvableCountTree(.., flags)
        | Element::ProvableCountSumTree(.., flags)
        | Element::ProvableSumTree(.., flags)
        | Element::ProvableBigSumTree(.., flags)
        | Element::ProvableCountProvableSumTree(.., flags)
        | Element::ProvableCountProvableBigSumTree(.., flags) => {
            Ok(merk_tree(flags, aggregate_data))
        }
        Element::CommitmentTree(total_count, chunk_power, flags) => Ok(non_merk_tree(
            flags,
            NonMerkTreeMeta::CommitmentTree {
                total_count: *total_count,
                chunk_power: *chunk_power,
            },
        )),
        Element::PrivateDocumentStore(total_count, entry_size, chunk_power, flags) => {
            Ok(non_merk_tree(
                flags,
                NonMerkTreeMeta::PrivateDocumentStore {
                    total_count: *total_count,
                    entry_size: *entry_size,
                    chunk_power: *chunk_power,
                },
            ))
        }
        Element::MmrTree(mmr_size, flags) => Ok(non_merk_tree(
            flags,
            NonMerkTreeMeta::MmrTree {
                mmr_size: *mmr_size,
            },
        )),
        Element::BulkAppendTree(total_count, chunk_power, flags) => Ok(non_merk_tree(
            flags,
            NonMerkTreeMeta::BulkAppendTree {
                total_count: *total_count,
                chunk_power: *chunk_power,
            },
        )),
        Element::DenseAppendOnlyFixedSizeTree(count, height, flags) => Ok(non_merk_tree(
            flags,
            NonMerkTreeMeta::DenseTree {
                count: *count,
                height: *height,
            },
        )),
        // A freshly-inserted indexed primary needs BOTH primary and secondary
        // root state to propagate via the H1-A composition, and there is no
        // stored element to read — so the op carries the caller's element
        // itself alongside the level's computed state. The per-axis state
        // comes from the mirror this level just ran (the fresh secondaries
        // were opened from the in-batch element).
        Element::ProvableSumIndexedTree(..)
        | Element::ProvableBigSumIndexedTree(..)
        | Element::ProvableCountIndexedTree(..)
        | Element::ProvableCountProvableSumIndexedTree(..)
        | Element::ProvableCountProvableBigSumIndexedTree(..) => {
            if non_counted || not_summed || not_counted_or_summed {
                return Err(Error::InvalidBatchOperation(
                    "indexed-tree elements cannot be wrapped in NonCounted / NotSummed / \
                     NotCountedOrSummed",
                ));
            }
            // The real TreeCache always reports per-axis state for an
            // indexed level; only the worst-case ESTIMATOR cache cannot (its
            // layer information carries no tree type), and estimation never
            // applies the op — the apply arm's empty-axes check guards the
            // real path.
            Ok(GroveOp::InsertAggregateIndexedTreeRootKeys {
                element: element.clone(),
                primary_hash: root_hash,
                primary_root_key: root_key,
                primary_aggregate_data: aggregate_data,
                axes: cidx_secondary_state.unwrap_or_default(),
            })
        }
        _ => Err(Error::InvalidBatchOperation(
            "insertion of element under a non tree",
        )),
    }
}

/// The aggregate a batch stores for `element`, a tree it inserts above a level
/// it ran, which reported `aggregate_data`.
///
/// `GroveOp::InsertTreeWithRootHash` rebuilds the stored element from that
/// aggregate alone, and a level left empty reports
/// `AggregateData::NoAggregateData` whatever tree it belongs to. Selected by
/// `grovedb_versions.apply_batch.tree_insert_above_emptied_level`:
/// [`aggregate_above_level_v0`] (V1..V4) or [`aggregate_above_level_v1`] (V5).
///
/// Not called for `GroveOp::InsertIfNotExists`, whose level's aggregate is
/// used as reported on every version (see the propagation's own arm for it).
#[cfg(feature = "engine_generic")]
fn aggregate_above_level(
    element: &Element,
    aggregate_data: AggregateData,
    grove_version: &GroveVersion,
) -> Result<AggregateData, Error> {
    match grove_version
        .grovedb_versions
        .apply_batch
        .tree_insert_above_emptied_level
    {
        0 => Ok(aggregate_above_level_v0(aggregate_data)),
        1 => Ok(aggregate_above_level_v1(element, aggregate_data)),
        version => Err(GroveVersionError::UnknownVersionMismatch {
            method: "aggregate_above_level".to_string(),
            known_versions: vec![0, 1],
            received: version,
        }
        .into()),
    }
}

/// The reported aggregate, as it is (V1..V4): a batch that inserts a sum tree
/// and leaves it empty stores a plain `Tree`. Frozen.
#[cfg(feature = "engine_generic")]
fn aggregate_above_level_v0(aggregate_data: AggregateData) -> AggregateData {
    aggregate_data
}

/// For a sum or count tree (wrapped or not) above a level that reports no
/// aggregate, the zero aggregate of that tree's own type, so the tree the
/// caller sent is stored (V5). Anything else as reported.
#[cfg(feature = "engine_generic")]
fn aggregate_above_level_v1(element: &Element, aggregate_data: AggregateData) -> AggregateData {
    match (aggregate_data, element.underlying()) {
        (
            AggregateData::NoAggregateData,
            tree @ (Element::SumTree(..)
            | Element::BigSumTree(..)
            | Element::CountTree(..)
            | Element::CountSumTree(..)
            | Element::CountBigSumTree(..)
            | Element::ProvableCountTree(..)
            | Element::ProvableCountSumTree(..)
            | Element::ProvableSumTree(..)
            | Element::ProvableBigSumTree(..)
            | Element::ProvableCountProvableSumTree(..)
            | Element::ProvableCountProvableBigSumTree(..)),
        ) => tree
            .tree_type()
            .map(|tree_type| AggregateData::from(tree_type.empty_tree_feature_type()))
            .unwrap_or(aggregate_data),
        _ => aggregate_data,
    }
}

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
    fn apply_batch_structure<C: TreeCache<F, SR>, F, SR>(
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

        // From grove version 6 the walk of an apply leaves a changed Merk at
        // its stop point, for a finalize to carry from
        // (`docs/lignindb/cost-model.md`, SP1 to SP6).
        let stops = merk_tree_cache.stops_at_stop_points();

        // We will update up the tree
        loop {
            let ops_at_level = match ops_by_level_paths.remove(current_level) {
                Some(ops_at_level) => ops_at_level,
                // A batch that stops has no operation at a level above its
                // stop points, and may have some further up.
                None if stops => OpsByPath::new(),
                // A batch that carries to the root has operations at every
                // level above one it ran.
                None => break,
            };
            for (path, mut ops_at_path) in ops_at_level.into_iter() {
                // The batch carries a Merk itself where it has an operation
                // at the element that hosts it, or at one above: a tree it
                // puts takes the root of what the batch put in it, and one
                // it removes is held to be empty. Any other Merk is left at
                // its stop point, and nothing is added to the level above
                // for it.
                let leaves = stops && !has_an_op_at_a_host_above(&ops_by_qualified_paths, &path);
                if leaves {
                    cost_return_on_error!(
                        &mut cost,
                        merk_tree_cache.leave_appended_trees(&path, &mut ops_at_path)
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

    /// Flat drop never reads the subtree it drops, so it cannot check a
    /// participant claim: on versions that maintain backward references the
    /// op must be the `DeleteTreeDontCheckForBackwardsReferences` twin.
    fn reject_flat_drop_declaring_participants(
        ops: &[QualifiedGroveDbOp],
        grove_version: &GroveVersion,
    ) -> Result<(), Error> {
        if batch_maintains_backward_references(grove_version)
            && ops.iter().any(|op| {
                matches!(
                    op.op,
                    GroveOp::DeleteTree(_, SubelementsDeletionBehavior::DropFlat)
                )
            })
        {
            return Err(Error::NotSupported(
                "flat drop requires DeleteTreeDontCheckForBackwardsReferences; use recursive delete for maintenance"
                    .to_owned(),
            ));
        }
        Ok(())
    }

    /// Family payloads require full-batch planning on V4. Earlier versions
    /// and partial batches reject them because those paths cannot register
    /// their edges or plan cross-subtree reference mutations.
    ///
    /// Also refuses a nested element wrapper at every version, since every
    /// batch entry point (full, partial, partial add-ons) runs this pass
    /// before execution.
    fn reject_backward_references_elements_in_batch(
        ops: &[QualifiedGroveDbOp],
        allow_family: bool,
    ) -> Result<(), Error> {
        for op in ops {
            // The derived write op is internal to the preprocessor; a
            // caller supplying one could install arbitrary value hashes.
            if matches!(op.op, GroveOp::ReplaceBackwardReferenceFamilyMember { .. }) {
                return Err(Error::NotSupported(
                    "ReplaceBackwardReferenceFamilyMember is derived internally and cannot be \
                     supplied in a batch"
                        .to_owned(),
                ));
            }
            let element = match &op.op {
                GroveOp::InsertWithKnownToNotAlreadyExist { element }
                | GroveOp::InsertIfNotExists { element, .. }
                | GroveOp::InsertOrReplace { element }
                | GroveOp::InsertOrReplaceDontCheckForBackwardsReferences { element }
                | GroveOp::Replace { element }
                | GroveOp::ReplaceDontCheckForBackwardsReferences { element }
                | GroveOp::Patch { element, .. }
                | GroveOp::PatchDontCheckForBackwardsReferences { element, .. } => element,
                _ => continue,
            };
            // The checked constructors and both decoders refuse a wrapper
            // inside a wrapper, but `Element` is a public enum, so a caller
            // can build one by hand. Execution and reference following
            // dispatch on `underlying()`, which unwraps one level, and treat
            // a wrapper there as unreachable: a nested one panicked.
            if element.is_wrapped() && element.underlying().is_wrapped() {
                return Err(Error::InvalidBatchOperation(
                    "nested element wrappers (NonCounted / NotSummed / NotCountedOrSummed) are \
                     not allowed",
                ));
            }
            if element.underlying().supports_backward_references() {
                // Never wrapped: the wrappers' constructors refuse the family
                // and deserialization rejects the shape, so a hand-built
                // `NonCounted(family)` must not be written.
                if element.is_wrapped() {
                    return Err(Error::InvalidBatchOperation(
                        "backward-references family elements cannot be wrapped in NonCounted / \
                         NotSummed / NotCountedOrSummed",
                    ));
                }
                if !allow_family {
                    return Err(Error::NotSupported(
                        "backward-references family elements require a full batch on \
                         GROVE_V4+"
                            .to_owned(),
                    ));
                }
            }
        }
        Ok(())
    }

    #[cfg(feature = "estimated_costs")]
    /// Returns the estimated average or worst case cost for an entire batch of
    /// ops
    pub fn estimated_case_operations_for_batch<U: Into<ElementFlagsUpdate>>(
        estimated_costs_type: EstimatedCostsType,
        ops: Vec<QualifiedGroveDbOp>,
        batch_apply_options: Option<BatchApplyOptions>,
        update_element_flags_function: impl FnMut(
            &StorageCost,
            Option<ElementFlags>,
            &mut ElementFlags,
        ) -> Result<U, Error>,
        split_removal_bytes_function: impl FnMut(
            &mut ElementFlags,
            u32, // key removed bytes
            u32, // value removed bytes
        ) -> Result<
            (StorageRemovedBytes, StorageRemovedBytes),
            Error,
        >,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        check_grovedb_v0_with_cost!(
            "estimated_case_operations_for_batch",
            grove_version
                .grovedb_versions
                .apply_batch
                .estimated_case_operations_for_batch
        );
        // The estimators never call the flags update, so it only needs its
        // answer type.
        let update_element_flags_function =
            just_in_time_value_update::flags_update_answers(update_element_flags_function);
        let mut cost = OperationCost::default();

        if ops.is_empty() {
            return Ok(()).wrap_with_cost(cost);
        }
        cost_return_on_error_no_add!(
            cost,
            move_element::refuse_moves(&ops, move_element::ESTIMATED_COSTS_MOVE_REFUSAL)
        );
        match estimated_costs_type {
            EstimatedCostsType::AverageCaseCostsType(estimated_layer_information) => {
                let batch_structure = cost_return_on_error!(
                    &mut cost,
                    BatchStructure::from_ops(
                        ops,
                        update_element_flags_function,
                        split_removal_bytes_function,
                        AverageCaseTreeCacheKnownPaths::new_with_estimated_layer_information(
                            estimated_layer_information
                        ),
                        grove_version
                    )
                );
                cost_return_on_error!(
                    &mut cost,
                    GroveDb::apply_batch_structure(
                        batch_structure,
                        batch_apply_options,
                        grove_version
                    )
                );
            }

            EstimatedCostsType::WorstCaseCostsType(worst_case_layer_information) => {
                let batch_structure = cost_return_on_error!(
                    &mut cost,
                    BatchStructure::from_ops(
                        ops,
                        update_element_flags_function,
                        split_removal_bytes_function,
                        WorstCaseTreeCacheKnownPaths::new_with_worst_case_layer_information(
                            worst_case_layer_information
                        ),
                        grove_version
                    )
                );
                cost_return_on_error!(
                    &mut cost,
                    GroveDb::apply_batch_structure(
                        batch_structure,
                        batch_apply_options,
                        grove_version
                    )
                );
            }
        }

        Ok(()).wrap_with_cost(cost)
    }
}

impl<E: Engine> GroveDb<E> {
    /// Method to propagate updated subtree root hashes up to GroveDB root
    /// If the pause height is set in the batch apply options
    /// Then return the list of leftover operations, together with the live
    /// Merk cache the body ran against so the apply can be continued on it.
    #[allow(clippy::too_many_arguments)]
    fn apply_body<'db, S, F, F2, P>(
        &self,
        backward_references_prepared: bool,
        landed_backward_references_items: backward_references::LandedItems,
        ops: Vec<QualifiedGroveDbOp>,
        batch_apply_options: Option<BatchApplyOptions>,
        update_element_flags_function: impl FnMut(
            &StorageCost,
            Option<ElementFlags>,
            &mut ElementFlags,
        ) -> Result<ElementFlagsUpdate, Error>,
        split_removed_bytes_function: impl FnMut(
            &mut ElementFlags,
            u32, // key removed bytes
            u32, // value removed bytes
        ) -> Result<
            (StorageRemovedBytes, StorageRemovedBytes),
            Error,
        >,
        get_merk_fn: F,
        get_secondary_merks_fn: F2,
        stop_points: P,
        grove_version: &GroveVersion,
    ) -> CostResult<
        (
            Option<OpsByLevelPath>,
            BatchApplyCaptures,
            TreeCacheMerkByPath<S, F, F2, P>,
            BTreeMap<Vec<Vec<u8>>, GroveOp>,
        ),
        Error,
    >
    where
        S: NodeStore<'db>,
        F: FnMut(&[Vec<u8>], bool) -> CostResult<Merk<S>, Error>,
        F2: FnMut(
            &[Vec<u8>],
            Option<&Element>,
        )
            -> CostResult<Vec<(grovedb_element::indexed::IndexAxis, Merk<S>)>, Error>,
        P: StopPoints<S>,
    {
        check_grovedb_v0_with_cost!(
            "apply_body",
            grove_version.grovedb_versions.apply_batch.apply_body
        );
        let mut cost = OperationCost::default();
        let batch_structure = cost_return_on_error!(
            &mut cost,
            BatchStructure::from_ops(
                ops,
                update_element_flags_function,
                split_removed_bytes_function,
                TreeCacheMerkByPath {
                    stop_points,
                    removed_hosts: Vec::new(),
                    backward_references_prepared,
                    landed_backward_references_items,
                    unprepared_subtree_removals: Vec::new(),
                    merks: Default::default(),
                    unused_new_merks: Default::default(),
                    requested_tree_types: Default::default(),
                    skipped_insert_paths: Default::default(),
                    secondary_merks: Default::default(),
                    pending_indexed_elements: Default::default(),
                    get_merk_fn,
                    get_secondary_merks_fn,
                    indexed_secondary_after_apply: Default::default(),
                    cidx_overwrite_cleanup_paths: Default::default(),
                    deleted_tree_actual_types: Default::default(),
                    indexed_mirror_rekey_churn_bytes: 0,
                    moved_subtrees: Vec::new(),
                    moved_positions: Default::default(),
                    kept_by_conditional_insert: HashSet::new(),
                    written_qualified_paths: Default::default(),
                    predicted_reference_targets: Default::default(),
                },
                grove_version
            )
        );
        GroveDb::apply_batch_structure(batch_structure, batch_apply_options, grove_version)
            .add_cost(cost)
    }

    /// Continue a paused `apply_body` on the SAME live Merk cache it ran
    /// against, folding `additional_ops` into its leftover operations and
    /// seeding reference resolution with the paused body's
    /// `ops_by_qualified_paths`, so `additional_ops` references resolve
    /// the initial segment's in-batch targets like one combined batch.
    ///
    /// The cache is what keeps the two segments of a partial batch
    /// coherent (issue #842): every primary and secondary Merk the initial
    /// segment touched is still open here with its pending in-memory state
    /// — including root keys that exist nowhere in storage yet because the
    /// op carrying them is still a leftover — so the continuation applies
    /// on top of that state instead of reopening stale copies from
    /// committed storage and rewriting nodes the initial segment deleted.
    fn continue_partial_apply_body<'db, S, F, F2, P>(
        &self,
        previous_leftover_operations: Option<OpsByLevelPath>,
        mut previous_ops_by_qualified_paths: BTreeMap<Vec<Vec<u8>>, GroveOp>,
        additional_ops: Vec<QualifiedGroveDbOp>,
        batch_apply_options: Option<BatchApplyOptions>,
        update_element_flags_function: impl FnMut(
            &StorageCost,
            Option<ElementFlags>,
            &mut ElementFlags,
        ) -> Result<ElementFlagsUpdate, Error>,
        split_removed_bytes_function: impl FnMut(
            &mut ElementFlags,
            u32, // key removed bytes
            u32, // value removed bytes
        ) -> Result<
            (StorageRemovedBytes, StorageRemovedBytes),
            Error,
        >,
        mut merk_tree_cache: TreeCacheMerkByPath<S, F, F2, P>,
        grove_version: &GroveVersion,
    ) -> CostResult<(Option<OpsByLevelPath>, BatchApplyCaptures), Error>
    where
        S: NodeStore<'db>,
        F: FnMut(&[Vec<u8>], bool) -> CostResult<Merk<S>, Error>,
        F2: FnMut(
            &[Vec<u8>],
            Option<&Element>,
        )
            -> CostResult<Vec<(grovedb_element::indexed::IndexAxis, Merk<S>)>, Error>,
        P: StopPoints<S>,
    {
        check_grovedb_v0_with_cost!(
            "continue_partial_apply_body",
            grove_version
                .grovedb_versions
                .apply_batch
                .continue_partial_apply_body
        );
        // The first segment's conditional insertions may have been skipped.
        // Keep their actual stored values authoritative for references and
        // discard only unused placeholders reserved for the attempted trees.
        // Merks with applied operations still carry live pending state.
        for path in merk_tree_cache.skipped_insert_paths.drain() {
            previous_ops_by_qualified_paths.remove(&path);
            merk_tree_cache.pending_indexed_elements.remove(&path);
            merk_tree_cache.requested_tree_types.remove(&path);
            if merk_tree_cache.unused_new_merks.remove(&path) {
                merk_tree_cache.merks.remove(&path);
            }
        }
        // The additional ops write their targets again, so a reference to one
        // predicts the bytes it stores from what the first segment left, and
        // no prediction made before the continuation still holds.
        for op in &additional_ops {
            if merk_tree_cache.written_qualified_paths.is_empty() {
                break;
            }
            if let Some(key) = &op.key {
                let mut qualified_path = op.path.to_path();
                qualified_path.push(key.get_key_clone());
                merk_tree_cache
                    .written_qualified_paths
                    .remove(&qualified_path);
            }
        }
        merk_tree_cache.predicted_reference_targets.clear();
        let mut cost = OperationCost::default();
        let batch_structure = cost_return_on_error!(
            &mut cost,
            BatchStructure::continue_from_ops(
                previous_leftover_operations,
                Some(previous_ops_by_qualified_paths),
                additional_ops,
                update_element_flags_function,
                split_removed_bytes_function,
                merk_tree_cache,
                grove_version
            )
        );
        // The cache is dropped here: its Merks borrow the storage batch,
        // which the caller drains and consumes next.
        let (leftover, captures, _merk_tree_cache, _ops_by_qualified_paths) = cost_return_on_error!(
            &mut cost,
            GroveDb::apply_batch_structure(batch_structure, batch_apply_options, grove_version)
        );
        Ok((leftover, captures)).wrap_with_cost(cost)
    }

    /// Applies operations on GroveDB one at a time, without batching.
    ///
    /// # Warning -- not atomic
    ///
    /// Unlike [`apply_batch`](Self::apply_batch), this method processes each
    /// operation individually and applies its side-effects to the current
    /// storage context immediately. If an operation in the middle of the list
    /// fails, all preceding operations will have already been applied and
    /// **will not be rolled back** within this method. (Note: when a
    /// `transaction` is supplied, the caller can still roll back the entire
    /// transaction; the non-atomicity refers to the inability to undo
    /// *individual* operations within the list.)
    /// This means:
    ///
    /// * The storage context may be left in a partially-updated state on
    ///   failure.
    /// * Root hashes may differ from the result of applying the same
    ///   operations via `apply_batch`, because batch application propagates
    ///   root hashes in a single pass whereas this method updates trees
    ///   one-by-one.
    ///
    /// Use this method **only** for testing, debugging, or situations where
    /// partial application is explicitly acceptable. For production workloads
    /// that require atomicity, use [`apply_batch`](Self::apply_batch) instead.
    pub fn apply_operations_without_batching<'db>(
        &'db self,
        ops: Vec<QualifiedGroveDbOp>,
        options: Option<BatchApplyOptions>,
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        check_grovedb_v0_with_cost!(
            "apply_operations_without_batching",
            grove_version
                .grovedb_versions
                .apply_batch
                .apply_operations_without_batching
        );
        let mut cost = OperationCost::default();
        for op in ops.into_iter() {
            let declared = op.op.backwards_references();
            match op.op {
                GroveOp::ReplaceBackwardReferenceFamilyMember { .. } => {
                    return Err(Error::NotSupported(
                        "derived backward-references ops cannot be applied without batching"
                            .to_owned(),
                    ))
                    .wrap_with_cost(cost);
                }
                GroveOp::InsertOrReplace { element }
                | GroveOp::InsertOrReplaceDontCheckForBackwardsReferences { element }
                | GroveOp::Replace { element }
                | GroveOp::ReplaceDontCheckForBackwardsReferences { element } => {
                    // TODO: paths in batches is something to think about
                    let path_slices: Vec<&[u8]> =
                        op.path.iterator().map(|p| p.as_slice()).collect();
                    let key = cost_return_on_error_no_add!(
                        cost,
                        op.key
                            .as_ref()
                            .ok_or(Error::InvalidBatchOperation("insert op is missing a key"))
                    );
                    cost_return_on_error!(
                        &mut cost,
                        self.insert(
                            path_slices.as_slice(),
                            key.as_slice(),
                            element.to_owned(),
                            Some(
                                options
                                    .as_ref()
                                    .map(BatchApplyOptions::as_insert_options)
                                    .unwrap_or_default()
                                    .with_backwards_references(declared),
                            ),
                            transaction,
                            grove_version,
                        )
                    );
                }
                GroveOp::InsertWithKnownToNotAlreadyExist { element } => {
                    let path_slices: Vec<&[u8]> =
                        op.path.iterator().map(|p| p.as_slice()).collect();
                    let key = cost_return_on_error_no_add!(
                        cost,
                        op.key.as_ref().ok_or(Error::InvalidBatchOperation(
                            "insert_only_known_to_not_already_exist op is missing a key",
                        ))
                    );
                    cost_return_on_error!(
                        &mut cost,
                        self.insert(
                            path_slices.as_slice(),
                            key.as_slice(),
                            element.to_owned(),
                            Some(
                                options
                                    .as_ref()
                                    .map(BatchApplyOptions::as_insert_options)
                                    .unwrap_or_default()
                                    .with_backwards_references(declared),
                            ),
                            transaction,
                            grove_version,
                        )
                    );
                }
                GroveOp::InsertIfNotExists {
                    element,
                    error_if_exists,
                } => {
                    let path_slices: Vec<&[u8]> =
                        op.path.iterator().map(|p| p.as_slice()).collect();
                    let key = cost_return_on_error_no_add!(
                        cost,
                        op.key.as_ref().ok_or(Error::InvalidBatchOperation(
                            "insert_if_not_exists op is missing a key",
                        ))
                    );
                    if error_if_exists {
                        let mut insert_options = options
                            .as_ref()
                            .map(BatchApplyOptions::as_insert_options)
                            .unwrap_or_default()
                            .with_backwards_references(declared);
                        insert_options.validate_insertion_does_not_override = true;
                        cost_return_on_error!(
                            &mut cost,
                            self.insert(
                                path_slices.as_slice(),
                                key.as_slice(),
                                element.to_owned(),
                                Some(insert_options),
                                transaction,
                                grove_version,
                            )
                        );
                    } else {
                        cost_return_on_error!(
                            &mut cost,
                            self.insert_if_not_exists(
                                path_slices.as_slice(),
                                key.as_slice(),
                                element.to_owned(),
                                transaction,
                                grove_version,
                            )
                        );
                    }
                }
                GroveOp::Delete | GroveOp::DeleteDontCheckForBackwardsReferences => {
                    let path_slices: Vec<&[u8]> =
                        op.path.iterator().map(|p| p.as_slice()).collect();
                    let key = cost_return_on_error_no_add!(
                        cost,
                        op.key
                            .as_ref()
                            .ok_or(Error::InvalidBatchOperation("delete op is missing a key"))
                    );
                    cost_return_on_error!(
                        &mut cost,
                        self.delete(
                            path_slices.as_slice(),
                            key.as_slice(),
                            Some(
                                options
                                    .as_ref()
                                    .map(BatchApplyOptions::as_delete_options)
                                    .unwrap_or_default()
                                    .with_backwards_references(declared),
                            ),
                            transaction,
                            grove_version
                        )
                    );
                }
                GroveOp::DeleteTree(_, subelements_deletion_behavior)
                | GroveOp::DeleteTreeDontCheckForBackwardsReferences(
                    _,
                    subelements_deletion_behavior,
                ) => {
                    let path_slices: Vec<&[u8]> =
                        op.path.iterator().map(|p| p.as_slice()).collect();
                    let key = cost_return_on_error_no_add!(
                        cost,
                        op.key
                            .as_ref()
                            .ok_or(Error::InvalidBatchOperation("delete op is missing a key"))
                    );
                    // DropFlat is its own operation, not a DeleteOptions
                    // mapping: the O(1) flat drop with staged storage
                    // reclamation (issue #848).
                    if matches!(
                        subelements_deletion_behavior,
                        SubelementsDeletionBehavior::DropFlat
                    ) {
                        cost_return_on_error!(
                            &mut cost,
                            self.drop_flat_subtree(
                                path_slices.as_slice(),
                                key.as_slice(),
                                declared,
                                transaction,
                                grove_version
                            )
                        );
                        continue;
                    }
                    // Map the per-op enum to the lower-level DeleteOptions.
                    // DontCheckWithNoCleanup and DeleteChildren both set
                    // allow_deleting_non_empty_trees = true because the
                    // single-op `delete()` already performs recursive child
                    // subtree cleanup when that flag is true.  Skip maps to
                    // allow=false + error=false, which makes `delete()`
                    // silently return Ok(false) for non-empty trees.
                    let delete_options = DeleteOptions {
                        allow_deleting_non_empty_trees: matches!(
                            subelements_deletion_behavior,
                            SubelementsDeletionBehavior::DontCheckWithNoCleanup
                                | SubelementsDeletionBehavior::DeleteChildren
                        ),
                        deleting_non_empty_trees_returns_error: matches!(
                            subelements_deletion_behavior,
                            SubelementsDeletionBehavior::Error
                        ),
                        base_root_storage_is_free: options
                            .as_ref()
                            .is_none_or(|o| o.base_root_storage_is_free),
                        validate_tree_at_path_exists: false,
                        // Same decision as `as_delete_options`: the batch's
                        // opt-in extends to its deletes.
                        backwards_references: declared,
                    };
                    cost_return_on_error!(
                        &mut cost,
                        self.delete(
                            path_slices.as_slice(),
                            key.as_slice(),
                            Some(delete_options),
                            transaction,
                            grove_version
                        )
                    );
                }
                GroveOp::CommitmentTreeInsert {
                    cmx,
                    rho,
                    cv_net,
                    payload,
                } => {
                    let mut path_vec: Vec<Vec<u8>> = op.path.to_path();
                    let key = cost_return_on_error_no_add!(
                        cost,
                        path_vec.pop().ok_or(Error::InvalidBatchOperation(
                            "append op path must include tree key"
                        ))
                    );
                    let path_slices: Vec<&[u8]> = path_vec.iter().map(|p| p.as_slice()).collect();
                    cost_return_on_error!(
                        &mut cost,
                        self.commitment_tree_insert_raw(
                            path_slices.as_slice(),
                            &key,
                            cmx,
                            rho,
                            cv_net,
                            payload.clone(),
                            transaction,
                            grove_version,
                        )
                    );
                }
                GroveOp::MmrTreeAppend { value } => {
                    let mut path_vec: Vec<Vec<u8>> = op.path.to_path();
                    let key = cost_return_on_error_no_add!(
                        cost,
                        path_vec.pop().ok_or(Error::InvalidBatchOperation(
                            "append op path must include tree key"
                        ))
                    );
                    let path_slices: Vec<&[u8]> = path_vec.iter().map(|p| p.as_slice()).collect();
                    cost_return_on_error!(
                        &mut cost,
                        self.mmr_tree_append(
                            path_slices.as_slice(),
                            &key,
                            value.clone(),
                            transaction,
                            grove_version,
                        )
                    );
                }
                GroveOp::BulkAppend { value } => {
                    let mut path_vec: Vec<Vec<u8>> = op.path.to_path();
                    let key = cost_return_on_error_no_add!(
                        cost,
                        path_vec.pop().ok_or(Error::InvalidBatchOperation(
                            "append op path must include tree key"
                        ))
                    );
                    let path_slices: Vec<&[u8]> = path_vec.iter().map(|p| p.as_slice()).collect();
                    cost_return_on_error!(
                        &mut cost,
                        self.bulk_append(
                            path_slices.as_slice(),
                            &key,
                            value.clone(),
                            transaction,
                            grove_version,
                        )
                    );
                }
                GroveOp::PrivateDocumentStoreInsert { entry } => {
                    let mut path_vec: Vec<Vec<u8>> = op.path.to_path();
                    let key = cost_return_on_error_no_add!(
                        cost,
                        path_vec.pop().ok_or(Error::InvalidBatchOperation(
                            "append op path must include tree key"
                        ))
                    );
                    let path_slices: Vec<&[u8]> = path_vec.iter().map(|p| p.as_slice()).collect();
                    cost_return_on_error!(
                        &mut cost,
                        self.private_document_store_insert(
                            path_slices.as_slice(),
                            &key,
                            entry.clone(),
                            transaction,
                            grove_version,
                        )
                    );
                }
                GroveOp::DenseTreeInsert { value } => {
                    let mut path_vec: Vec<Vec<u8>> = op.path.to_path();
                    let key = cost_return_on_error_no_add!(
                        cost,
                        path_vec.pop().ok_or(Error::InvalidBatchOperation(
                            "append op path must include tree key"
                        ))
                    );
                    let path_slices: Vec<&[u8]> = path_vec.iter().map(|p| p.as_slice()).collect();
                    cost_return_on_error!(
                        &mut cost,
                        self.dense_tree_insert(
                            path_slices.as_slice(),
                            &key,
                            value.clone(),
                            transaction,
                            grove_version,
                        )
                    );
                }
                GroveOp::Patch { .. }
                | GroveOp::PatchDontCheckForBackwardsReferences { .. }
                | GroveOp::RefreshReference { .. } => {
                    return Err(Error::NotSupported(
                        "Patch and RefreshReference are batch-only operations".to_string(),
                    ))
                    .wrap_with_cost(cost);
                }
                // A move commits its parent Merk and its storage copy
                // together, so it runs as a batch of one. Like the other
                // arms' converted options it drops the pause height, which
                // only a partial batch accepts.
                GroveOp::Move { new_key } => {
                    cost_return_on_error!(
                        &mut cost,
                        self.apply_batch(
                            vec![QualifiedGroveDbOp {
                                path: op.path.clone(),
                                key: op.key.clone(),
                                op: GroveOp::Move { new_key },
                            }],
                            options.clone().map(|options| BatchApplyOptions {
                                batch_pause_height: None,
                                ..options
                            }),
                            transaction,
                            grove_version,
                        )
                    );
                }
                GroveOp::ReplaceTreeRootKey { .. }
                | GroveOp::InsertTreeWithRootHash { .. }
                | GroveOp::ReplaceNonMerkTreeRoot { .. }
                | GroveOp::InsertNonMerkTree { .. }
                | GroveOp::ReplaceAggregateIndexedTreeRootKeys { .. }
                | GroveOp::InsertAggregateIndexedTreeRootKeys { .. } => {
                    return Err(Error::NotSupported(
                        "internal tree ops not supported in apply_operations_without_batching"
                            .to_string(),
                    ))
                    .wrap_with_cost(cost);
                }
            }
        }
        Ok(()).wrap_with_cost(cost)
    }

    /// Applies batch on GroveDB
    pub fn apply_batch<'db>(
        &'db self,
        ops: Vec<QualifiedGroveDbOp>,
        batch_apply_options: Option<BatchApplyOptions>,
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        check_grovedb_v0_with_cost!(
            "apply_batch",
            grove_version.grovedb_versions.apply_batch.apply_batch
        );
        self.apply_batch_with_element_flags_update(
            ops,
            batch_apply_options,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, key_bytes_to_remove, value_bytes_to_remove| {
                Ok((
                    BasicStorageRemoval(key_bytes_to_remove),
                    BasicStorageRemoval(value_bytes_to_remove),
                ))
            },
            transaction,
            grove_version,
        )
    }

    /// Applies batch on GroveDB
    pub fn apply_partial_batch<'db>(
        &'db self,
        ops: Vec<QualifiedGroveDbOp>,
        batch_apply_options: Option<BatchApplyOptions>,
        cost_based_add_on_operations: impl FnMut(
            &OperationCost,
            &Option<OpsByLevelPath>,
        ) -> Result<Vec<QualifiedGroveDbOp>, Error>,
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        check_grovedb_v0_with_cost!(
            "apply_partial_batch",
            grove_version
                .grovedb_versions
                .apply_batch
                .apply_partial_batch
        );
        self.apply_partial_batch_with_element_flags_update(
            ops,
            batch_apply_options,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, key_bytes_to_remove, value_bytes_to_remove| {
                Ok((
                    BasicStorageRemoval(key_bytes_to_remove),
                    BasicStorageRemoval(value_bytes_to_remove),
                ))
            },
            cost_based_add_on_operations,
            transaction,
            grove_version,
        )
    }

    /// Opens transactional merk at path with given storage batch context.
    /// Returns CostResult.
    pub fn open_batch_transactional_merk_at_path<'a, 'db: 'a, B: AsRef<[u8]>>(
        &'db self,
        storage_batch: &'a E::Batch,
        path: SubtreePath<B>,
        tx: &'a Transaction<'db, E>,
        new_merk: bool,
        grove_version: &GroveVersion,
    ) -> CostResult<Merk<E::Subtree<'a>>, Error> {
        check_grovedb_v0_with_cost!(
            "open_batch_transactional_merk_at_path",
            grove_version
                .grovedb_versions
                .apply_batch
                .open_batch_transactional_merk_at_path
        );
        let mut cost = OperationCost::default();
        cost_return_on_error_no_add!(cost, validate_path_segment_lengths(&path));
        let storage = self
            .db
            .subtree(path.clone(), Some(storage_batch), tx)
            .unwrap_add_cost(&mut cost);

        if let Some((parent_path, parent_key)) = path.derive_parent() {
            if new_merk {
                // TODO: can this be a sum tree
                Ok(Merk::open_empty(
                    storage,
                    MerkType::LayeredMerk,
                    TreeType::NormalTree,
                ))
                .wrap_with_cost(cost)
            } else {
                let model = cost_return_on_error_no_add!(cost, propagation::rules(grove_version));
                let left =
                    cost_return_on_error_no_add!(cost, self.left_at_a_stop(model, &path, tx));
                let named = match left {
                    // While the host of a Merk is behind, the Merk is opened
                    // by what its own boundary names, and its host is not
                    // read (`cost-model.md`, SP2).
                    Some(left) => Some((left.root_key, left.tree_type)),
                    None => {
                        // The read of the host is charged what the rules of
                        // the grove version say: as it is made, or nothing
                        // (SP2).
                        let mut host_read = OperationCost::default();
                        let parent_storage = self
                            .db
                            .subtree(parent_path.clone(), Some(storage_batch), tx)
                            .unwrap_add_cost(&mut host_read);
                        let element =
                            Element::get_from_storage(&parent_storage, parent_key, grove_version)
                                .map_err(|_| {
                                    Error::InvalidPath(format!(
                                        "could not get key for parent of subtree for batch at \
                                         path [{}] for key {}",
                                        parent_path
                                            .to_vec()
                                            .into_iter()
                                            .map(|v| hex_to_ascii(&v))
                                            .join("/"),
                                        hex_to_ascii(parent_key)
                                    ))
                                })
                                .unwrap_add_cost(&mut host_read);
                        cost += model.host_read_at_open(host_read);
                        cost_return_on_error_no_add!(cost, element).root_key_and_tree_type_owned()
                    }
                };
                if let Some((root_key, tree_type)) = named {
                    Merk::open_layered_with_root_key(
                        storage,
                        root_key,
                        tree_type,
                        Some(&Element::value_defined_cost_for_serialized_value),
                        grove_version,
                    )
                    .map_err(|e| {
                        Error::CorruptedData(format!(
                            "cannot open a subtree with given root key: {e}"
                        ))
                    })
                    .add_cost(cost)
                } else {
                    Err(Error::CorruptedPath(
                        "cannot open a subtree as parent exists but is not a tree".to_string(),
                    ))
                    .wrap_with_cost(OperationCost::default())
                }
            }
        } else if new_merk {
            Ok(Merk::open_empty(
                storage,
                MerkType::BaseMerk,
                TreeType::NormalTree,
            ))
            .wrap_with_cost(cost)
        } else {
            Merk::open_base(
                storage,
                TreeType::NormalTree,
                Some(&Element::value_defined_cost_for_serialized_value),
                grove_version,
            )
            .map_err(|e| Error::CorruptedData(format!("cannot open the root subtree: {e}")))
            .add_cost(cost)
        }
    }

    /// SP6: takes the marks at and under each of `removed_hosts`, the
    /// subtrees whose host a batch removed or put another element over.
    /// Called once the batch is applied: the marks the batch left are in
    /// the transaction then, with those of the writes before it.
    fn take_marks_under_removed_hosts(
        &self,
        removed_hosts: &[Vec<Vec<u8>>],
        tx: &Transaction<'_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        let mut cost = OperationCost::default();
        for removed_host in removed_hosts {
            cost_return_on_error!(
                &mut cost,
                propagation::take_marks_under(&self.db, removed_host, tx, grove_version)
            );
        }
        Ok(()).wrap_with_cost(cost)
    }

    /// What the subtree at `path` was left with by a write that stopped at
    /// it, or was given before one: its own boundary names its root then,
    /// and its host may be behind. `None` for a subtree with no boundary,
    /// and on a grove version whose writes carry to the root.
    fn left_at_a_stop<B: AsRef<[u8]>>(
        &self,
        model: PropagationCostModel,
        path: &SubtreePath<B>,
        tx: &Transaction<'_, E>,
    ) -> Result<Option<Left>, Error> {
        if model.carrier() != Carrier::Finalize {
            return Ok(None);
        }
        Ok(propagation::boundary_at(&self.db, &path.to_vec(), tx)?
            .and_then(|boundary| boundary.left))
    }

    /// Like [`open_batch_transactional_merk_at_path`]
    /// (Self::open_batch_transactional_merk_at_path) with `new_merk: false`,
    /// for a caller that has ALREADY read (and paid for) the parent element
    /// at `path`: the open's own parent fetch is skipped so the read is
    /// charged exactly once. Only valid for non-root paths.
    ///
    /// The element says where the root of the Merk is unless the Merk has
    /// a boundary that does: the element is behind then.
    fn open_batch_transactional_merk_with_parent_element<'a, 'db: 'a, B: AsRef<[u8]>>(
        &'db self,
        storage_batch: &'a E::Batch,
        path: SubtreePath<B>,
        tx: &'a Transaction<'db, E>,
        parent_element: Element,
        grove_version: &GroveVersion,
    ) -> CostResult<Merk<E::Subtree<'a>>, Error> {
        let mut cost = OperationCost::default();
        if path.derive_parent().is_none() {
            return Err(Error::CorruptedCodeExecution(
                "open_batch_transactional_merk_with_parent_element requires a non-root path",
            ))
            .wrap_with_cost(cost);
        }
        let model = cost_return_on_error_no_add!(cost, propagation::rules(grove_version));
        let left = cost_return_on_error_no_add!(cost, self.left_at_a_stop(model, &path, tx));
        let storage = self
            .db
            .subtree(path, Some(storage_batch), tx)
            .unwrap_add_cost(&mut cost);
        let named = match left {
            Some(left) => Some((left.root_key, left.tree_type)),
            None => parent_element.root_key_and_tree_type_owned(),
        };
        if let Some((root_key, tree_type)) = named {
            Merk::open_layered_with_root_key(
                storage,
                root_key,
                tree_type,
                Some(&Element::value_defined_cost_for_serialized_value),
                grove_version,
            )
            .map_err(|e| {
                Error::CorruptedData(format!("cannot open a subtree with given root key: {e}"))
            })
            .add_cost(cost)
        } else {
            Err(Error::CorruptedPath(
                "cannot open a subtree as parent exists but is not a tree".to_string(),
            ))
            .wrap_with_cost(cost)
        }
    }

    /// Stage one pending-prefix-drop redo record per captured
    /// `DeleteTree(_, DropFlat)` deletion into `storage_batch`, so the
    /// records commit atomically with the batch (issue #848). The ACTUAL
    /// stored tree type decides whether the record also dooms the per-axis
    /// secondary prefixes. Reclamation happens after the commit, outside
    /// consensus — see `operations::delete::flat_drop`.
    fn stage_flat_drop_records<'a, 'db: 'a>(
        &'db self,
        flat_drop_records: &[(Vec<Vec<u8>>, TreeType)],
        storage_batch: &'a E::Batch,
        tx: &'a Transaction<'db, E>,
        cost: &mut OperationCost,
    ) -> Result<(), Error> {
        for (qualified_path, actual_tree_type) in flat_drop_records {
            let subtree_path: SubtreePath<Vec<u8>> = qualified_path.as_slice().into();
            let doomed_prefixes = crate::operations::delete::flat_drop::doomed_prefixes_for_drop(
                subtree_path,
                actual_tree_type.is_indexed_primary(),
                cost,
            );
            let record = PendingPrefixDropRecord {
                primary_prefix: doomed_prefixes[0],
                path: qualified_path.clone(),
                doomed_prefixes,
            };
            let namespace_ctx = self
                .db
                .subtree_by_prefix(*pending_prefix_drops_namespace(), Some(storage_batch), tx)
                .unwrap_add_cost(cost);
            stage_pending_prefix_drop(&namespace_ctx.meta(), &record)
                .unwrap_add_cost(cost)
                .map_err(Error::StorageError)?;
        }
        Ok(())
    }

    /// Pre-apply scan over a batch's `DeleteTree` ops, shared by
    /// `apply_batch_with_element_flags_update` and
    /// `apply_partial_batch_with_element_flags_update`.
    ///
    /// On V1..V3 this is the released behaviour verbatim: the DECLARED tree
    /// type is taken at face value, driving both the emptiness checks and
    /// the pre-apply classification of cleanup paths.
    ///
    /// On V4+ (`delete_tree_cleanup_type_source >= 1`) cleanup namespaces
    /// must follow the ACTUAL stored type instead — but reading the stored
    /// element here would add a charged read per op, which is exactly what
    /// this gate used to cost. So classification moves to after
    /// `apply_body`, driven by the old element bytes the merk delete
    /// surfaces for free through the old-value observer (which also rejects
    /// declared/stored mismatches involving an indexed tree). The only work
    /// left here is what must happen before the apply: the Error/Skip
    /// emptiness checks. Those already read the stored element on V1..V3 —
    /// directly for declared non-merk types, or inside the child-merk open
    /// for merk types — so V4 does that single read up front, derives the
    /// ACTUAL type from it, and hands the element to the open. Same read
    /// count, same bytes: V4 charges exactly the released cost.
    fn scan_delete_tree_ops<'a, 'db: 'a>(
        &'db self,
        ops: &[QualifiedGroveDbOp],
        storage_batch: &'a E::Batch,
        tx: &'a Transaction<'db, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<DeleteTreePreScan, Error> {
        let mut cost = OperationCost::default();
        let mut scan = DeleteTreePreScan::default();
        let capture_actual_types = grove_version
            .grovedb_versions
            .apply_batch
            .delete_tree_cleanup_type_source
            >= 1;
        for op in ops.iter() {
            if let GroveOp::DeleteTree(tree_type, subelements_deletion_behavior)
            | GroveOp::DeleteTreeDontCheckForBackwardsReferences(
                tree_type,
                subelements_deletion_behavior,
            ) = &op.op
                && let Some(key) = op.key.as_ref()
            {
                let mut child_path = op.path.to_path();
                child_path.push(key.as_slice().to_vec());

                // Capability gate for the flat-drop behavior (issue #848):
                // fails closed on every version whose slot is not the
                // active v1 implementation — V1..V3 hold it at 0.
                if matches!(
                    subelements_deletion_behavior,
                    SubelementsDeletionBehavior::DropFlat
                ) {
                    cost_return_on_error_no_add!(
                        cost,
                        crate::operations::delete::flat_drop::check_flat_drop_enabled(
                            "apply_batch DeleteTree(DropFlat)",
                            grove_version
                                .grovedb_versions
                                .operations
                                .flat_drop
                                .batch_delete_tree_drop_flat,
                        )
                    );
                }

                if capture_actual_types {
                    match subelements_deletion_behavior {
                        SubelementsDeletionBehavior::DontCheckWithNoCleanup
                        | SubelementsDeletionBehavior::DeleteChildren
                        | SubelementsDeletionBehavior::DropFlat => {
                            // Nothing to check pre-apply; cleanup paths come
                            // from the captured actual types after apply.
                        }
                        SubelementsDeletionBehavior::Error | SubelementsDeletionBehavior::Skip => {
                            let parent_path_vec = op.path.to_path();
                            let parent_path: SubtreePath<Vec<u8>> =
                                parent_path_vec.as_slice().into();
                            let parent_storage = self
                                .db
                                .subtree(parent_path, Some(storage_batch), tx)
                                .unwrap_add_cost(&mut cost);
                            let stored_element = cost_return_on_error!(
                                &mut cost,
                                Element::get_from_storage(
                                    &parent_storage,
                                    key.as_slice(),
                                    grove_version,
                                )
                                .map_err(|e| {
                                    Error::CorruptedData(format!(
                                        "unable to get element for delete tree emptiness \
                                         check: {e}"
                                    ))
                                })
                            );
                            let actual_tree_type = cost_return_on_error_no_add!(
                                cost,
                                indexed_tree::validate_delete_tree_type(
                                    &stored_element,
                                    *tree_type
                                )
                            );
                            let is_empty = if actual_tree_type.uses_non_merk_data_storage() {
                                // Non-Merk trees: element-level entry count,
                                // read off the element loaded above. While
                                // that element is behind an append that
                                // stopped at the tree, the tree's boundary
                                // has its counts.
                                let counts_left = cost_return_on_error_no_add!(
                                    cost,
                                    propagation::counts_left(
                                        &self.db,
                                        &child_path,
                                        tx,
                                        grove_version
                                    )
                                );
                                match counts_left {
                                    Some(counts) => counts.count() == 0,
                                    None => stored_element.non_merk_entry_count().unwrap_or(0) == 0,
                                }
                            } else {
                                // Standard Merk trees: use is_empty_tree_except
                                // to account for other delete ops in the same
                                // batch.
                                //
                                // Exclude DeleteTree ops with Skip policy —
                                // those might not execute if their target is
                                // non-empty, so we cannot assume they will
                                // delete their key.
                                let batch_deleted_keys_refs: std::collections::BTreeSet<&[u8]> =
                                    ops.iter()
                                        .filter_map(|other_op| {
                                            other_op.key_always_removed_at(&child_path)
                                        })
                                        .collect();

                                let child_merk = cost_return_on_error!(
                                    &mut cost,
                                    self.open_batch_transactional_merk_with_parent_element(
                                        storage_batch,
                                        child_path.as_slice().into(),
                                        tx,
                                        stored_element,
                                        grove_version,
                                    )
                                );

                                child_merk
                                    .is_empty_tree_except(batch_deleted_keys_refs)
                                    .unwrap_add_cost(&mut cost)
                            };

                            if !is_empty {
                                match subelements_deletion_behavior {
                                    SubelementsDeletionBehavior::Error => {
                                        return Err(Error::DeletingNonEmptyTree(
                                            "trying to do a batch delete operation for a non \
                                             empty tree, but options not allowing this",
                                        ))
                                        .wrap_with_cost(cost);
                                    }
                                    SubelementsDeletionBehavior::Skip => {
                                        scan.skipped_delete_paths.insert(child_path);
                                    }
                                    SubelementsDeletionBehavior::DontCheckWithNoCleanup
                                    | SubelementsDeletionBehavior::DeleteChildren
                                    | SubelementsDeletionBehavior::DropFlat => {
                                        return Err(Error::CorruptedCodeExecution(
                                            "batch delete: DontCheckWithNoCleanup / \
                                             DeleteChildren / DropFlat behaviors are handled \
                                             before the non-empty-tree check and must not \
                                             reach this match arm",
                                        ))
                                        .wrap_with_cost(cost);
                                    }
                                }
                            }
                        }
                    }
                    continue;
                }

                // V1..V3: released behaviour, byte for byte — the declared
                // tree type is taken at face value.
                //
                // Per-op emptiness check based on the
                // SubelementsDeletionBehavior policy.
                match subelements_deletion_behavior {
                    SubelementsDeletionBehavior::DontCheckWithNoCleanup => {
                        // No emptiness check and no post-apply storage cleanup.
                        // The caller guarantees the subtree is already empty.
                        // Cidx still needs the secondary cleared even when
                        // primary cleanup is skipped, because the cidx's
                        // secondary metadata lives in a different
                        // namespace and is invisible to find_subtrees.
                        // is_indexed_primary() (not is_count_indexed_primary):
                        // PSIT and PCPSIT DeleteTree ops must also queue their
                        // primary path for the all-axis secondary sweep below,
                        // otherwise their sum/avg secondary namespaces survive
                        // the DeleteTree. The sweep clears all three axis tags
                        // unconditionally, so this is correct for every variant.
                        if tree_type.is_indexed_primary() {
                            scan.cidx_primary_delete_paths.push(child_path);
                        }
                        continue;
                    }
                    SubelementsDeletionBehavior::DeleteChildren => {
                        // No emptiness check, but still perform post-apply
                        // storage cleanup to remove child subtree storage.
                    }
                    SubelementsDeletionBehavior::DropFlat => {
                        // Unreachable: the capability gate above rejects
                        // DropFlat whenever `batch_delete_tree_drop_flat`
                        // is not active, and every version that activates
                        // it also has `delete_tree_cleanup_type_source >=
                        // 1`, which routes ops through the capture branch
                        // instead of this released V1..V3 path.
                        return Err(Error::CorruptedCodeExecution(
                            "batch delete: DropFlat behavior reached the V1..V3 scan path",
                        ))
                        .wrap_with_cost(cost);
                    }
                    SubelementsDeletionBehavior::Error | SubelementsDeletionBehavior::Skip => {
                        let is_empty = if tree_type.uses_non_merk_data_storage() {
                            // Non-Merk trees: check element-level entry count.
                            let parent_path_vec = op.path.to_path();
                            let parent_path: SubtreePath<Vec<u8>> =
                                parent_path_vec.as_slice().into();
                            let parent_storage = self
                                .db
                                .subtree(parent_path, Some(storage_batch), tx)
                                .unwrap_add_cost(&mut cost);
                            let element = cost_return_on_error!(
                                &mut cost,
                                Element::get_from_storage(
                                    &parent_storage,
                                    key.as_slice(),
                                    grove_version,
                                )
                                .map_err(|e| {
                                    Error::CorruptedData(format!(
                                        "unable to get element for delete tree emptiness \
                                         check: {e}"
                                    ))
                                })
                            );
                            element.non_merk_entry_count().unwrap_or(0) == 0
                        } else {
                            // Standard Merk trees: use is_empty_tree_except to
                            // account for other delete ops in the same batch.
                            //
                            // Exclude DeleteTree ops with Skip policy — those
                            // might not execute if their target is non-empty,
                            // so we cannot assume they will delete their key.
                            let batch_deleted_keys_refs: std::collections::BTreeSet<&[u8]> = ops
                                .iter()
                                .filter_map(|other_op| other_op.key_always_removed_at(&child_path))
                                .collect();

                            let child_merk = cost_return_on_error!(
                                &mut cost,
                                self.open_batch_transactional_merk_at_path(
                                    storage_batch,
                                    child_path.as_slice().into(),
                                    tx,
                                    false,
                                    grove_version,
                                )
                            );

                            child_merk
                                .is_empty_tree_except(batch_deleted_keys_refs)
                                .unwrap_add_cost(&mut cost)
                        };

                        if !is_empty {
                            match subelements_deletion_behavior {
                                SubelementsDeletionBehavior::Error => {
                                    return Err(Error::DeletingNonEmptyTree(
                                        "trying to do a batch delete operation for a non \
                                         empty tree, but options not allowing this",
                                    ))
                                    .wrap_with_cost(cost);
                                }
                                SubelementsDeletionBehavior::Skip => {
                                    scan.skipped_delete_paths.insert(child_path);
                                    continue;
                                }
                                // DontCheckWithNoCleanup / DeleteChildren /
                                // DropFlat never reach the emptiness-check
                                // block above (they either skip the check or
                                // delete children unconditionally). Return a
                                // graceful error rather than panicking if
                                // that invariant is ever broken.
                                SubelementsDeletionBehavior::DontCheckWithNoCleanup
                                | SubelementsDeletionBehavior::DeleteChildren
                                | SubelementsDeletionBehavior::DropFlat => {
                                    return Err(Error::CorruptedCodeExecution(
                                        "batch delete: DontCheckWithNoCleanup / DeleteChildren \
                                         / DropFlat behaviors are handled before the \
                                         non-empty-tree check and must not reach this match \
                                         arm",
                                    ))
                                    .wrap_with_cost(cost);
                                }
                            }
                        }
                    }
                }

                if tree_type.uses_non_merk_data_storage() {
                    scan.non_merk_delete_paths.push(child_path);
                } else {
                    // is_indexed_primary(): PSIT/PCPSIT primaries also need
                    // their path queued for the all-axis secondary sweep.
                    if tree_type.is_indexed_primary() {
                        scan.cidx_primary_delete_paths.push(child_path.clone());
                    }
                    scan.merk_delete_paths.push(child_path);
                }
            }
        }
        Ok(scan).wrap_with_cost(cost)
    }

    /// Applies batch of operations on GroveDB
    ///
    /// `update_element_flags_function` and `split_removal_bytes_function`
    /// run whenever a write replaces a stored value, and may run more than
    /// once for one write. They must be deterministic, answering the same
    /// inputs the same way every time: the batch predicts the bytes a
    /// flagged item will store by consulting the same callbacks before the
    /// apply, wherever something commits to those bytes first.
    ///
    /// - A reference the batch writes or refreshes to an item the batch
    ///   also updates commits to the predicted bytes. Nothing checks them
    ///   after the apply, so a callback that answers the apply differently
    ///   leaves the reference committed to bytes that are never stored.
    /// - Under backward-references maintenance the referrers of a flagged
    ///   backward-references item commit to them, and the batch refuses the
    ///   batch if the apply stores anything else.
    ///
    /// The flags callback answers a `bool` (whether it rewrote the flags) or
    /// an [`ElementFlagsUpdate`]; `AccountAsReplacement` is accepted from grove
    /// version 5, and refused before.
    pub fn apply_batch_with_element_flags_update<'db, U: Into<ElementFlagsUpdate>>(
        &'db self,
        ops: Vec<QualifiedGroveDbOp>,
        batch_apply_options: Option<BatchApplyOptions>,
        update_element_flags_function: impl FnMut(
            &StorageCost,
            Option<ElementFlags>,
            &mut ElementFlags,
        ) -> Result<U, Error>,
        split_removal_bytes_function: impl FnMut(
            &mut ElementFlags,
            u32, // key removed bytes
            u32, // value removed bytes
        ) -> Result<
            (StorageRemovedBytes, StorageRemovedBytes),
            Error,
        >,
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        let replacement_refused = Cell::new(None);
        let update_element_flags_function = just_in_time_value_update::batch_flags_update(
            update_element_flags_function,
            &replacement_refused,
        );
        self.apply_batch_with_batch_flags_update(
            ops,
            batch_apply_options,
            update_element_flags_function,
            split_removal_bytes_function,
            transaction,
            grove_version,
        )
        .map_err(|e| just_in_time_value_update::replacement_refusal_error(e, &replacement_refused))
    }

    /// [`Self::apply_batch_with_element_flags_update`] with the flags
    /// callback as [`just_in_time_value_update::batch_flags_update`] runs it.
    fn apply_batch_with_batch_flags_update<'db>(
        &'db self,
        ops: Vec<QualifiedGroveDbOp>,
        batch_apply_options: Option<BatchApplyOptions>,
        mut update_element_flags_function: impl FnMut(
            &StorageCost,
            Option<ElementFlags>,
            &mut ElementFlags,
        ) -> Result<ElementFlagsUpdate, Error>,
        mut split_removal_bytes_function: impl FnMut(
            &mut ElementFlags,
            u32, // key removed bytes
            u32, // value removed bytes
        ) -> Result<
            (StorageRemovedBytes, StorageRemovedBytes),
            Error,
        >,
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        check_grovedb_v0_with_cost!(
            "apply_batch_with_element_flags_update",
            grove_version
                .grovedb_versions
                .apply_batch
                .apply_batch_with_element_flags_update
        );
        let _storage_removal_version_guard =
            grovedb_costs::storage_cost::removal::use_basic_sectioned_removal_addition_version(
                grove_version
                    .grovedb_versions
                    .storage_costs
                    .add_basic_storage_removal_to_sectioned_storage_removal,
            );
        let mut cost = OperationCost::default();
        let tx = TxRef::new(&self.db, transaction);

        if ops.is_empty() {
            return Ok(()).wrap_with_cost(cost);
        }

        // An ordinary batch must fully propagate. A nonzero
        // `batch_pause_height` would make `apply_body` pause mid-propagation
        // and hand back leftover ancestor ops — which this entry point has
        // no continuation for, so it would commit the paused result and
        // silently discard them, leaving child state inconsistent with
        // retained ancestor commitments (issue #889). Only
        // `apply_partial_batch*` may pause. A pause height of 0 is complete
        // propagation (level 0 is processed, base root key included, before
        // the pause check fires) and stays accepted.
        if batch_apply_options
            .as_ref()
            .and_then(|options| options.batch_pause_height)
            .is_some_and(|pause_height| pause_height > 0)
        {
            return Err(Error::InvalidBatchOperation(
                "a nonzero batch_pause_height is only supported by apply_partial_batch",
            ))
            .wrap_with_cost(cost);
        }

        // Moves are checked whatever the consistency option says: their
        // storage copy relies on these rules.
        cost_return_on_error_no_add!(cost, move_element::validate_move_ops(&ops, grove_version));
        cost_return_on_error_no_add!(
            cost,
            move_element::refuse_moves_beside_marks(&self.db, &ops, tx.as_ref(), grove_version)
        );

        // Check batch operation consistency BEFORE preprocessing so that
        // conflicting ops (e.g., CommitmentTreeInsert + Delete on the same
        // path/key) are caught before any work is done.
        let check_batch_operation_consistency = batch_apply_options
            .as_ref()
            .map(|batch_options| !batch_options.disable_operation_consistency_check)
            .unwrap_or(true);

        if check_batch_operation_consistency {
            let consistency_result = cost_return_on_error_no_add!(
                cost,
                QualifiedGroveDbOp::verify_consistency_of_operations(&ops, grove_version)
            );
            if !consistency_result.is_empty() {
                return Err(Error::InvalidBatchOperation(
                    "batch operations fail consistency checks",
                ))
                .wrap_with_cost(cost);
            }
        }

        // V4 maintains backward references. The prepared Merks carry
        // observations into execution without fetching the nodes twice.
        let backward_references_enabled = batch_maintains_backward_references(grove_version);
        cost_return_on_error_no_add!(
            cost,
            GroveDb::reject_backward_references_elements_in_batch(
                &ops,
                backward_references_enabled
            )
        );
        cost_return_on_error_no_add!(
            cost,
            GroveDb::reject_flat_drop_declaring_participants(&ops, grove_version)
        );
        let storage_batch = E::Batch::default();
        let (ops, prepared_merks, landed_items) = if backward_references_enabled {
            let (ops, prepared_merks, landed_items) = cost_return_on_error!(
                &mut cost,
                backward_references::expand_backward_references_ops(
                    self,
                    tx.as_ref(),
                    &storage_batch,
                    ops,
                    batch_apply_options
                        .as_ref()
                        .map(|options| options.validate_insertion_does_not_override)
                        .unwrap_or_default(),
                    &mut update_element_flags_function,
                    &mut split_removal_bytes_function,
                    grove_version
                )
            );
            // The expansion merges derived mutations into the batch under
            // the M4 conflict rules and errors on everything ambiguous, so
            // the expanded set should always be consistent; this re-check
            // is a backstop against expansion bugs.
            if check_batch_operation_consistency {
                let consistency_result = cost_return_on_error_no_add!(
                    cost,
                    QualifiedGroveDbOp::verify_consistency_of_operations(&ops, grove_version)
                );
                if !consistency_result.is_empty() {
                    return Err(Error::InvalidBatchOperation(
                        "derived backward-references operations conflict with the batch's own \
                         operations",
                    ))
                    .wrap_with_cost(cost);
                }
            }
            // A derived op under a moved key would be overwritten by the
            // move's storage copy.
            cost_return_on_error_no_add!(
                cost,
                move_element::validate_move_ops(&ops, grove_version)
            );
            (ops, prepared_merks, landed_items)
        } else {
            (ops, HashMap::new(), backward_references::LandedItems::new())
        };
        let mut prepared_merks = prepared_merks;

        cost_return_on_error!(
            &mut cost,
            indexed_tree::reject_indexed_overwrite_with_descendants(
                self,
                &ops,
                tx.as_ref(),
                grove_version,
            )
        );

        // Preprocess CommitmentTreeInsert ops: execute Sinsemilla operations
        // then convert to ReplaceTreeRootKey ops
        let ops = cost_return_on_error!(
            &mut cost,
            self.preprocess_commitment_tree_ops(ops, tx.as_ref(), &storage_batch, grove_version)
        );

        // Preprocess MmrTreeAppend ops: execute MMR operations
        // then convert to ReplaceTreeRootKey ops
        let ops = cost_return_on_error!(
            &mut cost,
            self.preprocess_mmr_tree_ops(ops, tx.as_ref(), &storage_batch, grove_version)
        );

        // Preprocess BulkAppend ops: execute bulk append operations
        // then convert to ReplaceTreeRootKey ops
        let ops = cost_return_on_error!(
            &mut cost,
            self.preprocess_bulk_append_ops(ops, tx.as_ref(), &storage_batch, grove_version)
        );

        // Preprocess DenseTreeInsert ops: execute dense tree operations
        // then convert to ReplaceTreeRootKey ops
        let ops = cost_return_on_error!(
            &mut cost,
            self.preprocess_dense_tree_ops(ops, tx.as_ref(), &storage_batch, grove_version)
        );

        // Preprocess PrivateDocumentStoreInsert ops: execute size-validated
        // appends then convert to ReplaceNonMerkTreeRoot ops
        let ops = cost_return_on_error!(
            &mut cost,
            self.preprocess_private_document_store_ops(
                ops,
                tx.as_ref(),
                &storage_batch,
                grove_version
            )
        );

        // Collect paths of subtrees being deleted (so their storage can be
        // cleaned up after apply_body) and run the pre-apply emptiness
        // checks / Skip filtering. On V1..V3 the cleanup lists are filled
        // here from the DECLARED tree types; on V4+ they stay empty and are
        // filled after apply_body from the ACTUAL stored types captured by
        // the merk old-value observer. See `scan_delete_tree_ops`.
        let DeleteTreePreScan {
            mut non_merk_delete_paths,
            mut merk_delete_paths,
            mut cidx_primary_delete_paths,
            skipped_delete_paths,
        } = cost_return_on_error!(
            &mut cost,
            self.scan_delete_tree_ops(&ops, &storage_batch, tx.as_ref(), grove_version)
        );

        // Filter out DeleteTree ops that were skipped due to
        // SubelementsDeletionBehavior::Skip on non-empty trees.
        let ops = if !skipped_delete_paths.is_empty() {
            ops.into_iter()
                .filter(|op| {
                    if let GroveOp::DeleteTree(..)
                    | GroveOp::DeleteTreeDontCheckForBackwardsReferences(..) = &op.op
                        && let Some(key) = op.key.as_ref()
                    {
                        let mut child_path = op.path.to_path();
                        child_path.push(key.as_slice().to_vec());
                        return !skipped_delete_paths.contains(&child_path);
                    }
                    true
                })
                .collect()
        } else {
            ops
        };

        // With the only one difference (if there is a transaction) do the following:
        // 2. If nothing left to do and we were on a non-leaf subtree or we're done with
        //    one subtree and moved to another then add propagation operation to the
        //    operations tree and drop Merk handle;
        // 3. Take Merk from temp subtrees or open a new one with batched storage_cost
        //    context;
        // 4. Apply operation to the Merk;
        // 5. Remove operation from the tree, repeat until there are operations to do;
        // 6. Add root leaves save operation to the batch
        // 7. Apply storage_cost batch
        // The final ops, derived cascades included, account for the
        // participants a recursive removal's cleanup walk may reach.
        let deleted_positions = explicitly_deleted_positions(&ops);
        let stop_points = cost_return_on_error_no_add!(
            cost,
            TransactionStopPoints::new(&self.db, &storage_batch, tx.as_ref(), grove_version)
        );
        let (_leftover, batch_apply_captures, _, _) = cost_return_on_error!(
            &mut cost,
            self.apply_body(
                true,
                landed_items,
                ops,
                batch_apply_options,
                update_element_flags_function,
                split_removal_bytes_function,
                |path, new_merk| {
                    if let Some(merk) = prepared_merks.remove(path)
                        && !new_merk
                    {
                        return Ok(merk).wrap_with_cost(OperationCost::default());
                    }
                    self.open_batch_transactional_merk_at_path(
                        &storage_batch,
                        path.into(),
                        tx.as_ref(),
                        new_merk,
                        grove_version,
                    )
                },
                |primary_path: &[Vec<u8>], fresh_element: Option<&Element>| {
                    let primary_refs: Vec<&[u8]> =
                        primary_path.iter().map(|v| v.as_slice()).collect();
                    let cidx_path: SubtreePath<&[u8]> = primary_refs.as_slice().into();
                    self.open_indexed_secondaries_for_batch(
                        cidx_path,
                        fresh_element,
                        &storage_batch,
                        tx.as_ref(),
                        grove_version,
                    )
                },
                stop_points,
                grove_version
            )
        );

        drop(prepared_merks);

        let BatchApplyCaptures {
            unprepared_subtree_removals: _,
            cidx_overwrite_cleanup_paths,
            deleted_tree_actual_types,
            indexed_mirror_rekey_churn_bytes,
            moved_subtrees,
            removed_hosts,
        } = batch_apply_captures;

        // Copy each moved tree's storage to the prefixes of its new path.
        // The parent Merks already hold the moved elements; this brings what
        // their value hashes commit to along.
        for moved in &moved_subtrees {
            cost_return_on_error!(
                &mut cost,
                self.move_subtree_storage(moved, tx.as_ref(), &storage_batch, grove_version)
            );
        }

        // V4+: fold the `(path, ACTUAL stored type)` pairs captured during
        // the apply into the cleanup lists (no-op on V1..V3, where the
        // captures are empty and the lists were already built pre-apply from
        // the declared types).
        let mut flat_drop_records: Vec<(Vec<Vec<u8>>, TreeType)> = Vec::new();
        classify_captured_delete_trees(
            deleted_tree_actual_types,
            &mut non_merk_delete_paths,
            &mut merk_delete_paths,
            &mut cidx_primary_delete_paths,
            &mut flat_drop_records,
        );

        // Stage flat-drop redo records so they commit atomically with the
        // batch (issue #848); their storage reclaims after the commit.
        cost_return_on_error_no_add!(
            cost,
            self.stage_flat_drop_records(
                &flat_drop_records,
                &storage_batch,
                tx.as_ref(),
                &mut cost,
            )
        );

        // Clean up data storage for deleted non-Merk trees.
        for child_path in &non_merk_delete_paths {
            let child_subtree_path: SubtreePath<Vec<u8>> = child_path.as_slice().into();
            // Clear data namespace for all non-Merk tree types
            let storage = self
                .db
                .subtree(child_subtree_path, Some(&storage_batch), tx.as_ref())
                .unwrap_add_cost(&mut cost);
            cost_return_on_error!(
                &mut cost,
                storage.clear().map_err(|e| {
                    Error::CorruptedData(format!(
                        "unable to clean up non-merk tree data in batch delete: {e}",
                    ))
                })
            );
        }

        // Clean up storage for deleted standard Merk subtrees.
        // The parent key has been removed from the parent Merk by apply_body,
        // but the child subtree's storage (and any nested subtrees) remains.
        // The shared recursive cleanup discovers all nested subtrees via
        // find_subtrees and clears each one's primary namespace AND its
        // per-axis indexed-tree secondary namespaces (issue #888 — a nested
        // indexed primary's secondaries live outside the path-prefix walk),
        // matching the non-batch delete behavior on V4+. V1..V3 retain
        // primary-only recursion because even empty secondary sweeps
        // charge additional costs for ordinary trees.
        //
        // NOTE: find_subtrees reads from the committed transaction state
        // (without the pending storage_batch), so any subtrees *inserted*
        // by this same batch are invisible to it.  This is safe because
        // verify_consistency_of_operations (enabled by default) rejects
        // batches that insert under a path being deleted.  If the caller
        // disables the consistency check, inserts under deleted paths can
        // cause orphaned storage prefixes.  See the doc comment on
        // BatchApplyOptions::disable_operation_consistency_check.
        for child_path in &merk_delete_paths {
            let child_subtree_path: SubtreePath<Vec<u8>> = child_path.as_slice().into();
            cost_return_on_error!(
                &mut cost,
                self.clear_subtree_storage_recursively(
                    &child_subtree_path,
                    tx.as_ref(),
                    &storage_batch,
                    grove_version
                        .grovedb_versions
                        .apply_batch
                        .delete_tree_recursive_secondary_cleanup
                        >= 1,
                    Some(&deleted_positions),
                    "batch delete",
                    grove_version,
                )
            );
        }

        // Indexed-tree secondary cleanup. find_subtrees walks the
        // primary's storage namespace via path-derived prefixes and
        // does not see the per-axis secondaries at
        // Blake3(primary_prefix ‖ axis_tag). Clear all three axis
        // tags unconditionally so the secondary data does not survive
        // a DeleteTree on its primary regardless of which
        // indexed-tree variant the primary was. (Clears on empty
        // namespaces are no-ops, so the sweep is safe.)
        for primary_path in &cidx_primary_delete_paths {
            let cidx_subtree_path: SubtreePath<Vec<u8>> = primary_path.as_slice().into();
            let primary_prefix =
                grovedb_storage::prefix::build_prefix(cidx_subtree_path).unwrap_add_cost(&mut cost);
            for axis in [
                grovedb_element::indexed::IndexAxis::Count,
                grovedb_element::indexed::IndexAxis::Sum,
                grovedb_element::indexed::IndexAxis::Avg,
            ] {
                let secondary_prefix =
                    grovedb_storage::prefix::secondary_prefix_for(&primary_prefix, axis.tag())
                        .unwrap_add_cost(&mut cost);
                let secondary_storage = self
                    .db
                    .subtree_by_prefix(secondary_prefix, Some(&storage_batch), tx.as_ref())
                    .unwrap_add_cost(&mut cost);
                cost_return_on_error!(
                    &mut cost,
                    secondary_storage.clear().map_err(|e| {
                        Error::CorruptedData(format!(
                            "unable to clean up indexed-tree secondary (axis {:?}) storage \
                             in batch delete: {e}",
                            axis
                        ))
                    })
                );
            }
        }

        // Cidx safe-subset OVERWRITE cleanup. When a batch op replaced
        // an existing cidx element with a non-cidx element or an empty
        // cidx, the OLD cidx's primary subtree storage AND secondary
        // namespace must be cleared. Cleanup paths were collected by
        // execute_ops_on_path and surfaced via apply_body's tuple
        // return. Each path is the cidx primary's full path
        // (parent_path + cidx_key).
        for cidx_path in &cidx_overwrite_cleanup_paths {
            let cidx_subtree_path: SubtreePath<Vec<u8>> = cidx_path.as_slice().into();
            // Clear all primary subtree storage recursively (same walk as
            // the DeleteTree cleanup above), sweeping every discovered
            // subtree's per-axis secondary namespaces too — this covers
            // both the replaced cidx's own secondaries (find_subtrees
            // includes the root path itself) and any nested indexed
            // primary inside it (issue #888). Sweeping all three axes is
            // safe: clear on empty is a no-op, so this also works for
            // PCIT-only overwrites (the sum / avg slots are empty).
            cost_return_on_error!(
                &mut cost,
                self.clear_subtree_storage_recursively(
                    &cidx_subtree_path,
                    tx.as_ref(),
                    &storage_batch,
                    true,
                    Some(&deleted_positions),
                    "batch overwrite",
                    grove_version,
                )
            );
        }

        // TODO: compute batch costs
        cost_return_on_error!(
            &mut cost,
            self.db
                .apply_batch(storage_batch, tx.as_ref())
                .map_err(|e| e.into())
        );

        // Rebill mirrored re-key churn as replaced bytes now that the
        // commit has folded every op's storage cost into `cost`.
        reclassify_indexed_mirror_rekey_churn(
            &mut cost.storage_cost,
            indexed_mirror_rekey_churn_bytes,
        );

        cost_return_on_error!(
            &mut cost,
            self.take_marks_under_removed_hosts(&removed_hosts, tx.as_ref(), grove_version)
        );

        // Keep this commented for easy debugging in the future.
        // let issues = self
        //     .visualize_verify_grovedb(Some(tx), true,
        // &Default::default())     .unwrap();
        // if issues.len() > 0 {
        //     println!(
        //         "tx_issues: {}",
        //         issues
        //             .iter()
        //             .map(|(hash, (a, b, c))| format!("{}: {} {} {}",
        // hash, a, b, c))             .collect::<Vec<_>>()
        //             .join(" | ")
        //     );
        // }

        let owns_tx = tx.is_owned();
        cost_return_on_error!(&mut cost, tx.commit_finalized(grove_version));

        // Reclaim flat-drop storage right away when this call owns the
        // just-committed transaction. Best-effort: on failure the redo
        // records persist and the next flush retries (issue #848). When
        // the caller owns the transaction, records stay invisible until
        // the caller commits, and the host flushes afterwards.
        if owns_tx && !flat_drop_records.is_empty() {
            let _ = self.flush_pending_prefix_drops(grove_version);
        }

        Ok(()).wrap_with_cost(cost)
    }

    /// Apply the initial segment, pass its pending cost to the add-on
    /// callback, then apply the continuation before one atomic commit.
    ///
    /// The initial segment pauses at `batch_pause_height` (default: 1).
    /// Cross-segment safety checks are always enforced, even when
    /// `disable_operation_consistency_check` skips per-segment validation.
    ///
    /// The flags callback is answered as in
    /// [`Self::apply_batch_with_element_flags_update`].
    pub fn apply_partial_batch_with_element_flags_update<'db, U: Into<ElementFlagsUpdate>>(
        &'db self,
        ops: Vec<QualifiedGroveDbOp>,
        batch_apply_options: Option<BatchApplyOptions>,
        update_element_flags_function: impl FnMut(
            &StorageCost,
            Option<ElementFlags>,
            &mut ElementFlags,
        ) -> Result<U, Error>,
        split_removal_bytes_function: impl FnMut(
            &mut ElementFlags,
            u32, // key removed bytes
            u32, // value removed bytes
        ) -> Result<
            (StorageRemovedBytes, StorageRemovedBytes),
            Error,
        >,
        add_on_operations: impl FnMut(
            &OperationCost,
            &Option<OpsByLevelPath>,
        ) -> Result<Vec<QualifiedGroveDbOp>, Error>,
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        let replacement_refused = Cell::new(None);
        let update_element_flags_function = just_in_time_value_update::batch_flags_update(
            update_element_flags_function,
            &replacement_refused,
        );
        self.apply_partial_batch_with_batch_flags_update(
            ops,
            batch_apply_options,
            update_element_flags_function,
            split_removal_bytes_function,
            add_on_operations,
            transaction,
            grove_version,
        )
        .map_err(|e| just_in_time_value_update::replacement_refusal_error(e, &replacement_refused))
    }

    /// [`Self::apply_partial_batch_with_element_flags_update`] with the
    /// flags callback as [`just_in_time_value_update::batch_flags_update`]
    /// runs it.
    fn apply_partial_batch_with_batch_flags_update<'db>(
        &'db self,
        ops: Vec<QualifiedGroveDbOp>,
        batch_apply_options: Option<BatchApplyOptions>,
        mut update_element_flags_function: impl FnMut(
            &StorageCost,
            Option<ElementFlags>,
            &mut ElementFlags,
        ) -> Result<ElementFlagsUpdate, Error>,
        mut split_removal_bytes_function: impl FnMut(
            &mut ElementFlags,
            u32, // key removed bytes
            u32, // value removed bytes
        ) -> Result<
            (StorageRemovedBytes, StorageRemovedBytes),
            Error,
        >,
        mut add_on_operations: impl FnMut(
            &OperationCost,
            &Option<OpsByLevelPath>,
        ) -> Result<Vec<QualifiedGroveDbOp>, Error>,
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        check_grovedb_v0_with_cost!(
            "apply_partial_batch_with_element_flags_update",
            grove_version
                .grovedb_versions
                .apply_batch
                .apply_partial_batch_with_element_flags_update
        );
        let _storage_removal_version_guard =
            grovedb_costs::storage_cost::removal::use_basic_sectioned_removal_addition_version(
                grove_version
                    .grovedb_versions
                    .storage_costs
                    .add_basic_storage_removal_to_sectioned_storage_removal,
            );
        let mut cost = OperationCost::default();
        let tx = TxRef::new(&self.db, transaction);

        if ops.is_empty() {
            return Ok(()).wrap_with_cost(cost);
        }

        // Check batch operation consistency BEFORE preprocessing so that
        // conflicting ops (e.g., CommitmentTreeInsert + Delete on the same
        // path/key) are caught before any work is done.
        let check_batch_operation_consistency = batch_apply_options
            .as_ref()
            .map(|batch_options| !batch_options.disable_operation_consistency_check)
            .unwrap_or(true);

        if check_batch_operation_consistency {
            let consistency_result = cost_return_on_error_no_add!(
                cost,
                QualifiedGroveDbOp::verify_consistency_of_operations(&ops, grove_version)
            );
            if !consistency_result.is_empty() {
                return Err(Error::InvalidBatchOperation(
                    "batch operations fail consistency checks",
                ))
                .wrap_with_cost(cost);
            }
        }

        cost_return_on_error_no_add!(
            cost,
            move_element::refuse_moves(&ops, move_element::PARTIAL_BATCH_MOVE_REFUSAL)
        );
        cost_return_on_error_no_add!(
            cost,
            GroveDb::reject_backward_references_elements_in_batch(&ops, false)
        );
        cost_return_on_error_no_add!(
            cost,
            GroveDb::reject_flat_drop_declaring_participants(&ops, grove_version)
        );

        cost_return_on_error!(
            &mut cost,
            indexed_tree::reject_indexed_overwrite_with_descendants(
                self,
                &ops,
                tx.as_ref(),
                grove_version,
            )
        );

        // `E::Batch` collects all operations (preprocessing + apply_body)
        // for a single atomic commit at the end.
        let storage_batch = E::Batch::default();

        // Preprocess CommitmentTreeInsert ops
        let ops = cost_return_on_error!(
            &mut cost,
            self.preprocess_commitment_tree_ops(ops, tx.as_ref(), &storage_batch, grove_version)
        );

        // Preprocess MmrTreeAppend ops
        let ops = cost_return_on_error!(
            &mut cost,
            self.preprocess_mmr_tree_ops(ops, tx.as_ref(), &storage_batch, grove_version)
        );

        // Preprocess BulkAppend ops
        let ops = cost_return_on_error!(
            &mut cost,
            self.preprocess_bulk_append_ops(ops, tx.as_ref(), &storage_batch, grove_version)
        );

        // Preprocess DenseTreeInsert ops
        let ops = cost_return_on_error!(
            &mut cost,
            self.preprocess_dense_tree_ops(ops, tx.as_ref(), &storage_batch, grove_version)
        );

        // Preprocess PrivateDocumentStoreInsert ops: execute size-validated
        // appends then convert to ReplaceNonMerkTreeRoot ops
        let ops = cost_return_on_error!(
            &mut cost,
            self.preprocess_private_document_store_ops(
                ops,
                tx.as_ref(),
                &storage_batch,
                grove_version
            )
        );

        let mut batch_apply_options = batch_apply_options.unwrap_or_default();

        // Collect paths of subtrees being deleted (so their storage can be
        // cleaned up after apply_body) and run the pre-apply emptiness
        // checks / Skip filtering. On V1..V3 the cleanup lists are filled
        // here from the DECLARED tree types; on V4+ they stay empty and are
        // filled after apply_body from the ACTUAL stored types captured by
        // the merk old-value observer. See `scan_delete_tree_ops`.
        let mut deleted_positions = explicitly_deleted_positions(&ops);
        let DeleteTreePreScan {
            mut non_merk_delete_paths,
            mut merk_delete_paths,
            mut cidx_primary_delete_paths,
            skipped_delete_paths,
        } = cost_return_on_error!(
            &mut cost,
            self.scan_delete_tree_ops(&ops, &storage_batch, tx.as_ref(), grove_version)
        );

        // Filter out DeleteTree ops that were skipped due to
        // SubelementsDeletionBehavior::Skip on non-empty trees.
        let ops = if !skipped_delete_paths.is_empty() {
            ops.into_iter()
                .filter(|op| {
                    if let GroveOp::DeleteTree(..)
                    | GroveOp::DeleteTreeDontCheckForBackwardsReferences(..) = &op.op
                        && let Some(key) = op.key.as_ref()
                    {
                        let mut child_path = op.path.to_path();
                        child_path.push(key.as_slice().to_vec());
                        return !skipped_delete_paths.contains(&child_path);
                    }
                    true
                })
                .collect()
        } else {
            ops
        };
        if batch_apply_options.batch_pause_height.is_none() {
            // we default to pausing at the root tree, which is the most common case
            batch_apply_options.batch_pause_height = Some(1);
        }

        // Both segments run against ONE storage batch and ONE live Merk
        // cache (issue #842). The initial segment's writes are only pending
        // in the batch, so a continuation that reopened Merks from the
        // transaction would apply on top of stale trees — re-writing nodes
        // the initial segment deleted (an indexed secondary's old
        // `(count ‖ key)` row came back that way) and opening pause-level
        // Merks at root keys that are still only in the leftover ops. The
        // cache carries every touched Merk, primaries and secondaries, with
        // its pending state into the continuation. Nothing reaches the
        // transaction before the single commit below, so a failing
        // continuation still leaves it untouched.
        //
        // With the only one difference (if there is a transaction) do the following:
        // 2. If nothing left to do and we were on a non-leaf subtree or we're done with
        //    one subtree and moved to another then add propagation operation to the
        //    operations tree and drop Merk handle;
        // 3. Take Merk from temp subtrees or open a new one with batched storage_cost
        //    context;
        // 4. Apply operation to the Merk;
        // 5. Remove operation from the tree, repeat until there are operations to do;
        // 6. Add root leaves save operation to the batch
        // 7. Apply storage_cost batch
        let stop_points = cost_return_on_error_no_add!(
            cost,
            TransactionStopPoints::new(&self.db, &storage_batch, tx.as_ref(), grove_version)
        );
        let (
            left_over_operations,
            partial_captures,
            merk_tree_cache,
            initial_ops_by_qualified_paths,
        ) = cost_return_on_error!(
            &mut cost,
            self.apply_body(
                false,
                backward_references::LandedItems::new(),
                ops,
                Some(batch_apply_options.clone()),
                &mut update_element_flags_function,
                &mut split_removal_bytes_function,
                |path, new_merk| {
                    self.open_batch_transactional_merk_at_path(
                        &storage_batch,
                        path.into(),
                        tx.as_ref(),
                        new_merk,
                        grove_version,
                    )
                },
                |primary_path: &[Vec<u8>], fresh_element: Option<&Element>| {
                    let primary_refs: Vec<&[u8]> =
                        primary_path.iter().map(|v| v.as_slice()).collect();
                    let cidx_path: SubtreePath<&[u8]> = primary_refs.as_slice().into();
                    self.open_indexed_secondaries_for_batch(
                        cidx_path,
                        fresh_element,
                        &storage_batch,
                        tx.as_ref(),
                        grove_version,
                    )
                },
                stop_points,
                grove_version,
            )
        );
        // if we paused at the root height, the left over operations would be to replace
        // a lot of leaf nodes in the root tree

        // Drain the initial segment's pending writes into the write batch
        // so their cost can be reported to the caller. The batch object
        // stays alive (and empty): the cached Merks keep writing into it.
        let mut write_group = E::WriteGroup::default();
        cost_return_on_error!(
            &mut cost,
            self.db
                .settle_batch(&mut write_group, storage_batch.take_pending())
                .map_err(|e| e.into())
        );

        let total_current_costs = cost.clone().add(write_group.pending_cost().clone());

        // todo: estimate root costs

        // at this point we need to send the pending costs back
        // we will get GroveDB a new set of GroveDBOps

        let new_operations = cost_return_on_error_no_add!(
            cost,
            add_on_operations(&total_current_costs, &left_over_operations)
        );
        cost_return_on_error_no_add!(
            cost,
            move_element::refuse_moves(&new_operations, move_element::PARTIAL_BATCH_MOVE_REFUSAL)
        );

        // Validate the add-on operations for consistency. The callback is
        // caller-provided, so the returned operations could contain duplicates,
        // internal-only ops, or inserts under paths being deleted. Apply the
        // same consistency gate used for the initial batch.
        if check_batch_operation_consistency && !new_operations.is_empty() {
            let consistency_result = cost_return_on_error_no_add!(
                cost,
                QualifiedGroveDbOp::verify_consistency_of_operations(
                    &new_operations,
                    grove_version
                )
            );
            if !consistency_result.is_empty() {
                return Err(Error::InvalidBatchOperation(
                    "add-on operations from callback fail consistency checks",
                ))
                .wrap_with_cost(cost);
            }

            // Cross-segment duplicates: an add-on op on a `(path, key)` the
            // initial batch still has a USER op queued for is the same
            // duplicate the in-batch check refuses, just split across the
            // pause. A pending ancestor update (an internal propagation op)
            // is not a duplicate — the continuation composes the add-on
            // with the root state it carries (issue #708).
            if grove_version
                .grovedb_versions
                .apply_batch
                .add_on_op_collision
                >= 1
                && let Some(left_over) = left_over_operations.as_ref()
                && new_operations.iter().any(|op| {
                    op.key.as_ref().is_some_and(|key| {
                        left_over
                            .get(op.path.len())
                            .and_then(|ops_on_level| ops_on_level.get(&op.path))
                            .and_then(|ops_on_path| ops_on_path.get(key))
                            .is_some_and(|pending| !pending.is_pending_ancestor_update())
                    })
                })
            {
                return Err(Error::InvalidBatchOperation(
                    "add-on operation duplicates an operation still pending from the initial \
                     batch",
                ))
                .wrap_with_cost(cost);
            }
        }
        // V4 collisions with pending ancestor updates are composed by the
        // continuation, not destructive overwrites. Validate them before the
        // cross-segment and committed-state preflights so those gates exempt
        // only operations whose pending root state can actually be preserved.
        let mut merged_ancestor_paths = HashSet::new();
        if grove_version
            .grovedb_versions
            .apply_batch
            .add_on_op_collision
            >= 1
            && let Some(left_over) = left_over_operations.as_ref()
        {
            for op in &new_operations {
                if let Some(key) = op.key.as_ref()
                    && let Some(pending) = left_over
                        .get(op.path.len())
                        .and_then(|level| level.get(&op.path))
                        .and_then(|path_ops| path_ops.get(key))
                    && pending.is_pending_ancestor_update()
                {
                    cost_return_on_error_no_add!(
                        cost,
                        batch_structure::merge_add_on_op_over_pending(pending, op.op.clone())
                    );
                    let mut qualified = op.path.to_path();
                    qualified.push(key.get_key_clone());
                    merged_ancestor_paths.insert(qualified);
                }
            }
        }
        let is_merged_ancestor = |op: &QualifiedGroveDbOp| {
            op.key.as_ref().is_some_and(|key| {
                let mut qualified = op.path.to_path();
                qualified.push(key.get_key_clone());
                merged_ancestor_paths.contains(&qualified)
            })
        };
        let overwrite_preflight_ops: Vec<_> = new_operations
            .iter()
            .filter(|op| !is_merged_ancestor(op))
            .cloned()
            .collect();

        // Cross-segment safety is mandatory even when callers disable
        // per-segment consistency checks: the live cache cannot make these
        // operation combinations coherent. Build from the initial op map
        // after execution so skipped conditional insertions add no footprint.
        let initial_segment_footprint = InitialSegmentFootprint::from_ops(
            &initial_ops_by_qualified_paths,
            &merk_tree_cache.skipped_insert_paths,
        );
        cost_return_on_error_no_add!(
            cost,
            initial_segment_footprint.verify_add_on_ops(&new_operations, &merged_ancestor_paths)
        );
        // A continuation write under an indexed primary the initial segment
        // safe-subset-OVERWROTE would land in the very storage prefixes the
        // post-apply sweep below clears (the old element's primary subtree
        // and secondary namespaces). The ordinary batch refuses this shape
        // in one batch for the same reason — see the NotSupported arm of
        // `reject_indexed_overwrite_with_descendants` — so refuse it here
        // before the continuation applies. `cidx_overwrite_cleanup_paths`
        // is exactly the list of primaries the initial segment overwrote.
        for op in &new_operations {
            let path = op.path.to_path();
            if partial_captures
                .cidx_overwrite_cleanup_paths
                .iter()
                .any(|overwritten| path.starts_with(overwritten))
            {
                return Err(Error::InvalidBatchOperation(
                    "add-on operation writes under an indexed tree the initial segment \
                     overwrote; the old element's storage is swept at commit and would \
                     clear the new writes",
                ))
                .wrap_with_cost(cost);
            }
        }
        // Add-on ops get the same indexed-overwrite preflight as the initial
        // batch. It reads committed state, so it covers committed
        // descendants; descendants the initial segment wrote are covered by
        // the cross-segment gate above.
        cost_return_on_error!(
            &mut cost,
            indexed_tree::reject_indexed_overwrite_with_descendants(
                self,
                &overwrite_preflight_ops,
                tx.as_ref(),
                grove_version,
            )
        );

        // The callback is caller-provided, so add-on ops get the same
        // backward-references gate the initial ops got — otherwise an op
        // carrying the family would only fail deep inside execution.
        cost_return_on_error_no_add!(
            cost,
            GroveDb::reject_backward_references_elements_in_batch(&new_operations, false)
        );
        cost_return_on_error_no_add!(
            cost,
            GroveDb::reject_flat_drop_declaring_participants(&new_operations, grove_version)
        );

        // Add-on typed appends (CommitmentTreeInsert, MmrTreeAppend,
        // BulkAppend, DenseTreeInsert, PrivateDocumentStoreInsert) get the
        // same preprocessing as the initial segment (issue #895): without
        // it they are keyless, so ordinary batch construction either drops
        // them silently (V1..V3) or execution refuses them loudly.
        // Preprocessing reads committed state, which is coherent here
        // because the cross-segment gate above refused any append whose
        // target tree the initial segment appended into, created, replaced,
        // or deleted.
        let new_operations = cost_return_on_error!(
            &mut cost,
            self.preprocess_commitment_tree_ops(
                new_operations,
                tx.as_ref(),
                &storage_batch,
                grove_version
            )
        );
        let new_operations = cost_return_on_error!(
            &mut cost,
            self.preprocess_mmr_tree_ops(
                new_operations,
                tx.as_ref(),
                &storage_batch,
                grove_version
            )
        );
        let new_operations = cost_return_on_error!(
            &mut cost,
            self.preprocess_bulk_append_ops(
                new_operations,
                tx.as_ref(),
                &storage_batch,
                grove_version
            )
        );
        let new_operations = cost_return_on_error!(
            &mut cost,
            self.preprocess_dense_tree_ops(
                new_operations,
                tx.as_ref(),
                &storage_batch,
                grove_version
            )
        );
        let new_operations = cost_return_on_error!(
            &mut cost,
            self.preprocess_private_document_store_ops(
                new_operations,
                tx.as_ref(),
                &storage_batch,
                grove_version
            )
        );

        // Add-on DeleteTree ops get the same SubelementsDeletionBehavior
        // preflight as the initial segment (issue #709): the emptiness
        // check behind Error / Skip, Skip filtering, and the cleanup
        // path / behavior collection the post-apply passes below run on.
        // The scan reads committed state. The cross-segment gate refuses
        // deletes of initial-segment writes except for validated ancestor
        // collisions, whose pending emptiness takes precedence below.
        // A colliding delete was checked against the pending child root,
        // which may now be empty even though committed storage is populated.
        // Bypass only the stale emptiness read; retain capability/type checks
        // and register the caller's actual cleanup behavior below.
        let delete_preflight_ops: Vec<_> = new_operations
            .iter()
            .cloned()
            .map(|mut op| {
                if is_merged_ancestor(&op)
                    && let GroveOp::DeleteTree(_, behavior)
                    | GroveOp::DeleteTreeDontCheckForBackwardsReferences(_, behavior) =
                        &mut op.op
                    && matches!(
                        behavior,
                        SubelementsDeletionBehavior::Error | SubelementsDeletionBehavior::Skip
                    )
                {
                    *behavior = SubelementsDeletionBehavior::DontCheckWithNoCleanup;
                }
                op
            })
            .collect();
        let DeleteTreePreScan {
            non_merk_delete_paths: add_on_non_merk_delete_paths,
            merk_delete_paths: add_on_merk_delete_paths,
            cidx_primary_delete_paths: add_on_cidx_primary_delete_paths,
            skipped_delete_paths: add_on_skipped_delete_paths,
        } = cost_return_on_error!(
            &mut cost,
            self.scan_delete_tree_ops(
                &delete_preflight_ops,
                &storage_batch,
                tx.as_ref(),
                grove_version
            )
        );
        non_merk_delete_paths.extend(add_on_non_merk_delete_paths);
        merk_delete_paths.extend(add_on_merk_delete_paths);
        cidx_primary_delete_paths.extend(add_on_cidx_primary_delete_paths);

        // Filter out add-on DeleteTree ops skipped by
        // SubelementsDeletionBehavior::Skip on non-empty trees, exactly
        // like the initial segment's filtering above.
        let new_operations = if !add_on_skipped_delete_paths.is_empty() {
            new_operations
                .into_iter()
                .filter(|op| {
                    if let GroveOp::DeleteTree(..)
                    | GroveOp::DeleteTreeDontCheckForBackwardsReferences(..) = &op.op
                        && let Some(key) = op.key.as_ref()
                    {
                        let mut child_path = op.path.to_path();
                        child_path.push(key.as_slice().to_vec());
                        return !add_on_skipped_delete_paths.contains(&child_path);
                    }
                    true
                })
                .collect()
        } else {
            new_operations
        };
        // Only executed add-on deletes account for participants under a
        // removed subtree.
        deleted_positions.extend(explicitly_deleted_positions(&new_operations));

        // we are trying to finalize
        batch_apply_options.batch_pause_height = None;

        let (_leftover_unused, continue_captures) = cost_return_on_error!(
            &mut cost,
            self.continue_partial_apply_body(
                left_over_operations,
                initial_ops_by_qualified_paths,
                new_operations,
                Some(batch_apply_options),
                update_element_flags_function,
                split_removal_bytes_function,
                merk_tree_cache,
                grove_version
            )
        );

        let BatchApplyCaptures {
            unprepared_subtree_removals: partial_subtree_removals,
            cidx_overwrite_cleanup_paths: partial_cidx_overwrite_cleanup_paths,
            deleted_tree_actual_types: partial_deleted_tree_actual_types,
            indexed_mirror_rekey_churn_bytes: partial_rekey_churn_bytes,
            // Partial batches refuse moves up front.
            moved_subtrees: _,
            mut removed_hosts,
        } = partial_captures;
        let BatchApplyCaptures {
            unprepared_subtree_removals: continue_subtree_removals,
            cidx_overwrite_cleanup_paths: continue_cidx_overwrite_cleanup_paths,
            deleted_tree_actual_types: continue_deleted_tree_actual_types,
            indexed_mirror_rekey_churn_bytes: continue_rekey_churn_bytes,
            moved_subtrees: _,
            removed_hosts: continue_removed_hosts,
        } = continue_captures;
        removed_hosts.extend(continue_removed_hosts);

        // A removed subtree whose contents nothing in this batch reads is
        // scanned for participants before commit when its op declares there
        // may be some: a tree replacement or a `Delete` of a populated tree.
        // `DeleteTree` removals are not in this list (the observer keys that
        // on the op it applies): `DeleteChildren`, `Error` and `Skip` are
        // checked on the cleanup walk below, which already decodes the
        // contents, and `DontCheckWithNoCleanup` declares that the batch's
        // own deletes, each gated by the observer, emptied the subtree.
        for (path, declared) in partial_subtree_removals
            .into_iter()
            .chain(continue_subtree_removals)
        {
            if !declared.should_check() {
                continue;
            }
            if !cost_return_on_error!(
                &mut cost,
                self.backward_reference_participants(&path, tx.as_ref(), grove_version)
            )
            .is_empty()
            {
                return Err(Error::NotSupported("partial batches cannot remove subtrees containing backward-reference participants; use a full batch or live delete".to_owned())).wrap_with_cost(cost);
            }
        }

        // V4+: fold captures from BOTH applies into the cleanup lists
        // (no-op on V1..V3). The overwrite-cleanup paths are unioned below.
        let mut flat_drop_records: Vec<(Vec<Vec<u8>>, TreeType)> = Vec::new();
        classify_captured_delete_trees(
            partial_deleted_tree_actual_types
                .into_iter()
                .chain(continue_deleted_tree_actual_types)
                .collect(),
            &mut non_merk_delete_paths,
            &mut merk_delete_paths,
            &mut cidx_primary_delete_paths,
            &mut flat_drop_records,
        );

        // Stage flat-drop redo records so they commit atomically with the
        // batch (issue #848); their storage reclaims after the commit.
        cost_return_on_error_no_add!(
            cost,
            self.stage_flat_drop_records(
                &flat_drop_records,
                &storage_batch,
                tx.as_ref(),
                &mut cost,
            )
        );

        // Clean up data storage for deleted non-Merk trees.
        for child_path in &non_merk_delete_paths {
            let child_subtree_path: SubtreePath<Vec<u8>> = child_path.as_slice().into();
            let storage = self
                .db
                .subtree(child_subtree_path, Some(&storage_batch), tx.as_ref())
                .unwrap_add_cost(&mut cost);
            cost_return_on_error!(
                &mut cost,
                storage.clear().map_err(|e| {
                    Error::CorruptedData(format!(
                        "unable to clean up non-merk tree data in batch delete: {e}",
                    ))
                })
            );
        }

        // Clean up storage for deleted standard Merk subtrees (same as
        // apply_batch_with_element_flags_update).
        //
        // NOTE: find_subtrees reads from the committed transaction state
        // (without the pending storage_batch), so any subtrees *inserted*
        // by this same batch are invisible to it.  This is safe because
        // verify_consistency_of_operations (enabled by default) rejects
        // batches that insert under a path being deleted.  If the caller
        // disables the consistency check, inserts under deleted paths can
        // cause orphaned storage prefixes.  See the doc comment on
        // BatchApplyOptions::disable_operation_consistency_check.
        for child_path in &merk_delete_paths {
            let child_subtree_path: SubtreePath<Vec<u8>> = child_path.as_slice().into();
            cost_return_on_error!(
                &mut cost,
                self.clear_subtree_storage_recursively(
                    &child_subtree_path,
                    tx.as_ref(),
                    &storage_batch,
                    grove_version
                        .grovedb_versions
                        .apply_batch
                        .delete_tree_recursive_secondary_cleanup
                        >= 1,
                    Some(&deleted_positions),
                    "batch delete",
                    grove_version,
                )
            );
        }

        // Indexed-tree secondary cleanup (parallels the
        // apply_batch_with_element_flags_update pass). Sweep all
        // three axes.
        for primary_path in &cidx_primary_delete_paths {
            let cidx_subtree_path: SubtreePath<Vec<u8>> = primary_path.as_slice().into();
            let primary_prefix =
                grovedb_storage::prefix::build_prefix(cidx_subtree_path).unwrap_add_cost(&mut cost);
            for axis in [
                grovedb_element::indexed::IndexAxis::Count,
                grovedb_element::indexed::IndexAxis::Sum,
                grovedb_element::indexed::IndexAxis::Avg,
            ] {
                let secondary_prefix =
                    grovedb_storage::prefix::secondary_prefix_for(&primary_prefix, axis.tag())
                        .unwrap_add_cost(&mut cost);
                let secondary_storage = self
                    .db
                    .subtree_by_prefix(secondary_prefix, Some(&storage_batch), tx.as_ref())
                    .unwrap_add_cost(&mut cost);
                cost_return_on_error!(
                    &mut cost,
                    secondary_storage.clear().map_err(|e| {
                        Error::CorruptedData(format!(
                            "unable to clean up indexed-tree secondary (axis {:?}) storage \
                             in batch delete: {e}",
                            axis
                        ))
                    })
                );
            }
        }

        // Cidx safe-subset OVERWRITE cleanup (parallels the
        // apply_batch_with_element_flags_update pass). Two passes
        // contribute paths: the initial apply_body and the
        // continue_partial_apply_body. Union them.
        let all_cidx_overwrite_paths: Vec<&Vec<Vec<u8>>> = partial_cidx_overwrite_cleanup_paths
            .iter()
            .chain(continue_cidx_overwrite_cleanup_paths.iter())
            .collect();
        for cidx_path in all_cidx_overwrite_paths {
            let cidx_subtree_path: SubtreePath<Vec<u8>> = cidx_path.as_slice().into();
            // Shared recursive cleanup: primary namespaces plus per-axis
            // secondaries for every discovered subtree, covering the
            // replaced cidx itself and any nested indexed primary inside
            // it (issue #888).
            cost_return_on_error!(
                &mut cost,
                self.clear_subtree_storage_recursively(
                    &cidx_subtree_path,
                    tx.as_ref(),
                    &storage_batch,
                    true,
                    Some(&deleted_positions),
                    "batch overwrite",
                    grove_version,
                )
            );
        }

        // let's build the write batch
        cost_return_on_error!(
            &mut cost,
            self.db
                .settle_batch(&mut write_group, storage_batch)
                .map_err(|e| e.into())
        );

        // TODO: compute batch costs
        cost_return_on_error!(
            &mut cost,
            self.db
                .apply_write_group(write_group, tx.as_ref())
                .map_err(|e| e.into())
        );

        // Rebill mirrored re-key churn from BOTH applies as replaced bytes
        // (see apply_batch_with_element_flags_update).
        reclassify_indexed_mirror_rekey_churn(
            &mut cost.storage_cost,
            partial_rekey_churn_bytes.saturating_add(continue_rekey_churn_bytes),
        );

        cost_return_on_error!(
            &mut cost,
            self.take_marks_under_removed_hosts(&removed_hosts, tx.as_ref(), grove_version)
        );

        let owns_tx = tx.is_owned();
        cost_return_on_error!(&mut cost, tx.commit_finalized(grove_version));

        // Reclaim flat-drop storage right away when this call owns the
        // just-committed transaction (see apply_batch_with_element_flags
        // _update; issue #848).
        if owns_tx && !flat_drop_records.is_empty() {
            let _ = self.flush_pending_prefix_drops(grove_version);
        }

        Ok(()).wrap_with_cost(cost)
    }
}

#[cfg(all(test, grovedb_test_engine))]
mod tests {

    use grovedb_costs::storage_cost::removal::StorageRemovedBytes::NoStorageRemoval;
    use grovedb_merk::proofs::Query;

    use super::*;
    use crate::{
        reference_path::ReferencePathType,
        tests::{
            common::EMPTY_PATH, make_empty_grovedb, make_test_grovedb, ANOTHER_TEST_LEAF, TEST_LEAF,
        },
        PathQuery,
    };

    #[test]
    fn test_batch_validation_ok() {
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);
        let element = Element::new_item(b"ayy".to_vec());
        let element2 = Element::new_item(b"ayy2".to_vec());
        let ops = vec![
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![],
                b"key1".to_vec(),
                Element::empty_tree(),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"key1".to_vec(), b"key2".to_vec(), b"key3".to_vec()],
                b"key4".to_vec(),
                element.clone(),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"key1".to_vec(), b"key2".to_vec()],
                b"key3".to_vec(),
                Element::empty_tree(),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"key1".to_vec()],
                b"key2".to_vec(),
                Element::empty_tree(),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![TEST_LEAF.to_vec()],
                b"key1".to_vec(),
                Element::empty_tree(),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![TEST_LEAF.to_vec(), b"key1".to_vec()],
                b"key2".to_vec(),
                element2.clone(),
            ),
        ];
        db.apply_batch(ops, None, None, grove_version)
            .unwrap()
            .expect("cannot apply batch");

        // visualize_stderr(&db);
        db.get(EMPTY_PATH, b"key1", None, grove_version)
            .unwrap()
            .expect("cannot get element");
        db.get([b"key1".as_ref()].as_ref(), b"key2", None, grove_version)
            .unwrap()
            .expect("cannot get element");
        db.get(
            [b"key1".as_ref(), b"key2"].as_ref(),
            b"key3",
            None,
            grove_version,
        )
        .unwrap()
        .expect("cannot get element");
        db.get(
            [b"key1".as_ref(), b"key2", b"key3"].as_ref(),
            b"key4",
            None,
            grove_version,
        )
        .unwrap()
        .expect("cannot get element");

        assert_eq!(
            db.get(
                [b"key1".as_ref(), b"key2", b"key3"].as_ref(),
                b"key4",
                None,
                grove_version
            )
            .unwrap()
            .expect("cannot get element"),
            element
        );
        assert_eq!(
            db.get([TEST_LEAF, b"key1"].as_ref(), b"key2", None, grove_version)
                .unwrap()
                .expect("cannot get element"),
            element2
        );
    }

    #[test]
    fn test_batch_operation_consistency_checker() {
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);

        // No two operations should be the same
        let ops = vec![
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"a".to_vec()],
                b"b".to_vec(),
                Element::empty_tree(),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"a".to_vec()],
                b"b".to_vec(),
                Element::empty_tree(),
            ),
        ];
        assert!(matches!(
            db.apply_batch(ops, None, None, grove_version).unwrap(),
            Err(Error::InvalidBatchOperation(
                "batch operations fail consistency checks"
            ))
        ));

        // Can't perform 2 or more operations on the same node
        let ops = vec![
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"a".to_vec()],
                b"b".to_vec(),
                Element::new_item(vec![1]),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"a".to_vec()],
                b"b".to_vec(),
                Element::empty_tree(),
            ),
        ];
        assert!(matches!(
            db.apply_batch(ops, None, None, grove_version).unwrap(),
            Err(Error::InvalidBatchOperation(
                "batch operations fail consistency checks"
            ))
        ));

        // Can't insert under a deleted path
        let ops = vec![
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![TEST_LEAF.to_vec()],
                b"b".to_vec(),
                Element::new_item(vec![1]),
            ),
            QualifiedGroveDbOp::delete_op(vec![], TEST_LEAF.to_vec()),
        ];
        assert!(matches!(
            db.apply_batch(ops, None, None, grove_version).unwrap(),
            Err(Error::InvalidBatchOperation(
                "batch operations fail consistency checks"
            ))
        ));

        // Should allow invalid operations pass when disable option is set to true
        let ops = vec![
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![TEST_LEAF.to_vec()],
                b"b".to_vec(),
                Element::empty_tree(),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![TEST_LEAF.to_vec()],
                b"b".to_vec(),
                Element::empty_tree(),
            ),
        ];
        assert!(db
            .apply_batch(
                ops,
                Some(BatchApplyOptions {
                    validate_insertion_does_not_override: false,
                    validate_insertion_does_not_override_tree: true,
                    disable_operation_consistency_check: true,
                    base_root_storage_is_free: true,
                    batch_pause_height: None,
                }),
                None,
                grove_version
            )
            .unwrap()
            .is_ok());
    }

    #[test]
    fn test_batch_validation_ok_on_transaction() {
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);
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

        let element = Element::new_item(b"ayy".to_vec());
        let element2 = Element::new_item(b"ayy2".to_vec());
        let ops = vec![
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![],
                b"key1".to_vec(),
                Element::empty_tree(),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"key1".to_vec()],
                b"key2".to_vec(),
                Element::empty_tree(),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"key1".to_vec(), b"key2".to_vec()],
                b"key3".to_vec(),
                Element::empty_tree(),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"key1".to_vec(), b"key2".to_vec(), b"key3".to_vec()],
                b"key4".to_vec(),
                element.clone(),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![TEST_LEAF.to_vec()],
                b"key1".to_vec(),
                Element::empty_tree(),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![TEST_LEAF.to_vec(), b"key1".to_vec()],
                b"key2".to_vec(),
                element2.clone(),
            ),
        ];
        db.apply_batch(ops, None, Some(&tx), grove_version)
            .unwrap()
            .expect("cannot apply batch");
        db.get(EMPTY_PATH, b"keyb", None, grove_version)
            .unwrap()
            .expect_err("we should not get an element");
        db.get(EMPTY_PATH, b"keyb", Some(&tx), grove_version)
            .unwrap()
            .expect("we should get an element");

        db.get(EMPTY_PATH, b"key1", None, grove_version)
            .unwrap()
            .expect_err("we should not get an element");
        db.get(EMPTY_PATH, b"key1", Some(&tx), grove_version)
            .unwrap()
            .expect("cannot get element");
        db.get(
            [b"key1".as_ref()].as_ref(),
            b"key2",
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("cannot get element");
        db.get(
            [b"key1".as_ref(), b"key2"].as_ref(),
            b"key3",
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("cannot get element");
        db.get(
            [b"key1".as_ref(), b"key2", b"key3"].as_ref(),
            b"key4",
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("cannot get element");

        assert_eq!(
            db.get(
                [b"key1".as_ref(), b"key2", b"key3"].as_ref(),
                b"key4",
                Some(&tx),
                grove_version
            )
            .unwrap()
            .expect("cannot get element"),
            element
        );
        assert_eq!(
            db.get(
                [TEST_LEAF, b"key1"].as_ref(),
                b"key2",
                Some(&tx),
                grove_version
            )
            .unwrap()
            .expect("cannot get element"),
            element2
        );
    }

    #[test]
    fn test_batch_add_other_element_in_sub_tree() {
        let grove_version = GroveVersion::latest();
        let db = make_empty_grovedb();
        let tx = db.start_transaction();
        // let's start by inserting a tree structure
        let ops = vec![
            QualifiedGroveDbOp::insert_or_replace_op(vec![], b"1".to_vec(), Element::empty_tree()),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"1".to_vec()],
                b"my_contract".to_vec(),
                Element::empty_tree(),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"1".to_vec(), b"my_contract".to_vec()],
                b"0".to_vec(),
                Element::new_item(b"this is the contract".to_vec()),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"1".to_vec(), b"my_contract".to_vec()],
                b"1".to_vec(),
                Element::empty_tree(),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"1".to_vec(), b"my_contract".to_vec(), b"1".to_vec()],
                b"person".to_vec(),
                Element::empty_tree(),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![
                    b"1".to_vec(),
                    b"my_contract".to_vec(),
                    b"1".to_vec(),
                    b"person".to_vec(),
                ],
                b"0".to_vec(),
                Element::empty_tree(),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![
                    b"1".to_vec(),
                    b"my_contract".to_vec(),
                    b"1".to_vec(),
                    b"person".to_vec(),
                ],
                b"message".to_vec(),
                Element::empty_tree(),
            ),
        ];

        db.apply_batch_with_element_flags_update(
            ops,
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("expected to do tree form insert");

        let some_element_flags = Some(vec![0]);

        // now let's add an item
        let ops = vec![
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![
                    b"1".to_vec(),
                    b"my_contract".to_vec(),
                    b"1".to_vec(),
                    b"person".to_vec(),
                    b"0".to_vec(),
                ],
                b"sam".to_vec(),
                Element::new_item_with_flags(
                    b"Samuel Westrich".to_vec(),
                    some_element_flags.clone(),
                ),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![
                    b"1".to_vec(),
                    b"my_contract".to_vec(),
                    b"1".to_vec(),
                    b"person".to_vec(),
                    b"message".to_vec(),
                ],
                b"my apples are safe".to_vec(),
                Element::empty_tree_with_flags(some_element_flags.clone()),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![
                    b"1".to_vec(),
                    b"my_contract".to_vec(),
                    b"1".to_vec(),
                    b"person".to_vec(),
                    b"message".to_vec(),
                    b"my apples are safe".to_vec(),
                ],
                b"0".to_vec(),
                Element::empty_tree_with_flags(some_element_flags.clone()),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![
                    b"1".to_vec(),
                    b"my_contract".to_vec(),
                    b"1".to_vec(),
                    b"person".to_vec(),
                    b"message".to_vec(),
                    b"my apples are safe".to_vec(),
                    b"0".to_vec(),
                ],
                b"sam".to_vec(),
                Element::new_reference_with_max_hops_and_flags(
                    ReferencePathType::UpstreamRootHeightReference(
                        4,
                        vec![b"0".to_vec(), b"sam".to_vec()],
                    ),
                    Some(2),
                    some_element_flags.clone(),
                ),
            ),
        ];

        db.apply_batch_with_element_flags_update(
            ops,
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("expected to do first insert");

        // now let's add an item
        let ops = vec![
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![
                    b"1".to_vec(),
                    b"my_contract".to_vec(),
                    b"1".to_vec(),
                    b"person".to_vec(),
                    b"0".to_vec(),
                ],
                b"wisdom".to_vec(),
                Element::new_item_with_flags(b"Wisdom Ogwu".to_vec(), some_element_flags.clone()),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![
                    b"1".to_vec(),
                    b"my_contract".to_vec(),
                    b"1".to_vec(),
                    b"person".to_vec(),
                    b"message".to_vec(),
                ],
                b"canteloupe!".to_vec(),
                Element::empty_tree_with_flags(some_element_flags.clone()),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![
                    b"1".to_vec(),
                    b"my_contract".to_vec(),
                    b"1".to_vec(),
                    b"person".to_vec(),
                    b"message".to_vec(),
                    b"canteloupe!".to_vec(),
                ],
                b"0".to_vec(),
                Element::empty_tree_with_flags(some_element_flags.clone()),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![
                    b"1".to_vec(),
                    b"my_contract".to_vec(),
                    b"1".to_vec(),
                    b"person".to_vec(),
                    b"message".to_vec(),
                    b"canteloupe!".to_vec(),
                    b"0".to_vec(),
                ],
                b"wisdom".to_vec(),
                Element::new_reference_with_max_hops_and_flags(
                    ReferencePathType::UpstreamRootHeightReference(
                        4,
                        vec![b"0".to_vec(), b"wisdom".to_vec()],
                    ),
                    Some(2),
                    some_element_flags,
                ),
            ),
        ];

        db.apply_batch_with_element_flags_update(
            ops,
            None,
            |cost, _old_flags, _new_flags| {
                // we should only either have nodes that are completely replaced (inner_trees)
                // or added
                assert!((cost.added_bytes > 0) ^ (cost.replaced_bytes > 0));
                Ok(false)
            },
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("successful batch apply");
    }

    #[test]
    fn test_batch_validation_broken_chain() {
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);
        let element = Element::new_item(b"ayy".to_vec());
        let ops = vec![
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![],
                b"key1".to_vec(),
                Element::empty_tree(),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"key1".to_vec(), b"key2".to_vec(), b"key3".to_vec()],
                b"key4".to_vec(),
                element,
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"key1".to_vec()],
                b"key2".to_vec(),
                Element::empty_tree(),
            ),
        ];
        assert!(db
            .apply_batch(ops, None, None, grove_version)
            .unwrap()
            .is_err());
        assert!(db
            .get([b"key1".as_ref()].as_ref(), b"key2", None, grove_version)
            .unwrap()
            .is_err());
    }

    #[test]
    fn test_batch_validation_broken_chain_aborts_whole_batch() {
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);
        let element = Element::new_item(b"ayy".to_vec());
        let ops = vec![
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![TEST_LEAF.to_vec()],
                b"key1".to_vec(),
                Element::empty_tree(),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![TEST_LEAF.to_vec(), b"key1".to_vec()],
                b"key2".to_vec(),
                element.clone(),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![],
                b"key1".to_vec(),
                Element::empty_tree(),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"key1".to_vec(), b"key2".to_vec(), b"key3".to_vec()],
                b"key4".to_vec(),
                element,
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"key1".to_vec()],
                b"key2".to_vec(),
                Element::empty_tree(),
            ),
        ];
        assert!(db
            .apply_batch(ops, None, None, grove_version)
            .unwrap()
            .is_err());
        assert!(db
            .get([b"key1".as_ref()].as_ref(), b"key2", None, grove_version)
            .unwrap()
            .is_err());
        assert!(db
            .get([TEST_LEAF, b"key1"].as_ref(), b"key2", None, grove_version)
            .unwrap()
            .is_err(),);
    }

    #[test]
    fn test_batch_validation_deletion_brokes_chain() {
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);
        let element = Element::new_item(b"ayy".to_vec());

        db.insert(
            EMPTY_PATH,
            b"key1",
            Element::empty_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("cannot insert a subtree");
        db.insert(
            [b"key1".as_ref()].as_ref(),
            b"key2",
            Element::empty_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("cannot insert a subtree");

        let ops = vec![
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"key1".to_vec(), b"key2".to_vec(), b"key3".to_vec()],
                b"key4".to_vec(),
                element,
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"key1".to_vec(), b"key2".to_vec()],
                b"key3".to_vec(),
                Element::empty_tree(),
            ),
            QualifiedGroveDbOp::delete_op(vec![b"key1".to_vec()], b"key2".to_vec()),
        ];
        assert!(db
            .apply_batch(ops, None, None, grove_version)
            .unwrap()
            .is_err());
    }

    #[test]
    fn test_batch_validation_insertion_under_deleted_tree() {
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);
        let element = Element::new_item(b"ayy".to_vec());
        let ops = vec![
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![],
                b"key1".to_vec(),
                Element::empty_tree(),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"key1".to_vec(), b"key2".to_vec(), b"key3".to_vec()],
                b"key4".to_vec(),
                element,
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"key1".to_vec(), b"key2".to_vec()],
                b"key3".to_vec(),
                Element::empty_tree(),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"key1".to_vec()],
                b"key2".to_vec(),
                Element::empty_tree(),
            ),
            QualifiedGroveDbOp::delete_op(vec![b"key1".to_vec()], b"key2".to_vec()),
        ];
        db.apply_batch(ops, None, None, grove_version)
            .unwrap()
            .expect_err("insertion of element under a deleted tree should not be allowed");
        db.get(
            [b"key1".as_ref(), b"key2", b"key3"].as_ref(),
            b"key4",
            None,
            grove_version,
        )
        .unwrap()
        .expect_err("nothing should have been inserted");
    }

    #[test]
    fn test_batch_validation_insert_into_existing_tree() {
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);
        let element = Element::new_item(b"ayy".to_vec());

        db.insert(
            [TEST_LEAF].as_ref(),
            b"invalid",
            element.clone(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("cannot insert value");
        db.insert(
            [TEST_LEAF].as_ref(),
            b"valid",
            Element::empty_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("cannot insert value");

        // Insertion into scalar is invalid
        let ops = vec![QualifiedGroveDbOp::insert_or_replace_op(
            vec![TEST_LEAF.to_vec(), b"invalid".to_vec()],
            b"key1".to_vec(),
            element.clone(),
        )];
        assert!(db
            .apply_batch(ops, None, None, grove_version)
            .unwrap()
            .is_err());

        // Insertion into a tree is correct
        let ops = vec![QualifiedGroveDbOp::insert_or_replace_op(
            vec![TEST_LEAF.to_vec(), b"valid".to_vec()],
            b"key1".to_vec(),
            element.clone(),
        )];
        db.apply_batch(ops, None, None, grove_version)
            .unwrap()
            .expect("cannot apply batch");
        assert_eq!(
            db.get([TEST_LEAF, b"valid"].as_ref(), b"key1", None, grove_version)
                .unwrap()
                .expect("cannot get element"),
            element
        );
    }

    #[test]
    fn test_batch_validation_nested_subtree_overwrite() {
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);
        let element = Element::new_item(b"ayy".to_vec());
        let element2 = Element::new_item(b"ayy2".to_vec());
        db.insert(
            [TEST_LEAF].as_ref(),
            b"key_subtree",
            Element::empty_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("cannot insert a subtree");
        db.insert(
            [TEST_LEAF, b"key_subtree"].as_ref(),
            b"key2",
            element,
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("cannot insert an item");

        // TEST_LEAF can not be overwritten
        let ops = vec![
            QualifiedGroveDbOp::insert_or_replace_op(vec![], TEST_LEAF.to_vec(), element2),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![TEST_LEAF.to_vec(), b"key_subtree".to_vec()],
                b"key1".to_vec(),
                Element::empty_tree(),
            ),
        ];
        assert!(db
            .apply_batch(
                ops,
                Some(BatchApplyOptions {
                    validate_insertion_does_not_override: true,
                    validate_insertion_does_not_override_tree: true,
                    disable_operation_consistency_check: false,
                    base_root_storage_is_free: true,
                    batch_pause_height: None,
                }),
                None,
                grove_version
            )
            .unwrap()
            .is_err());

        // TEST_LEAF will be deleted so you can not insert underneath it
        let ops = vec![
            QualifiedGroveDbOp::delete_op(vec![], TEST_LEAF.to_vec()),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![TEST_LEAF.to_vec()],
                b"key1".to_vec(),
                Element::empty_tree(),
            ),
        ];
        assert!(db
            .apply_batch(ops, None, None, grove_version)
            .unwrap()
            .is_err());

        // TEST_LEAF will be deleted so you can not insert underneath it
        // We are testing with the batch apply option
        // validate_tree_insertion_does_not_override set to true
        let ops = vec![
            QualifiedGroveDbOp::delete_op(vec![], TEST_LEAF.to_vec()),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![TEST_LEAF.to_vec()],
                b"key1".to_vec(),
                Element::empty_tree(),
            ),
        ];
        assert!(db
            .apply_batch(
                ops,
                Some(BatchApplyOptions {
                    disable_operation_consistency_check: false,
                    validate_insertion_does_not_override_tree: true,
                    validate_insertion_does_not_override: true,
                    base_root_storage_is_free: true,
                    batch_pause_height: None,
                }),
                None,
                grove_version
            )
            .unwrap()
            .is_err());
    }

    #[test]
    fn test_batch_validation_root_leaf_removal() {
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);
        let ops = vec![
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![],
                TEST_LEAF.to_vec(),
                Element::new_item(b"ayy".to_vec()),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![TEST_LEAF.to_vec()],
                b"key1".to_vec(),
                Element::empty_tree(),
            ),
        ];
        assert!(db
            .apply_batch(
                ops,
                Some(BatchApplyOptions {
                    validate_insertion_does_not_override: true,
                    validate_insertion_does_not_override_tree: true,
                    disable_operation_consistency_check: false,
                    base_root_storage_is_free: true,
                    batch_pause_height: None,
                }),
                None,
                grove_version
            )
            .unwrap()
            .is_err());
    }

    #[test]
    fn test_merk_data_is_deleted() {
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);
        let element = Element::new_item(b"ayy".to_vec());

        db.insert(
            [TEST_LEAF].as_ref(),
            b"key1",
            Element::empty_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("cannot insert a subtree");
        db.insert(
            [TEST_LEAF, b"key1"].as_ref(),
            b"key2",
            element.clone(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("cannot insert an item");
        let ops = vec![QualifiedGroveDbOp::insert_or_replace_op(
            vec![TEST_LEAF.to_vec()],
            b"key1".to_vec(),
            Element::new_item(b"ayy2".to_vec()),
        )];

        assert_eq!(
            db.get([TEST_LEAF, b"key1"].as_ref(), b"key2", None, grove_version)
                .unwrap()
                .expect("cannot get item"),
            element
        );
        db.apply_batch(ops, None, None, grove_version)
            .unwrap()
            .expect("cannot apply batch");
        assert!(db
            .get([TEST_LEAF, b"key1"].as_ref(), b"key2", None, grove_version)
            .unwrap()
            .is_err());
    }

    #[test]
    fn test_multi_tree_insertion_deletion_with_propagation_no_tx() {
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);
        db.insert(
            EMPTY_PATH,
            b"key1",
            Element::empty_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("cannot insert root leaf");
        db.insert(
            EMPTY_PATH,
            b"key2",
            Element::empty_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("cannot insert root leaf");
        db.insert(
            [ANOTHER_TEST_LEAF].as_ref(),
            b"key1",
            Element::empty_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("cannot insert root leaf");

        let hash = db
            .root_hash(None, grove_version)
            .unwrap()
            .expect("cannot get root hash");
        let element = Element::new_item(b"ayy".to_vec());
        let element2 = Element::new_item(b"ayy2".to_vec());

        let ops = vec![
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"key1".to_vec(), b"key2".to_vec(), b"key3".to_vec()],
                b"key4".to_vec(),
                element.clone(),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"key1".to_vec(), b"key2".to_vec()],
                b"key3".to_vec(),
                Element::empty_tree(),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"key1".to_vec()],
                b"key2".to_vec(),
                Element::empty_tree(),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![TEST_LEAF.to_vec()],
                b"key".to_vec(),
                element2.clone(),
            ),
            QualifiedGroveDbOp::delete_op(vec![ANOTHER_TEST_LEAF.to_vec()], b"key1".to_vec()),
        ];
        db.apply_batch(ops, None, None, grove_version)
            .unwrap()
            .expect("cannot apply batch");

        assert!(db
            .get([ANOTHER_TEST_LEAF].as_ref(), b"key1", None, grove_version)
            .unwrap()
            .is_err());

        assert_eq!(
            db.get(
                [b"key1".as_ref(), b"key2", b"key3"].as_ref(),
                b"key4",
                None,
                grove_version
            )
            .unwrap()
            .expect("cannot get element"),
            element
        );
        assert_eq!(
            db.get([TEST_LEAF].as_ref(), b"key", None, grove_version)
                .unwrap()
                .expect("cannot get element"),
            element2
        );
        assert_ne!(
            db.root_hash(None, grove_version)
                .unwrap()
                .expect("cannot get root hash"),
            hash
        );

        // verify root leaves
        assert!(db
            .get(EMPTY_PATH, TEST_LEAF, None, grove_version)
            .unwrap()
            .is_ok());
        assert!(db
            .get(EMPTY_PATH, ANOTHER_TEST_LEAF, None, grove_version)
            .unwrap()
            .is_ok());
        assert!(db
            .get(EMPTY_PATH, b"key1", None, grove_version)
            .unwrap()
            .is_ok());
        assert!(db
            .get(EMPTY_PATH, b"key2", None, grove_version)
            .unwrap()
            .is_ok());
        assert!(db
            .get(EMPTY_PATH, b"key3", None, grove_version)
            .unwrap()
            .is_err());
    }

    #[test]
    fn test_nested_batch_insertion_corrupts_state() {
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);
        let full_path = vec![
            b"leaf1".to_vec(),
            b"sub1".to_vec(),
            b"sub2".to_vec(),
            b"sub3".to_vec(),
            b"sub4".to_vec(),
            b"sub5".to_vec(),
        ];
        let mut acc_path: Vec<Vec<u8>> = vec![];
        for p in full_path.into_iter() {
            db.insert(
                acc_path.as_slice(),
                &p,
                Element::empty_tree(),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("expected to insert");
            acc_path.push(p);
        }

        let element = Element::new_item(b"ayy".to_vec());
        let batch = vec![QualifiedGroveDbOp::insert_or_replace_op(
            acc_path.clone(),
            b"key".to_vec(),
            element.clone(),
        )];
        db.apply_batch(batch, None, None, grove_version)
            .unwrap()
            .expect("cannot apply batch");

        let batch = vec![QualifiedGroveDbOp::insert_or_replace_op(
            acc_path,
            b"key".to_vec(),
            element,
        )];
        db.apply_batch(batch, None, None, grove_version)
            .unwrap()
            .expect("cannot apply same batch twice");
    }

    #[test]
    fn test_apply_sorted_pre_validated_batch_propagation() {
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);
        let full_path = vec![b"leaf1".to_vec(), b"sub1".to_vec()];
        let mut acc_path: Vec<Vec<u8>> = vec![];
        for p in full_path.into_iter() {
            db.insert(
                acc_path.as_slice(),
                &p,
                Element::empty_tree(),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("expected to insert");
            acc_path.push(p);
        }

        let root_hash = db.root_hash(None, grove_version).unwrap().unwrap();

        let element = Element::new_item(b"ayy".to_vec());
        let batch = vec![QualifiedGroveDbOp::insert_or_replace_op(
            acc_path.clone(),
            b"key".to_vec(),
            element,
        )];
        db.apply_batch(batch, None, None, grove_version)
            .unwrap()
            .expect("cannot apply batch");

        assert_ne!(
            db.root_hash(None, grove_version).unwrap().unwrap(),
            root_hash
        );
    }

    #[test]
    fn test_references() {
        let grove_version = GroveVersion::latest();
        // insert reference that points to non-existent item
        let db = make_test_grovedb(grove_version);
        let batch = vec![QualifiedGroveDbOp::insert_or_replace_op(
            vec![TEST_LEAF.to_vec()],
            b"key1".to_vec(),
            Element::new_reference(ReferencePathType::AbsolutePathReference(vec![
                TEST_LEAF.to_vec(),
                b"invalid_path".to_vec(),
            ])),
        )];
        assert!(matches!(
            db.apply_batch(batch, None, None, grove_version).unwrap(),
            Err(Error::MissingReference(String { .. }))
        ));

        // insert reference with item it points to in the same batch
        let db = make_test_grovedb(grove_version);
        let elem = Element::new_item(b"ayy".to_vec());
        let batch = vec![
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![TEST_LEAF.to_vec()],
                b"key1".to_vec(),
                Element::new_reference(ReferencePathType::AbsolutePathReference(vec![
                    TEST_LEAF.to_vec(),
                    b"invalid_path".to_vec(),
                ])),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![TEST_LEAF.to_vec()],
                b"invalid_path".to_vec(),
                elem.clone(),
            ),
        ];
        assert!(db
            .apply_batch(batch, None, None, grove_version)
            .unwrap()
            .is_ok());
        assert_eq!(
            db.get([TEST_LEAF].as_ref(), b"key1", None, grove_version)
                .unwrap()
                .unwrap(),
            elem
        );

        // should successfully prove reference as the value hash is valid
        let mut reference_key_query = Query::new();
        reference_key_query.insert_key(b"key1".to_vec());
        let path_query = PathQuery::new_unsized(vec![TEST_LEAF.to_vec()], reference_key_query);
        let proof = db
            .prove_query(&path_query, None, grove_version)
            .unwrap()
            .expect("should generate proof");
        let verification_result = GroveDb::verify_query_raw(&proof, &path_query, grove_version);
        assert!(verification_result.is_ok());

        // Hit reference limit when you specify max reference hop, lower than actual hop
        // count
        let db = make_test_grovedb(grove_version);
        let elem = Element::new_item(b"ayy".to_vec());
        let batch = vec![
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![TEST_LEAF.to_vec()],
                b"key2".to_vec(),
                Element::new_reference_with_hops(
                    ReferencePathType::AbsolutePathReference(vec![
                        TEST_LEAF.to_vec(),
                        b"key1".to_vec(),
                    ]),
                    Some(1),
                ),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![TEST_LEAF.to_vec()],
                b"key1".to_vec(),
                Element::new_reference_with_hops(
                    ReferencePathType::AbsolutePathReference(vec![
                        TEST_LEAF.to_vec(),
                        b"invalid_path".to_vec(),
                    ]),
                    Some(1),
                ),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![TEST_LEAF.to_vec()],
                b"invalid_path".to_vec(),
                elem,
            ),
        ];
        assert!(matches!(
            db.apply_batch(batch, None, None, grove_version).unwrap(),
            Err(Error::ReferenceLimit)
        ));
    }

    #[test]
    fn test_batch_replace_item_with_sum_item_flags_update() {
        // Exercises the Element::ItemWithSumItem branch in MerkCache's
        // flags update closure (line ~2136).
        let grove_version = GroveVersion::latest();
        let db = make_empty_grovedb();
        let tx = db.start_transaction();

        // Create a sum tree that can hold ItemWithSumItem elements.
        db.insert(
            EMPTY_PATH,
            b"sum_tree",
            Element::empty_sum_tree(),
            None,
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("insert sum tree");

        // Insert an ItemWithSumItem with flags.
        db.insert(
            [b"sum_tree".as_ref()].as_ref(),
            b"key1",
            Element::new_item_with_sum_item_with_flags(b"hello".to_vec(), 42, Some(b"f1".to_vec())),
            None,
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("insert item_with_sum_item");

        // Replace via batch with flags update returning true.
        let ops = vec![QualifiedGroveDbOp::replace_op(
            vec![b"sum_tree".to_vec()],
            b"key1".to_vec(),
            Element::new_item_with_sum_item_with_flags(
                b"world".to_vec(),
                100,
                Some(b"f2".to_vec()),
            ),
        )];

        db.apply_batch_with_element_flags_update(
            ops,
            None,
            |_cost, _old_flags, _new_flags| Ok(true),
            |_flags, removed_key_bytes, removed_value_bytes| {
                Ok((
                    StorageRemovedBytes::BasicStorageRemoval(removed_key_bytes),
                    StorageRemovedBytes::BasicStorageRemoval(removed_value_bytes),
                ))
            },
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("batch replace item_with_sum_item");

        // Verify the element was updated.
        let elem = db
            .get(
                [b"sum_tree".as_ref()].as_ref(),
                b"key1",
                Some(&tx),
                grove_version,
            )
            .unwrap()
            .expect("get replaced element");
        assert_eq!(
            elem,
            Element::new_item_with_sum_item_with_flags(
                b"world".to_vec(),
                100,
                Some(b"f2".to_vec()),
            )
        );
    }

    #[test]
    fn test_batch_delete_non_merk_tree_cleans_data_storage() {
        // Exercises the non-Merk delete path collection (line ~3057)
        // and data storage cleanup (line ~3101).
        let grove_version = GroveVersion::latest();
        let db = make_empty_grovedb();
        let tx = db.start_transaction();

        // Insert a CommitmentTree.
        db.insert(
            EMPTY_PATH,
            b"ct",
            Element::empty_commitment_tree(4).expect("valid chunk_power"),
            None,
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("insert commitment tree");

        // Write actual data to populate data storage (frontier + bulk data).
        // Payload must be ciphertext_payload_size::<DashMemo>() = 32+104+80 = 216 bytes.
        db.commitment_tree_insert_raw(
            EMPTY_PATH,
            b"ct",
            [1u8; 32],
            [2u8; 32],
            [5u8; 32],
            vec![0u8; 216],
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("insert commitment tree data");

        // Delete it via batch.  The tree is non-empty (has one entry).
        // Use DeleteChildren to skip the emptiness check but still perform
        // post-apply storage cleanup.
        let ops = vec![QualifiedGroveDbOp::delete_tree_op(
            vec![],
            b"ct".to_vec(),
            grovedb_merk::tree_type::TreeType::CommitmentTree(4),
            SubelementsDeletionBehavior::DeleteChildren,
        )];

        let batch_options = Some(BatchApplyOptions::default());

        db.apply_batch(ops, batch_options, Some(&tx), grove_version)
            .unwrap()
            .expect("batch delete non-merk tree");

        // Verify element is gone.
        assert!(db
            .get(EMPTY_PATH, b"ct", Some(&tx), grove_version)
            .unwrap()
            .is_err());

        // Recreate the tree and insert fresh data. CommitmentTree::open
        // validates that the stored frontier's tree_size matches total_count.
        // If cleanup failed, stale frontier (tree_size=1) would conflict with
        // total_count=0 and cause an error — proving data-storage cleanup.
        db.insert(
            EMPTY_PATH,
            b"ct",
            Element::empty_commitment_tree(4).expect("valid chunk_power"),
            None,
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("recreate commitment tree");

        db.commitment_tree_insert_raw(
            EMPTY_PATH,
            b"ct",
            [3u8; 32],
            [4u8; 32],
            [6u8; 32],
            vec![0u8; 216],
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("insert into recreated commitment tree");

        // Verify the recreated tree has exactly 1 note (fresh start).
        let elem = db
            .get(EMPTY_PATH, b"ct", Some(&tx), grove_version)
            .unwrap()
            .expect("get recreated ct");
        match elem {
            Element::CommitmentTree(count, _, _) => {
                assert_eq!(count, 1, "recreated tree should have count 1");
            }
            _ => panic!("expected CommitmentTree element"),
        }
    }

    #[test]
    fn test_batch_delete_mmr_tree_cleans_data_storage() {
        // Exercises non-Merk data-storage cleanup for MmrTree.
        let grove_version = GroveVersion::latest();
        let db = make_empty_grovedb();
        let tx = db.start_transaction();

        db.insert(
            EMPTY_PATH,
            b"mmr",
            Element::empty_mmr_tree(),
            None,
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("insert mmr tree");

        // Populate data storage with MMR nodes.
        for i in 0..3u8 {
            db.mmr_tree_append(EMPTY_PATH, b"mmr", vec![i], Some(&tx), grove_version)
                .unwrap()
                .expect("append mmr value");
        }

        // The tree is non-empty (has 3 entries). Use DeleteChildren to skip
        // the emptiness check but still perform post-apply storage cleanup.
        let ops = vec![QualifiedGroveDbOp::delete_tree_op(
            vec![],
            b"mmr".to_vec(),
            grovedb_merk::tree_type::TreeType::MmrTree,
            SubelementsDeletionBehavior::DeleteChildren,
        )];

        let batch_options = Some(BatchApplyOptions::default());

        db.apply_batch(ops, batch_options, Some(&tx), grove_version)
            .unwrap()
            .expect("batch delete mmr tree");

        // Verify element is gone.
        assert!(db
            .get(EMPTY_PATH, b"mmr", Some(&tx), grove_version)
            .unwrap()
            .is_err());

        // Recreate and verify fresh start.
        db.insert(
            EMPTY_PATH,
            b"mmr",
            Element::empty_mmr_tree(),
            None,
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("recreate mmr tree");

        db.mmr_tree_append(
            EMPTY_PATH,
            b"mmr",
            b"fresh".to_vec(),
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("append to recreated mmr");

        let count = db
            .mmr_tree_leaf_count(EMPTY_PATH, b"mmr", Some(&tx), grove_version)
            .unwrap()
            .expect("leaf count");
        assert_eq!(count, 1, "recreated MMR should have 1 leaf");
    }

    #[test]
    fn test_partial_batch_delete_non_merk_tree_cleans_data_storage() {
        // Exercises the non-Merk delete cleanup in
        // apply_partial_batch_with_element_flags_update (line ~3239, ~3337).
        let grove_version = GroveVersion::latest();
        let db = make_empty_grovedb();
        let tx = db.start_transaction();

        // Insert a DenseAppendOnlyFixedSizeTree.
        db.insert(
            EMPTY_PATH,
            b"dense",
            Element::empty_dense_tree(3),
            None,
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("insert dense tree");

        // Populate data storage with dense tree values.
        for i in 0..3u8 {
            db.dense_tree_insert(EMPTY_PATH, b"dense", vec![i; 32], Some(&tx), grove_version)
                .unwrap()
                .expect("insert dense tree value");
        }

        // The tree is non-empty (has 3 entries). Use DeleteChildren to skip
        // the emptiness check but still perform post-apply storage cleanup.
        let ops = vec![QualifiedGroveDbOp::delete_tree_op(
            vec![],
            b"dense".to_vec(),
            grovedb_merk::tree_type::TreeType::DenseAppendOnlyFixedSizeTree(3),
            SubelementsDeletionBehavior::DeleteChildren,
        )];

        let batch_options = Some(BatchApplyOptions::default());

        db.apply_partial_batch(
            ops,
            batch_options,
            |_cost, _left_over_ops| Ok(vec![]),
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("partial batch delete non-merk tree");

        // Verify element is gone.
        assert!(db
            .get(EMPTY_PATH, b"dense", Some(&tx), grove_version)
            .unwrap()
            .is_err());

        // Recreate and verify fresh start.
        db.insert(
            EMPTY_PATH,
            b"dense",
            Element::empty_dense_tree(3),
            None,
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("recreate dense tree");

        db.dense_tree_insert(
            EMPTY_PATH,
            b"dense",
            vec![99u8; 32],
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("insert into recreated dense tree");

        let elem = db
            .get(EMPTY_PATH, b"dense", Some(&tx), grove_version)
            .unwrap()
            .expect("get recreated dense tree");
        match elem {
            Element::DenseAppendOnlyFixedSizeTree(count, _, _) => {
                assert_eq!(count, 1, "recreated dense tree should have count 1");
            }
            _ => panic!("expected DenseAppendOnlyFixedSizeTree element"),
        }
    }

    // ===================================================================
    // InsertIfNotExists and InsertWithKnownToNotAlreadyExist tests
    // ===================================================================

    #[test]
    fn test_batch_insert_if_not_exists_succeeds_for_new_key() {
        // InsertIfNotExists should succeed when the key does not exist.
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);

        let ops = vec![QualifiedGroveDbOp::insert_if_not_exists_op(
            vec![TEST_LEAF.to_vec()],
            b"new_key".to_vec(),
            Element::new_item(b"value".to_vec()),
        )];

        db.apply_batch(ops, None, None, grove_version)
            .unwrap()
            .expect("insert_if_not_exists should succeed for new key");

        let result = db
            .get([TEST_LEAF].as_ref(), b"new_key", None, grove_version)
            .unwrap()
            .expect("get inserted item");
        assert_eq!(result, Element::new_item(b"value".to_vec()));
    }

    #[test]
    fn test_batch_insert_if_not_exists_errors_when_key_exists() {
        // InsertIfNotExists (with error_if_exists=true) should fail when key exists.
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);

        // Insert an item first
        db.insert(
            [TEST_LEAF].as_ref(),
            b"existing",
            Element::new_item(b"original".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("insert original");

        // Try to insert at the same key with insert_if_not_exists
        let ops = vec![QualifiedGroveDbOp::insert_if_not_exists_op(
            vec![TEST_LEAF.to_vec()],
            b"existing".to_vec(),
            Element::new_item(b"new_value".to_vec()),
        )];

        let result = db.apply_batch(ops, None, None, grove_version).unwrap();

        assert!(
            result.is_err(),
            "insert_if_not_exists should fail when key exists, got: {:?}",
            result,
        );

        // Original value should be preserved
        let val = db
            .get([TEST_LEAF].as_ref(), b"existing", None, grove_version)
            .unwrap()
            .expect("get existing");
        assert_eq!(val, Element::new_item(b"original".to_vec()));
    }

    #[test]
    fn test_batch_insert_if_not_exists_or_skip_silently_skips() {
        // InsertIfNotExists with error_if_exists=false should silently skip
        // when the key already exists.
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);

        // Insert an item first
        db.insert(
            [TEST_LEAF].as_ref(),
            b"existing",
            Element::new_item(b"original".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("insert original");

        // Use insert_if_not_exists_or_skip (error_if_exists=false)
        let ops = vec![QualifiedGroveDbOp::insert_if_not_exists_or_skip_op(
            vec![TEST_LEAF.to_vec()],
            b"existing".to_vec(),
            Element::new_item(b"new_value".to_vec()),
        )];

        db.apply_batch(ops, None, None, grove_version)
            .unwrap()
            .expect("insert_if_not_exists_or_skip should succeed (skip)");

        // Original value should be preserved
        let val = db
            .get([TEST_LEAF].as_ref(), b"existing", None, grove_version)
            .unwrap()
            .expect("get existing");
        assert_eq!(val, Element::new_item(b"original".to_vec()));
    }

    #[test]
    fn test_batch_insert_only_known_to_not_already_exist() {
        // InsertWithKnownToNotAlreadyExist should succeed for a new key.
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);

        let ops = vec![
            QualifiedGroveDbOp::insert_only_known_to_not_already_exist_op(
                vec![TEST_LEAF.to_vec()],
                b"brand_new".to_vec(),
                Element::new_item(b"data".to_vec()),
            ),
        ];

        db.apply_batch(ops, None, None, grove_version)
            .unwrap()
            .expect("insert_only_known_to_not_already_exist should succeed");

        let result = db
            .get([TEST_LEAF].as_ref(), b"brand_new", None, grove_version)
            .unwrap()
            .expect("get inserted item");
        assert_eq!(result, Element::new_item(b"data".to_vec()));
    }

    #[test]
    fn test_batch_insert_if_not_exists_with_flags_update() {
        // Test InsertIfNotExists through the apply_batch_with_element_flags_update
        // code path (with element flags function).
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);
        let tx = db.start_transaction();

        // Insert an item first
        db.insert(
            [TEST_LEAF].as_ref(),
            b"flagged",
            Element::new_item(b"original".to_vec()),
            None,
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("insert original");

        // Try insert_if_not_exists with element flags (uses the flags update path)
        let ops = vec![QualifiedGroveDbOp::insert_if_not_exists_op(
            vec![TEST_LEAF.to_vec()],
            b"flagged".to_vec(),
            Element::new_item(b"new_value".to_vec()),
        )];

        let batch_options = Some(BatchApplyOptions {
            validate_insertion_does_not_override: false,
            ..Default::default()
        });

        let result = db
            .apply_batch_with_element_flags_update(
                ops,
                batch_options,
                |_cost, _old_flags, _new_flags| Ok(false),
                |_flags, _removed_key_bytes, _removed_value_bytes| {
                    Ok((NoStorageRemoval, NoStorageRemoval))
                },
                Some(&tx),
                grove_version,
            )
            .unwrap();

        assert!(
            result.is_err(),
            "insert_if_not_exists via flags update should fail when key exists: {:?}",
            result,
        );

        // Original should be preserved
        let val = db
            .get([TEST_LEAF].as_ref(), b"flagged", Some(&tx), grove_version)
            .unwrap()
            .expect("get existing");
        assert_eq!(val, Element::new_item(b"original".to_vec()));
    }

    #[test]
    fn test_batch_insert_if_not_exists_or_skip_with_flags_update() {
        // Test InsertIfNotExists (skip mode) through the flags update path.
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);
        let tx = db.start_transaction();

        // Insert an item first
        db.insert(
            [TEST_LEAF].as_ref(),
            b"flagged2",
            Element::new_item(b"original".to_vec()),
            None,
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("insert original");

        // Use insert_if_not_exists_or_skip with element flags
        let ops = vec![QualifiedGroveDbOp::insert_if_not_exists_or_skip_op(
            vec![TEST_LEAF.to_vec()],
            b"flagged2".to_vec(),
            Element::new_item(b"new_value".to_vec()),
        )];

        let batch_options = Some(BatchApplyOptions {
            validate_insertion_does_not_override: false,
            ..Default::default()
        });

        db.apply_batch_with_element_flags_update(
            ops,
            batch_options,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("insert_if_not_exists_or_skip via flags update should succeed (skip)");

        // Original should be preserved
        let val = db
            .get([TEST_LEAF].as_ref(), b"flagged2", Some(&tx), grove_version)
            .unwrap()
            .expect("get existing");
        assert_eq!(val, Element::new_item(b"original".to_vec()));
    }

    #[test]
    fn test_batch_insert_if_not_exists_new_key_with_flags_update() {
        // Test InsertIfNotExists for a new key through the flags update path.
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);
        let tx = db.start_transaction();

        let ops = vec![QualifiedGroveDbOp::insert_if_not_exists_op(
            vec![TEST_LEAF.to_vec()],
            b"new_flagged".to_vec(),
            Element::new_item(b"fresh".to_vec()),
        )];

        let batch_options = Some(BatchApplyOptions {
            validate_insertion_does_not_override: false,
            ..Default::default()
        });

        db.apply_batch_with_element_flags_update(
            ops,
            batch_options,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _removed_key_bytes, _removed_value_bytes| {
                Ok((NoStorageRemoval, NoStorageRemoval))
            },
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("insert_if_not_exists should succeed for new key via flags update");

        let val = db
            .get(
                [TEST_LEAF].as_ref(),
                b"new_flagged",
                Some(&tx),
                grove_version,
            )
            .unwrap()
            .expect("get new item");
        assert_eq!(val, Element::new_item(b"fresh".to_vec()));
    }

    // ===================================================================
    // Debug formatting tests for new op variants
    // ===================================================================

    #[test]
    fn test_debug_format_insert_if_not_exists_ops() {
        // Verify Debug formatting covers the new InsertIfNotExists variants
        let op_error = QualifiedGroveDbOp::insert_if_not_exists_op(
            vec![b"path".to_vec()],
            b"key".to_vec(),
            Element::new_item(b"val".to_vec()),
        );
        let debug_str = format!("{:?}", op_error);
        assert!(
            debug_str.contains("Insert If Not Exists (error on existing)"),
            "unexpected debug format: {}",
            debug_str,
        );

        let op_skip = QualifiedGroveDbOp::insert_if_not_exists_or_skip_op(
            vec![b"path".to_vec()],
            b"key".to_vec(),
            Element::new_item(b"val".to_vec()),
        );
        let debug_str = format!("{:?}", op_skip);
        assert!(
            debug_str.contains("Insert If Not Exists (skip on existing)"),
            "unexpected debug format: {}",
            debug_str,
        );

        let op_known = QualifiedGroveDbOp::insert_only_known_to_not_already_exist_op(
            vec![b"path".to_vec()],
            b"key".to_vec(),
            Element::new_item(b"val".to_vec()),
        );
        let debug_str = format!("{:?}", op_known);
        assert!(
            debug_str.contains("Insert With Known To Not Already Exist"),
            "unexpected debug format: {}",
            debug_str,
        );
    }

    #[test]
    fn test_batch_rejects_key_longer_than_255_bytes() {
        let grove_version = GroveVersion::latest();
        let db = make_empty_grovedb();
        let tx = db.start_transaction();

        // Create a key that is 256 bytes long (one byte over the limit)
        let oversized_key = vec![b'x'; 256];
        let ops = vec![QualifiedGroveDbOp::insert_or_replace_op(
            vec![],
            oversized_key,
            Element::new_item(b"value".to_vec()),
        )];

        let result = db.apply_batch(ops, None, Some(&tx), grove_version).unwrap();
        assert!(
            result.is_err(),
            "batch with oversized key should be rejected"
        );
        match result {
            Err(Error::InvalidInput(msg)) => {
                assert!(
                    msg.contains("255"),
                    "error should mention the 255 byte limit, got: {msg}"
                );
            }
            Err(other) => panic!("expected InvalidInput error, got: {:?}", other),
            Ok(_) => unreachable!(),
        }

        // Verify that a key of exactly 255 bytes is accepted
        let max_key = vec![b'y'; 255];
        let ops = vec![QualifiedGroveDbOp::insert_or_replace_op(
            vec![],
            max_key,
            Element::new_item(b"value".to_vec()),
        )];
        db.apply_batch(ops, None, Some(&tx), grove_version)
            .unwrap()
            .expect("batch with 255-byte key should succeed");
    }

    #[test]
    fn test_apply_operations_without_batching_is_not_atomic() {
        // Demonstrates that apply_operations_without_batching is NOT atomic:
        // if the second operation fails, the first operation's side-effects
        // are still committed to the database.
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);
        let tx = db.start_transaction();

        // Op 1: Insert a valid item under TEST_LEAF -- this should succeed.
        // Op 2: Insert an item under a non-existent subtree -- this should fail.
        let ops = vec![
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![TEST_LEAF.to_vec()],
                b"key1".to_vec(),
                Element::new_item(b"value1".to_vec()),
            ),
            QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"nonexistent_subtree".to_vec()],
                b"key2".to_vec(),
                Element::new_item(b"value2".to_vec()),
            ),
        ];

        // The overall call should fail because the second op targets a
        // subtree that does not exist.
        let result = db.apply_operations_without_batching(ops, None, Some(&tx), grove_version);
        assert!(
            result.unwrap().is_err(),
            "should fail because the second op targets a non-existent subtree"
        );

        // Despite the failure, the first operation was already committed
        // (non-atomic behavior). We can observe this by reading key1.
        let element = db
            .get([TEST_LEAF].as_ref(), b"key1", Some(&tx), grove_version)
            .unwrap()
            .expect("first op should have been committed despite later failure");
        assert_eq!(element, Element::new_item(b"value1".to_vec()));
    }

    #[test]
    fn test_batch_reference_hop_count_capped_to_max() {
        // Audit L2: Verify that even if a reference specifies
        // max_reference_hop = Some(255), the effective recursion depth is
        // capped to MAX_REFERENCE_HOPS (10).
        //
        // We build a chain of MAX_REFERENCE_HOPS + 1 references (11 hops)
        // ending at an item.  With the cap enforced, this should fail with
        // ReferenceLimit because 10 < 11.  Without the cap, 255 >= 11 would
        // allow all hops to succeed.
        use crate::operations::get::MAX_REFERENCE_HOPS;

        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);

        let chain_len = MAX_REFERENCE_HOPS + 1; // 11 references before the item
        let mut batch = Vec::new();

        // Insert the base item that the chain ultimately points to.
        batch.push(QualifiedGroveDbOp::insert_or_replace_op(
            vec![TEST_LEAF.to_vec()],
            b"item".to_vec(),
            Element::new_item(b"value".to_vec()),
        ));

        // Build chain: ref_0 -> ref_1 -> ... -> ref_{chain_len-1} -> item
        // ref_{chain_len-1} points to "item".
        // ref_i points to ref_{i+1} for i < chain_len-1.
        for i in (0..chain_len).rev() {
            let key = format!("ref_{}", i).into_bytes();
            let target_key = if i == chain_len - 1 {
                b"item".to_vec()
            } else {
                format!("ref_{}", i + 1).into_bytes()
            };

            // Only the first reference in the chain (ref_0) carries the
            // user-specified hop limit of 255.  The others use None
            // (which defaults to MAX_REFERENCE_HOPS inside the batch
            // resolution code).
            let max_hops = if i == 0 { Some(255u8) } else { None };

            batch.push(QualifiedGroveDbOp::insert_or_replace_op(
                vec![TEST_LEAF.to_vec()],
                key,
                Element::new_reference_with_hops(
                    ReferencePathType::AbsolutePathReference(vec![TEST_LEAF.to_vec(), target_key]),
                    max_hops,
                ),
            ));
        }

        // With the cap in place, the batch should fail because 11 hops
        // exceed the capped limit of MAX_REFERENCE_HOPS (10).
        let result = db.apply_batch(batch, None, None, grove_version).unwrap();
        assert!(
            matches!(result, Err(Error::ReferenceLimit)),
            "expected ReferenceLimit error due to hop cap, got: {:?}",
            result,
        );

        // Verify that a chain of exactly MAX_REFERENCE_HOPS still succeeds
        // with max_reference_hop = Some(255), proving the cap allows up to
        // MAX_REFERENCE_HOPS hops.
        let db = make_test_grovedb(grove_version);
        let ok_chain_len = MAX_REFERENCE_HOPS; // 10 references before the item
        let mut batch = Vec::new();

        batch.push(QualifiedGroveDbOp::insert_or_replace_op(
            vec![TEST_LEAF.to_vec()],
            b"ok_item".to_vec(),
            Element::new_item(b"ok_value".to_vec()),
        ));

        for i in (0..ok_chain_len).rev() {
            let key = format!("ok_ref_{}", i).into_bytes();
            let target_key = if i == ok_chain_len - 1 {
                b"ok_item".to_vec()
            } else {
                format!("ok_ref_{}", i + 1).into_bytes()
            };

            let max_hops = if i == 0 { Some(255u8) } else { None };

            batch.push(QualifiedGroveDbOp::insert_or_replace_op(
                vec![TEST_LEAF.to_vec()],
                key,
                Element::new_reference_with_hops(
                    ReferencePathType::AbsolutePathReference(vec![TEST_LEAF.to_vec(), target_key]),
                    max_hops,
                ),
            ));
        }

        db.apply_batch(batch, None, None, grove_version)
            .unwrap()
            .expect("chain of exactly MAX_REFERENCE_HOPS with hop cap should succeed");
    }
}
