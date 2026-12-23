//! The cross-segment consistency gate of `apply_partial_batch` (issue #842).
//!
//! A partial batch applies in two segments — the caller's initial ops, then
//! the ops its add-on closure returns — against one live Merk cache and one
//! storage batch, with a single atomic commit at the end. The per-batch
//! consistency check only sees one segment at a time, so the footprint
//! recorded here is what lets the flow refuse add-on shapes that are
//! individually consistent but incoherent across the segment boundary.

use std::collections::{BTreeMap, HashSet};

use grovedb_merk::{cost_model::Carrier, element::tree_type::ElementTreeTypeExtensions};

use crate::{
    batch::{GroveOp, QualifiedGroveDbOp},
    Error,
};

/// What the initial segment of a partial batch wrote and deleted, for the
/// cross-segment consistency gate (issue #842).
///
/// The per-batch consistency check only sees one segment at a time, so a
/// continuation could otherwise write under a subtree the initial segment
/// deleted, or replace / delete a subtree the initial segment wrote into.
/// The continuation runs on the initial segment's live Merk cache, which
/// makes writes into the same subtrees coherent — but neither of those two
/// shapes has a coherent outcome: the first leaves rows under a deleted
/// prefix, the second orphans the initial segment's rows behind a fresh
/// root. Both are refused before the continuation applies, except for exact
/// pending-ancestor collisions whose root-preserving merge was validated by
/// the caller (including deletes whose pending child root is already empty).
pub(super) struct InitialSegmentFootprint {
    /// Qualified path (path ‖ key) of every element the segment deleted.
    deleted: Vec<Vec<Vec<u8>>>,
    /// Paths written into, plus qualified targets of Merk trees the segment
    /// creates or replaces, even when no child operation populated them.
    written_paths: Vec<Vec<Vec<u8>>>,
    /// Qualified path of every non-Merk tree the segment appended into,
    /// created, or replaced. Add-on typed appends are preprocessed against
    /// COMMITTED state (see `preprocess_commitment_tree_ops` and friends),
    /// so a target whose data namespace or element only exists pending in
    /// the batch cannot be appended to coherently — and deleting or
    /// replacing such a tree would strand the segment's pending data-row
    /// writes behind a cleanup pass that cannot see them.
    non_merk_tree_targets: Vec<Vec<Vec<u8>>>,
}

/// Whether an add-on operation of this kind, at the element of a subtree
/// the initial segment wrote into, leaves what the segment wrote behind an
/// element that does not name it: dispatch by who carries a write.
///
/// * **[`displaces_a_written_subtree_v0`]**: grove versions 1 to 5, whose
///   writes carry to the root of the grove.
/// * **[`displaces_a_written_subtree_v1`]**: grove version 6, whose writes
///   stop at a stop point.
fn displaces_a_written_subtree(op: &GroveOp, carrier: Carrier) -> bool {
    match carrier {
        Carrier::Write => displaces_a_written_subtree_v0(op),
        Carrier::Finalize => displaces_a_written_subtree_v1(op),
    }
}

/// On a grove version whose writes carry, the initial segment leaves a
/// carry pending at the element of every subtree it wrote into, and the
/// walk of the continuation meets it there. So the gate names the
/// operations that put or remove an element, and leaves the others to that
/// meeting: a refresh of a reference at such an element is refused by it
/// ("insertion of element under a refreshed reference").
fn displaces_a_written_subtree_v0(op: &GroveOp) -> bool {
    matches!(
        op,
        GroveOp::Delete
            | GroveOp::DeleteDontCheckForBackwardsReferences
            | GroveOp::DeleteTree(..)
            | GroveOp::DeleteTreeDontCheckForBackwardsReferences(..)
            | GroveOp::InsertOrReplace { .. }
            | GroveOp::InsertOrReplaceDontCheckForBackwardsReferences { .. }
            | GroveOp::InsertWithKnownToNotAlreadyExist { .. }
            | GroveOp::InsertIfNotExists { .. }
            | GroveOp::Replace { .. }
            | GroveOp::ReplaceDontCheckForBackwardsReferences { .. }
            | GroveOp::Patch { .. }
            | GroveOp::PatchDontCheckForBackwardsReferences { .. }
    )
}

/// On a grove version whose writes stop, the initial segment left the
/// subtree at its stop point and nothing is pending at its element. No
/// walk meets an operation there, so the gate is the one place that
/// refuses it, and it refuses every kind that is at an element: a refresh
/// of a reference that is trusted reads nothing and would put a reference
/// where the tree was, and an operation that names a root would name none
/// of what the segment wrote. Each kind is named, so that a new one is
/// placed here before it compiles.
fn displaces_a_written_subtree_v1(op: &GroveOp) -> bool {
    match op {
        GroveOp::Delete
        | GroveOp::DeleteDontCheckForBackwardsReferences
        | GroveOp::DeleteTree(..)
        | GroveOp::DeleteTreeDontCheckForBackwardsReferences(..)
        | GroveOp::InsertOrReplace { .. }
        | GroveOp::InsertOrReplaceDontCheckForBackwardsReferences { .. }
        | GroveOp::InsertWithKnownToNotAlreadyExist { .. }
        | GroveOp::InsertIfNotExists { .. }
        | GroveOp::Replace { .. }
        | GroveOp::ReplaceDontCheckForBackwardsReferences { .. }
        | GroveOp::Patch { .. }
        | GroveOp::PatchDontCheckForBackwardsReferences { .. }
        | GroveOp::RefreshReference { .. }
        | GroveOp::ReplaceBackwardReferenceFamilyMember { .. }
        | GroveOp::ReplaceTreeRootKey { .. }
        | GroveOp::InsertTreeWithRootHash { .. }
        | GroveOp::ReplaceNonMerkTreeRoot { .. }
        | GroveOp::InsertNonMerkTree { .. }
        | GroveOp::ReplaceAggregateIndexedTreeRootKeys { .. }
        | GroveOp::InsertAggregateIndexedTreeRootKeys { .. }
        | GroveOp::Move { .. } => true,
        // An append names its tree by its path and has no key: it is at
        // no element, and the gate has its own refusal for it.
        GroveOp::CommitmentTreeInsert { .. }
        | GroveOp::MmrTreeAppend { .. }
        | GroveOp::BulkAppend { .. }
        | GroveOp::DenseTreeInsert { .. }
        | GroveOp::PrivateDocumentStoreInsert { .. } => false,
    }
}

impl InitialSegmentFootprint {
    /// Build the footprint after initial execution, retaining pending ops
    /// above the pause height but excluding conditional insertions that
    /// execution skipped. A skipped proposal created no pending tree state.
    pub(super) fn from_ops(
        ops: &BTreeMap<Vec<Vec<u8>>, GroveOp>,
        skipped_insert_paths: &HashSet<Vec<Vec<u8>>>,
    ) -> Self {
        let mut deleted = Vec::new();
        let mut written_paths = Vec::with_capacity(ops.len());
        let mut non_merk_tree_targets = Vec::new();
        for (qualified, op) in ops {
            if skipped_insert_paths.contains(qualified) {
                continue;
            }
            let mut path = qualified.clone();
            path.pop();
            if matches!(
                op,
                GroveOp::Delete
                    | GroveOp::DeleteDontCheckForBackwardsReferences
                    | GroveOp::DeleteTree(..)
                    | GroveOp::DeleteTreeDontCheckForBackwardsReferences(..)
            ) {
                deleted.push(qualified.clone());
            }
            // Typed appends were rewritten into ReplaceNonMerkTreeRoot by
            // preprocessing; insert-family ops can create or replace trees
            // directly. Track the tree's own path as well as its parent:
            // even an empty new tree exists only in pending state, which
            // committed-state deletion checks and cleanup cannot observe.
            let tree_type = match op {
                GroveOp::InsertOrReplace { element }
                | GroveOp::InsertOrReplaceDontCheckForBackwardsReferences { element }
                | GroveOp::InsertWithKnownToNotAlreadyExist { element }
                | GroveOp::InsertIfNotExists { element, .. }
                | GroveOp::Replace { element }
                | GroveOp::ReplaceDontCheckForBackwardsReferences { element }
                | GroveOp::Patch { element, .. }
                | GroveOp::PatchDontCheckForBackwardsReferences { element, .. } => {
                    element.tree_type()
                }
                _ => None,
            };
            if let Some(tree_type) = tree_type {
                if tree_type.uses_non_merk_data_storage() {
                    non_merk_tree_targets.push(qualified.clone());
                } else {
                    written_paths.push(qualified.clone());
                }
            } else if matches!(op, GroveOp::ReplaceNonMerkTreeRoot { .. }) {
                non_merk_tree_targets.push(qualified.clone());
            }
            written_paths.push(path);
        }
        Self {
            deleted,
            written_paths,
            non_merk_tree_targets,
        }
    }

    /// Refuse add-on ops that cannot be applied coherently after this
    /// segment (see the type docs). `carrier` says who carries a write of
    /// the grove version the batch is applied on, which decides the kinds
    /// of operation that are refused at the element of a subtree the
    /// segment wrote into ([`displaces_a_written_subtree`]).
    pub(super) fn verify_add_on_ops(
        &self,
        add_on_ops: &[QualifiedGroveDbOp],
        merged_ancestor_paths: &HashSet<Vec<Vec<u8>>>,
        carrier: Carrier,
    ) -> Result<(), Error> {
        for op in add_on_ops {
            let path = op.path.to_path();
            if self.deleted.iter().any(|deleted| path.starts_with(deleted)) {
                return Err(Error::InvalidBatchOperation(
                    "add-on operation writes under a path the initial segment deleted",
                ));
            }
            // Add-on typed appends (keyless; the tree key is the path's
            // last segment) are preprocessed against committed state, so a
            // target this segment appended into, created, or replaced has
            // no coherent committed root to append onto.
            if matches!(
                op.op,
                GroveOp::CommitmentTreeInsert { .. }
                    | GroveOp::MmrTreeAppend { .. }
                    | GroveOp::BulkAppend { .. }
                    | GroveOp::DenseTreeInsert { .. }
                    | GroveOp::PrivateDocumentStoreInsert { .. }
            ) && self.non_merk_tree_targets.contains(&path)
            {
                return Err(Error::InvalidBatchOperation(
                    "add-on append targets a non-Merk tree the initial segment wrote",
                ));
            }
            // Whether an op orphans what the initial segment wrote depends
            // only on what was AT the target, never on what the new element
            // is: overwriting a written-into subtree with a plain item
            // strands the segment's pending child writes just as surely as
            // overwriting it with a fresh tree.
            let replaces_or_deletes_subtree = displaces_a_written_subtree(&op.op, carrier);
            if replaces_or_deletes_subtree && let Some(key) = op.key.as_ref() {
                let mut qualified = path;
                qualified.push(key.get_key_clone());
                // These exact targets were validated against their pending
                // ancestor ops. Their roots are preserved (or already empty
                // for deletion), so they do not orphan the segment's writes.
                // The deleted-ancestor check above still applies.
                if merged_ancestor_paths.contains(&qualified) {
                    continue;
                }
                if self
                    .written_paths
                    .iter()
                    .any(|written| written.starts_with(&qualified))
                {
                    return Err(Error::InvalidBatchOperation(
                        "add-on op replaces or deletes a subtree the initial segment wrote into",
                    ));
                }
                if self.non_merk_tree_targets.contains(&qualified) {
                    return Err(Error::InvalidBatchOperation(
                        "add-on op replaces or deletes a non-Merk tree the initial segment wrote",
                    ));
                }
            }
        }
        Ok(())
    }
}
