use super::super::RocksDbStorage;
use super::*;
use crate::{
    rocksdb_storage::test_utils::TempStorage, Batch, Storage, StorageBatch, StorageContext,
};
use grovedb_costs::storage_cost::key_value_cost::KeyValueStorageCost;

type Dump = Vec<(usize, Vec<u8>, Vec<u8>)>;

fn dump(tx: &Tx) -> Dump {
    let mut rows = vec![];
    for (slot, cf) in families(&tx.storage.db).into_iter().enumerate() {
        let mut it = tx.raw_iterator_cf(cf);
        it.seek_to_first();
        while it.valid() {
            let key = it.key().unwrap();
            let val = it.value().unwrap();
            assert_eq!(tx.get_cf(cf, key).unwrap().as_deref(), Some(val));
            if slot == 0 {
                assert_eq!(tx.get(key).unwrap().as_deref(), Some(val));
            }
            rows.push((slot, key.to_vec(), val.to_vec()));
            it.next();
        }
        it.status().unwrap();
        it.seek_to_last();
        for (_, key, val) in rows.iter().rev().take_while(|r| r.0 == slot) {
            assert_eq!(it.key(), Some(key.as_slice()));
            assert_eq!(it.value(), Some(val.as_slice()));
            it.prev();
        }
        assert!(!it.valid());
        it.status().unwrap();
    }
    rows
}

#[test]
fn restores_pending_and_committed_values_in_every_family() {
    let store = TempStorage::new();
    let cfs = families(&store.db);
    let seed = store.start_transaction();
    for (slot, cf) in cfs.iter().enumerate() {
        seed.put_cf(cf, b"key", [slot as u8]).unwrap();
        seed.put_cf(cf, b"empty", []).unwrap();
        seed.put_cf(cf, b"deleted", b"seed").unwrap();
    }
    seed.commit().unwrap();
    let tx = store.start_transaction();
    for cf in cfs {
        tx.delete_cf(cf, b"deleted").unwrap();
        tx.put_cf(cf, b"pending", b"prefix").unwrap();
    }
    let before = dump(&tx);
    tx.begin_undo_scope().unwrap();
    tx.put(b"key", b"default").unwrap();
    tx.delete(b"pending").unwrap();
    for cf in cfs {
        tx.delete_cf(cf, b"empty").unwrap();
        tx.put_cf(cf, b"new", b"first").unwrap();
        tx.delete_cf(cf, b"new").unwrap();
        let mut batch = WriteBatchWithTransaction::default();
        batch.put_cf(cf, b"new", b"last");
        batch.delete_cf(cf, b"key");
        batch.put_cf(cf, b"key", b"replacement");
        batch.put_cf(cf, b"deleted", b"resurrected");
        batch.delete_cf(cf, b"pending");
        tx.rebuild_from_writebatch(&batch).unwrap();
    }
    assert_ne!(dump(&tx), before);
    assert_eq!(tx.undo.borrow().scopes[0].images.len(), 20);
    tx.rollback_undo_scope().unwrap();
    assert_eq!(dump(&tx), before);
    tx.commit().unwrap();
    assert_eq!(dump(&store.start_transaction()), before);
}

#[test]
fn immediate_and_staged_contexts_preserve_logical_costs() {
    let store = TempStorage::new();
    let tx = store.start_transaction();
    let ctx = store
        .get_immediate_storage_context_by_subtree_prefix([7; 32], &tx)
        .unwrap();
    ctx.put_aux(b"a", b"old", None).unwrap().unwrap();
    ctx.put_root(b"a", b"root", None).unwrap().unwrap();
    ctx.put_meta(b"a", b"metadata", None).unwrap().unwrap();
    let before = dump(&tx);
    let mut reference = None;
    for journal in [false, true] {
        if journal {
            tx.begin_undo_scope().unwrap();
        } else {
            tx.set_savepoint();
        }
        ctx.delete_aux(b"a", None).unwrap().unwrap();
        ctx.delete_root(b"a", None).unwrap().unwrap();
        ctx.delete_meta(b"a", None).unwrap().unwrap();
        ctx.put_meta(b"m", b"other", None).unwrap().unwrap();
        let mut batch = ctx.new_batch();
        batch.put(b"key", b"data", None, None).unwrap();
        batch.put_aux(b"a", b"batch", None).unwrap();
        batch.put_root(b"a", b"another root", None).unwrap();
        let immediate = ctx.commit_batch(batch);
        immediate.value.unwrap();
        let multi = StorageBatch::new();
        let staged = store
            .get_transactional_storage_context_by_subtree_prefix([7; 32], Some(&multi), &tx)
            .unwrap();
        staged.delete(b"key", None).unwrap().unwrap();
        staged.put_aux(b"two", b"aux", None).unwrap().unwrap();
        staged.put_meta(b"a", b"new", None).unwrap().unwrap();
        staged.delete_root(b"a", None).unwrap().unwrap();
        let result = store.commit_multi_context_batch(multi, Some(&tx));
        result.value.unwrap();
        let changed = (dump(&tx), immediate.cost, result.cost);
        assert_ne!(changed.0, before);
        if journal {
            assert_eq!(Some(changed), reference);
            tx.rollback_undo_scope().unwrap();
        } else {
            reference = Some(changed);
            tx.rollback_to_savepoint().unwrap();
        }
        assert_eq!(dump(&tx), before);
    }
}

#[test]
fn continued_batch_captures_staged_clear_only_when_applied() {
    let store = TempStorage::new();
    let tx = store.start_transaction();
    let prefix = [3; 32];
    let immediate = store
        .get_immediate_storage_context_by_subtree_prefix(prefix, &tx)
        .unwrap();
    immediate
        .put(b"old", b"value", None, None)
        .unwrap()
        .unwrap();
    let before = dump(&tx);
    tx.begin_undo_scope().unwrap();
    let clear = StorageBatch::new();
    store
        .get_transactional_storage_context_by_subtree_prefix(prefix, Some(&clear), &tx)
        .unwrap()
        .clear()
        .unwrap()
        .unwrap();
    let (mut batch, mut pending) = store.build_write_batch(clear).unwrap().unwrap();
    let suffix = StorageBatch::new();
    store
        .get_transactional_storage_context_by_subtree_prefix(prefix, Some(&suffix), &tx)
        .unwrap()
        .put(b"new", b"suffix", None, None)
        .unwrap()
        .unwrap();
    pending += store
        .continue_write_batch(&mut batch, suffix)
        .unwrap()
        .unwrap();
    assert!(tx.undo.borrow().scopes[0].images.is_empty());
    assert_eq!(dump(&tx), before);
    store
        .commit_db_write_batch(batch, pending, Some(&tx))
        .unwrap()
        .unwrap();
    assert_eq!(immediate.get(b"old").unwrap().unwrap(), None);
    assert_eq!(immediate.get(b"new").unwrap().unwrap().unwrap(), b"suffix");
    tx.rollback_undo_scope().unwrap();
    assert_eq!(dump(&tx), before);
}

#[test]
fn nested_success_and_failure_preserve_outer_before_images() {
    let store = TempStorage::new();
    let tx = store.start_transaction();
    tx.set_savepoint();
    tx.put(b"k", b"prefix").unwrap();
    tx.begin_undo_scope().unwrap();
    tx.put(b"k", b"outer").unwrap();
    assert!(tx.rollback_to_savepoint().is_err());
    for keep in [false, true] {
        tx.begin_undo_scope().unwrap();
        tx.delete(b"k").unwrap();
        tx.put(b"child", b"created").unwrap();
        if keep {
            tx.finish_undo_scope().unwrap();
        } else {
            tx.rollback_undo_scope().unwrap();
            assert_eq!(tx.get(b"k").unwrap().unwrap(), b"outer");
            assert_eq!(tx.get(b"child").unwrap(), None);
        }
    }
    tx.rollback_undo_scope().unwrap();
    assert_eq!(tx.get(b"k").unwrap().unwrap(), b"prefix");
    assert_eq!(tx.get(b"child").unwrap(), None);
    tx.rollback_to_savepoint().unwrap();
    assert!(dump(&tx).is_empty());
    tx.begin_undo_scope().unwrap();
    tx.put(b"ok", b"kept").unwrap();
    tx.finish_undo_scope().unwrap();
    tx.commit().unwrap();
    assert_eq!(
        store.start_transaction().get(b"ok").unwrap().unwrap(),
        b"kept"
    );
}

#[test]
fn unresolved_scopes_cannot_leak_through_commit_or_reuse() {
    let store = TempStorage::new();
    assert!(matches!(
        store.start_snapshot_read_transaction().begin_undo_scope(),
        Err(Error::SnapshotReadOnlyTransaction("begin undo"))
    ));
    for mode in 0..4 {
        let tx = store.start_transaction();
        assert!(!tx.is_poisoned());
        assert!(tx.rollback_undo_scope().is_err());
        assert!(tx.finish_undo_scope().is_err());
        assert!(!tx.is_poisoned());
        tx.begin_undo_scope().unwrap();
        tx.put(b"refused", b"value").unwrap();
        assert!(tx.rollback_to_savepoint().is_err());
        assert!(!tx.is_poisoned());
        match mode {
            0 => drop(tx),
            1 => assert!(tx.commit().is_err()),
            2 => {
                tx.set_savepoint();
                assert!(tx.is_poisoned());
                assert!(tx.rollback_to_savepoint().is_err());
                assert!(tx.rollback_undo_scope().is_err());
                assert!(tx.finish_undo_scope().is_err());
                assert!(tx.put(b"x", b"v").is_err());
                assert!(tx.commit().is_err());
            }
            _ => {
                tx.rollback().unwrap();
                assert!(tx.finish_undo_scope().is_err());
                tx.commit().unwrap();
            }
        }
        assert!(dump(&store.start_transaction()).is_empty());
    }
}

#[test]
fn depth_reveals_missing_and_extra_closes() {
    let store = TempStorage::new();
    assert_eq!(
        store.start_snapshot_read_transaction().undo_scope_depth(),
        0
    );
    let tx = store.start_transaction();
    assert_eq!(tx.undo_scope_depth(), 0);
    tx.begin_undo_scope().unwrap();
    tx.put(b"outer", b"value").unwrap();
    let entry = tx.undo_scope_depth();
    assert_eq!(entry, 1);

    // A missing close. Balanced nested scopes neither hide nor repair it.
    tx.begin_undo_scope().unwrap();
    tx.begin_undo_scope().unwrap();
    tx.finish_undo_scope().unwrap();
    assert!(!tx.is_poisoned());
    assert_eq!(tx.undo_scope_depth(), entry + 1);
    tx.rollback_undo_scope().unwrap();
    assert_eq!(tx.undo_scope_depth(), entry);

    // An extra close succeeds on the outer scope. Only the depth shows it.
    tx.rollback_undo_scope().unwrap();
    assert!(!tx.is_poisoned());
    assert_eq!(tx.undo_scope_depth(), entry - 1);
    assert_eq!(tx.get(b"outer").unwrap(), None);

    // A refused close does not count, and a full rollback drops every scope.
    assert!(tx.finish_undo_scope().is_err());
    assert_eq!(tx.undo_scope_depth(), 0);
    tx.begin_undo_scope().unwrap();
    tx.begin_undo_scope().unwrap();
    tx.rollback().unwrap();
    assert_eq!(tx.undo_scope_depth(), 0);
    tx.commit().unwrap();
}

#[test]
fn inactive_transactions_skip_batch_inspection() {
    let store = TempStorage::new();
    let tx = store.start_transaction();
    let mut batch = WriteBatchWithTransaction::default();
    batch.put(b"k", b"v");
    tx.rebuild_from_writebatch(&batch).unwrap();
    assert_eq!(tx.get(b"k").unwrap().unwrap(), b"v");
    tx.delete(b"k").unwrap();
    assert_eq!(tx.undo.borrow().scopes.capacity(), 0);
    assert!(store.cf_ids.get().is_none());
}

#[test]
fn unsupported_records_are_rejected_before_mutation() {
    let store = TempStorage::new();
    let tx = store.start_transaction();
    tx.begin_undo_scope().unwrap();
    let cf = cf_aux(&store.db);
    let mut merge = WriteBatchWithTransaction::default();
    merge.put(b"first", b"data");
    merge.merge_cf(cf, b"other", b"operand");
    let mut single = WriteBatchWithTransaction::default();
    single.put(b"first", b"data");
    single.single_delete(b"other");
    // The Rust binding exposes range deletes only on non-transactional
    // batches, but their serialized representation is interchangeable.
    let mut range = rocksdb::WriteBatch::default();
    range.put(b"first", b"data");
    range.delete_range_cf(cf, b"a", b"z");

    let dir = tempfile::TempDir::new().unwrap();
    let mut opts = rocksdb::Options::default();
    opts.create_if_missing(true);
    opts.create_missing_column_families(true);
    let foreign = Db::open_cf(&opts, dir.path(), ["a", "b", "c", "d"]).unwrap();
    let mut unknown = WriteBatchWithTransaction::default();
    unknown.put(b"first", b"data");
    unknown.delete_cf(foreign.cf_handle("d").unwrap(), b"other");

    for batch in [
        merge,
        single,
        unknown,
        WriteBatchWithTransaction::from_data(range.data()),
    ] {
        assert_eq!(tx.get(b"first").unwrap(), None);
        assert!(tx.rebuild_from_writebatch(&batch).is_err());
        let state = tx.undo.borrow();
        assert!(state.scopes[0].images.is_empty());
        assert!(state.scopes[0].reads.iter().any(Option::is_some));
        assert_eq!(tx.tx.get_writebatch().len(), 0);
    }
    tx.rollback_undo_scope().unwrap();
    assert_eq!(tx.tx.get_writebatch().len(), 0);
    assert!(dump(&tx).is_empty());
}

#[test]
fn uncounted_log_records_are_rejected() {
    let store = TempStorage::new();
    let tx = store.start_transaction();
    tx.begin_undo_scope().unwrap();
    let mut batch = WriteBatchWithTransaction::default();
    batch.put(b"first", b"data");
    batch.put_log_data(b"uncounted");
    assert!(tx.rebuild_from_writebatch(&batch).is_err());
    assert_eq!(tx.tx.get_writebatch().len(), 0);
    assert!(tx.undo.borrow().scopes[0].images.is_empty());
}

#[test]
fn mixed_traces_match_native_savepoints() {
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let open = || {
        dirs.each_ref()
            .map(|dir| RocksDbStorage::default_rocksdb_with_path(dir.path()).unwrap())
    };
    let mut stores = open();
    for seed in [12u64, 0x5eed, 0xdecaf, 0xfeedface] {
        let [control, journal] = &stores;
        let native = control.start_transaction();
        let undo = journal.start_transaction();
        let mut rng = seed;
        let mut next = || {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
            rng >> 16
        };
        let mut rewind = Vec::new();
        for step in 0..512 {
            match next() % 8 {
                0 | 1 if rewind.len() < 8 => {
                    // rust-rocksdb cannot pop without rewinding. Decide at
                    // entry so successful children need no native marker.
                    let rollback = next() & 1 == 0;
                    rewind.push(rollback);
                    if rollback {
                        native.set_savepoint();
                    }
                    undo.begin_undo_scope().unwrap();
                }
                2 | 3 if !rewind.is_empty() => {
                    if rewind.pop().unwrap() {
                        native.rollback_to_savepoint().unwrap();
                        undo.rollback_undo_scope().unwrap();
                    } else {
                        undo.finish_undo_scope().unwrap();
                    }
                }
                _ => {
                    let slot = next() as usize % 4;
                    let key = [(next() % 8) as u8];
                    let value = next().to_le_bytes();
                    let bytes = &value[..next() as usize % 9];
                    let op = next() % 6;
                    for tx in [&native, &undo] {
                        let handles = families(&tx.storage.db);
                        let cf = handles[slot];
                        match op {
                            0 => tx.put(key, bytes).unwrap(),
                            1 => tx.delete(key).unwrap(),
                            2 => tx.put_cf(cf, key, bytes).unwrap(),
                            3 => tx.delete_cf(cf, key).unwrap(),
                            _ => {
                                let mut batch = WriteBatchWithTransaction::default();
                                batch.put(key, value);
                                batch.delete_cf(cf, key);
                                batch.put_cf(cf, key, bytes);
                                if op == 4 {
                                    batch.delete(key);
                                }
                                tx.rebuild_from_writebatch(&batch).unwrap();
                            }
                        }
                    }
                    assert_eq!(native.get(key).unwrap(), undo.get(key).unwrap());
                }
            }
            assert_eq!(dump(&native), dump(&undo), "seed {seed}, step {step}");
        }
        for rollback in rewind.into_iter().rev() {
            if rollback {
                native.rollback_to_savepoint().unwrap();
                undo.rollback_undo_scope().unwrap();
            } else {
                undo.finish_undo_scope().unwrap();
            }
        }
        let expected = dump(&native);
        assert_eq!(dump(&undo), expected);
        native.commit().unwrap();
        undo.commit().unwrap();
        drop(stores);
        stores = open();
        for store in &stores {
            assert_eq!(dump(&store.start_transaction()), expected, "seed {seed}");
        }
    }
}

#[test]
fn partial_replay_failure_forbids_commit() {
    let store = TempStorage::new();
    let tx = store.start_transaction();
    tx.set_savepoint();
    tx.begin_undo_scope().unwrap();
    tx.put(b"first", b"dirty").unwrap();
    tx.put(b"second", b"reverted").unwrap();
    tx.undo.borrow_mut().fail_on_key = Some(b"first".to_vec());
    assert!(tx.rollback_undo_scope().is_err());
    assert!(tx.is_poisoned());
    assert_eq!(tx.get(b"second").unwrap(), None);
    assert_eq!(tx.get(b"first").unwrap().unwrap(), b"dirty");
    assert!(tx.begin_undo_scope().is_err());
    assert!(tx.finish_undo_scope().is_err());
    assert!(tx.rollback_undo_scope().is_err());
    assert!(tx.rollback_to_savepoint().is_err());
    assert!(tx
        .rebuild_from_writebatch(&WriteBatchWithTransaction::default())
        .is_err());
    assert!(tx.delete(b"first").is_err());
    assert!(tx.commit().is_err());
    assert!(dump(&store.start_transaction()).is_empty());
}

#[test]
fn batch_uses_actual_cf_ids_after_reopen() {
    use super::super::{AUX_CF_NAME, META_CF_NAME, ROOTS_CF_NAME};
    let dir = tempfile::TempDir::new().unwrap();
    let mut opts = rocksdb::Options::default();
    opts.create_if_missing(true);
    opts.create_missing_column_families(true);
    drop(
        Db::open_cf(
            &opts,
            dir.path(),
            [META_CF_NAME, ROOTS_CF_NAME, AUX_CF_NAME],
        )
        .unwrap(),
    );
    let store = RocksDbStorage::default_rocksdb_with_path(dir.path()).unwrap();
    let tx = store.start_transaction();
    let handles = families(&store.db);
    for (i, cf) in handles.iter().enumerate() {
        tx.put_cf(cf, b"only", [i as u8]).unwrap();
    }
    let before = dump(&tx);
    for cf in handles {
        tx.begin_undo_scope().unwrap();
        let mut batch = WriteBatchWithTransaction::default();
        batch.delete_cf(cf, b"only");
        tx.rebuild_from_writebatch(&batch).unwrap();
        assert_eq!(tx.get_cf(cf, b"only").unwrap(), None);
        tx.rollback_undo_scope().unwrap();
        assert_eq!(dump(&tx), before);
    }
}

#[test]
fn cached_absence_empty_and_overwrites_follow_every_default_write_path() {
    let store = TempStorage::new();
    let tx = store.start_transaction();
    let cf = cf_default(&store.db);
    tx.put(b"empty", []).unwrap();
    tx.put_cf(cf_aux(&store.db), b"missing", b"aux").unwrap();
    let before = dump(&tx);
    tx.begin_undo_scope().unwrap();
    assert_eq!(tx.get(b"missing").unwrap(), None);
    assert_eq!(tx.get(b"empty").unwrap(), Some(vec![]));
    tx.delete_cf(cf_aux(&store.db), b"missing").unwrap();
    tx.put_cf(cf, b"missing", b"new").unwrap();
    assert_eq!(tx.get_cf(cf, b"missing").unwrap().unwrap(), b"new");
    assert_eq!(tx.get(b"missing").unwrap().unwrap(), b"new");
    tx.delete_cf(cf, b"missing").unwrap();
    assert_eq!(tx.get(b"missing").unwrap(), None);
    tx.put(b"missing", b"again").unwrap();
    assert_eq!(tx.get_cf(cf, b"missing").unwrap().unwrap(), b"again");
    tx.delete(b"missing").unwrap();
    assert_eq!(tx.get(b"missing").unwrap(), None);
    let mut batch = WriteBatchWithTransaction::default();
    batch.put(b"missing", b"intermediate");
    batch.put_cf(cf, b"missing", b"last");
    batch.delete(b"empty");
    tx.rebuild_from_writebatch(&batch).unwrap();
    assert_eq!(tx.get(b"missing").unwrap().unwrap(), b"last");
    assert_eq!(tx.get(b"empty").unwrap(), None);
    assert_eq!(tx.undo.borrow().scopes[0].images.len(), 3);
    tx.rollback_undo_scope().unwrap();
    assert_eq!(dump(&tx), before);
}

#[test]
fn nested_reads_track_child_finish_rollback_and_failed_replay() {
    let store = TempStorage::new();
    let tx = store.start_transaction();
    tx.put(b"k", b"old").unwrap();
    tx.begin_undo_scope().unwrap();
    assert_eq!(tx.get(b"k").unwrap().unwrap(), b"old");
    tx.begin_undo_scope().unwrap();
    tx.put(b"k", b"inner").unwrap();
    tx.finish_undo_scope().unwrap();
    for keep in [false, true] {
        assert_eq!(tx.get(b"k").unwrap().unwrap(), b"inner");
        tx.begin_undo_scope().unwrap();
        tx.put(b"k", b"another").unwrap();
        assert_eq!(tx.get(b"k").unwrap().unwrap(), b"another");
        if keep {
            tx.finish_undo_scope().unwrap();
        } else {
            tx.rollback_undo_scope().unwrap();
        }
    }
    assert_eq!(tx.get(b"k").unwrap().unwrap(), b"another");
    tx.begin_undo_scope().unwrap();
    tx.delete(b"k").unwrap();
    tx.undo.borrow_mut().fail_on_key = Some(b"k".to_vec());
    assert!(tx.rollback_undo_scope().is_err());
    assert!(tx.is_poisoned());
    assert_eq!(tx.get(b"k").unwrap(), None);
    assert_eq!(tx.get_cf(cf_default(&store.db), b"k").unwrap(), None);
    assert!(tx.finish_undo_scope().is_err());
    tx.rollback().unwrap();
    assert!(!tx.is_poisoned());
    assert_eq!(tx.get(b"k").unwrap(), None);
    assert!(tx.undo.borrow().scopes.is_empty());
    tx.begin_undo_scope().unwrap();
    tx.put(b"k", b"recovered").unwrap();
    tx.finish_undo_scope().unwrap();
    tx.commit().unwrap();
    assert_eq!(
        store.start_transaction().get(b"k").unwrap().unwrap(),
        b"recovered"
    );
}

#[test]
fn cache_collisions_and_oversized_reads_fall_back_to_exact_lookup() {
    let store = TempStorage::new();
    let tx = store.start_transaction();
    let large = vec![11; MAX_SAMPLE_BYTES + 1];
    let exact = vec![22; MAX_SAMPLE_BYTES - 1];
    tx.put(b"x", &exact).unwrap();
    tx.put(b"big", &large).unwrap();
    for i in 0..=READ_SLOTS {
        tx.put(i.to_le_bytes(), i.to_be_bytes()).unwrap();
    }
    let before = dump(&tx);
    tx.begin_undo_scope().unwrap();
    assert_eq!(tx.get(b"big").unwrap().unwrap(), large);
    assert!(tx.undo.borrow().scopes[0].reads.iter().all(Option::is_none));
    assert_eq!(tx.get(b"x").unwrap().unwrap(), exact);
    assert!(tx.undo.borrow().scopes[0].reads.iter().any(Option::is_some));
    tx.delete(b"big").unwrap();
    // More keys than slots guarantees a collision for every hash seed.
    for _ in 0..2 {
        for i in 0..=READ_SLOTS {
            assert_eq!(tx.get(i.to_le_bytes()).unwrap().unwrap(), i.to_be_bytes());
        }
    }
    for i in (0..=READ_SLOTS).rev() {
        tx.delete(i.to_le_bytes()).unwrap();
        assert_eq!(tx.get(i.to_le_bytes()).unwrap(), None);
    }
    tx.rollback_undo_scope().unwrap();
    assert_eq!(dump(&tx), before);
}

fn written(tx: &Tx) -> usize {
    tx.undo.borrow().written.as_ref().unwrap().values.len()
}

#[test]
fn pending_values_outlive_their_scope_and_hide_other_commits() {
    let store = TempStorage::new();
    let tx = store.start_transaction();
    tx.begin_undo_scope().unwrap();
    tx.put(b"kept", b"scoped").unwrap();
    tx.put_cf(cf_aux(&store.db), b"kept", b"aux").unwrap();
    tx.finish_undo_scope().unwrap();
    tx.delete(b"gone").unwrap();
    let mut batch = WriteBatchWithTransaction::default();
    batch.put(b"batched", b"unscoped");
    tx.rebuild_from_writebatch(&batch).unwrap();
    assert_eq!(written(&tx), 3);

    store.db.put(b"kept", b"foreign").unwrap();
    store.db.put(b"gone", b"foreign").unwrap();
    store.db.put(b"unwritten", b"foreign").unwrap();
    for _ in 0..2 {
        assert_eq!(tx.get(b"kept").unwrap().unwrap(), b"scoped");
        assert_eq!(tx.get(b"gone").unwrap(), None);
        assert_eq!(tx.get(b"batched").unwrap().unwrap(), b"unscoped");
        assert_eq!(tx.get(b"unwritten").unwrap().unwrap(), b"foreign");
        let cf = cf_aux(&store.db);
        assert_eq!(tx.get_cf(cf, b"kept").unwrap().unwrap(), b"aux");
        tx.begin_undo_scope().unwrap();
    }
}

#[test]
fn native_rewinds_and_unaccountable_batches_forget_pending_values() {
    let store = TempStorage::new();
    let tx = store.start_transaction();
    tx.begin_undo_scope().unwrap();
    tx.put(b"k", b"old").unwrap();
    tx.finish_undo_scope().unwrap();
    tx.set_savepoint();
    tx.put(b"k", b"new").unwrap();
    tx.rollback_to_savepoint().unwrap();
    assert_eq!(written(&tx), 0);
    assert_eq!(tx.get(b"k").unwrap().unwrap(), b"old");

    tx.put(b"k", b"noted").unwrap();
    let mut batch = WriteBatchWithTransaction::default();
    batch.put(b"k", b"last");
    batch.single_delete(b"other");
    tx.rebuild_from_writebatch(&batch).unwrap();
    assert_eq!(written(&tx), 0);
    assert_eq!(tx.get(b"k").unwrap().unwrap(), b"last");

    tx.rollback().unwrap();
    assert!(tx.undo.borrow().written.is_none());
    assert_eq!(tx.get(b"k").unwrap(), None);
}

#[test]
fn pending_values_stay_exact_when_not_retained() {
    let store = TempStorage::new();
    let tx = store.start_transaction();
    tx.begin_undo_scope().unwrap();
    let large = vec![5; MAX_SAMPLE_BYTES];
    tx.put(b"grows", b"small").unwrap();
    tx.put(b"grows", &large).unwrap();
    assert_eq!(written(&tx), 0);
    assert_eq!(tx.undo.borrow().written.as_ref().unwrap().bytes, 0);
    assert_eq!(tx.get(b"grows").unwrap().unwrap(), large);

    let value = vec![6; MAX_SAMPLE_BYTES - 8];
    let fitting = MAX_WRITTEN_BYTES / (WRITTEN_ENTRY_OVERHEAD + MAX_SAMPLE_BYTES);
    for i in 0..fitting as u64 {
        tx.put(i.to_be_bytes(), &value).unwrap();
    }
    // A full record still replaces a value it holds without starting over.
    tx.put(0u64.to_be_bytes(), &value).unwrap();
    assert_eq!(written(&tx), fitting);
    tx.put((fitting as u64).to_be_bytes(), &value).unwrap();
    assert_eq!(written(&tx), 1);
    for i in [0, fitting as u64] {
        assert_eq!(tx.get(i.to_be_bytes()).unwrap().unwrap(), value);
    }
    tx.rollback_undo_scope().unwrap();
    assert!(dump(&tx).is_empty());
}

#[test]
fn small_pending_values_are_charged_for_their_bookkeeping() {
    let mut written = Written::default();
    let most = MAX_WRITTEN_BYTES / WRITTEN_ENTRY_OVERHEAD;
    for i in 0..=most as u32 {
        written.set(i.to_be_bytes().to_vec(), None);
        assert!(written.values.len() * WRITTEN_ENTRY_OVERHEAD < MAX_WRITTEN_BYTES);
    }
    assert!(written.values.len() < most);
}

#[test]
fn failed_batch_capture_does_not_publish_unapplied_values() {
    let store = TempStorage::new();
    let tx = store.start_transaction();
    tx.put(b"first", b"before").unwrap();
    let before = dump(&tx);
    tx.begin_undo_scope().unwrap();
    tx.undo.borrow_mut().fail_on_key = Some(b"second".to_vec());
    let mut batch = WriteBatchWithTransaction::default();
    batch.put(b"first", b"after");
    batch.put(b"second", b"after");
    assert!(tx.rebuild_from_writebatch(&batch).is_err());
    assert_eq!(tx.get(b"first").unwrap().unwrap(), b"before");
    assert_eq!(dump(&tx), before);
    tx.undo.borrow_mut().fail_on_key = None;
    tx.rollback_undo_scope().unwrap();
    assert_eq!(dump(&tx), before);
}

fn every_family_batch(refused: bool) -> StorageBatch {
    let batch = StorageBatch::new();
    let (key, value) = (|k: &[u8]| k.to_vec(), |v: &[u8]| v.to_vec());
    batch.put(key(b"replaced"), value(b"new"), None, None);
    batch.put(key(b"large"), vec![9; MAX_SAMPLE_BYTES], None, None);
    batch.delete(key(b"deleted"), None);
    batch.delete(key(b"priced"), Some(KeyValueStorageCost::default()));
    batch.put_aux(key(b"replaced"), value(b"aux"), None);
    batch.delete_aux(key(b"deleted"), None);
    batch.put_root(key(b"replaced"), value(b"free root"), None);
    batch.delete_root(key(b"deleted"), None);
    batch.put_meta(
        key(b"replaced"),
        value(b"meta"),
        Some(KeyValueStorageCost::prepaid()),
    );
    batch.delete_meta(key(b"deleted"), None);
    if refused {
        // A new node whose key cost does not cover its key fails to price.
        let cost = KeyValueStorageCost {
            new_node: true,
            ..Default::default()
        };
        batch.put(key(b"zz"), value(b"refused"), None, Some(cost));
    }
    batch
}

#[test]
fn applying_records_matches_replaying_a_write_batch() {
    let store = TempStorage::new();
    let seed = store.start_transaction();
    for cf in families(&store.db) {
        for key in [b"replaced".as_slice(), b"deleted", b"priced"] {
            seed.put_cf(cf, key, b"committed").unwrap();
        }
    }
    seed.commit().unwrap();
    for (scoped, refused) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut outcomes = Vec::new();
        for direct in [false, true] {
            let tx = store.start_transaction();
            let before = dump(&tx);
            if scoped {
                tx.begin_undo_scope().unwrap();
            }
            let batch = every_family_batch(refused);
            let result = if direct {
                store.commit_multi_context_batch(batch, Some(&tx))
            } else {
                store
                    .build_write_batch(batch)
                    .flat_map_ok(|(batch, pending)| {
                        store.commit_db_write_batch(batch, pending, Some(&tx))
                    })
            };
            assert_eq!(result.value.is_err(), refused);
            let after = dump(&tx);
            assert_eq!(after == before, refused);
            outcomes.push((after, result.cost));
            if scoped {
                tx.rollback_undo_scope().unwrap();
                assert_eq!(dump(&tx), before);
            }
        }
        assert_eq!(
            outcomes[0], outcomes[1],
            "scoped {scoped}, refused {refused}"
        );
    }
}

#[test]
fn applied_records_survive_eviction_and_foreign_commits_until_undone() {
    let store = TempStorage::new();
    let tx = store.start_transaction();
    tx.put(b"kept", b"prefix").unwrap();
    let before = dump(&tx);
    tx.begin_undo_scope().unwrap();
    let batch = StorageBatch::new();
    batch.put(b"kept".to_vec(), b"applied".to_vec(), None, None);
    batch.delete(b"gone".to_vec(), None);
    batch.put(b"large".to_vec(), vec![1; MAX_SAMPLE_BYTES], None, None);
    store
        .commit_multi_context_batch(batch, Some(&tx))
        .unwrap()
        .unwrap();
    for key in [b"kept", b"gone"] {
        store.db.put(key, b"foreign").unwrap();
    }
    let check = || {
        assert_eq!(tx.get(b"kept").unwrap().unwrap(), b"applied");
        assert_eq!(tx.get(b"gone").unwrap(), None);
        assert_eq!(tx.get(b"large").unwrap().unwrap().len(), MAX_SAMPLE_BYTES);
    };
    check();
    let filler = StorageBatch::new();
    for i in 0..=(MAX_WRITTEN_BYTES / 1024) {
        filler.put(i.to_be_bytes().to_vec(), vec![2; 1024], None, None);
    }
    store
        .commit_multi_context_batch(filler, Some(&tx))
        .unwrap()
        .unwrap();
    assert!(!tx
        .undo
        .borrow()
        .written
        .as_ref()
        .unwrap()
        .values
        .contains_key(b"kept".as_slice()));
    check();
    for key in [b"kept", b"gone"] {
        store.db.delete(key).unwrap();
    }
    tx.rollback_undo_scope().unwrap();
    assert_eq!(dump(&tx), before);
}

#[test]
fn failed_capture_leaves_the_transaction_untouched() {
    let store = TempStorage::new();
    let tx = store.start_transaction();
    tx.put(b"first", b"before").unwrap();
    let before = dump(&tx);
    tx.begin_undo_scope().unwrap();
    let pending = tx.tx.get_writebatch().len();
    tx.undo.borrow_mut().fail_on_key = Some(b"second".to_vec());
    let batch = StorageBatch::new();
    batch.put(b"first".to_vec(), b"after".to_vec(), None, None);
    batch.put(b"second".to_vec(), b"after".to_vec(), None, None);
    let refused = store.commit_multi_context_batch(batch, Some(&tx));
    assert!(refused.unwrap().is_err());
    assert_eq!(tx.tx.get_writebatch().len(), pending);
    assert_eq!(dump(&tx), before);
    tx.finish_undo_scope().unwrap();
    tx.commit().unwrap();
    assert_eq!(dump(&store.start_transaction()), before);
}
