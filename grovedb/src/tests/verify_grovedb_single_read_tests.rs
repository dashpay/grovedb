#[cfg(test)]
mod tests {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    use grovedb_costs::{
        storage_cost::key_value_cost::KeyValueStorageCost, ChildrenSizesWithIsSumTree, CostResult,
    };
    use grovedb_merk::{
        tree::{combine_hash, value_hash, TreeNode},
        tree_type::TreeType,
        CryptoHash, Merk,
    };
    use grovedb_path::SubtreePath;
    use grovedb_storage::{Storage, StorageBatch, StorageContext};
    use grovedb_version::version::GroveVersion;

    use crate::{
        reference_path::ReferencePathType,
        tests::{make_test_grovedb, TEST_LEAF},
        Element, Error, GroveDb,
    };

    struct CountingContext<S> {
        inner: S,
        gets: Arc<AtomicUsize>,
    }

    impl<'db, S: StorageContext<'db>> StorageContext<'db> for CountingContext<S> {
        type Batch = S::Batch;
        type RawIterator = S::RawIterator;

        fn put<K: AsRef<[u8]>>(
            &self,
            key: K,
            value: &[u8],
            children_sizes: ChildrenSizesWithIsSumTree,
            cost_info: Option<KeyValueStorageCost>,
        ) -> CostResult<(), grovedb_storage::Error> {
            self.inner.put(key, value, children_sizes, cost_info)
        }

        fn put_aux<K: AsRef<[u8]>>(
            &self,
            key: K,
            value: &[u8],
            cost_info: Option<KeyValueStorageCost>,
        ) -> CostResult<(), grovedb_storage::Error> {
            self.inner.put_aux(key, value, cost_info)
        }

        fn put_root<K: AsRef<[u8]>>(
            &self,
            key: K,
            value: &[u8],
            cost_info: Option<KeyValueStorageCost>,
        ) -> CostResult<(), grovedb_storage::Error> {
            self.inner.put_root(key, value, cost_info)
        }

        fn put_meta<K: AsRef<[u8]>>(
            &self,
            key: K,
            value: &[u8],
            cost_info: Option<KeyValueStorageCost>,
        ) -> CostResult<(), grovedb_storage::Error> {
            self.inner.put_meta(key, value, cost_info)
        }

        fn delete<K: AsRef<[u8]>>(
            &self,
            key: K,
            cost_info: Option<KeyValueStorageCost>,
        ) -> CostResult<(), grovedb_storage::Error> {
            self.inner.delete(key, cost_info)
        }

        fn delete_aux<K: AsRef<[u8]>>(
            &self,
            key: K,
            cost_info: Option<KeyValueStorageCost>,
        ) -> CostResult<(), grovedb_storage::Error> {
            self.inner.delete_aux(key, cost_info)
        }

        fn delete_root<K: AsRef<[u8]>>(
            &self,
            key: K,
            cost_info: Option<KeyValueStorageCost>,
        ) -> CostResult<(), grovedb_storage::Error> {
            self.inner.delete_root(key, cost_info)
        }

        fn delete_meta<K: AsRef<[u8]>>(
            &self,
            key: K,
            cost_info: Option<KeyValueStorageCost>,
        ) -> CostResult<(), grovedb_storage::Error> {
            self.inner.delete_meta(key, cost_info)
        }

        fn get<K: AsRef<[u8]>>(
            &self,
            key: K,
        ) -> CostResult<Option<Vec<u8>>, grovedb_storage::Error> {
            self.gets.fetch_add(1, Ordering::Relaxed);
            self.inner.get(key)
        }

        fn get_aux<K: AsRef<[u8]>>(
            &self,
            key: K,
        ) -> CostResult<Option<Vec<u8>>, grovedb_storage::Error> {
            self.inner.get_aux(key)
        }

        fn get_root<K: AsRef<[u8]>>(
            &self,
            key: K,
        ) -> CostResult<Option<Vec<u8>>, grovedb_storage::Error> {
            self.inner.get_root(key)
        }

        fn get_meta<K: AsRef<[u8]>>(
            &self,
            key: K,
        ) -> CostResult<Option<Vec<u8>>, grovedb_storage::Error> {
            self.inner.get_meta(key)
        }

        fn new_batch(&self) -> Self::Batch {
            self.inner.new_batch()
        }

        fn commit_batch(&self, batch: Self::Batch) -> CostResult<(), grovedb_storage::Error> {
            self.inner.commit_batch(batch)
        }

        fn raw_iter(&self) -> Self::RawIterator {
            self.inner.raw_iter()
        }

        fn raw_iter_aux(&self) -> Self::RawIterator {
            self.inner.raw_iter_aux()
        }
    }

    fn raw_get(db: &GroveDb, path: &[&[u8]], key: &[u8]) -> Vec<u8> {
        let tx = db.start_transaction();
        let ctx = db
            .db
            .get_transactional_storage_context(SubtreePath::from(path), None, &tx)
            .unwrap();
        ctx.get(key).unwrap().unwrap().expect("key must exist")
    }

    fn raw_put(db: &GroveDb, path: &[&[u8]], key: &[u8], value: &[u8]) {
        let tx = db.start_transaction();
        let batch = StorageBatch::new();
        {
            let ctx = db
                .db
                .get_transactional_storage_context(SubtreePath::from(path), Some(&batch), &tx)
                .unwrap();
            ctx.put(key, value, None, None).unwrap().unwrap();
        }
        db.db
            .commit_multi_context_batch(batch, Some(&tx))
            .unwrap()
            .unwrap();
        tx.commit().unwrap();
    }

    fn raw_delete(db: &GroveDb, path: &[&[u8]], key: &[u8]) {
        let tx = db.start_transaction();
        let batch = StorageBatch::new();
        {
            let ctx = db
                .db
                .get_transactional_storage_context(SubtreePath::from(path), Some(&batch), &tx)
                .unwrap();
            ctx.delete(key, None).unwrap().unwrap();
        }
        db.db
            .commit_multi_context_batch(batch, Some(&tx))
            .unwrap()
            .unwrap();
        tx.commit().unwrap();
    }

    fn subtree_root_key(db: &GroveDb, path: &[&[u8]], gv: &GroveVersion) -> Vec<u8> {
        let tx = db.start_transaction();
        let merk = db
            .open_transactional_merk_at_path(SubtreePath::from(path), &tx, None, gv)
            .unwrap()
            .unwrap();
        merk.root_key().expect("subtree must be non-empty")
    }

    fn raw_value_offsets(raw: &[u8]) -> (usize, usize) {
        let node = TreeNode::decode_raw_for_read(raw).expect("valid tree node");
        let val_start = raw.len() - node.value_as_slice().len();
        (val_start - 32, val_start)
    }

    #[test]
    fn verify_merk_performs_zero_point_reads_for_items() {
        let gv = GroveVersion::latest();
        let db = make_test_grovedb(gv);
        db.insert(
            [TEST_LEAF].as_ref(),
            b"items",
            Element::empty_tree(),
            None,
            None,
            gv,
        )
        .unwrap()
        .unwrap();
        for i in 0u32..100 {
            let key = format!("k_{i:04}");
            db.insert(
                [TEST_LEAF, b"items"].as_ref(),
                key.as_bytes(),
                Element::new_item(vec![i as u8; 64]),
                None,
                None,
                gv,
            )
            .unwrap()
            .unwrap();
        }

        let root_key = subtree_root_key(&db, &[TEST_LEAF, b"items"], gv);
        let tx = db.start_transaction();
        let gets = Arc::new(AtomicUsize::new(0));
        let path: SubtreePath<&[u8]> = [TEST_LEAF, b"items"].as_ref().into();

        for allow_cache in [true, false] {
            gets.store(0, Ordering::Relaxed);
            let ctx = CountingContext {
                inner: db
                    .db
                    .get_transactional_storage_context(path.clone(), None, &tx)
                    .unwrap(),
                gets: Arc::clone(&gets),
            };
            let merk = Merk::open_layered_with_root_key(
                ctx,
                Some(root_key.clone()),
                TreeType::NormalTree,
                None::<
                    &fn(
                        &[u8],
                        &GroveVersion,
                    )
                        -> Option<grovedb_merk::tree::kv::ValueDefinedCostType>,
                >,
                gv,
            )
            .unwrap()
            .unwrap();
            assert_eq!(gets.swap(0, Ordering::Relaxed), 1, "open loads only root");

            let issues = db
                .verify_merk_and_submerks_in_transaction(
                    merk,
                    &path,
                    None,
                    &tx,
                    true,
                    allow_cache,
                    gv,
                )
                .unwrap();
            assert!(issues.is_empty());
            assert_eq!(
                gets.load(Ordering::Relaxed),
                0,
                "verify_merk must do zero point reads (allow_cache={allow_cache})"
            );
        }
    }

    #[test]
    fn verify_grovedb_detects_flipped_value_byte_in_root_and_non_root_items() {
        let gv = GroveVersion::latest();
        for target_root in [false, true] {
            let db = make_test_grovedb(gv);
            db.insert(
                [TEST_LEAF].as_ref(),
                b"t",
                Element::empty_tree(),
                None,
                None,
                gv,
            )
            .unwrap()
            .unwrap();
            for i in 0u8..7 {
                db.insert(
                    [TEST_LEAF, b"t"].as_ref(),
                    &[b'a' + i],
                    Element::new_item(vec![0x42; 32]),
                    None,
                    None,
                    gv,
                )
                .unwrap()
                .unwrap();
            }

            let root_key = subtree_root_key(&db, &[TEST_LEAF, b"t"], gv);
            let target_key = if target_root {
                root_key
            } else {
                (0u8..7)
                    .map(|i| vec![b'a' + i])
                    .find(|k| k != &root_key)
                    .unwrap()
            };

            let mut raw = raw_get(&db, &[TEST_LEAF, b"t"], &target_key);
            let (hash_start, val_start) = raw_value_offsets(&raw);
            let stored_hash: CryptoHash = raw[hash_start..val_start].try_into().unwrap();
            let payload_byte = val_start + 4;
            raw[payload_byte] ^= 0x01;
            let expected_actual = value_hash(&raw[val_start..]).unwrap();
            assert_ne!(expected_actual, stored_hash);
            raw_put(&db, &[TEST_LEAF, b"t"], &target_key, &raw);

            let expected_path = vec![TEST_LEAF.to_vec(), b"t".to_vec(), target_key];
            for allow_cache in [true, false] {
                let issues = db.verify_grovedb(None, true, allow_cache, gv).unwrap();
                assert_eq!(issues.len(), 1, "issues: {issues:?}");
                assert_eq!(
                    issues.get(&expected_path),
                    Some(&(expected_actual, stored_hash, expected_actual)),
                );
            }
        }
    }

    #[test]
    fn verify_grovedb_detects_flipped_stored_value_hash_in_items_and_sum_items() {
        let gv = GroveVersion::latest();
        let db = make_test_grovedb(gv);
        db.insert(
            [TEST_LEAF].as_ref(),
            b"st",
            Element::empty_sum_tree(),
            None,
            None,
            gv,
        )
        .unwrap()
        .unwrap();
        for i in 0u8..5 {
            db.insert(
                [TEST_LEAF, b"st"].as_ref(),
                &[b'a' + i],
                Element::new_sum_item(10 + i as i64),
                None,
                None,
                gv,
            )
            .unwrap()
            .unwrap();
        }
        db.insert(
            [TEST_LEAF, b"st"].as_ref(),
            b"z",
            Element::new_item_with_sum_item(b"payload".to_vec(), 99),
            None,
            None,
            gv,
        )
        .unwrap()
        .unwrap();

        let mut expected_issues = Vec::new();
        for key in [b"a".as_slice(), b"z".as_slice()] {
            let mut raw = raw_get(&db, &[TEST_LEAF, b"st"], key);
            let (hash_start, val_start) = raw_value_offsets(&raw);
            raw[hash_start] ^= 0x80;
            let flipped_hash: CryptoHash = raw[hash_start..val_start].try_into().unwrap();
            let actual_hash = value_hash(&raw[val_start..]).unwrap();
            assert_ne!(actual_hash, flipped_hash);
            raw_put(&db, &[TEST_LEAF, b"st"], key, &raw);
            expected_issues.push((
                vec![TEST_LEAF.to_vec(), b"st".to_vec(), key.to_vec()],
                (actual_hash, flipped_hash, actual_hash),
            ));
        }

        for allow_cache in [true, false] {
            let issues = db.verify_grovedb(None, true, allow_cache, gv).unwrap();
            assert_eq!(issues.len(), expected_issues.len(), "issues: {issues:?}");
            for (path, hashes) in &expected_issues {
                assert_eq!(issues.get(path), Some(hashes));
            }
        }
    }

    #[test]
    fn verify_grovedb_detects_flipped_stored_value_hash_on_tree_and_reference() {
        let gv = GroveVersion::latest();
        let db = make_test_grovedb(gv);
        db.insert(
            [TEST_LEAF].as_ref(),
            b"sub",
            Element::empty_tree(),
            None,
            None,
            gv,
        )
        .unwrap()
        .unwrap();
        db.insert(
            [TEST_LEAF, b"sub"].as_ref(),
            b"item",
            Element::new_item(b"val".to_vec()),
            None,
            None,
            gv,
        )
        .unwrap()
        .unwrap();
        db.insert(
            [TEST_LEAF].as_ref(),
            b"ref",
            Element::new_reference(ReferencePathType::AbsolutePathReference(vec![
                TEST_LEAF.to_vec(),
                b"sub".to_vec(),
                b"item".to_vec(),
            ])),
            None,
            None,
            gv,
        )
        .unwrap()
        .unwrap();

        let sub_root_hash = {
            let tx = db.start_transaction();
            db.open_transactional_merk_at_path([TEST_LEAF, b"sub"].as_ref().into(), &tx, None, gv)
                .unwrap()
                .unwrap()
                .root_hash()
                .unwrap()
        };

        let mut raw_tree = raw_get(&db, &[TEST_LEAF], b"sub");
        let (h0, v0) = raw_value_offsets(&raw_tree);
        raw_tree[h0] ^= 0x01;
        let tree_flipped: CryptoHash = raw_tree[h0..v0].try_into().unwrap();
        let tree_combined =
            combine_hash(&value_hash(&raw_tree[v0..]).unwrap(), &sub_root_hash).unwrap();
        raw_put(&db, &[TEST_LEAF], b"sub", &raw_tree);

        let mut raw_ref = raw_get(&db, &[TEST_LEAF], b"ref");
        let (hr, vr) = raw_value_offsets(&raw_ref);
        raw_ref[hr] ^= 0x01;
        let ref_flipped: CryptoHash = raw_ref[hr..vr].try_into().unwrap();
        let target_elem_bytes = Element::new_item(b"val".to_vec()).serialize(gv).unwrap();
        let ref_combined = combine_hash(
            &value_hash(&raw_ref[vr..]).unwrap(),
            &value_hash(&target_elem_bytes).unwrap(),
        )
        .unwrap();
        raw_put(&db, &[TEST_LEAF], b"ref", &raw_ref);

        let issues = db.verify_grovedb(None, true, true, gv).unwrap();
        assert_eq!(
            issues.get(&vec![TEST_LEAF.to_vec(), b"sub".to_vec()]),
            Some(&(sub_root_hash, tree_combined, tree_flipped)),
        );
        assert_eq!(
            issues.get(&vec![TEST_LEAF.to_vec(), b"ref".to_vec()]),
            Some(&(ref_combined, ref_flipped, ref_combined)),
        );
    }

    #[test]
    fn verify_grovedb_errors_on_undecodable_node_and_undecodable_element() {
        let gv = GroveVersion::latest();

        // Undecodable non-root TreeNode
        let db = make_test_grovedb(gv);
        db.insert(
            [TEST_LEAF].as_ref(),
            b"a",
            Element::new_item(b"1".to_vec()),
            None,
            None,
            gv,
        )
        .unwrap()
        .unwrap();
        raw_put(&db, &[TEST_LEAF], b"zz", b"not-a-tree-node");
        match db.verify_grovedb(None, true, true, gv) {
            Err(Error::MerkError(grovedb_merk::Error::CorruptedData(msg))) => {
                assert!(!msg.is_empty());
            }
            other => panic!("expected MerkError(CorruptedData), got {other:?}"),
        }

        // Undecodable root TreeNode
        let db = make_test_grovedb(gv);
        db.insert(
            [TEST_LEAF].as_ref(),
            b"sub",
            Element::empty_tree(),
            None,
            None,
            gv,
        )
        .unwrap()
        .unwrap();
        db.insert(
            [TEST_LEAF, b"sub"].as_ref(),
            b"only",
            Element::new_item(b"1".to_vec()),
            None,
            None,
            gv,
        )
        .unwrap()
        .unwrap();
        raw_put(&db, &[TEST_LEAF, b"sub"], b"only", b"bad");
        match db.verify_grovedb(None, true, true, gv) {
            Err(Error::CorruptedData(msg)) => {
                assert!(
                    msg.contains("cannot open a subtree with given root key"),
                    "unexpected message: {msg}"
                );
            }
            other => panic!("expected CorruptedData, got {other:?}"),
        }

        // Valid TreeNode carrying undecodable Element bytes
        let db = make_test_grovedb(gv);
        db.insert(
            [TEST_LEAF].as_ref(),
            b"a",
            Element::new_item(b"1".to_vec()),
            None,
            None,
            gv,
        )
        .unwrap()
        .unwrap();
        db.insert(
            [TEST_LEAF].as_ref(),
            b"b",
            Element::new_item(b"2".to_vec()),
            None,
            None,
            gv,
        )
        .unwrap()
        .unwrap();
        let root_key = subtree_root_key(&db, &[TEST_LEAF], gv);
        let non_root = if root_key == b"a" { b"b" } else { b"a" };
        let raw = raw_get(&db, &[TEST_LEAF], non_root);
        let (_, val_start) = raw_value_offsets(&raw);
        let mut bad_elem_node = raw[..val_start].to_vec();
        bad_elem_node.extend_from_slice(&[0xFF, 0xFF, 0xFF]);
        raw_put(&db, &[TEST_LEAF], non_root, &bad_elem_node);
        match db.verify_grovedb(None, true, true, gv) {
            Err(Error::ElementError(_)) => {}
            other => panic!("expected ElementError, got {other:?}"),
        }
    }

    #[test]
    fn verify_grovedb_detects_missing_and_unlinked_nodes() {
        let gv = GroveVersion::latest();

        // Deleted root node in a multi-key subtree: remaining keys are unlinked
        let db = make_test_grovedb(gv);
        db.insert(
            [TEST_LEAF].as_ref(),
            b"sub",
            Element::empty_tree(),
            None,
            None,
            gv,
        )
        .unwrap()
        .unwrap();
        for i in 0u8..3 {
            db.insert(
                [TEST_LEAF, b"sub"].as_ref(),
                &[b'a' + i],
                Element::new_item(vec![i; 8]),
                None,
                None,
                gv,
            )
            .unwrap()
            .unwrap();
        }
        let root_key = subtree_root_key(&db, &[TEST_LEAF, b"sub"], gv);
        raw_delete(&db, &[TEST_LEAF, b"sub"], &root_key);
        match db.verify_grovedb(None, true, true, gv) {
            Err(Error::CorruptedData(msg)) => {
                assert!(
                    msg.contains("expected merk to contain value at key"),
                    "unexpected message: {msg}"
                );
            }
            other => panic!("expected CorruptedData for unlinked node, got {other:?}"),
        }

        // Orphaned raw node in an empty subtree
        let db = make_test_grovedb(gv);
        db.insert(
            [TEST_LEAF].as_ref(),
            b"empty",
            Element::empty_tree(),
            None,
            None,
            gv,
        )
        .unwrap()
        .unwrap();
        db.insert(
            [TEST_LEAF].as_ref(),
            b"donor",
            Element::new_item(b"x".to_vec()),
            None,
            None,
            gv,
        )
        .unwrap()
        .unwrap();
        let valid_node_bytes = raw_get(&db, &[TEST_LEAF], b"donor");
        raw_put(&db, &[TEST_LEAF, b"empty"], b"orphan", &valid_node_bytes);
        match db.verify_grovedb(None, true, true, gv) {
            Err(Error::CorruptedData(msg)) => {
                assert!(
                    msg.contains("expected merk to contain value at key"),
                    "unexpected message: {msg}"
                );
            }
            other => panic!("expected CorruptedData for orphan in empty tree, got {other:?}"),
        }

        // Deleted non-root node in a CountTree: aggregate check catches it
        let db = make_test_grovedb(gv);
        db.insert(
            [TEST_LEAF].as_ref(),
            b"ct",
            Element::empty_count_tree(),
            None,
            None,
            gv,
        )
        .unwrap()
        .unwrap();
        for i in 0u8..5 {
            db.insert(
                [TEST_LEAF, b"ct"].as_ref(),
                &[b'a' + i],
                Element::new_item(vec![i; 8]),
                None,
                None,
                gv,
            )
            .unwrap()
            .unwrap();
        }
        let ct_root = subtree_root_key(&db, &[TEST_LEAF, b"ct"], gv);
        let non_root = (0u8..5)
            .map(|i| vec![b'a' + i])
            .find(|k| k != &ct_root)
            .unwrap();
        raw_delete(&db, &[TEST_LEAF, b"ct"], &non_root);
        let issues = db.verify_grovedb(None, true, true, gv).unwrap();
        assert!(
            issues.contains_key(&vec![TEST_LEAF.to_vec(), b"ct".to_vec()]),
            "expected aggregate mismatch at count tree path, got {issues:?}"
        );
    }
}
