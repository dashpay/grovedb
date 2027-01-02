//! The engine's writer over a page store on a file
//! (`LigninEngine::open_over_a_store`): what is written goes to the
//! store's log and into its pages, a close writes nothing, and the
//! store that is opened again holds every commit. A store that is
//! closed with commits in its log, or cut off with them, holds after
//! its open what a twin holds that was never closed.

use std::{collections::BTreeSet, path::Path, sync::atomic::Ordering::Relaxed};

use grovedb::{
    engine::{lignin::LigninEngine, Engine},
    reference_path::ReferencePathType,
    Element, GroveDb, PathQuery, Query, RocksDbEngine,
};
use grovedb_costs::OperationCost;
use grovedb_merk::{element::tree_type::ElementTreeTypeExtensions, TreeType};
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

/// The open of the store is tried behind every commit: behind one
/// that stays in the log, and behind one that a hand-over follows at
/// once, before that hand-over takes its group. A store that is cut
/// off between the append of a group and the hand-over opens from the
/// log with that group in it. A build with debug assertions tries by
/// itself, and one without them where it is asked to.
#[test]
fn an_open_is_tried_behind_every_commit_also_where_a_hand_over_follows_at_once() {
    // A hand-over that is never due, and one that is due behind every
    // commit.
    for at in [usize::MAX, 1] {
        let dir = tempfile::tempdir().expect("a directory");
        let db = open(dir.path());
        let engine = db.engine();
        engine.unkept_hand_over_at(at);
        let tried = || engine.unkept_dry_runs().expect("the writer");
        let commits = || {
            let counts = engine.unkept_counts().expect("the writer");
            counts.groups.load(Relaxed)
        };
        if !cfg!(debug_assertions) {
            put(&db, NOWHERE, b"untried", item(0));
            assert_eq!(tried(), 0, "a build that tries nothing by itself");
            engine.unkept_try_every_commit();
        }
        let before = (tried(), commits());
        put(&db, NOWHERE, b"tree", Element::empty_tree());
        for n in 0..8 {
            put(&db, TREE, &[n], item(n));
        }
        let (tries, written) = (tried() - before.0, commits() - before.1);
        assert_eq!(written, 9, "one commit for each insert");
        assert_eq!(tries, written, "a hand-over at {at} bytes");
        // Where every commit was handed over, none is left to make.
        let left = engine.unkept_hand_over().expect("the writer");
        assert_eq!(left.expect("a hand-over"), at == usize::MAX);
        assert_eq!(engine.unkept_spared_under_a_drop(), Some([0, 0]));
    }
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
    refused: [u64; 6],
    /// How many commits its opens made into pages.
    recovered: u64,
    /// How often the dry run of an open left out what lies under a
    /// drop: the dry runs, and the differences. A build without debug
    /// assertions asks for no dry run.
    spared: [u64; 2],
    /// The nodes that a record of a group named and that the group did
    /// not state, over its write-backs: those whose place was known,
    /// and those whose page was read for it.
    places: [u64; 2],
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
    let (mut refused, mut recovered, mut spared) = ([0; 6], 0, [0; 2]);
    let mut places = [0; 2];
    let mut count = |db: &Grove| {
        let held = db.engine().unkept_places_held();
        for (sum, count) in places.iter_mut().zip(held.expect("the writer")) {
            *sum += count;
        }
        let counts = db.engine().unkept_counts().expect("the writer");
        for (sum, count) in refused.iter_mut().zip(&counts.unlogged) {
            *sum += count.load(Relaxed);
        }
        let left_out = db.engine().unkept_spared_under_a_drop();
        for (sum, count) in spared.iter_mut().zip(left_out.expect("the writer")) {
            *sum += count;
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
        spared,
        places,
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
const REFUSED: &[(&str, [u64; 6])] = &[
    ("index-rekey", [6, 0, 0, 0, 0, 0]),
    ("moves", [7, 0, 0, 0, 0, 0]),
    ("conditional-writes", [0, 0, 1, 0, 0, 0]),
];

/// Each workload of the kit's suite over a page store on a file: a
/// twin that is closed with commits in its log, and one that is cut
/// off with them, hold after their open what a twin holds that was
/// never closed: every record and the root hash. A workload of which
/// no commit is refused holds on RocksDB what the twins hold.
fn the_twins_of(version: &'static GroveVersion, most: usize) -> Vec<(&'static str, [u64; 6])> {
    let mut refused = Vec::new();
    let mut recovered = [0; 3];
    let mut spared = [0; 2];
    let mut places = [0; 2];
    let mut left_out = |twin: &Held| {
        for (sum, count) in spared.iter_mut().zip(twin.spared) {
            *sum += count;
        }
        for (sum, count) in places.iter_mut().zip(twin.places) {
            *sum += count;
        }
    };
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
        left_out(&never);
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
            left_out(&other);
        }
        if never.refused == [0; 6] {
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
    println!(
        "grove version {number}: the dry run of the open left out what lies under a drop in {} \
         dry runs, {} differences",
        spared[0], spared[1]
    );
    println!(
        "grove version {number}: the write-backs knew the place of {} nodes that a record named \
         and no commit stated, and read a page for {} more",
        places[0], places[1]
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

/// How deep the trees of a chain lie, one inside the other.
const DEPTH: usize = 5;

/// A number as a tree stores it: a sum item where the tree takes sums,
/// and an item otherwise.
fn number(sums: bool, number: i64) -> Element {
    match sums {
        true => Element::new_sum_item(number),
        false => Element::new_item(number.to_be_bytes().to_vec()),
    }
}

/// What a history asks of a call that writes.
#[derive(Debug, Clone, Copy)]
enum Asked {
    /// The call is taken.
    Taken,
    /// GroveDB refuses the call itself, before a commit.
    Refused,
    /// The call changes no hash. It is taken: its commit brings each
    /// host on its path, and the way to one that no record of the log
    /// leads to.
    NoHash,
}

/// The calls of a history over a store on a file, each held to what
/// the history asks of it and to the store that is cut off behind it.
struct Chains<'a> {
    db: &'a Grove,
    dir: &'a Path,
    scratch: &'a Path,
    version: &'static GroveVersion,
    /// How many calls wrote, how many of them were taken, and how
    /// many GroveDB refused itself.
    wrote: usize,
    taken: usize,
    refused_above: usize,
}

impl Chains<'_> {
    /// Holds a call that writes to what the history asks of it: it is
    /// taken; or GroveDB refuses it itself, with an error that is none
    /// of the store's. Whatever it was, the store that is cut off
    /// behind it opens and holds every record that this one holds.
    fn wrote(&mut self, named: String, asked: Asked, error: Option<String>) {
        let reason = |error: &String| {
            let mut reasons = Unlogged::ALL.iter().copied();
            reasons.find(|why| error.contains(&why.to_string()))
        };
        match (asked, &error) {
            (Asked::Taken | Asked::NoHash, None) => self.taken += 1,
            (Asked::Refused, Some(error))
                if reason(error).is_none() && !error.contains("lignindb") =>
            {
                self.refused_above += 1;
            }
            _ => panic!(
                "call {} {named} is asked to be {asked:?} and answers {error:?}",
                self.wrote
            ),
        }
        self.cut_off(&named);
    }

    /// The store that is cut off here opens and holds every record
    /// that this one holds.
    fn cut_off(&mut self, named: &str) {
        let copy = self.scratch.join(self.wrote.to_string());
        copy_of(self.dir, &copy);
        let cut_off = open_at(named, &copy, SMALL);
        let (records, root) = held(self.db, self.version);
        let (theirs, their_root) = held(&cut_off, self.version);
        if let Some((was, is)) = first_difference(&records, &theirs) {
            let text = |record: Option<&Record>| record.map_or("nothing".to_owned(), Record::text);
            panic!(
                "call {} {named}: the store that is cut off behind it holds otherwise:\n  open: \
                 {}\n  cut off: {}",
                self.wrote,
                text(was),
                text(is)
            );
        }
        assert_eq!(
            root, their_root,
            "call {} {named}: the root hash",
            self.wrote
        );
        drop(cut_off);
        std::fs::remove_dir_all(&copy).expect("the copy is removed");
        self.wrote += 1;
    }

    fn named(call: &str, path: &[Vec<u8>], key: &[u8]) -> String {
        let mut name = String::from(call);
        for segment in path.iter().map(Vec::as_slice).chain([key]) {
            name.push('/');
            name.push_str(&String::from_utf8_lossy(segment));
        }
        name
    }

    /// An insert that is taken.
    fn insert(&mut self, path: &[Vec<u8>], key: &[u8], element: Element) {
        self.insert_asked(Asked::Taken, path, key, element);
    }

    fn insert_asked(&mut self, asked: Asked, path: &[Vec<u8>], key: &[u8], element: Element) {
        let at: Vec<&[u8]> = path.iter().map(Vec::as_slice).collect();
        let inserted = self
            .db
            .insert(at.as_slice(), key, element, None, None, self.version);
        let error = inserted.unwrap().err().map(|error| error.to_string());
        self.wrote(Self::named("insert", path, key), asked, error);
    }

    /// A delete that is taken.
    fn delete(&mut self, path: &[Vec<u8>], key: &[u8]) {
        self.delete_asked(Asked::Taken, path, key);
    }

    fn delete_asked(&mut self, asked: Asked, path: &[Vec<u8>], key: &[u8]) {
        let at: Vec<&[u8]> = path.iter().map(Vec::as_slice).collect();
        let deleted = self.db.delete(at.as_slice(), key, None, None, self.version);
        let error = deleted.unwrap().err().map(|error| error.to_string());
        self.wrote(Self::named("delete", path, key), asked, error);
    }

    /// The calls of GroveDB's own history of a chain of five trees
    /// under `top`, each made by `make`: the deepest is written into,
    /// an item is written twice with the same value, what a tree
    /// refuses is asked of it, each Merk above is written into beside
    /// the tree that it holds, and the deepest tree is emptied and
    /// written into again.
    fn chain(&mut self, top: &[u8], make: fn() -> Element, sums: bool) {
        let below = (2..=DEPTH).map(|level| format!("level {level}").into_bytes());
        let path: Vec<Vec<u8>> = std::iter::once(top.to_vec()).chain(below).collect();
        for level in 0..DEPTH {
            self.insert(&path[..level], &path[level], make());
        }
        let beside = [top, b" beside"].concat();
        self.insert(&path, b"item", Element::new_item(vec![0; 9]));
        self.insert(&path, b"long", Element::new_item(vec![7; 300]));
        self.insert(&path, b"plus", number(sums, 41));
        self.insert(&path, b"minus", number(sums, -17));
        let both = match sums {
            true => Element::new_item_with_sum_item(b"both".to_vec(), 5),
            false => Element::new_item(b"both".to_vec()),
        };
        self.insert(&path, b"both", both);
        let mut target = path.clone();
        target.push(b"item".to_vec());
        let reference = ReferencePathType::AbsolutePathReference(target);
        self.insert(&path, b"reference", Element::new_reference(reference));
        self.insert(&path, b"unwritten", make());
        self.insert(&path, b"item", Element::new_item(vec![1; 40]));
        let same = Element::new_item(vec![1; 40]);
        self.insert_asked(Asked::NoHash, &path, b"item", same);
        self.delete(&path, b"plus");
        if !sums {
            let no_sum = Element::new_sum_item(1);
            self.insert_asked(Asked::Refused, &path, b"no sum", no_sum);
        }
        self.delete_asked(Asked::Refused, &path, b"nothing");
        let mut nowhere = path.clone();
        nowhere.push(b"nothing".to_vec());
        let item = Element::new_item(vec![2; 5]);
        self.insert_asked(Asked::Refused, &nowhere, b"item", item);
        for level in (0..DEPTH).rev() {
            let above = level > 0 && sums;
            self.insert(&path[..level], &beside, number(above, level as i64 + 1));
        }
        for level in [3, 1] {
            self.delete(&path[..level], &beside);
        }
        let keys: [&[u8]; 6] = [
            b"reference",
            b"both",
            b"item",
            b"long",
            b"minus",
            b"unwritten",
        ];
        for key in keys {
            self.delete(&path, key);
        }
        self.insert(&path, b"again", number(sums, 3));
    }
}

/// A write that changes no hash above it leaves a commit that states
/// a node of a hosted Merk and nothing of the elements over it: the
/// commit brings each host. An open has the log and the pages, and
/// comes to a node through the records of the log alone: where the
/// log holds no record on the way to a host, the commit brings that
/// way too. The calls of GroveDB's history of nested inserts, which
/// writes an item twice with one value five trees deep, over chains
/// of trees, of sum trees and of trees with a wide sum, with a
/// hand-over at [`SMALL`] bytes: behind every call that writes, the
/// store that is cut off there opens and holds every record that the
/// open one holds. Each call is held to what the history asks of it.
/// It is taken; or GroveDB refuses it itself: the delete of a key that
/// is not there, the insert under a path that is not there, the sum
/// item in a tree that takes no sums. The store refuses none, and one
/// commit at least brings a way. No dry run is asked: this holds in a
/// build without debug assertions, where nothing else tells.
#[test]
fn a_store_that_is_cut_off_behind_any_write_of_nested_chains_opens_with_every_record() {
    let version = GroveVersion::latest();
    let scratch = tempfile::tempdir().expect("a directory");
    let dir = scratch.path().join("store");
    std::fs::create_dir(&dir).expect("a directory");
    let db = open_at("chains", &dir, SMALL);
    let mut chains = Chains {
        db: &db,
        dir: &dir,
        scratch: scratch.path(),
        version,
        wrote: 0,
        taken: 0,
        refused_above: 0,
    };
    let kinds: [(fn() -> Element, bool); 3] = [
        (Element::empty_tree, false),
        (Element::empty_sum_tree, true),
        (Element::empty_big_sum_tree, true),
    ];
    for (first, (make, sums)) in kinds.into_iter().enumerate() {
        let top = format!("chain {first:02} 00").into_bytes();
        chains.chain(&top, make, sums);
    }
    let (wrote, taken, above) = (chains.wrote, chains.taken, chains.refused_above);
    let counts = db.engine().unkept_counts().expect("the writer");
    let (ways, brought) = (counts.ways.load(Relaxed), counts.ways_brought.load(Relaxed));
    println!(
        "{wrote} calls wrote: {taken} were taken and GroveDB refused {above} itself; {ways} \
         commits brought the way to a node, {brought} nodes on it"
    );
    let refused = counts.unlogged.each_ref();
    assert_eq!(refused.map(|count| count.load(Relaxed)), [0; 6]);
    assert!(ways > 0, "no commit brought the way to a host");
    // Closed and opened again, it holds what it held.
    let (records, root) = held(&db, version);
    drop(db);
    let db = open_at("chains", &dir, SMALL);
    let (again, root_again) = held(&db, version);
    assert!(first_difference(&records, &again).is_none());
    assert_eq!(root, root_again);
}

const UPPER: &[&[u8]] = &[b"upper"];
const SUMS: &[u8] = b"sums";
const CONVERTED: &[&[u8]] = &[b"upper", SUMS];

/// One write of the history of a conversion.
#[derive(Debug, Clone)]
enum Step {
    Insert(&'static [&'static [u8]], Vec<u8>, Element),
    Convert,
}

/// Makes `step` on `db`: what it costs.
fn step<E: StreamEngine>(db: &GroveDb<E>, version: &GroveVersion, step: &Step) -> OperationCost {
    let made = match step {
        Step::Insert(path, key, element) => {
            db.insert(*path, key, element.clone(), None, None, version)
        }
        Step::Convert => db.convert_to_big_sum_tree(UPPER, SUMS, None, version),
    };
    made.value
        .unwrap_or_else(|error| panic!("{step:?}: {error}"));
    made.cost
}

/// What a store holds at one moment of the history: every record, the
/// root hash, and the proof of a query for all that the converted tree
/// holds.
struct Moment {
    records: Vec<Record>,
    root: [u8; 32],
    proof: Vec<u8>,
}

fn all_of_the_tree() -> PathQuery {
    let mut all = Query::new();
    all.insert_all();
    let path = CONVERTED.iter().map(|segment| segment.to_vec()).collect();
    PathQuery::new_unsized(path, all)
}

fn moment<E: StreamEngine>(db: &GroveDb<E>, version: &GroveVersion) -> Moment {
    let (records, root) = held(db, version);
    let proof = db.prove_query(&all_of_the_tree(), None, version).unwrap();
    Moment {
        records,
        root,
        proof: proof.expect("a proof"),
    }
}

/// Holds the store `db` to what RocksDB held at the same moment: the
/// tree type that the store has of the converted tree is that of its
/// element, which is `wide`; the root hash, every record and the proof
/// are RocksDB's; and the proof verifies to that root.
fn held_as(named: &str, db: &Grove, version: &GroveVersion, wide: TreeType, theirs: &Moment) {
    let element = db.get(UPPER, SUMS, None, version).unwrap();
    let element = element.unwrap_or_else(|error| panic!("{named}: the tree: {error}"));
    assert_eq!(element.tree_type(), Some(wide), "{named}: the element");
    let engine = db.engine();
    let transaction = engine.start_read_transaction();
    let handle = engine
        .subtree(CONVERTED.into(), None, &transaction)
        .unwrap();
    let entry = handle.entry().expect("the store answers");
    let entry = entry.unwrap_or_else(|| panic!("{named}: the tree is entered"));
    let entered = entry.tree_type().expect("a tree type");
    assert_eq!(entered, wide, "{named}: the tree type that the store has");
    drop(handle);
    let ours = moment(db, version);
    assert_eq!(ours.root, theirs.root, "{named}: the root hash");
    if let Some((was, is)) = first_difference(&theirs.records, &ours.records) {
        let text = |record: Option<&Record>| record.map_or("nothing".to_owned(), Record::text);
        panic!(
            "{named}: the records:\n  RocksDB: {}\n  the store: {}",
            text(was),
            text(is)
        );
    }
    assert_eq!(ours.proof, theirs.proof, "{named}: the proof");
    let verified = GroveDb::verify_query(&ours.proof, &all_of_the_tree(), version);
    let (proved, rows) = verified.unwrap_or_else(|error| panic!("{named}: the proof: {error}"));
    assert_eq!(
        proved, theirs.root,
        "{named}: the root that the proof proves"
    );
    assert!(!rows.is_empty(), "{named}: the proof proves the records");
}

/// A tree is converted in place, which states its subtree anew as a
/// tree of another type, and the store is cut off or closed with that
/// commit in its log. The store that is opened has the tree as a tree
/// of the new type: the type that the store has of it is that of its
/// element; the root hash, every record and the proof of a query for
/// all the tree holds are what RocksDB has behind the same writes; and
/// the writes behind the open cost what they cost on RocksDB, one of
/// them a number that only a tree of the new type takes.
///
/// So with the tree in the pages before it is converted and with the
/// tree in the log alone, on every grove version that converts, and
/// for each tree type that is converted and hosts one subtree. The
/// open is tried behind every commit, and the store refuses none.
#[test]
fn a_tree_that_is_converted_has_its_new_type_in_the_store_that_is_opened() {
    let kinds: [fn() -> Element; 5] = [
        Element::empty_sum_tree,
        Element::empty_count_sum_tree,
        Element::empty_provable_sum_tree,
        Element::empty_provable_count_sum_tree,
        Element::empty_provable_count_provable_sum_tree,
    ];
    let converts =
        |version: &&GroveVersion| Features::for_grove_version(version).convert_to_big_sum_tree;
    let versions: Vec<&GroveVersion> = GROVE_VERSIONS.iter().filter(converts).collect();
    assert!(!versions.is_empty(), "no grove version converts");
    let mut runs = 0;
    for version in versions {
        for (kind, make) in kinds.into_iter().enumerate() {
            for in_pages in [false, true] {
                let named = format!("the tree type {kind}, in the pages: {in_pages}");
                let scratch = tempfile::tempdir().expect("a directory");
                let dir = scratch.path().join("store");
                std::fs::create_dir(&dir).expect("a directory");
                let rocks_dir = tempfile::tempdir().expect("a directory");
                let rocks = GroveDb::<RocksDbEngine>::open_with_engine(rocks_dir.path());
                let rocks = rocks.expect("a store of RocksDB");
                let db = open(&dir);
                db.engine().unkept_try_every_commit();
                // Each write on both: it costs the same.
                let both =
                    |db: &Grove, named: &str, made: &Step, theirs: Option<&OperationCost>| {
                        let theirs =
                            theirs.map_or_else(|| step(&rocks, version, made), Clone::clone);
                        let ours = step(db, version, made);
                        assert_eq!(ours, theirs, "{named}: the cost of {made:?}");
                        theirs
                    };
                let mut before = vec![
                    Step::Insert(NOWHERE, b"lower".to_vec(), item(1)),
                    Step::Insert(NOWHERE, b"upper".to_vec(), Element::empty_tree()),
                    Step::Insert(NOWHERE, b"zone".to_vec(), item(2)),
                    Step::Insert(UPPER, b"beside".to_vec(), item(3)),
                    Step::Insert(UPPER, SUMS.to_vec(), make()),
                    Step::Insert(UPPER, b"under".to_vec(), item(4)),
                ];
                for n in 0..6_u8 {
                    let number = Element::new_sum_item(1_000 * i64::from(n) + 1);
                    before.push(Step::Insert(CONVERTED, vec![b'k', n], number));
                }
                for made in &before {
                    both(&db, &named, made, None);
                }
                let narrow = db.get(UPPER, SUMS, None, version).unwrap();
                let narrow = narrow.expect("the tree").tree_type().expect("a tree");
                if in_pages {
                    hand_over(&db);
                }
                both(&db, &named, &Step::Convert, None);
                let wide = rocks.get(UPPER, SUMS, None, version).unwrap();
                let wide = wide.expect("the tree").tree_type().expect("a tree");
                assert_ne!(wide, narrow, "{named}: the conversion states another type");
                let converted = moment(&rocks, version);
                held_as(&named, &db, version, wide, &converted);

                // Cut off behind the conversion: the copy opens with
                // the new type, and takes a number that a tree of the
                // type before does not.
                let copy = scratch.path().join("cut off");
                copy_of(&dir, &copy);
                let more =
                    Step::Insert(CONVERTED, b"wide".to_vec(), Element::new_sum_item(i64::MAX));
                let cost = both(&db, &named, &more, None);
                let widened = moment(&rocks, version);
                let named_cut = format!("{named}, cut off");
                let cut_off = open(&copy);
                assert!(cut_off.engine().unkept_pages().is_some());
                held_as(&named_cut, &cut_off, version, wide, &converted);
                both(&cut_off, &named_cut, &more, Some(&cost));
                held_as(&named_cut, &cut_off, version, wide, &widened);
                drop(cut_off);

                // Closed behind a write that states the host again.
                let counts = db.engine().unkept_counts().expect("the writer");
                let refused = counts.unlogged.each_ref();
                assert_eq!(refused.map(|count| count.load(Relaxed)), [0; 6], "{named}");
                drop(db);
                let named_closed = format!("{named}, closed");
                let db = open(&dir);
                held_as(&named_closed, &db, version, wide, &widened);
                let last = Step::Insert(CONVERTED, b"z".to_vec(), Element::new_sum_item(7));
                both(&db, &named_closed, &last, None);
                held_as(&named_closed, &db, version, wide, &moment(&rocks, version));
                runs += 1;
            }
        }
    }
    println!("{runs} histories of a conversion were opened");
}

/// One insert of a block: the path, the key and the element.
type Put<'a> = (&'a [&'a [u8]], &'a [u8], Element);

/// One block of writes: each insert in the block's one transaction,
/// and `before_the_commit` between the last of them and the commit.
fn block<E: StreamEngine>(db: &GroveDb<E>, writes: &[Put<'_>], before_the_commit: impl FnOnce()) {
    let version = GroveVersion::latest();
    let transaction = db.start_transaction();
    for (path, key, element) in writes {
        let made = db.insert(
            *path,
            key,
            element.clone(),
            None,
            Some(&transaction),
            version,
        );
        made.unwrap()
            .unwrap_or_else(|error| panic!("the insert of {key:?}: {error}"));
    }
    before_the_commit();
    let committed = db.commit_transaction(transaction).unwrap();
    committed.unwrap_or_else(|error| panic!("the commit of the block: {error}"));
}

/// Five trees, one in the other.
const NESTED: [&[u8]; 5] = [b"a", b"b", b"c", b"d", b"e"];

/// The trees of [`NESTED`], in one block.
fn nested<E: StreamEngine>(db: &GroveDb<E>) {
    let trees: Vec<Put<'_>> = (0..NESTED.len())
        .map(|depth| (&NESTED[..depth], NESTED[depth], Element::empty_tree()))
        .collect();
    block(db, &trees, || ());
}

/// Holds the store of `db` to the one of `rocks`: every record and the
/// root hash.
fn held_as_on_rocksdb(named: &str, db: &Grove, rocks: &GroveDb<RocksDbEngine>) {
    let version = GroveVersion::latest();
    let (theirs, ours) = (held(rocks, version), held(db, version));
    if let Some((was, is)) = first_difference(&theirs.0, &ours.0) {
        let text = |record: Option<&Record>| record.map_or("nothing".to_owned(), Record::text);
        panic!(
            "{named}: RocksDB holds {}, the store {}",
            text(was),
            text(is)
        );
    }
    assert_eq!(ours.1, theirs.1, "{named}: the root hash");
}

/// A hand-over that falls between the last write of an open block and
/// the block's commit makes pages of the block before, with no commit
/// beside the open block. The open block read the nodes of the block
/// before in the log: the five trees that lie one in the other, whose
/// hashes its item changes. Its commit is taken, the store holds what
/// RocksDB holds, and so does the store that is opened behind a
/// hand-over of that commit.
#[test]
fn a_block_whose_commit_comes_behind_the_hand_over_of_the_block_before_is_taken() {
    fn history<E: StreamEngine>(db: &GroveDb<E>, hand_over: impl FnOnce()) {
        nested(db);
        block(db, &[(&NESTED[..], b"item", item(1))], hand_over);
    }
    let scratch = tempfile::tempdir().expect("a directory");
    let rocks = GroveDb::<RocksDbEngine>::open_with_engine(scratch.path());
    let rocks = rocks.expect("a database on RocksDB");
    history(&rocks, || ());
    let dir = tempfile::tempdir().expect("a directory");
    let db = open(dir.path());
    history(&db, || hand_over(&db));
    held_as_on_rocksdb("behind the commit", &db, &rocks);
    hand_over(&db);
    held_as_on_rocksdb("behind its hand-over", &db, &rocks);
    drop(db);
    let db = open(dir.path());
    held_as_on_rocksdb("opened again", &db, &rocks);
}

/// The same over nodes of the pages and of the log at once, with the
/// session that made the pages and behind an open: the innermost tree
/// holds items that fill its pages, a block that stays in the log adds
/// one more, and the hand-over that makes pages of it falls between
/// the last write of the next block, which adds another, and that
/// block's commit.
#[test]
fn a_block_over_nodes_of_the_pages_and_of_the_log_commits_behind_the_hand_over_of_that_log() {
    fn large(n: u8, len: usize) -> Element {
        Element::new_item(vec![n; len])
    }
    fn first<E: StreamEngine>(db: &GroveDb<E>) {
        nested(db);
        let keys: Vec<[u8; 1]> = (1..=6).map(|n| [n]).collect();
        let items: Vec<Put<'_>> = (keys.iter())
            .map(|key| (&NESTED[..], &key[..], large(key[0], 1_400)))
            .collect();
        block(db, &items, || ());
    }
    fn second<E: StreamEngine>(db: &GroveDb<E>, hand_over: impl FnOnce()) {
        block(db, &[(&NESTED[..], &[7], large(7, 860))], || ());
        block(db, &[(&NESTED[..], &[8], item(8))], hand_over);
    }
    let scratch = tempfile::tempdir().expect("a directory");
    let rocks = GroveDb::<RocksDbEngine>::open_with_engine(scratch.path());
    let rocks = rocks.expect("a database on RocksDB");
    first(&rocks);
    second(&rocks, || ());
    for opened in [false, true] {
        let named = format!("opened before the last two blocks: {opened}");
        let dir = tempfile::tempdir().expect("a directory");
        let mut db = open(dir.path());
        first(&db);
        hand_over(&db);
        if opened {
            drop(db);
            db = open(dir.path());
        }
        second(&db, || hand_over(&db));
        held_as_on_rocksdb(&format!("{named}, behind the commit"), &db, &rocks);
        hand_over(&db);
        held_as_on_rocksdb(&format!("{named}, behind its hand-over"), &db, &rocks);
        drop(db);
        let db = open(dir.path());
        held_as_on_rocksdb(&format!("{named}, opened again"), &db, &rocks);
    }
}

/// Holds the store in `dir` to the one of `rocks` at three moments:
/// as `db` has it behind the commit, behind a hand-over of that
/// commit, and opened again.
fn held_at_three_moments(dir: &Path, db: Grove, rocks: &GroveDb<RocksDbEngine>) {
    held_as_on_rocksdb("behind the commit", &db, rocks);
    hand_over(&db);
    held_as_on_rocksdb("behind its hand-over", &db, rocks);
    drop(db);
    let db = open(dir);
    held_as_on_rocksdb("opened again", &db, rocks);
}

/// A block appends to an MMR tree twice, and a hand-over falls
/// between the two: it makes pages of the block before, which made
/// the tree. The first append enters the subtree of the tree, so the
/// second, which states the element of the tree again with what it
/// hosts, is applied over pages that were asked nothing of a subtree
/// that no commit has entered. It is taken as RocksDB takes it, in a
/// store that an open made: the store holds what RocksDB holds behind
/// the commit, behind its hand-over and opened again.
#[test]
fn a_second_append_behind_a_hand_over_inside_its_block_is_taken() {
    fn history<E: StreamEngine>(db: &GroveDb<E>, hand_over: impl FnOnce()) {
        let version = GroveVersion::latest();
        let zoo: &[&[u8]] = &[b"zoo"];
        let direct: &[&[u8]] = &[b"zoo", b"direct"];
        let count: &[&[u8]] = &[b"zoo", b"direct", b"count"];
        block(
            db,
            &[
                (NOWHERE, b"zoo", Element::empty_tree()),
                (zoo, b"direct", Element::empty_tree()),
                (direct, b"count", Element::empty_count_tree()),
                (direct, b"mmr", Element::empty_mmr_tree()),
            ],
            || (),
        );
        let transaction = db.start_transaction();
        let made = db.insert(count, b"g1", item(1), None, Some(&transaction), version);
        made.unwrap().expect("an insert");
        let first = db.mmr_tree_append(direct, b"mmr", vec![7; 40], Some(&transaction), version);
        first.unwrap().expect("the first append");
        hand_over();
        let second = db.mmr_tree_append(direct, b"mmr", vec![8; 40], Some(&transaction), version);
        second
            .unwrap()
            .unwrap_or_else(|error| panic!("the append behind the hand-over: {error}"));
        let committed = db.commit_transaction(transaction).unwrap();
        committed.unwrap_or_else(|error| panic!("the commit of the block: {error}"));
    }
    let scratch = tempfile::tempdir().expect("a directory");
    let rocks = GroveDb::<RocksDbEngine>::open_with_engine(scratch.path());
    let rocks = rocks.expect("a database on RocksDB");
    history(&rocks, || ());
    let dir = tempfile::tempdir().expect("a directory");
    // The store is one that an open made: its views say nothing of
    // what the pages hold.
    drop(open(dir.path()));
    let db = open(dir.path());
    history(&db, || hand_over(&db));
    held_at_three_moments(dir.path(), db, &rocks);
}

/// A tree is converted to another tree type, and a block writes under
/// it behind the commit of the conversion, with a hand-over of that
/// commit between the write and the block's commit. The block read
/// the element of the tree while the conversion was in the log, and
/// states it again with what it hosts. Its commit is taken, the trial
/// of an open behind it holds, and the store holds what RocksDB holds
/// behind the commit, behind its hand-over and opened again: with the
/// tree type that the conversion gave. Two histories: the conversion
/// in the block before, and a conversion of the tree above in a
/// transaction of its own beside the open block.
#[test]
fn a_block_under_a_converted_tree_commits_behind_the_hand_over_of_the_conversion() {
    fn in_the_block_before<E: StreamEngine>(db: &GroveDb<E>, hand_over: impl FnOnce()) {
        let version = GroveVersion::latest();
        let top: &[&[u8]] = &[b"conversions"];
        let tree: &[&[u8]] = &[b"conversions", b"r"];
        let sum: &[&[u8]] = &[b"conversions", b"r", b"sum"];
        let transaction = db.start_transaction();
        for (path, key, element) in [
            (NOWHERE, &b"conversions"[..], Element::empty_tree()),
            (top, b"r", Element::empty_tree()),
            (tree, b"sum", Element::empty_sum_tree()),
            (sum, b"b", Element::new_sum_item(-914_504)),
        ] {
            let made = db.insert(path, key, element, None, Some(&transaction), version);
            made.unwrap().expect("an insert");
        }
        let converted = db.convert_to_big_sum_tree(tree, b"sum", Some(&transaction), version);
        converted.unwrap().expect("the conversion");
        let committed = db.commit_transaction(transaction).unwrap();
        committed.expect("the block of the conversion");
        let transaction = db.start_transaction();
        let deleted = db.delete(sum, b"b", None, Some(&transaction), version);
        deleted.unwrap().expect("the delete");
        hand_over();
        let committed = db.commit_transaction(transaction).unwrap();
        committed.unwrap_or_else(|error| panic!("the commit of the block: {error}"));
    }
    fn beside_the_block<E: StreamEngine>(db: &GroveDb<E>, hand_over: impl FnOnce()) {
        let version = GroveVersion::latest();
        let top: &[&[u8]] = &[b"conversions"];
        let outer: &[&[u8]] = &[b"conversions", b"outer"];
        block(
            db,
            &[
                (NOWHERE, b"conversions", Element::empty_tree()),
                (top, b"outer", Element::empty_sum_tree()),
                (outer, b"inner", Element::empty_sum_tree()),
            ],
            || (),
        );
        let transaction = db.start_transaction();
        let beside = db.convert_to_big_sum_tree(top, b"outer", None, version);
        beside.unwrap().expect("the conversion beside the block");
        let inside = db.convert_to_big_sum_tree(outer, b"inner", Some(&transaction), version);
        inside.unwrap().expect("the conversion in the block");
        hand_over();
        let committed = db.commit_transaction(transaction).unwrap();
        committed.unwrap_or_else(|error| panic!("the commit of the block: {error}"));
    }
    for beside in [false, true] {
        let scratch = tempfile::tempdir().expect("a directory");
        let rocks = GroveDb::<RocksDbEngine>::open_with_engine(scratch.path());
        let rocks = rocks.expect("a database on RocksDB");
        let dir = tempfile::tempdir().expect("a directory");
        let db = open(dir.path());
        match beside {
            false => {
                in_the_block_before(&rocks, || ());
                in_the_block_before(&db, || hand_over(&db));
            }
            true => {
                beside_the_block(&rocks, || ());
                beside_the_block(&db, || hand_over(&db));
            }
        }
        held_at_three_moments(dir.path(), db, &rocks);
    }
}

/// A block writes an item below a tree, with a hand-over of the block
/// before between its write and its commit: its commit states the
/// nodes above the item by their hashes alone, in the log. The next
/// block removes the tree with what it holds, by a delete of a batch,
/// again with a hand-over between its write and its commit: that
/// hand-over writes those nodes again where they lie. The removal
/// names the root of each Merk that goes, which it read in the log.
/// Its commit is taken, and the store opens again and holds what it
/// held: an open finds each node that the commit names.
#[test]
fn a_tree_whose_nodes_the_block_before_wrote_is_removed_behind_a_hand_over_and_the_store_opens() {
    use grovedb::batch::QualifiedGroveDbOp;
    let version = GroveVersion::latest();
    let dir = tempfile::tempdir().expect("a directory");
    let db = open(dir.path());
    let a: &[&[u8]] = &[b"a"];
    let b: &[&[u8]] = &[b"a", b"b"];
    let k: &[&[u8]] = &[b"a", b"b", b"k"];
    let one: &[&[u8]] = &[b"a", b"b", b"k", b"1"];
    block(
        &db,
        &[
            (NOWHERE, b"a", Element::empty_tree()),
            (a, b"b", Element::empty_tree()),
            (a, b"stays", item(3)),
            (b, b"k", Element::empty_tree()),
            (k, b"1", Element::empty_tree()),
            (one, b"x", item(1)),
        ],
        || (),
    );
    block(&db, &[(one, b"y", item(2))], || hand_over(&db));
    let transaction = db.start_transaction();
    let ops = vec![QualifiedGroveDbOp::delete_op(
        vec![b"a".to_vec(), b"b".to_vec()],
        b"k".to_vec(),
    )];
    let removed = db.apply_batch(ops, None, Some(&transaction), version);
    removed
        .unwrap()
        .unwrap_or_else(|error| panic!("the removal of the tree: {error}"));
    hand_over(&db);
    let committed = db.commit_transaction(transaction).unwrap();
    committed.unwrap_or_else(|error| panic!("the commit of the removal: {error}"));
    let before = root_hash(&db);
    drop(db);
    let engine = LigninEngine::open_over_a_store(dir.path(), &Options::default());
    let engine = engine.unwrap_or_else(|error| panic!("the store opened again: {error:?}"));
    let db: Grove = GroveDb::from_engine(engine);
    assert_eq!(
        root_hash(&db),
        before,
        "the root hash of the store opened again"
    );
    assert_eq!(get(&db, a, b"stays"), item(3));
    let gone = db.get(b, b"k", None, version).unwrap();
    assert!(gone.is_err(), "the tree that was removed: {gone:?}");
}
