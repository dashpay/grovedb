//! The bulk builder of the new store's pages on a grove of the RocksDB
//! engine: what it builds, held to the grove and counted.
//!
//! ```text
//! v2_bulk DIR [--fill PERCENT] [--budget MIB] [--no-source] [--no-check]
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
//! With `--only-walk` the grove is walked as a feed walks it and nothing
//! is given to a builder (`lignin_testkit::maker::feed::walk_only`): the
//! instructions of a run with `--no-check` less those of this run are
//! those of what the builders do with the nodes and the rows, their
//! writes to the store in memory with it, and of putting together what a
//! node is given with.

use std::{path::PathBuf, time::Instant};

use grovedb::{GroveDb, RocksDbEngine};
use grovedb_version::version::GroveVersion;
use lignin_format::v2::{spine, value, PageKind, PAGE_SIZE};
use lignin_testkit::maker::{
    feed::{feed, walk_only},
    measure::{mean_and_most, measure, Ways},
};
use lignin_tree::maker::{mem::MemStore, BulkParams};

/// The walk of a grove goes one call deeper for each tree on a path.
const STACK_BYTES: usize = 256 << 20;

struct Options {
    dir: PathBuf,
    fill: u8,
    budget: Option<usize>,
    source: bool,
    check: bool,
    only_walk: bool,
}

fn options() -> Options {
    let mut options = Options {
        dir: PathBuf::new(),
        fill: 90,
        budget: None,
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
    let params = BulkParams {
        fill: options.fill,
        budget: options.budget.unwrap_or(usize::MAX),
    };
    let mut store = MemStore::new();
    let began = Instant::now();
    let fed = feed(&db, version, &mut store, params, options.fill).expect("the grove is fed");
    let fed_in = began.elapsed();
    let (counts, report) = (&fed.counts, &fed.report);
    println!(
        "fed: fill={} budget_mib={} merks={} empty_merks={} flat_trees={} nodes={} key_bytes={} value_bytes={} \
         outside={} hosts={} hash_left_out={} kept_of_the_kinds={} unlinked={} rows_data={} rows_aux={} \
         rows_roots={} row_bytes={} namespaces={} stale_roots={} counter={:?} seconds={:.1} \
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
        counts.stale_roots,
        fed.counter,
        fed_in.as_secs_f64(),
        fed.in_the_builders.as_secs_f64(),
    );
    for named in &counts.kept_named {
        println!("kept though of the kinds: {named}");
    }
    println!(
        "fed, the Merks after the first of a host: hosts_of_several={} with_a_node={} their_nodes={} \
         empty={} opened_by_a_record_of_a_root_key={} the_nodes_of_those={} by_place={:?}",
        counts.hosts_of_several,
        counts.later[0],
        counts.later[1],
        counts.later[2],
        counts.later_by_record[0],
        counts.later_by_record[1],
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
    let pages = store.len() as u64;
    let kinds: Vec<String> = (PageKind::ALL.iter())
        .filter_map(|kind| {
            let count = store.count_of(*kind);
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
    let source = options.source.then_some((&db, version));
    let measured = measure(&store, &fed, source).expect("the pages are the grove");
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
    assert_eq!(measured.spine_bytes, report.spine_bytes);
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
