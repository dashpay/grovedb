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
//! and a feed says whether the builder or the source stopped it. And one
//! holds that pages which are given, with no feed of theirs at hand, are
//! measured from the entry of their root Merk as from the feed.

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

use grovedb::{
    batch::QualifiedGroveDbOp,
    element::indexed::IndexAxis,
    operations::{delete::DeleteOptions, insert::InsertOptions},
    Element, GroveDb, RocksDbEngine,
};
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
        measure::{mean_and_most, measure, measure_at, Measured, Mismatch},
        run::base_of,
    },
    workload::Op,
};
use lignin_tree::maker::{check::top, mem::MemStore, BulkParams, Placed};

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
    let fed = feed(db, version, &mut store, params, 90, None).expect("the grove is fed");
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
    let fed = feed(db, version, &mut making, params, 90, None).expect("the grove is fed");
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
        None,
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

/// Pages that no feed of this process built are measured from the
/// entry of their root Merk among the namespaces. That entry says what
/// the feed stated of the root, the measurement from it is the
/// measurement of the feed, and with the count of a walk of the grove
/// it refuses pages that hold another number of nodes.
#[test]
fn pages_that_are_given_are_measured_from_the_entry_of_their_root_merk() {
    let version = GroveVersion::latest();
    let (_dir, db) = empty();
    let under = vec![b"tree".to_vec()];
    put(&db, &[], b"tree", Element::empty_tree());
    for at in 0u8..20 {
        put(&db, &under, &[b'k', at], Element::new_item(vec![at; 40]));
    }
    let (store, fed) = fed_whole(&db);
    let source = Some((&db, version));
    let by_the_feed = measure(&store, &fed, source).expect("the pages are the grove");

    let base = base_of(&store, fed.flat_root).expect("the entry of the root Merk");
    let placed = Placed {
        root: base.root,
        own_value_pages: base.own_value_pages,
    };
    assert_eq!(placed, fed.root);
    let nodes = walk_only(&db, version).expect("the grove is walked").nodes;
    let given = measure_at(&store, placed, fed.flat_root, Some(nodes), source);
    assert_eq!(given.expect("the pages are the grove"), by_the_feed);
    // Where their reader knows no count, none is held.
    let uncounted = measure_at(&store, placed, fed.flat_root, None, None);
    assert_eq!(uncounted.expect("the pages are sound").records, 21);
    let found = measure_at(&store, placed, fed.flat_root, Some(nodes + 1), None);
    let found = found.expect_err("another count");
    assert!(
        matches!(found, Mismatch::Nodes { pages: 21, fed: 22 }),
        "{found}"
    );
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
    let stopped =
        feed(&db, version, &mut Full, BulkParams::DEFAULT, 90, None).expect_err("no page");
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
        let fed = feed(&db, version, &mut store, BulkParams::DEFAULT, 90, None);
        let walked = walk_only(&db, version);
        [fed.expect_err("too deep"), walked.expect_err("too deep")]
            .map(|stopped| (matches!(stopped, FeedError::Source(_)), stopped.to_string()))
    });
    for (of_the_source, stopped) in deep {
        assert!(of_the_source, "{stopped}");
        assert_eq!(stopped, "the source: the grove is more than 256 trees deep");
    }
}

/// A kind of tree that keeps secondaries beside its rows: the element of
/// an empty one, a row, and the calls that put a row and take one out.
struct Kind {
    name: &'static str,
    empty: fn() -> Element,
    row: fn(usize) -> Element,
    insert: Insert,
    delete: Delete,
}

/// The call that puts a row into a tree of a kind, and the one that
/// takes a row out.
type Insert = fn(&GroveDb<RocksDbEngine>, &[Vec<u8>], &[u8], Element, &GroveVersion) -> Called;
type Delete = fn(&GroveDb<RocksDbEngine>, &[Vec<u8>], &[u8], &GroveVersion) -> Called;

/// What GroveDB said of a call it refused, and whether it said that the
/// data is corrupt.
struct Refused {
    said: String,
    corrupt: bool,
}

/// What a call of GroveDB said.
type Called = Result<(), Refused>;

fn called<T>(said: Result<T, grovedb::Error>) -> Called {
    said.map(|_| ()).map_err(|error| Refused {
        corrupt: matches!(error, grovedb::Error::CorruptedData(_)),
        said: error.to_string(),
    })
}

fn sum_of(n: usize) -> i64 {
    (n as i64 * 37) % 101 - 40
}

const KINDS: [Kind; 3] = [
    Kind {
        name: "count",
        empty: Element::empty_provable_count_indexed_tree,
        row: |n| Element::new_item(vec![n as u8; 4 + n]),
        insert: |db, path, key, row, v| {
            called(
                db.insert_into_count_indexed_tree(path, key, row, None, v)
                    .unwrap(),
            )
        },
        delete: |db, path, key, v| {
            called(
                db.delete_from_count_indexed_tree(path, key, None, v)
                    .unwrap(),
            )
        },
    },
    Kind {
        name: "sum",
        empty: Element::empty_provable_sum_indexed_tree,
        row: |n| Element::new_sum_item(sum_of(n)),
        insert: |db, path, key, row, v| {
            called(
                db.insert_into_provable_sum_indexed_tree(path, key, row, None, v)
                    .unwrap(),
            )
        },
        delete: |db, path, key, v| {
            called(
                db.delete_from_provable_sum_indexed_tree(path, key, None, v)
                    .unwrap(),
            )
        },
    },
    Kind {
        name: "count and sum",
        empty: || {
            let axes = [IndexAxis::Count, IndexAxis::Sum, IndexAxis::Avg];
            let axes = axes.into_iter().map(|axis| (axis.tag(), None)).collect();
            Element::empty_provable_count_provable_sum_indexed_tree(axes).expect("the axes")
        },
        row: |n| Element::new_item_with_sum_item(vec![n as u8; 4 + n], sum_of(n)),
        insert: |db, path, key, row, v| {
            let inserted =
                db.insert_into_provable_count_provable_sum_indexed_tree(path, key, row, None, v);
            called(inserted.unwrap())
        },
        delete: |db, path, key, v| {
            let deleted =
                db.delete_from_provable_count_provable_sum_indexed_tree(path, key, None, v);
            called(deleted.unwrap())
        },
    },
];

/// What GroveDB said of the calls it refused.
static REFUSED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// How the tree under the key ceases to be the one that was written to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    /// It is moved to another key, and a tree is made under its key.
    Moved,
    /// It changes its key with a second tree, in one batch.
    Swapped,
    /// It is deleted with its rows, and a tree is made under its key.
    Deleted,
    /// The element of an empty tree is put over it, by a caller that
    /// waives the check that no tree is overridden.
    Overridden,
}

const WAYS: [Way; 4] = [Way::Moved, Way::Swapped, Way::Deleted, Way::Overridden];

/// What the walks of some histories saw, after each of their calls.
#[derive(Debug, Default, Clone, Copy)]
struct Left {
    /// The histories.
    histories: u64,
    /// The calls that GroveDB took, and those it refused.
    taken: u64,
    refused: u64,
    /// The histories in which GroveDB took the call that ends the first
    /// tree under its key, and those in which it then took a row into
    /// the tree under that key.
    ended: u64,
    written_after: u64,
    /// The walks in which a secondary whose element names no root had a
    /// record of a root key and no node.
    left_records: u64,
    /// The walks that the feeder refused because such a record names a
    /// node that is there, and the walks it refused for anything else.
    refused_by_name: u64,
    not_walked: u64,
    /// The calls that reconcile the secondaries which GroveDB answered
    /// with a data corruption error.
    corrupt: u64,
    /// The most secondaries with a node that a walk saw.
    most_later: u64,
}

/// One history: a tree of the kind `first` is written to under a key and
/// ceases to be there by `way`, and a tree of the kind `second` is
/// written to under that key, emptied, written to again and put right.
/// After each call the grove is walked as the feeder walks it; at the
/// end it is fed and the pages are held to it.
fn history(version: &GroveVersion, first: &Kind, second: &Kind, way: Way) -> Option<Left> {
    let (_dir, db) = empty();
    let (root, p): (Vec<Vec<u8>>, Vec<Vec<u8>>) = (Vec::new(), vec![b"p".to_vec()]);
    let idx = vec![b"p".to_vec(), b"idx".to_vec()];
    let part = vec![b"p".to_vec(), b"part".to_vec()];
    let key = |n: usize| format!("row{n:02}").into_bytes();
    let move_to =
        |from: &[u8], to: &[u8]| QualifiedGroveDbOp::move_op(p.clone(), from.to_vec(), to.to_vec());
    let made = db.insert(
        root.as_slice(),
        b"p",
        Element::empty_tree(),
        None,
        None,
        version,
    );
    made.unwrap().expect("a tree under the root");
    // A version that has no tree of the kind has no such history.
    let made = db.insert(p.as_slice(), b"idx", (first.empty)(), None, None, version);
    if made.unwrap().is_err() {
        return None;
    }
    let mut left = Left {
        histories: 1,
        ..Left::default()
    };
    let mut seen = |called: Called, what: &str| {
        match (&called, what) {
            (Ok(()), "the first tree ends") => left.ended += 1,
            (Ok(()), "the first row of the new tree") if left.ended > 0 => left.written_after += 1,
            _ => {}
        }
        match called {
            Ok(()) => left.taken += 1,
            Err(refused) => {
                left.refused += 1;
                left.corrupt += u64::from(refused.corrupt && what.contains("reconciled"));
                let said = format!("{way:?}, {what}: {}", refused.said);
                REFUSED.lock().unwrap().push(said);
            }
        }
        match walk_only(&db, version) {
            Ok(counts) => {
                left.left_records += u64::from(counts.later_left_records > 0);
                left.most_later = left.most_later.max(counts.later[0]);
            }
            Err(FeedError::RootByRecord(_)) => left.refused_by_name += 1,
            Err(error) => {
                left.not_walked += 1;
                let said = format!(
                    "NOT WALKED: {way:?}, {} then {}, after {what}: {error}",
                    first.name, second.name
                );
                REFUSED.lock().unwrap().push(said);
            }
        }
    };
    let all = Some(DeleteOptions {
        allow_deleting_non_empty_trees: true,
        deleting_non_empty_trees_returns_error: false,
        ..Default::default()
    });
    for n in 0..4 {
        let inserted = (first.insert)(&db, &idx, &key(n), (first.row)(n), version);
        seen(inserted, "a row of the first tree");
    }
    match way {
        Way::Moved => {
            let away = vec![move_to(b"idx", b"away")];
            seen(
                called(db.apply_batch(away, None, None, version).unwrap()),
                "the first tree ends",
            );
        }
        Way::Swapped => {
            let made = db.insert(p.as_slice(), b"part", (second.empty)(), None, None, version);
            seen(called(made.unwrap()), "the partner is made");
            let swap = vec![move_to(b"idx", b"part"), move_to(b"part", b"idx")];
            seen(
                called(db.apply_batch(swap, None, None, version).unwrap()),
                "the first tree ends",
            );
        }
        Way::Deleted => {
            let deleted = db.delete(p.as_slice(), b"idx", all.clone(), None, version);
            seen(called(deleted.unwrap()), "the first tree ends");
        }
        Way::Overridden => {
            let over = Some(InsertOptions {
                validate_insertion_does_not_override: false,
                validate_insertion_does_not_override_tree: false,
                ..Default::default()
            });
            let put = db.insert(p.as_slice(), b"idx", (second.empty)(), over, None, version);
            seen(called(put.unwrap()), "the first tree ends");
        }
    }
    if matches!(way, Way::Moved | Way::Deleted) {
        let made = db.insert(p.as_slice(), b"idx", (second.empty)(), None, None, version);
        seen(called(made.unwrap()), "a new tree under the old key");
    }
    let repaired = db.reconcile_indexed_tree_secondaries(idx.as_slice(), None, version);
    seen(
        called(repaired.unwrap()),
        "the secondaries of the new tree are reconciled",
    );
    for (n, what) in [
        (1, "the first row of the new tree"),
        (2, "a row of the new tree"),
    ] {
        let inserted = (second.insert)(&db, &idx, &key(n), (second.row)(n), version);
        seen(inserted, what);
    }
    for n in [1, 2] {
        let deleted = (second.delete)(&db, &idx, &key(n), version);
        seen(deleted, "a row of the new tree goes");
    }
    let inserted = (second.insert)(&db, &idx, &key(3), (second.row)(3), version);
    seen(inserted, "a row of the new tree that was emptied");
    let repaired = db.reconcile_indexed_tree_secondaries(idx.as_slice(), None, version);
    seen(
        called(repaired.unwrap()),
        "the secondaries are reconciled again",
    );
    match way {
        Way::Swapped => {
            let back = vec![move_to(b"idx", b"part"), move_to(b"part", b"idx")];
            seen(
                called(db.apply_batch(back, None, None, version).unwrap()),
                "the move back",
            );
            let inserted = (second.insert)(&db, &part, &key(8), (second.row)(8), version);
            seen(inserted, "a row of the partner, back");
        }
        Way::Moved => {
            let deleted = db.delete(p.as_slice(), b"idx", all, None, version);
            seen(called(deleted.unwrap()), "the new tree is deleted");
            let back = vec![move_to(b"away", b"idx")];
            seen(
                called(db.apply_batch(back, None, None, version).unwrap()),
                "the move back",
            );
        }
        Way::Deleted | Way::Overridden => {}
    }
    let inserted = (first.insert)(&db, &idx, &key(7), (first.row)(7), version);
    seen(
        inserted,
        "a row of the tree that is under the key at the end",
    );
    // What the feeder makes of the grove is the grove, where it takes
    // the grove.
    let mut store = MemStore::new();
    match feed(&db, version, &mut store, BulkParams::DEFAULT, 90, None) {
        Ok(fed) => {
            measure(&store, &fed, Some((&db, version))).expect("the pages are the grove");
        }
        Err(FeedError::RootByRecord(_)) => {}
        Err(error) => panic!("{way:?}, {} then {}: {error}", first.name, second.name),
    }
    Some(left)
}

/// A secondary whose element names no root can have a record of a root
/// key: a tree that is moved away or deleted leaves the records of its
/// secondaries' root keys under their prefixes, and a tree that is made
/// under the same key has the same prefixes.
///
/// In the histories of moves, swaps and deletes that are run here, one
/// for each grove version, pair of kinds and way, such a record names no
/// node that is there: the secondary has no node, and the feeder gives
/// it so. Where the element of an empty tree is put over a tree, by a
/// caller that waives the check that no tree is overridden, a record
/// names a node that is there. GroveDB's own call that reconciles the
/// secondaries answers that grove with a data corruption error, and the
/// feeder refuses it by name.
#[test]
fn moves_swaps_and_deletes_leave_a_secondary_no_root_by_its_record_and_a_tree_put_over_a_tree_does()
{
    let mut by_way = [Left::default(); 4];
    // The histories that did not hold what each of its way holds.
    let mut not_held: Vec<String> = Vec::new();
    for version in GROVE_VERSIONS.iter() {
        for first in &KINDS {
            for second in &KINDS {
                for (at, way) in WAYS.into_iter().enumerate() {
                    let Some(left) = on_a_big_stack(|| history(version, first, second, way)) else {
                        continue;
                    };
                    // Each history by itself: one that ended its first
                    // tree left a record under a secondary with no node,
                    // or, with a tree put over a tree, a grove that
                    // GroveDB calls corrupt.
                    let held = match way {
                        Way::Overridden => left.corrupt > 0,
                        _ => left.left_records > 0,
                    };
                    if left.ended > 0 && !held {
                        not_held.push(format!(
                            "{way:?}, {} then {}: {left:?}",
                            first.name, second.name
                        ));
                    }
                    let all = &mut by_way[at];
                    all.histories += left.histories;
                    all.taken += left.taken;
                    all.refused += left.refused;
                    all.ended += left.ended;
                    all.written_after += left.written_after;
                    all.left_records += left.left_records;
                    all.refused_by_name += left.refused_by_name;
                    all.not_walked += left.not_walked;
                    all.corrupt += left.corrupt;
                    all.most_later = all.most_later.max(left.most_later);
                }
            }
        }
    }
    for (way, all) in WAYS.iter().zip(&by_way) {
        println!("{way:?}: {all:?}");
    }
    assert!(not_held.is_empty(), "{not_held:#?}");
    let mut refused: std::collections::BTreeMap<String, u64> = std::collections::BTreeMap::new();
    for said in REFUSED.lock().unwrap().drain(..) {
        *refused.entry(said.chars().take(170).collect()).or_default() += 1;
    }
    for (said, times) in &refused {
        println!("{times} times: {said}");
    }
    for (way, all) in WAYS.iter().zip(&by_way) {
        // The histories ran: GroveDB took the call that ends the first
        // tree and then a row into the tree under the old key, and
        // secondaries had nodes. The feeder refused no walk for anything
        // but the record of a root key that names a node.
        assert!(
            all.histories >= 9 && all.most_later >= 1,
            "{way:?}: {all:?}"
        );
        assert!(all.ended > 0 && all.written_after > 0, "{way:?}: {all:?}");
        assert_eq!(all.not_walked, 0, "{way:?}: {all:?}");
        match way {
            // A move, a swap and a delete leave records of root keys
            // under secondaries with no node, and none that names a node.
            // GroveDB reconciles the secondaries of every such tree.
            Way::Moved | Way::Swapped | Way::Deleted => {
                assert!(all.left_records > 0, "{way:?}: {all:?}");
                assert_eq!(
                    (all.refused_by_name, all.corrupt),
                    (0, 0),
                    "{way:?}: {all:?}"
                );
            }
            // A tree put over a tree leaves records that name nodes: the
            // feeder refuses the grove, and GroveDB calls it corrupt.
            Way::Overridden => {
                assert!(all.refused_by_name > 0, "{way:?}: {all:?}");
                assert!(all.corrupt >= all.histories, "{way:?}: {all:?}");
            }
        }
    }
}
