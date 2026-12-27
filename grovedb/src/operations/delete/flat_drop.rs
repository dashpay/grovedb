//! Flat-subtree drop (issue #848): O(1) consensus removal of a populated
//! subtree that is declared to contain no child subtrees, with storage
//! reclaimed outside consensus via range tombstones.
//!
//! # The primitive
//!
//! [`GroveDb::drop_flat_subtree`] deletes a subtree's element from its
//! parent Merk exactly like deleting any single element — the parent's root
//! hash (and therefore the grove root) is immediately correct, absence is
//! provable, and the cost is a deterministic function of the element bytes,
//! its key, the parent Merk's shape, and the path. The subtree's contents
//! are **never opened, checked, or metered**, which is what makes the cost
//! O(1) in the subtree's size: dropping a tree of ten million entries
//! costs the same as dropping a tree of ten. Both entry points require
//! `BackwardsReferences::DontCheck`; `Check` is refused before
//! reading anything.
//!
//! Atomically with the delete, a durable redo record
//! ([`PendingPrefixDropRecord`]) is committed into a reserved namespace of
//! the meta column family, listing every storage prefix that just became
//! unreachable: the subtree's own path-derived prefix and, for indexed
//! primaries, the three per-axis secondary prefixes. Reclamation is then a
//! handful of DB-level range tombstones per record — O(1) writes that
//! RocksDB compaction turns into physically reclaimed disk in the
//! background:
//!
//! - when GroveDB owns the transaction (the caller passed `None`), the
//!   record is drained immediately after the commit, in the same call;
//! - when the caller owns the transaction, records become visible (and
//!   drainable) only once the caller commits; the host calls
//!   [`GroveDb::flush_pending_prefix_drops`] afterwards — or at any later
//!   point, including after a crash and restart: records survive in the
//!   database, checkpoints carry them, and draining is idempotent.
//!
//! Range tombstones cannot ride RocksDB optimistic transactions, which is
//! why reclamation is a separate, non-transactional step. It is safe
//! because the tombstoned prefixes are unreachable from the live element
//! graph — nothing else ever reads or writes them — and it never
//! contributes to the operation's returned cost (consistent with callers
//! that exclude such drops from storage-refund accounting).
//!
//! # The flatness contract
//!
//! The caller declares that the dropped subtree contains **no child
//! subtrees**. GroveDB cannot verify this without an O(contents) scan, so
//! it is a contract, like reference-lifecycle management on `delete`. For
//! most tree types it holds by construction (non-Merk data trees cannot
//! contain children; indexed primaries reject generic child writes); only
//! a plain Merk tree relies on the caller's word. A false declaration
//! leaks the children's storage — their prefixes are cryptographically
//! unrelated to the parent's, so the tombstones never touch them and they
//! remain on disk, unreachable and invisible to hashes, proofs, state
//! sync, and `verify_grovedb` — but it never corrupts state.
//!
//! # Path reuse
//!
//! Storage prefixes derive from paths alone, so re-creating a subtree at a
//! dropped path re-derives the identical prefix. Callers must not
//! re-create an element at a dropped path before its record has been
//! drained. As defense in depth the drain re-resolves each record's path
//! against the live element graph first and skips (rather than tombstones)
//! any record whose path resolves to a live element — a contract violation
//! committed before the drain degrades to a bounded, reported storage leak,
//! never to destruction of live data. A commit during the drain makes it check
//! again right before each tombstone, but a path that is re-created between
//! that check and the tombstone can still lose its data.
//!
//! A path below an element that is not a tree resolves to nothing, so a
//! record whose path came to run through an item is reclaimed. When the
//! check cannot tell (the read fails for any reason other than the path
//! being absent), the record is left in place and reported as unresolved,
//! and the drain goes on to the records after it.
//!
//! # Dangling references
//!
//! As with every delete operation, incoming references to the dropped
//! subtree (or anything inside it) become dangling; following one returns
//! a corrupted-reference error rather than incorrect data. Reference
//! lifecycle is the caller's responsibility.

use crate::operations::indexed_tree::reject_generic_write_into_indexed_primary;
use crate::BackwardsReferences;
use std::collections::HashMap;

use grovedb_costs::{
    cost_return_on_error, cost_return_on_error_into, cost_return_on_error_no_add,
    storage_cost::removal::StorageRemovedBytes::BasicStorageRemoval, CostResult, CostsExt,
    OperationCost,
};
use grovedb_element::indexed::IndexAxis;
use grovedb_merk::{
    element::{delete::ElementDeleteFromStorageExtensions, tree_type::ElementTreeTypeExtensions},
    Merk, MerkOptions,
};
use grovedb_path::SubtreePath;
use grovedb_storage::{
    rocksdb_storage::{
        pending_prefix_drops_namespace, PendingPrefixDropRecord, PrefixedRocksDbTransactionContext,
        RocksDbStorage,
    },
    Storage, StorageBatch, StorageContext,
};
use grovedb_version::version::{FeatureVersion, GroveVersion};
use grovedb_visualize::DebugByteVectors;

use crate::{util::TxRef, Element, Error, GroveDb, TransactionArg};

/// Reject a flat-drop entry point whose capability slot is not active.
///
/// Slot `0` (every version before `GROVE_V4`) means the operation is
/// unavailable; slot `1` is the active v1 implementation. The comparison is
/// an EXACT match — accepting `slot > 1` would silently run v1 code under a
/// future protocol version that assigned the slot new semantics.
pub(crate) fn check_flat_drop_enabled(method: &str, slot: FeatureVersion) -> Result<(), Error> {
    crate::util::check_v1_slot_enabled(method, slot)
}

/// Compute every storage prefix a dropped subtree owns: its path-derived
/// primary prefix plus, when the element is an indexed primary, the three
/// per-axis secondary prefixes (all three unconditionally, matching the
/// existing delete-path sweep — tombstoning an unused axis namespace is a
/// no-op).
pub(crate) fn doomed_prefixes_for_drop<B: AsRef<[u8]>>(
    subtree_path: SubtreePath<B>,
    is_indexed_primary: bool,
    cost: &mut OperationCost,
) -> Vec<[u8; 32]> {
    let primary_prefix = RocksDbStorage::build_prefix(subtree_path).unwrap_add_cost(cost);
    let mut doomed = Vec::with_capacity(if is_indexed_primary { 4 } else { 1 });
    doomed.push(primary_prefix);
    if is_indexed_primary {
        for axis in [IndexAxis::Count, IndexAxis::Sum, IndexAxis::Avg] {
            doomed.push(
                RocksDbStorage::secondary_prefix_for(&primary_prefix, axis.tag())
                    .unwrap_add_cost(cost),
            );
        }
    }
    doomed
}

/// Add the deterministic cost of staging one flat-drop redo record to an
/// estimated-cost accumulation. Average and worst case share the formula:
/// the record's size is a function of the path's maximum segment lengths
/// and the declared tree type, both known up front. Mirrors the real cost
/// charged by `stage_flat_drop_records` / `drop_flat_subtree`: the prefix
/// derivation hash calls plus the meta put charged at commit
/// (`AbstractBatchOperation::PutMeta` with `cost_info: None` — one seek
/// and `paid_key_len + paid_value_len` added bytes).
#[cfg(feature = "estimated_costs")]
pub(crate) fn add_flat_drop_record_put_estimate(
    cost: &mut OperationCost,
    path: &crate::batch::KeyInfoPath,
    key: &crate::batch::key_info::KeyInfo,
    tree_type: &grovedb_merk::tree_type::TreeType,
) {
    use grovedb_storage::worst_case_costs::WorstKeyLength;
    use integer_encoding::VarInt;

    let is_indexed = tree_type.is_indexed_primary();
    let doomed_count: u32 = if is_indexed { 4 } else { 1 };
    let segment_lengths: Vec<u32> = path
        .0
        .iter()
        .map(|segment| segment.max_length() as u32)
        .chain(std::iter::once(key.max_length() as u32))
        .collect();
    // `build_prefix` of the dropped subtree's full path: one Blake3 call
    // per 64-byte block of the path body (segment bytes, the native usize
    // segment count, one length byte per segment).
    let body_len: u32 = segment_lengths.iter().sum::<u32>()
        + std::mem::size_of::<usize>() as u32
        + segment_lengths.len() as u32;
    let blocks = if body_len == 0 {
        1
    } else {
        1 + (body_len - 1) / 64
    };
    // Plus one single-block hash per axis-secondary prefix derivation.
    cost.hash_node_calls += blocks + if is_indexed { 3 } else { 0 };
    // The meta put: key is `namespace ‖ primary_prefix` (64 bytes), value
    // is the record encoding — version byte, doomed count, the doomed
    // prefixes, segment count, then length-prefixed segments.
    let key_len: u32 = 64;
    let value_len: u32 =
        2 + 32 * doomed_count + 1 + segment_lengths.iter().map(|len| 1 + len).sum::<u32>();
    cost.seek_count += 1;
    cost.storage_cost.added_bytes +=
        key_len + key_len.required_space() as u32 + value_len + value_len.required_space() as u32;
}

/// Outcome of one [`GroveDb::flush_pending_prefix_drops`] pass, for
/// telemetry only — never consensus.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PendingPrefixDropsReport {
    /// Records whose doomed prefixes were tombstoned and which were then
    /// removed from the queue.
    pub reclaimed_records: u64,
    /// Records skipped because their path resolves to a live element — a
    /// dropped path was re-created before its record drained (a caller
    /// contract violation). Their storage stays leaked and the records
    /// remain, so the condition keeps being reported.
    pub skipped_live: u64,
    /// Records left in the queue because the check of whether their path
    /// is live again failed without an answer (a storage fault, bytes that
    /// do not decode). Their prefixes are not tombstoned, the pass goes on
    /// to the next record, and the next pass checks them again.
    pub unresolved_records: u64,
    /// The dropped path and the error of the first unresolved record of
    /// this pass, for the caller's log. `None` when `unresolved_records`
    /// is 0.
    pub first_unresolved_error: Option<String>,
}

pub(crate) const PREFIX_DROP_CHUNK_SIZE: usize = 256;
/// Reclaiming a prefix writes one range tombstone in each column family.
pub(crate) const TOMBSTONES_PER_PREFIX: u64 = 4;

impl GroveDb {
    /// Drop the subtree element at `path`/`key` in O(1), without opening
    /// or sweeping its contents, and stage its storage prefixes for
    /// reclamation. See the [module documentation](self) for the full
    /// contract: the caller declares the subtree contains **no child
    /// subtrees** and explicitly selects `BackwardsReferences::DontCheck`.
    /// Incoming references may dangle, and the dropped path must
    /// not be re-created before its record drains.
    ///
    /// The returned cost covers the parent-Merk delete, upward hash
    /// propagation, and the redo record's bytes — a deterministic function
    /// of the element, key, parent shape, and path, independent of the
    /// subtree's contents. Reclamation itself is unmetered.
    pub fn drop_flat_subtree<'b, B, P>(
        &self,
        path: P,
        key: &[u8],
        backwards_references: BackwardsReferences,
        transaction: TransactionArg,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error>
    where
        B: AsRef<[u8]> + 'b,
        P: Into<SubtreePath<'b, B>>,
    {
        let path: SubtreePath<B> = path.into();
        let mut cost = OperationCost::default();

        cost_return_on_error_no_add!(
            cost,
            check_flat_drop_enabled(
                "drop_flat_subtree",
                grove_version
                    .grovedb_versions
                    .operations
                    .flat_drop
                    .drop_flat_subtree,
            )
        );

        if backwards_references.should_check() {
            return Err(Error::NotSupported(
                "flat drop requires BackwardsReferences::DontCheck; use recursive delete for maintenance".to_owned(),
            )).wrap_with_cost(cost);
        }

        let tx = TxRef::new(&self.db, transaction);
        let batch = StorageBatch::new();

        let element = cost_return_on_error!(
            &mut cost,
            self.get_raw(path.clone(), key, Some(tx.as_ref()), grove_version)
        );
        let Some(dropped_tree_type) = element.tree_type() else {
            return Err(Error::InvalidInput(
                "drop_flat_subtree: the element at the given path/key is not a tree",
            ))
            .wrap_with_cost(cost);
        };

        let mut parent_merk = cost_return_on_error!(
            &mut cost,
            self.open_transactional_merk_at_path(
                path.clone(),
                tx.as_ref(),
                Some(&batch),
                grove_version
            )
        );
        // A generic delete out of an indexed primary cannot mirror the
        // removed child's ordering value into the secondary index — same
        // rejection as `delete`.
        cost_return_on_error_no_add!(
            cost,
            reject_generic_write_into_indexed_primary(parent_merk.tree_type, "drop_flat_subtree",)
        );
        let parent_tree_type = parent_merk.tree_type;

        // Stage the redo record in the same atomic commit as the delete.
        let subtree_path_owned = path.derive_owned_with_child(key);
        let subtree_path_ref = SubtreePath::from(&subtree_path_owned);
        let doomed_prefixes = doomed_prefixes_for_drop(
            subtree_path_ref,
            dropped_tree_type.is_indexed_primary(),
            &mut cost,
        );
        let record = PendingPrefixDropRecord {
            primary_prefix: doomed_prefixes[0],
            path: {
                let mut segments = path.to_vec();
                segments.push(key.to_vec());
                segments
            },
            doomed_prefixes,
        };
        let record_value =
            cost_return_on_error_no_add!(cost, record.encode().map_err(Error::StorageError));
        let namespace_ctx = self
            .db
            .get_transactional_storage_context_by_subtree_prefix(
                *pending_prefix_drops_namespace(),
                Some(&batch),
                tx.as_ref(),
            )
            .unwrap_add_cost(&mut cost);
        cost_return_on_error!(
            &mut cost,
            namespace_ctx
                .put_meta(record.primary_prefix, &record_value, None)
                .map_err(Error::StorageError)
        );

        // The O(1) detach: an ordinary layered delete from the parent Merk.
        // The child subtree is never opened.
        cost_return_on_error_into!(
            &mut cost,
            Element::delete_with_sectioned_removal_bytes(
                &mut parent_merk,
                key,
                Some(MerkOptions {
                    base_root_storage_is_free: true
                }),
                true,
                parent_tree_type,
                &mut |_, removed_key_bytes, removed_value_bytes| {
                    Ok((
                        BasicStorageRemoval(removed_key_bytes),
                        BasicStorageRemoval(removed_value_bytes),
                    ))
                },
                grove_version,
            )
        );

        let mut merk_cache: HashMap<SubtreePath<B>, Merk<PrefixedRocksDbTransactionContext>> =
            HashMap::default();
        merk_cache.insert(path.clone(), parent_merk);
        cost_return_on_error!(
            &mut cost,
            self.propagate_changes_with_transaction(
                merk_cache,
                path,
                tx.as_ref(),
                &batch,
                grove_version,
            )
        );

        cost_return_on_error!(
            &mut cost,
            self.db
                .commit_multi_context_batch(batch, Some(tx.as_ref()))
                .map_err(Into::into)
        );

        let owns_tx = tx.is_owned();
        cost_return_on_error_no_add!(cost, tx.commit_local());

        if owns_tx {
            // Best-effort immediate reclamation. On failure the record
            // persists and the next flush retries — nothing is lost, so the
            // committed drop is still reported as success.
            let _ = self.flush_pending_prefix_drops(grove_version);
        }

        Ok(()).wrap_with_cost(cost)
    }

    /// Drain every committed pending-prefix-drop redo record: range-delete
    /// each record's doomed prefixes across all column families, then
    /// remove the record. Idempotent and crash-safe — a record is removed
    /// only after its tombstones are written, and re-tombstoning is a
    /// no-op. Never touches the root hash; the returned counts are
    /// telemetry, not consensus.
    ///
    /// Records staged inside a still-open caller transaction are invisible
    /// here (and roll back with it), so a drop can never be reclaimed
    /// before it is durably committed.
    ///
    /// Records are checked and then reclaimed in chunks. After a commit by
    /// anyone else, the rest of the chunk is checked again, each record right
    /// before its tombstones. A path re-created in that last moment is still
    /// lost, so serialize the drain with other writes.
    ///
    /// Each record is handled on its own. A record whose liveness check
    /// fails without an answer is counted in
    /// [`PendingPrefixDropsReport::unresolved_records`] and left in place
    /// for the next pass, and the pass goes on to the records after it.
    /// `Err` is returned only when the drain itself fails: the records
    /// cannot be listed, or a tombstone or a record removal cannot be
    /// written. Records already reclaimed by that pass stay reclaimed.
    ///
    /// Deliberately not version-gated: it only reclaims storage that a
    /// gated operation already orphaned, and is a no-op when no records
    /// exist. Hosts should call it after committing a transaction that
    /// contained drops, and once at startup to finish reclamation
    /// interrupted by a crash.
    pub fn flush_pending_prefix_drops(
        &self,
        grove_version: &GroveVersion,
    ) -> Result<PendingPrefixDropsReport, Error> {
        self.flush_pending_prefix_drops_with_hook(grove_version, || {})
    }

    pub(crate) fn flush_pending_prefix_drops_with_hook(
        &self,
        grove_version: &GroveVersion,
        mut after_chunk_checks: impl FnMut(),
    ) -> Result<PendingPrefixDropsReport, Error> {
        let mut report = PendingPrefixDropsReport::default();
        let records = self.db.pending_prefix_drop_records()?;
        // Each range delete invalidates RocksDB's cached tombstone list.
        // Group reads to amortize rebuilds while bounding the wait to delete.
        for chunk in records.chunks(PREFIX_DROP_CHUNK_SIZE) {
            let mut expected_sequence = self.db.latest_sequence_number();
            let mut reclaim = [false; PREFIX_DROP_CHUNK_SIZE];
            for (record, dead) in chunk.iter().zip(&mut reclaim) {
                *dead = self.dropped_path_is_dead(&record.path, &mut report, grove_version);
            }
            after_chunk_checks();
            let mut recheck = false;
            for (record, dead) in chunk.iter().zip(&reclaim) {
                if !*dead {
                    continue;
                }
                let sequence = self.db.latest_sequence_number();
                recheck |= sequence != expected_sequence;
                if recheck && !self.dropped_path_is_dead(&record.path, &mut report, grove_version) {
                    continue;
                }
                self.db.delete_prefix_ranges(&record.doomed_prefixes)?;
                self.db
                    .remove_pending_prefix_drop_record(&record.primary_prefix)?;
                report.reclaimed_records += 1;
                expected_sequence =
                    sequence + record.doomed_prefixes.len() as u64 * TOMBSTONES_PER_PREFIX + 1;
            }
        }
        Ok(report)
    }

    /// Liveness guard: never tombstone a prefix whose path resolves to a live
    /// element (the dropped path was re-created, a caller contract violation;
    /// leak instead of destroying live data). A check without an answer leaves
    /// the record for the next pass.
    fn dropped_path_is_dead(
        &self,
        path: &[Vec<u8>],
        report: &mut PendingPrefixDropsReport,
        grove_version: &GroveVersion,
    ) -> bool {
        match self.dropped_path_is_live(path, grove_version) {
            Ok(live) => {
                report.skipped_live += u64::from(live);
                !live
            }
            Err(e) => {
                report.unresolved_records += 1;
                report.first_unresolved_error.get_or_insert_with(|| {
                    format!("dropped path {:?}: {e}", DebugByteVectors(path.to_vec()))
                });
                false
            }
        }
    }

    /// The drain's liveness guard for one record: does the dropped path
    /// resolve to an element in the committed state?
    ///
    /// `Ok(false)` only when the read proves the path resolves to nothing.
    /// Any other failure of the read is returned as `Err`: it proves
    /// neither answer, and the caller must not tombstone on it.
    fn dropped_path_is_live(
        &self,
        dropped_path: &[Vec<u8>],
        grove_version: &GroveVersion,
    ) -> Result<bool, Error> {
        // A record with an empty path cannot be produced by
        // `drop_flat_subtree`; treat it as unsafe to act on.
        let Some((key, parent_segments)) = dropped_path.split_last() else {
            return Ok(true);
        };
        let parent_path: SubtreePath<Vec<u8>> = parent_segments.into();
        match self.get_raw(parent_path, key, None, grove_version).unwrap() {
            Ok(_) => Ok(true),
            // The key, or a layer above it, is absent.
            Err(
                Error::PathKeyNotFound(_)
                | Error::PathNotFound(_)
                | Error::PathParentLayerNotFound(_)
                | Error::InvalidParentLayerPath(_),
            ) => Ok(false),
            // Opening the parent Merk reports `CorruptedPath` when the
            // parent's own key holds an element that is not a tree. Nothing
            // resolves below such an element, so the dropped path is not
            // live. The variant alone is not taken as that proof, and the
            // layer above the parent may itself no longer be a tree: the
            // parent path is read again from the root down and has to stop
            // before its end.
            Err(Error::CorruptedPath(_))
                if self.path_stops_before_its_end(parent_segments, grove_version) =>
            {
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    /// Whether the committed state proves that `path` does not lead to a
    /// tree: read from the root down, one of its layers is absent from its
    /// parent tree or holds an element that is not a tree. Each layer is
    /// read inside a tree that the step before found, so the answer does
    /// not depend on storage that is left behind below a layer which is no
    /// longer a tree. `false` when every layer is a tree and when a read
    /// fails for any other reason.
    fn path_stops_before_its_end(&self, path: &[Vec<u8>], grove_version: &GroveVersion) -> bool {
        for (depth, key) in path.iter().enumerate() {
            let parent_path: SubtreePath<Vec<u8>> = path[..depth].into();
            match self.get_raw(parent_path, key, None, grove_version).unwrap() {
                Ok(element) if element.root_key_and_tree_type().is_some() => {}
                Ok(_) | Err(Error::PathKeyNotFound(_)) => return true,
                Err(_) => return false,
            }
        }
        false
    }
}
