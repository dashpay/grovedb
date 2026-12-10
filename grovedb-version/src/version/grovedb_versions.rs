use versioned_feature_core::FeatureVersion;

#[derive(Clone, Debug, Default)]
pub struct GroveDBVersions {
    pub apply_batch: GroveDBApplyBatchVersions,
    pub element: GroveDBElementMethodVersions,
    pub operations: GroveDBOperationsVersions,
    pub aggregate_sum_path_query_methods: GroveDBAggregateSumPathQueryMethodVersions,
    pub path_query_methods: GroveDBPathQueryMethodVersions,
    pub storage_costs: GroveDBStorageCostVersions,
    pub replication: GroveDBReplicationVersions,
    pub query_limits: GroveDBQueryLimits,
}

#[derive(Clone, Debug, Default)]
pub struct GroveDBStorageCostVersions {
    /// `StorageRemovedBytes` addition between basic and sectioned removals.
    ///
    /// Version 0 preserves the legacy behavior where adding basic removal
    /// bytes to an existing default section can drop that default section.
    /// Version 1 reinserts the updated default section.
    pub add_basic_storage_removal_to_sectioned_storage_removal: FeatureVersion,
}

#[derive(Clone, Debug)]
pub struct GroveDBQueryLimits {
    pub max_aggregate_sum_query_elements_scanned: u16,
}

impl Default for GroveDBQueryLimits {
    fn default() -> Self {
        Self {
            max_aggregate_sum_query_elements_scanned: 1024,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct GroveDBAggregateSumPathQueryMethodVersions {
    pub merge: FeatureVersion,
}

#[derive(Clone, Debug, Default)]
pub struct GroveDBPathQueryMethodVersions {
    pub terminal_keys: FeatureVersion,
    pub merge: FeatureVersion,
    pub query_items_at_path: FeatureVersion,
    pub should_add_parent_tree_at_path: FeatureVersion,
    /// Whether `PathQuery` read modes (axis-ordered and sum-budget
    /// reads, `Query::read_mode`) are served.
    ///
    /// - `0` (GROVE_V1..=V3): any `PathQuery` carrying a read mode is
    ///   rejected with `NotSupported` at every read / prove / verify
    ///   entry point. The vocabulary itself still encodes and decodes —
    ///   the gate is about *serving*, so a v4-built query constructed
    ///   ahead of activation fails closed instead of being misread as
    ///   plain key selection (an axis read has empty items; running it
    ///   as key selection would return an empty result masquerading as
    ///   real absence, and a proof would attest to the wrong read).
    /// - `1` (GROVE_V4+): `run_path_query` (and, as they land, the
    ///   unified prove/verify dispatch) serve read-mode queries.
    ///
    /// Prover and verifier read the same slot, so there is no version
    /// at which the two sides can disagree about whether a read-mode
    /// shape exists.
    pub unified_read_mode: FeatureVersion,
    /// Serving gate for per-instance query limits (`Query::limit` —
    /// a fresh result budget for each execution instance of a query
    /// node, i.e. "top k per parent", alongside the global
    /// `SizedQuery::limit`).
    ///
    /// - `0` (GROVE_V1..=V3): any `PathQuery` carrying a per-instance
    ///   limit anywhere is rejected with `NotSupported` at every read /
    ///   prove / verify entry point. The field itself still encodes and
    ///   decodes (`Query` encoding version 3) — the gate is about
    ///   *serving*, so a query built ahead of activation fails closed
    ///   instead of running with its caps silently ignored.
    /// - `1` (GROVE_V4+): trusted reads (the `element.path_query_push`
    ///   v1 engine), V1 proofs, and merges (which lift a merged input's
    ///   global limit onto its exclusive branch) serve per-instance
    ///   limits. Absence-proof assembly and the terminal-keys
    ///   projections keep rejecting them at every version — which keys
    ///   an instance-capped walk carries is data-dependent, so their
    ///   expected-key projections would report keys beyond a cap as
    ///   falsely absent.
    pub per_instance_query_limits: FeatureVersion,
    /// Local committed-count-unit pagination and matching V1 proof/read support.
    /// Zero refuses the field; one serves it on provable count-bearing terminals.
    pub per_instance_query_offsets: FeatureVersion,
}

/// Method versions for the standalone indexed-axis query family — the
/// per-axis reads and the echo-based proof envelopes
/// (`prove/verify_indexed_axis_*` and their per-axis wrappers). These
/// entry points predate this struct and shipped unversioned; the slots
/// exist so the first future divergence bumps a number instead of
/// forking behavior silently. The embedded (V1-envelope) axis shapes
/// are gated separately via
/// `GroveDBOperationsProofVersions::axis_descent_in_v1_envelope`.
#[derive(Clone, Debug, Default)]
pub struct GroveDBOperationsIndexedAxisVersions {
    /// The trusted per-axis reads (`indexed_{count,sum,avg}_*`).
    pub read: FeatureVersion,
    /// The standalone single-path envelope provers
    /// (`prove_indexed_axis_{top_k,top_k_paginated,query,rank_of_key,aggregate_over_value_range}`).
    pub prove_single_path: FeatureVersion,
    /// The matching standalone verifiers.
    pub verify_single_path: FeatureVersion,
    /// Whether the big sum axis (`IndexAxis::BigSum`) is served.
    ///
    /// - `0` (GROVE_V1..=V4): a `PathQuery` whose axis read names the big
    ///   sum axis is refused with `NotSupported` at every read, prove and
    ///   verify entry point. The axis tag still encodes and decodes; the
    ///   gate is about serving, as with
    ///   `GroveDBPathQueryMethodVersions::unified_read_mode`. No tree has
    ///   the axis at these versions, and a query naming it had no encoding
    ///   before it was added, so an absent path must not answer it with an
    ///   empty result.
    /// - `1` (GROVE_V5+): the axis is served on the indexed trees with a
    ///   128-bit sum.
    pub big_sum_axis: FeatureVersion,
    /// How `reconcile_indexed_tree_secondaries` writes its repair.
    ///
    /// - `0` (GROVE_V1..=V4): each row is removed or written by a Merk
    ///   commit of its own, all in one operation of the storage batch, and
    ///   the repaired element is propagated as any changed element is. A
    ///   storage batch keeps a put over a later delete of the same key
    ///   within one operation, so a row whose node an earlier removal
    ///   rewrote stays in storage when it is removed next: gone from the
    ///   secondary's Merk and still read by the ranking reads, which iterate
    ///   storage. A row already in that state cannot be removed. And when
    ///   the repaired tree is an entry of another indexed tree, that tree's
    ///   row for it keeps binding the element's previous hash. Preserved as
    ///   released.
    /// - `1` (GROVE_V5+): each row write is its own operation of the storage
    ///   batch; a stored row its secondary does not link is removed from
    ///   storage directly if it should not exist and written again if it
    ///   should; and the propagation refreshes the enclosing tree's row.
    pub reconcile_secondaries: FeatureVersion,
}

#[derive(Clone, Debug, Default)]
pub struct GroveDBApplyBatchVersions {
    pub apply_batch_structure: FeatureVersion,
    pub apply_body: FeatureVersion,
    pub continue_partial_apply_body: FeatureVersion,
    pub apply_operations_without_batching: FeatureVersion,
    pub apply_batch: FeatureVersion,
    pub apply_partial_batch: FeatureVersion,
    pub open_batch_transactional_merk_at_path: FeatureVersion,
    pub open_batch_merk_at_path: FeatureVersion,
    pub apply_batch_with_element_flags_update: FeatureVersion,
    pub apply_partial_batch_with_element_flags_update: FeatureVersion,
    pub estimated_case_operations_for_batch: FeatureVersion,
    /// Which tree type a batch `DeleteTree` op uses to select the storage
    /// namespaces it cleans up.
    ///
    /// - `0` (V1..V3): the caller-declared `TreeType` carried by the op is
    ///   taken at face value.
    /// - `1` (V4+): the ACTUAL stored type is used instead, and a
    ///   declared/stored mismatch involving an indexed tree is rejected.
    ///   Closes an indexed type-confusion — a declared type hiding a stored
    ///   indexed primary skips the per-axis secondary sweep and leaves
    ///   authenticated stale rows — and a `CommitmentTree` case where the
    ///   declared type sends the op down the wrong emptiness path, orphaning
    ///   its non-Merk data.
    ///
    /// The stored element comes from data the apply already loads (the
    /// emptiness pre-scan's own read, or the old value the merk delete
    /// surfaces through the old-value observer), so V4 charges exactly the
    /// V1..V3 cost per op. The slot still gates the check because it flips
    /// an accepted/rejected outcome — a mismatched delete that V1..V3
    /// accept is refused on V4+ when an indexed tree is involved.
    pub delete_tree_cleanup_type_source: FeatureVersion,
    /// Whether full and partial batch `DeleteTree` cleanup sweeps every
    /// discovered subtree's indexed secondary namespaces (issue #888).
    ///
    /// - `0` (V1..V3): recursively clear primary namespaces only, retaining
    ///   the separate top-level indexed-secondary pass and its costs.
    /// - `1` (V4+): also sweep all three secondary axes for every subtree.
    ///
    /// Empty secondary sweeps still charge seeks, boundary reads, and
    /// prefix hashes, including for ordinary trees. These costs must not
    /// change on released versions. Direct deletion is unaffected: it
    /// already swept secondaries recursively on every version.
    pub delete_tree_recursive_secondary_cleanup: FeatureVersion,
    /// Whether a batch overwrite (`InsertOrReplace` / `Replace` / `Patch`,
    /// with tree-override protection off) classifies the element it
    /// displaces to detect an indexed tree being overwritten.
    ///
    /// - `0` (V1..V3): no classification. Overwrites keep their released
    ///   accepted/rejected outcomes.
    /// - `1` (V4+): the displaced element is classified — the safe subset
    ///   (empty indexed or non-indexed replacement, references included)
    ///   schedules the per-axis secondary storage for cleanup, and an
    ///   ambiguous non-empty indexed replacement is refused. Without this,
    ///   overwriting an indexed primary would orphan its secondary
    ///   namespaces at their derived prefixes.
    ///
    /// The old element bytes come from the node the merk walk fetched
    /// anyway to rewrite the key, surfaced through the old-value observer —
    /// no dedicated stored-element read, so V4 charges exactly the V1..V3
    /// cost per overwrite-capable op. Like
    /// [`Self::delete_tree_cleanup_type_source`] the slot gates behaviour,
    /// not cost: a non-empty indexed replacement that would be accepted
    /// blind on V1..V3 is refused on V4+.
    pub overwrite_indexed_cleanup_inspection: FeatureVersion,
    /// Whether keyless append-only ops (`CommitmentTreeInsert`,
    /// `MmrTreeAppend`, `BulkAppend`, `DenseTreeInsert`) reach the cost
    /// dispatch in the estimated-cost batch structure.
    ///
    /// - `0` (V1..V3): keyless ops are silently skipped when building the
    ///   batch structure, so in the estimated-cost paths the append
    ///   contributes ZERO — the under-estimate behind issue #812's
    ///   admission-control bypass. Preserved for replay: historical blocks
    ///   were admitted under this estimate and must evaluate identically.
    /// - `1` (V4+): the tree key is split off the op's path and the op is
    ///   filed under a unique synthetic key, so every append reaches the
    ///   cost arms and is charged individually.
    ///
    /// The apply path is unaffected on every version: preprocessing
    /// rewrites keyless ops into keyed ops before the batch structure is
    /// built.
    pub keyless_op_cost_dispatch: FeatureVersion,
    /// How the partial-batch continuation files an add-on op (returned by
    /// the `apply_partial_batch*` callback) that lands on a `(path, key)`
    /// the paused batch still has an op pending for.
    ///
    /// - `0` (V1..V3): the add-on op replaces the pending op outright. When
    ///   the pending op is the root propagation of a child tree the batch
    ///   already executed (`ReplaceTreeRootKey` / `InsertTreeWithRootHash`),
    ///   the child's writes are committed but its parent element is
    ///   rewritten from the add-on's bytes — root key `None`, stale
    ///   aggregate, stale hash — orphaning the subtree (issue #708).
    /// - `1` (V4+): a colliding add-on insert is merged with the pending
    ///   root state the way upward propagation merges an in-batch insert
    ///   (element bytes from the add-on, root hash / key / aggregate from
    ///   the batch), provided the tree type is unchanged. Conditional inserts
    ///   error or retain the pending update unchanged; a colliding delete is
    ///   accepted only if the child ended
    ///   the batch empty; a collision with a pending non-Merk root update is
    ///   refused with `InvalidBatchOperation`. An add-on op that duplicates
    ///   a still-unexecuted *user* op of the initial batch is refused by
    ///   the entry point's consistency check (last op wins when that check
    ///   is disabled, as within a single batch).
    ///
    /// Only the continuation is affected: the initial batch structure and
    /// the estimated-cost structures never carry pending ops, so estimation
    /// is unchanged on every version.
    pub add_on_op_collision: FeatureVersion,
    /// Whether batch execution rejects ordinary keyed ops at a level whose
    /// parent is a non-Merk data tree (`CommitmentTree`, `MmrTree`,
    /// `BulkAppendTree`, `DenseAppendOnlyFixedSizeTree`,
    /// `PrivateDocumentStore`).
    ///
    /// - `0` (V1..V3): such ops execute through ordinary Merk dispatch
    ///   against the parent's (empty) Merk namespace. The level's Merk root
    ///   then propagates into the parent element's committed hash while the
    ///   element keeps its typed metadata (e.g. `mmr_size: 0`) and no root
    ///   key — the batch acknowledges a write that typed readers never see,
    ///   the rows are unreachable, and `verify_grovedb` reports the subtree
    ///   corrupted (issue #900). Preserved for replay only.
    /// - `1` (V4+): the level is refused before any write, for parents that
    ///   already exist and for parents created in the same batch alike
    ///   (the batch structure registers a same-batch parent's real tree
    ///   type in the Merk cache, so both reach the same check). Typed
    ///   append operations are unaffected: preprocessing rewrites them into
    ///   `ReplaceNonMerkTreeRoot` ops at the PARENT level, which never
    ///   dispatches into the non-Merk tree's own path.
    pub non_merk_parent_keyed_ops_rejection: FeatureVersion,
    /// Whether batches maintain backward references automatically.
    ///
    /// - `0` (V1..V3): no reference planning. Backward-reference family
    ///   payloads are rejected, ordinary ops run the released executor
    ///   unchanged, and `DropFlat` needs no policy.
    /// - `1` (V4+): the batch is prepared through the backward-references
    ///   planner, whose old-value reads are retained for execution and check
    ///   each op's `BackwardsReferences` declaration; partial batches refuse
    ///   participant mutations through the old-value gate; and `DropFlat`
    ///   requires `DontCheck`.
    ///
    /// This slot owns the batch surface. The live insert and delete routers
    /// are versioned by their own `insert_on_transaction` and
    /// `delete_internal_on_transaction` slots.
    pub backward_references_maintenance: FeatureVersion,
    /// Whether a batch accepts `GroveOp::Move`, which renames a key and
    /// keeps the stored nodes of everything under it (issue #1014).
    ///
    /// - `0` (V1..V3): a batch holding a move is refused before anything is
    ///   read.
    /// - `1` (V4+): moves are applied. No other operation changes.
    pub move_element: FeatureVersion,
    /// What a reference the batch resolves through a pending
    /// `InsertIfNotExists` reaches.
    ///
    /// - `0` (V1..V3): the op's element, whether or not the insert lands. A
    ///   skip-mode insert over a key that already holds an element writes
    ///   nothing, so the reference commits to an element that is never
    ///   stored and `verify_grovedb` reports it. Preserved for replay.
    /// - `1` (V4+): the element already stored at the key when there is
    ///   one (the insert is skipped, or the batch fails on it), found by
    ///   the same existence read the insert's own level makes; the op's
    ///   element otherwise.
    pub reference_through_conditional_insert: FeatureVersion,
    /// How a reference written in a batch gets the value hash of a target
    /// item the same batch updates.
    ///
    /// - `0` (V1..V3): a hand-written copy of Merk's just-in-time value
    ///   update over the target's bytes as the Merk cache holds them. For a
    ///   sum item it assumes the new element keeps the stored flags and does
    ///   not consult the flags update, while the apply stores the flags the
    ///   flags update leaves, so when those differ (an owned item updated in
    ///   a later epoch, an unowned one gaining an owner) the reference
    ///   commits to bytes that are never stored. A sum item replaced by an
    ///   item, or the reverse, is refused.
    /// - `1` (V4+): once the batch has written the target, the hash of the
    ///   bytes it stores; before, Merk's own just-in-time value update run on
    ///   the stored and new bytes with the put the apply performs, once per
    ///   target. The reference commits to exactly the bytes the apply stores,
    ///   for every item kind, every answer of the flags update and every
    ///   order the batch writes the reference and its target in.
    pub same_batch_reference_target_prediction: FeatureVersion,
    /// Whether a batch may carry the same keyless append more than once
    /// (issue #1031). `QualifiedGroveDbOp::verify_consistency_of_operations`
    /// reads it.
    ///
    /// - `0` (V1..V4): every operation is counted for repeats, so a batch
    ///   carrying the same `CommitmentTreeInsert`, `MmrTreeAppend`,
    ///   `BulkAppend`, `DenseTreeInsert` or `PrivateDocumentStoreInsert` twice
    ///   fails the consistency check, though the same appends applied one by
    ///   one are accepted.
    /// - `1` (V5+): only keyed operations are counted. Each keyless append
    ///   lands at its tree's next position and the batch preprocessing keeps
    ///   every one in order, so the batch stores what the same appends applied
    ///   one by one store.
    ///
    /// Every other consistency check, and every cost, is the same on both. The
    /// slot gates an accepted/rejected outcome: a batch V1..V4 refuse is
    /// accepted on V5+.
    pub keyless_append_repeats: FeatureVersion,
    /// What a batch does with tree inserts of different tree types at one
    /// key. Only a batch applied with
    /// `BatchApplyOptions::disable_operation_consistency_check` gets this
    /// far: the consistency check refuses any two operations at one key.
    ///
    /// - `0` (V1..V4): the batch is applied. The child Merk is reserved with
    ///   the first insert's tree type and the later insert does not change
    ///   it, while the stored element takes the last insert's flags. When
    ///   the batch also writes under the key, a `Tree` then a `SumTree` is
    ///   stored as a `Tree` and the sum is lost, and a `SumTree` then a
    ///   `Tree` is stored as a `Tree` over a child written as a sum tree,
    ///   which `verify_grovedb` reports. Preserved for replay.
    /// - `1` (V5+): the batch is refused with `InvalidBatchOperation`
    ///   before anything is written.
    ///
    /// Repeated tree inserts of one tree type are unchanged on every
    /// version (the last one's flags are stored), and so are the
    /// estimated-cost structures, which do not make this check. The two
    /// inserts are also told apart when the child Merk was already open
    /// before the first of them, as in the second segment of a partial
    /// batch whose first segment read under the key. The slot gates an
    /// accepted/rejected outcome: a batch V1..V4 apply is refused on V5+.
    /// Any other value is an `UnknownVersionMismatch` error.
    pub same_key_tree_type_conflict: FeatureVersion,
    /// The element a batch stores for a Merk aggregate tree (a sum or count
    /// tree of any kind) it inserts above a level it ran and left empty: the
    /// batch also carries operations at the tree's own path, and none of them
    /// leaves a key there (a delete of a key that is not stored, or deletes
    /// of every key). The batch's upward propagation reads it.
    ///
    /// - `0` (V1..V4): the stored element is rebuilt from the aggregate the
    ///   level reports. An empty Merk reports none, so a plain `Tree` is
    ///   stored in place of the tree the caller sent, and sums and counts
    ///   written under it later never reach its parent. A `NonCounted`
    ///   wrapper stays around that plain tree; a `NotSummed` or
    ///   `NotCountedOrSummed` one cannot wrap it, so the batch fails.
    /// - `1` (V5+): the tree the caller sent is stored, with a zero
    ///   aggregate: what the same insert stores when the batch carries no
    ///   operation under it. The worst-case estimate, whose levels report no
    ///   aggregate, sizes such an insert as the caller's element too.
    ///
    /// A conditional insert (`InsertIfNotExists`) is left out and keeps the
    /// `0` outcome on every version: with operations under its tree it is not
    /// resolved against the stored element, so supplying its type could
    /// replace the type of an empty tree the key already holds.
    ///
    /// The slot gates the stored element, so the root hash and the cost, and
    /// an accepted/rejected outcome for the two wrapped forms.
    pub tree_insert_above_emptied_level: FeatureVersion,

    /// Which checks hold for a tree a batch both creates and writes into.
    ///
    /// Upward propagation replaces the insert of such a tree with the root
    /// state the level below it computed, so the insert is never applied as
    /// an insert, and the checks made there on the caller's element are not
    /// reached.
    ///
    /// - `0` (V1..V4): those checks are made only for a tree the batch
    ///   leaves untouched. A tree it also fills is written with axes that
    ///   are not canonical, with root keys or aggregates claimed for an
    ///   indexed tree, wrapped in `NonCounted`, `NotSummed` or
    ///   `NotCountedOrSummed` under a parent that does not take the wrapper,
    ///   or as an entry its indexed parent's child rule refuses. Frozen: it
    ///   is what GroveDB 6.1.1 does.
    /// - `1` (V5+): every element a batch is handed is checked where it
    ///   enters the batch (an indexed tree is empty and has canonical axes,
    ///   a `PrivateDocumentStore` is empty with a valid config), and a tree
    ///   written from propagated root state is checked against its parent
    ///   where it is applied (the wrapper rules, and the child rule of an
    ///   indexed parent). For these checks the batch is refused with the
    ///   error the same insert gives without operations under it.
    ///
    /// Two rules of an insert are left out on every value, so the slot does
    /// not promise that a filled tree is refused wherever the insert alone
    /// is. An entry of an indexed tree that has no root key may not claim an
    /// aggregate when it is inserted alone; filled, it is taken and stores
    /// the aggregate its contents give. And the checks on what the key
    /// already holds (`validate_insertion_does_not_override`,
    /// `validate_insertion_does_not_override_tree`, `InsertIfNotExists`) are
    /// not made for a filled tree, which is written without reading its key.
    ///
    /// The slot gates an accepted/rejected outcome. No tracked cost changes
    /// for a batch both values accept.
    pub filled_tree_insert_checks: FeatureVersion,

    /// How the indexed-tree mirror reads an entry of the primary, before
    /// the level's apply (the old state) and after it (the new state).
    ///
    /// - `0` (V1..V4): with `Merk::get`. Where the path to the key leaves
    ///   the nodes in memory, that read fetches the key from storage. The
    ///   level's writes are only pending there, so an entry the level
    ///   removed can still be returned. The mirror then sees no change and
    ///   leaves the entry's row in every secondary. Whether it happens
    ///   depends on the shape of the primary around the removed node.
    /// - `1` (V5+): by walking the primary's tree from its root. The walk
    ///   follows the tree as it stands, pending writes included, so a
    ///   removed key is absent and its rows are always removed, in a later
    ///   segment of a partial batch as well.
    ///
    /// Gated because it changes a committed root (for a removal that kept
    /// its row, the secondary no longer holds it) and tracked costs. That
    /// removal is charged for the row's delete. A write whose path the
    /// batch had not loaded before the capture (one arriving from inside a
    /// child of the primary) is charged fewer seeks and loaded bytes: the
    /// walk loads the path once and the apply reuses it, where version 0
    /// reads the key from storage on its own. Storage costs are otherwise
    /// the same on both.
    ///
    /// The average-case batch estimate reads this slot too, so it reserves
    /// what the selected read can fetch: four nodes per touched entry on
    /// `0`, two walks of the primary's estimated levels on `1`.
    pub indexed_mirror_entry_read: FeatureVersion,
    /// The keys by which the average case of a batch sizes the rows of a
    /// touched entry of an indexed tree, which are keyed by the key of the
    /// entry and name it.
    ///
    /// - `0` (V1..V5): the keys of the layer of the primary alone. An entry
    ///   under a longer key than the layer gives its keys has rows
    ///   estimated shorter than they are written.
    /// - `1` (V6): the longer of those and the key of the entry.
    pub indexed_mirror_row_key: FeatureVersion,
}

#[derive(Clone, Debug, Default)]
pub struct GroveDBOperationsVersions {
    pub get: GroveDBOperationsGetVersions,
    pub insert: GroveDBOperationsInsertVersions,
    pub delete: GroveDBOperationsDeleteVersions,
    pub delete_up_tree: GroveDBOperationsDeleteUpTreeVersions,
    pub query: GroveDBOperationsQueryVersions,
    pub proof: GroveDBOperationsProofVersions,
    pub indexed_axis: GroveDBOperationsIndexedAxisVersions,
    pub average_case: GroveDBOperationsAverageCaseVersions,
    pub worst_case: GroveDBOperationsWorstCaseVersions,
    pub private_document_store: GroveDBOperationsPrivateDocumentStoreVersions,
    pub flat_drop: GroveDBOperationsFlatDropVersions,
    pub non_merk_tree: GroveDBOperationsNonMerkTreeVersions,
}

/// Version slots shared by the non-Merk data-tree families
/// (`CommitmentTree`, `MmrTree`, `BulkAppendTree`,
/// `DenseAppendOnlyFixedSizeTree`, `PrivateDocumentStore`).
#[derive(Clone, Debug, Default)]
pub struct GroveDBOperationsNonMerkTreeVersions {
    /// Recursive discovery of non-Merk descendant namespaces (issue #890).
    ///
    /// - `0` (V1..V3): traverse every tree as Merk storage, preserving
    ///   historical costs for empty namespaces and errors for populated ones.
    /// - `1` (V4+): include non-Merk descendants in cleanup without decoding
    ///   their records as Merk nodes. They cannot contain child subtrees.
    pub subtree_discovery: FeatureVersion,
    /// How a typed write (a direct append, or the batch
    /// `ReplaceNonMerkTreeRoot` op every batch append preprocesses into)
    /// rebuilds the parent-Merk element that anchors the tree.
    ///
    /// - `0` (V1..V3): the rebuilt element is written BARE, so a stored
    ///   `NonCounted(tree)` loses its wrapper on its first append. That
    ///   flips the tree's contribution to a `CountTree` / `CountSumTree`
    ///   parent from 0 to 1, changing the parent aggregate and with it the
    ///   root hash. The one exception is `PrivateDocumentStore`, whose
    ///   wrapper was always restored: the element type cannot exist before
    ///   `GROVE_V4`, so preserving it never altered a released outcome.
    /// - `1` (V4+): the wrapper is restored for every family.
    ///
    /// Every rewrite path already reads the old element (flags are
    /// preserved from it), so the version costs no extra read — the slot
    /// gates the fix because restoring the wrapper moves a committed root
    /// hash and rewrites the wrapper's serialized bytes that V1..V3
    /// dropped.
    pub parent_element_rewrap: FeatureVersion,
}

/// Version slots for the flat-subtree drop family (issue #848): O(1)
/// removal of a populated subtree that is declared to contain no child
/// subtrees, with storage reclaimed by DB-level range tombstones driven
/// from a durable redo record.
///
/// Like [`GroveDBOperationsPrivateDocumentStoreVersions`], these slots are
/// **capability gates**, not implementation selectors: slot value `0`
/// means the operation is unavailable and fails closed with a
/// version-mismatch error; `1` means the v1 implementation is active.
/// `GROVE_V1`..`GROVE_V3` hold every slot at `0`; `GROVE_V4` flips them to
/// `1`.
///
/// `GroveDb::flush_pending_prefix_drops` is deliberately ungated: it only
/// reclaims storage for redo records that a gated operation already
/// created, never touches the root hash, and is a no-op when no records
/// exist.
#[derive(Clone, Debug, Default)]
pub struct GroveDBOperationsFlatDropVersions {
    /// The standalone `GroveDb::drop_flat_subtree` operation.
    pub drop_flat_subtree: FeatureVersion,
    /// The `SubelementsDeletionBehavior::DropFlat` behavior on batch
    /// `DeleteTree` ops.
    pub batch_delete_tree_drop_flat: FeatureVersion,
}

/// Version slots for the PrivateDocumentStore operation family.
///
/// Unlike most families, these slots act as **capability gates**, not
/// implementation selectors: slot value `0` means the operation (and the
/// element type itself, via `element_creation`) is unavailable and fails
/// closed with a version-mismatch error; `1` means the v1 implementation is
/// active. `GROVE_V1`..`GROVE_V3` hold every slot at `0` — the
/// `PrivateDocumentStore` element (discriminant 24) cannot be created or
/// operated on under released protocol versions. `GROVE_V4` flips them to
/// `1`.
///
/// Note this does NOT gate `Element::deserialize` — the element bincode
/// codec stays protocol-independent (append-only discriminants, see the
/// doc on `GroveDBElementMethodVersions::serialize`). The gate lives at
/// the write/read operation entry points and at element insertion.
#[derive(Clone, Debug, Default)]
pub struct GroveDBOperationsPrivateDocumentStoreVersions {
    /// Creating a `PrivateDocumentStore` element (direct or batch insert of
    /// the element itself).
    pub element_creation: FeatureVersion,
    /// Appending an entry (`private_document_store_insert`, the
    /// `PrivateDocumentStoreInsert` batch op).
    pub insert: FeatureVersion,
    /// Reading an entry by position (`private_document_store_get_value`).
    pub get_value: FeatureVersion,
    /// Reading the entry count (`private_document_store_count`).
    pub count: FeatureVersion,
    /// Reading the entries of a position range
    /// (`private_document_store_get_range`).
    pub get_range: FeatureVersion,
    /// Proving and verifying the entries of a store: a V1 proof's lower
    /// layer for a subquery into a store (the store's bulk append tree,
    /// bound through its committed config), and
    /// `prove_bulk_position_range` / `verify_bulk_position_range_proof` on
    /// a store.
    pub range_proof: FeatureVersion,
}

#[derive(Clone, Debug, Default)]
pub struct GroveDBOperationsGetVersions {
    pub get: FeatureVersion,
    pub get_caching_optional: FeatureVersion,
    pub follow_reference: FeatureVersion,
    pub ref_path_follow_reference: FeatureVersion,
    pub follow_reference_once: FeatureVersion,
    pub get_raw: FeatureVersion,
    pub get_raw_caching_optional: FeatureVersion,
    pub get_raw_optional: FeatureVersion,
    pub get_raw_optional_caching_optional: FeatureVersion,
    pub has_raw: FeatureVersion,
    pub check_subtree_exists_invalid_path: FeatureVersion,
    pub average_case_for_has_raw: FeatureVersion,
    pub average_case_for_has_raw_tree: FeatureVersion,
    pub average_case_for_get_raw: FeatureVersion,
    pub average_case_for_get: FeatureVersion,
    pub average_case_for_get_tree: FeatureVersion,
    pub worst_case_for_has_raw: FeatureVersion,
    pub worst_case_for_get_raw: FeatureVersion,
    pub worst_case_for_get: FeatureVersion,
    pub is_empty_tree: FeatureVersion,
}

#[derive(Clone, Debug, Default)]
pub struct GroveDBOperationsProofVersions {
    pub prove_query: FeatureVersion,
    pub prove_query_many: FeatureVersion,
    pub prove_query_non_serialized: FeatureVersion,
    pub prove_trunk_chunk: FeatureVersion,
    pub prove_trunk_chunk_non_serialized: FeatureVersion,
    pub prove_branch_chunk: FeatureVersion,
    pub prove_branch_chunk_non_serialized: FeatureVersion,
    pub prove_bulk_position_range: FeatureVersion,
    pub verify_bulk_position_range_proof: FeatureVersion,
    pub verify_query_with_options: FeatureVersion,
    pub verify_query_raw: FeatureVersion,
    pub verify_layer_proof: FeatureVersion,
    pub verify_query: FeatureVersion,
    pub verify_subset_query: FeatureVersion,
    pub verify_query_with_absence_proof: FeatureVersion,
    pub verify_subset_query_with_absence_proof: FeatureVersion,
    pub verify_query_with_chained_path_queries: FeatureVersion,
    pub verify_query_get_parent_tree_info_with_options: FeatureVersion,
    /// Whether a V1 proof binds the element bytes of a **terminally-reported
    /// non-Merk tree** — `CommitmentTree`, `MmrTree`, `BulkAppendTree`,
    /// `DenseAppendOnlyFixedSizeTree`, `PrivateDocumentStore` — to the
    /// `value_hash` its parent Merk commits to. "Terminal" means the query
    /// targets the tree element itself and the prover emits no lower layer.
    /// (`PrivateDocumentStore` cannot exist before V4, so it is always
    /// bound.)
    ///
    /// - `0` (V1..V3): the prover emits a bare `KVValueHash` node and the
    ///   verifier does not require a child hash. That node hashes only
    ///   `(key, value_hash)`, so the serialized element bytes are unbound: a
    ///   prover can serve a forged entry count (an inflated or deflated
    ///   `CommitmentTree` `total_count`, a different MMR size) alongside the
    ///   genuine `value_hash` and still reconstruct the correct root hash.
    /// - `1` (V4+): the prover emits
    ///   `KVValueHashFeatureTypeWithChildHash` carrying the tree's own state
    ///   root, and the verifier requires it, so the merk-level
    ///   `combine_hash(H(value), child_hash) == value_hash` check closes the
    ///   loop. This is exactly the composition the parent commits, since these
    ///   types are written through `insert_subtree`.
    ///
    /// Gated rather than applied unconditionally on two counts. It flips an
    /// accepted/rejected outcome — an upgraded verifier rejects proofs a
    /// released one accepts — and computing the state root costs the prover
    /// extra storage reads and hash calls on a released path. The
    /// non-Merk tree types this covers are the only elements affected;
    /// non-empty **Merk** trees have required the child hash since V3 and
    /// stay bound at every version.
    pub terminal_non_merk_tree_child_hash: FeatureVersion,
    /// Whether a **trunk / branch chunk proof** binds every composite row —
    /// a tree of any kind, or a reference — to the `value_hash` its Merk
    /// commits to.
    ///
    /// A merk chunk proof (`prove_trunk_chunk` / `prove_branch_chunk`) binds
    /// an item row through `KV`, whose value bytes the verifier hashes itself,
    /// but a tree or reference row through `KVValueHash` /
    /// `KVValueHashFeatureType`, whose embedded `value_hash` the merk verifier
    /// treats as opaque. That hash is `combine_hash(H(value), child_root)` for
    /// a tree (`combine_hash(H(value), H(referenced))` for a reference), which
    /// cannot be reproduced from the value bytes alone.
    ///
    /// - `0` (V1..V3): the prover leaves those rows as the merk chunk emitted
    ///   them, and the verifier waives the `H(value) == value_hash` check for
    ///   any row whose bytes deserialize as a tree. The returned tree metadata
    ///   — tree type, aggregate count or sum, root key — is therefore unbound:
    ///   a prover can substitute any tree-family element (or disguise an item
    ///   as a tree) under a genuine root hash. Reference rows never verify at
    ///   all under these versions, since they are not waived.
    /// - `1` (V4+): the prover rewrites every composite row to
    ///   `KVValueHashFeatureTypeWithChildHash` carrying the child Merk root
    ///   (`NULL_HASH` for an empty tree), the non-Merk tree's own state root,
    ///   or the referenced element's value hash, and the verifier requires
    ///   that node for every tree or reference row, closing the loop with the
    ///   merk-level `combine_hash(H(value), child_hash) == value_hash` check.
    ///   Indexed trees commit a three-input hash no proof node can carry, so
    ///   the prover refuses to serve a chunk containing one and the verifier
    ///   rejects any such row rather than return its metadata as verified.
    ///
    /// Gated because it flips an accepted/rejected outcome — an upgraded
    /// verifier rejects the unbound rows released provers emit — and because
    /// deriving each child root costs the prover storage reads and hash
    /// calls the released path never paid.
    pub chunk_proof_row_binding: FeatureVersion,
    /// Whether the V1 proof envelope carries **axis-ordered descents**
    /// into indexed trees (`ProofBytes::IndexedTreeAxisDescent`),
    /// serving `PathQuery`s whose query node holds `ReadMode::Axis`.
    ///
    /// - `0` (V1..V3): the prover refuses axis-shaped queries with
    ///   `NotSupported` and the verifier rejects any proof/query pair
    ///   involving one. These versions also reject the version-2
    ///   `Query` wire encoding outright, so the slot's `0` value is the
    ///   in-process mirror of that fail-closed decode.
    /// - `1` (V4+): the prover emits the axis-descent layer — a proof
    ///   over the queried per-axis **secondary** in place of the primary
    ///   descent — and the verifier accepts it, recomputing the
    ///   secondary-root attestation from the carried secondary proof
    ///   (never trusting 32 raw bytes) before performing the same
    ///   `combine_hash_three` parent binding as the other indexed
    ///   shapes.
    ///
    /// Gated because it adds an acceptance rule to the live V1
    /// envelope: an upgraded verifier accepts proof shapes a released
    /// one rejects. Prover and verifier read the same slot, so there is
    /// no version at which they disagree about whether the shape
    /// exists. Indexed trees themselves cannot exist in pre-V4
    /// production data, so `0` never rejects anything real.
    pub axis_descent_in_v1_envelope: FeatureVersion,
    /// Whether the V1 proof envelope carries **sum-budget windows**
    /// (`ProofBytes::SumBudgetWindow`), serving `PathQuery`s whose root
    /// query node holds `ReadMode::SumBudget` — an ordinary Merk proof
    /// over exactly the window the budget walk scanned, replayed by the
    /// verifier with the engine's own fold arithmetic.
    ///
    /// - `0` (V1..V3): the prover refuses sum-budget queries and the
    ///   verifier rejects any proof/query pair involving one.
    /// - `1` (V4+): served, with the fold replay attesting the stop
    ///   condition (budget reached / match limit / hard scan cap /
    ///   range exhausted).
    ///
    /// Gated because it adds an acceptance rule to the live V1
    /// envelope, same as `axis_descent_in_v1_envelope`.
    pub sum_budget_in_v1_envelope: FeatureVersion,
    /// Whether the global count-offset verifier (a `SizedQuery::offset`
    /// page on a provable count tree) exempts rows resolved through a
    /// reference from its empty-tree value-hash check. A legacy reference to
    /// an empty tree (current writes refuse references to trees) binds its
    /// target through `combine_hash(reference_element_hash, H(target))`,
    /// which the direct-tree check can never match.
    ///
    /// 0 (V1..V4, as 6.1.1 shipped): the check applies to every tree row,
    /// so such a page is refused. 1: resolved references are exempt. Gated
    /// because it turns a rejected proof into an accepted one.
    pub count_offset_reference_empty_tree_rows: FeatureVersion,
    /// How much of a layer a V1 proof carries when the layer has subquery
    /// branches and a per-instance cap (`Query::limit`) is in force there.
    ///
    /// The cap budgets the rows found below the layer's keys, not the keys:
    /// a key whose subtree is empty spends none of it, so the number of keys
    /// the walk needs is known only once the descents have run.
    ///
    /// - `0` (V4, as 6.1.1 shipped; V1..V3 carry `0` as well but refuse a
    ///   per-instance cap before any proof code runs, so only V4 reaches
    ///   this): the layer is proven under the global budget only, so with no global limit it carries every key the layer
    ///   query selects, and the proof grows with the range rather than with
    ///   the page (issue #962). The verifier refuses a layer that hides a
    ///   selected key before the global budget is used up.
    /// - `1` (V5): the prover runs the descents, and once the instance budget
    ///   is spent it proves the layer truncated after the key that spent it,
    ///   hiding the later rows and the range bounds of later queried keys. The verifier reads the layer as a gap-free
    ///   prefix of its query (Merk's upper-bound limit mode) and accepts one
    ///   that stops early only after it has itself seen the budget spent by
    ///   the rows below the keys the layer reveals. A layer that stops with
    ///   budget left is refused, so no owed row can be dropped. Which rows
    ///   are returned does not change, and an empty subtree still spends no
    ///   instance budget.
    ///
    /// Gated because it changes the bytes a prover emits and turns a
    /// rejected proof into an accepted one: a `0` verifier refuses the
    /// truncated layer. Prover and verifier read the same slot.
    pub instance_cap_layer_truncation: FeatureVersion,
    /// Whether a V1 verifier that leaves empty trees out of its results
    /// (`VerifyOptions::include_empty_trees_in_result` false, the default of
    /// `verify_query` and `verify_subset_query`) charges an empty plain
    /// `Tree` that is itself a result row against the query's budgets. The
    /// prover charges that row and the trusted read counts it, whatever the
    /// verifier reports.
    ///
    /// 0 (V1..V4, as 6.1.1 shipped): the row is bound and nothing is
    /// charged, so the verifier's budget stands one slot above the prover's
    /// for every such row. Past the point where the prover's budget is spent
    /// the verifier refuses the honest proof for a lower layer the prover
    /// left out, or reports an item of a later page. 1: the row is charged
    /// against the global limit and the frame's per-instance cap, and the
    /// walk stops where the budget is spent. Gated because it turns a
    /// rejected proof into an accepted one and changes the rows returned for
    /// a proof accepted before. The prover does not read this slot: proof
    /// bytes are the same at both values.
    pub unreported_empty_tree_row_charge: FeatureVersion,
    /// How the V1 prover and verifier decide that a query goes below a key,
    /// that is, whether a tree there is descended into or is itself a result
    /// row. Both read this slot.
    ///
    /// 0 (V1..V4, as 6.1.1 shipped): a key descends whenever the layer's
    /// query has a default subquery or any conditional branch matches it,
    /// even a branch with neither a subquery nor a subquery path
    /// (`add_conditional_subquery(item, None, None)`), which the trusted read
    /// treats as "return this element". An empty tree at such a key is then
    /// an empty child: never reported, and charged against the global limit
    /// only, so a page under a per-instance cap runs past the trusted
    /// read's. A populated tree there cannot be proved. 1: a key descends
    /// only when the query has something below it
    /// (`PathQuery::query_items_at_path`), so a tree at such a key is a
    /// result row, charged and reported like any other. Gated because it
    /// changes the proof emitted for such a query, turns a refused proof
    /// request into a served one, and changes the rows a verifier returns.
    pub subquery_descent_on_key: FeatureVersion,
}

#[derive(Clone, Debug, Default)]
pub struct GroveDBOperationsQueryVersions {
    pub query_encoded_many: FeatureVersion,
    pub query_many_raw: FeatureVersion,
    pub get_proved_path_query: FeatureVersion,
    pub query: FeatureVersion,
    pub query_item_value: FeatureVersion,
    pub query_item_value_or_sum: FeatureVersion,
    pub query_aggregate_sums: FeatureVersion,
    pub query_aggregate_count_on_range: FeatureVersion,
    pub query_aggregate_sum_on_range: FeatureVersion,
    pub query_aggregate_count_and_sum_on_range: FeatureVersion,
    pub query_sums: FeatureVersion,
    pub query_raw: FeatureVersion,
    pub query_keys_optional: FeatureVersion,
    pub query_raw_keys_optional: FeatureVersion,
    pub follow_element: FeatureVersion,
    /// The unified read dispatch (`GroveDb::run_path_query`). This is
    /// the method's own algorithm slot; whether read-mode *shapes* are
    /// served is the separate
    /// `GroveDBPathQueryMethodVersions::unified_read_mode` gate.
    pub run_path_query: FeatureVersion,
}

#[derive(Clone, Debug, Default)]
pub struct GroveDBOperationsAverageCaseVersions {
    /// The estimate of the open of a Merk that a write changes.
    ///
    /// - `0` (V1..V5): the open reads the host: a seek and the loaded bytes
    ///   of that read, a seek for the root of a Merk that is not expected to
    ///   be empty, and the prefix of the path.
    /// - `1` (V6): the open is by the Merk's own path and root
    ///   (`MerkCostModelVersions::propagation` 1): the seek and the bytes of
    ///   the host's read are gone. The root Merk, which has no host, is
    ///   opened by its root key record: its estimate has the bytes of that
    ///   record with the seek of its read, which version 0 does not.
    pub add_average_case_get_merk_at_path: FeatureVersion,
    pub average_case_merk_replace_tree: FeatureVersion,
    pub average_case_merk_insert_tree: FeatureVersion,
    /// `GroveDb::average_case_merk_delete_tree`, the estimate of the removal
    /// of a tree.
    ///
    /// - `0` (V1..V5): the flags of the layer and the bytes of their length
    ///   are added in 32 bits, unchecked.
    /// - `1` (V6): the sizes of the layer that an estimate cannot count are
    ///   refused first, and a refusal has no cost.
    pub average_case_merk_delete_tree: FeatureVersion,
    pub average_case_merk_insert_element: FeatureVersion,
    pub average_case_merk_replace_element: FeatureVersion,
    pub average_case_merk_patch_element: FeatureVersion,
    pub average_case_merk_delete_element: FeatureVersion,
    pub add_average_case_has_raw_cost: FeatureVersion,
    pub add_average_case_has_raw_tree_cost: FeatureVersion,
    pub add_average_case_get_raw_cost: FeatureVersion,
    pub add_average_case_get_raw_tree_cost: FeatureVersion,
    pub add_average_case_get_cost: FeatureVersion,
    /// Cost model for the `CommitmentTreeInsert` estimation arm.
    ///
    /// - `0` (V1..V3): the legacy average-case constants (33 Sinsemilla
    ///   hashes, 554-byte frontier, 1 blake3, frontier charged as replaced
    ///   bytes). Preserved for replay of historical admission decisions.
    /// - `1` (V4+): the depth-derived upper-bound model shared with the
    ///   worst-case arm (`commitment_tree_insert_op_cost`), covering the
    ///   full ommer cascade, dense-buffer recompute, and epoch compaction
    ///   (issue #812).
    pub average_case_commitment_tree_insert: FeatureVersion,
    /// Cost model for backward-references family ops in batch estimation.
    ///
    /// - `0` (V1..V3): the family is estimated like plain elements with no
    ///   derived fan-out, and `ReplaceBackwardReferenceFamilyMember` is
    ///   refused. Matches those versions' apply path, which rejects the
    ///   family in batches, so historical admission decisions replay
    ///   byte-identically.
    /// - `1` (V4+): family-carrying ops and (when declared
    ///   `BackwardsReferences::Check`) plain writes and deletes charge
    ///   the derived registration / propagation / cascade fan-out, bounded
    ///   by the apply path's budgets (≤32 referrers per item, ≤10-hop
    ///   chains, 1 referrer per reference), and the derived op itself gets
    ///   a real model.
    /// - `2` (V6): as `1`, with no level above the Merk a derived write is
    ///   in. A write that the upkeep of backward references makes in
    ///   another subtree stops at that subtree as any write does
    ///   (`MerkCostModelVersions::propagation` 1), and the levels above it
    ///   are a finalize's. `1` has two such levels for each subtree.
    pub average_case_backward_references_fan_out: FeatureVersion,
    /// The aggregate a level's average-case estimate hands up to the op that
    /// writes its tree element in the parent, which sizes that element by
    /// the aggregate's tree type.
    ///
    /// - `0` (V1..V3): only an indexed tree reports its aggregate; every
    ///   other tree reports none and is sized as a plain tree. A sum, count
    ///   or count-sum tree inserted in the same batch as its contents is
    ///   then estimated without its aggregate bytes (9 per axis, 16 for a
    ///   big sum), below the bytes the apply adds, and a replaced root key
    ///   of one (under `average_case_merk_replace_tree: 1`) below the bytes
    ///   it replaces. Preserved for replay of historical admission
    ///   decisions.
    /// - `1` (V4+): every tree reports the aggregate of its own type, so its
    ///   element is sized as the apply writes it.
    pub average_case_propagated_aggregate_kind: FeatureVersion,
    /// How an average-case insert or replace sizes a sum-bearing item
    /// (`SumItem` or `ItemWithSumItem`, wrapped or not).
    ///
    /// - `0` (V1..V3): an insert sizes it by its serialized size, and a
    ///   replace sizes an `ItemWithSumItem` that way. The apply sizes it by
    ///   its specialized cost, which charges the sum value at its fixed
    ///   9-byte width (`SUM_ITEM_COST_SIZE`), so the estimate comes in below
    ///   the applied bytes by up to 8 per item. Preserved for replay of
    ///   historical admission decisions.
    /// - `1` (V4+): both size it by the specialized cost the apply uses.
    pub average_case_sum_item_cost_size: FeatureVersion,
    /// `GroveDb::average_case_finalize`: the estimate of a finalize, from
    /// the stop points of the writes before it. The function refuses a grove
    /// version on which no finalize exists
    /// (`MerkCostModelVersions::propagation` 0).
    pub average_case_finalize: FeatureVersion,
    /// `GroveDb::average_case_indexed_secondary_mirror`, the estimate of the
    /// rows an indexed tree keeps in its secondaries, which are keyed by the
    /// keys of its primary.
    ///
    /// - `0` (V1..V5): in a primary that is described as a layer of several
    ///   kinds, the keys are the longest of its trees, items and references,
    ///   with a weight or without. A primary of items with a sum, or of
    ///   references with one, has keys of no length there, and its rows are
    ///   estimated shorter than they are written.
    /// - `1` (V6): the keys are the longest of the five kinds the layer gives
    ///   a weight, as the estimate of a finalize takes them. A refusal has no
    ///   cost.
    pub average_case_indexed_secondary_mirror: FeatureVersion,
    /// How long a batch's estimate takes the keys of a layer to be, in the
    /// three places it sizes a node by them: the probe of a tree that is
    /// removed, the nodes that the upkeep of backward references reads and
    /// writes, and the reads of a touched entry of an indexed tree.
    ///
    /// - `0` (V1..V5): in a layer of several kinds, the longest of its
    ///   trees, items and references, with a weight or without
    ///   (`GroveDb::average_case_layer_key_size`). A layer of items with a
    ///   sum, or of references with one, has keys of no length there.
    /// - `1` (V6): the longest of the five kinds the layer gives a weight,
    ///   as the estimates of the rows of an indexed tree and of a finalize
    ///   take them.
    pub average_case_layer_key_size: FeatureVersion,
}

#[derive(Clone, Debug, Default)]
pub struct GroveDBOperationsWorstCaseVersions {
    /// The worst-case twin of
    /// `GroveDBOperationsAverageCaseVersions::add_average_case_get_merk_at_path`:
    /// `1` (V6) leaves out the seek and the loaded bytes of the host's read,
    /// and has the bytes of the root key record of the root Merk.
    pub add_worst_case_get_merk_at_path: FeatureVersion,
    pub worst_case_merk_replace_tree: FeatureVersion,
    pub worst_case_merk_insert_tree: FeatureVersion,
    pub worst_case_merk_delete_tree: FeatureVersion,
    pub worst_case_merk_insert_element: FeatureVersion,
    pub worst_case_merk_replace_element: FeatureVersion,
    pub worst_case_merk_patch_element: FeatureVersion,
    pub worst_case_merk_delete_element: FeatureVersion,
    pub add_worst_case_has_raw_cost: FeatureVersion,
    pub add_worst_case_get_raw_tree_cost: FeatureVersion,
    pub add_worst_case_get_raw_cost: FeatureVersion,
    pub add_worst_case_get_cost: FeatureVersion,
    /// Cost model for the `CommitmentTreeInsert` estimation arm.
    ///
    /// - `0` (V1..V3): the legacy flat model (64 Sinsemilla hashes and a
    ///   1066-byte frontier, but only 3 seeks, 1 blake3, no dense-buffer
    ///   recompute or epoch compaction, frontier charged as replaced
    ///   bytes). Preserved for replay of historical admission decisions.
    /// - `1` (V4+): the depth-derived upper-bound model shared with the
    ///   average-case arm (`commitment_tree_insert_op_cost`), covering the
    ///   full ommer cascade, dense-buffer recompute, and epoch compaction
    ///   (issue #812).
    pub worst_case_commitment_tree_insert: FeatureVersion,
    /// Cost model for backward-references family ops in batch estimation.
    /// Same contract as
    /// `GroveDBOperationsAverageCaseVersions::average_case_backward_references_fan_out`,
    /// with the worst-case bounds charged in full.
    pub worst_case_backward_references_fan_out: FeatureVersion,
    /// How a worst-case insert or replace sizes a sum-bearing item
    /// (`SumItem` or `ItemWithSumItem`, wrapped or not).
    ///
    /// - `0` (V1..V3): an insert sizes it by its serialized size, a replace
    ///   sizes an `ItemWithSumItem` that way and a wrapped `SumItem` without
    ///   its wrapper byte. The apply sizes it by its specialized cost, which
    ///   charges the sum value at its fixed 9-byte width
    ///   (`SUM_ITEM_COST_SIZE`) and counts the wrapper byte, so the estimate
    ///   comes in below the applied bytes by up to 8 per item and is not an
    ///   upper bound. Preserved for replay of historical admission decisions.
    /// - `1` (V4+): both size it by the specialized cost the apply uses.
    pub worst_case_sum_item_cost_size: FeatureVersion,
    /// `GroveDb::worst_case_finalize`, the worst-case twin of
    /// `GroveDBOperationsAverageCaseVersions::average_case_finalize`.
    pub worst_case_finalize: FeatureVersion,
    /// `GroveDb::worst_case_indexed_secondary_mirror`, the worst case of the
    /// rows an indexed tree keeps in its secondaries for one entry. It has
    /// one version, which every grove version selects: the worst case of a
    /// batch asks it where it is told the tree types of its layers, which
    /// is on a grove version whose writes stop.
    pub worst_case_indexed_secondary_mirror: FeatureVersion,
}

#[derive(Clone, Debug, Default)]
pub struct GroveDBOperationsInsertVersions {
    pub insert: FeatureVersion,
    pub insert_on_transaction: FeatureVersion,
    pub add_element_on_transaction: FeatureVersion,
    pub insert_if_not_exists: FeatureVersion,
    pub insert_if_not_exists_return_existing_element: FeatureVersion,
    pub insert_if_changed_value: FeatureVersion,
    /// The children an indexed-tree primary accepts beyond what its tree
    /// type admits, on the direct and the batch path alike.
    ///
    /// - `0` (`GROVE_V1`..`GROVE_V3`): a `ProvableCountProvableSumIndexedTree`
    ///   primary accepts only children that carry a count and a sum
    ///   explicitly, and refuses a bare `SumItem`.
    /// - `1` (`GROVE_V4`+): it also accepts a bare `SumItem`, which it
    ///   aggregates as a count of one and its sum.
    pub validate_indexed_child_for_variant: FeatureVersion,
    /// Creating a `ProvableCountProvableBigSumTree` element (discriminant
    /// 29), by a direct or a batch insert, bare or wrapped. A capability
    /// gate, like the `PrivateDocumentStore` slots:
    ///
    /// - `0` (`GROVE_V1`..`GROVE_V4`): refused with a version-mismatch
    ///   error. The released versions do not know the element, so a node
    ///   running one could not read it back.
    /// - `1` (`GROVE_V5`+): the element can be created.
    ///
    /// Like those slots it does not gate `Element::deserialize`: the element
    /// codec stays independent of the version.
    pub provable_count_provable_big_sum_tree_creation: FeatureVersion,
    /// Creating one of the other trees with a 128-bit sum: a
    /// `CountBigSumTree` (discriminant 30) or a `ProvableBigSumTree`
    /// (discriminant 31), by a direct or a batch insert, bare or wrapped. A
    /// capability gate like the slot above:
    ///
    /// - `0` (`GROVE_V1`..`GROVE_V4`): refused with a version-mismatch
    ///   error. The released versions do not know the elements.
    /// - `1` (`GROVE_V5`+): the elements can be created.
    pub big_sum_tree_twins_creation: FeatureVersion,
    /// Converting a tree that keeps a 64-bit sum into its counterpart with a
    /// 128-bit sum, in place (`GroveDb::convert_to_big_sum_tree`). A
    /// capability gate like the slots above:
    ///
    /// - `0` (`GROVE_V1`..`GROVE_V4`): refused with a version-mismatch
    ///   error. The released versions have no such operation.
    /// - `1` (`GROVE_V5`+): the tree can be converted.
    pub convert_to_big_sum_tree: FeatureVersion,
}

#[derive(Clone, Debug, Default)]
pub struct GroveDBOperationsDeleteVersions {
    pub delete: FeatureVersion,
    pub clear_subtree: FeatureVersion,
    pub delete_with_sectional_storage_function: FeatureVersion,
    pub delete_if_empty_tree: FeatureVersion,
    pub delete_if_empty_tree_with_sectional_storage_function: FeatureVersion,
    pub delete_operation_for_delete_internal: FeatureVersion,
    pub delete_internal_on_transaction: FeatureVersion,
    pub average_case_delete_operation_for_delete: FeatureVersion,
    pub worst_case_delete_operation_for_delete: FeatureVersion,
}

#[derive(Clone, Debug, Default)]
pub struct GroveDBOperationsDeleteUpTreeVersions {
    pub delete_up_tree_while_empty: FeatureVersion,
    pub delete_up_tree_while_empty_with_sectional_storage: FeatureVersion,
    pub delete_operations_for_delete_up_tree_while_empty: FeatureVersion,
    pub add_delete_operations_for_delete_up_tree_while_empty: FeatureVersion,
    pub average_case_delete_operations_for_delete_up_tree_while_empty: FeatureVersion,
    pub worst_case_delete_operations_for_delete_up_tree_while_empty: FeatureVersion,
}

#[derive(Clone, Debug, Default)]
pub struct GroveDBOperationsApplyBatchVersions {
    pub apply_batch_structure: FeatureVersion,
    pub apply_body: FeatureVersion,
    pub continue_partial_apply_body: FeatureVersion,
    pub apply_operations_without_batching: FeatureVersion,
    pub apply_batch: FeatureVersion,
    pub apply_partial_batch: FeatureVersion,
    pub open_batch_transactional_merk_at_path: FeatureVersion,
    pub open_batch_merk_at_path: FeatureVersion,
    pub apply_batch_with_element_flags_update: FeatureVersion,
    pub apply_partial_batch_with_element_flags_update: FeatureVersion,
    pub estimated_case_operations_for_batch: FeatureVersion,
}

#[derive(Clone, Debug, Default)]
pub struct GroveDBElementMethodVersions {
    pub delete: FeatureVersion,
    pub delete_with_sectioned_removal_bytes: FeatureVersion,
    pub delete_into_batch_operations: FeatureVersion,
    pub element_at_key_already_exists: FeatureVersion,
    pub get: FeatureVersion,
    pub get_optional: FeatureVersion,
    pub get_from_storage: FeatureVersion,
    pub get_optional_from_storage: FeatureVersion,
    pub get_with_absolute_refs: FeatureVersion,
    pub get_value_hash: FeatureVersion,
    pub get_with_value_hash: FeatureVersion,
    pub get_specialized_cost: FeatureVersion,
    pub value_defined_cost: FeatureVersion,
    pub value_defined_cost_for_serialized_value: FeatureVersion,
    pub specialized_costs_for_key_value: FeatureVersion,
    pub required_item_space: FeatureVersion,
    pub required_item_with_sum_item_space: FeatureVersion,
    pub required_reference_with_sum_item_space: FeatureVersion,
    pub insert: FeatureVersion,
    pub insert_into_batch_operations: FeatureVersion,
    pub insert_if_not_exists: FeatureVersion,
    pub insert_if_not_exists_into_batch_operations: FeatureVersion,
    pub insert_if_changed_value: FeatureVersion,
    pub insert_subtree_if_changed: FeatureVersion,
    pub insert_if_changed_value_into_batch_operations: FeatureVersion,
    pub insert_reference: FeatureVersion,
    pub insert_reference_into_batch_operations: FeatureVersion,
    pub insert_reference_if_changed_value: FeatureVersion,
    pub insert_subtree: FeatureVersion,
    pub insert_subtree_into_batch_operations: FeatureVersion,
    pub get_query: FeatureVersion,
    pub get_aggregate_sum_query: FeatureVersion,
    pub get_query_values: FeatureVersion,
    pub get_query_apply_function: FeatureVersion,
    pub get_path_query: FeatureVersion,
    pub get_sized_query: FeatureVersion,
    pub get_aggregate_sum_query_apply_function: FeatureVersion,
    pub path_query_push: FeatureVersion,
    pub aggregate_sum_path_query_push: FeatureVersion,
    pub query_item: FeatureVersion,
    pub basic_push: FeatureVersion,
    pub basic_aggregate_sum_push: FeatureVersion,
    // AUDIT NOTE (issue #717 — intentional, do not re-flag): the element
    // serialize/serialized_size/deserialize codec versions are `0` for EVERY
    // protocol version (v1/v2/v3), and that is correct. Element bincode
    // encoding is protocol-INDEPENDENT: each variant's discriminant is fixed by
    // declaration order and new variants are only ever *appended* (see the
    // append-only discriminant contract in `grovedb-element/src/element_type.rs`
    // and the `ProvableSumTree`/`ProvableCountProvableSumTree` notes in
    // `element/mod.rs`). A newer variant therefore serializes and deserializes
    // identically regardless of the protocol version constant, so there is no
    // "newer variant serialized under an older format" hazard. These codec
    // versions are a cost-accounting selector, NOT a wire-format gate — bumping
    // them for new variants would break the append-only compatibility contract.
    // Whether a given protocol should *construct* a newer variant at all is a
    // concern for the higher-level insert/validation logic, not for this codec,
    // which deliberately stays version-agnostic.
    pub serialize: FeatureVersion,
    pub serialized_size: FeatureVersion,
    pub deserialize: FeatureVersion,
    pub aggregate_sum_query_item: FeatureVersion,
}

#[derive(Clone, Debug, Default)]
pub struct GroveDBReplicationVersions {
    pub get_subtrees_metadata: FeatureVersion,
    pub fetch_chunk: FeatureVersion,
    pub start_snapshot_syncing: FeatureVersion,
    pub apply_chunk: FeatureVersion,
}
