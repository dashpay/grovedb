//! Grove protocol version 4.
//!
//! Introduced behaviourally identical to [`GROVE_V3`](super::v3::GROVE_V3),
//! and no longer is. GroveDB 6.1.1 shipped it and Dash Platform 5.0
//! (protocol version 14) runs it, so new gates land in
//! [`GROVE_V5`](super::v5::GROVE_V5). Flipped from V3:
//!
//! - `apply_batch.delete_tree_cleanup_type_source: 1` — a batch `DeleteTree`
//!   uses the stored element's ACTUAL type to select cleanup namespaces,
//!   rejecting a declared/stored mismatch that involves an indexed tree.
//!   V1..V3 keep taking the declared type at face value. The stored element
//!   comes from data the apply already loads (the emptiness pre-scan's own
//!   read, or the old value the merk delete surfaces through the old-value
//!   observer), so V4 charges exactly the V1..V3 cost — the gate exists
//!   because it flips an accepted/rejected outcome, not because of cost.
//!
//! - `apply_batch.delete_tree_recursive_secondary_cleanup: 1` — full and
//!   partial batch `DeleteTree` cleanup sweeps each descendant's indexed
//!   secondary namespaces (issue #888). V1..V3 retain primary-only recursion
//!   and the separate top-level secondary pass: even empty secondary sweeps
//!   charge additional seeks, reads, and hashes for ordinary trees. Direct
//!   deletion already swept descendants' secondaries and is unchanged.
//!
//! - `apply_batch.overwrite_indexed_cleanup_inspection: 1` — a batch
//!   overwrite (with tree-override protection off, references included)
//!   classifies the element it displaces to detect an indexed tree being
//!   overwritten, scheduling its per-axis secondary storage for cleanup or
//!   refusing the ambiguous case. The old bytes come from the node the merk
//!   walk fetched anyway to rewrite the key, so — like the gate above —
//!   V1..V3 cost is charged exactly and only the accepted/rejected outcome
//!   is gated.
//!
//! - `proof.terminal_non_merk_tree_child_hash: 1` — a V1 proof that reports a
//!   `CommitmentTree` / `MmrTree` / `BulkAppendTree` /
//!   `DenseAppendOnlyFixedSizeTree` as a terminal result (query targets the
//!   tree element itself, no lower layer) carries the tree's state root in a
//!   `KVValueHashFeatureTypeWithChildHash` node, and the verifier requires it.
//!   V1..V3 emit a bare `KVValueHash`, which hashes only `(key, value_hash)`
//!   and so leaves the element bytes — including the entry count callers read
//!   — free for a prover to forge under a genuine root hash. Gated because it
//!   flips a rejected/accepted outcome and because deriving the state root
//!   costs the prover extra storage reads and hash calls.
//!
//! - `proof.chunk_proof_row_binding: 1` — a trunk or branch chunk proof
//!   (`prove_trunk_chunk` / `prove_branch_chunk`) carries every tree and
//!   reference row as `KVValueHashFeatureTypeWithChildHash`, with the child
//!   Merk root, the non-Merk tree's state root, or the referenced value hash,
//!   and the verifier requires that node for every such row. V1..V3 emit a
//!   bare `KVValueHash` and the verifier waives the value-hash check for any
//!   row that deserializes as a tree, so the returned tree metadata (type,
//!   aggregate count or sum, root key) is unbound and an item can be disguised
//!   as a tree under a genuine root hash. Indexed-tree rows, whose three-input
//!   binding no proof node carries, are refused by the prover and rejected by
//!   the verifier. Gated because it flips an accepted/rejected outcome and
//!   because deriving each child root costs the prover storage reads and hash
//!   calls.
//!
//! - `proof.axis_descent_in_v1_envelope: 1` — the V1 proof envelope carries
//!   axis-ordered descents into indexed trees
//!   (`ProofBytes::IndexedTreeAxisDescent`): a proof over the queried
//!   per-axis secondary in place of the primary descent, with the
//!   secondary-root attestation recomputed by the verifier rather than
//!   supplied raw. V1..V3 refuse the shape on both sides. Gated because it
//!   adds an acceptance rule to the live V1 envelope.
//!
//! - `proof.sum_budget_in_v1_envelope: 1` — the V1 proof envelope carries
//!   sum-budget windows (`ProofBytes::SumBudgetWindow`): an ordinary Merk
//!   proof over exactly the window the budget walk scanned, whose stop
//!   condition the verifier attests by replaying the engine's fold over the
//!   proved elements. V1..V3 refuse the shape on both sides. Gated because
//!   it adds an acceptance rule to the live V1 envelope.
//!
//! - `path_query_methods.terminal_keys: 1` — `PathQuery::terminal_keys`
//!   resolves conditional subquery branches per queried item (first matching
//!   conditional wins, default branch as fallback), so keys never selected by
//!   the query no longer contribute terminal keys (issue #689). V1..V3 keep
//!   the legacy walk that expands every conditional branch before the items.
//!   Gated because terminal keys shape the absence-proof result set assembled
//!   by verifiers and the `query_keys_optional` result set.
//!
//! - `element.path_query_push: 1` — the trusted (non-proof) query walk
//!   serves per-instance limits (`Query::limit`, "top k per parent") and
//!   reconciles subquery descents by total *consumed* budget (rows plus
//!   empty-subtree charges) instead of returned rows only, aligning the
//!   read path's global-limit accounting with the prover's shared-counter
//!   accounting for nested empty subtrees. It also fixes issue #690: an
//!   empty inner result eats a limit slot only when nothing was skipped.
//!   V1..V3 keep the legacy v0 accounting, where e.g. `limit=2,
//!   offset=1` can return a single element. Proof generation rejects
//!   non-zero offsets and never runs this path, so only trusted-read
//!   result sets are gated.
//!
//! - `path_query_methods.merge: 1` — `PathQuery::merge` requires every input
//!   to agree on `left_to_right` (typed error on conflict) and propagates the
//!   shared direction to the merged root, and merges limited path queries by
//!   *lifting*: an input's global `SizedQuery::limit` becomes its merged
//!   branch's per-instance cap (`Query::limit`) — exact, because the branch
//!   instance executes once — and per-instance limits ride along on their
//!   branches. Limits merge only as exclusive grafts: a limited input
//!   landing at the merged root, or two colliding limited branches, are
//!   refused with typed errors. V1..V3 keep the long-standing behavior (all
//!   limits refused; input directions dropped). Gated because merged queries
//!   feed proofs and both sides must re-derive the identical merged query.
//!
//! - `path_query_methods.unified_read_mode: 1` — `PathQuery` read modes
//!   (axis-ordered and sum-budget reads carried in `Query::read_mode`) are
//!   served by the unified dispatch (`run_path_query`, and the unified
//!   prove/verify as they land). V1..V3 reject any read-mode-bearing query
//!   with `NotSupported` at every entry point — those versions also reject
//!   the version-2 `Query` wire encoding outright, so the slot's `0` value
//!   is the in-process mirror of that fail-closed decode.
//!
//! - `path_query_methods.per_instance_query_limits: 1` — per-instance
//!   limits (`Query::limit`: a fresh result budget per execution instance
//!   of a query node, alongside the global `SizedQuery::limit`) are served
//!   on trusted reads. Proofs still reject them until the V1
//!   prover/verifier learn the accounting. V1..V3 reject any query
//!   carrying one with `NotSupported` at every entry point — those
//!   versions also reject the version-3 `Query` wire encoding outright,
//!   so the slot's `0` value is the in-process mirror of that fail-closed
//!   decode.
//!
//! - `operations.flat_drop.drop_flat_subtree: 1` and
//!   `operations.flat_drop.batch_delete_tree_drop_flat: 1` — the
//!   flat-subtree drop family (issue #848): `GroveDb::drop_flat_subtree`
//!   and the `SubelementsDeletionBehavior::DropFlat` batch behavior remove
//!   a populated subtree's element from its parent Merk in O(1) —
//!   no emptiness check, no content sweep — and stage the subtree's
//!   storage prefixes (primary plus, for indexed primaries, all three
//!   axis secondaries) in a durable redo record committed atomically with
//!   the delete. Reclamation happens outside consensus via DB-level range
//!   tombstones (immediately when GroveDB owns the transaction, at the
//!   next `flush_pending_prefix_drops` otherwise) and never contributes
//!   to the operation's returned cost. The caller declares the subtree
//!   contains no child subtrees; a false declaration leaks the children's
//!   storage (unreachable, invisible to hashes/proofs/sync) but never
//!   corrupts state. V1..V3 hold both slots at 0 and fail closed. Gated
//!   because the drop's cost class (O(1) versus O(contents)) and the
//!   accepted/rejected outcome for non-empty trees are both
//!   consensus-observable.
//!
//! - `apply_batch.keyless_op_cost_dispatch: 1` — keyless append-only ops
//!   (`CommitmentTreeInsert`, `MmrTreeAppend`, `BulkAppend`,
//!   `DenseTreeInsert`) reach the cost dispatch in the estimated-cost batch
//!   structure, filed under unique synthetic keys so every append is
//!   charged. V1..V3 silently skip them — the append estimates as free,
//!   the under-estimate behind issue #812's admission-control bypass —
//!   preserved so historical admission decisions replay identically. The
//!   apply path is unaffected on every version (preprocessing rewrites
//!   keyless ops before the batch structure is built).
//!
//! - `apply_batch.backward_references_maintenance: 1` — batches maintain
//!   backward references: planner preparation with retained old-value
//!   reads, the partial-batch participant gate, each op's `BackwardsReferences`
//!   declaration checked from the value the write reads anyway, and
//!   `DontCheck` required for `DropFlat`. A `Delete` of a populated
//!   tree or a tree replacement declared `Check` is scanned; a
//!   `DeleteTree` never is, `DeleteChildren` checking the declaration on
//!   its cleanup walk instead.
//! - `apply_batch.move_element: 1` — batches accept `GroveOp::Move`, which
//!   renames a key within its parent and copies the stored nodes of
//!   everything under it to the new key's storage prefixes. A new
//!   operation: nothing that applies on V1..V3 changes.
//! - `apply_batch.reference_through_conditional_insert: 1` — a reference a
//!   batch resolves through a pending `InsertIfNotExists` reaches the
//!   element already stored at that key when there is one, instead of the
//!   op's element, which a skip-mode insert never writes. V1..V3 commit
//!   such a reference to the unwritten element, which `verify_grovedb`
//!   reports; preserved for replay.
//! - `apply_batch.non_merk_parent_keyed_ops_rejection: 1` — batch execution
//!   refuses ordinary keyed ops at a level whose parent is a non-Merk data
//!   tree (`CommitmentTree`, `MmrTree`, `BulkAppendTree`, `DenseTree`,
//!   `PrivateDocumentStore`), whether the parent already exists or is
//!   created in the same batch. V1..V3 let such ops run through ordinary
//!   Merk dispatch: the level's Merk root is committed into the parent
//!   element's hash while the element keeps its typed metadata, so the
//!   acknowledged write is unreachable through typed readers and
//!   `verify_grovedb` reports the subtree corrupted (issue #900). Gated
//!   because it flips an accepted batch into a refused one. Typed append
//!   ops are unaffected on every version (preprocessing rewrites them at
//!   the parent level).
//!
//! - `operations.average_case.average_case_commitment_tree_insert: 1` and
//!   `operations.worst_case.worst_case_commitment_tree_insert: 1` — the
//!   `CommitmentTreeInsert` estimation arms charge the depth-derived
//!   upper-bound model (full ommer cascade, dense-buffer recompute, epoch
//!   compaction, flags-bounded element load). V1..V3 keep the legacy
//!   constants (average-case 33 Sinsemilla / 554-byte frontier; worst-case
//!   64 / 1066 but no compaction), which are NOT upper bounds — preserved
//!   for replay only. Gated because downstream the estimate is the
//!   admission bound: raising it ungated would make already-committed
//!   shield transitions re-validate as under-funded and brick sync.
//!
//! - `operations.average_case.average_case_backward_references_fan_out: 1`
//!   and `operations.worst_case.worst_case_backward_references_fan_out: 1`
//!   — batch estimation charges the backward-references family's derived
//!   fan-out (registration, chain propagation, cascade deletion), bounded
//!   by the apply path's budgets (≤32 referrers per item, ≤10-hop chains,
//!   1 referrer per reference), and models the internal
//!   `ReplaceBackwardReferenceFamilyMember` op. V1..V3 keep estimating the
//!   family as plain elements (their apply path rejects it in batches, so
//!   the legacy figures were never admission-relevant) — preserved for
//!   replay.
//!
//! - `operations.average_case.average_case_propagated_aggregate_kind: 1` —
//!   each level of an average-case batch estimate reports the aggregate of
//!   its own tree type to the op writing its tree element in the parent,
//!   so a sum, count or count-sum tree inserted in the same batch as its
//!   contents is sized as that tree. V1..V3 report an aggregate only for
//!   indexed trees and size every other one as a plain tree, leaving its
//!   aggregate bytes (9 per axis, 16 for a big sum) out of the estimate's
//!   added bytes, below what the apply adds; preserved for replay. Gated
//!   because the estimate is the admission bound.
//!
//! - `operations.average_case.average_case_sum_item_cost_size: 1` — an
//!   average-case insert or replace sizes a `SumItem` or `ItemWithSumItem`
//!   (wrapped or not) by the specialized cost the apply writes it with,
//!   which charges the sum value at its fixed 9-byte width. V1..V3 size it
//!   by its serialized size on insert, and an `ItemWithSumItem` that way on
//!   replace, up to 8 bytes per item below what the apply charges;
//!   preserved for replay. Gated because the estimate is the admission
//!   bound.
//!
//! - `operations.worst_case.worst_case_sum_item_cost_size: 1` — a
//!   worst-case insert or replace sizes a `SumItem` or `ItemWithSumItem`
//!   (wrapped or not) by the specialized cost the apply writes it with,
//!   which charges the sum value at its fixed 9-byte width and counts a
//!   wrapper's byte. V1..V3 size it by its serialized size on insert, an
//!   `ItemWithSumItem` that way on replace and a wrapped `SumItem` without
//!   its wrapper byte, up to 8 bytes per item below what the apply charges,
//!   so the "worst case" was not an upper bound; preserved for replay.
//!   Gated because the estimate is the admission bound.
//!
//! - `bulk_append_tree_versions.cost.append_storage_accounting: 1` and
//!   `commitment_tree_versions.cost.frontier_save_storage_accounting: 1` —
//!   the append-only family (`BulkAppendTree`, `CommitmentTree`,
//!   `PrivateDocumentStore`) charges every append the FIXED per-append model
//!   (issue #822): the entry's long-term footprint as `added_bytes` — its
//!   share of the eventual chunk blob (plus the variable format's four-byte
//!   per-entry prefix unless the owner declared a fixed entry size, as the
//!   commitment tree and the private document store do) plus the epoch's
//!   share of the blob framing and MMR nodes — and churn as `replaced_bytes`
//!   — its buffer slot and path record (epoch 1 included, nothing read to
//!   size them) and its own bytes again as its part of the blob rewrite —
//!   plus the buffer's fixed root-maintenance model and the compaction's
//!   hashes and commit-time puts amortized as per-chunk bounds over the
//!   epoch (one blake3 and one seek per append at `chunk_power` ≥ 7). The
//!   compacting append writes the blob, the MMR nodes and the persisted MMR
//!   root (new key `r`) prepaid — `KeyValueStorageCost::prepaid()`, which
//!   the commit path bills no bytes and no seek — and is charged the same
//!   as any other append, seek count included; a reopened tree reads the
//!   persisted root instead of bagging the peaks' blobs. V1..V3 keep issuing every data put with no cost
//!   information, which bills key + value as new storage every time — ≈ 2×
//!   the bytes that persist, with the whole ≈ 630 KB blob landing on one
//!   append per epoch at `chunk_power` 11. Stored chunks, roots and proofs
//!   are identical under both; gated because the figures are fees.
//!
//! - `commitment_tree_versions.cost.frontier_cost_model: 1` — the Sinsemilla
//!   frontier is charged a fixed, depth-derived model on every append: 33
//!   Sinsemilla hashes (the 32-deep root walk plus the average ommer merge)
//!   and a 554-byte frontier (the average over the position space) loaded
//!   at open and replaced at save — instead of `32 + trailing_ones(position)`
//!   hashes and the position's actual serialized size. With the gates above,
//!   a `CommitmentTreeInsert` costs the same at every position; the only
//!   residual is the commit-time seek count of a compacting append's MMR
//!   puts (bounded, once per epoch). V1..V3 keep the actual figures; gated
//!   because the figures are fees.
//!
//! - `dense_tree_versions.root_maintenance: 1` — the dense fixed-sized Merkle
//!   tree (the buffer of `BulkAppendTree`, `CommitmentTree` and
//!   `PrivateDocumentStore`, and the `DenseAppendOnlyFixedSizeTree` element)
//!   writes one fixed-size path record per insert (key `b'h' || position`:
//!   the position's value hash and the node hash of every position on its
//!   ancestor path) and derives an insert's ancestor hashes from earlier
//!   inserts' records: O(height) reads and hashes, ONE record write, and a
//!   one-record read for the root. Every insert is charged a fixed,
//!   height-derived model (`v1_insert_model_cost`: the reads and hashes
//!   averaged over a full buffer, rounded up) plus its two
//!   position-independent puts, so the cost of an append no longer depends
//!   on the buffer position. V1..V3 keep no intermediate hashes and
//!   re-derive the root from every filled position on every insert —
//!   O(count) per insert, O(2^chunk_power) at the end of each epoch, which
//!   was the dominant per-append cost of the shielded pool at `chunk_power`
//!   11 (≈ 2k reads and ≈ 4k blake3 calls on the last insert of every
//!   epoch). Stored values, positions, proofs and roots are identical under
//!   both; a buffer filled under V1..V3 is caught up from its values by the
//!   V4 inserts that need it (read-only, billed the same model, over with
//!   the epoch the switch happened in). Gated because the work — and so the
//!   fee — moves, and because V4 writes keys V1..V3 never read.
//!
//! - `insert.validate_indexed_child_for_variant: 1` — a
//!   `ProvableCountProvableSumIndexedTree` primary also accepts a bare
//!   `SumItem` child, on the direct and the batch path. The tree aggregates
//!   it as a count of one and its sum, which is every input its count, sum
//!   and average axes read. V1..V3 keep refusing it as not carrying a count
//!   explicitly.
//!
//! - `insert.add_element_on_transaction: 2` — a directly inserted
//!   `Reference` / `ReferenceWithSumItem` (i) binds the value hash of its
//!   terminal's STORED bytes, wrapper included for a `NonCounted`-wrapped
//!   terminal, which is what the batch resolver has always committed to
//!   (issue #858; v1 hashed the looked-through terminal, so the same
//!   reference written directly and in a batch produced different roots),
//!   and (ii) is refused with `CyclicReference` if its chain runs back
//!   through the position being written. v1 resolved the chain from the
//!   target alone and read the stale element still stored at that position,
//!   so overwriting the item `B` of `A -> B` with a reference to `A` looked
//!   acyclic and committed `A -> B -> A`, after which every `get`, proof and
//!   `verify_grovedb` on either key failed. The batch path already refuses
//!   it. (iii) It is refused with `InvalidInput` if its chain terminates at
//!   a tree element, which the batch resolver has always rejected; v1
//!   accepted it and committed only `H(tree element bytes)`, a hash that does
//!   not bind the subtree's contents, so the row could not be proved and
//!   subtree changes never disturbed it. (iv) A directly inserted non-empty
//!   indexed-tree element (PCIT / PSIT / PCPSIT) has its claimed secondary
//!   root keys validated against the STORED element's canonical values
//!   (issue #897). v1 opened each secondary Merk with the incoming key and
//!   compared the returned root key against that same input — circular, so
//!   any existing node key of the secondary (every row is one) passed and
//!   committed the hash of a non-root node, authenticating a strict subtree
//!   of the index as the whole index. Gated because (i) moves a committed
//!   root and (ii)/(iii)/(iv) flip an accepted/rejected outcome.
//!
//! - `operations.non_merk_tree.subtree_discovery: 1` — recursive discovery
//!   includes non-Merk descendants for cleanup without traversing their data
//!   as Merk nodes (issue #890). V1..V3 preserve the historical traversal,
//!   including its costs for empty namespaces and failures for populated ones.
//!
//! - `operations.non_merk_tree.parent_element_rewrap: 1` — a typed append to
//!   a `NonCounted`-wrapped non-Merk data tree (`CommitmentTree`, `MmrTree`,
//!   `BulkAppendTree`, `DenseAppendOnlyFixedSizeTree`) restores the wrapper
//!   when it rewrites the tree's parent-Merk element, on the direct append
//!   paths and on the batch `ReplaceNonMerkTreeRoot` rebuild alike. V1..V3
//!   rebuild the element bare, so the first append silently strips the
//!   wrapper and flips the tree's contribution to a `CountTree` /
//!   `CountSumTree` parent from 0 to 1 — changing the parent aggregate and
//!   the root hash — preserved for replay. `PrivateDocumentStore` restored
//!   its wrapper at every version: the type cannot exist before GROVE_V4,
//!   so its preservation never altered a released outcome.
//!
//! - `storage_costs.add_basic_storage_removal_to_sectioned_storage_removal:
//!   1` — combining a `BasicStorageRemoval` with a `SectionedStorageRemoval`
//!   folds the basic bytes into the default identifier's `UNKNOWN_EPOCH`
//!   entry while PRESERVING the rest of the default section (issue #683).
//!   V1..V3 keep the shipped arithmetic, which drops the mutated default
//!   section in three of the four `Add`/`AddAssign` arms, undercounting
//!   removed bytes — preserved to reproduce historical cost results.
//!   Identity-owned sections are unaffected; Drive accounts for the default
//!   section as system removals, separately from identity fee refunds.
//!
//! - `apply_batch.same_batch_reference_target_prediction: 1`: a reference
//!   written in the same batch as an update of its target commits to the
//!   bytes the target stores. A target the batch has already written is
//!   hashed from those bytes; one still to be written is predicted once,
//!   through Merk's own just-in-time value update for the put the apply
//!   performs. V1..V3 assume a sum item keeps its stored flags, so when the
//!   flags update merges them (an owned item updated in a later epoch, an
//!   unowned one gaining an owner) the reference commits to bytes never
//!   stored and the grove stops verifying; they also refuse a sum item
//!   replaced by an item, or the reverse, that applies on its own. Gated
//!   because it moves a committed root and flips a rejected/accepted
//!   outcome.
//!
//! - `merk_versions.tree.just_in_time_value_update: 1`: a replacement
//!   whose flags update leaves the flags unchanged is charged for the bytes
//!   it stores. V1..V3 keep the measurement taken with the old value's
//!   flags, so a replacement whose own flags differ in length fails its
//!   commit with a storage cost mismatch. A round that rewrites the flags
//!   and then restores the put's value also restores its value-defined
//!   cost, so a sum item or tree measured again is measured with the cost
//!   of the bytes it holds. Gated because it changes tracked costs and
//!   flips a failed commit into a successful one.
//!
//! It exists so that fixes which change released behaviour have somewhere to
//! land. GROVE_V3 is live, so a fix that alters an accepted/rejected outcome,
//! a committed root hash, or a tracked cost cannot be applied unconditionally
//! — nodes carrying it would diverge from nodes that do not. Such a fix bumps
//! the relevant slot here and branches on it, leaving V1..V3 untouched.
//!
//! This version is now live too: a fix of that kind bumps a slot in
//! [`GROVE_V5`](super::v5::GROVE_V5), which `GroveVersion::latest()`
//! resolves to, and leaves V1..V4 untouched.

use crate::version::grovedb_versions::GroveDBAggregateSumPathQueryMethodVersions;
use crate::version::{
    bulk_append_tree_versions::{BulkAppendTreeCostVersions, BulkAppendTreeVersions},
    commitment_tree_versions::{CommitmentTreeCostVersions, CommitmentTreeVersions},
    dense_tree_versions::DenseTreeVersions,
    grovedb_versions::{
        GroveDBApplyBatchVersions, GroveDBElementMethodVersions,
        GroveDBOperationsAverageCaseVersions, GroveDBOperationsDeleteUpTreeVersions,
        GroveDBOperationsDeleteVersions, GroveDBOperationsFlatDropVersions,
        GroveDBOperationsGetVersions, GroveDBOperationsIndexedAxisVersions,
        GroveDBOperationsInsertVersions, GroveDBOperationsNonMerkTreeVersions,
        GroveDBOperationsPrivateDocumentStoreVersions, GroveDBOperationsProofVersions,
        GroveDBOperationsQueryVersions, GroveDBOperationsVersions,
        GroveDBOperationsWorstCaseVersions, GroveDBPathQueryMethodVersions, GroveDBQueryLimits,
        GroveDBReplicationVersions, GroveDBStorageCostVersions, GroveDBVersions,
    },
    merk_versions::{
        MerkAverageCaseCostsVersions, MerkBatchVersions, MerkCostModelVersions, MerkProofVersions,
        MerkTreeVersions, MerkVersions, MerkWorstCaseCostsVersions,
    },
    mmr_versions::{MmrCostVersions, MmrVersions},
    GroveVersion,
};

pub const GROVE_V4: GroveVersion = GroveVersion {
    protocol_version: 4,
    grovedb_versions: GroveDBVersions {
        apply_batch: GroveDBApplyBatchVersions {
            apply_batch_structure: 0,
            apply_body: 0,
            continue_partial_apply_body: 0,
            apply_operations_without_batching: 0,
            apply_batch: 0,
            apply_partial_batch: 0,
            open_batch_transactional_merk_at_path: 0,
            open_batch_merk_at_path: 0,
            apply_batch_with_element_flags_update: 0,
            apply_partial_batch_with_element_flags_update: 0,
            estimated_case_operations_for_batch: 0,
            delete_tree_cleanup_type_source: 1,
            delete_tree_recursive_secondary_cleanup: 1,
            overwrite_indexed_cleanup_inspection: 1,
            keyless_op_cost_dispatch: 1,
            add_on_op_collision: 1,
            non_merk_parent_keyed_ops_rejection: 1,
            // v1: batches maintain backward references — planner
            // preparation with retained old-value reads, the partial-batch
            // participant gate, per-op BackwardsReferences declarations, and
            // DontCheck required for DropFlat.
            backward_references_maintenance: 1,
            // v1: batches accept `GroveOp::Move` (issue #1014).
            move_element: 1,
            // v1: a reference resolved through a skipped InsertIfNotExists
            // reaches the element already stored there.
            reference_through_conditional_insert: 1,
            // v1: a reference written in the same batch as its target's
            // update predicts the target's stored bytes through Merk's own
            // just-in-time value update.
            same_batch_reference_target_prediction: 1,
            // v0: every operation is counted for repeats, keyless appends included.
            keyless_append_repeats: 0,
            // v0: tree inserts of different types at one key are applied, the
            // child Merk keeping the first one's type.
            same_key_tree_type_conflict: 0,
            tree_insert_above_emptied_level: 0,
            // v0: a tree the batch also fills skips the insert checks.
            filled_tree_insert_checks: 0,
            // v0: the mirror reads an entry with `Merk::get`.
            indexed_mirror_entry_read: 0,
            indexed_mirror_row_key: 0,
        },
        element: GroveDBElementMethodVersions {
            delete: 0,
            delete_with_sectioned_removal_bytes: 0,
            delete_into_batch_operations: 0,
            element_at_key_already_exists: 0,
            get: 0,
            get_optional: 0,
            get_from_storage: 0,
            get_optional_from_storage: 1,
            get_with_absolute_refs: 0,
            get_value_hash: 0,
            get_specialized_cost: 0,
            value_defined_cost: 0,
            value_defined_cost_for_serialized_value: 0,
            specialized_costs_for_key_value: 0,
            required_item_space: 0,
            required_item_with_sum_item_space: 0,
            required_reference_with_sum_item_space: 0,
            insert: 0,
            insert_into_batch_operations: 0,
            insert_if_not_exists: 0,
            insert_if_not_exists_into_batch_operations: 0,
            // v1: reads the previous value through the Merk tree (sees
            // uncommitted MerkCache state) instead of committed storage.
            insert_if_changed_value: 1,
            insert_subtree_if_changed: 0,
            insert_if_changed_value_into_batch_operations: 0,
            insert_reference: 0,
            insert_reference_into_batch_operations: 0,
            insert_subtree: 0,
            insert_subtree_into_batch_operations: 0,
            get_query: 0,
            get_aggregate_sum_query: 0,
            get_query_values: 0,
            get_query_apply_function: 0,
            get_path_query: 0,
            get_sized_query: 0,
            get_aggregate_sum_query_apply_function: 0,
            // Bumped from 0 → 1: v1 no longer decrements the outer limit when
            // a subquery's emptiness was caused by offset skips rather than a
            // true no-match (issue #690), serves per-instance limits
            // (`Query::limit`) and reconciles subquery descents by total
            // consumed budget (rows plus empty-subtree charges) instead of
            // returned rows only — see the module-level doc above. v0 keeps
            // the legacy accounting for shipped grove versions.
            path_query_push: 1,
            aggregate_sum_path_query_push: 0,
            query_item: 0,
            basic_push: 0,
            basic_aggregate_sum_push: 0,
            serialize: 0,
            serialized_size: 0,
            deserialize: 0,
            get_with_value_hash: 0,
            insert_reference_if_changed_value: 0,
            aggregate_sum_query_item: 0,
        },
        operations: GroveDBOperationsVersions {
            get: GroveDBOperationsGetVersions {
                get: 0,
                get_caching_optional: 0,
                follow_reference: 0,
                ref_path_follow_reference: 0,
                get_raw: 0,
                get_raw_caching_optional: 0,
                get_raw_optional: 0,
                get_raw_optional_caching_optional: 0,
                has_raw: 0,
                check_subtree_exists_invalid_path: 0,
                average_case_for_has_raw: 0,
                average_case_for_has_raw_tree: 0,
                average_case_for_get_raw: 0,
                average_case_for_get: 0,
                average_case_for_get_tree: 0,
                worst_case_for_has_raw: 0,
                worst_case_for_get_raw: 0,
                worst_case_for_get: 0,
                is_empty_tree: 0,
                follow_reference_once: 0,
            },
            insert: GroveDBOperationsInsertVersions {
                insert: 0,
                // v1: automatic backward-reference maintenance, observing old
                // values in Merks retained for the write.
                insert_on_transaction: 1,
                // v2: a directly inserted Reference binds the value hash of its
                // terminal's STORED bytes (wrapper included for a NonCounted
                // terminal), matching what the batch reference resolver has
                // always committed to. v1 (GROVE_V3) hashed the looked-through
                // terminal, so direct and batch writes of the same reference
                // disagreed on the root (issue #858). v2 also refuses a
                // reference whose chain runs back through the position being
                // written: v1 resolved from the target alone and read the
                // stale element still stored at that position, so an
                // overwrite could commit a cycle every later read fails on.
                // The batch path already refuses it.
                // It also refuses a reference whose terminal is a tree
                // element, matching the batch resolver; v1 accepted it and
                // committed a hash that does not bind the subtree's contents.
                add_element_on_transaction: 2,
                insert_if_not_exists: 0,
                insert_if_not_exists_return_existing_element: 0,
                insert_if_changed_value: 0,
                // v1: a ProvableCountProvableSumIndexedTree primary also accepts a
                // bare SumItem (see the module docs).
                validate_indexed_child_for_variant: 1,
                provable_count_provable_big_sum_tree_creation: 0,
                big_sum_tree_twins_creation: 0,
                convert_to_big_sum_tree: 0,
            },
            delete: GroveDBOperationsDeleteVersions {
                delete: 0,
                // v1: clearing a non-Merk data tree (MmrTree, BulkAppendTree,
                // DenseAppendOnlyFixedSizeTree, CommitmentTree,
                // PrivateDocumentStore) also resets the parent element to its
                // canonical empty state and propagates, instead of leaving a
                // stale count/commitment over the cleared payload (issue
                // #893).
                clear_subtree: 1,
                delete_with_sectional_storage_function: 0,
                delete_if_empty_tree: 0,
                delete_if_empty_tree_with_sectional_storage_function: 0,
                // v1: a pending `DeleteTree` with `SubelementsDeletionBehavior::Skip`
                // no longer counts as removing its child when deciding whether
                // the tree being deleted is empty, as on the apply path, which
                // drops such a delete when the child is not empty. v0
                // (GROVE_V1..V3) counts it, and deletes the parent without
                // cleanup over the child it leaves behind.
                delete_operation_for_delete_internal: 1,
                // v1: reuse the already-open parent Merk when deleting a
                // non-empty child tree instead of reopening the parent layer
                // with the child's tree type (issue #686). v0 (GROVE_V1..V3)
                // keeps the legacy reopen byte-for-byte for replay
                // compatibility.
                // v2: automatic backward-reference maintenance with cached
                // old-value observation, one route for both declarations;
                // `DontCheck` refuses a participant it finds.
                delete_internal_on_transaction: 2,
                average_case_delete_operation_for_delete: 0,
                worst_case_delete_operation_for_delete: 0,
            },
            delete_up_tree: GroveDBOperationsDeleteUpTreeVersions {
                delete_up_tree_while_empty: 0,
                delete_up_tree_while_empty_with_sectional_storage: 0,
                delete_operations_for_delete_up_tree_while_empty: 0,
                add_delete_operations_for_delete_up_tree_while_empty: 0,
                average_case_delete_operations_for_delete_up_tree_while_empty: 0,
                worst_case_delete_operations_for_delete_up_tree_while_empty: 0,
            },
            query: GroveDBOperationsQueryVersions {
                query_encoded_many: 0,
                query_many_raw: 0,
                get_proved_path_query: 0,
                query: 0,
                query_item_value: 0,
                query_item_value_or_sum: 0,
                query_aggregate_sums: 0,
                query_aggregate_count_on_range: 0,
                query_aggregate_sum_on_range: 0,
                query_aggregate_count_and_sum_on_range: 0,
                query_sums: 0,
                query_raw: 0,
                query_keys_optional: 0,
                query_raw_keys_optional: 0,
                follow_element: 0,
                run_path_query: 0,
            },
            indexed_axis: GroveDBOperationsIndexedAxisVersions {
                read: 0,
                prove_single_path: 0,
                verify_single_path: 0,
                big_sum_axis: 0,
                reconcile_secondaries: 0,
            },
            proof: GroveDBOperationsProofVersions {
                prove_query: 0,
                prove_query_many: 0,
                prove_query_non_serialized: 1, // v1 supports MmrTree/BulkAppendTree proof generation
                prove_trunk_chunk: 1,
                prove_trunk_chunk_non_serialized: 1,
                prove_branch_chunk: 0,
                prove_branch_chunk_non_serialized: 0,
                prove_bulk_position_range: 0,
                verify_bulk_position_range_proof: 0,
                verify_query_with_options: 0,
                verify_query_raw: 0,
                verify_layer_proof: 0,
                verify_query: 0,
                verify_subset_query: 0,
                verify_query_with_absence_proof: 0,
                verify_subset_query_with_absence_proof: 0,
                verify_query_with_chained_path_queries: 0,
                verify_query_get_parent_tree_info_with_options: 0,
                terminal_non_merk_tree_child_hash: 1, // bind terminal non-Merk tree element bytes to the parent value_hash
                chunk_proof_row_binding: 1, // bind every tree / reference row of a trunk or branch chunk proof
                axis_descent_in_v1_envelope: 1, // axis-ordered descents in the V1 envelope (ReadMode::Axis)
                sum_budget_in_v1_envelope: 1, // sum-budget windows in the V1 envelope (ReadMode::SumBudget)
                count_offset_reference_empty_tree_rows: 0,
                // 0 = a layer with subquery branches under a per-instance cap
                // is proven in full, as 6.1.1 shipped; truncation is GROVE_V5
                instance_cap_layer_truncation: 0,
                unreported_empty_tree_row_charge: 0,
                subquery_descent_on_key: 0,
            },
            average_case: GroveDBOperationsAverageCaseVersions {
                add_average_case_get_merk_at_path: 0,
                average_case_merk_replace_tree: 1,
                average_case_merk_insert_tree: 0,
                average_case_merk_delete_tree: 0,
                average_case_merk_insert_element: 0,
                average_case_merk_replace_element: 0,
                average_case_merk_patch_element: 0,
                average_case_merk_delete_element: 0,
                add_average_case_has_raw_cost: 0,
                add_average_case_has_raw_tree_cost: 0,
                add_average_case_get_raw_cost: 0,
                add_average_case_get_raw_tree_cost: 0,
                add_average_case_get_cost: 0,
                average_case_commitment_tree_insert: 1,
                average_case_backward_references_fan_out: 1,
                average_case_propagated_aggregate_kind: 1,
                average_case_sum_item_cost_size: 1,
                average_case_finalize: 0,
                average_case_indexed_secondary_mirror: 0,
                average_case_layer_key_size: 0,
            },
            worst_case: GroveDBOperationsWorstCaseVersions {
                add_worst_case_get_merk_at_path: 0,
                worst_case_merk_replace_tree: 0,
                worst_case_merk_insert_tree: 0,
                worst_case_merk_delete_tree: 0,
                worst_case_merk_insert_element: 0,
                worst_case_merk_replace_element: 0,
                worst_case_merk_patch_element: 0,
                worst_case_merk_delete_element: 0,
                add_worst_case_has_raw_cost: 0,
                add_worst_case_get_raw_tree_cost: 0,
                add_worst_case_get_raw_cost: 0,
                add_worst_case_get_cost: 0,
                worst_case_commitment_tree_insert: 1,
                worst_case_backward_references_fan_out: 1,
                worst_case_sum_item_cost_size: 1,
                worst_case_finalize: 0,
                worst_case_indexed_secondary_mirror: 0,
            },
            // PrivateDocumentStore activates in GROVE_V4.
            private_document_store: GroveDBOperationsPrivateDocumentStoreVersions {
                element_creation: 1,
                insert: 1,
                get_value: 1,
                count: 1,
                // A store's range read and range proofs arrive in GROVE_V5:
                // 6.1.1 shipped V4 without them.
                get_range: 0,
                range_proof: 0,
            },
            // Flat-subtree drop (issue #848) activates in GROVE_V4.
            flat_drop: GroveDBOperationsFlatDropVersions {
                drop_flat_subtree: 1,
                batch_delete_tree_drop_flat: 1,
            },
            // v1: a typed append restores a stored NonCounted wrapper on
            // the rewritten parent element for every non-Merk tree family.
            // V1..V3 keep the released wrapper drop (PrivateDocumentStore
            // excepted) to preserve committed root hashes.
            non_merk_tree: GroveDBOperationsNonMerkTreeVersions {
                subtree_discovery: 1,
                parent_element_rewrap: 1,
            },
        },
        aggregate_sum_path_query_methods: GroveDBAggregateSumPathQueryMethodVersions { merge: 0 },
        path_query_methods: GroveDBPathQueryMethodVersions {
            terminal_keys: 1, // per-item conditional resolution (V4+), see issue #689
            merge: 1,         // direction agreement + per-instance limit lifting (V4+)
            query_items_at_path: 0,
            should_add_parent_tree_at_path: 0,
            unified_read_mode: 1,
            per_instance_query_offsets: 0,
            per_instance_query_limits: 1, // Query::limit served on trusted reads (V4+)
        },
        storage_costs: GroveDBStorageCostVersions {
            // Basic+sectioned removal addition preserves the default section
            // (issue #683); v1..v3 keep the legacy default-section-dropping
            // arithmetic for replay compatibility.
            add_basic_storage_removal_to_sectioned_storage_removal: 1,
        },
        replication: GroveDBReplicationVersions {
            get_subtrees_metadata: 0,
            fetch_chunk: 0,
            start_snapshot_syncing: 0,
            apply_chunk: 0,
        },
        query_limits: GroveDBQueryLimits {
            max_aggregate_sum_query_elements_scanned: 1024,
        },
    },
    merk_versions: MerkVersions {
        batch: MerkBatchVersions { commit: 1 }, // return accumulated batch costs
        average_case_costs: MerkAverageCaseCostsVersions {
            // Bumped from 1 → 2: v2 fixes the Mix-arm divisor on both
            // `replaced_bytes` and `storage_loaded_bytes`. v1 computed
            // `Σ(weight_i · cost_i) / (nodes_updated · total_weight)`
            // (off by a factor of `nodes_updated²` vs the equivalent
            // homogeneous-layer cost); v2 computes
            // `nodes_updated · Σ(weight_i · cost_i) / total_weight`.
            add_average_case_merk_propagate: 2,
            // Bumped from 1 → 2: v2 folds the four `Provable*` tree-type
            // weight fields on `EstimatedSumTrees::SomeSumTrees` into the
            // weighted-average formula. v0/v1 outputs are preserved for
            // already-shipped grove versions (v1 → v0 formula, v2 → v1
            // formula).
            sum_tree_estimated_size: 2,
            // Bumped from 0 → 1: v1 fixes the Mix-arm "average" to a
            // proper weighted average. v0 returned
            // `Σ size_i / Σ weight_i` (low-biased and ignored weights);
            // v1 returns `Σ (size_i · weight_i) / Σ weight_i`.
            value_with_feature_and_flags_size: 1,
            subtree_with_feature_and_flags_size: 0,
            add_average_case_merk_finalize: 0,
        },
        proof: MerkProofVersions {
            // Initial implementation; introduced alongside the V1
            // proof envelope.
            prove_count_offset_on_range: 0,
        },
        tree: MerkTreeVersions {
            // Bumped 0 -> 1: ordinary (Item / Reference) replacements of a
            // specialized value are charged from their own bytes (issue #908).
            put_value: 1,
            // Bumped 0 -> 1: a replacement whose flags update leaves the
            // flags unchanged is measured from the bytes it stores, and a
            // sum item or tree measured again after its value was restored
            // is measured with that value's own value-defined cost.
            just_in_time_value_update: 1,
        },
        worst_case_costs: MerkWorstCaseCostsVersions {
            add_worst_case_merk_finalize: 0,
            add_worst_case_merk_propagate: 0,
        },
        // A write carries every Merk it changed to the root of the grove.
        cost_model: MerkCostModelVersions { propagation: 0 },
    },
    // MMR hash charges: one hash per blake3 merge actually computed —
    // `push` per collapsed peak, `get_root` and `gen_proof` per peak
    // folded during bagging. V1..V3 bill the reads but not these
    // merges. Roots and proofs are bit-identical across both versions;
    // only `hash_node_calls` differs.
    mmr_versions: MmrVersions {
        cost: MmrCostVersions {
            push: 1,
            get_root: 1,
            gen_proof: 1,
        },
    },
    // Compaction hash count: adds the peak-bagging merges the shipped
    // figure omitted, so a compacting append is charged the hashes it
    // actually performs. Chunk bytes and roots are unchanged.
    bulk_append_tree_versions: BulkAppendTreeVersions {
        cost: BulkAppendTreeCostVersions {
            compaction_hash_count: 1,
            // Append storage accounting: each entry's permanent bytes are
            // charged once (its chunk-blob share, at its own append); buffer
            // slot rewrites and the compaction blob are reported as
            // replacements of the bytes they supersede instead of as new
            // storage (issue #822). Stored bytes and roots are unchanged.
            append_storage_accounting: 1,
        },
    },
    // Frontier: the in-place rewrite of `__ct_data__` is reported as a
    // replacement, not new storage (issue #822), and — with the cost model —
    // every append is charged the fixed, depth-derived figure (33 Sinsemilla
    // hashes, a 554-byte frontier loaded and replaced) whatever its
    // position. Frontier bytes and anchors are unchanged.
    commitment_tree_versions: CommitmentTreeVersions {
        cost: CommitmentTreeCostVersions {
            frontier_save_storage_accounting: 1,
            frontier_cost_model: 1,
        },
    },
    // Dense-buffer root maintenance: per-position hash records, so an insert
    // reads, hashes and writes O(height) instead of walking every filled
    // position. Root hashes are unchanged; what moves is the work an append
    // performs and is charged, and the records written beside the values.
    dense_tree_versions: DenseTreeVersions {
        root_maintenance: 1,
    },
};
