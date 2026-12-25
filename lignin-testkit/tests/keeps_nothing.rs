//! The writer that keeps nothing (`lignindb::writer`), held to today's
//! engine on the reference workload: the same blocks are applied to two
//! copies of one loaded database, one written by today's transaction and
//! one through the writer, and every operation's answer and cost and the
//! root hash after every block are compared.

use std::path::Path;

use grovedb::{engine::lignin::LigninEngine, GroveDb};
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
            let wanted = apply(&kept, op, Some(&here), version);
            let got = apply(&unkept, op, Some(&there), version);
            let place = format!("block {block}, operation {at}: {op:?}");
            assert_eq!(
                format!("{:?}", got.value),
                format!("{:?}", wanted.value),
                "the answer of {place}"
            );
            assert_eq!(got.cost, wanted.cost, "the cost of {place}");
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
