//! Compare transactional roots, logical costs and non-Merk aux state across
//! both rewind implementations, then commit and reopen the database.

#![cfg(feature = "rocksdb_storage")]

use grovedb::{batch::QualifiedGroveDbOp, Element, RocksDbEngine};
use grovedb_version::version::GroveVersion;
use rand::{rngs::StdRng, RngExt, SeedableRng};
use tempfile::TempDir;

type GroveDb = grovedb::GroveDb<RocksDbEngine>;
type Transaction<'db> = grovedb::Transaction<'db, RocksDbEngine>;
type TransactionArg<'db, 'a> = grovedb::TransactionArg<'db, 'a, RocksDbEngine>;

#[test]
fn undo_restores_tree_and_aux_and_preserves_costs() {
    let version = GroveVersion::latest();
    let dir = TempDir::new().unwrap();
    let db = GroveDb::open_with_engine(dir.path()).unwrap();
    let tree = b"tree".as_slice();
    db.insert(
        &[] as &[&[u8]],
        tree,
        Element::empty_tree(),
        None,
        None,
        version,
    )
    .unwrap()
    .unwrap();
    let tx = db.start_transaction();
    let root = || db.root_hash(Some(&tx), version).unwrap().unwrap();
    let aux = || db.get_aux_by_key_prefix(b"", Some(&tx)).unwrap().unwrap();
    db.insert(
        [tree].as_ref(),
        b"old",
        Element::new_item(vec![7]),
        None,
        Some(&tx),
        version,
    )
    .unwrap()
    .unwrap();
    db.put_aux(b"old", b"value", None, Some(&tx))
        .unwrap()
        .unwrap();
    let before = (root(), aux());
    let mut reference = None;
    for journal in [false, true] {
        if journal {
            tx.begin_undo_scope().unwrap();
        } else {
            tx.set_savepoint();
        }
        let ops = (0u8..64)
            .map(|i| {
                QualifiedGroveDbOp::insert_or_replace_op(
                    vec![tree.to_vec()],
                    vec![i],
                    Element::new_item(vec![i; 100]),
                )
            })
            .collect();
        let writes = db.apply_batch(ops, None, Some(&tx), version);
        let mut costs = writes.cost;
        writes.value.unwrap();
        let deleted = db.delete([tree].as_ref(), b"old", None, Some(&tx), version);
        costs += deleted.cost;
        deleted.value.unwrap();
        db.delete_aux(b"old", None, Some(&tx)).unwrap().unwrap();
        db.put_aux(b"new", b"changed", None, Some(&tx))
            .unwrap()
            .unwrap();
        let changed = (root(), aux(), costs);
        assert_ne!(changed.0, before.0);
        assert_ne!(changed.1, before.1);
        if journal {
            assert_eq!(Some(changed), reference);
            tx.rollback_undo_scope().unwrap();
        } else {
            reference = Some(changed);
            tx.rollback_to_savepoint().unwrap();
        }
        assert_eq!((root(), aux()), before);
    }
    db.commit_transaction(tx).unwrap().unwrap();
    drop(db);
    let reopened = GroveDb::open_with_engine(dir.path()).unwrap();
    assert_eq!(
        reopened.root_hash(None, version).unwrap().unwrap(),
        before.0
    );
    assert_eq!(
        reopened.get_aux_by_key_prefix(b"", None).unwrap().unwrap(),
        before.1
    );
    assert_eq!(
        reopened
            .get([tree].as_ref(), b"old", None, version)
            .unwrap()
            .unwrap(),
        Element::new_item(vec![7])
    );
}

const TREE: &[u8] = b"items";
const KEY_COUNT: u8 = 8;

fn view(db: &GroveDb, tx: TransactionArg) -> impl PartialEq + std::fmt::Debug + use<> {
    let version = GroveVersion::latest();
    let keys = (0..KEY_COUNT)
        .map(|key| {
            db.get_raw_optional([TREE].as_slice().into(), &[key], tx, version)
                .map(Result::unwrap)
        })
        .collect::<Vec<_>>();
    (
        db.root_hash(tx, version).map(Result::unwrap),
        db.get_aux_by_key_prefix(b"", tx).map(Result::unwrap),
        keys,
    )
}

#[test]
fn seeded_nested_scopes_match_native_roots_reads_and_costs() {
    let version = GroveVersion::latest();
    for seed in [7, 23, 0xcafe, 0xdeadbeef] {
        let mut rng = StdRng::seed_from_u64(seed);
        let dirs = [TempDir::new().unwrap(), TempDir::new().unwrap()];
        let [control, journal] = dirs.each_ref().map(|dir| {
            let db = GroveDb::open_with_engine(dir.path()).unwrap();
            db.insert(
                &[] as &[&[u8]],
                TREE,
                Element::empty_tree(),
                None,
                None,
                version,
            )
            .unwrap()
            .unwrap();
            db
        });
        let native = control.start_transaction();
        let undo = journal.start_transaction();
        let mut scopes = Vec::new();
        for step in 0..160 {
            match rng.random_range(0..8) {
                0 | 1 if scopes.len() < 6 => {
                    // Only mark groups that will rewind. The native API
                    // cannot release a savepoint while keeping its writes.
                    let rollback = rng.random::<bool>();
                    scopes.push(rollback);
                    if rollback {
                        native.set_savepoint();
                    }
                    undo.begin_undo_scope().unwrap();
                }
                2 | 3 if !scopes.is_empty() => {
                    if scopes.pop().unwrap() {
                        native.rollback_to_savepoint().unwrap();
                        undo.rollback_undo_scope().unwrap();
                    } else {
                        undo.finish_undo_scope().unwrap();
                    }
                }
                op => {
                    let key = [rng.random_range(0..KEY_COUNT)];
                    let value = vec![rng.random::<u8>(); rng.random_range(0..=16)];
                    let apply = |db: &GroveDb, tx: &Transaction| {
                        let tx = Some(tx);
                        let exists = db
                            .get_raw_optional([TREE].as_slice().into(), &key, tx, version)
                            .unwrap()
                            .unwrap()
                            .is_some();
                        let result = match op {
                            4 if exists => db.delete([TREE].as_ref(), &key, None, tx, version),
                            5 => db.put_aux(key, &value, None, tx),
                            6 => db.delete_aux(key, None, tx),
                            _ => db.apply_batch(
                                vec![QualifiedGroveDbOp::insert_or_replace_op(
                                    vec![TREE.to_vec()],
                                    key.to_vec(),
                                    Element::new_item(value.clone()),
                                )],
                                None,
                                tx,
                                version,
                            ),
                        };
                        result.value.unwrap();
                        result.cost
                    };
                    assert_eq!(
                        apply(&control, &native),
                        apply(&journal, &undo),
                        "seed {seed}, step {step}"
                    );
                }
            }
            assert_eq!(
                view(&control, Some(&native)),
                view(&journal, Some(&undo)),
                "seed {seed}, step {step}"
            );
        }
        for rollback in scopes.into_iter().rev() {
            if rollback {
                native.rollback_to_savepoint().unwrap();
                undo.rollback_undo_scope().unwrap();
            } else {
                undo.finish_undo_scope().unwrap();
            }
        }
        let expected = view(&control, Some(&native));
        assert_eq!(view(&journal, Some(&undo)), expected);
        control.commit_transaction(native).unwrap().unwrap();
        journal.commit_transaction(undo).unwrap().unwrap();
        drop((control, journal));
        for dir in &dirs {
            let reopened = GroveDb::open_with_engine(dir.path()).unwrap();
            assert_eq!(view(&reopened, None), expected, "seed {seed}");
        }
    }
}
