//! BulkAppendTree operations for GroveDB.
//!
//! Thin bridge between GroveDB's storage/transaction/batch infrastructure
//! and the `grovedb-bulk-append-tree` crate which owns all pure data-structure
//! logic (buffer management, chunk compaction, MMR orchestration, hashing).

use std::collections::HashMap;

use grovedb_bulk_append_tree::{deserialize_chunk_blob, BulkAppendTree, RangePage};
use grovedb_costs::{
    cost_return_on_error, cost_return_on_error_into, cost_return_on_error_no_add, CostResult,
    CostsExt, OperationCost,
};
use grovedb_merk::element::insert::ElementInsertToStorageExtensions;
use grovedb_path::SubtreePath;
use grovedb_version::version::GroveVersion;

use crate::{
    batch::{GroveOp, NonMerkTreeMeta, QualifiedGroveDbOp},
    propagation::operations::FlatTreeAtWrite,
    util::TxRef,
    Element, Engine, Error, GroveDb, Transaction, TransactionArg,
};

/// Map a `BulkAppendError` to a GroveDB `Error`.
fn map_bulk_err(e: grovedb_bulk_append_tree::BulkAppendError) -> Error {
    Error::CorruptedData(format!("{}", e))
}

impl<E: Engine> GroveDb<E> {
    /// Append a value to a BulkAppendTree subtree.
    ///
    /// Auto-compacts when the buffer fills: serializes entries into a chunk
    /// blob, computes dense Merkle root, appends to chunk MMR, clears buffer.
    ///
    /// Returns `(state_root, global_position)` where global_position is the
    /// 0-based index of the appended value across all chunks and buffer.
    pub fn bulk_append<'db, 'b, B, P>(
        &'db self,
        path: P,
        key: &[u8],
        value: Vec<u8>,
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<([u8; 32], u64), Error>
    where
        B: AsRef<[u8]> + 'b,
        P: Into<SubtreePath<'b, B>>,
    {
        let path: SubtreePath<B> = path.into();
        let mut cost = OperationCost::default();
        if let Err(refused) = self.refuse_inside_a_callback(transaction, grove_version) {
            return Err(refused).wrap_with_cost(cost);
        }
        let tx = TxRef::new(&self.db, transaction);

        // 1. Validate element
        let FlatTreeAtWrite {
            element,
            stops_here,
        } = cost_return_on_error!(
            &mut cost,
            self.flat_tree_at_write(path.clone(), key, transaction, tx.as_ref(), grove_version)
        );

        // Look through NonCounted: a wrapped BulkAppendTree is still one.
        // Remember it so the element rewrite below can restore it when the
        // grove version calls for that.
        let stored_was_non_counted = element.is_non_counted();
        let (total_count, chunk_power, existing_flags) = match element.underlying() {
            Element::BulkAppendTree(tc, cp, flags) => (*tc, *cp, flags.clone()),
            _ => {
                return Err(Error::InvalidInput("element is not a BulkAppendTree"))
                    .wrap_with_cost(cost);
            }
        };

        // 2. Open transactional storage (write-through cache + MMR overlay
        //    provide read-after-write visibility)
        let subtree_path_vec = crate::util::subtree_path_with_key(&path, key);
        let subtree_path_refs: Vec<&[u8]> = subtree_path_vec.iter().map(|v| v.as_slice()).collect();
        let subtree_path = SubtreePath::from(subtree_path_refs.as_slice());

        let data_batch = E::Batch::default();
        let storage_ctx = self
            .db
            .subtree(subtree_path, Some(&data_batch), tx.as_ref())
            .unwrap_add_cost(&mut cost);

        // 3. Load tree, append
        let mut tree = cost_return_on_error_no_add!(
            cost,
            BulkAppendTree::from_state(total_count, chunk_power, storage_ctx).map_err(map_bulk_err)
        );

        let result = cost_return_on_error_no_add!(
            cost,
            tree.append(&value, grove_version).map_err(map_bulk_err)
        );

        cost.hash_node_calls += result.hash_count;
        // The value's chunk-blob share — its permanent bytes — is billed at
        // its own append, with the read of the committed slot that sizes a
        // rewrite (both zero under the shipped accounting); the compaction
        // blob is then a replacement of bytes already paid for (issue #822).
        cost += result.storage_accounting_cost;

        let new_state_root = result.state_root;
        let new_total_count = tree.total_count;

        // Flush MMR overlay to storage (through the batch)
        cost_return_on_error_no_add!(cost, tree.commit_mmr(grove_version).map_err(map_bulk_err));

        // Drop tree (and its embedded storage context) before opening merk
        drop(tree);

        // A write that stops at the tree leaves the Merk above it alone: the
        // tree's boundary takes what the write left, in the batch of the
        // records it put, and a finalize carries it into the tree's element.
        if stops_here {
            cost_return_on_error!(
                &mut cost,
                self.leave_flat_tree(
                    &subtree_path_vec,
                    NonMerkTreeMeta::BulkAppendTree {
                        total_count: new_total_count,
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
                .map_ok(|()| (new_state_root, total_count))
                .add_cost(cost);
        }

        // Commit data batch to make writes visible in the transaction.
        // Note: this commits subtree data before the parent element update
        // below. If the parent Merk update fails, the subtree data is orphaned
        // in the transaction. This is the same pattern as other direct GroveDB
        // operations — the caller is expected to rollback the tx on error.
        // The batch path (preprocess_bulk_append_ops) avoids this by using a
        // shared E::Batch that commits atomically with all other ops.
        cost_return_on_error!(
            &mut cost,
            self.db
                .apply_batch(data_batch, tx.as_ref())
                .map_err(Into::into)
        );

        // 4. Update element in parent Merk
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

        // A canonical indexed secondary row binds this entry's committed
        // value hash, and an append moves it while leaving `(count, sum)`
        // alone. Snapshot before the rewrite; mirror after.
        let old_indexed_state = cost_return_on_error!(
            &mut cost,
            crate::capture_indexed_entry_state(&parent_merk, key, &element, grove_version)
        );

        let updated_element =
            Element::new_bulk_append_tree(new_total_count, chunk_power, existing_flags);
        // Restore a stored NonCounted wrapper if the grove version calls
        // for it (consensus-gated — see
        // `rewrap_non_merk_tree_parent_element`).
        let updated_element = cost_return_on_error_no_add!(
            cost,
            GroveDb::rewrap_non_merk_tree_parent_element(
                updated_element,
                stored_was_non_counted,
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

        // 5. Propagate changes

        let mut merk_cache = HashMap::new();
        merk_cache.insert(path.clone(), parent_merk);

        cost_return_on_error!(
            &mut cost,
            self.propagate_changes_with_transaction_refreshing_indexed_row(
                merk_cache,
                path,
                key,
                old_indexed_state,
                tx.as_ref(),
                &batch,
                grove_version,
            )
        );

        // 6. Commit
        cost_return_on_error!(
            &mut cost,
            self.db.apply_batch(batch, tx.as_ref()).map_err(Into::into)
        );

        tx.commit_finalized(grove_version)
            .map_ok(|()| (new_state_root, total_count))
            .add_cost(cost)
    }

    /// Get a value from a BulkAppendTree by its global 0-based position.
    ///
    /// Transparently reads from either a completed epoch blob or the current
    /// buffer depending on the position.
    pub fn bulk_get_value<'db, 'b, B, P>(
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
        let tx = TxRef::for_read(&self.db, transaction);
        let transaction = Some(tx.as_ref());

        let element = cost_return_on_error!(
            &mut cost,
            self.flat_tree_at_read(path.clone(), key, transaction, grove_version)
        );

        // Look through NonCounted: a wrapped BulkAppendTree is still one.
        let (total_count, chunk_power) = match element.underlying() {
            Element::BulkAppendTree(tc, cp, _) => (*tc, *cp),
            _ => {
                return Err(Error::InvalidInput("element is not a BulkAppendTree"))
                    .wrap_with_cost(cost);
            }
        };

        if global_position >= total_count {
            return Ok(None).wrap_with_cost(cost);
        }

        let subtree_path_vec = crate::util::subtree_path_with_key(&path, key);
        let subtree_path_refs: Vec<&[u8]> = subtree_path_vec.iter().map(|v| v.as_slice()).collect();
        let subtree_path = SubtreePath::from(subtree_path_refs.as_slice());

        let storage_ctx = self
            .db
            .subtree(subtree_path, None, tx.as_ref())
            .unwrap_add_cost(&mut cost);

        let tree = cost_return_on_error_no_add!(
            cost,
            BulkAppendTree::from_state(total_count, chunk_power, storage_ctx).map_err(map_bulk_err)
        );

        let epoch_size = tree.epoch_size();
        let chunk_count = tree.chunk_count();
        let buffer_start = chunk_count * epoch_size;

        if global_position >= buffer_start {
            // Value is in the current buffer
            let buffer_pos = (global_position - buffer_start) as u16;
            let result = cost_return_on_error_no_add!(
                cost,
                tree.get_buffer_value(buffer_pos).map_err(map_bulk_err)
            );
            Ok(result).wrap_with_cost(cost)
        } else {
            // Value is in a completed chunk
            let chunk_idx = global_position / epoch_size;
            let pos_in_chunk = (global_position % epoch_size) as usize;
            let blob = cost_return_on_error_no_add!(
                cost,
                tree.get_chunk_value(chunk_idx)
                    .map_err(map_bulk_err)
                    .and_then(|opt| opt.ok_or_else(|| Error::CorruptedData(format!(
                        "missing chunk blob for index {}",
                        chunk_idx
                    ))))
            );
            let entries = cost_return_on_error_no_add!(
                cost,
                deserialize_chunk_blob(&blob).map_err(map_bulk_err)
            );
            Ok(entries.get(pos_in_chunk).cloned()).wrap_with_cost(cost)
        }
    }

    /// Fetch entries for the position range `[start, start + limit)` from a
    /// BulkAppendTree, clamped to its total count.
    ///
    /// This is the paginated-scan read path: clients walking "all entries
    /// since my cursor" call it with their cursor as `start` and advance by
    /// `entries.len()`. The read is chunk-aligned — each completed chunk
    /// overlapping the range is read and deserialized exactly once, so a
    /// page costs O(chunks touched) blob reads plus one read per buffer
    /// entry, not O(entries) random reads.
    ///
    /// The returned [`RangePage`] also carries the tree's `total_count`:
    /// positions `>= total_count` do not exist, so a page shorter than
    /// `limit` means the end of the tree was reached.
    pub fn bulk_get_range<'db, 'b, B, P>(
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
        let tx = TxRef::for_read(&self.db, transaction);
        let transaction = Some(tx.as_ref());

        let element = cost_return_on_error!(
            &mut cost,
            self.flat_tree_at_read(path.clone(), key, transaction, grove_version)
        );

        // Look through NonCounted: a wrapped BulkAppendTree is still one.
        let (total_count, chunk_power) = match element.underlying() {
            Element::BulkAppendTree(tc, cp, _) => (*tc, *cp),
            _ => {
                return Err(Error::InvalidInput("element is not a BulkAppendTree"))
                    .wrap_with_cost(cost);
            }
        };

        let subtree_path_vec = crate::util::subtree_path_with_key(&path, key);
        let subtree_path_refs: Vec<&[u8]> = subtree_path_vec.iter().map(|v| v.as_slice()).collect();
        let subtree_path = SubtreePath::from(subtree_path_refs.as_slice());

        let storage_ctx = self
            .db
            .subtree(subtree_path, None, tx.as_ref())
            .unwrap_add_cost(&mut cost);

        let tree = cost_return_on_error_no_add!(
            cost,
            BulkAppendTree::from_state(total_count, chunk_power, storage_ctx).map_err(map_bulk_err)
        );

        let page = cost_return_on_error!(
            &mut cost,
            tree.get_range(start, limit)
                .map(|r| r.map_err(map_bulk_err))
        );

        Ok(page).wrap_with_cost(cost)
    }

    /// Get a completed chunk blob from a BulkAppendTree.
    ///
    /// Returns the raw serialized blob (length-prefixed entries) for the given
    /// chunk index, or None if the chunk hasn't been completed yet.
    pub fn bulk_get_chunk<'db, 'b, B, P>(
        &'db self,
        path: P,
        key: &[u8],
        chunk_index: u64,
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<Option<Vec<u8>>, Error>
    where
        B: AsRef<[u8]> + 'b,
        P: Into<SubtreePath<'b, B>>,
    {
        let path: SubtreePath<B> = path.into();
        let mut cost = OperationCost::default();
        let tx = TxRef::for_read(&self.db, transaction);
        let transaction = Some(tx.as_ref());

        let element = cost_return_on_error!(
            &mut cost,
            self.flat_tree_at_read(path.clone(), key, transaction, grove_version)
        );

        // Look through NonCounted: a wrapped BulkAppendTree is still one.
        let (total_count, chunk_power) = match element.underlying() {
            Element::BulkAppendTree(tc, cp, _) => (*tc, *cp),
            _ => {
                return Err(Error::InvalidInput("element is not a BulkAppendTree"))
                    .wrap_with_cost(cost);
            }
        };

        let subtree_path_vec = crate::util::subtree_path_with_key(&path, key);
        let subtree_path_refs: Vec<&[u8]> = subtree_path_vec.iter().map(|v| v.as_slice()).collect();
        let subtree_path = SubtreePath::from(subtree_path_refs.as_slice());

        let storage_ctx = self
            .db
            .subtree(subtree_path, None, tx.as_ref())
            .unwrap_add_cost(&mut cost);

        let tree = cost_return_on_error_no_add!(
            cost,
            BulkAppendTree::from_state(total_count, chunk_power, storage_ctx).map_err(map_bulk_err)
        );

        let result = cost_return_on_error_no_add!(
            cost,
            tree.get_chunk_value(chunk_index).map_err(map_bulk_err)
        );

        Ok(result).wrap_with_cost(cost)
    }

    /// Get all current buffer entries from a BulkAppendTree.
    ///
    /// Returns entries that haven't been compacted into a chunk yet.
    pub fn bulk_get_buffer<'db, 'b, B, P>(
        &'db self,
        path: P,
        key: &[u8],
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<Vec<Vec<u8>>, Error>
    where
        B: AsRef<[u8]> + 'b,
        P: Into<SubtreePath<'b, B>>,
    {
        let path: SubtreePath<B> = path.into();
        let mut cost = OperationCost::default();
        let tx = TxRef::for_read(&self.db, transaction);
        let transaction = Some(tx.as_ref());

        let element = cost_return_on_error!(
            &mut cost,
            self.flat_tree_at_read(path.clone(), key, transaction, grove_version)
        );

        // Look through NonCounted: a wrapped BulkAppendTree is still one.
        let (total_count, chunk_power) = match element.underlying() {
            Element::BulkAppendTree(tc, cp, _) => (*tc, *cp),
            _ => {
                return Err(Error::InvalidInput("element is not a BulkAppendTree"))
                    .wrap_with_cost(cost);
            }
        };

        let subtree_path_vec = crate::util::subtree_path_with_key(&path, key);
        let subtree_path_refs: Vec<&[u8]> = subtree_path_vec.iter().map(|v| v.as_slice()).collect();
        let subtree_path = SubtreePath::from(subtree_path_refs.as_slice());

        let storage_ctx = self
            .db
            .subtree(subtree_path, None, tx.as_ref())
            .unwrap_add_cost(&mut cost);

        let tree = cost_return_on_error_no_add!(
            cost,
            BulkAppendTree::from_state(total_count, chunk_power, storage_ctx).map_err(map_bulk_err)
        );

        let buffer_count = tree.buffer_count();
        let mut entries = Vec::with_capacity(buffer_count as usize);
        for i in 0..buffer_count {
            let value = cost_return_on_error_no_add!(
                cost,
                tree.get_buffer_value(i)
                    .map_err(map_bulk_err)
                    .and_then(|opt| opt.ok_or_else(|| Error::CorruptedData(format!(
                        "missing buffer value at position {}",
                        i
                    ))))
            );
            entries.push(value);
        }

        Ok(entries).wrap_with_cost(cost)
    }

    /// Get the total count of values in a BulkAppendTree.
    pub fn bulk_count<'db, 'b, B, P>(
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

        let element = cost_return_on_error!(
            &mut cost,
            self.flat_tree_at_read(path, key, transaction, grove_version)
        );

        // Look through NonCounted: a wrapped BulkAppendTree is still one.
        match element.into_underlying() {
            Element::BulkAppendTree(total_count, ..) => Ok(total_count).wrap_with_cost(cost),
            _ => Err(Error::InvalidInput("element is not a BulkAppendTree")).wrap_with_cost(cost),
        }
    }

    /// Get the number of completed chunks in a BulkAppendTree.
    pub fn bulk_chunk_count<'db, 'b, B, P>(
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

        let element = cost_return_on_error!(
            &mut cost,
            self.flat_tree_at_read(path, key, transaction, grove_version)
        );

        // Look through NonCounted: a wrapped BulkAppendTree is still one.
        match element.into_underlying() {
            Element::BulkAppendTree(total_count, chunk_power, _) => {
                Ok(total_count / (1u32 << chunk_power) as u64).wrap_with_cost(cost)
            }
            _ => Err(Error::InvalidInput("element is not a BulkAppendTree")).wrap_with_cost(cost),
        }
    }

    /// Preprocess `BulkAppend` ops in a batch.
    ///
    /// Groups ops by (path, key), executes all appends (including compactions)
    /// via the `grovedb-bulk-append-tree` crate, then replaces them with
    /// `ReplaceTreeRootKey` ops carrying the final state_root and total_count.
    pub(crate) fn preprocess_bulk_append_ops<'db>(
        &'db self,
        ops: Vec<QualifiedGroveDbOp>,
        transaction: &Transaction<'db, E>,
        storage_batch: &E::Batch,
        grove_version: &GroveVersion,
    ) -> CostResult<Vec<QualifiedGroveDbOp>, Error> {
        let mut cost = OperationCost::default();

        let has_bulk_ops = ops
            .iter()
            .any(|op| matches!(op.op, GroveOp::BulkAppend { .. }));
        if !has_bulk_ops {
            return Ok(ops).wrap_with_cost(cost);
        }

        type TreePath = Vec<Vec<u8>>;

        // Group by path (which includes tree key)
        let mut bulk_groups: HashMap<TreePath, Vec<Vec<u8>>> = HashMap::new();
        for op in ops.iter() {
            if let GroveOp::BulkAppend { value } = &op.op {
                let tree_path = op.path.to_path();
                bulk_groups
                    .entry(tree_path)
                    .or_default()
                    .push(value.clone());
            }
        }

        let mut replacements: HashMap<TreePath, QualifiedGroveDbOp> = HashMap::new();

        for (tree_path, values) in bulk_groups.iter() {
            // Extract parent path and tree key from the full path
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

            // Read existing element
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

            // Look through NonCounted: a wrapped BulkAppendTree is still one.
            let (total_count, chunk_power, _flags) = match element.underlying() {
                Element::BulkAppendTree(tc, cp, flags) => (*tc, *cp, flags.clone()),
                _ => {
                    return Err(Error::InvalidInput("element is not a BulkAppendTree"))
                        .wrap_with_cost(cost);
                }
            };

            // Open transactional storage (write-through cache + MMR overlay
            // provide read-after-write visibility)
            let mut st_path_vec = path_vec.clone();
            st_path_vec.push(key_bytes.clone());
            let st_path_refs: Vec<&[u8]> = st_path_vec.iter().map(|v| v.as_slice()).collect();
            let st_path = SubtreePath::from(st_path_refs.as_slice());

            let storage_ctx = self
                .db
                .subtree(st_path, Some(storage_batch), transaction)
                .unwrap_add_cost(&mut cost);

            // Load tree with embedded storage
            let mut tree = cost_return_on_error_no_add!(
                cost,
                BulkAppendTree::from_state(total_count, chunk_power, storage_ctx)
                    .map_err(map_bulk_err)
            );

            // Process each value
            for value in values {
                let result = cost_return_on_error_no_add!(
                    cost,
                    tree.append(value, grove_version).map_err(map_bulk_err)
                );
                cost.hash_node_calls += result.hash_count;
                // The value's chunk-blob share and the committed-slot read,
                // billed per append as in the direct path (issue #822).
                cost += result.storage_accounting_cost;
            }

            // Compute final state root
            let new_state_root = cost_return_on_error_no_add!(
                cost,
                tree.compute_current_state_root(grove_version)
                    .map_err(map_bulk_err)
            );
            cost.hash_node_calls += 1;

            let current_total_count = tree.total_count;

            // Flush MMR overlay to storage (through the batch)
            cost_return_on_error_no_add!(
                cost,
                tree.commit_mmr(grove_version).map_err(map_bulk_err)
            );

            // Drop tree (and its embedded storage context)
            drop(tree);

            // Create replacement op
            // Key is restored for downstream (from_ops, execute_ops_on_path)
            let replacement = QualifiedGroveDbOp {
                path: crate::batch::KeyInfoPath::from_known_owned_path(path_vec),
                key: Some(crate::batch::key_info::KeyInfo::KnownKey(key_bytes)),
                op: GroveOp::ReplaceNonMerkTreeRoot {
                    hash: new_state_root,
                    meta: crate::batch::NonMerkTreeMeta::BulkAppendTree {
                        total_count: current_total_count,
                        chunk_power,
                    },
                },
            };
            replacements.insert(tree_path.clone(), replacement);
        }

        // Build new ops list
        let mut first_seen: HashMap<TreePath, bool> = HashMap::new();
        let mut result = Vec::with_capacity(ops.len());

        for op in ops.into_iter() {
            if matches!(op.op, GroveOp::BulkAppend { .. }) {
                let tree_path = op.path.to_path();
                if !first_seen.contains_key(&tree_path) {
                    first_seen.insert(tree_path.clone(), true);
                    if let Some(replacement) = replacements.remove(&tree_path) {
                        result.push(replacement);
                    }
                }
            } else {
                result.push(op);
            }
        }

        Ok(result).wrap_with_cost(cost)
    }
}
