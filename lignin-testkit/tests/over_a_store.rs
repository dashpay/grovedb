//! The engine's writer over a page store on a file
//! (`LigninEngine::open_over_a_store`): what is written goes to the
//! store's log and into its pages, a close writes nothing, and the
//! store that is opened again holds every commit. A store that is
//! closed with commits in its log, or cut off with them, holds after
//! its open what a twin holds that was never closed.

use std::{collections::BTreeSet, path::Path, sync::atomic::Ordering::Relaxed};

use grovedb::{engine::lignin::LigninEngine, Element, GroveDb, RocksDbEngine};
use grovedb_version::version::{GroveVersion, GROVE_VERSIONS};
use lignin_testkit::{
    diff::state::{first_difference, stored, Record},
    golden::run::STACK_BYTES,
    workload::{Features, Op, Prove, Read as ReadOp, StreamEngine, Transactions, Workload},
};
use lignindb::{writer::Unlogged, Options};

type Grove = GroveDb<LigninEngine>;

const NOWHERE: &[&[u8]] = &[];
const TREE: &[&[u8]] = &[b"tree"];

fn item(n: u8) -> Element {
    Element::new_item(vec![n; 40])
}

/// The engine over the page store in `dir`, which hands nothing over
/// by itself: each test says where a hand-over is made.
fn open(dir: &std::path::Path) -> Grove {
    let engine = LigninEngine::open_over_a_store(dir, &Options::default());
    let engine = engine.expect("the engine over a page store on a file");
    engine.unkept_hand_over_at(usize::MAX);
    GroveDb::from_engine(engine)
}

fn put(db: &Grove, path: &[&[u8]], key: &[u8], element: Element) {
    let version = GroveVersion::latest();
    (db.insert(path, key, element, None, None, version))
        .unwrap()
        .expect("an insert");
}

fn get(db: &Grove, path: &[&[u8]], key: &[u8]) -> Element {
    let version = GroveVersion::latest();
    let read = db.get(path, key, None, version).unwrap();
    read.unwrap_or_else(|error| panic!("the read of {key:?}: {error}"))
}

fn root_hash(db: &Grove) -> [u8; 32] {
    let version = GroveVersion::latest();
    db.root_hash(None, version).unwrap().expect("a root hash")
}

fn hand_over(db: &Grove) {
    let handed = db.engine().unkept_hand_over();
    let handed = handed.expect("the engine writes through the writer");
    assert!(handed.expect("a hand-over"), "there were commits to make");
}

#[test]
fn what_is_written_is_read_after_the_store_is_opened_again() {
    let dir = tempfile::tempdir().expect("a directory");
    let root = {
        let db = open(dir.path());
        assert_eq!(db.engine().unkept_recovered(), None, "a store that is made");
        put(&db, NOWHERE, b"tree", Element::empty_tree());
        for n in 0..50 {
            put(&db, TREE, &[n], item(n));
        }
        hand_over(&db);
        assert!(db.engine().unkept_pages().expect("the writer's pages").0 > 0);
        // A commit behind the hand-over, which the close leaves in the
        // log.
        put(&db, TREE, b"last", item(99));
        root_hash(&db)
    };
    let db = open(dir.path());
    let recovered = db
        .engine()
        .unkept_recovered()
        .expect("a store that is opened");
    assert_eq!(recovered.commits, 1, "{recovered:?}");
    assert!(recovered.read > 0, "the commit changed nodes of the pages");
    assert_eq!(root_hash(&db), root);
    for n in 0..50 {
        assert_eq!(get(&db, TREE, &[n]), item(n));
    }
    assert_eq!(get(&db, TREE, b"last"), item(99));
    // A write behind the open is read from the layer, and from the
    // pages once it is handed over.
    put(&db, TREE, b"after", item(7));
    assert_eq!(get(&db, TREE, b"after"), item(7));
    let after = root_hash(&db);
    hand_over(&db);
    assert_eq!(get(&db, TREE, b"after"), item(7));
    assert_eq!(root_hash(&db), after);
    drop(db);
    let db = open(dir.path());
    let recovered = db
        .engine()
        .unkept_recovered()
        .expect("a store that is opened");
    assert_eq!((recovered.commits, recovered.read), (0, 0));
    assert_eq!(root_hash(&db), after);
}

#[test]
fn a_store_that_is_closed_with_every_commit_in_its_log_holds_them_after_its_open() {
    let dir = tempfile::tempdir().expect("a directory");
    let root = {
        let db = open(dir.path());
        put(&db, NOWHERE, b"tree", Element::empty_tree());
        put(&db, TREE, b"inner", Element::empty_tree());
        for n in 0..20 {
            put(&db, TREE, &[n], item(n));
            put(&db, &[b"tree", b"inner"], &[n], item(n));
        }
        // An item is written again and one is deleted, in the log too.
        put(&db, TREE, &[3], item(33));
        let version = GroveVersion::latest();
        (db.delete(TREE, &[4], None, None, version))
            .unwrap()
            .expect("a delete");
        assert_eq!(db.engine().unkept_pages().expect("pages").0, 0);
        root_hash(&db)
    };
    let db = open(dir.path());
    let recovered = db
        .engine()
        .unkept_recovered()
        .expect("a store that is opened");
    // The commit that entered the root Merk, the two trees, 40 items,
    // the item written again and the delete.
    assert_eq!(recovered.commits, 45, "{recovered:?}");
    assert_eq!(root_hash(&db), root);
    assert_eq!(get(&db, TREE, &[3]), item(33));
    assert_eq!(get(&db, &[b"tree", b"inner"], &[19]), item(19));
    let version = GroveVersion::latest();
    let gone = db.get(TREE, &[4], None, version).unwrap();
    assert!(gone.is_err(), "the deleted item is read: {gone:?}");
    assert!(db.engine().unkept_pages().expect("pages").0 > 0);
}

#[test]
fn a_directory_that_holds_something_else_is_refused() {
    let dir = tempfile::tempdir().expect("a directory");
    std::fs::write(dir.path().join("a file"), b"of another").expect("a file");
    let refused = LigninEngine::open_over_a_store(dir.path(), &Options::default());
    let refused = refused.expect_err("a directory that is not empty");
    assert!(refused.to_string().contains("not empty"), "{refused}");
}

/// The seed of the streams that the twins take.
const SEED: u64 = 1;
/// How many operations of a stream a twin takes at most, on the
/// latest grove version and on each earlier one.
const MOST: usize = 600;
const MOST_EARLIER: usize = 200;
/// How many bytes of groups a twin leaves outstanding before it hands
/// them over, where it hands over by itself.
const SMALL: usize = 4096;
/// How many times a twin that is closed or cut off is opened again
/// before the open that is compared.
const TIMES: usize = 2;

/// How a twin is treated between the parts of its stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Between {
    /// It is never closed.
    Open,
    /// It is closed, with what it did not hand over in its log.
    Closed,
    /// It is cut off: the next part goes on from a copy of its
    /// directory that was made while it was open, as a process that is
    /// ended leaves its files, with nothing that a close does.
    CutOff,
}

/// What a twin holds at its end.
struct Held {
    /// Every record it stores, as a walk from the root lists them.
    records: Vec<Record>,
    root: [u8; 32],
    /// The commits that it refused, by the reason ([`Unlogged::ALL`]).
    refused: [u64; 5],
    /// How many commits its opens made into pages.
    recovered: u64,
}

/// The engine over the page store in `dir`, which hands its commits
/// over where `at` bytes of their groups are outstanding: the twin
/// `named`.
fn open_at(named: &str, dir: &Path, at: usize) -> Grove {
    let engine = LigninEngine::open_over_a_store(dir, &Options::default());
    let engine = engine
        .unwrap_or_else(|error| panic!("{named}: the engine over a page store on a file: {error}"));
    engine.unkept_hand_over_at(at);
    GroveDb::from_engine(engine)
}

/// Whether `op` reads a subtree that it names by its prefix alone: a
/// chunk of a state sync, whose identifier holds the prefix and no
/// path. Behind an open the writer finds a Merk that an element hosts
/// through that element, which a caller that has the path tells it. A
/// reader that comes with the prefix alone is answered that nothing is
/// entered there, and that answer is kept for the prefix: the callers
/// that name the element afterwards are not heard. The twins leave
/// these reads out.
fn by_its_prefix_alone(op: &Op) -> bool {
    matches!(op, Op::Read(ReadOp::Prove(Prove::Chunk { .. })))
}

/// The first operations of `stream` up to the last commit among
/// `most` of them, without those that read a subtree by its prefix
/// alone ([`by_its_prefix_alone`]).
fn whole_blocks(stream: impl Iterator<Item = Op>, most: usize) -> Vec<Op> {
    let mut ops: Vec<Op> = stream.take(most).collect();
    let last = ops.iter().rposition(|op| matches!(op, Op::Commit));
    ops.truncate(last.map_or(0, |last| last + 1));
    ops.retain(|op| !by_its_prefix_alone(op));
    ops
}

/// `ops` in `TIMES + 1` parts, each of which ends with a commit.
fn parts(ops: &[Op]) -> Vec<&[Op]> {
    let commits: Vec<usize> = (ops.iter().enumerate())
        .filter(|(_, op)| matches!(op, Op::Commit))
        .map(|(at, _)| at + 1)
        .collect();
    let mut parts = Vec::new();
    let mut from = 0;
    for part in 1..=TIMES {
        let to = commits[commits.len() * part / (TIMES + 1)];
        parts.push(&ops[from..to]);
        from = to;
    }
    parts.push(&ops[from..]);
    parts
}

/// Applies `ops` to `db` as one stream of transactions. What an
/// operation fails with is the stream's own: a twin fails with the
/// same.
fn load<E: StreamEngine>(db: &GroveDb<E>, ops: &[Op], version: &GroveVersion) {
    let mut transactions = Transactions::new(db);
    for op in ops {
        let _ = transactions.apply(op, version).unwrap();
    }
}

fn held<E: StreamEngine>(db: &GroveDb<E>, version: &GroveVersion) -> (Vec<Record>, [u8; 32]) {
    let transaction = db.start_transaction();
    let listed = stored(db, &transaction, version, &BTreeSet::new());
    let listed = listed.expect("a listing of the store");
    let root = db.root_hash(Some(&transaction), version).unwrap();
    (listed.records, root.expect("a root hash"))
}

fn copy_of(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("a directory");
    for entry in std::fs::read_dir(from).expect("a directory") {
        let entry = entry.expect("an entry");
        let (path, into) = (entry.path(), to.join(entry.file_name()));
        match path.is_dir() {
            true => copy_of(&path, &into),
            false => drop(std::fs::copy(&path, &into).expect("a copy of a file")),
        }
    }
}

/// The twin that takes `ops` over a page store on a file, treated as
/// `between` says between the parts of the stream and before it is
/// read at its end.
fn twin(named: &str, ops: &[Op], version: &GroveVersion, at: usize, between: Between) -> Held {
    let scratch = tempfile::tempdir().expect("a directory");
    let mut dir = scratch.path().join("0");
    std::fs::create_dir(&dir).expect("a directory");
    let (mut refused, mut recovered) = ([0; 5], 0);
    let mut count = |db: &Grove| {
        let counts = db.engine().unkept_counts().expect("the writer");
        for (sum, count) in refused.iter_mut().zip(&counts.unlogged) {
            *sum += count.load(Relaxed);
        }
        recovered += db
            .engine()
            .unkept_recovered()
            .map_or(0, |made| made.commits);
    };
    let parts = parts(ops);
    let mut db = open_at(named, &dir, at);
    for (number, part) in parts.iter().enumerate() {
        load(&db, part, version);
        match between {
            Between::Open => {}
            Between::Closed => {
                count(&db);
                drop(db);
                db = open_at(named, &dir, at);
            }
            Between::CutOff => {
                count(&db);
                let next = scratch.path().join((number + 1).to_string());
                copy_of(&dir, &next);
                drop(db);
                dir = next;
                db = open_at(named, &dir, at);
            }
        }
    }
    count(&db);
    let (records, root) = held(&db, version);
    Held {
        records,
        root,
        refused,
        recovered,
    }
}

/// Holds `other` to `never`, the twin that was never closed: every
/// record, the root hash, and the commits that each refused.
fn same(named: &str, never: &Held, other: &Held) {
    if let Some((was, is)) = first_difference(&never.records, &other.records) {
        let text = |record: Option<&Record>| record.map_or("nothing".to_owned(), Record::text);
        panic!(
            "{named}: the twins store otherwise:\n  never closed: {}\n  the other:    {}",
            text(was),
            text(is)
        );
    }
    assert_eq!(never.root, other.root, "{named}: the root hash");
    assert_eq!(never.refused, other.refused, "{named}: the commits refused");
}

/// The workloads of the suite of which a store on a file refuses a
/// commit, each with how many it refuses by the reason
/// ([`Unlogged::ALL`]) in the first [`MOST`] operations of its stream
/// for [`SEED`], on the latest grove version. A commit is refused where
/// its group would not say all of it in the form that the pages keep
/// (`lignindb::writer::Unlogged`): the list is empty on the day the
/// commits state it.
const REFUSED: &[(&str, [u64; 5])] = &[
    ("index-rekey", [6, 0, 0, 0, 0]),
    ("moves", [7, 0, 0, 0, 0]),
    ("conditional-writes", [0, 0, 1, 0, 0]),
];

/// Each workload of the kit's suite over a page store on a file: a
/// twin that is closed with commits in its log, and one that is cut
/// off with them, hold after their open what a twin holds that was
/// never closed: every record and the root hash. A workload of which
/// no commit is refused holds on RocksDB what the twins hold.
fn the_twins_of(version: &'static GroveVersion, most: usize) -> Vec<(&'static str, [u64; 5])> {
    let mut refused = Vec::new();
    let mut recovered = [0; 3];
    let number = GROVE_VERSIONS
        .iter()
        .position(|known| std::ptr::eq(known, version))
        .map_or(0, |at| at + 1);
    for workload in Workload::suite(Features::for_grove_version(version)) {
        let commits = |ops: &[Op]| ops.iter().filter(|op| matches!(op, Op::Commit)).count();
        let mut ops = whole_blocks(workload.stream(SEED), most);
        // A stream whose first operations hold too few commits to be
        // closed between them is taken further.
        if commits(&ops) <= TIMES {
            ops = whole_blocks(workload.stream(SEED), MOST);
        }
        let commits = commits(&ops);
        assert!(commits > TIMES, "{}: {commits} commits", workload.name());
        let named = format!("grove version {number}, {}, never closed", workload.name());
        let never = twin(&named, &ops, version, SMALL, Between::Open);
        eprintln!("TWIN {named}: refused {:?}", never.refused);
        assert_eq!(never.recovered, 0);
        let others = [
            (Between::Closed, usize::MAX),
            (Between::Closed, SMALL),
            (Between::CutOff, SMALL),
        ];
        for (kind, (between, at)) in others.into_iter().enumerate() {
            let named = format!(
                "grove version {number}, {}, {between:?}, a hand-over at {at} bytes",
                workload.name()
            );
            let other = twin(&named, &ops, version, at, between);
            eprintln!(
                "TWIN {named}: refused {:?}, recovered {}",
                other.refused, other.recovered
            );
            same(&named, &never, &other);
            recovered[kind] += other.recovered;
        }
        if never.refused == [0; 5] {
            let scratch = tempfile::tempdir().expect("a directory");
            let rocks = GroveDb::<RocksDbEngine>::open_with_engine(scratch.path());
            let rocks = rocks.expect("a database on RocksDB");
            for part in parts(&ops) {
                load(&rocks, part, version);
            }
            let (records, root) = held(&rocks, version);
            if let Some((was, is)) = first_difference(&records, &never.records) {
                let text =
                    |record: Option<&Record>| record.map_or("nothing".to_owned(), Record::text);
                panic!(
                    "{}: RocksDB stores otherwise:\n  RocksDB:  {}\n  LigninDB: {}",
                    workload.name(),
                    text(was),
                    text(is)
                );
            }
            assert_eq!(
                root,
                never.root,
                "{}: the root hash on RocksDB",
                workload.name()
            );
        } else {
            refused.push((workload.name(), never.refused));
        }
    }
    // Each kind of twin had commits in its log at an open.
    assert!(
        recovered.iter().all(|commits| *commits > 0),
        "{recovered:?}"
    );
    refused
}

fn on_a_large_stack<T: Send>(work: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|scope| {
        let thread = std::thread::Builder::new().stack_size(STACK_BYTES);
        let thread = thread.spawn_scoped(scope, work).expect("a thread");
        thread.join().expect("the work ends")
    })
}

#[test]
fn a_store_closed_or_cut_off_with_commits_in_its_log_holds_what_its_twin_holds_that_was_never_closed(
) {
    let latest = &GROVE_VERSIONS[GROVE_VERSIONS.len() - 1];
    let refused = on_a_large_stack(|| the_twins_of(latest, MOST));
    println!("refused on a file, by {:?}: {refused:?}", Unlogged::ALL);
    assert_eq!(refused, REFUSED);
}

#[test]
fn the_twins_hold_the_same_on_every_earlier_grove_version() {
    for version in &GROVE_VERSIONS[..GROVE_VERSIONS.len() - 1] {
        on_a_large_stack(|| the_twins_of(version, MOST_EARLIER));
    }
}
