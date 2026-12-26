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

// The feeder reads a grove through the `Engine` seam, which the engine
// the golden corpus is pinned to does not have (`build.rs`).
#![cfg(grovedb_engine_seam)]

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Mutex,
};

use grovedb::{GroveDb, RocksDbEngine};
use grovedb_version::version::{GroveVersion, GROVE_VERSIONS};
use lignin_store::v2::Pages;
use lignin_testkit::{
    golden::{
        plan,
        run::{Runner, STACK_BYTES},
    },
    maker::{
        feed::{feed, walk_only, Fed},
        measure::{measure, Measured},
    },
    workload::Op,
};
use lignin_tree::maker::{mem::MemStore, BulkParams};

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
