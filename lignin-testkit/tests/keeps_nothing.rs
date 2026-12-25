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
    GroveDb,
};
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
            let hash = |db: &Grove, through| db.root_hash(Some(through), version).value;
            let (wanted, got) = (hash(&kept, &here), hash(&unkept, &there));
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
