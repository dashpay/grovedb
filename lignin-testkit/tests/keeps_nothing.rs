//! The writer that keeps nothing (`lignindb::writer`), held to today's
//! engine on the reference workload: the same blocks are applied to two
//! copies of one loaded database, one written by today's transaction and
//! one through the writer, and every operation's answer and cost and the
//! root hash after every block are compared. A second run makes each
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

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("a directory");
    for entry in std::fs::read_dir(from).expect("a directory") {
        let entry = entry.expect("an entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("a kind").is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).expect("a copy");
        }
    }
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

/// Applies the blocks to both copies and compares. With `scoped` each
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
    {
        let engine = LigninEngine::open_with(&kept, &Options::default()).expect("a new database");
        let db: Grove = GroveDb::from_engine(engine);
        // The block that sets the contract up, and the load.
        for _ in 0..=loaded_blocks {
            let transaction = db.start_transaction();
            for op in next_block(&mut stream) {
                let applied = apply(&db, &op, Some(&transaction), version);
                applied.value.expect("an operation of the load");
            }
            (db.commit_transaction(transaction).value).expect("the commit of a loaded block");
        }
    }
    copy_dir(&kept, &unkept);
    let kept = LigninEngine::open_with(&kept, &Options::default()).expect("the loaded database");
    let kept: Grove = GroveDb::from_engine(kept);
    let unkept = LigninEngine::open_keeping_nothing(&unkept, &Options::default());
    let unkept: Grove = GroveDb::from_engine(unkept.expect("the copy of the loaded database"));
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
        drop(LigninEngine::open_with(&kept, &Options::default()).expect("a new database"));
        copy_dir(&kept, &unkept);
        let kept = LigninEngine::open_with(&kept, &Options::default()).expect("the database");
        let kept: Grove = GroveDb::from_engine(kept);
        let unkept = LigninEngine::open_keeping_nothing(&unkept, &Options::default());
        let unkept: Grove = GroveDb::from_engine(unkept.expect("the copy of the database"));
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
    drop(LigninEngine::open_with(&kept, &Options::default()).expect("a new database"));
    copy_dir(&kept, &unkept);
    let kept = LigninEngine::open_with(&kept, &Options::default()).expect("the database");
    let kept: Grove = GroveDb::from_engine(kept);
    let unkept = LigninEngine::open_keeping_nothing(&unkept, &Options::default());
    let unkept: Grove = GroveDb::from_engine(unkept.expect("the copy of the database"));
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
    let unkept = LigninEngine::open_keeping_nothing(scratch.path(), &Options::default());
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
    let unkept = LigninEngine::open_keeping_nothing(scratch.path(), &Options::default());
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
    drop(LigninEngine::open_with(&kept, &Options::default()).expect("a new database"));
    copy_dir(&kept, &unkept);
    let kept = LigninEngine::open_with(&kept, &Options::default()).expect("the database");
    let kept: Grove = GroveDb::from_engine(kept);
    let unkept = LigninEngine::open_keeping_nothing(&unkept, &Options::default());
    let unkept: Grove = GroveDb::from_engine(unkept.expect("the copy of the database"));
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
    {
        let engine = LigninEngine::open_with(&kept, &Options::default()).expect("a new database");
        let db: Grove = GroveDb::from_engine(engine);
        // Two values fill the buffer of the tree, which is then made a
        // chunk and emptied.
        let tree = grovedb::Element::empty_bulk_append_tree(1).expect("a chunk power");
        (db.insert(nowhere, b"bulk", tree, None, None, version))
            .unwrap()
            .expect("a tree");
        append(&db, 1);
    }
    copy_dir(&kept, &unkept);
    let kept = LigninEngine::open_with(&kept, &Options::default()).expect("the database");
    let kept: Grove = GroveDb::from_engine(kept);
    let unkept = LigninEngine::open_keeping_nothing(&unkept, &Options::default());
    let unkept: Grove = GroveDb::from_engine(unkept.expect("the copy of the database"));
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

/// A database on RocksDB that `fill` wrote, and a database that `fill`
/// wrote on today's engine, opened on the writer that keeps nothing:
/// what `fill` wrote is in the writer's pages.
fn rocksdb_and_unkept(scratch: &Path, fill: impl Fn(&dyn Filled)) -> (Rocks, Grove) {
    let (rocks, unkept) = (scratch.join("rocksdb"), scratch.join("unkept"));
    let rocks = Rocks::open_with_engine(&rocks).expect("a new database");
    fill(&rocks);
    {
        let engine = LigninEngine::open_with(&unkept, &Options::default()).expect("a new database");
        fill(&Grove::from_engine(engine));
    }
    let unkept = LigninEngine::open_keeping_nothing(&unkept, &Options::default());
    (rocks, GroveDb::from_engine(unkept.expect("the database")))
}

/// What a database is filled through, on either engine: a tree made
/// under a key of the tree at a path, an item put there, and a value
/// appended to a tree that keeps flat records.
trait Filled {
    fn tree(&self, at: &[&[u8]], key: &[u8], tree: grovedb::Element, version: &GroveVersion);
    fn item(&self, at: &[&[u8]], key: &[u8], version: &GroveVersion);
    fn appended(&self, kind: FlatKind, at: &[&[u8]], value: u8, version: &GroveVersion);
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
                    let fresh = LigninEngine::open_keeping_nothing(&fresh, &Options::default());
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
