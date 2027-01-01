//! The bulk builder of the new store's pages on a grove of the RocksDB
//! engine: what it builds, held to the grove and counted.
//!
//! ```text
//! v2_bulk DIR [--fill PERCENT] [--budget MIB] [--fringe PREFIXES | --no-fringe] [--store STORE]
//!         [--no-source] [--no-check]
//! v2_bulk DIR --given STORE [--no-source] [--no-check]
//! v2_bulk DIR --only-walk
//! ```
//!
//! `DIR` is a GroveDB on RocksDB. It is opened as GroveDB opens it, which
//! writes to it: give it a copy. Every Merk of the grove is given to the
//! bulk builder (`lignin_testkit::maker::feed`), whose pages go to a store
//! in memory. Then the pages are walked: each is held to its format and
//! to what one page says of another, every record is held to Merk's own
//! record of its node in `DIR` byte for byte (unless `--no-source`), and
//! the pages on the way to each record are counted.
//!
//! `--budget` is the builder's budget in MiB; without it the builder
//! holds the whole grove and lays it out in one piece.
//!
//! The rows of the fringe are written with the others
//! (`v2-flat-page.md`, 8.3): each end of a line keeps `--fringe`
//! prefixes, 4,096 with no such option. With `--no-fringe` the store has
//! no such rows, and a reader walks it for what lies beside a subtree.
//!
//! With `--store STORE` the pages go to a store of pages in the directory
//! `STORE` (`lignin_store::v2::Store::make`), which may be missing, empty,
//! or hold an unfinished making: the grove is fed to its making, the
//! making is finished, and the store is opened again. What is walked and
//! counted is then what that open reads, with the pages of the top kept
//! as a store keeps them; the store verifies itself, and the bytes of its
//! directory are counted.
//!
//! With `--given STORE` nothing is built. `STORE` is a store of pages
//! that another run made of the grove in `DIR`: this example with
//! `--store`, or `lignin migrate --trial-page-store`. It is opened as a
//! store is opened, which writes to it: give it a copy. Its root Merk is
//! found as a reader finds it, by its entry among the namespaces
//! (`lignin_testkit::maker::run::base_of`), and from there its pages are
//! walked, held and counted as those of a feed are. With the source the
//! grove is walked first, as with `--only-walk`, for the count of the
//! nodes that the pages have to hold.
//!
//! With `--only-walk` the grove is walked as a feed walks it and nothing
//! is given to a builder (`lignin_testkit::maker::feed::walk_only`): the
//! instructions of a run with `--no-check` less those of this run are
//! those of what the builders do with the nodes and the rows, their
//! writes to the store in memory with it, and of putting together what a
//! node is given with.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use grovedb::{GroveDb, RocksDbEngine};
use grovedb_version::version::GroveVersion;
use lignin_format::{
    v2::{spine, value, PageKind, PAGE_SIZE},
    CommitVersion,
};
use lignin_io::StdVfs;
use lignin_store::v2::{
    First, Load, Options as StoreOptions, PageNumber, Pages, Store, TOP_LEVELS,
};
use lignin_testkit::maker::{
    feed::{feed, walk_only, Fed},
    measure::{mean_and_most, measure_at, Ways},
    run::base_of,
};
use lignin_tree::maker::{check::top, mem::MemStore, BulkParams, Placed};

/// The walk of a grove goes one call deeper for each tree on a path.
const STACK_BYTES: usize = 256 << 20;

/// How many prefixes each end of a line keeps in the rows of the fringe,
/// where the command line names no length.
const FRINGE: usize = 4096;

struct Options {
    dir: PathBuf,
    fill: u8,
    budget: Option<usize>,
    fringe: Option<usize>,
    store: Option<PathBuf>,
    given: Option<PathBuf>,
    source: bool,
    check: bool,
    only_walk: bool,
}

fn options() -> Options {
    let mut options = Options {
        dir: PathBuf::new(),
        fill: 90,
        budget: None,
        fringe: Some(FRINGE),
        store: None,
        given: None,
        source: true,
        check: true,
        only_walk: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut number = |name: &str| -> usize {
            let given = args
                .next()
                .unwrap_or_else(|| panic!("{name} takes a number"));
            given
                .parse()
                .unwrap_or_else(|_| panic!("{name} takes a number, not {given}"))
        };
        match arg.as_str() {
            "--fill" => options.fill = number("--fill") as u8,
            "--budget" => options.budget = Some(number("--budget") << 20),
            "--fringe" => options.fringe = Some(number("--fringe")),
            "--no-fringe" => options.fringe = None,
            "--store" => {
                let dir = args.next().expect("--store takes a directory");
                options.store = Some(PathBuf::from(dir));
            }
            "--given" => {
                let dir = args.next().expect("--given takes a directory");
                options.given = Some(PathBuf::from(dir));
            }
            "--no-source" => options.source = false,
            "--no-check" => options.check = false,
            "--only-walk" => options.only_walk = true,
            dir if !dir.starts_with("--") => options.dir = PathBuf::from(dir),
            other => panic!("no option {other}"),
        }
    }
    assert!(
        options.dir.is_dir(),
        "give the directory of a GroveDB on RocksDB"
    );
    options
}

fn ways(name: &str, ways: &Ways) {
    let (mean, most) = mean_and_most(ways);
    let all: u64 = ways.values().sum();
    let shares: Vec<String> = (ways.iter())
        .map(|(pages, records)| {
            format!(
                "{pages}:{:.2}%",
                100.0 * *records as f64 / all.max(1) as f64
            )
        })
        .collect();
    println!(
        "ways {name}: records={all} mean={mean:.3} most={most} | {}",
        shares.join(" ")
    );
}

fn run(options: &Options) {
    let version = GroveVersion::latest();
    let db =
        GroveDb::<RocksDbEngine>::open_with_engine(&options.dir).expect("a GroveDB on RocksDB");
    if options.only_walk {
        let began = Instant::now();
        let counts = walk_only(&db, version).expect("the grove is walked");
        println!(
            "walked: merks={} nodes={} key_bytes={} value_bytes={} outside={} rows_data={} rows_aux={} \
             rows_roots={} row_bytes={} seconds={:.1}",
            counts.merks,
            counts.nodes,
            counts.key_bytes,
            counts.value_bytes,
            counts.outside,
            counts.rows[0],
            counts.rows[1],
            counts.rows[2],
            counts.row_bytes,
            began.elapsed().as_secs_f64(),
        );
        return;
    }
    if let Some(dir) = &options.given {
        return on_disk(dir, None, None, options, &db, version);
    }
    match &options.store {
        None => {
            let mut store = MemStore::new();
            let fed = fed(&db, version, &mut store, options);
            checked(&store, &Of::fed(&fed), options, &db, version);
        }
        Some(dir) => {
            let mut making = Store::make(Arc::new(StdVfs), dir, StoreOptions::default())
                .expect("a making in a directory that holds nothing");
            let fed = fed(&db, version, &mut making, options);
            let first = First {
                covers: CommitVersion::EMPTY,
                counter: fed.counter,
                flat_root: fed.flat_root,
            };
            let began = Instant::now();
            drop(making.finish(first).expect("the store is made"));
            let finished_in = began.elapsed();
            on_disk(
                dir,
                Some(Of::fed(&fed)),
                Some(finished_in),
                options,
                &db,
                version,
            );
        }
    }
}

/// What a walk of the pages starts from, and what it has to find.
struct Of {
    /// Where the root of the root Merk lies, and what is said of its
    /// values.
    base: Placed,
    /// The root of the flat tree.
    flat_root: Option<PageNumber>,
    /// How many nodes the pages have to hold, where that is known.
    nodes: Option<u64>,
    /// The bytes of their records with their slots, where a feed counted
    /// them.
    spine_bytes: Option<u64>,
}

impl Of {
    /// What a feed stated and counted.
    fn fed(fed: &Fed) -> Self {
        Self {
            base: fed.root,
            flat_root: fed.flat_root,
            nodes: Some(fed.counts.nodes),
            spine_bytes: Some(fed.report.spine_bytes),
        }
    }
}

/// Opens the store of pages in `dir`, and walks and counts what that
/// open reads, with the pages of the top kept as a store keeps them.
/// `of` is what the feed that made the store stated, and `finished` how
/// long the making took to finish. With neither the store is one that
/// is given: the entry of its root Merk among the namespaces says where
/// its root lies, and with the source a walk of the grove how many
/// nodes it has to hold.
fn on_disk(
    dir: &Path,
    of: Option<Of>,
    finished: Option<Duration>,
    options: &Options,
    db: &GroveDb<RocksDbEngine>,
    version: &GroveVersion,
) {
    let store =
        Store::open(Arc::new(StdVfs), dir, StoreOptions::default()).expect("the store opens");
    let of = of.unwrap_or_else(|| {
        let view = store.view();
        let flat_root = view.table().head().flat_root;
        let base = base_of(&view, flat_root).expect("the entry of the root Merk");
        let nodes =
            (options.source).then(|| walk_only(db, version).expect("the grove is walked").nodes);
        Of {
            base: Placed {
                root: base.root,
                own_value_pages: base.own_value_pages,
            },
            flat_root,
            nodes,
            spine_bytes: None,
        }
    });
    let kept = match of.base.root {
        Some(root) => top(&store.view(), root, TOP_LEVELS).expect("the top reads"),
        None => Vec::new(),
    };
    let view = store.keep_top(&kept).expect("the top is kept");
    checked(&view, &of, options, db, version);
    let began = Instant::now();
    store.verify().expect("the store verifies");
    let (files, bytes) = directory(dir);
    let finished = finished.map_or(String::from("not-made-here"), |finished| {
        format!("{:.1}", finished.as_secs_f64())
    });
    println!(
        "on disk: files={files} bytes={bytes} mb={:.2} top_kept={} brought_in={} \
         finish_seconds={finished} verify_seconds={:.1}",
        bytes as f64 / 1e6,
        kept.len(),
        store.stats().brought_in,
        began.elapsed().as_secs_f64(),
    );
}

/// The files in `dir` and in the directories under it, and their bytes.
fn directory(dir: &Path) -> (u64, u64) {
    let entries = std::fs::read_dir(dir).expect("a directory of the store");
    let mut sum = (0, 0);
    for entry in entries {
        let entry = entry.expect("an entry of the directory");
        let file = entry.metadata().expect("what the entry is");
        let (files, bytes) = match file.is_dir() {
            true => directory(&entry.path()),
            false => (1, file.len()),
        };
        sum = (sum.0 + files, sum.1 + bytes);
    }
    sum
}

/// Feeds the grove into `load` and says what was fed and built.
fn fed<L: Load>(
    db: &GroveDb<RocksDbEngine>,
    version: &GroveVersion,
    load: &mut L,
    options: &Options,
) -> Fed {
    let params = BulkParams {
        fill: options.fill,
        budget: options.budget.unwrap_or(usize::MAX),
    };
    let began = Instant::now();
    let fed =
        feed(db, version, load, params, options.fill, options.fringe).expect("the grove is fed");
    let fed_in = began.elapsed();
    let (counts, report) = (&fed.counts, &fed.report);
    println!(
        "fed: fill={} budget_mib={} merks={} empty_merks={} flat_trees={} nodes={} key_bytes={} value_bytes={} \
         outside={} hosts={} hash_left_out={} kept_of_the_kinds={} unlinked={} rows_data={} rows_aux={} \
         rows_roots={} row_bytes={} namespaces={} counter={:?} seconds={:.1} \
         of_them_in_the_builders={:.1}",
        options.fill,
        options.budget.map_or("none".to_string(), |budget| (budget >> 20).to_string()),
        counts.merks,
        counts.empty_merks,
        counts.flat_trees,
        counts.nodes,
        counts.key_bytes,
        counts.value_bytes,
        counts.outside,
        counts.hosts,
        counts.hash_left_out,
        counts.kept_of_the_kinds,
        counts.unlinked,
        counts.rows[0],
        counts.rows[1],
        counts.rows[2],
        counts.row_bytes,
        counts.namespaces,
        fed.counter,
        fed_in.as_secs_f64(),
        fed.in_the_builders.as_secs_f64(),
    );
    println!(
        "fed, the fringe: prefixes_an_end={} rows={} bytes={}",
        (options.fringe).map_or("none".to_string(), |length| length.to_string()),
        counts.fringe_rows,
        counts.fringe_bytes,
    );
    for named in &counts.kept_named {
        println!("kept though of the kinds: {named}");
    }
    println!(
        "fed, the Merks after the first of a host: hosts_of_several={} with_a_node={} their_nodes={} \
         empty={} of_them_with_a_record_of_a_root_key={} by_place={:?}",
        counts.hosts_of_several,
        counts.later[0],
        counts.later[1],
        counts.later[2],
        counts.later_left_records,
        counts.later_places,
    );
    for named in &counts.later_named {
        println!("after the first: {named}");
    }
    let spine_room = spine::ROOM as u64;
    println!(
        "built: spine_pages={} spine_bytes={} spine_fill={:.2}% records_a_page={:.2} own_pages={} own_fill={:.2}% \
         shared_pages={} shared_fill={:.2}% long_values={} long_pages={} index_pages={} flat_leaves={} \
         flat_branches={} flat_bytes={} flat_long_pages={} stretches={} held_peak_mib={:.1}",
        report.spine_pages,
        report.spine_bytes,
        100.0 * report.spine_bytes as f64 / (report.spine_pages.max(1) * spine_room) as f64,
        report.nodes as f64 / report.spine_pages.max(1) as f64,
        report.values.own_pages,
        100.0 * report.values.own_bytes as f64 / (report.values.own_pages.max(1) * value::OWN_ROOM as u64) as f64,
        report.values.shared_pages,
        100.0 * report.values.shared_bytes as f64
            / (report.values.shared_pages.max(1) * value::SHARED_ROOM as u64) as f64,
        report.values.long_values,
        report.values.long_pages,
        report.values.index_pages,
        fed.flat.leaves,
        fed.flat.branches,
        fed.flat.bytes,
        fed.flat.long.long_pages + fed.flat.long.index_pages,
        report.stretches,
        report.held_peak as f64 / (1 << 20) as f64,
    );
    fed
}

/// Says what `pages` holds, and with the check walks it: holds it to
/// what a reader relies on and to the grove, and counts the ways.
fn checked<P: Pages>(
    store: &P,
    of: &Of,
    options: &Options,
    db: &GroveDb<RocksDbEngine>,
    version: &GroveVersion,
) {
    let numbers: Vec<_> = store.numbers().collect();
    let pages = numbers.len() as u64;
    // The kind of each page is its first byte: with the check every
    // page is read for it.
    let mut by_kind: BTreeMap<u8, u64> = BTreeMap::new();
    if options.check {
        for number in numbers {
            let image = store.page(number).expect("a page of the table");
            *by_kind.entry(image[0]).or_default() += 1;
        }
    }
    let kinds: Vec<String> = (PageKind::ALL.iter())
        .filter_map(|kind| {
            let count = by_kind.get(&kind.code()).copied().unwrap_or(0);
            (count > 0).then(|| format!("{kind}={count}"))
        })
        .collect();
    println!(
        "store: pages={pages} bytes={} mb={:.2} with_4_bytes_of_table_a_page_mb={:.2} | {}",
        pages * PAGE_SIZE as u64,
        (pages * PAGE_SIZE as u64) as f64 / 1e6,
        (pages * (PAGE_SIZE as u64 + 4)) as f64 / 1e6,
        kinds.join(" "),
    );
    if !options.check {
        return;
    }
    let began = Instant::now();
    let source = options.source.then_some((db, version));
    let measured = measure_at(store, of.base, of.flat_root, of.nodes, source)
        .expect("the pages are the grove");
    // Without the source nothing was held to it: the two say so.
    let to_the_source = match options.source {
        true => format!(
            "held_to_the_source={} root_hash_held={}",
            measured.held_to_the_source, measured.root_hash_held
        ),
        false => String::from("held_to_the_source=not-asked root_hash_held=not-asked"),
    };
    println!(
        "checked: records={} spine_bytes={} outside={} rows={} lost_pages={} unnamed_values={} \
         {to_the_source} top_levels={:?} seconds={:.1}",
        measured.records,
        measured.spine_bytes,
        measured.outside,
        measured.rows,
        measured.lost,
        measured.unnamed_values,
        measured.top,
        began.elapsed().as_secs_f64(),
    );
    let reached: Vec<String> = (measured.pages.iter())
        .map(|(kind, count)| format!("{kind}={count}"))
        .collect();
    println!("reached: {}", reached.join(" "));
    ways("of a get", &measured.ways_of_gets);
    ways("of every record", &measured.ways_of_all);
    assert_eq!(measured.lost, 0, "a page that nothing names");
    assert_eq!(measured.unnamed_values, 0, "a value that no record names");
    if let Some(fed) = of.spine_bytes {
        assert_eq!(measured.spine_bytes, fed);
    }
}

fn main() {
    let options = options();
    std::thread::Builder::new()
        .stack_size(STACK_BYTES)
        .spawn(move || run(&options))
        .expect("a thread")
        .join()
        .expect("the run ends");
}
