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
    GroveDb,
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
/// such a child. Both cursors of the subtree show the node and the
/// records on the writer as on today's engine, after the child is made
/// and after each value that is appended beside it, and the delete of
/// the tree with what it holds is answered and charged the same.
#[test]
fn a_keyed_child_beside_flat_records_is_walked_and_deleted_as_on_todays_engine() {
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
        let (wanted, got) = (flat_walked(&kept, in_tree), flat_walked(&unkept, in_tree));
        assert_eq!(got, wanted, "the cursor of the records, {stage}");
        wanted.len()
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
