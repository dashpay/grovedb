//! Compare transactional roots, logical costs and non-Merk aux state across
//! both rewind implementations, then commit and reopen the database.
//!
//! The tests are written once and run on every engine type that is compiled
//! in: on the RocksDB engine, on the LigninDB engine, and on the engine that
//! is one of the two, holding each. An undo scope is opened and closed by
//! the methods of the transaction itself, which every one of those types
//! has under the same names. A savepoint is set and rolled back to through
//! `GroveDb`, which has both for every engine.

#![cfg(any(feature = "rocksdb_storage", feature = "lignin_storage"))]

use std::path::Path;

use grovedb::{batch::QualifiedGroveDbOp, Element, GroveDb, Transaction, TransactionArg};
use grovedb_version::version::GroveVersion;
use rand::{rngs::StdRng, RngExt, SeedableRng};
use tempfile::TempDir;

const TREE: &[u8] = b"items";
const KEY_COUNT: u8 = 8;

/// The two tests on the engine type `$engine`, whose database at a path
/// `$open` opens, making it where there is none.
macro_rules! on_engine {
    ($module:ident, $engine:ty, $open:expr) => {
        mod $module {
            use super::*;

            type Held = $engine;
            type Db = GroveDb<Held>;

            fn open(path: &Path) -> Db {
                let open: fn(&Path) -> Db = $open;
                open(path)
            }

            #[test]
            fn undo_restores_tree_and_aux_and_preserves_costs() {
                let version = GroveVersion::latest();
                let dir = TempDir::new().unwrap();
                let db = open(dir.path());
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
                        db.set_savepoint(&tx).unwrap();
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
                        db.rollback_to_savepoint(&tx).unwrap();
                    }
                    assert_eq!((root(), aux()), before);
                }
                db.commit_transaction(tx).unwrap().unwrap();
                drop(db);
                let reopened = open(dir.path());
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

            fn view(
                db: &Db,
                tx: TransactionArg<'_, '_, Held>,
            ) -> impl PartialEq + std::fmt::Debug + use<> {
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
                        let db = open(dir.path());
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
                                    control.set_savepoint(&native).unwrap();
                                }
                                undo.begin_undo_scope().unwrap();
                            }
                            2 | 3 if !scopes.is_empty() => {
                                if scopes.pop().unwrap() {
                                    control.rollback_to_savepoint(&native).unwrap();
                                    undo.rollback_undo_scope().unwrap();
                                } else {
                                    undo.finish_undo_scope().unwrap();
                                }
                            }
                            op => {
                                let key = [rng.random_range(0..KEY_COUNT)];
                                let value = vec![rng.random::<u8>(); rng.random_range(0..=16)];
                                let apply = |db: &Db, tx: &Transaction<'_, Held>| {
                                    let tx = Some(tx);
                                    let tree = [TREE];
                                    let exists = db
                                        .get_raw_optional(tree.as_slice().into(), &key, tx, version)
                                        .unwrap()
                                        .unwrap()
                                        .is_some();
                                    let result = match op {
                                        4 if exists => {
                                            db.delete(tree.as_ref(), &key, None, tx, version)
                                        }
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
                            control.rollback_to_savepoint(&native).unwrap();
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
                        let reopened = open(dir.path());
                        assert_eq!(view(&reopened, None), expected, "seed {seed}");
                    }
                }
            }
        }
    };
}

#[cfg(feature = "rocksdb_storage")]
on_engine!(rocksdb, grovedb::RocksDbEngine, |path| {
    GroveDb::open_with_engine(path).unwrap()
});

#[cfg(feature = "lignin_storage")]
on_engine!(lignindb, grovedb::LigninEngine, |path| {
    GroveDb::open_with_engine(path).unwrap()
});

#[cfg(all(feature = "rocksdb_storage", feature = "lignin_storage"))]
on_engine!(either_holding_rocksdb, grovedb::EitherEngine, |path| {
    let choice = grovedb::EngineChoice::RocksDb;
    GroveDb::from_engine(grovedb::EitherEngine::open_with(path, &choice).unwrap())
});

#[cfg(all(feature = "rocksdb_storage", feature = "lignin_storage"))]
on_engine!(either_holding_lignindb, grovedb::EitherEngine, |path| {
    let options = grovedb::engine::either::lignindb::Options::default();
    let choice = grovedb::EngineChoice::Lignin(options);
    GroveDb::from_engine(grovedb::EitherEngine::open_with(path, &choice).unwrap())
});
