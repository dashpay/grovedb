//! PrivateDocumentStore operations for GroveDB.
//!
//! Thin bridge between GroveDB's storage/transaction/batch infrastructure and
//! the `grovedb-private-document-store` crate, which wraps a `BulkAppendTree`
//! with a committed `{entry_size, chunk_power}` configuration. Appends are
//! validated against the committed entry size and the state root binds the
//! config (`blake3("pds_state" || config_hash || bulk_state_root)`), so a
//! proof can never be reinterpreted under a different configuration.
//!
//! There is no per-entry delete or update — immutability is enforced by the
//! type. Every entry point here fails closed on protocol versions that
//! predate the element type (all slots are 0 before `GROVE_V4`).

use std::collections::{BTreeMap, HashMap};

use grovedb_costs::{
    cost_return_on_error, cost_return_on_error_into, cost_return_on_error_no_add, CostResult,
    CostsExt, OperationCost,
};
use grovedb_merk::element::insert::ElementInsertToStorageExtensions;
use grovedb_path::SubtreePath;
use grovedb_private_document_store::{PrivateDocumentStore, RangePage};
use grovedb_version::version::GroveVersion;

use crate::{
    batch::{GroveOp, NonMerkTreeMeta, QualifiedGroveDbOp},
    propagation::operations::FlatTreeAtWrite,
    util::TxRef,
    Element, Engine, Error, GroveDb, Transaction, TransactionArg,
};

/// Map a `PrivateDocumentStoreError` to a GroveDB `Error`.
fn map_pds_err(e: grovedb_private_document_store::PrivateDocumentStoreError) -> Error {
    Error::PrivateDocumentStoreError(format!("{}", e))
}

/// Fail-closed capability gate for the PrivateDocumentStore family.
///
/// Slot `0` (every version before `GROVE_V4`) means the operation is
/// unavailable; slot `1` is the active v1 implementation. Unlike the
/// `check_grovedb_v0!` family this also rejects *older* versions — the
/// element type must not be creatable or operable under released protocol
/// versions.
///
/// The comparison is an EXACT match, like every other version guard in the
/// codebase. Accepting `slot > 1` would be fail-open on a protocol
/// discriminator: a future GROVE_V5 that sets the slot to `2` to mean new
/// semantics would silently run v1 code on a node that only knows v1, which
/// is exactly the divergence this gate exists to prevent.
pub(crate) fn check_pds_enabled(
    method: &str,
    slot: grovedb_version::version::FeatureVersion,
) -> Result<(), Error> {
    crate::util::check_v1_slot_enabled(method, slot)
}

/// The rules a `PrivateDocumentStore` element must satisfy to be created,
/// shared by the direct insert paths (`add_element_on_transaction` v0 and
/// v1) and mirrored by the batch arm.
///
/// Kept in one place because every one of these rules has to hold on all
/// three paths: the version gate, the empty-at-creation requirement, and the
/// committed-config bounds. They were previously written out per path, and
/// the `entry_size` cap had to be applied to each copy separately — exactly
/// the drift this prevents.
pub(crate) fn validate_private_document_store_creation(
    total_count: u64,
    entry_size: u32,
    chunk_power: u8,
    grove_version: &GroveVersion,
) -> Result<(), Error> {
    check_pds_enabled(
        "create Element::PrivateDocumentStore",
        grove_version
            .grovedb_versions
            .operations
            .private_document_store
            .element_creation,
    )?;
    if total_count != 0 {
        return Err(Error::InvalidCodeExecution(
            "a private document store should be empty at the moment of insertion",
        ));
    }
    // `entry_size` is capped at u16::MAX so the worst-case compaction blob
    // (2^16 * entry_size) stays representable in the u32 storage-cost field.
    if entry_size == 0 || entry_size > u16::MAX as u32 || !(1..=16).contains(&chunk_power) {
        return Err(Error::InvalidInput(
            "a PrivateDocumentStore requires entry_size in 1..=65535 and chunk_power in 1..=16",
        ));
    }
    Ok(())
}

impl<E: Engine> GroveDb<E> {
    /// Append an entry to a PrivateDocumentStore subtree.
    ///
    /// The entry's byte length must equal the store's committed `entry_size`;
    /// any other length is rejected before mutation. The append:
    /// 1. Opens the store (a `BulkAppendTree` reconstructed from the
    ///    element's `total_count` / `chunk_power`)
    /// 2. Appends the entry (auto-compacting a full buffer into a chunk)
    /// 3. Updates the `PrivateDocumentStore` element with the new
    ///    `total_count` and re-binds the composite state root as the Merk
    ///    child hash
    /// 4. Propagates changes through the GroveDB Merk hierarchy
    ///
    /// `path` must point to the parent of the store's key, and `key` must
    /// identify a `PrivateDocumentStore` element.
    ///
    /// Returns `(state_root, position)`: the new composite state root and the
    /// 0-based global position of the appended entry.
    pub fn private_document_store_insert<'db, 'b, B, P>(
        &'db self,
        path: P,
        key: &[u8],
        entry: Vec<u8>,
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<([u8; 32], u64), Error>
    where
        B: AsRef<[u8]> + 'b,
        P: Into<SubtreePath<'b, B>>,
    {
        let path: SubtreePath<B> = path.into();
        let mut cost = OperationCost::default();

        cost_return_on_error_no_add!(
            cost,
            check_pds_enabled(
                "private_document_store_insert",
                grove_version
                    .grovedb_versions
                    .operations
                    .private_document_store
                    .insert,
            )
        );

        if let Err(refused) = self.refuse_inside_a_callback(transaction, grove_version) {
            return Err(refused).wrap_with_cost(cost);
        }
        let tx = TxRef::new(&self.db, transaction);

        // 1. Validate the element at path/key is a PrivateDocumentStore.
        let FlatTreeAtWrite {
            element,
            stops_here,
        } = cost_return_on_error!(
            &mut cost,
            self.flat_tree_at_write(path.clone(), key, transaction, tx.as_ref(), grove_version)
        );

        // Look through NonCounted: a wrapped PrivateDocumentStore is still
        // one. The wrapper must be RESTORED on the way out (below) — it is
        // part of the stored element and controls the parent count tree's
        // aggregate.
        let was_non_counted = element.is_non_counted();
        let (total_count, entry_size, chunk_power, existing_flags) = match element.underlying() {
            Element::PrivateDocumentStore(tc, es, cp, flags) => (*tc, *es, *cp, flags.clone()),
            _ => {
                return Err(Error::InvalidInput(
                    "element is not a private document store",
                ))
                .wrap_with_cost(cost);
            }
        };

        // 2. Open transactional storage (write-through cache + MMR overlay
        //    provide read-after-write visibility).
        let store_path_vec = crate::util::subtree_path_with_key(&path, key);
        let store_path_refs: Vec<&[u8]> = store_path_vec.iter().map(|v| v.as_slice()).collect();
        let store_path = SubtreePath::from(store_path_refs.as_slice());

        let data_batch = E::Batch::default();
        let storage_ctx = self
            .db
            .subtree(store_path, Some(&data_batch), tx.as_ref())
            .unwrap_add_cost(&mut cost);

        // 3. Open the store and append (validates the entry size).
        let mut store = cost_return_on_error!(
            &mut cost,
            PrivateDocumentStore::from_state(total_count, entry_size, chunk_power, storage_ctx)
                .map(|r| r.map_err(map_pds_err))
        );

        let append_result = cost_return_on_error!(
            &mut cost,
            store
                .append(&entry, grove_version)
                .map(|r| r.map_err(map_pds_err))
        );

        let new_state_root = append_result.state_root;
        let position = append_result.global_position;
        let new_total_count = store.total_count();

        // Flush MMR overlay to storage (through the batch).
        cost_return_on_error_no_add!(cost, store.commit_mmr(grove_version).map_err(map_pds_err));

        // Drop the store (and its storage context) before opening merk.
        drop(store);

        // A write that stops at the tree leaves the Merk above it alone: the
        // tree's boundary takes what the write left, in the batch of the
        // records it put, and a finalize carries it into the tree's element.
        if stops_here {
            cost_return_on_error!(
                &mut cost,
                self.leave_flat_tree(
                    &store_path_vec,
                    NonMerkTreeMeta::PrivateDocumentStore {
                        total_count: new_total_count,
                        entry_size,
                        chunk_power,
                    },
                    new_state_root,
                    data_batch,
                    tx.as_ref(),
                    grove_version,
                )
            );
            return tx
                .commit_finalized(grove_version)
                .map_ok(|()| (new_state_root, position))
                .add_cost(cost);
        }

        // Commit data batch to make writes visible in the transaction.
        // Note: this commits subtree data before the parent element update
        // below. If the parent Merk update fails, the subtree data is orphaned
        // in the transaction. This is the same pattern as other direct GroveDB
        // operations — the caller is expected to rollback the tx on error.
        // The batch path (preprocess_private_document_store_ops) avoids this
        // by using a shared E::Batch that commits atomically with all
        // other ops.
        cost_return_on_error!(
            &mut cost,
            self.db
                .apply_batch(data_batch, tx.as_ref())
                .map_err(Into::into)
        );

        // 4. Update element in parent Merk.
        let batch = E::Batch::default();
        let mut parent_merk = cost_return_on_error!(
            &mut cost,
            self.open_transactional_merk_at_path(
                path.clone(),
                tx.as_ref(),
                Some(&batch),
                grove_version,
            )
        );

        let updated_element = Element::new_private_document_store(
            new_total_count,
            entry_size,
            chunk_power,
            existing_flags,
        );
        // Re-wrap when the stored element was NonCounted. Dropping the
        // wrapper here would flip the store's contribution to a CountTree /
        // CountSumTree parent from 0 to 1 on its first append, changing the
        // parent aggregate and the consensus root hash. Both versions of
        // the shared rewrap helper preserve a PrivateDocumentStore's
        // wrapper (the type cannot exist before GROVE_V4, so its
        // preservation never altered a released outcome).
        let updated_element = cost_return_on_error_no_add!(
            cost,
            GroveDb::rewrap_non_merk_tree_parent_element(
                updated_element,
                was_non_counted,
                grove_version,
            )
        );

        cost_return_on_error_into!(
            &mut cost,
            updated_element.insert_subtree(
                &mut parent_merk,
                key,
                new_state_root,
                None,
                grove_version,
            )
        );

        // 5. Propagate changes from parent upward.
        let mut merk_cache = HashMap::new();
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

        // 6. Commit batch and transaction.
        cost_return_on_error!(
            &mut cost,
            self.db.apply_batch(batch, tx.as_ref()).map_err(Into::into)
        );

        tx.commit_finalized(grove_version)
            .map_ok(|()| (new_state_root, position))
            .add_cost(cost)
    }

    /// Get an entry from a PrivateDocumentStore by its global 0-based
    /// position.
    ///
    /// Returns the raw fixed-size entry bytes, or `None` if the position is
    /// out of range (`position >= total_count`).
    pub fn private_document_store_get_value<'db, 'b, B, P>(
        &'db self,
        path: P,
        key: &[u8],
        global_position: u64,
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<Option<Vec<u8>>, Error>
    where
        B: AsRef<[u8]> + 'b,
        P: Into<SubtreePath<'b, B>>,
    {
        let path: SubtreePath<B> = path.into();
        let mut cost = OperationCost::default();

        cost_return_on_error_no_add!(
            cost,
            check_pds_enabled(
                "private_document_store_get_value",
                grove_version
                    .grovedb_versions
                    .operations
                    .private_document_store
                    .get_value,
            )
        );

        let tx = TxRef::for_read(&self.db, transaction);
        let transaction = Some(tx.as_ref());

        let element = cost_return_on_error!(
            &mut cost,
            self.flat_tree_at_read(path.clone(), key, transaction, grove_version)
        );

        // Look through NonCounted: a wrapped PrivateDocumentStore is still one.
        let (total_count, entry_size, chunk_power) = match element.underlying() {
            Element::PrivateDocumentStore(tc, es, cp, _) => (*tc, *es, *cp),
            _ => {
                return Err(Error::InvalidInput(
                    "element is not a private document store",
                ))
                .wrap_with_cost(cost);
            }
        };

        if global_position >= total_count {
            return Ok(None).wrap_with_cost(cost);
        }

        let store_path_vec = crate::util::subtree_path_with_key(&path, key);
        let store_path_refs: Vec<&[u8]> = store_path_vec.iter().map(|v| v.as_slice()).collect();
        let store_path = SubtreePath::from(store_path_refs.as_slice());

        let storage_ctx = self
            .db
            .subtree(store_path, None, tx.as_ref())
            .unwrap_add_cost(&mut cost);

        let store = cost_return_on_error!(
            &mut cost,
            PrivateDocumentStore::from_state(total_count, entry_size, chunk_power, storage_ctx)
                .map(|r| r.map_err(map_pds_err))
        );

        // `get_value` is cost-bearing: the dense-tree / MMR reads that fetch
        // the document must be billed, not served for free.
        let value = cost_return_on_error!(
            &mut cost,
            store
                .get_value(global_position)
                .map(|r| r.map_err(map_pds_err))
        );

        Ok(value).wrap_with_cost(cost)
    }

    /// Get the entries of the position range `[start, start + limit)` of a
    /// PrivateDocumentStore, in append order with their positions, clamped
    /// to its count.
    ///
    /// The paginated read of a store: a reader walking "every entry since my
    /// cursor" passes its cursor as `start` and advances by the page's
    /// length. Each completed chunk the range overlaps is read once and each
    /// buffered entry in it once. The returned [`RangePage`] carries the
    /// store's `total_count`, so a page shorter than `limit` means the end of
    /// the store was reached. Prove a page with
    /// [`GroveDb::prove_bulk_position_range`].
    pub fn private_document_store_get_range<'db, 'b, B, P>(
        &'db self,
        path: P,
        key: &[u8],
        start: u64,
        limit: u16,
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<RangePage, Error>
    where
        B: AsRef<[u8]> + 'b,
        P: Into<SubtreePath<'b, B>>,
    {
        let path: SubtreePath<B> = path.into();
        let mut cost = OperationCost::default();

        cost_return_on_error_no_add!(
            cost,
            check_pds_enabled(
                "private_document_store_get_range",
                grove_version
                    .grovedb_versions
                    .operations
                    .private_document_store
                    .get_range,
            )
        );

        let tx = TxRef::for_read(&self.db, transaction);
        let transaction = Some(tx.as_ref());

        let element = cost_return_on_error!(
            &mut cost,
            self.flat_tree_at_read(path.clone(), key, transaction, grove_version)
        );

        // Look through NonCounted: a wrapped PrivateDocumentStore is still one.
        let (total_count, entry_size, chunk_power) = match element.underlying() {
            Element::PrivateDocumentStore(tc, es, cp, _) => (*tc, *es, *cp),
            _ => {
                return Err(Error::InvalidInput(
                    "element is not a private document store",
                ))
                .wrap_with_cost(cost);
            }
        };

        let store_path_vec = crate::util::subtree_path_with_key(&path, key);
        let store_path_refs: Vec<&[u8]> = store_path_vec.iter().map(|v| v.as_slice()).collect();
        let store_path = SubtreePath::from(store_path_refs.as_slice());

        let storage_ctx = self
            .db
            .subtree(store_path, None, tx.as_ref())
            .unwrap_add_cost(&mut cost);

        let store = cost_return_on_error!(
            &mut cost,
            PrivateDocumentStore::from_state(total_count, entry_size, chunk_power, storage_ctx)
                .map(|r| r.map_err(map_pds_err))
        );

        let page = cost_return_on_error!(
            &mut cost,
            store
                .get_range(start, limit)
                .map(|r| r.map_err(map_pds_err))
        );

        Ok(page).wrap_with_cost(cost)
    }

    /// Get the total count of entries in a PrivateDocumentStore.
    pub fn private_document_store_count<'db, 'b, B, P>(
        &'db self,
        path: P,
        key: &[u8],
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<u64, Error>
    where
        B: AsRef<[u8]> + 'b,
        P: Into<SubtreePath<'b, B>>,
    {
        let path: SubtreePath<B> = path.into();
        let mut cost = OperationCost::default();

        cost_return_on_error_no_add!(
            cost,
            check_pds_enabled(
                "private_document_store_count",
                grove_version
                    .grovedb_versions
                    .operations
                    .private_document_store
                    .count,
            )
        );

        let element = cost_return_on_error!(
            &mut cost,
            self.flat_tree_at_read(path, key, transaction, grove_version)
        );

        // Look through NonCounted: a wrapped PrivateDocumentStore is still one.
        match element.into_underlying() {
            Element::PrivateDocumentStore(total_count, ..) => Ok(total_count).wrap_with_cost(cost),
            _ => Err(Error::InvalidInput(
                "element is not a private document store",
            ))
            .wrap_with_cost(cost),
        }
    }

    /// Preprocess `PrivateDocumentStoreInsert` ops in a batch.
    ///
    /// For each group of insert ops targeting the same store:
    /// 1. Opens the store (BulkAppendTree + committed config)
    /// 2. Appends all entries in order (each validated against `entry_size`)
    /// 3. Replaces the ops with a single `ReplaceNonMerkTreeRoot` carrying
    ///    the new composite state root and updated element metadata
    ///
    /// The returned ops list contains no `PrivateDocumentStoreInsert`
    /// variants.
    pub(crate) fn preprocess_private_document_store_ops<'db>(
        &'db self,
        ops: Vec<QualifiedGroveDbOp>,
        transaction: &Transaction<'db, E>,
        storage_batch: &E::Batch,
        grove_version: &GroveVersion,
    ) -> CostResult<Vec<QualifiedGroveDbOp>, Error> {
        let mut cost = OperationCost::default();

        let has_pds_ops = ops
            .iter()
            .any(|op| matches!(op.op, GroveOp::PrivateDocumentStoreInsert { .. }));
        if !has_pds_ops {
            return Ok(ops).wrap_with_cost(cost);
        }

        cost_return_on_error_no_add!(
            cost,
            check_pds_enabled(
                "batch GroveOp::PrivateDocumentStoreInsert",
                grove_version
                    .grovedb_versions
                    .operations
                    .private_document_store
                    .insert,
            )
        );

        /// Tree path identifying a store in a batch (includes tree key as
        /// last segment).
        type TreePath = Vec<Vec<u8>>;

        // Group insert ops by path (which includes tree key).
        //
        // A BTreeMap, not a HashMap: the loop below performs cost-bearing
        // storage reads and entry-size validation per group, so with a
        // randomized iteration order two processes replaying the same batch
        // could fail on different groups, having accumulated different
        // operation costs, and surface different errors. Costs feed fees and
        // errors are consensus-visible, so the order must be canonical.
        // Insertion order WITHIN a group is preserved by the Vec.
        let mut pds_groups: BTreeMap<TreePath, Vec<Vec<u8>>> = BTreeMap::new();
        for op in ops.iter() {
            if let GroveOp::PrivateDocumentStoreInsert { entry } = &op.op {
                let tree_path = op.path.to_path();
                pds_groups.entry(tree_path).or_default().push(entry.clone());
            }
        }

        let mut replacements: BTreeMap<TreePath, QualifiedGroveDbOp> = BTreeMap::new();

        for (tree_path, entries) in pds_groups.iter() {
            // Extract parent path and tree key from the full path.
            let (path_vec, key_bytes) = {
                let mut p = tree_path.clone();
                let k = match p.pop() {
                    Some(k) => k,
                    None => {
                        return Err(Error::InvalidBatchOperation(
                            "append op path must have at least one segment",
                        ))
                        .wrap_with_cost(cost);
                    }
                };
                (p, k)
            };

            // Read the existing element to verify it's a PrivateDocumentStore.
            let path_slices: Vec<&[u8]> = path_vec.iter().map(|v| v.as_slice()).collect();
            let subtree_path = SubtreePath::from(path_slices.as_slice());

            let element = cost_return_on_error!(
                &mut cost,
                self.flat_tree_at_write(
                    subtree_path.clone(),
                    key_bytes.as_slice(),
                    Some(transaction),
                    transaction,
                    grove_version
                )
                .map_ok(|at_write| at_write.element)
            );

            // Look through NonCounted: a wrapped PrivateDocumentStore is
            // still one. The wrapper is restored when the replacement op is
            // applied (see the `ReplaceNonMerkTreeRoot` arm in
            // `batch/mod.rs`, which re-reads the stored element anyway).
            let (total_count, entry_size, chunk_power) = match element.underlying() {
                Element::PrivateDocumentStore(tc, es, cp, _) => (*tc, *es, *cp),
                _ => {
                    return Err(Error::InvalidInput(
                        "element is not a private document store",
                    ))
                    .wrap_with_cost(cost);
                }
            };

            // Open transactional storage (write-through cache + MMR overlay
            // provide read-after-write visibility).
            let mut st_path_vec = path_vec.clone();
            st_path_vec.push(key_bytes.clone());
            let st_path_refs: Vec<&[u8]> = st_path_vec.iter().map(|v| v.as_slice()).collect();
            let st_path = SubtreePath::from(st_path_refs.as_slice());

            let storage_ctx = self
                .db
                .subtree(st_path, Some(storage_batch), transaction)
                .unwrap_add_cost(&mut cost);

            let mut store = cost_return_on_error!(
                &mut cost,
                PrivateDocumentStore::from_state(total_count, entry_size, chunk_power, storage_ctx)
                    .map(|r| r.map_err(map_pds_err))
            );

            // Execute all inserts in ONE pass. `append_many` is byte-for-byte
            // equivalent to calling `append` per entry (same stored values,
            // same final state root) but O(N) in hash calls instead of
            // O(N^2): `append` recomputes the dense-buffer Merkle root on
            // every insert, so a full epoch at chunk_power 16 would cost
            // ~4.3 billion blake3 calls for 65,535 entries. Each entry is
            // still size-validated before it is written.
            let append_result = cost_return_on_error!(
                &mut cost,
                store
                    .append_many(entries.iter().map(|e| e.as_slice()), grove_version)
                    .map(|r| r.map_err(map_pds_err))
            );
            let new_state_root = append_result.state_root;
            let current_total_count = store.total_count();

            // Flush MMR overlay to storage (through the batch).
            cost_return_on_error_no_add!(
                cost,
                store.commit_mmr(grove_version).map_err(map_pds_err)
            );

            // Drop the store (and its storage context).
            drop(store);

            // Create a ReplaceNonMerkTreeRoot carrying the new state root and
            // element metadata. Key is restored for downstream (from_ops,
            // execute_ops_on_path).
            let replacement = QualifiedGroveDbOp {
                path: crate::batch::KeyInfoPath::from_known_owned_path(path_vec),
                key: Some(crate::batch::key_info::KeyInfo::KnownKey(key_bytes)),
                op: GroveOp::ReplaceNonMerkTreeRoot {
                    hash: new_state_root,
                    meta: crate::batch::NonMerkTreeMeta::PrivateDocumentStore {
                        total_count: current_total_count,
                        entry_size,
                        chunk_power,
                    },
                },
            };
            replacements.insert(tree_path.clone(), replacement);
        }

        // Build the new ops list: keep non-PDS ops, and emit each store's
        // single replacement in place of that store's FIRST insert op.
        // `replacements.remove` yields a given store exactly once, so it is
        // its own "first seen" marker — subsequent inserts for the same
        // store find nothing and are dropped.
        let mut result = Vec::with_capacity(ops.len());

        for op in ops.into_iter() {
            if matches!(op.op, GroveOp::PrivateDocumentStoreInsert { .. }) {
                if let Some(replacement) = replacements.remove(&op.path.to_path()) {
                    result.push(replacement);
                }
            } else {
                result.push(op);
            }
        }

        Ok(result).wrap_with_cost(cost)
    }
}
