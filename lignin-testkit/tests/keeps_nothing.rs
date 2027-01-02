//! The writer that keeps nothing (`lignindb::writer`), held to today's
//! engine on the reference workload: the same blocks are applied to two
//! databases with one load, one written by today's transaction and one
//! through the writer, which made pages of the load, and every
//! operation's answer and cost and the root hash after every block are
//! compared. A second run makes each
//! operation in a write scope of its transaction, which merges, and
//! some first in one that is rolled back.

use std::path::Path;

use grovedb::{
    engine::{lignin::LigninEngine, Engine},
    operations::delete::DeleteOptions,
    GroveDb, RocksDbEngine,
};
use grovedb_merk::store::{NodeCursor, NodeStore};
use grovedb_storage::FlatStore;
use grovedb_version::version::GroveVersion;
use lignin_testkit::workload::{apply, drive::Documents, Op, Stream};
use lignindb::Options;

type Grove = GroveDb<LigninEngine>;

const SEED: u64 = 1;

fn next_block(stream: &mut Stream) -> Vec<Op> {
    let mut block = Vec::new();
    for op in stream.by_ref() {
        if matches!(op, Op::Commit) {
            break;
        }
        block.push(op);
    }
    assert!(!block.is_empty(), "the stream has ended");
    block
}

/// At how many bytes of groups the writer of these tests hands its
/// commits over, where a test sets no other size.
const HAND_OVER_AT: usize = 4096;

/// The engine on the writer that keeps nothing, as these tests open
/// it: its commits are handed over at [`HAND_OVER_AT`] bytes of groups.
fn open_keeping_nothing<P: AsRef<Path>>(
    path: P,
    options: &Options,
) -> Result<LigninEngine, grovedb_storage::Error> {
    let engine = LigninEngine::open_keeping_nothing(path, options)?;
    engine.unkept_hand_over_at(HAND_OVER_AT);
    Ok(engine)
}

/// A database on the writer that keeps nothing, in the new directory
/// `at`, with what `load` writes through it made pages of its store:
/// what follows reads the load from the pages.
fn unkept_with(at: &Path, load: impl FnOnce(&Grove)) -> Grove {
    let unkept = open_keeping_nothing(at, &Options::default());
    let unkept: Grove = GroveDb::from_engine(unkept.expect("a new database on the writer"));
    load(&unkept);
    if let Some(handed) = unkept.engine().unkept_hand_over() {
        handed.expect("the load is made pages");
    }
    unkept
}

fn setting(name: &str, default: u64) -> u64 {
    let asked = std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok());
    asked.unwrap_or(default)
}

#[test]
fn blocks_of_the_reference_workload_hash_and_cost_as_on_todays_transaction() {
    blocks_hash_and_cost_as_on_todays_transaction(false);
}

#[test]
fn operations_in_write_scopes_hash_and_cost_as_on_todays_transaction() {
    blocks_hash_and_cost_as_on_todays_transaction(true);
}

/// Applies the blocks to both databases and compares. With `scoped` each
/// operation is made in a write scope that merges, and every third
/// first in one that is rolled back.
fn blocks_hash_and_cost_as_on_todays_transaction(scoped: bool) {
    let version = GroveVersion::latest();
    let loaded_blocks = setting("KEEPS_NOTHING_LOADED_BLOCKS", 10);
    let blocks = setting("KEEPS_NOTHING_BLOCKS", 10);
    let documents = Documents {
        documents: 100_000_000,
        owners: 3,
        ..Documents::reference()
    };
    let scratch = tempfile::tempdir().expect("a directory");
    let (kept, unkept) = (scratch.path().join("kept"), scratch.path().join("unkept"));
    let mut stream = documents.stream(SEED);
    // The block that sets the contract up, and the load.
    let load = |db: &Grove, stream: &mut Stream| {
        for _ in 0..=loaded_blocks {
            let transaction = db.start_transaction();
            for op in next_block(stream) {
                let applied = apply(db, &op, Some(&transaction), version);
                applied.value.expect("an operation of the load");
            }
            (db.commit_transaction(transaction).value).expect("the commit of a loaded block");
        }
    };
    let unkept = unkept_with(&unkept, |db| load(db, &mut documents.stream(SEED)));
    {
        let engine = LigninEngine::open_with(&kept, &Options::default()).expect("a new database");
        load(&GroveDb::from_engine(engine), &mut stream);
    }
    let kept = LigninEngine::open_with(&kept, &Options::default()).expect("the loaded database");
    let kept: Grove = GroveDb::from_engine(kept);
    for block in 0..blocks {
        let ops = next_block(&mut stream);
        let (here, there) = (kept.start_transaction(), unkept.start_transaction());
        for (at, op) in ops.iter().enumerate() {
            let merges: &[Option<bool>] = match (scoped, at % 3) {
                (false, _) => &[None],
                (true, 0) => &[Some(false), Some(true)],
                (true, _) => &[Some(true)],
            };
            for merge in merges {
                let place = format!("block {block}, operation {at}, in a scope {merge:?}: {op:?}");
                let (wanted, got) = match merge {
                    None => {
                        let wanted = apply(&kept, op, Some(&here), version);
                        (wanted, apply(&unkept, op, Some(&there), version))
                    }
                    Some(merge) => {
                        let in_kept = kept.engine().open_write_scope(&here);
                        let in_kept = in_kept.expect("a write scope");
                        let in_unkept = unkept.engine().open_write_scope(&there);
                        let in_unkept = in_unkept.expect("a write scope");
                        let through = LigninEngine::scope_transaction(&in_kept);
                        let wanted = apply(&kept, op, Some(through), version);
                        let through = LigninEngine::scope_transaction(&in_unkept);
                        let got = apply(&unkept, op, Some(through), version);
                        for (db, scope) in [(&kept, in_kept), (&unkept, in_unkept)] {
                            let ended = match merge {
                                true => db.engine().merge_write_scope(scope),
                                false => db.engine().rollback_write_scope(scope),
                            };
                            ended.expect("the scope ends");
                        }
                        (wanted, got)
                    }
                };
                assert_eq!(
                    format!("{:?}", got.value),
                    format!("{:?}", wanted.value),
                    "the answer of {place}"
                );
                assert_eq!(got.cost, wanted.cost, "the cost of {place}");
            }
        }
        let wanted = kept
            .root_hash(Some(&here), version)
            .value
            .expect("a root hash");
        let got = unkept
            .root_hash(Some(&there), version)
            .value
            .expect("a root hash");
        assert_eq!(
            got, wanted,
            "the root hash in the transaction of block {block}"
        );
        (kept.commit_transaction(here).value).expect("the commit of today's transaction");
        (unkept.commit_transaction(there).value).expect("the commit of the writer");
        let wanted = kept.root_hash(None, version).value.expect("a root hash");
        let got = unkept.root_hash(None, version).value.expect("a root hash");
        assert_eq!(got, wanted, "the root hash after block {block}");
    }
    let counts = unkept
        .engine()
        .unkept_counts()
        .expect("the writer's counts");
    println!("the writer counted {counts:?}");
}

/// A tree is inserted with nothing in it, later operations put items
/// into it, an item is put over the tree, with which its subtree
/// leaves, and the tree is made again: in one transaction, and with a
/// commit after each operation. The writer that keeps nothing answers,
/// charges and hashes as today's transaction does. The tree is not
/// deleted: the delete of a tree asks for a cursor over the nodes of
/// its Merk, which this writer does not take.
#[test]
fn a_tree_that_a_later_operation_writes_into_is_dropped_as_on_todays_transaction() {
    use grovedb::{operations::insert::InsertOptions, BackwardsReferences, Element};
    use lignin_testkit::workload::{apply::INSERT_OPTIONS, Write};

    let version = GroveVersion::latest();
    let insert = |path: Vec<Vec<u8>>, key: &[u8], element| {
        Op::Write(Write::Insert {
            path,
            key: key.to_vec(),
            element,
        })
    };
    let ops = [
        insert(Vec::new(), b"kept", Element::new_item(b"beside".to_vec())),
        insert(Vec::new(), b"tree", Element::empty_tree()),
        insert(
            vec![b"tree".to_vec()],
            b"k",
            Element::new_item(b"v".to_vec()),
        ),
        insert(
            vec![b"tree".to_vec()],
            b"l",
            Element::new_item(b"w".to_vec()),
        ),
        // Put over the tree below, with the options that allow it.
        insert(Vec::new(), b"tree", Element::new_item(b"over".to_vec())),
        Op::Write(Write::Delete {
            path: Vec::new(),
            key: b"tree".to_vec(),
        }),
        insert(Vec::new(), b"tree", Element::empty_tree()),
        insert(
            vec![b"tree".to_vec()],
            b"k",
            Element::new_item(b"x".to_vec()),
        ),
    ];
    // The operation that is made with the options of its own.
    const OVER: usize = 4;
    for commit_each in [false, true] {
        let scratch = tempfile::tempdir().expect("a directory");
        let (kept, unkept) = (scratch.path().join("kept"), scratch.path().join("unkept"));
        let kept = LigninEngine::open_with(&kept, &Options::default()).expect("a new database");
        let kept: Grove = GroveDb::from_engine(kept);
        let unkept = unkept_with(&unkept, |_| {});
        let (mut here, mut there) = (kept.start_transaction(), unkept.start_transaction());
        for (at, op) in ops.iter().enumerate() {
            let place = format!("commit each {commit_each}, operation {at}: {op:?}");
            let over = |db: &Grove, through| {
                let options = InsertOptions {
                    validate_insertion_does_not_override_tree: false,
                    backwards_references: BackwardsReferences::DontCheck,
                    ..INSERT_OPTIONS
                };
                let none: &[Vec<u8>] = &[];
                let item = Element::new_item(b"over".to_vec());
                db.insert(none, b"tree", item, Some(options), Some(through), version)
                    .map_ok(|()| lignin_testkit::workload::Outcome::Written)
            };
            let (wanted, got) = match at {
                OVER => (over(&kept, &here), over(&unkept, &there)),
                _ => (
                    apply(&kept, op, Some(&here), version),
                    apply(&unkept, op, Some(&there), version),
                ),
            };
            assert_eq!(
                format!("{:?}", got.value),
                format!("{:?}", wanted.value),
                "the answer of {place}"
            );
            assert!(wanted.value.is_ok(), "{place}: {:?}", wanted.value);
            assert_eq!(got.cost, wanted.cost, "the cost of {place}");
            let wanted = kept.root_hash(Some(&here), version).value;
            let got = unkept.root_hash(Some(&there), version).value;
            assert_eq!(got.expect("a hash"), wanted.expect("a hash"), "{place}");
            if commit_each {
                (kept.commit_transaction(here).value).expect("the commit of today's transaction");
                (unkept.commit_transaction(there).value).expect("the commit of the writer");
                (here, there) = (kept.start_transaction(), unkept.start_transaction());
            }
        }
        (kept.commit_transaction(here).value).expect("the commit of today's transaction");
        (unkept.commit_transaction(there).value).expect("the commit of the writer");
        let wanted = kept.root_hash(None, version).value.expect("a root hash");
        let got = unkept.root_hash(None, version).value.expect("a root hash");
        assert_eq!(
            got, wanted,
            "the root hash at the end, commit each {commit_each}"
        );
    }
}

/// A batch makes a tree and puts an item into it, and a tree with
/// nothing in it is made beside it. Each tree is then written into by
/// two transactions, where the second began before the first
/// committed: once with its write after that commit, so that it finds
/// the tree as the commit left it, and once with its write before it,
/// so that the two wrote the tree's element both. The writer that
/// keeps nothing answers, charges and hashes as today's transaction
/// does, and the commit of the second ends as today's does.
#[test]
fn a_tree_that_two_transactions_enter_one_after_the_other_is_as_on_todays_transaction() {
    use grovedb::Element;
    use lignin_testkit::workload::{op::BatchOp, Write};

    let version = GroveVersion::latest();
    let item = |value: &[u8]| Element::new_item(value.to_vec());
    let insert = |path: &[&[u8]], key: &[u8], element| {
        Op::Write(Write::Insert {
            path: path.iter().map(|part| part.to_vec()).collect(),
            key: key.to_vec(),
            element,
        })
    };
    let made = Op::Batch(vec![
        BatchOp::InsertOnly {
            path: Vec::new(),
            key: b"made".to_vec(),
            element: Element::empty_tree(),
        },
        BatchOp::InsertOnly {
            path: vec![b"made".to_vec()],
            key: b"k".to_vec(),
            element: item(b"v"),
        },
    ]);
    let scratch = tempfile::tempdir().expect("a directory");
    let (kept, unkept) = (scratch.path().join("kept"), scratch.path().join("unkept"));
    let kept = LigninEngine::open_with(&kept, &Options::default()).expect("a new database");
    let kept: Grove = GroveDb::from_engine(kept);
    let unkept = unkept_with(&unkept, |_| {});
    // One operation on both, through a transaction of each.
    macro_rules! same {
        ($op:expr, $here:expr, $there:expr, $place:expr $(,)?) => {{
            let (op, place): (&Op, &str) = ($op, $place);
            let (wanted, got) = (
                apply(&kept, op, Some($here), version),
                apply(&unkept, op, Some($there), version),
            );
            assert_eq!(
                format!("{:?}", got.value),
                format!("{:?}", wanted.value),
                "the answer of {place}: {op:?}"
            );
            assert!(wanted.value.is_ok(), "{place}: {:?}", wanted.value);
            assert_eq!(got.cost, wanted.cost, "the cost of {place}: {op:?}");
            let wanted = kept.root_hash(Some($here), version).value;
            let got = unkept.root_hash(Some($there), version).value;
            assert_eq!(got.expect("a hash"), wanted.expect("a hash"), "{place}");
        }};
    }
    let committed = |place: &str| {
        let wanted = kept.root_hash(None, version).value.expect("a root hash");
        let got = unkept.root_hash(None, version).value.expect("a root hash");
        assert_eq!(got, wanted, "the committed root hash, {place}");
    };
    let (here, there) = (kept.start_transaction(), unkept.start_transaction());
    same!(
        &insert(&[], b"kept", item(b"beside")),
        &here,
        &there,
        "the item",
    );
    same!(&made, &here, &there, "the batch");
    let bare = insert(&[], b"bare", Element::empty_tree());
    same!(&bare, &here, &there, "the tree with nothing in it");
    (kept.commit_transaction(here).value).expect("the commit of today's transaction");
    (unkept.commit_transaction(there).value).expect("the commit of the writer");
    committed("the trees are made");

    for tree in [&b"made"[..], b"bare"] {
        for overlap in [false, true] {
            let place = format!("the tree {tree:?}, overlap {overlap}");
            let (key_a, key_b): (&[u8], &[u8]) = match overlap {
                false => (b"a", b"b"),
                true => (b"c", b"d"),
            };
            let first = (kept.start_transaction(), unkept.start_transaction());
            let second = (kept.start_transaction(), unkept.start_transaction());
            let by_first = insert(&[tree], key_a, item(b"1"));
            let by_second = insert(&[tree], key_b, item(b"2"));
            same!(&by_first, &first.0, &first.1, &place);
            if overlap {
                same!(&by_second, &second.0, &second.1, &place);
            }
            (kept.commit_transaction(first.0).value).expect("the commit of today's first");
            (unkept.commit_transaction(first.1).value).expect("the commit of the writer's first");
            committed(&place);
            if !overlap {
                same!(&by_second, &second.0, &second.1, &place);
            }
            let wanted = kept.commit_transaction(second.0).value;
            let got = unkept.commit_transaction(second.1).value;
            assert_eq!(got.is_ok(), wanted.is_ok(), "{place}: {got:?}, {wanted:?}");
            assert_eq!(wanted.is_ok(), !overlap, "{place}: {wanted:?}");
            committed(&place);
        }
    }
}

/// A wipe is refused by name. The writer reads the pages as its base and
/// writes none of them: a wipe of the pages under it would leave
/// everything that its layer holds, and a read after it would answer
/// what was wiped. What was written is read after the refusal.
#[test]
fn a_wipe_is_refused_by_name_and_what_was_written_is_read_after_it() {
    let version = GroveVersion::latest();
    let scratch = tempfile::tempdir().expect("a directory");
    let unkept = open_keeping_nothing(scratch.path(), &Options::default());
    let unkept: Grove = GroveDb::from_engine(unkept.expect("a new database"));
    let nowhere: &[&[u8]] = &[];
    let item = grovedb::Element::new_item(b"v".to_vec());
    (unkept.insert(nowhere, b"k", item.clone(), None, None, version))
        .unwrap()
        .expect("an item");
    let refused = unkept.wipe().expect_err("a wipe is not taken");
    assert!(
        refused.to_string().contains("does not take a wipe"),
        "{refused}"
    );
    let read = unkept.get(nowhere, b"k", None, version).unwrap();
    assert_eq!(read.expect("the item is read after the refusal"), item);
}

/// A checkpoint is refused by name. It is made of the pages, and the
/// writer writes none of them: a checkpoint under it would hold nothing
/// of what the writer took. A flush answers and syncs nothing. What was
/// written is read after both.
#[test]
fn a_checkpoint_is_refused_by_name_and_a_flush_answers() {
    let version = GroveVersion::latest();
    let scratch = tempfile::tempdir().expect("a directory");
    let beside = tempfile::tempdir().expect("a directory");
    let unkept = open_keeping_nothing(scratch.path(), &Options::default());
    let unkept: Grove = GroveDb::from_engine(unkept.expect("a new database"));
    let nowhere: &[&[u8]] = &[];
    let item = grovedb::Element::new_item(b"v".to_vec());
    (unkept.insert(nowhere, b"k", item.clone(), None, None, version))
        .unwrap()
        .expect("an item");
    let target = beside.path().join("checkpoint");
    let refused = unkept.create_checkpoint(&target);
    let refused = refused.expect_err("a checkpoint is not taken");
    assert!(
        refused.to_string().contains("does not take a checkpoint"),
        "{refused}"
    );
    assert!(!target.exists(), "nothing is made at the target");
    unkept.flush().expect("a flush answers");
    let read = unkept.get(nowhere, b"k", None, version).unwrap();
    assert_eq!(read.expect("the item is read after both"), item);
}

/// What the node cursor of the subtree at `path` shows from its first
/// record to its last: each key with its bytes.
fn walked(db: &Grove, path: &[&[u8]]) -> Vec<(Vec<u8>, Vec<u8>)> {
    let engine = db.engine();
    let transaction = engine.start_read_transaction();
    let handle = engine.subtree(path.into(), None, &transaction).unwrap();
    let mut cursor = NodeStore::cursor(&handle);
    cursor.seek_to_first().unwrap();
    let mut shown = Vec::new();
    while cursor.valid().unwrap() {
        let key = cursor.key().unwrap().expect("a key").to_vec();
        let Some(value) = cursor.value().unwrap().map(<[u8]>::to_vec) else {
            break;
        };
        shown.push((key, value));
        cursor.next().unwrap();
    }
    shown
}

/// What the cursor of the flat records of the subtree at `path` shows
/// from its first record to its last: each key with its bytes.
fn flat_walked(db: &Grove, path: &[&[u8]]) -> Vec<(Vec<u8>, Vec<u8>)> {
    let engine = db.engine();
    let transaction = engine.start_read_transaction();
    let handle = engine.subtree(path.into(), None, &transaction).unwrap();
    let mut cursor = FlatStore::cursor(&handle);
    cursor.seek_to_first().unwrap();
    let mut shown = Vec::new();
    while cursor.valid().unwrap() {
        let key = cursor.key().unwrap().expect("a key").to_vec();
        let Some(value) = cursor.value().unwrap().map(<[u8]>::to_vec) else {
            break;
        };
        shown.push((key, value));
        cursor.next().unwrap();
    }
    shown
}

/// A keyed child under a tree that keeps flat records has its node in
/// the keyspace of the tree's records, on the grove versions that take
/// such a child. The cursor of the nodes shows the node and the records
/// on the writer as on today's engine, after the child is made and
/// after each value that is appended beside it, and the delete of the
/// tree with what it holds is answered and charged the same.
///
/// The writer keeps one record under a key of that keyspace, as RocksDB
/// does: its cursor of the records shows what its cursor of the nodes
/// shows, the node of the child among the records with the bytes of
/// Merk's record. Today's engine keeps the node in a Merk, and its
/// cursor of the records passes it (`engine.md`, "a Merk under the
/// prefix of a tree that keeps its data flat").
#[test]
fn a_keyed_child_beside_flat_records_is_walked_on_one_line_and_deleted_as_on_todays_engine() {
    use grovedb::batch::QualifiedGroveDbOp;

    let version = &grovedb_version::version::GROVE_VERSIONS[0];
    let nowhere: &[&[u8]] = &[];
    let in_tree: &[&[u8]] = &[b"bulk"];
    let scratch = tempfile::tempdir().expect("a directory");
    let (kept, unkept) = (scratch.path().join("kept"), scratch.path().join("unkept"));
    let kept = LigninEngine::open_with(&kept, &Options::default()).expect("a new database");
    let kept: Grove = GroveDb::from_engine(kept);
    let unkept = unkept_with(&unkept, |_| {});
    let alike = |stage: &str| {
        let (wanted, got) = (walked(&kept, in_tree), walked(&unkept, in_tree));
        assert_eq!(got, wanted, "the cursor of the nodes, {stage}");
        let records = flat_walked(&unkept, in_tree);
        assert_eq!(records, got, "the cursor of the records, {stage}");
        let beside_the_child = |(key, _): &&(Vec<u8>, Vec<u8>)| key.as_slice() != b"child";
        let beside: Vec<_> = records.iter().filter(beside_the_child).cloned().collect();
        assert_eq!(
            beside.len() + 1,
            records.len(),
            "the child is shown, {stage}"
        );
        let of_today = flat_walked(&kept, in_tree);
        assert_eq!(of_today, beside, "the records beside the child, {stage}");
        beside.len()
    };
    for db in [&kept, &unkept] {
        let tree = grovedb::Element::empty_bulk_append_tree(1).expect("a chunk power");
        let child = grovedb::Element::new_item(b"a keyed child".to_vec());
        let at_tree = vec![b"bulk".to_vec()];
        let ops = vec![
            QualifiedGroveDbOp::insert_or_replace_op(vec![], b"bulk".to_vec(), tree),
            QualifiedGroveDbOp::insert_or_replace_op(at_tree, b"child".to_vec(), child),
        ];
        (db.apply_batch(ops, None, None, version))
            .unwrap()
            .expect("the tree and its keyed child");
    }
    let before = alike("a keyed child");
    for value in [1, 2, 3] {
        for db in [&kept, &unkept] {
            (db.bulk_append(nowhere, b"bulk", vec![value; 24], None, version))
                .unwrap()
                .expect("an append");
        }
        alike("a value appended beside the child");
    }
    assert!(alike("three values") > before, "the appends wrote records");
    let with_what_it_holds = || {
        Some(DeleteOptions {
            allow_deleting_non_empty_trees: true,
            deleting_non_empty_trees_returns_error: false,
            ..Default::default()
        })
    };
    let wanted = kept.delete(nowhere, b"bulk", with_what_it_holds(), None, version);
    let got = unkept.delete(nowhere, b"bulk", with_what_it_holds(), None, version);
    assert_eq!(format!("{:?}", got.value), format!("{:?}", wanted.value));
    wanted
        .value
        .expect("the tree is deleted with what it holds");
    assert_eq!(got.cost, wanted.cost, "the cost of the delete");
}

/// Under a tree that keeps flat records, a read by key through Merk's
/// store and the cursor of the subtree show the flat records, as an
/// engine with one record for a key does: a raw read asks for a key so,
/// a walk takes the records for elements, and a chunk is served from
/// them. The writer shows each as its layer has it, which is as today's
/// engine shows it: a record of the pages, one that was written over
/// the pages, and none of the pages' once the tree is deleted with its
/// records and made again under its key.
#[test]
fn the_flat_records_of_a_tree_are_read_by_key_and_by_cursor_as_on_todays_engine() {
    let version = GroveVersion::latest();
    let nowhere: &[&[u8]] = &[];
    let in_tree: &[&[u8]] = &[b"bulk"];
    let append = |db: &Grove, value: u8| {
        (db.bulk_append(nowhere, b"bulk", vec![value; 24], None, version))
            .unwrap()
            .expect("an append");
    };
    let scratch = tempfile::tempdir().expect("a directory");
    let (kept, unkept) = (scratch.path().join("kept"), scratch.path().join("unkept"));
    let load = |db: &Grove| {
        // Two values fill the buffer of the tree, which is then made a
        // chunk and emptied.
        let tree = grovedb::Element::empty_bulk_append_tree(1).expect("a chunk power");
        (db.insert(nowhere, b"bulk", tree, None, None, version))
            .unwrap()
            .expect("a tree");
        append(db, 1);
    };
    let kept = LigninEngine::open_with(&kept, &Options::default()).expect("a new database");
    let kept: Grove = GroveDb::from_engine(kept);
    load(&kept);
    let unkept = unkept_with(&unkept, load);
    // The keys that the cursor of today's engine has shown so far: each
    // is read by key at every stage, also once its record is gone.
    let mut seen: Vec<Vec<u8>> = Vec::new();
    let mut alike = |stage: &str| {
        let (wanted, got) = (walked(&kept, in_tree), walked(&unkept, in_tree));
        assert_eq!(got, wanted, "the cursor, {stage}");
        let shown: Vec<Vec<u8>> = wanted.into_iter().map(|(key, _)| key).collect();
        for key in &shown {
            if !seen.contains(key) {
                seen.push(key.clone());
            }
        }
        for key in &seen {
            let wanted = kept.has_raw(in_tree, key, None, version);
            let got = unkept.has_raw(in_tree, key, None, version);
            assert_eq!(
                format!("{:?}", got.value),
                format!("{:?}", wanted.value),
                "{stage}: the key {key:02x?}"
            );
            assert_eq!(wanted.value.as_ref().ok(), Some(&shown.contains(key)));
            assert_eq!(
                got.cost, wanted.cost,
                "the cost, {stage}: the key {key:02x?}"
            );
        }
        shown
    };
    let of_pages = alike("the records of the pages");
    assert!(!of_pages.is_empty(), "the tree has records in the pages");
    append(&kept, 2);
    append(&unkept, 2);
    let over_them = alike("a chunk made over the pages");
    assert!(
        over_them.iter().any(|key| !of_pages.contains(key)),
        "a record is written over the pages"
    );
    append(&kept, 3);
    append(&unkept, 3);
    alike("a value in the buffer again");
    // The tree is deleted with its records and made again under its key:
    // the pages hold the records of the first tree, and none is shown.
    let with_what_it_holds = || {
        Some(DeleteOptions {
            allow_deleting_non_empty_trees: true,
            deleting_non_empty_trees_returns_error: false,
            ..Default::default()
        })
    };
    for db in [&kept, &unkept] {
        (db.delete(nowhere, b"bulk", with_what_it_holds(), None, version))
            .unwrap()
            .expect("the delete of the tree with its records");
        let tree = grovedb::Element::empty_bulk_append_tree(1).expect("a chunk power");
        (db.insert(nowhere, b"bulk", tree, None, None, version))
            .unwrap()
            .expect("the tree again");
    }
    let made_again = alike("the tree made again");
    assert!(
        of_pages.iter().any(|key| !made_again.contains(key)),
        "a record of the pages is removed"
    );
    append(&kept, 4);
    append(&unkept, 4);
    alike("a value in the tree that was made again");
}

/// A transaction of an engine, where one is given.
type In<'db, 'a, E = LigninEngine> = grovedb::TransactionArg<'db, 'a, E>;

/// What a cursor shows every way: each key with its bytes from the
/// first on, the keys from the last back, and for each key of a list
/// the key that a seek comes to with the one after it, then the key
/// that a seek back comes to with the one before it.
type EveryWay = (
    Vec<(Vec<u8>, Vec<u8>)>,
    Vec<Vec<u8>>,
    Vec<[Option<Vec<u8>>; 4]>,
);

macro_rules! every_way {
    ($cursor:expr, $sought:expr) => {{
        let mut cursor = $cursor;
        let mut forward = Vec::new();
        cursor.seek_to_first().unwrap();
        while cursor.valid().unwrap() {
            let key = cursor.key().unwrap().expect("a key").to_vec();
            let Some(value) = cursor.value().unwrap().map(<[u8]>::to_vec) else {
                break;
            };
            forward.push((key, value));
            cursor.next().unwrap();
        }
        let mut back = Vec::new();
        cursor.seek_to_last().unwrap();
        while cursor.valid().unwrap() {
            back.push(cursor.key().unwrap().expect("a key").to_vec());
            cursor.prev().unwrap();
        }
        let mut seeks = Vec::new();
        for sought in $sought {
            let mut at = [None, None, None, None];
            cursor.seek(sought).unwrap();
            if cursor.valid().unwrap() {
                at[0] = cursor.key().unwrap().map(<[u8]>::to_vec);
                cursor.next().unwrap();
                if cursor.valid().unwrap() {
                    at[1] = cursor.key().unwrap().map(<[u8]>::to_vec);
                }
            }
            cursor.seek_for_prev(sought).unwrap();
            if cursor.valid().unwrap() {
                at[2] = cursor.key().unwrap().map(<[u8]>::to_vec);
                cursor.prev().unwrap();
                if cursor.valid().unwrap() {
                    at[3] = cursor.key().unwrap().map(<[u8]>::to_vec);
                }
            }
            seeks.push(at);
        }
        let shown: EveryWay = (forward, back, seeks);
        shown
    }};
}

/// The node cursor and the cursor of the flat records of the subtree at
/// `path` as `transaction` reads them, each every way.
fn cursors_in<E: Engine>(
    engine: &E,
    transaction: &E::Transaction<'_>,
    path: &[&[u8]],
    sought: &[Vec<u8>],
) -> [EveryWay; 2] {
    let handle = engine.subtree(path.into(), None, transaction).unwrap();
    let nodes = every_way!(NodeStore::cursor(&handle), sought);
    let records = every_way!(FlatStore::cursor(&handle), sought);
    [nodes, records]
}

/// [`cursors_in`] the transaction that is given, or one that reads the
/// committed state of the moment.
fn cursors_every_way<E: Engine>(
    db: &GroveDb<E>,
    transaction: In<'_, '_, E>,
    path: &[&[u8]],
    sought: &[Vec<u8>],
) -> [EveryWay; 2] {
    let engine = db.engine();
    match transaction {
        Some(transaction) => cursors_in(engine, transaction, path, sought),
        None => cursors_in(engine, &engine.start_read_transaction(), path, sought),
    }
}

/// Keys to seek: each of `keys`, the key before it and the key after
/// it, the empty key and one behind every key.
fn sought_around(keys: impl Iterator<Item = Vec<u8>>) -> Vec<Vec<u8>> {
    let mut sought = vec![Vec::new(), vec![0xff; 40]];
    for key in keys {
        let mut before = key.clone();
        match before.last_mut() {
            Some(last) if *last > 0 => *last -= 1,
            _ => drop(before.pop()),
        }
        let mut after = key.clone();
        after.push(0);
        sought.extend([before, key, after]);
    }
    sought.sort();
    sought.dedup();
    sought
}

/// Holds what a cursor showed every way to its own order: its keys
/// ascend, the keys from the last back are those from the first on
/// reversed, a seek comes to the first key that is not before the
/// sought one and a seek back to the last that is not behind it, and
/// the step after each comes to the neighbour.
fn in_its_own_order(shown: &EveryWay, sought: &[Vec<u8>], named: &str) {
    let keys: Vec<&Vec<u8>> = shown.0.iter().map(|(key, _)| key).collect();
    assert!(
        keys.windows(2).all(|pair| pair[0] < pair[1]),
        "{named}: the keys ascend"
    );
    let reversed: Vec<Vec<u8>> = keys.iter().rev().map(|key| (*key).clone()).collect();
    assert_eq!(shown.1, reversed, "{named}: from the last back");
    assert_eq!(shown.2.len(), sought.len(), "{named}: a seek for each key");
    for (sought, at) in sought.iter().zip(&shown.2) {
        let ahead = keys.partition_point(|key| *key < sought);
        let behind = keys.partition_point(|key| *key <= sought);
        let at_place = |place: Option<usize>| {
            let key = place.and_then(|place| keys.get(place));
            key.map(|key| (*key).clone())
        };
        let wanted = [
            at_place(Some(ahead)),
            at_place(Some(ahead + 1)),
            at_place(behind.checked_sub(1)),
            at_place(behind.checked_sub(2)),
        ];
        assert_eq!(
            at, &wanted,
            "{named}: a seek to {sought:02x?} with the step after it, and a seek back to it with \
             the step before it"
        );
    }
}

/// Holds both cursors of the subtree at `path` on the writer to
/// RocksDB's. RocksDB has one keyspace and one cursor for the nodes and
/// the flat records of a subtree, and the writer keeps one record
/// under a key of that keyspace too: its node cursor and its cursor of
/// the records each show every key of it with its bytes, a node as the
/// record that Merk makes of it. Each of the writer's cursors is held
/// to its own order every way, with seeks at and beside every key that
/// RocksDB shows. Gives the keys of the writer's node cursor and of its
/// cursor of the records.
fn as_on_rocksdb(
    (rocks, rocks_in): (&Rocks, In<'_, '_, RocksDbEngine>),
    (unkept, unkept_in): (&Grove, In<'_, '_>),
    path: &[&[u8]],
    stage: &str,
) -> [Vec<Vec<u8>>; 2] {
    let [wanted, raw] = cursors_every_way(rocks, rocks_in, path, &[]);
    assert_eq!(raw.0, wanted.0, "RocksDB's two cursors are one, {stage}");
    let sought = sought_around(wanted.0.iter().map(|(key, _)| key.clone()));
    let [nodes, records] = cursors_every_way(unkept, unkept_in, path, &sought);
    assert_eq!(nodes.0, wanted.0, "the cursor of the nodes, {stage}");
    assert_eq!(records.0, wanted.0, "the cursor of the records, {stage}");
    in_its_own_order(
        &nodes,
        &sought,
        &format!("the cursor of the nodes, {stage}"),
    );
    in_its_own_order(
        &records,
        &sought,
        &format!("the cursor of the records, {stage}"),
    );
    let keys =
        |shown: &EveryWay| -> Vec<Vec<u8>> { shown.0.iter().map(|(key, _)| key.clone()).collect() };
    [keys(&nodes), keys(&records)]
}

type Rocks = GroveDb<RocksDbEngine>;

/// The kinds of tree that keep flat records.
#[derive(Debug, Clone, Copy)]
enum FlatKind {
    Mmr,
    Bulk,
    Dense,
}

impl FlatKind {
    const ALL: [Self; 3] = [Self::Mmr, Self::Bulk, Self::Dense];

    fn key(self) -> &'static [u8] {
        match self {
            Self::Mmr => b"mmr",
            Self::Bulk => b"bulk",
            Self::Dense => b"dense",
        }
    }

    fn empty(self) -> grovedb::Element {
        match self {
            Self::Mmr => grovedb::Element::empty_mmr_tree(),
            Self::Bulk => grovedb::Element::empty_bulk_append_tree(1).expect("a chunk power"),
            Self::Dense => grovedb::Element::empty_dense_tree(5),
        }
    }

    /// Appends `value` to the tree of this kind at the end of `at`.
    fn append<'db, E: Engine>(
        self,
        db: &'db GroveDb<E>,
        at: &[&[u8]],
        value: u8,
        transaction: In<'db, '_, E>,
        version: &GroveVersion,
    ) {
        let (key, parent) = at.split_last().expect("a tree under a key");
        let value = vec![value; 24];
        let appended = match self {
            Self::Mmr => (db.mmr_tree_append(parent, key, value, transaction, version))
                .unwrap()
                .map(drop),
            Self::Bulk => (db.bulk_append(parent, key, value, transaction, version))
                .unwrap()
                .map(drop),
            Self::Dense => (db.dense_tree_insert(parent, key, value, transaction, version))
                .unwrap()
                .map(drop),
        };
        appended.expect("an append");
    }
}

/// Makes an item under `key` of the tree at `at`, by a batch.
fn keyed_child<'db, E: Engine>(
    db: &'db GroveDb<E>,
    at: &[&[u8]],
    key: &[u8],
    transaction: In<'db, '_, E>,
    version: &GroveVersion,
) {
    use grovedb::batch::QualifiedGroveDbOp;

    let element = grovedb::Element::new_item(b"a keyed child".to_vec());
    let at = at.iter().map(|segment| segment.to_vec()).collect();
    let op = QualifiedGroveDbOp::insert_or_replace_op(at, key.to_vec(), element);
    (db.apply_batch(vec![op], None, transaction, version))
        .unwrap()
        .expect("a keyed child");
}

/// Moves the tree under `from` of the root to `to`, by a batch.
fn move_tree<'db, E: Engine>(
    db: &'db GroveDb<E>,
    from: &[u8],
    to: &[u8],
    transaction: In<'db, '_, E>,
    version: &GroveVersion,
) {
    use grovedb::batch::QualifiedGroveDbOp;

    let op = QualifiedGroveDbOp::move_op(Vec::new(), from.to_vec(), to.to_vec());
    (db.apply_batch(vec![op], None, transaction, version))
        .unwrap()
        .expect("a move");
}

/// A database on RocksDB that `fill` wrote, and a database on the
/// writer that keeps nothing that `fill` wrote through it: what `fill`
/// wrote is in the writer's pages.
fn rocksdb_and_unkept(scratch: &Path, fill: impl Fn(&dyn Filled)) -> (Rocks, Grove) {
    let (rocks, unkept) = (scratch.join("rocksdb"), scratch.join("unkept"));
    let rocks = Rocks::open_with_engine(&rocks).expect("a new database");
    fill(&rocks);
    (rocks, unkept_with(&unkept, |db| fill(db)))
}

/// What a database is filled through, on either engine: a tree made
/// under a key of the tree at a path, an item put there, and a value
/// appended to a tree that keeps flat records.
trait Filled {
    fn tree(&self, at: &[&[u8]], key: &[u8], tree: grovedb::Element, version: &GroveVersion);
    fn item(&self, at: &[&[u8]], key: &[u8], version: &GroveVersion);
    fn appended(&self, kind: FlatKind, at: &[&[u8]], value: u8, version: &GroveVersion);
    fn child_tree(&self, records: bool, version: &GroveVersion);
}

impl<E: Engine> Filled for GroveDb<E> {
    fn tree(&self, at: &[&[u8]], key: &[u8], tree: grovedb::Element, version: &GroveVersion) {
        (self.insert(at, key, tree, None, None, version))
            .unwrap()
            .expect("a tree");
    }

    fn item(&self, at: &[&[u8]], key: &[u8], version: &GroveVersion) {
        let item = grovedb::Element::new_item(vec![8; 18]);
        (self.insert(at, key, item, None, None, version))
            .unwrap()
            .expect("an item");
    }

    fn appended(&self, kind: FlatKind, at: &[&[u8]], value: u8, version: &GroveVersion) {
        kind.append(self, at, value, None, version);
    }

    fn child_tree(&self, records: bool, version: &GroveVersion) {
        child_tree_stored(self, records, version);
    }
}

/// Under each kind of tree that keeps flat records, the writer's node
/// cursor and its cursor of the records show what RocksDB's cursor
/// shows, and each is in its own order every way: from the first key on
/// and from the last back, and by a seek ahead and a seek back to every
/// key, to the key before it and to the key after it, each with the
/// step that follows. With the records in the pages, with values
/// appended over them, with a keyed child beside the records, inside a
/// transaction that appended a value and made a second child, beside
/// that transaction and after its commit, and with a keyed child under
/// the key of a record, so that a node stands where a flat record
/// stood. The grove version is one that takes such a child.
#[test]
fn the_cursors_under_flat_records_seek_and_step_every_way_as_on_rocksdb() {
    let version = &grovedb_version::version::GROVE_VERSIONS[0];
    let nowhere: &[&[u8]] = &[];
    let scratch = tempfile::tempdir().expect("a directory");
    let (rocks, unkept) = rocksdb_and_unkept(scratch.path(), |db| {
        for kind in FlatKind::ALL {
            db.tree(nowhere, kind.key(), kind.empty(), version);
            for value in 1..=3 {
                db.appended(kind, &[kind.key()], value, version);
            }
        }
    });
    for kind in FlatKind::ALL {
        let in_tree: &[&[u8]] = &[kind.key()];
        let mut children: Vec<Vec<u8>> = Vec::new();
        let alike = |rocks_in: In<'_, '_, RocksDbEngine>, unkept_in: In<'_, '_>, stage: &str| {
            let stage = format!("{kind:?}, {stage}");
            as_on_rocksdb((&rocks, rocks_in), (&unkept, unkept_in), in_tree, &stage)
        };
        let [_, in_the_pages] = alike(None, None, "the records in the pages");
        assert!(!in_the_pages.is_empty(), "{kind:?}: records in the pages");
        for value in 4..=5 {
            kind.append(&rocks, in_tree, value, None, version);
            kind.append(&unkept, in_tree, value, None, version);
        }
        let [nodes, records] = alike(None, None, "values appended over the pages");
        assert_ne!(
            records, in_the_pages,
            "{kind:?}: the appends change the records"
        );
        assert_eq!(nodes, records, "{kind:?}: no node yet");
        keyed_child(&rocks, in_tree, b"child", None, version);
        keyed_child(&unkept, in_tree, b"child", None, version);
        children.push(b"child".to_vec());
        let [with_a_child, flat] = alike(None, None, "a keyed child beside the records");
        assert_eq!(
            with_a_child.len(),
            nodes.len() + 1,
            "{kind:?}: the child is a node"
        );
        assert_eq!(
            flat.len(),
            records.len() + 1,
            "{kind:?}: the child among the records"
        );
        // Its own writes in a transaction, and a reader beside it.
        let (rocks_in, unkept_in) = (rocks.start_transaction(), unkept.start_transaction());
        kind.append(&rocks, in_tree, 6, Some(&rocks_in), version);
        kind.append(&unkept, in_tree, 6, Some(&unkept_in), version);
        keyed_child(&rocks, in_tree, b"late", Some(&rocks_in), version);
        keyed_child(&unkept, in_tree, b"late", Some(&unkept_in), version);
        let stage = "inside a transaction that appended and made a child";
        let [inside, inside_flat] = alike(Some(&rocks_in), Some(&unkept_in), stage);
        assert!(
            inside.contains(&b"late".to_vec()),
            "{kind:?}: its own child"
        );
        assert_ne!(inside_flat, flat, "{kind:?}: its own append");
        let [beside, _] = alike(None, None, "beside the transaction");
        assert_eq!(beside, with_a_child, "{kind:?}: nothing of it is committed");
        (rocks.commit_transaction(rocks_in).unwrap()).expect("a commit");
        (unkept.commit_transaction(unkept_in).unwrap()).expect("a commit");
        children.push(b"late".to_vec());
        let [after, records] = alike(None, None, "after the commit");
        assert_eq!(
            after, inside,
            "{kind:?}: the commit is what the transaction read"
        );
        // A node where a flat record stood: the key holds one record
        // still, with the bytes that RocksDB has under it.
        let no_child = |key: &&Vec<u8>| !children.contains(key);
        let under = records.iter().find(no_child).expect("a record").clone();
        keyed_child(&rocks, in_tree, &under, None, version);
        keyed_child(&unkept, in_tree, &under, None, version);
        let stage = "a keyed child under the key of a record";
        let [nodes, with_the_node] = alike(None, None, stage);
        assert_eq!(nodes, records, "{kind:?}: the keys are those before");
        assert_eq!(with_the_node, records, "{kind:?}: one record under the key");
    }
}

/// A tree that holds a tree of flat records is moved, and with it the
/// tree of flat records, whose records the pages hold under the prefix
/// of its first path. Both of the writer's cursors at the new path show
/// what RocksDB's cursor shows, each in its own order every way: after
/// a move that is committed, after a value appended there, inside a
/// transaction that moves the tree again and appends, and after its
/// commit. On the grove versions that take a move.
#[test]
fn the_cursors_under_flat_records_follow_a_moved_tree_as_on_rocksdb() {
    let nowhere: &[&[u8]] = &[];
    let takes_moves =
        |version: &GroveVersion| version.grovedb_versions.apply_batch.move_element >= 1;
    let mut ran = 0;
    for version in grovedb_version::version::GROVE_VERSIONS.iter() {
        if !takes_moves(version) {
            continue;
        }
        let scratch = tempfile::tempdir().expect("a directory");
        let (rocks, unkept) = rocksdb_and_unkept(scratch.path(), |db| {
            db.tree(nowhere, b"first", grovedb::Element::empty_tree(), version);
            for kind in FlatKind::ALL {
                db.tree(&[b"first"], kind.key(), kind.empty(), version);
                for value in 1..=3 {
                    db.appended(kind, &[b"first", kind.key()], value, version);
                }
            }
        });
        let alike = |kind: FlatKind,
                     under: &[u8],
                     rocks_in: In<'_, '_, RocksDbEngine>,
                     unkept_in: In<'_, '_>,
                     stage: &str| {
            let at: &[&[u8]] = &[under, kind.key()];
            let stage = format!("{kind:?}, {stage}");
            let [_, records] = as_on_rocksdb((&rocks, rocks_in), (&unkept, unkept_in), at, &stage);
            records
        };
        let mut in_the_pages = Vec::new();
        for kind in FlatKind::ALL {
            let records = alike(kind, b"first", None, None, "in the pages");
            assert!(!records.is_empty(), "{kind:?}: records in the pages");
            in_the_pages.push(records);
        }
        move_tree(&rocks, b"first", b"second", None, version);
        move_tree(&unkept, b"first", b"second", None, version);
        for (kind, in_the_pages) in FlatKind::ALL.into_iter().zip(&in_the_pages) {
            let records = alike(kind, b"second", None, None, "after a move");
            assert_eq!(
                &records, in_the_pages,
                "{kind:?}: the records went with the move"
            );
            let second: &[&[u8]] = &[b"second", kind.key()];
            kind.append(&rocks, second, 4, None, version);
            kind.append(&unkept, second, 4, None, version);
            let appended = alike(
                kind,
                b"second",
                None,
                None,
                "a value appended after the move",
            );
            assert_ne!(
                &appended, in_the_pages,
                "{kind:?}: the append changes the records"
            );
        }
        let (rocks_in, unkept_in) = (rocks.start_transaction(), unkept.start_transaction());
        move_tree(&rocks, b"second", b"third", Some(&rocks_in), version);
        move_tree(&unkept, b"second", b"third", Some(&unkept_in), version);
        let mut inside = Vec::new();
        for kind in FlatKind::ALL {
            let third: &[&[u8]] = &[b"third", kind.key()];
            kind.append(&rocks, third, 5, Some(&rocks_in), version);
            kind.append(&unkept, third, 5, Some(&unkept_in), version);
            let stage = "inside a transaction that moved the tree again";
            let records = alike(kind, b"third", Some(&rocks_in), Some(&unkept_in), stage);
            assert!(!records.is_empty(), "{kind:?}: records at the third path");
            inside.push(records);
        }
        (rocks.commit_transaction(rocks_in).unwrap()).expect("a commit");
        (unkept.commit_transaction(unkept_in).unwrap()).expect("a commit");
        for (kind, inside) in FlatKind::ALL.into_iter().zip(&inside) {
            let records = alike(kind, b"third", None, None, "after the second move's commit");
            assert_eq!(
                &records, inside,
                "{kind:?}: the commit is what the transaction read"
            );
        }
        ran += 1;
    }
    assert!(ran >= 2, "the grove versions that take a move: {ran}");
}

/// A database on RocksDB, one on today's engine and one on the writer
/// that keeps nothing, each with what `fill` wrote. The writer's was
/// written on today's engine: it is in the writer's pages.
fn on_three_engines(scratch: &Path, fill: impl Fn(&dyn Filled)) -> (Rocks, Grove, Grove) {
    let (rocks, unkept) = rocksdb_and_unkept(scratch, &fill);
    let kept = LigninEngine::open_with(scratch.join("kept"), &Options::default());
    let kept = Grove::from_engine(kept.expect("a new database"));
    fill(&kept);
    (rocks, kept, unkept)
}

/// How a transaction takes its writes back to a mark.
#[derive(Debug, Clone, Copy)]
enum Rewind {
    Savepoint,
    UndoScope,
}

impl Rewind {
    fn mark<E: Engine>(self, db: &GroveDb<E>, transaction: &grovedb::Transaction<'_, E>) {
        let marked = match self {
            Self::Savepoint => db.engine().set_savepoint(transaction),
            Self::UndoScope => db.engine().begin_undo_scope(transaction),
        };
        marked.expect("a mark");
    }

    fn back<E: Engine>(self, db: &GroveDb<E>, transaction: &grovedb::Transaction<'_, E>) {
        let rewound = match self {
            Self::Savepoint => db.engine().rollback_to_savepoint(transaction),
            Self::UndoScope => db.engine().rollback_undo_scope(transaction),
        };
        rewound.expect("a rewind");
    }
}

/// Whether a call was taken, and whether its error is the conflict of
/// the seam.
type Answered = (bool, bool);

/// What a mover is answered that a commit beside it met and that takes
/// its writes back to a mark: the clear of a tree that its move does not
/// name, the same clear after the rewind, and the commit. The mark is
/// set before the move, or after the move and before the commit beside.
/// Between the rewind and the second clear the mover reads the item of
/// that tree: the rewind took the first clear back where it was taken.
fn a_met_mover_rewinds<E: Engine>(
    db: &GroveDb<E>,
    rewind: Rewind,
    marked_before_the_move: bool,
    version: &GroveVersion,
) -> [Answered; 3] {
    use grovedb::batch::QualifiedGroveDbOp;

    let answered = |answer: Result<(), grovedb::Error>| {
        let conflict = (answer.as_ref()).is_err_and(grovedb::Error::is_commit_conflict);
        (answer.is_ok(), conflict)
    };
    let mover = db.start_transaction();
    if marked_before_the_move {
        rewind.mark(db, &mover);
    }
    let moved = QualifiedGroveDbOp::move_op(vec![b"met".to_vec()], b"t".to_vec(), b"u".to_vec());
    (db.apply_batch(vec![moved], None, Some(&mover), version))
        .unwrap()
        .expect("the move");
    if !marked_before_the_move {
        rewind.mark(db, &mover);
    }
    let late = grovedb::Element::new_item(vec![9; 18]);
    let tree: &[&[u8]] = &[b"met", b"t"];
    (db.insert(tree, b"late", late, None, None, version))
        .unwrap()
        .expect("a commit beside the mover");
    let beside: &[&[u8]] = &[b"met", b"d"];
    let clear = || {
        let cleared = db.clear_subtree(beside, None, Some(&mover), version);
        answered(cleared.map(|cleared| assert!(cleared, "the tree holds no tree")))
    };
    let met = clear();
    rewind.back(db, &mover);
    let back = db.get(beside, b"x", Some(&mover), version).unwrap();
    assert!(
        back.is_ok(),
        "the item of the tree after the rewind: {back:?}"
    );
    let rewound = clear();
    let commit = answered(db.commit_transaction(mover).unwrap());
    [met, rewound, commit]
}

/// What a database holds of the trees of the met mover: its root hash,
/// and whether the moved tree's item is read under its first key, the
/// item of the commit beside under that key, the tree's item under the
/// key of the move, the item of the tree that the mover cleared, and
/// that tree itself.
fn held_of_a_met_mover<E: Engine>(
    db: &GroveDb<E>,
    version: &GroveVersion,
) -> ([u8; 32], [bool; 5]) {
    let read = |at: &[&[u8]], key: &[u8]| db.get(at, key, None, version).unwrap().is_ok();
    let root = db.root_hash(None, version).unwrap().expect("a root hash");
    let read = [
        read(&[b"met", b"t"], b"x"),
        read(&[b"met", b"t"], b"late"),
        read(&[b"met", b"u"], b"x"),
        read(&[b"met", b"d"], b"x"),
        read(&[b"met"], b"d"),
    ];
    (root, read)
}

/// A mover that a commit beside it met clears a tree that its move does
/// not name, takes its writes back to a mark, clears the tree again and
/// commits: on RocksDB, on today's engine and on the writer that keeps
/// nothing. RocksDB and today's engine take the first clear, which
/// removes the tree's nodes by their keys. The writer is stated a clear,
/// and refuses it as a conflict while its transaction holds a move and a
/// commit has met a write of it (`transactions.md`, MV7). That answer is
/// what the writer gives differently from today's engine, for as long
/// as its transaction holds the met move: once a rewind has taken the
/// move back, the two answer alike and hold the same.
///
/// With the mark before the move, the rewind takes the move back, and
/// the clear where it was taken. On today's engine and on the writer no
/// commit has met what the transaction holds then: both take the second
/// clear and the commit, with the tree cleared and the other tree as
/// the commit beside left it. With the mark after the move the move
/// stays met: the writer refuses the second clear as it did the first,
/// the commit is a conflict on every engine, and each holds nothing of
/// the mover.
///
/// The mark is a savepoint and an undo scope, on the grove versions
/// that take a move. RocksDB answers as today's engine does but for the
/// commit after an undo scope that was opened before the move: it writes
/// back what a scope found and keeps the keys among the writes of its
/// transaction, so that commit is a conflict where today's engine takes
/// it (`transactions.md` 14.5, D15).
#[test]
fn a_met_movers_clear_is_answered_alike_once_a_rewind_took_the_move_back() {
    const TAKEN: Answered = (true, false);
    const CONFLICT: Answered = (false, true);
    let nowhere: &[&[u8]] = &[];
    let takes_moves =
        |version: &GroveVersion| version.grovedb_versions.apply_batch.move_element >= 1;
    let mut ran = 0;
    for version in grovedb_version::version::GROVE_VERSIONS.iter() {
        if !takes_moves(version) {
            continue;
        }
        for rewind in [Rewind::Savepoint, Rewind::UndoScope] {
            for marked_before_the_move in [true, false] {
                let case = format!(
                    "grove version {}, {rewind:?}, marked before the move: {marked_before_the_move}",
                    version.protocol_version
                );
                let scratch = tempfile::tempdir().expect("a directory");
                let (rocks, kept, unkept) = on_three_engines(scratch.path(), |db| {
                    db.tree(nowhere, b"met", grovedb::Element::empty_tree(), version);
                    for tree in [b"t", b"d"] {
                        db.tree(&[b"met"], tree, grovedb::Element::empty_tree(), version);
                        db.item(&[b"met", tree], b"x", version);
                    }
                });
                let on_rocksdb =
                    a_met_mover_rewinds(&rocks, rewind, marked_before_the_move, version);
                let on_todays_engine =
                    a_met_mover_rewinds(&kept, rewind, marked_before_the_move, version);
                let on_the_writer =
                    a_met_mover_rewinds(&unkept, rewind, marked_before_the_move, version);
                let after = match marked_before_the_move {
                    true => TAKEN,
                    false => CONFLICT,
                };
                let after_on_rocksdb = match (rewind, marked_before_the_move) {
                    (Rewind::UndoScope, true) => CONFLICT,
                    _ => after,
                };
                assert_eq!(
                    on_rocksdb,
                    [TAKEN, TAKEN, after_on_rocksdb],
                    "RocksDB, {case}"
                );
                assert_eq!(
                    on_todays_engine,
                    [TAKEN, TAKEN, after],
                    "today's engine, {case}"
                );
                assert_eq!(
                    on_the_writer,
                    [CONFLICT, after, after],
                    "the writer, {case}"
                );
                let held = held_of_a_met_mover(&kept, version);
                assert_eq!(
                    held.1,
                    [true, true, false, after == CONFLICT, true],
                    "what today's engine holds, {case}"
                );
                assert_eq!(
                    held_of_a_met_mover(&unkept, version),
                    held,
                    "what the writer holds, {case}"
                );
                let on_rocksdb = held_of_a_met_mover(&rocks, version);
                assert_eq!(
                    on_rocksdb.1,
                    [true, true, false, after_on_rocksdb == CONFLICT, true],
                    "what RocksDB holds, {case}"
                );
                assert_eq!(
                    on_rocksdb.0 == held.0,
                    after_on_rocksdb == after,
                    "the root hash on RocksDB and on today's engine, {case}"
                );
                ran += 1;
            }
        }
    }
    assert!(
        ran >= 8,
        "the cases on the grove versions that take a move: {ran}"
    );
}

/// The key a cursor stands on, where it stands on one of its subtree.
macro_rules! stands_on {
    ($cursor:expr) => {
        match $cursor.valid().unwrap() {
            true => $cursor.key().unwrap().map(<[u8]>::to_vec),
            false => None,
        }
    };
}

/// What a cursor over the nodes of the subtree at `path` stands on
/// after each of four moves, in the committed state: a seek past the
/// last key and the step back from there, then a seek back to before
/// the first key and the step on from there. RocksDB keeps the records
/// of every subtree in one column, so each step comes back into the
/// subtree where a record of another subtree lies on that side, and
/// does nothing where none does.
fn off_both_ends<E: Engine>(db: &GroveDb<E>, path: &[&[u8]]) -> [Option<Vec<u8>>; 4] {
    let engine = db.engine();
    let transaction = engine.start_read_transaction();
    let handle = engine.subtree(path.into(), None, &transaction).unwrap();
    let mut cursor = NodeStore::cursor(&handle);
    cursor.seek([0xff; 8]).unwrap();
    let past = stands_on!(cursor);
    cursor.prev().unwrap();
    let back_in = stands_on!(cursor);
    cursor.seek_for_prev([]).unwrap();
    let before = stands_on!(cursor);
    cursor.next().unwrap();
    let on_in = stands_on!(cursor);
    [past, back_in, before, on_in]
}

/// The rows and the cost of a descending read of a range that holds
/// every key of the tree at `path`: it seeks to the range's end and
/// steps back.
fn read_descending<E: Engine>(db: &GroveDb<E>, path: &[&[u8]], version: &GroveVersion) -> String {
    let mut query = grovedb::Query::new_with_direction(false);
    query.insert_item(grovedb::QueryItem::RangeAfterTo(vec![0]..vec![0xfe]));
    let path = path.iter().map(|segment| segment.to_vec()).collect();
    let path_query = grovedb::PathQuery::new(path, grovedb::SizedQuery::new(query, None, None));
    let rows = grovedb::query_result_type::QueryResultType::QueryPathKeyElementTrioResultType;
    let read = db.query_raw(&path_query, true, true, true, rows, None, version);
    format!("{:?} at {:?}", read.value, read.cost)
}

/// What lies in the tree beside the one that is read.
#[derive(Debug, Clone, Copy)]
enum Neighbour {
    /// A tree with an item: a node.
    Node,
    /// A tree that keeps flat records, with a value appended.
    Flat(FlatKind),
}

impl Neighbour {
    const ALL: [Self; 4] = [
        Self::Node,
        Self::Flat(FlatKind::Mmr),
        Self::Flat(FlatKind::Bulk),
        Self::Flat(FlatKind::Dense),
    ];

    fn filled(self, db: &dyn Filled, key: &[u8], version: &GroveVersion) {
        let nowhere: &[&[u8]] = &[];
        match self {
            Self::Node => {
                db.tree(nowhere, key, grovedb::Element::empty_tree(), version);
                db.item(&[key], b"x", version);
            }
            Self::Flat(kind) => {
                db.tree(nowhere, key, kind.empty(), version);
                db.appended(kind, &[key], 7, version);
            }
        }
    }
}

/// Names for the tree that is read and for its neighbour, both under
/// the root, such that the neighbour's records follow the read tree's
/// in the order of the prefixes. The root's own prefix is the least:
/// its nodes, which are the elements of the two trees, lie before
/// both, and no other subtree has a record.
fn named_one_after_the_other() -> (Vec<u8>, Vec<u8>) {
    let prefix = |path: &[&[u8]]| grovedb_storage::prefix::build_prefix(path.into()).unwrap();
    assert!(
        prefix(&[]) < prefix(&[b"r"]),
        "the root's prefix is the least"
    );
    for read in 0..40u8 {
        for neighbour in 0..40u8 {
            let (read, neighbour) = (vec![b'r', read], vec![b'n', neighbour]);
            if prefix(&[&read]) < prefix(&[&neighbour]) {
                return (read, neighbour);
            }
        }
    }
    panic!("no two names give the order of prefixes that is looked for");
}

/// How the neighbour is taken away again.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Taken {
    /// Deleted as a tree, with what it holds.
    Deleted,
    /// Removed by the plain delete of a batch, which removes no record
    /// under the tree's prefix on RocksDB.
    ByAPlainDelete,
}

/// A cursor that leaves its subtree stands as RocksDB's does, and a
/// descending read gives RocksDB's rows at RocksDB's cost, whatever
/// kind of record the column holds after the subtree: a node of a
/// tree, or a flat record of a tree that keeps its data flat, of each
/// such kind, written through the writer or standing in the pages that
/// the writer was opened over. Before the subtree the nodes of the
/// root lie, in every case: the step on from before the first key
/// comes in.
///
/// Then the neighbour is taken away. Deleted with what it holds, its
/// records are gone on every engine: nothing follows the read tree,
/// the step back from past its last key does nothing, and the
/// descending read gives no row, on RocksDB too. Removed by the plain
/// delete of a batch, its records stay on RocksDB, which steps back in
/// and answers the rows; today's engine and the writer drop the subtree
/// and answer none, alike: the stated difference of the plain delete
/// (`engine.md`, "A plain delete of a batch removes a tree with what it
/// holds"). There the writer is held to today's engine, and everywhere
/// else to RocksDB as well.
///
/// The read tree holds two items.
#[test]
fn a_cursor_that_leaves_its_subtree_stands_as_on_rocksdb_whatever_lies_beside() {
    use grovedb::batch::QualifiedGroveDbOp;

    let version = &grovedb_version::version::GROVE_VERSIONS[0];
    let nowhere: &[&[u8]] = &[];
    let with_its_records = Some(DeleteOptions {
        allow_deleting_non_empty_trees: true,
        deleting_non_empty_trees_returns_error: false,
        ..Default::default()
    });
    let (read, neighbour) = named_one_after_the_other();
    let (first, last) = (Some(vec![1, 1]), Some(vec![1, 2]));
    let cases = (Neighbour::ALL
        .map(|kind| (kind, Taken::Deleted))
        .into_iter())
    .chain([(Neighbour::Node, Taken::ByAPlainDelete)]);
    let mut ran = 0;
    for (kind, taken) in cases {
        for in_the_pages in [false, true] {
            let case = format!(
                "{kind:?}, {}, then {taken:?}",
                match in_the_pages {
                    true => "in the pages",
                    false => "written through the writer",
                }
            );
            let fill = |db: &dyn Filled| {
                db.tree(nowhere, &read, grovedb::Element::empty_tree(), version);
                db.item(&[&read], &[1, 1], version);
                db.item(&[&read], &[1, 2], version);
                kind.filled(db, &neighbour, version);
            };
            let scratch = tempfile::tempdir().expect("a directory");
            let (rocks, kept, over) = on_three_engines(scratch.path(), fill);
            let unkept = match in_the_pages {
                true => over,
                false => {
                    drop(over);
                    let fresh = scratch.path().join("fresh");
                    let fresh = open_keeping_nothing(&fresh, &Options::default());
                    let fresh = Grove::from_engine(fresh.expect("a new database"));
                    fill(&fresh);
                    fresh
                }
            };
            let at: &[&[u8]] = &[&read];
            // With the neighbour: every engine alike.
            let wanted = off_both_ends(&rocks, at);
            assert_eq!(wanted, [None, last.clone(), None, first.clone()], "{case}");
            assert_eq!(off_both_ends(&kept, at), wanted, "today's engine, {case}");
            assert_eq!(off_both_ends(&unkept, at), wanted, "the writer, {case}");
            let rows = read_descending(&rocks, at, version);
            assert!(
                rows.contains("[1, 2]"),
                "{case}: the last item is read: {rows}"
            );
            assert_eq!(
                read_descending(&kept, at, version),
                rows,
                "today's engine, {case}"
            );
            assert_eq!(
                read_descending(&unkept, at, version),
                rows,
                "the writer, {case}"
            );

            // The neighbour is taken away.
            match taken {
                Taken::Deleted => {
                    let options = || with_its_records.clone();
                    (rocks.delete(nowhere, &neighbour, options(), None, version))
                        .unwrap()
                        .expect("the neighbour is deleted on RocksDB");
                    (kept.delete(nowhere, &neighbour, options(), None, version))
                        .unwrap()
                        .expect("the neighbour is deleted on today's engine");
                    (unkept.delete(nowhere, &neighbour, options(), None, version))
                        .unwrap()
                        .expect("the neighbour is deleted on the writer");
                }
                Taken::ByAPlainDelete => {
                    let plain =
                        || vec![QualifiedGroveDbOp::delete_op(Vec::new(), neighbour.clone())];
                    (rocks.apply_batch(plain(), None, None, version))
                        .unwrap()
                        .expect("a plain delete on RocksDB");
                    (kept.apply_batch(plain(), None, None, version))
                        .unwrap()
                        .expect("a plain delete on today's engine");
                    (unkept.apply_batch(plain(), None, None, version))
                        .unwrap()
                        .expect("a plain delete on the writer");
                }
            }
            let gone = [None, None, None, first.clone()];
            let on_todays_engine = off_both_ends(&kept, at);
            assert_eq!(on_todays_engine, gone, "today's engine, {case}, taken away");
            assert_eq!(
                off_both_ends(&unkept, at),
                gone,
                "the writer, {case}, taken away"
            );
            let rows = read_descending(&kept, at, version);
            assert!(!rows.contains("[1, 2]"), "{case}: no row is read: {rows}");
            assert_eq!(
                read_descending(&unkept, at, version),
                rows,
                "the writer, {case}"
            );
            let on_rocksdb = (
                off_both_ends(&rocks, at),
                read_descending(&rocks, at, version),
            );
            match taken {
                Taken::Deleted => assert_eq!(on_rocksdb, (gone, rows), "RocksDB, {case}"),
                Taken::ByAPlainDelete => {
                    assert_eq!(on_rocksdb.0, wanted, "RocksDB keeps the records, {case}");
                    assert!(on_rocksdb.1.contains("[1, 2]"), "RocksDB, {case}");
                }
            }
            ran += 1;
        }
    }
    assert_eq!(ran, 10, "the cases");
}

/// What a transaction answers where two trees under the tree `h`
/// change places by one batch of moves and an item is then put under
/// the tree that came to `x`: each batch with its cost, the reads of
/// what came with theirs, the root hash, and the commit. `commits`
/// says where the transaction commits and another begins: after `x`
/// is made, after `y` is made, and after the moves. `x` has a tree
/// with nothing in it under the key `under_x`, and `y` a tree with an
/// item under the key `00`. With `made`, the database holds the two
/// trees already, and the transaction begins with the moves.
fn two_trees_change_places<E: Engine>(
    db: &GroveDb<E>,
    commits: [bool; 3],
    under_x: u8,
    made: bool,
    version: &GroveVersion,
) -> Vec<String> {
    use grovedb::{batch::QualifiedGroveDbOp, Element};
    let path = |segments: &[&[u8]]| -> Vec<Vec<u8>> {
        segments.iter().map(|segment| segment.to_vec()).collect()
    };
    let tree = |at: &[&[u8]], key: &[u8]| {
        let element = Element::empty_tree();
        QualifiedGroveDbOp::insert_only_known_to_not_already_exist_op(
            path(at),
            key.to_vec(),
            element,
        )
    };
    let item = |at: &[&[u8]], key: &[u8], byte: u8| {
        let element = Element::new_item(vec![byte; 40]);
        QualifiedGroveDbOp::insert_only_known_to_not_already_exist_op(
            path(at),
            key.to_vec(),
            element,
        )
    };
    let moved = |from: &[u8], to: &[u8]| {
        QualifiedGroveDbOp::move_op(path(&[b"h"]), from.to_vec(), to.to_vec())
    };
    let batches = [
        (
            vec![tree(&[b"h"], b"x"), tree(&[b"h", b"x"], &[under_x])],
            commits[0],
            "x is made",
        ),
        (
            vec![
                tree(&[b"h"], b"y"),
                tree(&[b"h", b"y"], &[0]),
                item(&[b"h", b"y", &[0]], b"k", 7),
            ],
            commits[1],
            "y is made",
        ),
        (
            vec![moved(b"x", b"y"), moved(b"y", b"x")],
            commits[2],
            "the trees change places",
        ),
        (
            vec![item(&[b"h", b"x", &[0]], b"m", 9)],
            false,
            "an item is put beside the one that came",
        ),
    ];
    let mut said = Vec::new();
    let mut transaction = db.start_transaction();
    let first = match made {
        true => 2,
        false => 0,
    };
    for (ops, commits, what) in batches.into_iter().skip(first) {
        let applied = db.apply_batch(ops, None, Some(&transaction), version);
        let taken = applied.value.is_ok();
        said.push(format!("{what}: taken: {taken}, {:?}", applied.cost));
        // The item that came with the tree, and the tree it is under.
        for (at, key) in [(&[b"h", b"x", &[0]][..], &b"k"[..]), (&[b"h", b"x"], &[0])] {
            let read = db.get(at, key, Some(&transaction), version);
            let found = read.value.map_err(|error| error.to_string());
            said.push(format!("  the read of {key:?}: {found:?}, {:?}", read.cost));
        }
        if commits {
            let committed = db.commit_transaction(transaction).unwrap();
            committed.expect("a commit");
            transaction = db.start_transaction();
        }
    }
    let root = db.root_hash(Some(&transaction), version).unwrap();
    said.push(format!("the root hash: {root:?}"));
    let committed = db.commit_transaction(transaction).unwrap();
    said.push(format!("the commit is taken: {}", committed.is_ok()));
    said
}

/// Two trees under one tree change places by one batch of moves, and
/// an item is then put under the tree that one of them holds: on
/// RocksDB, on today's engine and on the writer that keeps nothing
/// every batch has the same cost, the item that came with its tree is
/// read beside the new one, and the root hash and the commit are the
/// same. Each of the two trees is made by the transaction that moves
/// it, or committed before, or both are in the database when it is
/// opened, which for the writer is in its pages; the item is put by
/// the transaction of the moves, or by the next. On the grove versions
/// that take a move.
#[test]
fn two_trees_that_change_places_are_written_and_read_as_on_rocksdb() {
    let nowhere: &[&[u8]] = &[];
    let takes_moves =
        |version: &GroveVersion| version.grovedb_versions.apply_batch.move_element >= 1;
    let mut ran = 0;
    for version in grovedb_version::version::GROVE_VERSIONS.iter() {
        if !takes_moves(version) {
            continue;
        }
        for case in 0..14_u8 {
            // Every place of a commit with the two trees under one key,
            // and the two ends with them under two; then the two trees
            // in the database from the start, under one key and under
            // two, with a commit after the moves and without.
            let (commits, under_x, made) = match case {
                0..8 => ([case & 1 != 0, case & 2 != 0, case & 4 != 0], 0, false),
                8 => ([false; 3], 1, false),
                9 => ([true; 3], 1, false),
                _ => ([false, false, case & 1 != 0], (case - 10) / 2, true),
            };
            let named = format!(
                "grove version {}, commits after x, after y and after the moves: {commits:?}, \
                 the tree under x has the key {under_x}, the trees are there from the start: {made}",
                version.protocol_version
            );
            let scratch = tempfile::tempdir().expect("a directory");
            let (rocks, kept, unkept) = on_three_engines(scratch.path(), |db| {
                let tree = grovedb::Element::empty_tree;
                db.tree(nowhere, b"h", tree(), version);
                if made {
                    db.tree(&[b"h"], b"x", tree(), version);
                    db.tree(&[b"h", b"x"], &[under_x], tree(), version);
                    db.tree(&[b"h"], b"y", tree(), version);
                    db.tree(&[b"h", b"y"], &[0], tree(), version);
                    db.item(&[b"h", b"y", &[0]], b"k", version);
                }
            });
            let on_rocksdb = two_trees_change_places(&rocks, commits, under_x, made, version);
            let last = on_rocksdb.len() - 1;
            assert_eq!(
                on_rocksdb[last], "the commit is taken: true",
                "RocksDB, {named}"
            );
            let came = &on_rocksdb[last - 3];
            assert!(
                came.contains("the read of [107]: Ok("),
                "RocksDB reads the item that came with its tree, {named}: {came}"
            );
            let on_todays_engine = two_trees_change_places(&kept, commits, under_x, made, version);
            assert_eq!(on_todays_engine, on_rocksdb, "today's engine, {named}");
            let on_the_writer = two_trees_change_places(&unkept, commits, under_x, made, version);
            assert_eq!(on_the_writer, on_rocksdb, "the writer, {named}");
            ran += 1;
        }
    }
    assert!(
        ran >= 28,
        "the cases on the grove versions that take a move: {ran}"
    );
}

/// What stands under a tree that keeps flat records before it is acted
/// on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Beneath {
    /// Nothing but the tree's own records.
    Nothing,
    /// Two keyed children, each put by a step of its own: no node
    /// links the node of the first.
    TwoChildren,
    /// The same, and the second child deleted by a batch, which is
    /// taken and leaves both nodes under their keys.
    AChildDeleted,
    /// A keyed child that is a tree with an item under it, made with
    /// the tree by one batch, and a second child put after it: no node
    /// links a node that hosts a Merk.
    AChildTree,
}

/// What is done to the tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Act {
    Dropped,
    Cleared,
    AnItemOver,
    ItsOwnKindOver,
    DeletedByABatch,
    Moved,
    Dumped,
}

const ACTS: [Act; 7] = [
    Act::Dropped,
    Act::Cleared,
    Act::AnItemOver,
    Act::ItsOwnKindOver,
    Act::DeletedByABatch,
    Act::Moved,
    Act::Dumped,
];

#[derive(Debug, Clone, Copy)]
struct Acted {
    kind: FlatKind,
    /// Whether the tree holds three records of its own.
    records: bool,
    beneath: Beneath,
    /// Whether the tree and what is beneath it are committed before the
    /// act.
    committed: bool,
    act: Act,
}

/// One call of a history: its name, what it answered and what it was
/// charged.
type Call = (String, String, String);

/// The history of [`Acted`] on one engine: the tree `f` under the tree
/// `h` with what the case puts beneath it; reads; the act; reads at the
/// tree's path and at the path that a move takes it to; a tree made
/// again at the path, a keyed child and an append; a commit; and the
/// reads again. Every call with its answer and its cost.
fn acted_on<E: Engine>(db: &GroveDb<E>, case: Acted, version: &GroveVersion) -> Vec<Call> {
    use grovedb::{batch::QualifiedGroveDbOp, operations::delete::ClearOptions, Element};

    const TOP: &[&[u8]] = &[b"h"];
    const IN_TREE: &[&[u8]] = &[b"h", b"f"];
    const IN_MOVED: &[&[u8]] = &[b"h", b"g"];
    const IN_CHILD: &[&[u8]] = &[b"h", b"f", b"t"];
    const IN_MOVED_CHILD: &[&[u8]] = &[b"h", b"g", b"t"];
    let at = |path: &[&[u8]]| -> Vec<Vec<u8>> { path.iter().map(|part| part.to_vec()).collect() };
    let item = |n: u8| Element::new_item(vec![n; 12 + usize::from(n)]);
    let mut said: Vec<Call> = Vec::new();
    let mut transaction = db.start_transaction();
    macro_rules! call {
        ($what:expr, $call:expr) => {{
            let got = $call;
            let answer = match &got.value {
                Ok(value) => format!("ok {value:?}"),
                Err(error) => format!("refused: {error:?}").replace("lignindb: ", ""),
            };
            said.push(($what.to_string(), answer, format!("{:?}", got.cost)));
        }};
    }
    macro_rules! commit {
        ($what:expr) => {{
            let answer = match db.commit_transaction(transaction).unwrap() {
                Ok(()) => "ok".to_owned(),
                Err(error) => format!("refused: {error:?}"),
            };
            said.push(($what.to_string(), answer, String::new()));
            transaction = db.start_transaction();
        }};
    }
    macro_rules! append {
        ($n:expr) => {{
            let (value, through) = (vec![$n; 20], Some(&transaction));
            match case.kind {
                FlatKind::Mmr => call!(
                    "append",
                    db.mmr_tree_append(TOP, b"f", value, through, version)
                ),
                FlatKind::Bulk => {
                    call!("append", db.bulk_append(TOP, b"f", value, through, version))
                }
                FlatKind::Dense => call!(
                    "append",
                    db.dense_tree_insert(TOP, b"f", value, through, version)
                ),
            }
        }};
    }
    macro_rules! looks {
        ($phase:expr, $tree:expr, $child:expr) => {{
            let through = Some(&transaction);
            for key in [&b"a"[..], b"ac", b"t", b"u", b"z"] {
                let name = String::from_utf8_lossy(key).into_owned();
                call!(
                    format!("{}: has_raw {name}", $phase),
                    db.has_raw($tree, key, through, version)
                );
            }
            call!(
                format!("{}: get a", $phase),
                db.get($tree, b"a", through, version)
            );
            call!(
                format!("{}: get t/y", $phase),
                db.get($child, b"y", through, version)
            );
            call!(
                format!("{}: is_empty_tree", $phase),
                db.is_empty_tree($tree, through, version)
            );
        }};
    }
    macro_rules! above {
        ($phase:expr) => {{
            let through = Some(&transaction);
            call!(
                format!("{}: get f", $phase),
                db.get(TOP, b"f", through, version)
            );
            call!(
                format!("{}: get g", $phase),
                db.get(TOP, b"g", through, version)
            );
            call!(format!("{}: root", $phase), db.root_hash(through, version));
        }};
    }
    let nowhere: &[&[u8]] = &[];
    let tree = Element::empty_tree();
    call!(
        "the tree above",
        db.insert(nowhere, b"h", tree, None, Some(&transaction), version)
    );
    match case.beneath {
        Beneath::AChildTree => {
            let ops = vec![
                QualifiedGroveDbOp::insert_or_replace_op(at(TOP), b"f".to_vec(), case.kind.empty()),
                QualifiedGroveDbOp::insert_or_replace_op(
                    at(IN_TREE),
                    b"t".to_vec(),
                    Element::empty_tree(),
                ),
                QualifiedGroveDbOp::insert_or_replace_op(at(IN_CHILD), b"y".to_vec(), item(9)),
            ];
            call!(
                "the tree with a child tree",
                db.apply_batch(ops, None, Some(&transaction), version)
            );
            call!(
                "a second child",
                db.insert(IN_TREE, b"u", item(1), None, Some(&transaction), version)
            );
        }
        _ => call!(
            "the tree",
            db.insert(
                TOP,
                b"f",
                case.kind.empty(),
                None,
                Some(&transaction),
                version
            )
        ),
    }
    if matches!(case.beneath, Beneath::TwoChildren | Beneath::AChildDeleted) {
        call!(
            "a child",
            db.insert(IN_TREE, b"a", item(1), None, Some(&transaction), version)
        );
        call!(
            "a second child",
            db.insert(IN_TREE, b"ac", item(2), None, Some(&transaction), version)
        );
    }
    if case.beneath == Beneath::AChildDeleted {
        let ops = vec![QualifiedGroveDbOp::delete_op(at(IN_TREE), b"ac".to_vec())];
        call!(
            "the second child deleted by a batch",
            db.apply_batch(ops, None, Some(&transaction), version)
        );
    }
    if case.records {
        for n in 0..3u8 {
            append!(n);
        }
    }
    if case.committed {
        commit!("the commit before the act");
    }
    looks!("before", IN_TREE, IN_CHILD);
    above!("before");
    match case.act {
        Act::Dropped => {
            let whole = DeleteOptions {
                allow_deleting_non_empty_trees: true,
                deleting_non_empty_trees_returns_error: false,
                ..Default::default()
            };
            call!(
                "the act",
                db.delete(TOP, b"f", Some(whole), Some(&transaction), version)
            );
        }
        Act::Cleared => {
            let options = ClearOptions {
                check_for_subtrees: false,
                allow_deleting_subtrees: true,
                trying_to_clear_with_subtrees_returns_error: false,
                ..Default::default()
            };
            let cleared = db.clear_subtree(IN_TREE, Some(options), Some(&transaction), version);
            let answer = match cleared {
                Ok(cleared) => format!("ok {cleared}"),
                Err(error) => format!("refused: {error:?}").replace("lignindb: ", ""),
            };
            said.push(("the act".to_owned(), answer, String::new()));
        }
        Act::AnItemOver | Act::ItsOwnKindOver | Act::DeletedByABatch | Act::Moved => {
            let (path, key) = (at(TOP), b"f".to_vec());
            let op = match case.act {
                Act::AnItemOver => QualifiedGroveDbOp::insert_or_replace_op(path, key, item(5)),
                Act::ItsOwnKindOver => {
                    QualifiedGroveDbOp::insert_or_replace_op(path, key, case.kind.empty())
                }
                Act::DeletedByABatch => QualifiedGroveDbOp::delete_op(path, key),
                _ => QualifiedGroveDbOp::move_op(path, key, b"g".to_vec()),
            };
            call!(
                "the act",
                db.apply_batch(vec![op], None, Some(&transaction), version)
            );
        }
        Act::Dumped => {
            let mut out = Vec::new();
            let dumped = db.dump_subtree(TOP, b"f", &mut out, Some(&transaction), version);
            let answer = match dumped {
                Ok(dump) => format!("ok {dump:?}, {} bytes", out.len()),
                Err(error) => format!("refused: {error}").replace("lignindb: ", ""),
            };
            said.push(("the act".to_owned(), answer, String::new()));
        }
    }
    looks!("after", IN_TREE, IN_CHILD);
    looks!("after, where a move takes it", IN_MOVED, IN_MOVED_CHILD);
    above!("after");
    call!(
        "again: the tree",
        db.insert(
            TOP,
            b"f",
            case.kind.empty(),
            None,
            Some(&transaction),
            version
        )
    );
    looks!("again", IN_TREE, IN_CHILD);
    call!(
        "again: a child",
        db.insert(IN_TREE, b"z", item(7), None, Some(&transaction), version)
    );
    append!(9u8);
    looks!("at the end", IN_TREE, IN_CHILD);
    above!("at the end");
    commit!("the last commit");
    looks!("committed", IN_TREE, IN_CHILD);
    looks!("committed, where a move takes it", IN_MOVED, IN_MOVED_CHILD);
    above!("committed");
    drop(transaction);
    said
}

/// Whether a call that RocksDB and another engine answer otherwise is a
/// read under the path of a tree that was removed with its element,
/// where RocksDB finds a record that it kept under the prefix and the
/// other engine, which dropped the subtree, finds none (`engine.md`, "A
/// subtree leaves with its element"). The read is of a keyed child that
/// stood `beneath` the tree, under the tree's own path, after the act:
/// the raw read of a child's key, which RocksDB answers with yes and
/// the other engine with no, or the read of the item under a child
/// tree, which RocksDB answers with the item and the other engine with
/// a path that is not found. No other call is one.
fn kept_by_rocksdb(beneath: Beneath, rocks: &Call, here: &Call) -> bool {
    let Some((phase, read)) = rocks.0.split_once(": ") else {
        return false;
    };
    let after_the_act = ["after", "again", "at the end", "committed"].contains(&phase);
    let children: &[&str] = match beneath {
        Beneath::Nothing => &[],
        Beneath::TwoChildren | Beneath::AChildDeleted => &["has_raw a", "has_raw ac"],
        Beneath::AChildTree => &["has_raw t", "has_raw u", "get t/y"],
    };
    let differs_so = match read {
        "get t/y" => rocks.1.starts_with("ok item") && here.1.starts_with("refused: Path"),
        _ => rocks.1 == "ok true" && here.1 == "ok false",
    };
    rocks.0 == here.0 && after_the_act && children.contains(&read) && differs_so
}

/// A tree that keeps flat records, with and without records of its own
/// and with nothing, two keyed children, a keyed child that a batch
/// deleted, or a keyed child tree beneath it, is dropped, cleared,
/// written over with an item and with a tree of its own kind, deleted
/// and moved by a batch, and dumped: in the transaction that made it
/// and after a commit, on every grove version, for the kinds of such a
/// tree in turn. Every call of [`acted_on`] is compared with RocksDB's,
/// with its cost, on today's engine and on the writer.
///
/// **The writer** answers and is charged as RocksDB in every call but
/// the reads under a tree that was removed with keyed children beneath
/// it: RocksDB keeps their records under the prefix, and an engine that
/// drops a subtree with its element holds none (`engine.md`, "A subtree
/// leaves with its element"). There it answers as today's engine does.
/// A clear takes the records of the tree with the nodes of its
/// children, a move takes both, and a dump shows both or is refused as
/// RocksDB refuses it. Over its pages the writer also refuses the
/// second child beside a child tree, with the words of today's engine:
/// a Merk that no element hosts has its entry among the namespaces, and
/// the pages under the writer keep none yet. The test counts those
/// cases and holds them to their number. In such a case the child is
/// not there afterwards, and the writer answers every later call as
/// today's engine does, which refuses the same call; but for the dump
/// of the tree, in which today's engine has a difference of its own.
/// Any other difference of the writer fails the test.
///
/// **Today's engine** differs from RocksDB in those reads too, and in
/// three more calls, each of which this test holds to what it says:
/// the second child beside a child tree, whose batch would leave a
/// node that hosts a Merk with no link to it (`node-store.md`,
/// "Unlinked records"); the move of the tree where it has a keyed
/// child, which names a host that hosts no Merk (`transactions.md`,
/// MV3); and the dump where the tree has records and a keyed child
/// (`engine.md`, "a Merk under the prefix of a tree that keeps its data
/// flat").
#[test]
fn a_tree_of_flat_records_with_keyed_children_is_acted_on_as_on_rocksdb() {
    let nothing = [false, true].map(|records| (Beneath::Nothing, records, false));
    let beneath = [
        Beneath::TwoChildren,
        Beneath::AChildDeleted,
        Beneath::AChildTree,
    ];
    let mut states = nothing.to_vec();
    for beneath in beneath {
        for (records, committed) in [(false, false), (false, true), (true, false), (true, true)] {
            states.push((beneath, records, committed));
        }
    }
    let only = setting("KEEPS_NOTHING_GROVE_VERSION", 0) as usize;
    let mut wrong: Vec<String> = Vec::new();
    // How many cases showed each named difference, and how many ran.
    let (mut kept, mut unlinked_host, mut move_host, mut dump, mut ran) = (0, 0, 0, 0, 0);
    let (mut cleared, mut moved, mut dumped) = (0, 0, 0);
    // How many cases the writer refused at the second child beside a
    // child tree.
    let mut refused_beside = 0;
    let mut dumps_beside = 0;
    for (number, version) in grovedb_version::version::GROVE_VERSIONS.iter().enumerate() {
        if only != 0 && only != number + 1 {
            continue;
        }
        for (state, (beneath, records, committed)) in states.iter().copied().enumerate() {
            for (which, act) in ACTS.into_iter().enumerate() {
                let case = Acted {
                    kind: FlatKind::ALL[(number + state + which) % FlatKind::ALL.len()],
                    records,
                    beneath,
                    committed,
                    act,
                };
                let named = format!("grove version {}, {case:?}", number + 1);
                let scratch = tempfile::tempdir().expect("a directory");
                let rocks = Rocks::open_with_engine(scratch.path().join("rocksdb"));
                let wanted = acted_on(&rocks.expect("a database on RocksDB"), case, version);
                let today =
                    LigninEngine::open_with(scratch.path().join("today"), &Options::default());
                let today: Grove = GroveDb::from_engine(today.expect("a database"));
                let of_today = acted_on(&today, case, version);
                drop(today);
                let unkept = scratch.path().join("unkept");
                let unkept = open_keeping_nothing(unkept, &Options::default());
                let unkept: Grove = GroveDb::from_engine(unkept.expect("a database"));
                let got = acted_on(&unkept, case, version);
                ran += 1;
                assert_eq!(got.len(), wanted.len(), "{named}");
                assert_eq!(of_today.len(), wanted.len(), "{named}");
                let taken = |call: &str| {
                    let answered = wanted.iter().find(|(name, ..)| name == call);
                    answered.is_some_and(|(_, answer, _)| answer.starts_with("ok"))
                };
                // Whether the tree has a keyed child beneath it on
                // RocksDB, and whether the act removes the tree.
                let children = taken("a child") || taken("the tree with a child tree");
                let removes = matches!(act, Act::Dropped | Act::AnItemOver | Act::DeletedByABatch);
                let differing = |here: &[Call]| -> Vec<usize> {
                    let places = 0..wanted.len();
                    places.filter(|at| here[*at] != wanted[*at]).collect()
                };
                // The writer.
                let differs = differing(&got);
                let as_named = children
                    && removes
                    && differs
                        .iter()
                        .all(|at| kept_by_rocksdb(beneath, &wanted[*at], &got[*at]));
                // Over its pages the writer refuses the second child
                // beside a child tree on the grove versions that take
                // a keyed child, with the words of today's engine:
                // counted by itself, and held to its number below.
                let beside = beneath == Beneath::AChildTree
                    && number < 3
                    && differs.first().is_some_and(|at| {
                        let (call, answer, _) = &got[*at];
                        call == "a second child"
                            && answer.contains("that its tree does not reach hosts a Merk")
                    });
                refused_beside += usize::from(beside);
                if beside {
                    // The child is not there afterwards: what the writer
                    // answers from there on is what today's engine
                    // answers, which refuses the same call. The dump of
                    // the tree is not held to it: there today's engine
                    // differs by itself.
                    let dump = |at: usize| act == Act::Dumped && wanted[at].0 == "the act";
                    let apart = (0..got.len()).find(|at| got[*at] != of_today[*at] && !dump(*at));
                    if let Some(at) = apart {
                        wrong.push(format!(
                            "{named}: after its refusal of the second child the writer answers `{}` \
                             otherwise than today's engine:\n  today's engine: {} {}\n  the writer: \
                             {} {}",
                            got[at].0, of_today[at].1, of_today[at].2, got[at].1, got[at].2
                        ));
                    }
                    dumps_beside += usize::from(got != of_today);
                }
                if !differs.is_empty() && !as_named && !beside {
                    let at = differs[0];
                    wrong.push(format!(
                        "{named}: the writer differs in {} calls, first in `{}`:\n  RocksDB: {} {}\n  \
                         the writer: {} {}",
                        differs.len(),
                        wanted[at].0,
                        wanted[at].1,
                        wanted[at].2,
                        got[at].1,
                        got[at].2
                    ));
                }
                kept += usize::from(!differs.is_empty() && as_named);
                if children && taken("the act") {
                    cleared += usize::from(act == Act::Cleared);
                    moved += usize::from(act == Act::Moved);
                    dumped += usize::from(act == Act::Dumped);
                }
                // Today's engine: as RocksDB, as the writer where the
                // tree was removed with children beneath it, or with
                // one of its three named calls first.
                let differs = differing(&of_today);
                let first = differs
                    .first()
                    .map(|at| (&of_today[*at].0, &of_today[*at].1));
                let said = |call: &str, words: &str| {
                    first.is_some_and(|(name, answer)| name == call && answer.contains(words))
                };
                let right = if differs.is_empty() || (children && removes && of_today == got) {
                    true
                } else if said(
                    "a second child",
                    "that its tree does not reach hosts a Merk",
                ) {
                    unlinked_host += 1;
                    beneath == Beneath::AChildTree
                } else if said("the act", "is moved to a host it cannot have") {
                    move_host += 1;
                    children && act == Act::Moved
                } else if children && act == Act::Dumped && records {
                    dump += 1;
                    differs.iter().all(|at| of_today[*at].0 == "the act")
                } else {
                    false
                };
                if !right {
                    let at = differs[0];
                    wrong.push(format!(
                        "{named}: today's engine differs in {} calls, first in `{}`:\n  RocksDB: \
                         {} {}\n  today's engine: {} {}",
                        differs.len(),
                        wanted[at].0,
                        wanted[at].1,
                        wanted[at].2,
                        of_today[at].1,
                        of_today[at].2
                    ));
                }
            }
        }
    }
    println!(
        "{ran} cases; with children beneath: {cleared} cleared, {moved} moved, {dumped} dumped as \
         on RocksDB; {kept} with reads of what RocksDB kept under a removed tree; today's engine: \
         {unlinked_host} refuse the second child beside a child tree, {move_host} the move, \
         {dump} differ in the dump; the writer: {refused_beside} refuse the second child beside a \
         child tree"
    );
    assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
    if only == 0 {
        // RocksDB takes the second child beside a child tree, and the
        // writer took it while no pages were made of its commits. Over
        // pages that are made of them it refuses the call by name, in
        // these cases and in no other: a Merk that no element hosts has
        // its entry among the namespaces, and those pages keep none
        // yet. The count goes to zero with that entry.
        assert_eq!(
            refused_beside, 84,
            "the writer's refusals of a second child beside a child tree"
        );
        // Of those cases, the ones whose dump the writer answers
        // otherwise than today's engine.
        assert_eq!(
            dumps_beside, 9,
            "the dumps after the writer's refusal that are not today's engine's"
        );
        assert!(ran >= 490, "the cases: {ran}");
        for (count, what) in [
            (cleared, "a clear with children beneath"),
            (moved, "a move with children beneath"),
            (dumped, "a dump with children beneath"),
            (kept, "reads of what RocksDB kept under a removed tree"),
            (
                unlinked_host,
                "today's refusal of a child beside a child tree",
            ),
            (move_host, "today's refusal of the move"),
            (dump, "today's dump of records with a keyed child"),
        ] {
            assert!(count > 0, "no case showed {what}");
        }
    }
}

/// The call that moves a tree which keeps flat records and has a keyed
/// child.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Moves {
    /// A batch in the transaction that made the tree.
    InItsTransaction,
    /// A batch in a transaction, after a commit.
    Committed,
    /// A batch with no transaction.
    NoTransaction,
    /// A batch in which a second such tree takes its key.
    Swapped,
    /// A batch in which a tree whose data is a Merk takes its key.
    SwappedWithATree,
    /// A batch that inserts an item beside the move.
    BesideAnInsert,
    /// The operations without batching.
    WithoutBatching,
    /// A batch, after a delete of the second child, which is answered
    /// as the grove version answers it.
    AChildDeleted,
    /// Not the tree itself: the tree above it is moved.
    TheTreeAbove,
    /// A batch whose target holds a tree: no engine takes it.
    OntoATree,
}

const MOVES: [Moves; 10] = [
    Moves::InItsTransaction,
    Moves::Committed,
    Moves::NoTransaction,
    Moves::Swapped,
    Moves::SwappedWithATree,
    Moves::BesideAnInsert,
    Moves::WithoutBatching,
    Moves::AChildDeleted,
    Moves::TheTreeAbove,
    Moves::OntoATree,
];

/// The history of [`Moves`] on one engine: the tree `f` of `kind` with
/// two keyed children and an appended value, under `h` or under a tree
/// `p` of `h`; reads at every path of the history; the act; the same
/// reads; a child and an append at the tree's first path; a commit; and
/// the reads again. Every call with its answer and its cost.
fn moved_by<E: Engine>(
    db: &GroveDb<E>,
    kind: FlatKind,
    case: Moves,
    version: &GroveVersion,
) -> Vec<Call> {
    use grovedb::{batch::QualifiedGroveDbOp, Element};

    const TOP: &[&[u8]] = &[b"h"];
    const IN_F: &[&[u8]] = &[b"h", b"f"];
    const IN_G: &[&[u8]] = &[b"h", b"g"];
    const IN_P: &[&[u8]] = &[b"h", b"p"];
    const IN_PF: &[&[u8]] = &[b"h", b"p", b"f"];
    const IN_QF: &[&[u8]] = &[b"h", b"q", b"f"];
    let at = |path: &[&[u8]]| -> Vec<Vec<u8>> { path.iter().map(|part| part.to_vec()).collect() };
    let item = |n: u8| Element::new_item(vec![n; 12 + usize::from(n)]);
    let mut said: Vec<Call> = Vec::new();
    let mut transaction = db.start_transaction();
    macro_rules! call {
        ($what:expr, $call:expr) => {{
            let got = $call;
            let answer = match &got.value {
                Ok(value) => format!("ok {value:?}"),
                Err(error) => format!("refused: {error:?}").replace("lignindb: ", ""),
            };
            said.push(($what.to_string(), answer, format!("{:?}", got.cost)));
        }};
    }
    macro_rules! commit {
        ($what:expr) => {{
            let answer = match db.commit_transaction(transaction).unwrap() {
                Ok(()) => "ok".to_owned(),
                Err(error) => format!("refused: {error:?}"),
            };
            said.push(($what.to_string(), answer, String::new()));
            transaction = db.start_transaction();
        }};
    }
    macro_rules! append {
        ($what:expr, $above:expr, $n:expr) => {{
            let (value, through) = (vec![$n; 20], Some(&transaction));
            match kind {
                FlatKind::Mmr => call!(
                    $what,
                    db.mmr_tree_append($above, b"f", value, through, version)
                ),
                FlatKind::Bulk => {
                    call!($what, db.bulk_append($above, b"f", value, through, version))
                }
                FlatKind::Dense => call!(
                    $what,
                    db.dense_tree_insert($above, b"f", value, through, version)
                ),
            }
        }};
    }
    macro_rules! looks {
        ($phase:expr) => {{
            let through = Some(&transaction);
            for (name, tree) in [("f", IN_F), ("g", IN_G), ("p/f", IN_PF), ("q/f", IN_QF)] {
                for key in [&b"a"[..], b"ac", b"z"] {
                    let key_name = String::from_utf8_lossy(key).into_owned();
                    call!(
                        format!("{}: has_raw {name}/{key_name}", $phase),
                        db.has_raw(tree, key, through, version)
                    );
                }
            }
            for key in [&b"f"[..], b"g", b"p", b"q", b"x"] {
                let name = String::from_utf8_lossy(key).into_owned();
                call!(
                    format!("{}: get h/{name}", $phase),
                    db.get(TOP, key, through, version)
                );
            }
            call!(format!("{}: root", $phase), db.root_hash(through, version));
        }};
    }
    let nowhere: &[&[u8]] = &[];
    let tree = Element::empty_tree();
    call!(
        "h",
        db.insert(
            nowhere,
            b"h",
            tree.clone(),
            None,
            Some(&transaction),
            version
        )
    );
    let (above, in_tree) = match case {
        Moves::TheTreeAbove => {
            call!(
                "p",
                db.insert(TOP, b"p", tree.clone(), None, Some(&transaction), version)
            );
            (IN_P, IN_PF)
        }
        _ => (TOP, IN_F),
    };
    call!(
        "f",
        db.insert(above, b"f", kind.empty(), None, Some(&transaction), version)
    );
    call!(
        "f/a",
        db.insert(in_tree, b"a", item(1), None, Some(&transaction), version)
    );
    call!(
        "f/ac",
        db.insert(in_tree, b"ac", item(2), None, Some(&transaction), version)
    );
    append!("an append", above, 7);
    match case {
        Moves::Swapped | Moves::SwappedWithATree | Moves::OntoATree => {
            let other = match case {
                Moves::SwappedWithATree => tree.clone(),
                _ => kind.empty(),
            };
            call!(
                "g",
                db.insert(TOP, b"g", other, None, Some(&transaction), version)
            );
            if case != Moves::OntoATree {
                call!(
                    "g/a",
                    db.insert(IN_G, b"a", item(3), None, Some(&transaction), version)
                );
            }
        }
        Moves::AChildDeleted => call!(
            "the delete of f/ac",
            db.delete(IN_F, b"ac", None, Some(&transaction), version)
        ),
        _ => {}
    }
    if case != Moves::InItsTransaction {
        commit!("the commit of the tree");
    }
    looks!("before");
    let moved =
        |from: &[u8], to: &[u8]| QualifiedGroveDbOp::move_op(at(TOP), from.to_vec(), to.to_vec());
    match case {
        Moves::NoTransaction => {
            drop(transaction);
            call!(
                "the act",
                db.apply_batch(vec![moved(b"f", b"g")], None, None, version)
            );
            transaction = db.start_transaction();
        }
        Moves::TheTreeAbove => call!(
            "the act",
            db.apply_batch(vec![moved(b"p", b"q")], None, Some(&transaction), version)
        ),
        Moves::Swapped | Moves::SwappedWithATree => {
            let ops = vec![moved(b"f", b"g"), moved(b"g", b"f")];
            call!(
                "the act",
                db.apply_batch(ops, None, Some(&transaction), version)
            );
        }
        Moves::BesideAnInsert => {
            let insert = QualifiedGroveDbOp::insert_or_replace_op(at(TOP), b"x".to_vec(), item(4));
            let ops = vec![insert, moved(b"f", b"g")];
            call!(
                "the act",
                db.apply_batch(ops, None, Some(&transaction), version)
            );
        }
        Moves::WithoutBatching => {
            let ops = vec![moved(b"f", b"g")];
            call!(
                "the act",
                db.apply_operations_without_batching(ops, None, Some(&transaction), version)
            );
        }
        _ => call!(
            "the act",
            db.apply_batch(vec![moved(b"f", b"g")], None, Some(&transaction), version)
        ),
    }
    looks!("after");
    call!(
        "later: a child",
        db.insert(in_tree, b"z", item(7), None, Some(&transaction), version)
    );
    append!("later: an append", above, 9);
    commit!("the last commit");
    looks!("committed");
    drop(transaction);
    said
}

/// Runs [`moved_by`] on RocksDB for every call of [`Moves`], on the
/// grove versions that take a move and for each kind of tree that keeps
/// flat records, and gives `held` the case, a directory for a second
/// engine and what RocksDB answered. RocksDB takes every write before
/// the act but the delete of a child, and the act but where its target
/// holds a tree. Returns how many cases ran.
fn every_call_that_moves(
    mut held: impl FnMut(&str, FlatKind, Moves, &GroveVersion, &Path, &[Call]),
) -> usize {
    let takes_moves =
        |version: &GroveVersion| version.grovedb_versions.apply_batch.move_element >= 1;
    let mut ran = 0;
    for (number, version) in grovedb_version::version::GROVE_VERSIONS.iter().enumerate() {
        if !takes_moves(version) {
            continue;
        }
        for kind in FlatKind::ALL {
            for case in MOVES {
                let named = format!("grove version {}, {kind:?}, {case:?}", number + 1);
                let scratch = tempfile::tempdir().expect("a directory");
                let rocks = Rocks::open_with_engine(scratch.path().join("rocksdb"));
                let wanted = moved_by(&rocks.expect("a database on RocksDB"), kind, case, version);
                let made = wanted.iter().position(|(call, ..)| call == "the act");
                let made = made.expect("the act");
                for call in &wanted[..made] {
                    let its_own = call.0.starts_with("before: ") || call.0 == "the delete of f/ac";
                    assert!(
                        its_own || call.1.starts_with("ok"),
                        "{named}: RocksDB: {call:?}"
                    );
                }
                let act = &wanted[made].1;
                let moves = case != Moves::OntoATree;
                assert_eq!(act.starts_with("ok"), moves, "{named}: RocksDB: {act}");
                held(&named, kind, case, version, scratch.path(), &wanted);
                ran += 1;
            }
        }
    }
    ran
}

/// A tree that keeps flat records and has a keyed child is moved by
/// every call that moves a tree: a batch in the transaction that made
/// it, after a commit and with no transaction, a batch in which a tree
/// of either kind takes its key, a batch with an insert beside the
/// move, the operations without batching, and a batch after a delete
/// of a child. Beside them the move of the tree above it, and a move
/// onto a key that holds a tree. The writer answers and is charged as
/// RocksDB in every call of [`moved_by`].
#[test]
fn a_tree_of_flat_records_with_a_keyed_child_is_moved_as_on_rocksdb_by_every_call_that_moves() {
    let ran = every_call_that_moves(|named, kind, case, version, scratch, wanted| {
        let unkept = open_keeping_nothing(scratch.join("unkept"), &Options::default());
        let unkept: Grove = GroveDb::from_engine(unkept.expect("a database"));
        let got = moved_by(&unkept, kind, case, version);
        assert_eq!(got.len(), wanted.len(), "{named}");
        for (got, wanted) in got.iter().zip(wanted) {
            assert_eq!(got, wanted, "{named}");
        }
    });
    assert!(
        ran >= 60,
        "the cases on the grove versions that take a move: {ran}"
    );
}

/// Today's engine does not move a tree that keeps flat records and has
/// a keyed child (`engine.md`, "Moving a subtree on LigninDB"). Each of
/// the eight calls of [`Moves`] that move the tree itself is refused
/// with the words of the batch's refusal, and nothing of the batch is
/// kept: every read through the transaction answers and is charged
/// after the refusal as before it, a child and an append at the tree's
/// path are taken, the transaction commits with the tree and its
/// children at the first path, and the close of a debug build finds
/// nothing. Up to the act every call is RocksDB's. The move of the tree
/// above such a tree, and a move onto a key that holds a tree, are
/// RocksDB's in every call.
#[test]
fn todays_engine_moves_no_tree_of_flat_records_with_a_keyed_child_and_keeps_nothing_of_the_batch() {
    let mut refused = 0;
    let ran = every_call_that_moves(|named, kind, case, version, scratch, wanted| {
        let today = LigninEngine::open_with(scratch.join("today"), &Options::default());
        let today: Grove = GroveDb::from_engine(today.expect("a database"));
        let got = moved_by(&today, kind, case, version);
        drop(today);
        assert_eq!(got.len(), wanted.len(), "{named}");
        if matches!(case, Moves::TheTreeAbove | Moves::OntoATree) {
            for (got, wanted) in got.iter().zip(wanted) {
                assert_eq!(got, wanted, "{named}");
            }
            return;
        }
        let answer_of = |name: &str| -> &str {
            let found = got.iter().find(|(call, ..)| call == name);
            &found.unwrap_or_else(|| panic!("{named}: no call {name}")).1
        };
        let made = wanted.iter().position(|(call, ..)| call == "the act");
        let made = made.expect("the act");
        assert_eq!(got[..made], wanted[..made], "{named}: before the act");
        let act = answer_of("the act");
        assert!(
            act.starts_with("refused") && act.contains("is moved to a host it cannot have"),
            "{named}: {act}"
        );
        let reads = |phase: &str| -> Vec<Call> {
            let of_phase = got.iter().filter(|(call, ..)| call.starts_with(phase));
            of_phase
                .map(|(call, answer, cost)| {
                    (call[phase.len()..].to_owned(), answer.clone(), cost.clone())
                })
                .collect()
        };
        let (before, after) = (reads("before: "), reads("after: "));
        assert_eq!(before.len(), 18, "{named}");
        assert_eq!(after, before, "{named}: the reads after the refused move");
        for call in ["later: a child", "later: an append", "the last commit"] {
            let answer = answer_of(call);
            assert!(answer.starts_with("ok"), "{named}: {call}: {answer}");
        }
        for call in ["committed: has_raw f/a", "committed: has_raw f/z"] {
            assert_eq!(answer_of(call), "ok true", "{named}: {call}");
        }
        refused += 1;
    });
    assert!(
        ran >= 60,
        "the cases on the grove versions that take a move: {ran}"
    );
    assert_eq!(refused * 10, ran * 8, "the cases that are refused");
}

/// How a keyed child and the append that writes a record under the
/// child's key come.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Together {
    /// In one batch that names the child first.
    OneBatchChildFirst,
    /// In one batch that names the append first.
    OneBatchAppendFirst,
    /// In two calls, the child first.
    ChildThenAppend,
    /// In two calls, the append first.
    AppendThenChild,
}

const TOGETHER: [Together; 4] = [
    Together::OneBatchChildFirst,
    Together::OneBatchAppendFirst,
    Together::ChildThenAppend,
    Together::AppendThenChild,
];

/// The history of [`Together`] on one engine: the tree `f` of `kind`,
/// an MMR tree or a dense tree, with `earlier` values appended; reads;
/// a keyed child under the key of the first record that the next
/// append writes, and that append; the reads; another append; a commit;
/// and the reads again. The reads are of the key, of the tree's element
/// and of the tree by its typed calls. Every call with its answer and
/// its cost.
fn child_and_append<E: Engine>(
    db: &GroveDb<E>,
    kind: FlatKind,
    order: Together,
    (earlier, committed): (u8, bool),
    version: &GroveVersion,
) -> Vec<Call> {
    use grovedb::{batch::QualifiedGroveDbOp, Element};

    const TOP: &[&[u8]] = &[b"h"];
    const IN_F: &[&[u8]] = &[b"h", b"f"];
    let at = |path: &[&[u8]]| -> Vec<Vec<u8>> { path.iter().map(|part| part.to_vec()).collect() };
    // The key of the first record that the next append writes: the
    // position of the next leaf of an MMR, with the first bit set, and
    // the position of the next value of a dense tree.
    let key: Vec<u8> = match kind {
        FlatKind::Mmr => {
            let position: u64 = match earlier {
                0 => 0,
                3 => 4,
                _ => unreachable!("the leaves before: none or three"),
            };
            ((1u64 << 63) | position).to_be_bytes().to_vec()
        }
        FlatKind::Dense => u16::from(earlier).to_be_bytes().to_vec(),
        FlatKind::Bulk => unreachable!("an MMR tree or a dense tree"),
    };
    let mut said: Vec<Call> = Vec::new();
    let mut transaction = db.start_transaction();
    macro_rules! call {
        ($what:expr, $call:expr) => {{
            let got = $call;
            let answer = match &got.value {
                Ok(value) => format!("ok {value:?}"),
                Err(error) => format!("refused: {error:?}").replace("lignindb: ", ""),
            };
            said.push(($what.to_string(), answer, format!("{:?}", got.cost)));
        }};
    }
    macro_rules! commit {
        ($what:expr) => {{
            let answer = match db.commit_transaction(transaction).unwrap() {
                Ok(()) => "ok".to_owned(),
                Err(error) => format!("refused: {error:?}"),
            };
            said.push(($what.to_string(), answer, String::new()));
            transaction = db.start_transaction();
        }};
    }
    macro_rules! append {
        ($what:expr, $n:expr) => {{
            let (value, through) = (vec![$n; 20], Some(&transaction));
            match kind {
                FlatKind::Mmr => call!(
                    $what,
                    db.mmr_tree_append(TOP, b"f", value, through, version)
                ),
                _ => call!(
                    $what,
                    db.dense_tree_insert(TOP, b"f", value, through, version)
                ),
            }
        }};
    }
    macro_rules! looks {
        ($phase:expr) => {{
            let through = Some(&transaction);
            call!(
                format!("{}: has_raw", $phase),
                db.has_raw(IN_F, &key, through, version)
            );
            call!(
                format!("{}: get", $phase),
                db.get(IN_F, &key, through, version)
            );
            call!(
                format!("{}: get f", $phase),
                db.get(TOP, b"f", through, version)
            );
            match kind {
                FlatKind::Mmr => {
                    call!(
                        format!("{}: count", $phase),
                        db.mmr_tree_leaf_count(TOP, b"f", through, version)
                    );
                    for leaf in 0..=u64::from(earlier) + 1 {
                        call!(
                            format!("{}: value {leaf}", $phase),
                            db.mmr_tree_get_value(TOP, b"f", leaf, through, version)
                        );
                    }
                    call!(
                        format!("{}: root of the tree", $phase),
                        db.mmr_tree_root_hash(TOP, b"f", through, version)
                    );
                }
                _ => {
                    call!(
                        format!("{}: count", $phase),
                        db.dense_tree_count(TOP, b"f", through, version)
                    );
                    for place in 0..=u16::from(earlier) + 1 {
                        call!(
                            format!("{}: value {place}", $phase),
                            db.dense_tree_get(TOP, b"f", place, through, version)
                        );
                    }
                    call!(
                        format!("{}: root of the tree", $phase),
                        db.dense_tree_root_hash(TOP, b"f", through, version)
                    );
                }
            }
            call!(format!("{}: root", $phase), db.root_hash(through, version));
        }};
    }
    let nowhere: &[&[u8]] = &[];
    call!(
        "h",
        db.insert(
            nowhere,
            b"h",
            Element::empty_tree(),
            None,
            Some(&transaction),
            version
        )
    );
    call!(
        "f",
        db.insert(TOP, b"f", kind.empty(), None, Some(&transaction), version)
    );
    for n in 0..earlier {
        append!("an earlier append", 40 + n);
    }
    if committed {
        commit!("the commit of the tree");
    }
    looks!("before");
    let child = || {
        QualifiedGroveDbOp::insert_or_replace_op(at(IN_F), key.clone(), {
            Element::new_item(b"a keyed child".to_vec())
        })
    };
    let appended = || match kind {
        FlatKind::Mmr => QualifiedGroveDbOp::mmr_tree_append_op(at(IN_F), vec![7; 20]),
        _ => QualifiedGroveDbOp::dense_tree_insert_op(at(IN_F), vec![7; 20]),
    };
    match order {
        Together::OneBatchChildFirst | Together::OneBatchAppendFirst => {
            let mut ops = vec![child(), appended()];
            if order == Together::OneBatchAppendFirst {
                ops.reverse();
            }
            call!(
                "the batch",
                db.apply_batch(ops, None, Some(&transaction), version)
            );
        }
        Together::ChildThenAppend => {
            call!(
                "the child",
                db.apply_batch(vec![child()], None, Some(&transaction), version)
            );
            append!("the append", 7);
        }
        Together::AppendThenChild => {
            append!("the append", 7);
            call!(
                "the child",
                db.apply_batch(vec![child()], None, Some(&transaction), version)
            );
        }
    }
    looks!("after");
    append!("a later append", 9);
    looks!("again");
    commit!("the last commit");
    looks!("committed");
    drop(transaction);
    said
}

/// A keyed child goes under the key of the first record that the next
/// append to its tree writes, and that append is made: in one batch,
/// which names the child or the append first, and in two calls in both
/// orders. The key holds one record, the one that RocksDB has there:
/// where one batch brings both and is taken, the child's node, which
/// GroveDB writes after the records of the append. With no value in the
/// tree and with three, in the transaction that made the tree and after
/// a commit, on every grove version, under an MMR tree and a dense
/// tree. The writer answers and is charged as RocksDB in every call of
/// [`child_and_append`], the typed reads of the tree that find the
/// child's node where a record of the tree stood among them.
#[test]
fn a_child_under_the_key_that_an_append_writes_stands_as_on_rocksdb_in_one_batch_and_in_two() {
    let (mut ran, mut in_one_batch) = (0, 0);
    for (number, version) in grovedb_version::version::GROVE_VERSIONS.iter().enumerate() {
        for kind in [FlatKind::Mmr, FlatKind::Dense] {
            for order in TOGETHER {
                for before in [(0, false), (0, true), (3, false), (3, true)] {
                    let named = format!(
                        "grove version {}, {kind:?}, {order:?}, {} values before, committed {}",
                        number + 1,
                        before.0,
                        before.1
                    );
                    let scratch = tempfile::tempdir().expect("a directory");
                    let rocks = Rocks::open_with_engine(scratch.path().join("rocksdb"));
                    let rocks = rocks.expect("a database on RocksDB");
                    let wanted = child_and_append(&rocks, kind, order, before, version);
                    let unkept = scratch.path().join("unkept");
                    let unkept = open_keeping_nothing(unkept, &Options::default());
                    let unkept: Grove = GroveDb::from_engine(unkept.expect("a database"));
                    let got = child_and_append(&unkept, kind, order, before, version);
                    assert_eq!(got.len(), wanted.len(), "{named}");
                    for (got, wanted) in got.iter().zip(&wanted) {
                        assert_eq!(got, wanted, "{named}");
                    }
                    ran += 1;
                    let answer_of = |name: &str| -> Option<&str> {
                        let found = wanted.iter().find(|(call, ..)| call == name);
                        found.map(|(_, answer, _)| answer.as_str())
                    };
                    if answer_of("the batch").is_some_and(|answer| answer.starts_with("ok")) {
                        // The node stands: it is found by its key.
                        assert_eq!(answer_of("after: has_raw"), Some("ok true"), "{named}");
                        in_one_batch += 1;
                    }
                }
            }
        }
    }
    assert!(ran >= 160, "the cases: {ran}");
    assert!(
        in_one_batch > 0,
        "no grove version took the child and the append in one batch"
    );
}

/// The history of a dump and a load in the transaction that makes
/// keyed children under a tree that keeps flat records and holds no
/// record of its own: at each stage the tree is dumped through the
/// transaction and a dump of the empty tree is loaded into it. Both ask
/// the data keyspace of the subtree whether it holds a record, through
/// a cursor of the writing transaction. Then the same after the commit.
/// Every call with its answer, and the stream of each dump by its
/// length and a digest.
fn dumped_and_loaded<E: Engine>(
    db: &GroveDb<E>,
    kind: FlatKind,
    version: &GroveVersion,
) -> Vec<Call> {
    use grovedb::Element;

    const TOP: &[&[u8]] = &[b"top"];
    const IN_TREE: &[&[u8]] = &[b"top", b"fed"];
    let nowhere: &[&[u8]] = &[];
    let mut said: Vec<Call> = Vec::new();
    let answered = |answer: String| answer.replace("lignindb: ", "");
    let made = [
        db.insert(nowhere, b"top", Element::empty_tree(), None, None, version),
        db.insert(TOP, b"fed", kind.empty(), None, None, version),
    ];
    for made in made {
        made.unwrap().expect("a tree");
    }
    macro_rules! dumped {
        ($stage:expr, $through:expr) => {{
            let mut out = Vec::new();
            let answer = match db.dump_subtree(TOP, b"fed", &mut out, $through, version) {
                Ok(dump) => format!("ok {dump:?}"),
                Err(error) => format!("refused: {error}"),
            };
            let digest = out.iter().fold(0xcbf2_9ce4_8422_2325_u64, |digest, byte| {
                (digest ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
            });
            let stream = format!("{} bytes, digest {digest:016x}", out.len());
            said.push((format!("{}: dump", $stage), answered(answer), stream));
            out
        }};
    }
    macro_rules! loaded {
        ($stage:expr, $dump:expr, $through:expr) => {{
            let dump: &[u8] = $dump;
            let answer = match db.load_subtree(TOP, b"fed", dump, $through, version) {
                Ok(loaded) => format!("ok {loaded:?}"),
                Err(error) => format!("refused: {error}"),
            };
            said.push((format!("{}: load", $stage), answered(answer), String::new()));
        }};
    }
    macro_rules! put {
        ($key:expr, $n:expr, $through:expr) => {{
            let (key, n): (&[u8], u8) = ($key, $n);
            let item = Element::new_item(vec![n; 8 + 7 * usize::from(n % 5)]);
            let got = db.insert(IN_TREE, key, item, None, $through, version);
            let answer = answered(format!("{:?}", got.value));
            said.push((format!("insert {key:?}"), answer, format!("{:?}", got.cost)));
        }};
    }
    macro_rules! delete {
        ($key:expr, $through:expr) => {{
            let key: &[u8] = $key;
            let got = db.delete(IN_TREE, key, None, $through, version);
            let answer = answered(format!("{:?}", got.value));
            said.push((format!("delete {key:?}"), answer, format!("{:?}", got.cost)));
        }};
    }
    macro_rules! looks {
        ($stage:expr, $through:expr) => {{
            let [nodes, records] = cursors_every_way(db, $through, IN_TREE, &[]);
            let shown = format!("{:?}", (nodes.0, nodes.1));
            let name = format!("{}: the cursor of the nodes", $stage);
            said.push((name, shown, String::new()));
            let shown = format!("{:?}", (records.0, records.1));
            let name = format!("{}: the cursor of the records", $stage);
            said.push((name, shown, String::new()));
            let root = db.root_hash($through, version);
            let answer = answered(format!("{:?}", root.value));
            said.push((
                format!("{}: root", $stage),
                answer,
                format!("{:?}", root.cost),
            ));
        }};
    }
    let empty = dumped!("empty", None);
    {
        let transaction = db.start_transaction();
        let own = Some(&transaction);
        dumped!("nothing yet", own);
        put!(b"a", 1, own);
        dumped!("one child", own);
        loaded!("over one child", &empty, own);
        put!(b"ac", 2, own);
        dumped!("two children", own);
        loaded!("over two children", &empty, own);
        delete!(b"ac", own);
        dumped!("the one that was left", own);
        loaded!("over the one that was left", &empty, own);
        delete!(b"a", own);
        dumped!("none again", own);
        loaded!("over none", &empty, own);
        dumped!("loaded", own);
        put!(b"b", 3, own);
        put!(b"c", 4, own);
        looks!("before the commit", own);
        dumped!("before the commit", own);
        let committed = db.commit_transaction(transaction).unwrap();
        said.push(("commit".to_owned(), format!("{committed:?}"), String::new()));
    }
    dumped!("committed", None);
    loaded!("over the committed", &empty, None);
    looks!("committed", None);
    said
}

/// Keyed children under a tree that keeps flat records and holds no
/// record of its own, dumped and loaded in the transaction that makes
/// them and after its commit: every call of [`dumped_and_loaded`] is
/// answered on the writer as on RocksDB, with the stream of each dump,
/// what both cursors of the subtree show, the root hashes and the
/// costs. The data keyspace of such a tree holds the nodes of its
/// children, which is a record under a key for whoever asks: a dump is
/// refused where the element counts nothing and the keyspace holds a
/// record, and a load is refused into a subtree that holds one. On
/// every grove version, for each kind of such a tree.
///
/// Today's engine answers the dumps, the loads, the inserts, the
/// deletes and the root hashes as RocksDB does. Its cursor of the
/// records is not held here: in its own transaction it stands on the
/// key of a node and gives no value (`engine.md`, "a Merk under the
/// prefix of a tree that keeps its data flat").
#[test]
fn keyed_children_are_dumped_and_loaded_in_their_transaction_as_on_rocksdb() {
    let mut refused = 0;
    for (number, version) in grovedb_version::version::GROVE_VERSIONS.iter().enumerate() {
        for kind in FlatKind::ALL {
            let named = format!("grove version {}, {kind:?}", number + 1);
            let scratch = tempfile::tempdir().expect("a directory");
            let rocks = Rocks::open_with_engine(scratch.path().join("rocksdb"));
            let wanted = dumped_and_loaded(&rocks.expect("a database on RocksDB"), kind, version);
            let unkept = scratch.path().join("unkept");
            let unkept = open_keeping_nothing(unkept, &Options::default());
            let unkept: Grove = GroveDb::from_engine(unkept.expect("a database"));
            let got = dumped_and_loaded(&unkept, kind, version);
            assert_eq!(got.len(), wanted.len(), "{named}");
            for (got, wanted) in got.iter().zip(&wanted) {
                assert_eq!(got, wanted, "{named}: the writer");
            }
            let today = LigninEngine::open_with(scratch.path().join("today"), &Options::default());
            let today: Grove = GroveDb::from_engine(today.expect("a database"));
            let of_today = dumped_and_loaded(&today, kind, version);
            assert_eq!(of_today.len(), wanted.len(), "{named}");
            for (of_today, wanted) in of_today.iter().zip(&wanted) {
                if !wanted.0.contains("the cursor of") {
                    assert_eq!(of_today, wanted, "{named}: today's engine");
                }
            }
            // The history is the one it says: with a child in the
            // keyspace the dump and the load are refused.
            let said = |call: &str| {
                let answered = wanted.iter().find(|(name, ..)| name == call);
                answered
                    .map(|(_, answer, _)| answer.clone())
                    .unwrap_or_default()
            };
            assert!(said("empty: dump").starts_with("ok"), "{named}");
            let dump = said("one child: dump");
            assert!(
                dump.contains("the element does not name what its subtree holds"),
                "{named}: {dump}"
            );
            let load = said("over one child: load");
            assert!(
                load.contains("the subtree holds a record"),
                "{named}: {load}"
            );
            refused += 1;
        }
    }
    assert_eq!(refused, 15, "every grove version and every kind");
}

/// What a history of the root does to the tree `f` under `h`, a tree
/// that keeps flat records, with its keyed children.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rooted {
    /// A clear of the tree.
    Clear,
    /// A clear, then an item put beside the tree's element.
    ClearThenBeside,
    /// The children deleted one by one.
    DeletedOneByOne,
    /// The children deleted by one batch.
    DeletedByABatch,
    /// A child under the key of the first record, then the append that
    /// writes that record.
    RecordOverTheRoot,
    /// The same, then a clear.
    RecordOverTheRootThenClear,
    /// A child and then one under the key of the first record, which is
    /// the root of the two: a handle of this Merk is opened with no
    /// root, so the node it puts last is the root. Then the append: the
    /// node of the root goes and the other node stays.
    RecordOverTheRootBesideAChild,
    /// The two children in the other order, so that the child beside
    /// the record's key is the root; then the append: a node goes that
    /// is not the root, and the root stays.
    RecordOverAChildBesideTheRoot,
}

const ROOTED: [Rooted; 8] = [
    Rooted::Clear,
    Rooted::ClearThenBeside,
    Rooted::DeletedOneByOne,
    Rooted::DeletedByABatch,
    Rooted::RecordOverTheRoot,
    Rooted::RecordOverTheRootThenClear,
    Rooted::RecordOverTheRootBesideAChild,
    Rooted::RecordOverAChildBesideTheRoot,
];

impl Rooted {
    /// Whether the act takes the node of the root of the tree's Merk
    /// and names no other.
    fn leaves_no_root(self) -> bool {
        !matches!(
            self,
            Self::DeletedOneByOne | Self::DeletedByABatch | Self::RecordOverAChildBesideTheRoot
        )
    }
}

/// Where a history of the root is looked at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Seen {
    /// In the transaction of the act.
    InItsTransaction,
    /// By a transaction that begins after the act is committed.
    AfterItsCommit,
    /// After two more commits, one of them beside the tree's element.
    AfterLaterCommits,
}

const ROOTED_TOP: &[&[u8]] = &[b"h"];
const ROOTED_IN_F: &[&[u8]] = &[b"h", b"f"];

/// The history of [`Rooted`] on one engine: the tree `f` under the
/// tree `h` with its keyed children, committed or not; the act; reads
/// of the children; the commit; the reads again; two more commits, a
/// tree at the top and an item beside the tree's element; and the
/// reads again. Every call with its answer and its cost, and `seen` at
/// each place where the root is looked at.
fn rooted_history<'db, E: Engine>(
    db: &'db GroveDb<E>,
    history: Rooted,
    committed: bool,
    version: &GroveVersion,
    seen: &mut dyn FnMut(Seen, In<'db, '_, E>),
) -> Vec<Call> {
    use grovedb::{batch::QualifiedGroveDbOp, operations::delete::ClearOptions, Element};

    let at = |path: &[&[u8]]| -> Vec<Vec<u8>> { path.iter().map(|part| part.to_vec()).collect() };
    let item = |n: u8| Element::new_item(vec![n; 12 + usize::from(n)]);
    let first_record = (1u64 << 63).to_be_bytes().to_vec();
    let no_path: &[&[u8]] = &[];
    let mut said: Vec<Call> = Vec::new();
    let mut transaction = db.start_transaction();
    macro_rules! call {
        ($what:expr, $call:expr) => {{
            let got = $call;
            let answer = match &got.value {
                Ok(value) => format!("ok {value:?}"),
                Err(error) => format!("refused: {error:?}").replace("lignindb: ", ""),
            };
            said.push(($what.to_string(), answer, format!("{:?}", got.cost)));
        }};
    }
    macro_rules! commit {
        ($what:expr) => {{
            let answer = match db.commit_transaction(transaction).unwrap() {
                Ok(()) => "ok".to_owned(),
                Err(error) => format!("refused: {error:?}"),
            };
            said.push(($what.to_string(), answer, String::new()));
            transaction = db.start_transaction();
        }};
    }
    macro_rules! append {
        ($what:expr) => {{
            let through = Some(&transaction);
            call!(
                $what,
                db.mmr_tree_append(ROOTED_TOP, b"f", vec![7; 20], through, version)
            );
        }};
    }
    macro_rules! clear {
        () => {{
            let options = ClearOptions {
                check_for_subtrees: false,
                allow_deleting_subtrees: true,
                trying_to_clear_with_subtrees_returns_error: false,
                ..Default::default()
            };
            let cleared = db.clear_subtree(ROOTED_IN_F, Some(options), Some(&transaction), version);
            let answer = match &cleared {
                Ok(cleared) => format!("ok {cleared}"),
                Err(error) => format!("refused: {error:?}").replace("lignindb: ", ""),
            };
            said.push(("ACT a clear".to_owned(), answer, String::new()));
        }};
    }
    macro_rules! child {
        ($what:expr, $key:expr, $n:expr) => {{
            let through = Some(&transaction);
            call!(
                $what,
                db.insert(ROOTED_IN_F, $key, item($n), None, through, version)
            );
        }};
    }
    macro_rules! looks {
        ($phase:expr) => {{
            let through = Some(&transaction);
            for key in [&b"a"[..], b"ac", &first_record] {
                call!(
                    format!("{}: has_raw {key:02x?}", $phase),
                    db.has_raw(ROOTED_IN_F, key, through, version)
                );
                call!(
                    format!("{}: get {key:02x?}", $phase),
                    db.get(ROOTED_IN_F, key, through, version)
                );
            }
            call!(
                format!("{}: get the tree", $phase),
                db.get(ROOTED_TOP, b"f", through, version)
            );
        }};
    }
    {
        let through = Some(&transaction);
        call!(
            "h",
            db.insert(no_path, b"h", Element::empty_tree(), None, through, version)
        );
        let tree = Element::empty_mmr_tree();
        call!(
            "f",
            db.insert(ROOTED_TOP, b"f", tree, None, through, version)
        );
    }
    match history {
        Rooted::RecordOverTheRoot | Rooted::RecordOverTheRootThenClear => {
            child!(
                "a child under the key of the first record",
                &first_record,
                1
            );
        }
        Rooted::RecordOverTheRootBesideAChild => {
            child!("a child", b"a", 2);
            child!(
                "a child under the key of the first record",
                &first_record,
                1
            );
        }
        Rooted::RecordOverAChildBesideTheRoot => {
            child!(
                "a child under the key of the first record",
                &first_record,
                1
            );
            child!("a child", b"a", 2);
        }
        _ => {
            child!("f/a", b"a", 1);
            child!("f/ac", b"ac", 2);
            append!("an append");
        }
    }
    if committed {
        commit!("the commit of the setup");
    }
    match history {
        Rooted::Clear => clear!(),
        Rooted::ClearThenBeside => {
            clear!();
            let through = Some(&transaction);
            call!(
                "ACT an item beside the host",
                db.insert(ROOTED_TOP, b"x", item(4), None, through, version)
            );
        }
        Rooted::DeletedOneByOne => {
            let through = Some(&transaction);
            call!(
                "ACT the delete of f/a",
                db.delete(ROOTED_IN_F, b"a", None, through, version)
            );
            call!(
                "ACT the delete of f/ac",
                db.delete(ROOTED_IN_F, b"ac", None, through, version)
            );
        }
        Rooted::DeletedByABatch => {
            let ops = vec![
                QualifiedGroveDbOp::delete_op(at(ROOTED_IN_F), b"a".to_vec()),
                QualifiedGroveDbOp::delete_op(at(ROOTED_IN_F), b"ac".to_vec()),
            ];
            let through = Some(&transaction);
            call!(
                "ACT a batch that deletes both",
                db.apply_batch(ops, None, through, version)
            );
        }
        Rooted::RecordOverTheRoot
        | Rooted::RecordOverTheRootBesideAChild
        | Rooted::RecordOverAChildBesideTheRoot => {
            append!("ACT the append over the child");
        }
        Rooted::RecordOverTheRootThenClear => {
            append!("ACT the append over the child");
            clear!();
        }
    }
    looks!("after the act");
    seen(Seen::InItsTransaction, Some(&transaction));
    commit!("the commit of the act");
    looks!("after its commit");
    seen(Seen::AfterItsCommit, None);
    {
        let through = Some(&transaction);
        call!(
            "a tree at the top",
            db.insert(no_path, b"z", Element::empty_tree(), None, through, version)
        );
    }
    commit!("the commit of that");
    {
        let through = Some(&transaction);
        call!(
            "an item beside the host, later",
            db.insert(ROOTED_TOP, b"y", item(5), None, through, version)
        );
    }
    commit!("the last commit");
    looks!("after later commits");
    seen(Seen::AfterLaterCommits, None);
    drop(transaction);
    said
}

/// What the writer that keeps nothing says of the root of the Merk at
/// `path`, to `through` or to a transaction that begins now.
fn said_of(db: &Grove, path: &[&[u8]], through: In<'_, '_>) -> Option<lignindb::writer::RootSaid> {
    let said = db.engine().unkept_said_of_root(path, through);
    said.expect("the writer that keeps nothing")
        .expect("an answer")
}

/// The root of the Merk of keyed children under a tree that keeps flat
/// records is what the Merk's own statement says, through every
/// history that takes the node of the root or leaves it: a clear, a
/// clear and a write beside the tree's element, the children deleted
/// one by one and by a batch, a flat record written over the node of
/// the root, alone, before a clear and beside a child that stays, and
/// a flat record written over a child beside the root. On
/// every grove version, with the tree committed before the act and in
/// the transaction of the act, every call answers and is charged as on
/// RocksDB, and the layer is asked in the transaction of the act, after
/// its commit and after two later commits:
///
/// - the statement names no key under which no node stands;
/// - where the act took the node of the root, the statement says that
///   the Merk has no root, whether or not GroveDB wrote the tree's
///   element with the act;
/// - the group of every commit keeps the rules of a group as far as the
///   writer states one, and is stated whole;
/// - the group of the act's commit states the Merk with no root in the
///   record of its host, also where the transaction wrote no key of the
///   host: the clear of grove versions 1 to 3 writes none, and its
///   commit brings the host.
#[test]
fn the_root_of_a_merk_under_a_tree_of_flat_records_is_what_its_statement_says() {
    use std::sync::atomic::Ordering::Relaxed;

    let only = setting("KEEPS_NOTHING_GROVE_VERSION", 0) as usize;
    // How many histories ran, in how many the act left the Merk with no
    // root, and in how many of those the commit brought the host.
    let (mut ran, mut rootless, mut brought) = (0, 0, 0);
    let mut wrong: Vec<String> = Vec::new();
    for (number, version) in grovedb_version::version::GROVE_VERSIONS.iter().enumerate() {
        if only != 0 && only != number + 1 {
            continue;
        }
        for history in ROOTED {
            for committed in [true, false] {
                let named = format!(
                    "grove version {}, {history:?}, committed {committed}",
                    number + 1
                );
                let scratch = tempfile::tempdir().expect("a directory");
                let rocks = Rocks::open_with_engine(scratch.path().join("rocksdb"));
                let rocks = rocks.expect("a database on RocksDB");
                let wanted = rooted_history(&rocks, history, committed, version, &mut |_, _| {});
                let unkept = scratch.path().join("unkept");
                let unkept = open_keeping_nothing(unkept, &Options::default());
                let unkept: Grove = GroveDb::from_engine(unkept.expect("a database"));
                let counts = unkept.engine().unkept_counts().expect("the writer");
                let mut looked = Vec::new();
                let mut seen = |at: Seen, through: In<'_, '_>| {
                    let group = unkept.engine().unkept_group_named().expect("the writer");
                    let brought = counts.hosts_brought.load(Relaxed);
                    let in_part = counts.groups_without_hosts.load(Relaxed);
                    looked.push((
                        at,
                        said_of(&unkept, ROOTED_IN_F, through),
                        group,
                        brought,
                        in_part,
                    ));
                };
                let got = rooted_history(&unkept, history, committed, version, &mut seen);
                unkept.engine().database().unchecked_at_close();
                ran += 1;
                for (rocks, here) in wanted.iter().zip(&got) {
                    if rocks != here {
                        wrong.push(format!("{named}: RocksDB {rocks:?}, the writer {here:?}"));
                    }
                }
                assert_eq!(wanted.len(), got.len(), "{named}");
                // The act is taken where its last call answered.
                let acted = (got.iter().rev())
                    .find(|(what, ..)| what.starts_with("ACT"))
                    .is_some_and(|(_, answer, _)| answer.starts_with("ok"));
                let no_root = acted && history.leaves_no_root();
                rootless += usize::from(no_root);
                let brought_before = looked[0].3;
                for (at, said, (group, in_part), brought_now, without_hosts) in &looked {
                    let place = format!("{named}, {at:?}");
                    let Some(said) = said else {
                        wrong.push(format!("{place}: nothing stands under the tree"));
                        continue;
                    };
                    if matches!(said.stated, Some(Some(_))) && said.node != Some(true) {
                        wrong.push(format!(
                            "{place}: the statement names a key with no node: {said:?}"
                        ));
                    }
                    if no_root && said.stated != Some(None) {
                        wrong.push(format!(
                            "{place}: the node of the root went, and the layer says {said:?}"
                        ));
                    }
                    if *without_hosts != 0 {
                        wrong.push(format!("{place}: a group left its host out"));
                    }
                    if *at == Seen::InItsTransaction {
                        continue;
                    }
                    let group = match group {
                        Ok(group) => group,
                        Err(fault) => {
                            wrong.push(format!("{place}: the group: {fault}"));
                            continue;
                        }
                    };
                    if *at != Seen::AfterItsCommit || !no_root || *in_part {
                        continue;
                    }
                    // The group of the act's commit states the Merk
                    // with no root in the record of its host.
                    if !group.hosted.iter().any(|(_, rooted, _)| !rooted) {
                        wrong.push(format!(
                            "{place}: the group names no Merk with no root: {group:?}"
                        ));
                    }
                    brought += usize::from(*brought_now > brought_before);
                }
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} differences:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    // Five of the eight acts take the node of the root, on every grove
    // version and with the tree committed or not. The clear of grove
    // versions 1 to 3 over a committed tree is the one act that writes
    // no key of the host.
    if only == 0 {
        assert_eq!((ran, rootless, brought), (80, 50, 3));
    }
}

/// The transaction that clears the tree `f` under `h` and the one that
/// puts a neighbour of the tree's element, and with it the node of the
/// element itself, each beside the other, on RocksDB and on the writer
/// that keeps nothing: on grove versions 1 to 3 the clear writes no key
/// of the Merk above, so RocksDB takes both commits in either order,
/// and so does the writer, whose commit of the clear brings the host
/// into its group and writes no key of it. Afterwards both engines
/// read the tree, its children and the neighbour alike and have one
/// root hash, and the layer says that the Merk of `f` has no root.
#[test]
fn a_clear_and_a_put_of_the_tree_s_neighbour_commit_in_either_order_as_on_rocksdb() {
    use std::sync::atomic::Ordering::Relaxed;

    use grovedb::{operations::delete::ClearOptions, Element};

    fn ran<E: Engine>(
        db: &GroveDb<E>,
        neighbour: &[u8],
        clear_first: bool,
        version: &GroveVersion,
    ) -> Vec<Call> {
        let no_path: &[&[u8]] = &[];
        let item = |n: u8| Element::new_item(vec![n; 12 + usize::from(n)]);
        let mut said: Vec<Call> = Vec::new();
        macro_rules! call {
            ($what:expr, $call:expr) => {{
                let got = $call;
                let answer = match &got.value {
                    Ok(value) => format!("ok {value:?}"),
                    Err(error) => format!("refused: {error:?}").replace("lignindb: ", ""),
                };
                said.push(($what.to_string(), answer, format!("{:?}", got.cost)));
            }};
        }
        call!(
            "h",
            db.insert(no_path, b"h", Element::empty_tree(), None, None, version)
        );
        let tree = Element::empty_mmr_tree();
        call!("f", db.insert(ROOTED_TOP, b"f", tree, None, None, version));
        call!(
            "f/a",
            db.insert(ROOTED_IN_F, b"a", item(1), None, None, version)
        );
        call!(
            "f/ac",
            db.insert(ROOTED_IN_F, b"ac", item(2), None, None, version)
        );
        let (clears, puts) = (db.start_transaction(), db.start_transaction());
        let options = ClearOptions {
            check_for_subtrees: false,
            allow_deleting_subtrees: true,
            trying_to_clear_with_subtrees_returns_error: false,
            ..Default::default()
        };
        let cleared = db.clear_subtree(ROOTED_IN_F, Some(options), Some(&clears), version);
        said.push((
            "the clear".to_owned(),
            format!("{cleared:?}"),
            String::new(),
        ));
        call!(
            "the neighbour",
            db.insert(ROOTED_TOP, neighbour, item(3), None, Some(&puts), version)
        );
        let order = match clear_first {
            true => [
                ("the commit of the clear", clears),
                ("the commit of the put", puts),
            ],
            false => [
                ("the commit of the put", puts),
                ("the commit of the clear", clears),
            ],
        };
        for (what, transaction) in order {
            let answer = match db.commit_transaction(transaction).unwrap() {
                Ok(()) => "ok".to_owned(),
                Err(error) => format!("refused: {error:?}"),
            };
            said.push((what.to_owned(), answer, String::new()));
        }
        for key in [&b"a"[..], b"ac"] {
            call!(
                format!("has_raw {key:02x?}"),
                db.has_raw(ROOTED_IN_F, key, None, version)
            );
        }
        call!("get the tree", db.get(ROOTED_TOP, b"f", None, version));
        call!(
            "get the neighbour",
            db.get(ROOTED_TOP, neighbour, None, version)
        );
        call!("the root hash", db.root_hash(None, version));
        said
    }
    for (number, version) in (grovedb_version::version::GROVE_VERSIONS.iter().enumerate()).take(3) {
        for neighbour in [&b"e"[..], b"g"] {
            for clear_first in [true, false] {
                let named = format!(
                    "grove version {}, the neighbour {neighbour:02x?}, the clear first {clear_first}",
                    number + 1
                );
                let scratch = tempfile::tempdir().expect("a directory");
                let rocks = Rocks::open_with_engine(scratch.path().join("rocksdb"));
                let wanted = ran(&rocks.expect("a database"), neighbour, clear_first, version);
                let unkept = scratch.path().join("unkept");
                let unkept = open_keeping_nothing(unkept, &Options::default());
                let unkept: Grove = GroveDb::from_engine(unkept.expect("a database"));
                let got = ran(&unkept, neighbour, clear_first, version);
                assert_eq!(wanted, got, "{named}");
                let commits = got
                    .iter()
                    .filter(|(what, ..)| what.starts_with("the commit"));
                for (what, answer, _) in commits {
                    assert_eq!(answer, "ok", "{named}: {what}");
                }
                let said = said_of(&unkept, ROOTED_IN_F, None).expect("a Merk under the tree");
                assert_eq!(said.stated, Some(None), "{named}: {said:?}");
                let counts = unkept.engine().unkept_counts().expect("the writer");
                assert_eq!(counts.hosts_brought.load(Relaxed), 1, "{named}");
                assert_eq!(counts.groups_without_hosts.load(Relaxed), 0, "{named}");
                unkept.engine().database().unchecked_at_close();
            }
        }
    }
}

/// A flat record over the node of the root, under a tree whose
/// element the pages alone hold: the writer was opened over a store
/// that today's engine wrote, with a keyed child under the key that the
/// first append writes. The append answers and is charged as on
/// RocksDB, and the layer says that the Merk has no root. The append
/// puts the node of the tree's element, whose record keeps what its
/// cell hosts and names no Merk, so the group of the commit says that
/// it is stated in part: this writer's group has the root of a hosted
/// Merk in the record of its host alone. Grove versions 1 to 3 take
/// such a child from today's engine.
#[test]
fn a_record_over_the_root_under_an_element_of_the_pages_is_stated_in_part() {
    use std::sync::atomic::Ordering::Relaxed;

    let first_record = (1u64 << 63).to_be_bytes();
    for (number, version) in (grovedb_version::version::GROVE_VERSIONS.iter().enumerate()).take(3) {
        let named = format!("grove version {}", number + 1);
        let scratch = tempfile::tempdir().expect("a directory");
        let (rocks, unkept) = rocksdb_and_unkept(scratch.path(), |db| {
            db.tree(&[], b"h", grovedb::Element::empty_tree(), version);
            db.tree(
                ROOTED_TOP,
                b"f",
                grovedb::Element::empty_mmr_tree(),
                version,
            );
            db.item(ROOTED_IN_F, &first_record, version);
        });
        let (rocks_in, unkept_in) = (rocks.start_transaction(), unkept.start_transaction());
        let value = vec![7; 20];
        let wanted =
            rocks.mmr_tree_append(ROOTED_TOP, b"f", value.clone(), Some(&rocks_in), version);
        let got = unkept.mmr_tree_append(ROOTED_TOP, b"f", value, Some(&unkept_in), version);
        assert_eq!(
            format!("{:?}", wanted.value),
            format!("{:?}", got.value),
            "{named}"
        );
        assert!(wanted.value.is_ok(), "{named}: {:?}", wanted.value);
        assert_eq!(wanted.cost, got.cost, "{named}");
        let said = said_of(&unkept, ROOTED_IN_F, Some(&unkept_in)).expect("a Merk under the tree");
        assert_eq!(said.stated, Some(None), "{named}: {said:?}");
        (rocks.commit_transaction(rocks_in).unwrap()).expect("a commit");
        (unkept.commit_transaction(unkept_in).unwrap()).expect("a commit");
        let wanted = rocks.has_raw(ROOTED_IN_F, &first_record, None, version);
        let got = unkept.has_raw(ROOTED_IN_F, &first_record, None, version);
        assert_eq!(
            format!("{:?}", wanted.value),
            format!("{:?}", got.value),
            "{named}"
        );
        assert_eq!(wanted.cost, got.cost, "{named}");
        let hashes = (
            rocks.root_hash(None, version),
            unkept.root_hash(None, version),
        );
        assert_eq!(hashes.0.value.ok(), hashes.1.value.ok(), "{named}");
        let said = said_of(&unkept, ROOTED_IN_F, None).expect("a Merk under the tree");
        assert_eq!(said.stated, Some(None), "{named}: {said:?}");
        let (group, in_part) = unkept.engine().unkept_group_named().expect("the writer");
        let group = group.unwrap_or_else(|fault| panic!("{named}: the group: {fault}"));
        assert!(in_part, "{named}: {group:?}");
        let counts = unkept.engine().unkept_counts().expect("the writer");
        assert_eq!(counts.groups_without_hosts.load(Relaxed), 1, "{named}");
        assert_eq!(counts.hosts_brought.load(Relaxed), 0, "{named}");
        unkept.engine().database().unchecked_at_close();
    }
}

/// A clear, on grove versions 1 to 3, of a tree that keeps flat
/// records and whose keyed children the pages hold: the writer was
/// opened over a store that today's engine wrote. The clear removes
/// the children by their keys and puts no key of the tree's element,
/// so its batch is the first to mark the Merk and no put of the host
/// comes with it. The clear, the reads in its transaction, its commit
/// and the reads after it answer and are charged as on RocksDB, and
/// the layer says that the Merk has no root. The node of the tree's
/// element is held by the pages alone and names no Merk for a group:
/// the group of the commit says that it is stated in part.
#[test]
fn a_clear_of_a_tree_of_flat_records_whose_children_the_pages_hold_commits_as_on_rocksdb() {
    use std::sync::atomic::Ordering::Relaxed;

    use grovedb::operations::delete::ClearOptions;

    for (number, version) in (grovedb_version::version::GROVE_VERSIONS.iter().enumerate()).take(3) {
        let named = format!("grove version {}", number + 1);
        let scratch = tempfile::tempdir().expect("a directory");
        let (rocks, unkept) = rocksdb_and_unkept(scratch.path(), |db| {
            db.tree(&[], b"h", grovedb::Element::empty_tree(), version);
            db.tree(
                ROOTED_TOP,
                b"f",
                grovedb::Element::empty_mmr_tree(),
                version,
            );
            db.item(ROOTED_IN_F, b"a", version);
            db.item(ROOTED_IN_F, b"b", version);
        });
        // A call on both engines: the same answer and the same cost.
        macro_rules! alike {
            ($what:expr, $rocks:expr, $unkept:expr) => {{
                let (wanted, got) = ($rocks, $unkept);
                assert_eq!(
                    format!("{:?}", wanted.value),
                    format!("{:?}", got.value),
                    "{named}: {}",
                    $what
                );
                assert_eq!(wanted.cost, got.cost, "{named}: the cost of {}", $what);
                assert!(
                    wanted.value.is_ok(),
                    "{named}: {}: {:?}",
                    $what,
                    wanted.value
                );
            }};
        }
        macro_rules! looks {
            ($when:expr, $rocks_in:expr, $unkept_in:expr) => {{
                for key in [&b"a"[..], b"b"] {
                    alike!(
                        format!("{}: has_raw f/{}", $when, key[0] as char),
                        rocks.has_raw(ROOTED_IN_F, key, $rocks_in, version),
                        unkept.has_raw(ROOTED_IN_F, key, $unkept_in, version)
                    );
                }
                alike!(
                    format!("{}: get f", $when),
                    rocks.get(ROOTED_TOP, b"f", $rocks_in, version),
                    unkept.get(ROOTED_TOP, b"f", $unkept_in, version)
                );
            }};
        }
        let (rocks_in, unkept_in) = (rocks.start_transaction(), unkept.start_transaction());
        looks!("before the clear", Some(&rocks_in), Some(&unkept_in));
        let options = || {
            Some(ClearOptions {
                check_for_subtrees: false,
                allow_deleting_subtrees: true,
                trying_to_clear_with_subtrees_returns_error: false,
                ..Default::default()
            })
        };
        let wanted = rocks.clear_subtree(ROOTED_IN_F, options(), Some(&rocks_in), version);
        let got = unkept.clear_subtree(ROOTED_IN_F, options(), Some(&unkept_in), version);
        assert_eq!(format!("{wanted:?}"), format!("{got:?}"), "{named}");
        assert!(matches!(wanted, Ok(true)), "{named}: {wanted:?}");
        looks!("after the clear", Some(&rocks_in), Some(&unkept_in));
        let said = said_of(&unkept, ROOTED_IN_F, Some(&unkept_in)).expect("a Merk under the tree");
        assert_eq!(said.stated, Some(None), "{named}: {said:?}");
        assert!(said.marked, "{named}: {said:?}");
        (rocks.commit_transaction(rocks_in).unwrap()).expect("a commit on RocksDB");
        let committed = unkept.commit_transaction(unkept_in).unwrap();
        assert!(committed.is_ok(), "{named}: the commit: {committed:?}");
        looks!("after the commit", None, None);
        alike!(
            "the root hash",
            rocks.root_hash(None, version),
            unkept.root_hash(None, version)
        );
        let said = said_of(&unkept, ROOTED_IN_F, None).expect("a Merk under the tree");
        assert_eq!(said.stated, Some(None), "{named}: {said:?}");
        let (group, in_part) = unkept.engine().unkept_group_named().expect("the writer");
        let group = group.unwrap_or_else(|fault| panic!("{named}: the group: {fault}"));
        assert!(in_part, "{named}: {group:?}");
        let counts = unkept.engine().unkept_counts().expect("the writer");
        assert_eq!(counts.groups_without_hosts.load(Relaxed), 1, "{named}");
        assert_eq!(counts.hosts_brought.load(Relaxed), 0, "{named}");
        unkept.engine().database().unchecked_at_close();
    }
}

/// What is put at the key of a child tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PutOver {
    Item,
    Tree,
    /// A tree, with an item below it by the same batch.
    TreeAndItem,
}

/// Where a child tree and the item below it are when its key is put
/// again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChildIs {
    /// Committed through the engine that takes the put.
    Committed,
    /// In the store that the engine was opened over.
    Stored,
    /// Written by the transaction of the put.
    InItsTransaction,
}

const OVER_IN_T: &[&[u8]] = &[b"h", b"f", b"t"];

/// The batch that puts the child tree `t` under `f` and an item below
/// it.
fn child_tree_and_item() -> Vec<grovedb::batch::QualifiedGroveDbOp> {
    use grovedb::{batch::QualifiedGroveDbOp, Element};

    let at = |path: &[&[u8]]| -> Vec<Vec<u8>> { path.iter().map(|part| part.to_vec()).collect() };
    vec![
        QualifiedGroveDbOp::insert_or_replace_op(
            at(ROOTED_IN_F),
            b"t".to_vec(),
            Element::empty_tree(),
        ),
        QualifiedGroveDbOp::insert_or_replace_op(
            at(OVER_IN_T),
            b"y".to_vec(),
            Element::new_item(vec![5; 17]),
        ),
    ]
}

/// The tree `f` under `h`, a tree that keeps flat records, with the
/// child tree `t` and an item below it, put by one batch, and with a
/// record of its own where `records` says so: written outside a
/// transaction.
fn child_tree_stored<E: Engine>(db: &GroveDb<E>, records: bool, version: &GroveVersion) {
    use grovedb::Element;

    let no_path: &[&[u8]] = &[];
    (db.insert(no_path, b"h", Element::empty_tree(), None, None, version))
        .unwrap()
        .expect("a tree");
    let tree = Element::empty_mmr_tree();
    (db.insert(ROOTED_TOP, b"f", tree, None, None, version))
        .unwrap()
        .expect("a tree that keeps flat records");
    if records {
        (db.mmr_tree_append(ROOTED_TOP, b"f", vec![7; 20], None, version))
            .unwrap()
            .expect("an append");
    }
    (db.apply_batch(child_tree_and_item(), None, None, version))
        .unwrap()
        .expect("a child tree and an item below it");
}

/// The history of a put at the key of a child tree on one engine: the
/// child tree and its item as `child` says, the put of `over`, direct
/// or by a batch, reads of the key and of the item below it, the
/// commit, and the reads again. Every call with its answer and its
/// cost, and `seen` before the put and after the commit.
fn put_over_a_child_tree<'db, E: Engine>(
    db: &'db GroveDb<E>,
    (over, by_batch): (PutOver, bool),
    (child, records): (ChildIs, bool),
    version: &GroveVersion,
    seen: &mut dyn FnMut(&'static str, In<'db, '_, E>),
) -> Vec<Call> {
    use grovedb::{batch::QualifiedGroveDbOp, Element};

    let at = |path: &[&[u8]]| -> Vec<Vec<u8>> { path.iter().map(|part| part.to_vec()).collect() };
    let no_path: &[&[u8]] = &[];
    let mut said: Vec<Call> = Vec::new();
    let mut transaction = db.start_transaction();
    macro_rules! call {
        ($what:expr, $call:expr) => {{
            let got = $call;
            let answer = match &got.value {
                Ok(value) => format!("ok {value:?}"),
                Err(error) => format!("refused: {error:?}").replace("lignindb: ", ""),
            };
            said.push(($what.to_string(), answer, format!("{:?}", got.cost)));
        }};
    }
    macro_rules! commit {
        ($what:expr) => {{
            let answer = match db.commit_transaction(transaction).unwrap() {
                Ok(()) => "ok".to_owned(),
                Err(error) => format!("refused: {error:?}"),
            };
            said.push(($what.to_string(), answer, String::new()));
            transaction = db.start_transaction();
        }};
    }
    macro_rules! looks {
        ($phase:expr) => {{
            let through = Some(&transaction);
            call!(
                format!("{}: has_raw t", $phase),
                db.has_raw(ROOTED_IN_F, b"t", through, version)
            );
            call!(
                format!("{}: get t", $phase),
                db.get(ROOTED_IN_F, b"t", through, version)
            );
            call!(
                format!("{}: has_raw t/y", $phase),
                db.has_raw(OVER_IN_T, b"y", through, version)
            );
            call!(
                format!("{}: get t/y", $phase),
                db.get(OVER_IN_T, b"y", through, version)
            );
        }};
    }
    if child != ChildIs::Stored {
        let through = Some(&transaction);
        call!(
            "h",
            db.insert(no_path, b"h", Element::empty_tree(), None, through, version)
        );
        let tree = Element::empty_mmr_tree();
        call!(
            "f",
            db.insert(ROOTED_TOP, b"f", tree, None, through, version)
        );
        if records {
            call!(
                "an append",
                db.mmr_tree_append(ROOTED_TOP, b"f", vec![7; 20], through, version)
            );
        }
        call!(
            "the child tree and its item",
            db.apply_batch(child_tree_and_item(), None, through, version)
        );
        if child == ChildIs::Committed {
            commit!("the commit of the child tree");
        }
    }
    looks!("before the put");
    seen("before the put", Some(&transaction));
    let element = match over {
        PutOver::Item => Element::new_item(vec![9; 21]),
        PutOver::Tree | PutOver::TreeAndItem => Element::empty_tree(),
    };
    let through = Some(&transaction);
    match by_batch {
        true => {
            let op =
                QualifiedGroveDbOp::insert_or_replace_op(at(ROOTED_IN_F), b"t".to_vec(), element);
            let below = (over == PutOver::TreeAndItem).then(|| {
                let item = Element::new_item(vec![3; 19]);
                QualifiedGroveDbOp::insert_or_replace_op(at(OVER_IN_T), b"w".to_vec(), item)
            });
            let ops: Vec<_> = std::iter::once(op).chain(below).collect();
            call!(
                "PUT by a batch",
                db.apply_batch(ops, None, through, version)
            );
        }
        false => call!(
            "PUT",
            db.insert(ROOTED_IN_F, b"t", element, None, through, version)
        ),
    }
    looks!("after the put");
    call!(
        "after the put: get t/w",
        db.get(OVER_IN_T, b"w", Some(&transaction), version)
    );
    seen("after the put", Some(&transaction));
    commit!("the commit of the put");
    looks!("after its commit");
    call!(
        "after its commit: get t/w",
        db.get(OVER_IN_T, b"w", Some(&transaction), version)
    );
    seen("after its commit", None);
    drop(transaction);
    call!("the root hash", db.root_hash(None, version));
    said
}

/// The calls of [`put_over_a_child_tree`] that answer on the writer as
/// they do not on RocksDB: whether the item under the child tree is
/// there, after the put and after its commit.
const LEFT_WITH_ITS_ELEMENT: [&str; 2] = [
    "after the put: has_raw t/y",
    "after its commit: has_raw t/y",
];

/// A put at the key of a child tree under a tree that keeps flat
/// records, where the child tree holds an item: an item or a tree is
/// put there, direct or by a batch, or a tree with an item below it by
/// one batch, with the child tree committed, in the store that the
/// writer was opened over, or written by the transaction of the put,
/// and with the tree holding a record of its own or none. On grove
/// versions 1 to 3, which take such a put.
///
/// The subtree of the child tree leaves with its element, where
/// RocksDB keeps its records (`engine.md`, "An element written over a
/// tree"). So RocksDB finds the item under the child tree after the
/// put and after its commit, the writer does not, and each is charged
/// for what it read. That is the one difference, and every history
/// has it: every other call answers and is charged as on RocksDB.
/// Under the key a Merk stands before the put. From the put on none
/// stands there, or, where an item came below the tree with it,
/// another Merk than the one that left, which the record under the key
/// names and whose root is that item. The group of the put's commit
/// keeps the rules of a group as far as the writer states one, states
/// the Merk of the child tree as dropped where a commit before the
/// put's, or the store, held it, and names the Merk that came with the
/// put with its root.
#[test]
fn a_put_at_the_key_of_a_child_tree_is_stated_in_its_group() {
    let mut wrong: Vec<String> = Vec::new();
    let mut ran = 0;
    for (number, version) in (grovedb_version::version::GROVE_VERSIONS.iter().enumerate()).take(3) {
        for over in [PutOver::Item, PutOver::Tree, PutOver::TreeAndItem] {
            for by_batch in [false, true] {
                // An item below the tree comes with it by a batch alone.
                if over == PutOver::TreeAndItem && !by_batch {
                    continue;
                }
                for child in [
                    ChildIs::Committed,
                    ChildIs::Stored,
                    ChildIs::InItsTransaction,
                ] {
                    for records in [false, true] {
                        let named = format!(
                            "grove version {}, {over:?}, by a batch {by_batch}, {child:?}, records \
                             {records}",
                            number + 1
                        );
                        let scratch = tempfile::tempdir().expect("a directory");
                        let (rocks, unkept) = match child {
                            ChildIs::Stored => rocksdb_and_unkept(scratch.path(), |db| {
                                db.child_tree(records, version)
                            }),
                            _ => {
                                let rocks = Rocks::open_with_engine(scratch.path().join("rocksdb"));
                                let unkept = scratch.path().join("unkept");
                                let unkept = open_keeping_nothing(unkept, &Options::default());
                                let unkept: Grove =
                                    GroveDb::from_engine(unkept.expect("a database"));
                                (rocks.expect("a database on RocksDB"), unkept)
                            }
                        };
                        let how = ((over, by_batch), (child, records));
                        let wanted =
                            put_over_a_child_tree(&rocks, how.0, how.1, version, &mut |_, _| {});
                        let mut looked = Vec::new();
                        let mut seen = |at: &'static str, through: In<'_, '_>| {
                            let group = unkept.engine().unkept_group_named().expect("the writer");
                            let below = said_of(&unkept, OVER_IN_T, through);
                            looked.push((at, group, below));
                        };
                        let got = put_over_a_child_tree(&unkept, how.0, how.1, version, &mut seen);
                        unkept.engine().database().unchecked_at_close();
                        ran += 1;
                        assert_eq!(wanted.len(), got.len(), "{named}");
                        // The one difference: RocksDB finds the item and is
                        // charged for it, the writer finds none.
                        let mut left: Vec<&str> = Vec::new();
                        for (rocks, here) in wanted.iter().zip(&got) {
                            if rocks == here {
                                continue;
                            }
                            let stated = LEFT_WITH_ITS_ELEMENT.contains(&rocks.0.as_str())
                                && rocks.0 == here.0
                                && (rocks.1.as_str(), here.1.as_str()) == ("ok true", "ok false")
                                && rocks.2 != here.2;
                            match stated {
                                true => left.push(&rocks.0),
                                false => wrong.push(format!(
                                    "{named}: RocksDB {rocks:?}, the writer {here:?}"
                                )),
                            }
                        }
                        if left != LEFT_WITH_ITS_ELEMENT {
                            wrong.push(format!(
                                "{named}: the calls that differ as stated are {left:?}"
                            ));
                        }
                        let put = got.iter().find(|(what, ..)| what.starts_with("PUT"));
                        if !put.is_some_and(|(_, answer, _)| answer.starts_with("ok")) {
                            wrong.push(format!("{named}: the put is not taken: {put:?}"));
                        }
                        let [(_, _, before), (_, _, put), (at, (group, in_part), after)] =
                            &looked[..]
                        else {
                            panic!("{named}: three looks");
                        };
                        assert_eq!(*at, "after its commit", "{named}");
                        if before.is_none() {
                            wrong.push(format!("{named}: no Merk under the key before the put"));
                        }
                        let stood = before.as_ref().map(|before| before.generation);
                        // What stands under the key from the put on: no
                        // Merk, or, where an item came below the tree
                        // with it, another Merk than the one that left,
                        // which the record under the key names, with the
                        // item as its root.
                        let made = |said: &Option<lignindb::writer::RootSaid>| match over {
                            PutOver::Item | PutOver::Tree => said.is_none(),
                            PutOver::TreeAndItem => said.as_ref().is_some_and(|said| {
                                Some(said.generation) != stood
                                    && said.stated == Some(Some(b"w".to_vec()))
                                    && said.node != Some(false)
                                    && said.named
                            }),
                        };
                        let of = |said: &Option<lignindb::writer::RootSaid>| {
                            said.as_ref().map(|said| said.generation)
                        };
                        if !made(put) || !made(after) || of(put) != of(after) {
                            wrong.push(format!(
                                "{named}: under the key, where {stood:?} stood, after the put: \
                                 {put:?}, and after its commit: {after:?}"
                            ));
                        }
                        // The Merk of the child tree that a commit or the
                        // store held is stated as dropped, by the
                        // generation it had before the put. One that the
                        // transaction of the put made was never committed.
                        // The Merk that came with the put is named by the
                        // record of its host, with its root.
                        let dropped: Vec<u64> = match child {
                            ChildIs::InItsTransaction => Vec::new(),
                            ChildIs::Committed | ChildIs::Stored => stood.into_iter().collect(),
                        };
                        match group {
                            Ok(group) => {
                                let names = match of(after) {
                                    Some(made) => (group.hosted.iter())
                                        .any(|(merk, rooted, _)| *merk == made && *rooted),
                                    None => true,
                                };
                                if group.dropped != dropped || !names {
                                    wrong.push(format!(
                                        "{named}: the group of the put, where {stood:?} stood \
                                         under the key and {:?} stands: {group:?}",
                                        of(after)
                                    ));
                                }
                            }
                            Err(fault) => {
                                wrong.push(format!("{named}: the group of the put: {fault}"))
                            }
                        }
                        if *in_part {
                            wrong.push(format!("{named}: the group of the put is stated in part"));
                        }
                    }
                }
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} differences:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    assert_eq!(ran, 90);
}

/// A child under a key that its tree writes a record of its own under,
/// and that record written after the child in one transaction: each
/// history on RocksDB and on the writer, by the runner that compares
/// two engines after every operation (`lignin_testkit::diff::run`).
#[cfg(grovedb_engine_seam)]
mod a_record_after_a_child_under_its_key {
    use grovedb::Element;
    use grovedb_merk::element::tree_type::ElementTreeTypeExtensions;
    use grovedb_version::version::GROVE_VERSIONS;
    use lignin_testkit::{
        diff::{
            engines::{keeping_nothing, keeping_nothing_handing_over, Candidate},
            run, Case, Reference, Run, Side, Stored,
        },
        golden::run::STACK_BYTES,
        workload::{AppendEntry, BatchOp, Op, TransactionOp, Write},
    };

    const ROOT: &[u8] = b"root";
    const TREE: &[u8] = b"t";

    /// A tree that keeps flat records: its empty element, the key of
    /// the first record that an append writes, and a value to append.
    type Kind = (Element, Vec<u8>, fn(u8) -> AppendEntry);

    fn kinds() -> [Kind; 2] {
        [
            (
                Element::empty_mmr_tree(),
                (1u64 << 63).to_be_bytes().to_vec(),
                |byte| AppendEntry::Mmr(vec![byte; 20]),
            ),
            (
                Element::empty_dense_tree(3),
                0u16.to_be_bytes().to_vec(),
                |byte| AppendEntry::Dense(vec![byte; 14]),
            ),
        ]
    }

    pub(super) fn path(segments: &[&[u8]]) -> Vec<Vec<u8>> {
        segments.iter().map(|segment| segment.to_vec()).collect()
    }

    fn insert(at: &[&[u8]], key: &[u8], element: Element) -> Op {
        Op::Write(Write::Insert {
            path: path(at),
            key: key.to_vec(),
            element,
        })
    }

    fn put(at: &[&[u8]], key: &[u8], element: Element) -> BatchOp {
        BatchOp::InsertOrReplace {
            path: path(at),
            key: key.to_vec(),
            element,
        }
    }

    /// The histories under a tree of `kind`, each with its name. The
    /// root tree is committed, and the tree is made in the transaction
    /// of what follows.
    ///
    /// - A child tree with an item below it under the key, by one
    ///   batch; an append, which writes the tree's record under the
    ///   key; the commit.
    /// - A child under the key, by an insert or by a batch, deleted
    ///   again by a batch; two appends; the tree deleted by a batch;
    ///   the commit.
    fn histories((element, key, entry): &Kind) -> Vec<(&'static str, Vec<Op>)> {
        let key = key.as_slice();
        let made = || {
            vec![
                insert(&[], ROOT, Element::empty_tree()),
                Op::Commit,
                insert(&[ROOT], TREE, element.clone()),
            ]
        };
        let append = |byte: u8| {
            Op::Write(Write::Append {
                path: path(&[ROOT, TREE]),
                entry: entry(byte),
            })
        };
        let item = || Element::new_item(vec![9; 8]);
        let mut committed = made();
        committed.extend([
            Op::Batch(vec![
                put(&[ROOT, TREE], key, Element::empty_tree()),
                put(&[ROOT, TREE, key], b"below", item()),
            ]),
            append(7),
            Op::Commit,
        ]);
        let deleted = |by_a_batch: bool| {
            let mut ops = made();
            ops.push(match by_a_batch {
                true => Op::Batch(vec![put(&[ROOT, TREE], key, item())]),
                false => insert(&[ROOT, TREE], key, item()),
            });
            ops.extend([
                Op::Batch(vec![BatchOp::Delete {
                    path: path(&[ROOT, TREE]),
                    key: key.to_vec(),
                }]),
                append(1),
                append(2),
                Op::Batch(vec![BatchOp::DeleteTree {
                    path: path(&[ROOT]),
                    key: TREE.to_vec(),
                    tree_type: element.tree_type().expect("a tree"),
                }]),
                Op::Commit,
            ]);
            ops
        };
        vec![
            (
                "a child tree with an item, an append, the commit",
                committed,
            ),
            ("a child put by an insert, the tree deleted", deleted(false)),
            ("a child put by a batch, the tree deleted", deleted(true)),
        ]
    }

    fn ran_on(case: &Case, writer: &Side<Candidate>) -> Run {
        let scratch = tempfile::tempdir().expect("a directory");
        std::thread::scope(|scope| {
            std::thread::Builder::new()
                .stack_size(STACK_BYTES)
                .spawn_scoped(scope, || {
                    run(
                        case,
                        &Side::<Reference>::of("RocksDB"),
                        writer,
                        scratch.path(),
                        Stored::Every(1),
                        &|| false,
                    )
                })
                .expect("a thread")
                .join()
                .expect("the case runs")
        })
        .expect("the run")
    }

    /// Runs `case` on RocksDB and on the writer and holds the run to
    /// its end with nothing that differs: every operation has the
    /// answer, the cost and the root hash of RocksDB on the writer, and
    /// the two hold the same records after each.
    fn alike(named: &str, case: &Case) -> Run {
        alike_on(named, case, &keeping_nothing())
    }

    /// [`alike`] on the writer as `writer` opens it.
    pub(super) fn alike_on(named: &str, case: &Case, writer: &Side<Candidate>) -> Run {
        let run = ran_on(case, writer);
        if let Some(divergence) = &run.divergence {
            let report = divergence.report(case, "RocksDB", "the writer");
            panic!("{named}:\n{}", report.join("\n"));
        }
        assert_eq!(run.cut_short, None, "{named}");
        assert_eq!(run.ended_at, None, "{named}");
        assert_eq!(run.tally.steps, case.ops.len() as u64, "{named}");
        assert!(
            run.tally.walks > 0,
            "{named}: the stored records are compared"
        );
        run
    }

    /// Every history is as on RocksDB to its end ([`alike`]): the commit
    /// is taken, and no record of a tree that is deleted stays. On the
    /// grove versions that take a child under such a tree by a batch,
    /// every operation is taken by both.
    #[test]
    fn a_record_written_after_a_child_under_its_key_is_as_on_rocksdb() {
        let mut taken_whole = 0;
        for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
            for kind in kinds() {
                for (name, ops) in histories(&kind) {
                    let named = format!("grove version {}, {name}, {:?}", number + 1, kind.0);
                    let case = Case::of(1, grove_version, ops);
                    let run = alike(&named, &case);
                    assert_eq!(run.tally.with_no_host, [0; 3], "{named}");
                    if number < 3 {
                        assert_eq!(run.failed_steps, Vec::<usize>::new(), "{named}");
                        taken_whole += 1;
                    }
                }
            }
        }
        assert_eq!(
            taken_whole, 18,
            "the histories that both engines take whole"
        );
    }

    /// What follows a child tree under the key of the tree's first
    /// record, with an item below it, and the append that writes that
    /// record, each with its name and whether both engines take every
    /// operation of it on the grove versions that take such a child by
    /// a batch. The record takes the node of the child, and the child
    /// stays with what it holds, hosted by no element.
    ///
    /// - The child and the append in one transaction, and the append
    ///   in a later commit than the child, so that a writer which hands
    ///   every commit over has the child in its pages, named in the
    ///   record of its host, when the record comes; with the tree
    ///   committed before the child as well, and an append more.
    /// - A child that has a child tree of its own, with an item.
    /// - The tree deleted afterwards, with what is in it.
    /// - The append taken back by a rollback to a savepoint, and by a
    ///   rollback of its transaction, and made again.
    /// - An item put under the key again, behind the record: in the
    ///   transaction of the record and in a later commit, with an
    ///   append and with the delete of the tree after it.
    /// - An item put below the child by its path, behind the record.
    fn histories_after((element, key, entry): &Kind) -> Vec<(&'static str, bool, Vec<Op>)> {
        let key = key.as_slice();
        let made = || {
            vec![
                insert(&[], ROOT, Element::empty_tree()),
                Op::Commit,
                insert(&[ROOT], TREE, element.clone()),
            ]
        };
        let append = |byte: u8| {
            Op::Write(Write::Append {
                path: path(&[ROOT, TREE]),
                entry: entry(byte),
            })
        };
        let item = || Element::new_item(vec![9; 8]);
        let child = || {
            Op::Batch(vec![
                put(&[ROOT, TREE], key, Element::empty_tree()),
                put(&[ROOT, TREE, key], b"below", item()),
            ])
        };
        let deeper = || {
            Op::Batch(vec![
                put(&[ROOT, TREE], key, Element::empty_tree()),
                put(&[ROOT, TREE, key], b"below", Element::empty_tree()),
                put(&[ROOT, TREE, key, b"below"], b"last", item()),
            ])
        };
        let delete_tree = || {
            Op::Batch(vec![BatchOp::DeleteTree {
                path: path(&[ROOT]),
                key: TREE.to_vec(),
                tree_type: element.tree_type().expect("a tree"),
            }])
        };
        let item_again = || Op::Batch(vec![put(&[ROOT, TREE], key, item())]);
        let step = |step: TransactionOp| Op::Transaction(step);
        let history = |ops: Vec<Op>| {
            let mut history = made();
            history.extend(ops);
            history
        };
        vec![
            (
                "the append in a later commit",
                true,
                history(vec![child(), Op::Commit, append(7), Op::Commit]),
            ),
            (
                "the tree, the child and two appends, each in a commit of its own",
                true,
                history(vec![
                    Op::Commit,
                    child(),
                    Op::Commit,
                    append(7),
                    Op::Commit,
                    append(8),
                    Op::Commit,
                ]),
            ),
            (
                "a child with a child tree, in one transaction with the append",
                true,
                history(vec![deeper(), append(7), Op::Commit, append(8), Op::Commit]),
            ),
            (
                "a child with a child tree, the append in a later commit",
                true,
                history(vec![
                    deeper(),
                    Op::Commit,
                    append(7),
                    Op::Commit,
                    append(8),
                    Op::Commit,
                ]),
            ),
            (
                "one transaction, then the tree deleted",
                true,
                history(vec![
                    child(),
                    append(7),
                    Op::Commit,
                    delete_tree(),
                    Op::Commit,
                ]),
            ),
            (
                "the append in a later commit, then the tree deleted",
                true,
                history(vec![
                    child(),
                    Op::Commit,
                    append(7),
                    Op::Commit,
                    delete_tree(),
                    Op::Commit,
                ]),
            ),
            (
                "the append rolled back to a savepoint, and its transaction rolled back",
                true,
                history(vec![
                    child(),
                    step(TransactionOp::SetSavepoint),
                    append(7),
                    step(TransactionOp::RollbackToSavepoint),
                    Op::Commit,
                    append(8),
                    step(TransactionOp::Rollback),
                    append(9),
                    Op::Commit,
                ]),
            ),
            (
                "an item under the key again in the transaction of the record",
                false,
                history(vec![
                    child(),
                    append(7),
                    item_again(),
                    Op::Commit,
                    append(8),
                    Op::Commit,
                ]),
            ),
            (
                "an item under the key again in a later commit",
                false,
                history(vec![
                    child(),
                    Op::Commit,
                    append(7),
                    Op::Commit,
                    item_again(),
                    Op::Commit,
                    append(8),
                    Op::Commit,
                ]),
            ),
            (
                "an item under the key again, then the tree deleted",
                true,
                history(vec![
                    child(),
                    append(7),
                    Op::Commit,
                    item_again(),
                    Op::Commit,
                    delete_tree(),
                    Op::Commit,
                ]),
            ),
            (
                "an item below the child by its path, behind the record",
                false,
                history(vec![
                    child(),
                    append(7),
                    Op::Commit,
                    Op::Batch(vec![put(&[ROOT, TREE, key], b"more", item())]),
                    Op::Commit,
                ]),
            ),
        ]
    }

    /// Every history, the two of [`histories`] that write the record
    /// among them, is as on RocksDB to its end ([`alike_on`]) on a
    /// writer that hands its commits over at one byte of groups, which
    /// is behind every commit, at 300 bytes, at the size that the
    /// engine has, and never, each with a hand-over tried behind every
    /// commit between.
    ///
    /// Three cases the writer ends by its refusal of a drop of a tree
    /// above a Merk that no element hosts, before the hand-over of the
    /// commit that let the Merk go: on the grove versions that take
    /// the child by a batch, the dense tree with the append in a later
    /// commit and the tree deleted then, handed over at 300 bytes. The
    /// record took the node of the child in the group that the delete
    /// of the tree comes into. RocksDB takes the delete; the case ends
    /// there, counted by the name of the refusal, and is not counted
    /// as taken whole.
    #[test]
    fn a_record_written_after_a_child_under_its_key_is_as_on_rocksdb_at_every_size_of_a_hand_over()
    {
        let sizes = [Some(1), Some(300), None, Some(usize::MAX)];
        let (mut ran, mut taken_whole) = (0, 0);
        let mut with_no_host = [0u64; 3];
        for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
            for kind in kinds() {
                let first = histories(&kind)
                    .into_iter()
                    .map(|(name, ops)| (name, true, ops));
                for (name, whole, ops) in first.chain(histories_after(&kind)) {
                    for at in sizes {
                        let named = format!(
                            "grove version {}, {name}, {:?}, handed over at {at:?}",
                            number + 1,
                            kind.0
                        );
                        let case = Case::of(1, grove_version, ops.clone());
                        let writer = keeping_nothing_handing_over(at, true);
                        let run = alike_on(&named, &case, &writer);
                        ran += 1;
                        let refused = run.tally.with_no_host;
                        for (sum, more) in with_no_host.iter_mut().zip(refused) {
                            *sum += more;
                        }
                        if number < 3 && whole && refused == [0; 3] {
                            assert_eq!(run.failed_steps, Vec::<usize>::new(), "{named}");
                            taken_whole += 1;
                        }
                    }
                }
            }
        }
        assert_eq!((ran, taken_whole), (5 * 2 * 14 * 4, 3 * 2 * 11 * 4 - 3));
        // The three are held by the name of their refusal. On the day
        // that the writer takes the drop of a tree above a Merk which
        // no element hosts, this fails, and is to: the three end as on
        // RocksDB then, and are counted with those that are taken
        // whole.
        assert_eq!(
            with_no_host,
            [0, 3, 0],
            "the cases that end at a refusal for a Merk that no element hosts, by its name"
        );
    }

    /// A child tree made again under the key, after the record of its
    /// tree took the node of the child before, with an item under the
    /// key of the item that the child before holds. RocksDB takes the
    /// batch and the commit, and the test holds the writer to its
    /// answers, its costs, its root hashes and the records it holds
    /// after each ([`alike`]), on the grove versions that take a child
    /// under such a tree by a batch. The writer does not take the
    /// history yet. A build with debug assertions stops at the batch, at
    /// its check of a node that a handle made
    /// (`Txn::made_under_no_node`). A build without them takes the
    /// batch, and its transaction has both nodes of the child's Merk
    /// under the one key, the one before and the one that the batch
    /// made; the commit of the block is refused: the hand-over that is
    /// tried behind it refuses the group for the node before, which no
    /// root reaches, and the commit answers that.
    #[test]
    #[ignore = "a child made again under a key whose record took the node of the one before: a \
                build with debug assertions stops at the batch, and a build without them \
                refuses the commit of the block for the node before, which no root reaches"]
    fn a_child_made_again_under_a_key_whose_record_took_its_node_is_as_on_rocksdb() {
        let mut taken_whole = 0;
        for (number, grove_version) in GROVE_VERSIONS.iter().enumerate().take(3) {
            for (element, key, entry) in kinds() {
                let key = key.as_slice();
                let child = |byte: u8| {
                    Op::Batch(vec![
                        put(&[ROOT, TREE], key, Element::empty_tree()),
                        put(
                            &[ROOT, TREE, key],
                            b"below",
                            Element::new_item(vec![byte; 8]),
                        ),
                    ])
                };
                let named = format!("grove version {}, {element:?}", number + 1);
                let ops = vec![
                    insert(&[], ROOT, Element::empty_tree()),
                    Op::Commit,
                    insert(&[ROOT], TREE, element),
                    child(1),
                    Op::Write(Write::Append {
                        path: path(&[ROOT, TREE]),
                        entry: entry(7),
                    }),
                    child(2),
                    Op::Commit,
                ];
                let case = Case::of(1, grove_version, ops);
                let run = alike(&named, &case);
                assert_eq!(run.failed_steps, Vec::<usize>::new(), "{named}");
                taken_whole += 1;
            }
        }
        assert_eq!(taken_whole, 6, "the histories that both engines take whole");
    }
}

/// A row of a ranking that a repair leaves in storage and in no Merk.
///
/// On grove versions 1 to 4 the repair of an indexed tree's rankings
/// (`reconcile_indexed_tree_secondaries`) writes its row removals as
/// one operation of the storage batch, in which a put stands against a
/// later delete of its key. A removal that rewrote the node of another
/// row, followed by the removal of that row, leaves the second in
/// storage as the first removal wrote it, with nothing over it. RocksDB
/// keeps the record, and the reads of the ranking still read it. The
/// writer keeps it in its layer, and its hand-over makes a flat row of
/// it.
///
/// Each history runs on RocksDB and on the writer, by the runner that
/// compares two engines after every operation and their stored records
/// after every write (`lignin_testkit::diff::run`), with the writer
/// handing over at the kit's own size and behind every commit.
#[cfg(grovedb_engine_seam)]
mod a_row_that_a_repair_leaves_in_no_merk {
    use grovedb::{engine::lignin::LigninEngine, AxisQuery, Element, GroveDb, PathQuery};
    use grovedb_merk::{element::tree_type::ElementTreeTypeExtensions, proofs::query::IndexAxis};
    use grovedb_version::version::GROVE_VERSIONS;
    use lignin_testkit::{
        diff::{
            engines::{keeping_nothing, keeping_nothing_handing_over},
            Case,
        },
        golden::run::STACK_BYTES,
        workload::{BatchOp, IndexedTree, Op, Read, Transactions, Write},
    };
    use lignindb::Options;

    use super::a_record_after_a_child_under_its_key::{alike_on, path};

    const ROOT: &[u8] = b"ranked";
    const TREE: &[u8] = b"by-both";
    const AXES: [IndexAxis; 3] = [IndexAxis::Count, IndexAxis::Sum, IndexAxis::Avg];

    fn key(letter: u8, number: u8) -> Vec<u8> {
        vec![letter, 0, 0, 0, number]
    }

    /// The tree: it ranks its entries by their counts, their sums and
    /// their averages.
    fn tree() -> Element {
        let axes = AXES.map(|axis| (axis.tag(), None)).to_vec();
        Element::ProvableCountProvableSumIndexedTree(None, 0, 0, axes, None)
    }

    /// An amount of the tree, under the key of its number.
    fn amount(number: u8, sum: i64) -> Op {
        Op::Write(Write::IndexedInsert {
            path: path(&[ROOT, TREE]),
            key: key(b'a', number),
            element: Element::new_item_with_sum_item(vec![number; 12], sum),
            tree: IndexedTree::CountSum,
        })
    }

    /// A pot of the tree: an entry that keeps the count and the sum of
    /// what is put into it.
    fn pot(number: u8) -> Op {
        Op::Write(Write::IndexedInsert {
            path: path(&[ROOT, TREE]),
            key: key(b'p', number),
            element: Element::empty_count_sum_tree(),
            tree: IndexedTree::CountSum,
        })
    }

    fn into(pot: u8, number: u8, sum: i64) -> Op {
        Op::Write(Write::Insert {
            path: path(&[ROOT, TREE, &key(b'p', pot)]),
            key: key(b'i', number),
            element: Element::new_sum_item(sum),
        })
    }

    fn out_of(pot: u8, number: u8) -> Op {
        Op::Write(Write::Delete {
            path: path(&[ROOT, TREE, &key(b'p', pot)]),
            key: key(b'i', number),
        })
    }

    /// The entry under a key deleted through the method of the tree.
    fn gone(letter: u8, number: u8) -> Op {
        Op::Write(Write::IndexedDelete {
            path: path(&[ROOT, TREE]),
            key: key(letter, number),
            tree: IndexedTree::CountSum,
        })
    }

    fn repair() -> Op {
        Op::Write(Write::ReconcileIndexed {
            path: path(&[ROOT, TREE]),
        })
    }

    fn made_by_a_batch() -> Op {
        Op::Batch(vec![BatchOp::InsertOnly {
            path: path(&[ROOT]),
            key: TREE.to_vec(),
            element: tree(),
        }])
    }

    fn made() -> Vec<Op> {
        let root = Op::Write(Write::Insert {
            path: Vec::new(),
            key: ROOT.to_vec(),
            element: Element::empty_tree(),
        });
        vec![root, made_by_a_batch()]
    }

    /// The tree deleted with what it holds.
    fn deleted() -> Op {
        Op::Batch(vec![BatchOp::DeleteTree {
            path: path(&[ROOT]),
            key: TREE.to_vec(),
            tree_type: tree().tree_type().expect("a tree"),
        }])
    }

    /// An item beside the tree.
    fn beside(number: u8) -> Op {
        Op::Write(Write::Insert {
            path: path(&[ROOT]),
            key: key(b'b', number),
            element: Element::new_item(vec![number; 8]),
        })
    }

    /// Every ranking of the tree read from its top, as keys and as
    /// entries.
    fn rankings_read() -> Vec<Op> {
        let mut reads = Vec::new();
        for axis in AXES {
            let page = AxisQuery::top_k(axis, u16::MAX, 0, false);
            for query in [page.clone().keys_only(), page] {
                reads.push(Op::Read(Read::PathQuery {
                    query: Box::new(PathQuery::new_axis(path(&[ROOT, TREE]), query)),
                    proven: false,
                }));
            }
        }
        reads
    }

    /// A history up to its repair, in the transaction of the repair,
    /// with the amount whose row the repair leaves: its number and its
    /// sum.
    struct Left {
        named: &'static str,
        ops: Vec<Op>,
        amount: (u8, i64),
    }

    /// The repair leaves a leaf of the ranking by count as it was: the
    /// removal of the row before it moved the leaf under another node
    /// and wrote it with nothing changed.
    fn a_leaf() -> Left {
        let mut ops = made();
        ops.extend([
            amount(34, 8005),
            amount(35, -873_321),
            amount(36, 382_674),
            amount(37, -913_631),
            pot(38),
            into(38, 41, -784_449),
            amount(63, -653_088),
            amount(65, 632_176),
            pot(66),
            amount(90, -787_868),
            amount(93, -127_657),
            pot(94),
            Op::Commit,
            gone(b'a', 37),
            gone(b'a', 90),
            into(66, 111, 824_210),
            out_of(66, 111),
            gone(b'p', 38),
            amount(112, -996_561),
            repair(),
        ]);
        Left {
            named: "a leaf left as it was",
            ops,
            amount: (90, -787_868),
        }
    }

    /// The repair leaves a node of the ranking by average as it was,
    /// with the two children that it had: one of them is a child of
    /// another node from there on.
    fn a_node_that_names_one() -> Left {
        let mut ops = made();
        ops.extend([
            amount(36, -849_527),
            pot(38),
            into(38, 39, 521_035),
            amount(37, 43_303),
            amount(7, -843_876),
            into(38, 61, 728_057),
            amount(62, 907_732),
            amount(64, 151_471),
            pot(66),
            amount(65, 730_700),
            amount(91, -151_865),
            amount(92, 637_448),
            amount(93, -687_638),
            pot(94),
            Op::Commit,
            gone(b'a', 65),
            gone(b'p', 38),
            amount(112, 602_062),
            amount(113, 387_494),
            amount(114, 465_352),
            repair(),
        ]);
        Left {
            named: "a node left as it was that names a node of the tree",
            ops,
            amount: (65, 730_700),
        }
    }

    /// What follows the repair, each with its name.
    ///
    /// - The commit, behind which the writer hands over.
    /// - The tree deleted with what it holds: in the commit of the
    ///   repair and in a later one.
    /// - The tree deleted and made again under its key, with entries
    ///   and a repair of its own: both in the commit of the repair,
    ///   both in a later commit, and each in a commit of its own.
    /// - The amount of the row put again, so that its rows are written
    ///   under their keys again; and then deleted again, with a repair
    ///   behind it.
    /// - The rankings read, behind the commit and behind a later one.
    /// - Two commits that write beside the tree and nothing in it.
    fn histories(left: &Left) -> Vec<(&'static str, Vec<Op>)> {
        let (number, sum) = left.amount;
        let with = |more: Vec<Op>| {
            let mut ops = left.ops.clone();
            ops.extend(more);
            ops
        };
        let again = || {
            vec![
                made_by_a_batch(),
                amount(120, 5),
                pot(121),
                into(121, 122, 9),
                Op::Commit,
                amount(123, -7),
                repair(),
                Op::Commit,
            ]
        };
        vec![
            ("the commit", with(vec![Op::Commit])),
            (
                "the tree deleted in the commit of the repair",
                with(vec![deleted(), Op::Commit]),
            ),
            (
                "the tree deleted in a later commit",
                with(vec![Op::Commit, deleted(), Op::Commit]),
            ),
            (
                "the tree deleted and made again in the commit of the repair",
                with([vec![deleted()], again()].concat()),
            ),
            (
                "the tree deleted and made again in a later commit",
                with([vec![Op::Commit, deleted()], again()].concat()),
            ),
            (
                "the tree deleted in a later commit and made again in the one after",
                with([vec![Op::Commit, deleted(), Op::Commit], again()].concat()),
            ),
            (
                "the amount of the row put again",
                with(vec![Op::Commit, amount(number, sum), Op::Commit]),
            ),
            (
                "the amount put again, deleted again, and the rankings repaired",
                with(vec![
                    Op::Commit,
                    amount(number, sum),
                    Op::Commit,
                    gone(b'a', number),
                    repair(),
                    Op::Commit,
                ]),
            ),
            (
                "the rankings read",
                with(
                    [
                        vec![Op::Commit],
                        rankings_read(),
                        vec![amount(124, 3), Op::Commit],
                        rankings_read(),
                    ]
                    .concat(),
                ),
            ),
            (
                "two commits beside the tree",
                with(vec![
                    Op::Commit,
                    beside(1),
                    Op::Commit,
                    beside(2),
                    Op::Commit,
                ]),
            ),
        ]
    }

    /// Every history is as on RocksDB to its end, on every grove
    /// version, with a hand-over at the kit's own size and with one
    /// behind every commit: every operation has the answer, the cost
    /// and the root hash of RocksDB, and the two hold the same records
    /// after each.
    #[test]
    fn what_follows_a_row_that_a_repair_left_is_as_on_rocksdb() {
        let mut ran = 0;
        for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
            for left in [a_leaf(), a_node_that_names_one()] {
                for (named, ops) in histories(&left) {
                    let named = format!("grove version {}, {}, {named}", number + 1, left.named);
                    let case = Case::of(1, grove_version, ops);
                    let writers = [
                        keeping_nothing(),
                        keeping_nothing_handing_over(Some(1), true),
                    ];
                    for writer in &writers {
                        alike_on(&named, &case, writer);
                        ran += 1;
                    }
                }
            }
        }
        assert_eq!(ran, GROVE_VERSIONS.len() * 2 * 10 * 2);
    }

    /// The two histories leave what they are named for. On a grove
    /// version that writes the removals of the repair as one operation,
    /// the hand-over behind the commit of the repair makes flat rows of
    /// the nodes that no node links: one in each ranking of the first
    /// history, and one in the second. On a version that writes each
    /// removal as an operation of its own it makes none.
    #[test]
    fn a_repair_leaves_rows_where_it_writes_its_removals_as_one_operation() {
        for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
            let indexed = &grove_version.grovedb_versions.operations.indexed_axis;
            let one_operation = indexed.reconcile_secondaries == 0;
            for (left, rows) in [(a_leaf(), 3), (a_node_that_names_one(), 1)] {
                let scratch = tempfile::tempdir().expect("a directory");
                let made = std::thread::scope(|scope| {
                    let applied = std::thread::Builder::new()
                        .stack_size(STACK_BYTES)
                        .spawn_scoped(scope, || {
                            let engine =
                                super::open_keeping_nothing(scratch.path(), &Options::default());
                            let engine = engine.expect("a new database on the writer");
                            engine.unkept_hand_over_at(1);
                            let db: GroveDb<LigninEngine> = GroveDb::from_engine(engine);
                            let mut transactions = Transactions::new(&db);
                            for op in left.ops.iter().chain([&Op::Commit]) {
                                let applied = transactions.apply(op, grove_version).unwrap();
                                applied.unwrap_or_else(|error| panic!("{op:?}: {error:?}"));
                            }
                            drop(transactions);
                            db.engine().unkept_made_whole().expect("the writer")[3]
                        });
                    applied.expect("a thread").join().expect("the history")
                });
                let expected = if one_operation { rows } else { 0 };
                assert_eq!(
                    made,
                    expected,
                    "grove version {}, {}: the nodes made flat rows",
                    number + 1,
                    left.named
                );
            }
        }
    }
}
