//! Runs of the maker of one group over a store of pages, counted
//! (`lignin_testkit::maker::run`): a state that is grown node by node,
//! and a state that the aging run changes.
//!
//! ```text
//! v2_age grow SOURCE [--order key|random] [--to DIR] [--nodes-a-step N] [--lines N] [COMMON]
//! v2_age age STORE --documents N [--index owner|owner-created] [--from STEPS] --steps N [--lines N] [COMMON]
//! COMMON: [--seed N] [--group STEPS] [--relay PAGES_A_STEP] [--writes-in-flight N] [--write-by run|page]
//!         [--no-check]
//! ```
//!
//! `SOURCE` and `STORE` are directories of stores of pages
//! (`lignin_store::v2::Store`), as `v2_bulk --store` makes them of a
//! grove. Both are opened as a store is opened, which writes: give a
//! copy.
//!
//! `grow` reads the nodes of `SOURCE` and puts them one by one into a
//! forest with no node, in the order of their keys or in a random order
//! in which no node comes before its host, `--nodes-a-step` to a step
//! (4). The pages go to a new store in `DIR`, or without `--to` to a
//! store in memory.
//!
//! `age` reads the forest that `STORE` holds and applies the steps of the
//! run that ages the reference workload (`workload::aging`), one state
//! transition a step. `--documents`, `--index`, `--seed` and `--from`,
//! the steps that the state was aged by before, are those of the load
//! and the aging that made the state. The pages go to `STORE`.
//!
//! In both, twenty steps are a commit and `--group` steps (200) a
//! write-back, with `--relay` pages of the relayout a step (1). The
//! store writes the images of a write-back whose places lie one behind
//! the other with one call, `--writes-in-flight` such calls at once:
//! where none is given, the number of the store's options.
//! With `--write-by page` the file layer under the store cuts every
//! write of several pages into writes of one page each, so that each
//! image is a call of its own: what the same write-back costs when
//! nothing is written in runs.
//! `--lines` lines are printed over the run, each with what the store
//! holds and what the run counted since the line before; then what a
//! read passes. Unless `--no-check`, the pages are walked at the end and
//! held to the forest.

use std::{
    any::Any,
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

use grovedb_version::version::GroveVersion;
use lignin_format::{v2::value, v2::PAGE_SIZE, CommitVersion};
use lignin_io::{DirEntry, OpenMode, StdVfs, SyncItem, Vfs, VfsFile, VfsLock};
use lignin_store::v2::{First, Options as StoreOptions, Pages, Store};
use lignin_testkit::{
    golden::run::STACK_BYTES,
    maker::{
        drive::Driver,
        run::{
            base_of, forest_of, gets, held_of, range, read_of, sample, scan, ways, Disk, Held,
            OverPages, Reads, Run, Scan, Source, Target, Totals, ValueAt, WaysOf,
        },
    },
    workload::{
        aging::{Aging, BLOCK},
        drive::{Documents, Index},
    },
};
use lignin_tree::maker::{
    check::Walk,
    forest::{Forest, NodeId},
    mem::MemStore,
};

struct Options {
    grow: bool,
    store: PathBuf,
    to: Option<PathBuf>,
    random: bool,
    nodes_a_step: usize,
    documents: u64,
    index: Index,
    from: u64,
    steps: u64,
    seed: u64,
    group: u64,
    relay: f64,
    lines: u64,
    writes_in_flight: usize,
    by_page: bool,
    check: bool,
}

/// The system's files, with every `write_at` of more than a page cut
/// into writes of one page each and one of what is left behind the last
/// whole page. Everything else is the system's, an append and the syncs
/// made together among it: every call of the file layer is handed on,
/// and a lock's guard is the system's own.
#[derive(Debug)]
struct ByPage(StdVfs);

/// A file of [`ByPage`].
#[derive(Debug)]
struct PageFile(Box<dyn VfsFile>);

impl Vfs for ByPage {
    fn open(&self, path: &Path, mode: OpenMode) -> io::Result<Box<dyn VfsFile>> {
        Ok(Box::new(PageFile(self.0.open(path, mode)?)))
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.0.rename(from, to)
    }

    fn hard_link(&self, original: &Path, link: &Path) -> io::Result<()> {
        self.0.hard_link(original, link)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        self.0.remove_file(path)
    }

    fn create_dir(&self, path: &Path) -> io::Result<()> {
        self.0.create_dir(path)
    }

    fn remove_dir(&self, path: &Path) -> io::Result<()> {
        self.0.remove_dir(path)
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>> {
        self.0.read_dir(path)
    }

    fn sync_dir(&self, path: &Path) -> io::Result<()> {
        self.0.sync_dir(path)
    }

    fn sync_together(&self, items: &[SyncItem<'_>]) -> io::Result<()> {
        // The system's own files are handed on, so that it makes their
        // syncs together as it does without this layer.
        fn under(file: &dyn VfsFile) -> io::Result<&dyn VfsFile> {
            let any: &dyn Any = file;
            (any.downcast_ref::<PageFile>())
                .map(|file| &*file.0)
                .ok_or_else(|| io::Error::other("a file of another file layer"))
        }
        let mut handed = Vec::with_capacity(items.len());
        for item in items {
            handed.push(match *item {
                SyncItem::Data(file) => SyncItem::Data(under(file)?),
                SyncItem::All(file) => SyncItem::All(under(file)?),
                SyncItem::Dir(path) => SyncItem::Dir(path),
            });
        }
        self.0.sync_together(&handed)
    }

    fn lock(&self, path: &Path) -> io::Result<Box<dyn VfsLock>> {
        self.0.lock(path)
    }

    fn lock_existing(&self, path: &Path) -> io::Result<Box<dyn VfsLock>> {
        self.0.lock_existing(path)
    }

    fn lock_shared_existing(&self, path: &Path) -> io::Result<Box<dyn VfsLock>> {
        self.0.lock_shared_existing(path)
    }

    fn links(&self, path: &Path) -> io::Result<u64> {
        self.0.links(path)
    }
}

impl VfsFile for PageFile {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        self.0.read_at(buf, offset)
    }

    fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> io::Result<()> {
        self.0.read_exact_at(buf, offset)
    }

    fn will_read(&self, offset: u64, len: u64) {
        self.0.will_read(offset, len)
    }

    fn reads_at_random(&self) {
        self.0.reads_at_random()
    }

    fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<()> {
        if buf.len() <= PAGE_SIZE {
            return self.0.write_at(buf, offset);
        }
        let (pages, rest) = buf.as_chunks::<PAGE_SIZE>();
        let mut at = offset;
        for page in pages {
            self.0.write_at(page, at)?;
            at += PAGE_SIZE as u64;
        }
        match rest.is_empty() {
            true => Ok(()),
            false => self.0.write_at(rest, at),
        }
    }

    fn punch_hole(&self, offset: u64, len: u64) -> io::Result<()> {
        self.0.punch_hole(offset, len)
    }

    fn append(&self, buf: &[u8]) -> io::Result<u64> {
        self.0.append(buf)
    }

    fn sync_data(&self) -> io::Result<()> {
        self.0.sync_data()
    }

    fn sync_all(&self) -> io::Result<()> {
        self.0.sync_all()
    }

    fn len(&self) -> io::Result<u64> {
        self.0.len()
    }

    fn set_len(&self, len: u64) -> io::Result<()> {
        self.0.set_len(len)
    }
}

fn options() -> Options {
    let mut args = std::env::args().skip(1);
    let mode = args.next().expect("grow or age");
    let mut options = Options {
        grow: match mode.as_str() {
            "grow" => true,
            "age" => false,
            other => panic!("no run {other}: grow or age"),
        },
        store: PathBuf::new(),
        to: None,
        random: false,
        nodes_a_step: 4,
        documents: 0,
        index: Index::Owner,
        from: 0,
        steps: 0,
        seed: 1,
        group: 200,
        relay: 1.0,
        lines: 10,
        writes_in_flight: StoreOptions::default().writes_in_flight,
        by_page: false,
        check: true,
    };
    while let Some(arg) = args.next() {
        let mut value = |name: &str| {
            args.next()
                .unwrap_or_else(|| panic!("{name} takes a value"))
        };
        let number = |text: String| text.parse::<u64>().expect("a number");
        match arg.as_str() {
            "--order" => {
                options.random = match value("--order").as_str() {
                    "key" => false,
                    "random" => true,
                    other => panic!("no order {other}: key or random"),
                }
            }
            "--to" => options.to = Some(PathBuf::from(value("--to"))),
            "--nodes-a-step" => options.nodes_a_step = number(value("--nodes-a-step")) as usize,
            "--documents" => options.documents = number(value("--documents")),
            "--index" => {
                options.index = match value("--index").as_str() {
                    "owner" => Index::Owner,
                    "owner-created" => Index::OwnerCreated,
                    other => panic!("no index {other}: owner or owner-created"),
                }
            }
            "--from" => options.from = number(value("--from")),
            "--steps" => options.steps = number(value("--steps")),
            "--seed" => options.seed = number(value("--seed")),
            "--group" => options.group = number(value("--group")),
            "--relay" => options.relay = value("--relay").parse().expect("pages a step"),
            "--lines" => options.lines = number(value("--lines")),
            "--writes-in-flight" => {
                options.writes_in_flight = number(value("--writes-in-flight")) as usize
            }
            "--write-by" => {
                options.by_page = match value("--write-by").as_str() {
                    "run" => false,
                    "page" => true,
                    other => panic!("no way to write {other}: run or page"),
                }
            }
            "--no-check" => options.check = false,
            dir if !dir.starts_with("--") => options.store = PathBuf::from(dir),
            other => panic!("no option {other}"),
        }
    }
    assert!(options.store.is_dir(), "give the directory of a store");
    assert!(
        options.group.is_multiple_of(BLOCK),
        "a group is whole commits"
    );
    assert!(options.nodes_a_step > 0 && options.lines > 0);
    options
}

fn store_options(options: &Options) -> StoreOptions {
    StoreOptions {
        writes_in_flight: options.writes_in_flight,
        ..StoreOptions::default()
    }
}

fn mb(pages: u64) -> f64 {
    (pages * PAGE_SIZE as u64) as f64 / 1e6
}

/// What a line and the reads at the end are made of: the scan of the
/// pages, and with `reads` what reads pass.
struct Look<'a> {
    forest: &'a Forest,
    own: bool,
    /// The nodes that the reads at the end ask for: a sample of gets,
    /// a hundred separate keys, and a range of a hundred.
    reads: Option<(&'a WaysOf, [Vec<NodeId>; 3])>,
}

impl OverPages for Look<'_> {
    type Out = (Scan, Vec<Reads>);

    fn over<P: Pages>(self, pages: &P) -> Self::Out {
        let scanned = scan(pages, self.forest, self.own).expect("the pages are scanned");
        let mut reads = Vec::new();
        if let Some((top, [some, separate, rows])) = &self.reads {
            // Each get alone, summed; then the two reads.
            let mut alone = Reads::default();
            for node in some {
                let read = read_of(pages, self.forest, top, &[*node]).expect("a get");
                alone.records += 1;
                alone.spine += read.spine;
                alone.spine_below_top += read.spine_below_top;
                alone.value += read.value;
            }
            reads.push(alone);
            reads.push(read_of(pages, self.forest, top, separate).expect("a read"));
            reads.push(read_of(pages, self.forest, top, rows).expect("a range"));
        }
        (scanned, reads)
    }
}

/// Walks the pages from the root and holds them to the forest: as many
/// records, every page named, every value named.
struct Hold<'a> {
    forest: &'a Forest,
    own: bool,
    flat_root: Option<lignin_format::v2::PageNumber>,
}

impl OverPages for Hold<'_> {
    type Out = ();

    fn over<P: Pages>(self, pages: &P) {
        let forest = self.forest;
        let Some(root) = forest
            .root(forest.base())
            .and_then(|root| forest.place(root))
        else {
            return;
        };
        let mut walk = Walk::new(pages);
        let mut records = 0u64;
        walk.merk(root, self.own, &mut |seen| {
            records += 1;
            let node = forest.node_of(seen.node.identity);
            let at = node.and_then(|node| forest.place(node));
            assert_eq!(
                at,
                Some(seen.place),
                "a record that the forest has elsewhere"
            );
        })
        .expect("the pages are ones a reader may rely on");
        assert_eq!(records, forest.len() as u64, "the records of the forest");
        assert_eq!(walk.unnamed_values(), 0, "values that no record names");
        let mut rows = 0u64;
        if let Some(flat_root) = self.flat_root {
            (walk.flat(flat_root, &mut |_, _| rows += 1)).expect("the flat tree reads");
        }
        let lost = walk.lost(pages.numbers());
        assert!(lost.is_empty(), "pages that nothing names: {lost:?}");
        println!(
            "checked: records={records} walked, each where the forest has it; rows={rows}; no \
             value without a record, no page that nothing names"
        );
    }
}

fn line<T: Target>(name: &str, run: &mut Run<T>, options: &Options) {
    let (_, own) = run.base();
    let (scanned, _) = run.target.pages(Look {
        forest: &run.forest,
        own,
        reads: None,
    });
    let lap = run.lap();
    let held = run.held;
    let (own_merks, shared_merks) = scanned.merks_with_values();
    let steps = lap.steps.max(1) as f64;
    let a = |count: u64| count as f64 / steps;
    let report = lap.report;
    println!(
        "{name} steps={} nodes={} | spine: pages={} fill={:.1}% under_half={} | value pages of a \
         Merk's own: merks={own_merks} pages={} fill={:.1}% | shared: merks={shared_merks} \
         pages={} fill={:.1}% | long pages={} | flat pages={} | size_mb={:.1} largest_mb={:.1} \
         at_step={}",
        run.totals.steps,
        run.forest.len(),
        scanned.spine.pages,
        scanned.spine.percent(),
        scanned.spine_under_half,
        scanned.own.pages,
        scanned.own.percent(),
        scanned.shared.pages,
        scanned.shared.percent(),
        held.long,
        held.flat,
        mb(held.pages()),
        mb(run.most.0),
        run.most.1,
    );
    println!(
        "{name} written a step, groups of {}: spine={:.3} (of them new for the relayout {:.3}, \
         made for a record that names what it took {:.3}) value={:.3} (of them made for a \
         length alone {:.3}) long={:.3} flat={:.3} \
         pages, {:.0} bytes | a step: splits={:.4} shared={:.4} joined={:.4} \
         lost_pages_joined={:.4} records_moved={:.3} (by the relayout {:.3}) values_moved={:.3} \
         held_back={:.3} | read a step: spine={:.3} (for the relayout {:.3}) value={:.3} \
         flat={:.3}",
        options.group,
        a(report.made),
        a(report.relaid),
        a(report.relay_parents),
        a(report.value_made),
        a(report.value_for_length),
        a(report.long_made),
        a(report.flat_made),
        a(lap.images * PAGE_SIZE as u64),
        a(report.split),
        a(report.shared),
        a(report.joined),
        a(report.relay_joined),
        a(report.moved),
        a(report.relay_moved),
        a(report.values_moved),
        a(report.held_back),
        a(report.read),
        a(report.relay_read),
        a(report.value_read),
        a(report.flat_read),
    );
    times(name, &lap);
    println!(
        "{name} passes: begun={} pages_made={} waiting={} held={}",
        run.pass.begun(),
        run.pass.pages(),
        run.pass.waiting(),
        run.pass.held(),
    );
    // The Merks of more than 64 nodes whose entries in shared pages are
    // half a page or more, by the kind of the pages.
    let (count, bytes, worst) = scanned.large_in_shared(64);
    let values: u64 = (scanned.merks.values())
        .map(|merk| merk.in_shared.bytes)
        .sum();
    println!(
        "{name} merks of more than 64 nodes with half a page or more of values in shared pages: \
         merks={count} bytes={bytes} of {values} bytes of entries in shared pages | the one with \
         the most: nodes={} values={} bytes={} in shared_pages={} (pages of its own would be {})",
        worst[0],
        worst[1],
        worst[2],
        worst[3],
        worst[2].div_ceil(value::OWN_ROOM as u64),
    );
}

fn times(name: &str, lap: &Totals) {
    let groups = lap.groups.max(1) as f64;
    let images = lap.images.max(1) as f64;
    let maker = lap.spent.lay_out + lap.spent.write;
    println!(
        "{name} a write-back: images={:.1} runs={:.1} pages_a_run={:.2} | seconds: lay_out={:.2} \
         write={:.2} store={:.2} | the maker's microseconds a page made: {:.1} | the store's: \
         {:.1}",
        lap.images as f64 / groups,
        lap.runs as f64 / groups,
        lap.images as f64 / lap.runs.max(1) as f64,
        lap.spent.lay_out.as_secs_f64(),
        lap.spent.write.as_secs_f64(),
        lap.spent.store.as_secs_f64(),
        maker.as_secs_f64() * 1e6 / images,
        lap.spent.store.as_secs_f64() * 1e6 / images,
    );
}

/// What reads pass, at the end of a run. A range reads the Merk with the
/// most values outside their records.
fn reads<T: Target>(name: &str, run: &mut Run<T>, options: &Options) {
    let (_, own) = run.base();
    let measured = ways(&run.forest).expect("the ways");
    let all = gets(&run.forest);
    let some = sample(&all, 2_000, options.seed);
    let separate = sample(&all, 100, options.seed + 1);
    let (scanned, _) = run.target.pages(Look {
        forest: &run.forest,
        own,
        reads: None,
    });
    let largest = (scanned.merks.iter())
        .max_by_key(|(_, merk)| merk.outside)
        .map(|(&merk, _)| merk);
    let rows = match largest.and_then(|merk| run.forest.root(merk)) {
        None => Vec::new(),
        Some(root) => {
            // From the node that a draw among the Merk's nodes comes to.
            let mut first = root;
            while let Some(left) = run.forest.children(first)[0] {
                first = left;
            }
            let nodes = largest.map_or(0, |merk| scanned.merks[&merk].nodes);
            let skip = (options.seed * 7919) % nodes.saturating_sub(100).max(1);
            let from = range(&run.forest, first, skip as usize + 1);
            range(&run.forest, *from.last().expect("a node"), 100)
        }
    };
    let (_, read) = run.target.pages(Look {
        forest: &run.forest,
        own,
        reads: Some((&measured, [some, separate, rows])),
    });
    let (mean, below) = measured.get();
    let top = measured.top_pages() as u64;
    let gets = read[0].records.max(1) as f64;
    let value = read[0].value as f64 / gets;
    let bytes = |pages: f64| pages * PAGE_SIZE as f64;
    println!(
        "{name} a get, the mean of {} records: spine_pages={mean:.3} | of {} of them: \
         value_pages={value:.3} cold_bytes={:.0} | after an open of 3 levels ({top} pages, {} \
         bytes: {} {} {}): spine_pages={below:.3} cold_bytes={:.0}",
        measured.gets.values().sum::<u64>(),
        read[0].records,
        bytes(mean + value),
        top * PAGE_SIZE as u64,
        measured.top[0].len(),
        measured.top[1].len(),
        measured.top[2].len(),
        bytes(below + value),
    );
    for (what, read) in [
        ("one read of 100 separate keys", read[1]),
        ("a range of 100", read[2]),
    ] {
        println!(
            "{name} {what}: records={} spine_pages={} value_pages={} cold_bytes={} | after an \
             open of 3 levels: spine_pages={} cold_bytes={}",
            read.records,
            read.spine,
            read.value,
            read.bytes().0,
            read.spine_below_top,
            read.bytes().1,
        );
    }
    let shares: Vec<String> = (measured.gets.iter())
        .map(|(pages, records)| format!("{pages}:{records}"))
        .collect();
    println!("{name} ways of gets, pages:records {}", shares.join(" "));
}

fn ended<T: Target>(name: &str, run: &mut Run<T>, options: &Options, began: Instant) {
    reads(name, run, options);
    let totals = run.totals;
    println!(
        "{name} ended: steps={} commits={} write_backs={} images={} \
         relayout_stood_still={} seconds={:.1}",
        totals.steps,
        totals.commits,
        totals.groups,
        totals.images,
        totals.report.relay_stood,
        began.elapsed().as_secs_f64(),
    );
    times(name, &totals);
    let (_, own) = run.base();
    let held = run.target.pages(Counted);
    assert_eq!(held, run.held, "the pages by the layouts' counts");
    if options.check {
        let flat_root = run.flat_root();
        run.target.pages(Hold {
            forest: &run.forest,
            own,
            flat_root,
        });
    }
}

struct Counted;

impl OverPages for Counted {
    type Out = Held;

    fn over<P: Pages>(self, pages: &P) -> Held {
        held_of(pages).expect("the pages are counted")
    }
}

/// The pages of the relayout that a group of `steps` steps is given.
fn relay_of(options: &Options, steps: u64) -> u32 {
    (options.relay * steps as f64).round() as u32
}

fn grow<T: Target>(run: &mut Run<T>, source: &Source, options: &Options) {
    let began = Instant::now();
    let order = match options.random {
        true => source.in_random_order(options.seed),
        false => source.in_key_order(),
    };
    let steps = order.len().div_ceil(options.nodes_a_step) as u64;
    let every = (steps / options.lines).div_ceil(options.group).max(1) * options.group;
    println!(
        "growing: order={} nodes={} nodes_a_step={} steps={steps} group={} relay={} \
         writes_in_flight={} write_by={} a_line_every={every}",
        if options.random { "random" } else { "key" },
        order.len(),
        options.nodes_a_step,
        options.group,
        options.relay,
        options.writes_in_flight,
        if options.by_page { "page" } else { "run" },
    );
    let mut put = HashMap::new();
    let mut since = 0;
    for (at, &node) in order.iter().enumerate() {
        source
            .put(&mut run.forest, &mut put, node)
            .expect("a node is put");
        let last = at + 1 == order.len();
        if !(at + 1).is_multiple_of(options.nodes_a_step) && !last {
            continue;
        }
        run.step(1);
        since += 1;
        if run.totals.steps.is_multiple_of(BLOCK) || last {
            run.commit().expect("a commit");
        }
        if since == options.group || last {
            run.group(relay_of(options, since)).expect("a write-back");
            since = 0;
        }
        if run.totals.steps.is_multiple_of(every) || last {
            line("grown", run, options);
        }
    }
    ended("grown", run, options, began);
}

fn age<T: Target>(run: &mut Run<T>, options: &Options) {
    let began = Instant::now();
    let version = GroveVersion::latest();
    let workload = Documents {
        documents: options.documents,
        index: options.index,
        ..Documents::reference()
    };
    let mut aging = Aging::new(workload, options.seed, options.from);
    assert!(aging.bare_owner().is_none(), "an owner without a document");
    let every = (options.steps / options.lines)
        .div_ceil(options.group)
        .max(1)
        * options.group;
    println!(
        "aging: documents={} index={:?} seed={} from={} steps={} group={} relay={} \
         writes_in_flight={} write_by={} nodes={} a_line_every={every}",
        options.documents,
        options.index,
        options.seed,
        options.from,
        options.steps,
        options.group,
        options.relay,
        options.writes_in_flight,
        if options.by_page { "page" } else { "run" },
        run.forest.len(),
    );
    line("aged, before", run, options);
    let mut driver = Driver::new(version);
    let mut since = 0;
    let mut blocks = aging.blocks(options.steps).peekable();
    while let Some(block) = blocks.next() {
        for op in &block {
            let mut read = |place| run.target.pages(ValueAt(place));
            (driver.apply(&mut run.forest, op, &mut read)).expect("the driver takes the write");
        }
        let steps = BLOCK.min(options.steps - run.totals.steps);
        run.step(steps);
        since += steps;
        run.commit().expect("a commit");
        let last = blocks.peek().is_none();
        if since >= options.group || last {
            run.group(relay_of(options, since)).expect("a write-back");
            since = 0;
        }
        if run.totals.steps.is_multiple_of(every) || last {
            line("aged", run, options);
        }
    }
    println!("aged: the driver took {:?}", driver.driven());
    ended("aged", run, options, began);
}

fn main() {
    let options = options();
    let run = move || {
        let by_page = options.by_page;
        let disk = move || -> Arc<dyn Vfs> {
            match by_page {
                true => Arc::new(ByPage(StdVfs)),
                false => Arc::new(StdVfs),
            }
        };
        let began = Instant::now();
        let store =
            Store::open(disk(), &options.store, store_options(&options)).expect("the store opens");
        let view = store.view();
        let head = view.table().head();
        if options.grow {
            let base = base_of(&view, head.flat_root).expect("the root Merk's entry");
            let root = base.root.expect("the state has a node");
            let source = Source::read(&view, root, base.own_value_pages).expect("the nodes");
            println!(
                "source: nodes={} read_seconds={:.1}",
                source.len(),
                began.elapsed().as_secs_f64()
            );
            drop(view);
            drop(store);
            let forest = Forest::new(base.generation, base.row.clone());
            match &options.to {
                None => {
                    let held = Held::default();
                    let store = MemStore::new();
                    let mut run = Run::new(store, forest, None, CommitVersion::EMPTY, held);
                    grow(&mut run, &source, &options);
                }
                Some(dir) => {
                    let making =
                        Store::make(disk(), dir, store_options(&options)).expect("a making");
                    let first = First {
                        covers: CommitVersion::EMPTY,
                        counter: lignin_format::v2::Counter::NONE,
                        flat_root: None,
                    };
                    let store = making.finish(first).expect("a store with no page");
                    let target = Disk::new(store);
                    let held = Held::default();
                    let mut run = Run::new(target, forest, None, CommitVersion::EMPTY, held);
                    grow(&mut run, &source, &options);
                    println!("the store was not ready {} times", run.target.not_ready);
                    run.target.store().verify().expect("the store verifies");
                }
            }
        } else {
            assert!(
                options.documents > 0 && options.steps > 0,
                "--documents and --steps"
            );
            let forest = forest_of(&view, head.flat_root, head.counter).expect("the forest");
            let held = held_of(&view).expect("the pages are counted");
            println!(
                "store: nodes={} pages={} covers={} read_seconds={:.1}",
                forest.len(),
                held.pages(),
                head.covers.get(),
                began.elapsed().as_secs_f64()
            );
            drop(view);
            let disk = Disk::new(store);
            let mut run = Run::new(disk, forest, head.flat_root, head.covers, held);
            age(&mut run, &options);
            println!("the store was not ready {} times", run.target.not_ready);
            run.target.store().verify().expect("the store verifies");
        }
    };
    // The walk of a grove goes one call deeper for each tree on a path.
    std::thread::Builder::new()
        .stack_size(STACK_BYTES)
        .spawn(run)
        .expect("a thread")
        .join()
        .expect("the run ends");
}
