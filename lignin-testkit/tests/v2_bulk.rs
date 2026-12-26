//! The feeder of the bulk builder and its measurement
//! (`lignin_testkit::maker`), on the groves of the golden corpus.
//!
//! Each trace of the corpus is applied to a grove on RocksDB. What the
//! grove has committed is then fed to the bulk builder, into a store in
//! memory, and the pages are measured:
//!
//! 1. **Every record is the source's.** The walk of the pages remakes
//!    Merk's record of every node and holds it to the record that RocksDB
//!    has under the node's key, byte for byte, and Merk's hash of the
//!    remade root record to GroveDB's root hash.
//! 2. **The pages are ones a reader may rely on:** the walk passes, it
//!    reaches every page of the store, and every entry of a value page is
//!    named by a record.
//! 3. **A budget changes no record.** The same grove fed under a budget
//!    that it does not fit is measured in the same way.
//! 4. **The same grove gives the same pages,** each at the same place.
//! 5. **The walk alone counts what a feed counts,** and makes no page.
//! 6. **A store of pages on a disk takes the same pages:** the grove is
//!    fed to the making of a store (`lignin_store::v2::Store::make`),
//!    the store is opened again, and what the open reads is measured in
//!    the same way; the store verifies itself. It has the page numbers
//!    of the store in memory, and under each the same bytes but for the
//!    checksum, which covers the place of the image.
//!
//! Three more tests hold the refusals, on small groves made here: the
//! measurement refuses pages that are not the grove, each by its name,
//! and a feed says whether the builder or the source stopped it.

// The feeder reads a grove through the `Engine` seam, which the engine
// the golden corpus is pinned to does not have (`build.rs`).
#![cfg(grovedb_engine_seam)]

use std::{
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
};

use grovedb::{Element, GroveDb, RocksDbEngine};
use grovedb_version::version::{GroveVersion, GROVE_VERSIONS};
use lignin_format::{v2::PAGE_SIZE, Checksum, CommitVersion};
use lignin_io::StdVfs;
use lignin_store::v2::{
    Error as StoreError, First, Image, Load, Options, PageNumber, Pages, Place, Places, Store,
    TOP_LEVELS,
};
use lignin_testkit::{
    golden::{
        plan,
        run::{Runner, STACK_BYTES},
    },
    maker::{
        feed::{feed, walk_only, Fed, FeedError},
        measure::{mean_and_most, measure, Measured, Mismatch},
    },
    workload::Op,
};
use lignin_tree::maker::{check::top, mem::MemStore, BulkParams};

/// One trace of the corpus: its grove version, its name and its
/// operations.
struct Trace {
    version: &'static GroveVersion,
    name: String,
    ops: Vec<Op>,
}

fn corpus() -> Vec<Trace> {
    let planned = GROVE_VERSIONS.iter().flat_map(plan::standard);
    let traces = planned.map(|planned| {
        let spec = planned.spec;
        let ops = (spec.segments.iter())
            .flat_map(|segment| segment.source.ops(spec.seed).collect::<Vec<_>>())
            .collect();
        Trace {
            version: spec.grove_version,
            name: spec.name,
            ops,
        }
    });
    traces.collect()
}

/// A budget that the larger groves of the corpus do not fit: the builder
/// lays out early under it.
const SMALL: usize = 96 << 10;

/// What a trace's grove came to.
#[derive(Debug, Default, Clone, Copy)]
struct Came {
    nodes: u64,
    merks: u64,
    flat_trees: u64,
    rows: u64,
    outside: u64,
    hash_left_out: u64,
    later: u64,
    /// The Merks with a node at the third or the fourth place of a host:
    /// secondaries of an indexed tree with several axes.
    of_several_axes: u64,
    unlinked: u64,
    long_values: u64,
    early: u64,
}

/// Feeds what `db` has committed, and measures the pages against it.
fn fed(
    db: &GroveDb<RocksDbEngine>,
    version: &GroveVersion,
    budget: usize,
) -> (MemStore, Fed, Measured) {
    let mut store = MemStore::new();
    let params = BulkParams { fill: 90, budget };
    let fed = feed(db, version, &mut store, params, 90).expect("the grove is fed");
    assert_eq!(store.unwritten(), (0, 0));
    let measured = measure(&store, &fed, Some((db, version))).expect("the pages are the grove");
    assert_eq!(measured.records, fed.counts.nodes);
    assert_eq!(measured.held_to_the_source, measured.records);
    assert!(measured.root_hash_held);
    assert_eq!((measured.lost, measured.unnamed_values), (0, 0));
    assert_eq!(measured.pages.values().sum::<u64>(), store.len() as u64);
    (store, fed, measured)
}

/// Feeds what `db` has committed to the making of a store of pages in
/// `dir`, opens the store that results, and measures what the open reads
/// against `db`, with the top kept as a store keeps it. A second making
/// in the directory is refused. The pages that the open reads are held
/// to those of `memory`, the same feed's in a store in memory: the same
/// numbers, and under each the same bytes before the checksum.
fn stored(
    db: &GroveDb<RocksDbEngine>,
    version: &GroveVersion,
    dir: &Path,
    memory: &MemStore,
) -> (Fed, Measured) {
    let disk = || Arc::new(StdVfs);
    // A small pool: many stores are open at once here.
    let options = Options {
        pool_bytes: 4 << 20,
        ..Options::default()
    };
    let mut making = Store::make(disk(), dir, options).expect("a making");
    let params = BulkParams {
        fill: 90,
        budget: usize::MAX,
    };
    let fed = feed(db, version, &mut making, params, 90).expect("the grove is fed");
    let first = First {
        covers: CommitVersion::EMPTY,
        counter: fed.counter,
        flat_root: fed.flat_root,
    };
    drop(making.finish(first).expect("the store is made"));
    assert!(matches!(
        Store::make(disk(), dir, options),
        Err(StoreError::Exists)
    ));
    let store = Store::open(disk(), dir, options).expect("the store opens");
    let kept = match fed.root.root {
        Some(root) => top(&store.view(), root, TOP_LEVELS).expect("the top reads"),
        None => Vec::new(),
    };
    let view = store.keep_top(&kept).expect("the top is kept");
    let measured = measure(&view, &fed, Some((db, version))).expect("the pages are the grove");
    assert_eq!(measured.records, fed.counts.nodes);
    assert_eq!(measured.held_to_the_source, measured.records);
    assert!(measured.root_hash_held);
    assert_eq!((measured.lost, measured.unnamed_values), (0, 0));
    let numbers: Vec<PageNumber> = view.numbers().collect();
    assert_eq!(measured.pages.values().sum::<u64>(), numbers.len() as u64);
    assert_eq!(numbers, memory.numbers().collect::<Vec<_>>());
    let sealed = PAGE_SIZE - Checksum::ENCODED_LEN;
    for number in numbers {
        let on_disk = view.page(number).expect("a page of the store");
        let in_memory = memory.page(number).expect("a page of the store in memory");
        assert!(
            on_disk[..sealed] == in_memory[..sealed],
            "page {number} differs"
        );
    }
    store.verify().expect("the store verifies");
    (fed, measured)
}

/// Applies the trace to a grove on RocksDB and holds every feed of it.
fn built(trace: &Trace) -> Came {
    let dir = tempfile::tempdir().expect("a directory");
    let db = GroveDb::<RocksDbEngine>::open_with_engine(dir.path()).expect("a grove on RocksDB");
    let version = trace.version;
    let mut runner = Runner::new(&db, version).expect("a runner");
    for (step, op) in trace.ops.iter().enumerate() {
        if let Err(error) = runner.step(op) {
            panic!("step {step}: {error}");
        }
    }
    drop(runner);

    let (store, whole, measured) = fed(&db, version, usize::MAX);
    assert_eq!(whole.report.stretches, 0);
    // Under a small budget: the same records.
    let (_, early, pressed) = fed(&db, version, SMALL);
    assert_eq!(early.counts.nodes, whole.counts.nodes);
    assert_eq!(pressed.records, measured.records);
    // Again in one piece: the same pages at the same places.
    let (again, ..) = fed(&db, version, usize::MAX);
    let numbers: Vec<_> = store.numbers().collect();
    assert_eq!(numbers, again.numbers().collect::<Vec<_>>());
    for number in numbers {
        let (one, other) = (store.get(number).unwrap(), again.get(number).unwrap());
        assert_eq!(one.0, other.0);
        assert!(one.1[..] == other.1[..], "page {number} differs");
    }
    // Into a store of pages on a disk: the same pages, read after an
    // open, and so the same counts, pages by kind and ways.
    let on_disk = tempfile::tempdir().expect("a directory");
    let (kept, read) = stored(&db, version, on_disk.path(), &store);
    assert_eq!(kept.counts, whole.counts);
    assert_eq!(kept.report, whole.report);
    assert_eq!(read.pages, measured.pages);
    assert_eq!(read.ways_of_all, measured.ways_of_all);
    assert_eq!(read.top, measured.top);
    // The walk alone: every count of the feed.
    let walked = walk_only(&db, version).expect("the grove is walked");
    assert_eq!(walked, whole.counts);

    let counts = &whole.counts;
    Came {
        nodes: counts.nodes,
        merks: counts.merks,
        flat_trees: counts.flat_trees,
        rows: measured.rows,
        outside: counts.outside,
        hash_left_out: counts.hash_left_out,
        later: counts.later[0],
        of_several_axes: counts.later_places[1] + counts.later_places[2],
        unlinked: counts.unlinked,
        long_values: whole.report.values.long_values,
        early: early.report.stretches,
    }
}

#[test]
fn the_groves_of_the_corpus_are_fed_and_read_back_as_rocksdb_has_them() {
    let traces = corpus();
    assert!(traces.len() >= GROVE_VERSIONS.len());
    let next = AtomicUsize::new(0);
    let ended = Mutex::new(Vec::new());
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get().min(8));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let at = next.fetch_add(1, Ordering::Relaxed);
                let Some(trace) = traces.get(at) else {
                    break;
                };
                let came = std::thread::scope(|inner| {
                    std::thread::Builder::new()
                        .stack_size(STACK_BYTES)
                        .spawn_scoped(inner, || built(trace))
                        .expect("a thread")
                        .join()
                });
                let came = came.map_err(|panic| {
                    let message = (panic.downcast_ref::<String>().cloned())
                        .or_else(|| panic.downcast_ref::<&str>().map(ToString::to_string));
                    message.unwrap_or_default()
                });
                ended.lock().expect("no worker panics").push((at, came));
            });
        }
    });
    let ended = ended.into_inner().expect("no worker panics");
    assert_eq!(ended.len(), traces.len());
    let mut all = Came::default();
    let mut with_no_node = Vec::new();
    for (at, came) in ended {
        let name = &traces[at].name;
        let version = traces[at].version.protocol_version;
        let came = came.unwrap_or_else(|what| panic!("{name} on grove version {version}: {what}"));
        if came.nodes == 0 {
            assert!(
                came.rows > 0,
                "{name} on grove version {version}: nothing was fed"
            );
            with_no_node.push(name.clone());
        }
        all.nodes += came.nodes;
        all.merks += came.merks;
        all.flat_trees += came.flat_trees;
        all.rows += came.rows;
        all.outside += came.outside;
        all.hash_left_out += came.hash_left_out;
        all.later += came.later;
        all.of_several_axes += came.of_several_axes;
        all.unlinked += came.unlinked;
        all.long_values += came.long_values;
        all.early += came.early;
    }
    println!("the corpus, {} traces: {all:?}", traces.len());
    // The workload that writes auxiliary records alone leaves a grove
    // with no node: its rows are fed and measured, and the root hash of
    // such a grove is held to the hash of no tree.
    println!("with no node: {with_no_node:?}");
    assert!(
        with_no_node.iter().all(|name| name == "platform-state"),
        "{with_no_node:?}"
    );
    // The corpus holds what the feeder has a rule for.
    assert!(all.nodes > 10_000 && all.merks > 1_000, "{all:?}");
    assert!(all.flat_trees > 0 && all.rows > 0, "{all:?}");
    assert!(all.outside > 0 && all.hash_left_out > 0, "{all:?}");
    // Indexed trees, and among them trees with several axes, whose
    // secondaries are the second to fourth Merks of their host.
    assert!(all.later > 0 && all.of_several_axes > 0, "{all:?}");
    assert!(all.early > 0, "{all:?}");
}

/// Runs `run` on a stack that a walk of a deep grove has room on.
fn on_a_big_stack<T: Send>(run: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(STACK_BYTES)
            .spawn_scoped(scope, run)
            .expect("a thread")
            .join()
            .expect("the run ends")
    })
}

/// A grove on RocksDB with nothing in it.
fn empty() -> (tempfile::TempDir, GroveDb<RocksDbEngine>) {
    let dir = tempfile::tempdir().expect("a directory");
    let db = GroveDb::<RocksDbEngine>::open_with_engine(dir.path()).expect("a grove on RocksDB");
    (dir, db)
}

fn put(db: &GroveDb<RocksDbEngine>, path: &[Vec<u8>], key: &[u8], element: Element) {
    let version = GroveVersion::latest();
    let put = db.insert(path, key, element, None, None, version);
    put.unwrap().expect("the element is put");
}

fn fed_whole(db: &GroveDb<RocksDbEngine>) -> (MemStore, Fed) {
    let mut store = MemStore::new();
    let fed = feed(
        db,
        GroveVersion::latest(),
        &mut store,
        BulkParams::DEFAULT,
        90,
    );
    (store, fed.expect("the grove is fed"))
}

#[test]
fn the_measurement_refuses_pages_that_are_not_the_grove_each_by_its_name() {
    let version = GroveVersion::latest();
    let (_dir, db) = empty();
    let under = vec![b"tree".to_vec()];
    put(&db, &[], b"tree", Element::empty_tree());
    for at in 0u8..20 {
        put(&db, &under, &[b'k', at], Element::new_item(vec![at; 40]));
    }
    let (store, fed) = fed_whole(&db);
    let whole = measure(&store, &fed, Some((&db, version))).expect("the pages are the grove");
    assert_eq!((whole.records, whole.held_to_the_source), (21, 21));
    assert!(whole.root_hash_held);
    // Twenty items on ways of one page or two, and the tree on its own.
    let gets: u64 = whole.ways_of_gets.values().sum();
    let (mean, most) = mean_and_most(&whole.ways_of_gets);
    assert_eq!(gets, 20);
    assert!((1..=2).contains(&most) && (1.0..=f64::from(most)).contains(&mean));
    assert_eq!(mean_and_most(&whole.ways_of_all).1, most);

    // The feed counted another number of nodes than the pages hold.
    let mut other = fed.clone();
    other.counts.nodes += 1;
    let found = measure(&store, &other, None).expect_err("another count");
    assert!(
        matches!(found, Mismatch::Nodes { pages: 21, fed: 22 }),
        "{found}"
    );
    assert_eq!(
        found.to_string(),
        "the pages hold 21 records and the feed gave 22 nodes"
    );

    // The root Merk's entry names another root than the feed states.
    let mut other = fed.clone();
    other.root.root = None;
    let found = measure(&store, &other, None).expect_err("another root");
    assert!(matches!(found, Mismatch::Row(_)), "{found}");
    assert!(
        (found.to_string()).ends_with("of the flat tree is not what it has to be"),
        "{found}"
    );

    // A store that has none of the pages.
    let found = measure(&MemStore::new(), &fed, None).expect_err("no page");
    assert!(matches!(found, Mismatch::Check(_)), "{found}");
    assert!(!found.to_string().is_empty());

    // The grove changes under the tree. The first record the walk meets is
    // the tree's, whose hash is now another.
    put(&db, &under, &[b'k', 3], Element::new_item(vec![99; 40]));
    let found = measure(&store, &fed, Some((&db, version))).expect_err("another value");
    assert!(
        matches!(&found, Mismatch::Record { key, what: "Merk's record" } if key == b"tree"),
        "{found}"
    );
    assert_eq!(
        found.to_string(),
        "the record under the key 74726565: Merk's record is not the source's"
    );
    // Without the source the same pages pass: nothing is held to it.
    let alone = measure(&store, &fed, None).expect("the pages are sound");
    assert_eq!((alone.records, alone.held_to_the_source), (21, 0));
    assert!(!alone.root_hash_held);
}

#[test]
fn the_measurement_refuses_a_grove_that_lost_or_gained_its_only_node() {
    let version = GroveVersion::latest();
    // One item, deleted after the feed: the source has no node under the
    // key of the record.
    let (_dir, db) = empty();
    put(&db, &[], b"only", Element::new_item(vec![7; 40]));
    let (store, fed) = fed_whole(&db);
    measure(&store, &fed, Some((&db, version))).expect("the pages are the grove");
    let gone = db.delete(&[] as &[Vec<u8>], b"only", None, None, version);
    gone.unwrap().expect("the item is deleted");
    let found = measure(&store, &fed, Some((&db, version))).expect_err("no node");
    assert!(
        matches!(&found, Mismatch::Record { key, what: "the node" } if key == b"only"),
        "{found}"
    );

    // A grove with no node, which gets one after the feed: the hash of no
    // tree is not the grove's.
    let (_dir, db) = empty();
    let (store, fed) = fed_whole(&db);
    assert_eq!(fed.root.root, None);
    let none = measure(&store, &fed, Some((&db, version))).expect("the pages are the grove");
    assert!(none.records == 0 && none.rows >= 1);
    assert!(none.root_hash_held);
    assert_eq!(
        walk_only(&db, version).expect("the grove is walked"),
        fed.counts
    );
    put(&db, &[], b"only", Element::new_item(vec![7; 40]));
    let found = measure(&store, &fed, Some((&db, version))).expect_err("another hash");
    assert!(matches!(found, Mismatch::RootHash), "{found}");
    assert_eq!(
        found.to_string(),
        "the root hash made of the root's record is not the grove's"
    );
}

/// A page store that has no page number left.
struct Full;

impl Places for Full {
    fn number(&mut self) -> Result<PageNumber, StoreError> {
        Err(StoreError::NoNumber)
    }

    fn place(&mut self) -> Result<Place, StoreError> {
        Err(StoreError::NoNumber)
    }
}

impl Load for Full {
    fn write(&mut self, _: PageNumber, _: Place, _: &Image) -> Result<(), StoreError> {
        Err(StoreError::NoNumber)
    }
}

#[test]
fn a_feed_says_whether_the_builder_or_the_source_stopped_it() {
    let version = GroveVersion::latest();
    // The store refuses the first page: the builder's error, by its name.
    let (_dir, db) = empty();
    put(&db, &[], b"only", Element::new_item(vec![7; 40]));
    let stopped = feed(&db, version, &mut Full, BulkParams::DEFAULT, 90).expect_err("no page");
    assert!(matches!(stopped, FeedError::Make(_)), "{stopped}");
    assert_eq!(
        stopped.to_string(),
        "the builder: the page store: no page number is left"
    );

    // A grove of trees in trees, one deeper than the walk goes: the
    // source's, by its name, from the feed and from the walk alone.
    let deep = on_a_big_stack(|| {
        let (_dir, db) = empty();
        let mut path: Vec<Vec<u8>> = Vec::new();
        for _ in 0..=256 {
            put(&db, &path, b"t", Element::empty_tree());
            path.push(b"t".to_vec());
        }
        let mut store = MemStore::new();
        let fed = feed(&db, version, &mut store, BulkParams::DEFAULT, 90);
        let walked = walk_only(&db, version);
        [fed.expect_err("too deep"), walked.expect_err("too deep")]
            .map(|stopped| (matches!(stopped, FeedError::Source(_)), stopped.to_string()))
    });
    for (of_the_source, stopped) in deep {
        assert!(of_the_source, "{stopped}");
        assert_eq!(stopped, "the source: the grove is more than 256 trees deep");
    }
}
