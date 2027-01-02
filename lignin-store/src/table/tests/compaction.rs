//! The compaction of the arena: what it leaves of the arena, that every
//! chain is after it what it was before, and that the other operations go
//! on between its steps.

use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    thread::{self, LocalKey},
    time::{Duration, Instant},
};

use super::{
    super::chains::{
        Chains, Compacted, ALWAYS_DUE, ARENA_OVER_OLDER, MOST_PLACES, STEP_LINKS, STEP_LINKS_HERE,
    },
    chains::{drawn_workload, PAGES},
    model::Rng,
    *,
};

/// The places of one chunk of the arena.
const CHUNK: u64 = 4096;

/// A switch of the chains that is set on this thread until this is
/// dropped.
struct Set<T: Copy + 'static>(&'static LocalKey<Cell<T>>, T);

impl<T: Copy + 'static> Set<T> {
    fn new(switch: &'static LocalKey<Cell<T>>, value: T) -> Self {
        Self(switch, switch.replace(value))
    }
}

impl<T: Copy + 'static> Drop for Set<T> {
    fn drop(&mut self) {
        self.0.set(self.1);
    }
}

/// One call of the compaction, which must leave every link as a scan of
/// the table gives it. Returns whether it made a step.
fn step(table: &PageTable) -> bool {
    let before = all_links(table);
    let made = table.compact();
    assert_eq!(all_links(table), before);
    made
}

/// Begins a compaction whatever the arena holds, and makes its first
/// step.
fn begin_compaction(table: &PageTable) {
    let _due = Set::new(&ALWAYS_DUE, true);
    assert!(step(table));
}

/// Makes the steps that are left of a compaction, and returns how many
/// there were.
fn end_compaction(table: &PageTable) -> u32 {
    let mut steps = 0;
    while step(table) {
        steps += 1;
        assert!(steps < 100_000, "a compaction that does not end");
    }
    steps
}

/// Makes the steps that are left of a compaction of `chains`, and those
/// of one that is due when it has ended.
fn settle(chains: &mut Chains) {
    for _ in 0..10_000 {
        if matches!(chains.compact(), Compacted::Nothing) {
            return;
        }
    }
    panic!("a compaction that does not end");
}

/// Sets its flag when it is dropped: when the thread that holds it goes
/// on past it or ends, also by a failed assertion.
struct SetWhenDropped<'a>(&'a AtomicBool);

impl Drop for SetWhenDropped<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// Everything the table answers for the pages of `raw_pages`: every link
/// as a scan gives it, the counts, and for each page its chain, its newest
/// link and what a reader is given at every version up to `newest` + 1.
fn answers(table: &PageTable, raw_pages: &[u32], newest: u64) -> impl PartialEq + std::fmt::Debug {
    answers_at(table, raw_pages, 0..=newest + 1)
}

/// The same, with what a reader is given at each version of `versions`.
fn answers_at(
    table: &PageTable,
    raw_pages: &[u32],
    versions: impl Iterator<Item = u64> + Clone,
) -> impl PartialEq + std::fmt::Debug {
    let mut chain = Vec::new();
    let of_pages: Vec<_> = raw_pages
        .iter()
        .map(|raw| {
            let reads: Vec<_> = versions
                .clone()
                .map(|at| {
                    let visible = table.read_version(page(*raw), version(at), &mut chain);
                    let born = table.read(page(*raw), version(at), &mut Vec::new());
                    (visible, born, chain.clone())
                })
                .collect();
            (chain_of(table, *raw), table.newest(page(*raw)), reads)
        })
        .collect();
    (
        all_links(table),
        (table.pages(), table.links(), table.high_water()),
        table.trimmed_free(),
        of_pages,
    )
}

/// What write-back does to the chains of a store under a steady load, as
/// far as the table sees it. The pages are a tree: page 1 is the root, and
/// page `p` has the pages from `fan * (p - 1) + 2` on as its children. A
/// block changes forty drawn pages, and with each every page above it, up
/// to the root. A pass after each block adds one link to the chain of each
/// page that changed: a delta, or a base image once the chain has four
/// deltas. The chain of a page that got an image is trimmed once no reader
/// is below the image, as a write-back does that knows the oldest pin
/// alone: under a reader that stays, that keeps the most links a trim can
/// keep. So the pages near the root get a link in every pass, and a page
/// at the bottom one in thousands of passes.
struct Churn {
    chains: Chains,
    rng: Rng,
    pages: u32,
    fan: u32,
    /// The version of the last block.
    newest: u64,
    blocks_written: u64,
    deltas: Vec<u32>,
    /// The pages that got an image and wait for their trim, with the
    /// version of the image.
    untrimmed: BTreeMap<u32, u64>,
    /// The version the chains were last trimmed at.
    trimmed_at: u64,
    /// Whether a pass makes a step of a compaction.
    compacts: bool,
    /// How long each step took that a pass made.
    steps: Vec<Duration>,
}

impl Churn {
    /// The pages a block changes, before those above them.
    const CHANGES: usize = 40;
    /// How many blocks back the oldest reader is when none stays.
    const READERS_BACK: u64 = 24;

    /// A table of `pages` pages, each with `fan` children, as a load
    /// leaves it: page by page, an image and up to four deltas.
    fn loaded(pages: u32, fan: u32) -> Self {
        let mut churn = Self {
            chains: Chains::new(),
            rng: Rng::new(0x9E37),
            pages,
            fan,
            newest: 1,
            blocks_written: 0,
            deltas: vec![4; pages as usize + 1],
            untrimmed: BTreeMap::new(),
            trimmed_at: 0,
            compacts: true,
            steps: Vec::new(),
        };
        for raw in 1..=pages {
            for _ in 0..=raw % 5 {
                churn.push(raw);
            }
        }
        churn.untrimmed.clear();
        churn
    }

    /// Adds a link of the newest version to the chain of `raw`.
    fn push(&mut self, raw: u32) {
        self.blocks_written += 1;
        let written = self.blocks_written;
        let location = at(1 + (written % 7) as u32, 20 + written * 64);
        let deltas = &mut self.deltas[raw as usize];
        let link = if *deltas >= 4 {
            *deltas = 0;
            self.untrimmed.insert(raw, self.newest);
            base(self.newest, location)
        } else {
            *deltas += 1;
            delta(self.newest, location)
        };
        self.chains.push(page(raw), link).expect("a link in order");
    }

    /// One block and the pass of write-back after it: a link for every
    /// page the block changed, in the order of the page ids, a trim at the
    /// version `oldest` of every chain that waits for one, if that version
    /// is a new one, and one step of a compaction.
    fn turn(&mut self, oldest: u64) {
        self.newest += 1;
        let mut changed = BTreeSet::new();
        for _ in 0..Self::CHANGES {
            let mut raw = self.rng.below(u64::from(self.pages)) as u32 + 1;
            while changed.insert(raw) && raw > 1 {
                raw = (raw - 2) / self.fan + 1;
            }
        }
        for raw in changed {
            self.push(raw);
        }
        if oldest != self.trimmed_at {
            self.trimmed_at = oldest;
            let chains = &mut self.chains;
            let mut removed = Vec::new();
            self.untrimmed.retain(|raw, image| {
                chains.trim(page(*raw), version(oldest), &mut removed);
                removed.clear();
                *image > oldest
            });
        }
        let began = Instant::now();
        if self.compacts && !matches!(self.chains.compact(), Compacted::Nothing) {
            self.steps.push(began.elapsed());
        }
    }

    /// `blocks` blocks with no reader that stays.
    fn rest(&mut self, blocks: u64) {
        for _ in 0..blocks {
            self.turn(self.newest.saturating_sub(Self::READERS_BACK));
        }
    }

    /// `blocks` blocks under a reader that stays at the version before the
    /// first of them: the passes trim nothing above it.
    fn hold(&mut self, blocks: u64) {
        let reader = self.newest;
        for _ in 0..blocks {
            self.turn(reader);
        }
    }

    /// Every chain, as a scan gives them.
    fn links(&self) -> Vec<(PageId, Link)> {
        let mut links = Vec::new();
        let mut next = Some(PageId::MIN);
        while let Some(from) = next {
            next = self.chains.scan(from, &mut links);
        }
        links
    }

    /// The same chains as a load builds them: page by page, each from its
    /// oldest link.
    fn rebuilt(&self) -> Chains {
        let mut chains = Chains::new();
        for (page, link) in self.links() {
            chains.push(page, link).expect("a link in order");
        }
        chains
    }
}

/// What `chains` hold, and what it costs to read every link of them, for
/// each link: by the chain of each page, as write-back and a reader read
/// one, and by a scan of the table, as the cleaner and the table
/// checkpoint read them all. The least of five times.
fn walked(chains: &Chains, pages: u32) -> String {
    let (mut by_chain, mut by_scan) = (f64::MAX, f64::MAX);
    let mut chain = Vec::new();
    let mut scanned = Vec::new();
    for _ in 0..5 {
        let began = Instant::now();
        let mut links = 0;
        for raw in 1..=pages {
            chain.clear();
            chains.chain(page(raw), &mut chain);
            links += chain.len();
        }
        by_chain = by_chain.min(began.elapsed().as_nanos() as f64 / links as f64);
        let began = Instant::now();
        let mut links = 0;
        let mut next = Some(PageId::MIN);
        while let Some(from) = next {
            scanned.clear();
            next = chains.scan(from, &mut scanned);
            links += scanned.len();
        }
        by_scan = by_scan.min(began.elapsed().as_nanos() as f64 / links as f64);
    }
    format!(
        "{} links, {} of them older, in {} places of the arena ({:.1} MB of table): \
         by chain {by_chain:.1} ns a link, by scan {by_scan:.1} ns a link",
        chains.links(),
        chains.older_links(),
        chains.arena_places(),
        chains.memory_usage() as f64 / 1e6,
    )
}

/// A measurement, which asserts nothing of the times it prints: what a
/// read of every link costs before, under and after readers that stay,
/// with the arena left as the links leave it and with the compaction, and
/// how long a step of a compaction takes. The numbers in the environment
/// are the pages, the children of a page, the blocks under each reader,
/// the blocks between two readers, and the readers.
#[test]
#[ignore = "a measurement: run it alone, in release, with --nocapture"]
fn what_a_read_of_every_link_costs_around_a_reader_that_stays() {
    let number = |name: &str, default: u64| {
        let set = std::env::var(name)
            .ok()
            .and_then(|value| value.parse().ok());
        set.unwrap_or(default)
    };
    let pages = number("LIGNIN_CHAINS_PAGES", 100_000) as u32;
    let fan = number("LIGNIN_CHAINS_FAN", 46) as u32;
    let held = number("LIGNIN_CHAINS_HELD", 21_600);
    let rested = number("LIGNIN_CHAINS_RESTED", 21_600);
    let readers = number("LIGNIN_CHAINS_READERS", 3);
    println!(
        "{pages} pages of {fan} children, {held} blocks under each reader, {rested} between two"
    );
    for compacts in [false, true] {
        let mut churn = Churn::loaded(pages, fan);
        churn.compacts = compacts;
        churn.rest(rested);
        println!("compaction: {compacts}");
        println!("  before reader 1: {}", walked(&churn.chains, pages));
        for reader in 1..=readers {
            churn.hold(held);
            println!(
                "  under reader {reader}, at its end: {}",
                walked(&churn.chains, pages)
            );
            churn.steps.clear();
            churn.rest(rested);
            println!("  after reader {reader}: {}", walked(&churn.chains, pages));
            println!(
                "    {} steps of a compaction, {:?} in all, the longest {:?}",
                churn.steps.len(),
                churn.steps.iter().sum::<Duration>(),
                churn.steps.iter().max().copied().unwrap_or_default(),
            );
            println!(
                "    the same chains built in order: {}",
                walked(&churn.rebuilt(), pages)
            );
        }
    }
}

/// **The acceptance test.** A reader that stays, under trims by the
/// oldest pin alone, makes the chains long, and the arena with them. Once
/// it has gone, the chains are trimmed
/// back and the steps of the compaction are made, the arena holds no more
/// places than twice the older links that are left and one chunk, and the
/// table's memory has fallen with it.
#[test]
fn the_arena_is_within_its_bound_after_a_held_readers_links_are_trimmed_back() {
    assert_eq!(ARENA_OVER_OLDER, 2);
    let mut churn = Churn::loaded(20_000, 27);
    churn.rest(2_000);
    let rested = (churn.chains.older_links(), churn.chains.memory_usage());

    churn.hold(10_000);
    let held = (churn.chains.older_links(), churn.chains.memory_usage());
    let held_places = churn.chains.arena_places();
    // The reader's worth of links: ten times what the chains hold at rest.
    assert!(held.0 > 10 * rested.0, "{held:?} {rested:?}");
    assert!(held_places >= held.0);

    churn.rest(2_000);
    let steps = churn.steps.len();
    settle(&mut churn.chains);
    let older = churn.chains.older_links();
    let places = churn.chains.arena_places();
    assert!(older < 2 * rested.0, "{older} {rested:?}");
    assert!(
        places <= ARENA_OVER_OLDER * older + CHUNK,
        "{places} places of the arena for {older} older links, {held_places} under the reader"
    );
    // The memory that the arena gave back: all of what the reader's
    // links took but that bound.
    let bytes = churn.chains.memory_usage();
    let bound = (ARENA_OVER_OLDER * older + CHUNK) as usize * Chains::LINK_BYTES;
    assert!(bytes <= rested.1 + bound, "{bytes} {rested:?} {bound}");
    assert!(bytes < held.1 / 4, "{bytes} {held:?}");
    // The passes of the churn made the steps, one each.
    assert!(steps > 0);
}

/// After a compaction the older links lie in the order a walk of the
/// table reads them: page by page, each chain from its newest link, with
/// no place left out.
#[test]
fn a_compaction_puts_the_older_links_in_the_order_of_a_walk() {
    let mut churn = Churn::loaded(10_000, 22);
    churn.rest(500);
    churn.hold(2_000);
    churn.turn(churn.newest);
    let before = churn.links();
    let scattered = (1..=churn.pages)
        .flat_map(|raw| churn.chains.older_places(page(raw)))
        .collect::<Vec<_>>();
    assert!(scattered.windows(2).any(|pair| pair[1] != pair[0] + 1));

    settle(&mut churn.chains);
    assert_eq!(churn.links(), before);
    let places = (1..=churn.pages)
        .flat_map(|raw| churn.chains.older_places(page(raw)))
        .collect::<Vec<_>>();
    let in_order = (1..=churn.chains.older_links() as u32).collect::<Vec<_>>();
    assert_eq!(places, in_order);
    assert_eq!(
        churn.chains.arena_places(),
        (in_order.len() as u64).next_multiple_of(CHUNK)
    );
}

/// A compaction is due exactly when the arena holds more places than
/// twice the older links and one chunk, and a table that is within that
/// is left alone.
#[test]
fn a_compaction_is_due_when_the_arena_is_over_twice_the_older_links_and_a_chunk() {
    let table = PageTable::new();
    assert!(!step(&table));
    // Three chunks of the arena: 12,288 places.
    table.push(page(1), base(1, at(1, 20))).unwrap();
    for born in 2..=2 * CHUNK + 2 {
        table
            .push(page(1), delta(born, at(1, 20 + born * 64)))
            .unwrap();
    }
    assert_eq!(table.chains().arena_places(), 3 * CHUNK);
    assert!(!step(&table));
    let full = table.memory_usage();

    // 4,096 older links are left: 12,288 places are not more than twice
    // those and a chunk.
    let mut removed = Vec::new();
    let image = CHUNK + 2;
    table
        .consolidate(page(1), at(1, 20 + image * 64), at(2, 20))
        .unwrap();
    table.trim(page(1), version(image), &mut removed);
    assert_eq!(table.chains().older_links(), CHUNK);
    assert!(!step(&table));
    assert_eq!(table.memory_usage(), full);

    // One link fewer, and it is due: the page's chunk, and the end.
    let newest = table.newest(page(1)).unwrap();
    assert_eq!(table.discard_after(version(2 * CHUNK + 1)), 1);
    assert_eq!(table.chains().older_links(), CHUNK - 1);
    // What a reader is given at every 97th version, the first and the
    // last among them.
    let versions = (0..=newest.version.get()).rev().step_by(97);
    let before = answers_at(&table, &[1], versions.clone());
    assert!(step(&table));
    assert!(step(&table));
    assert!(!step(&table));
    assert_eq!(table.chains().arena_places(), CHUNK);
    assert_eq!(
        table.memory_usage(),
        full - 2 * 4096 * PageTable::LINK_BYTES
    );
    assert_eq!(answers_at(&table, &[1], versions), before);
}

/// A step ends after the chain that brings its links to the step's count
/// or more, or at the end of a chunk of the array: the compaction goes on
/// from the next page, and the chains it has not come to are in the arena
/// they were in.
#[test]
fn a_step_moves_whole_chains_up_to_its_count_and_no_further_than_a_chunk() {
    let table = PageTable::new();
    let raw_pages = [1, 2, 3, 5000, 50_000_000];
    let older = [3000, 3000, 3000, 10, 0];
    let mut born = 0;
    for (raw, older) in raw_pages.iter().zip(older) {
        born += 1;
        table
            .push(page(*raw), base(born, at(1, 20 + born * 64)))
            .unwrap();
        for _ in 0..older {
            born += 1;
            table
                .push(page(*raw), delta(born, at(1, 20 + born * 64)))
                .unwrap();
        }
    }
    let before = answers(&table, &raw_pages, 3);
    let passed = |table: &PageTable| {
        let chains = table.chains();
        raw_pages.map(|raw| chains.compaction_passed(page(raw)))
    };
    assert_eq!(passed(&table), [None; 5]);
    assert_eq!(STEP_LINKS, 4096);

    // Pages 1 and 2: 6,000 links, with the chain that passed 4,096.
    begin_compaction(&table);
    assert_eq!(passed(&table), [true, true, false, false, false].map(Some));
    assert_eq!(table.chains().arena_places(), 3 * CHUNK + 2 * CHUNK);
    // Page 3, and the end of its chunk.
    assert!(step(&table));
    assert_eq!(passed(&table), [true, true, true, false, false].map(Some));
    // The chunk of page 5,000, then the chunk of the last page, which has
    // nothing to move.
    assert!(step(&table));
    assert_eq!(passed(&table), [true, true, true, true, false].map(Some));
    assert!(step(&table));
    assert_eq!(passed(&table), [true; 5].map(Some));
    assert_eq!(answers(&table, &raw_pages, 3), before);
    // The end: the arena the chains were in is given back.
    assert!(step(&table));
    assert_eq!(passed(&table), [None; 5]);
    assert_eq!(table.chains().arena_places(), 3 * CHUNK);
    assert!(!step(&table));
    assert_eq!(answers(&table, &raw_pages, 3), before);
    assert_eq!(
        table.chains().older_places(page(3)),
        (6001..=9000).collect::<Vec<_>>()
    );
}

/// The drawn workload of the table's own test, with compactions begun at
/// drawn steps and their steps made between the others, a few links at a
/// time: each step answers as the model does, the table has what the
/// model has at every 97th step and at the end, every call of the
/// compaction leaves the scan of the table as it was, and the compaction
/// under way at every 150th step is made to its end with each answer of
/// the table as it was.
#[test]
fn a_drawn_workload_with_compactions_leaves_what_the_model_has() {
    let _step = Set::new(&STEP_LINKS_HERE, 3);
    // By kind of step: those made on a page the compaction under way had
    // passed, and on one it had not.
    let mut passed = [[0u32; 2]; 7];
    let (mut begun, mut ended, mut steps) = (0u32, 0u32, 0u32);
    let mut since = 0u32;
    drawn_workload(|table, newest, raw, which, rng| {
        match rng.below(24) {
            0 => {
                begin_compaction(table);
                begun += 1;
            }
            1..9 => steps += u32::from(step(table)),
            _ => {}
        }
        since += 1;
        if since == 150 {
            since = 0;
            let before = answers(table, &PAGES, newest);
            let left = end_compaction(table);
            steps += left;
            ended += u32::from(left > 0);
            assert_eq!(answers(table, &PAGES, newest), before);
        }
        if let Some(of_page) = table.chains().compaction_passed(page(raw)) {
            passed[which][usize::from(of_page)] += 1;
        }
    });
    assert!(begun > 1000 && ended > 100, "{begun} {ended}");
    assert!(steps > 5_000, "{steps}");
    assert!(
        passed.iter().flatten().all(|steps| *steps > 100),
        "{passed:?}"
    );
}

/// An arena that is full takes no link: a push and a consolidation fail,
/// and a compaction leaves a chain it has no room for where it is, whole,
/// until there is room.
#[test]
fn a_full_arena_refuses_a_link_and_leaves_a_chain_where_it_is() {
    let _most = Set::new(&MOST_PLACES, 8);
    let _step = Set::new(&STEP_LINKS_HERE, 1);
    let table = PageTable::new();
    let place = |born: u64| at(1, 20 + born * 64);
    let fill = |raw: u32, born: std::ops::RangeInclusive<u64>| {
        for born in born {
            table.push(page(raw), delta(born, place(born))).unwrap();
        }
    };
    table.push(page(1), base(1, place(1))).unwrap();
    table.push(page(2), base(1, place(1))).unwrap();
    fill(1, 2..=4);
    fill(2, 2..=6);
    assert_eq!(table.chains().arena_places(), CHUNK);
    let full = answers(&table, &[1, 2], 7);
    assert_eq!(
        table.push(page(1), delta(7, place(7))),
        Err(LinkError::TableFull)
    );
    assert_eq!(
        table.consolidate(page(2), place(6), place(9)),
        Err(LinkError::TableFull)
    );
    assert_eq!(answers(&table, &[1, 2], 7), full);

    // A compaction passes page 1, whose three older links leave five
    // places of the second arena.
    begin_compaction(&table);
    let passed = |table: &PageTable| {
        let chains = table.chains();
        [1, 2].map(|raw| chains.compaction_passed(page(raw)))
    };
    assert_eq!(passed(&table), [Some(true), Some(false)]);
    fill(1, 5..=7);
    let before = answers(&table, &[1, 2], 8);
    // Two places are left for the five older links of page 2: its chain
    // stays where it is, and the two places are free again.
    for _ in 0..3 {
        assert!(step(&table));
        assert_eq!(passed(&table), [Some(true), Some(false)]);
        assert_eq!(answers(&table, &[1, 2], 8), before);
    }
    fill(1, 8..=9);
    assert_eq!(
        table.push(page(1), delta(10, place(10))),
        Err(LinkError::TableFull)
    );
    // The first arena has no place either, and takes none for page 2.
    assert_eq!(
        table.push(page(2), delta(7, place(7))),
        Err(LinkError::TableFull)
    );

    // Room is made in both, and the compaction goes on to its end: page
    // 2, the end of the chunk, and the end.
    assert_eq!(table.discard_after(version(4)), 7);
    let before = answers(&table, &[1, 2], 8);
    assert!(step(&table));
    assert_eq!(passed(&table), [Some(true), Some(true)]);
    assert_eq!(answers(&table, &[1, 2], 8), before);
    assert!(step(&table));
    assert!(step(&table));
    assert_eq!(passed(&table), [None, None]);
    assert!(!step(&table));
    assert_eq!(answers(&table, &[1, 2], 8), before);
    fill(2, 5..=6);
}

/// Three readers, a scan of the whole table and a writer go on while the
/// arena is compacted three times. Between any two steps of a compaction
/// each reader reads every page, the scan reads the whole table, and the
/// writer adds a link to every chain: those the compaction has passed and
/// those it has not.
#[test]
fn readers_a_writer_and_a_scan_go_on_between_the_steps_of_a_compaction() {
    let _step = Set::new(&STEP_LINKS_HERE, 16);
    let table = PageTable::new();
    let location = |born: u64| BlockLocation {
        file: id(1),
        offset: 20 + born * 64,
        len: 64,
    };
    // Pages in three chunks of the array.
    let raw_pages: Vec<u32> = (1..=24).chain(5000..5024).chain(9990..10_014).collect();
    for raw in &raw_pages {
        table.push(page(*raw), base(0, location(0))).unwrap();
    }
    let done = AtomicBool::new(false);
    // Set when a reader or the scan ends, which none does before the
    // writer is done unless it panicked.
    let ended = AtomicBool::new(false);
    // How many times each reader has read every page, and the scan the
    // whole table.
    let rounds: [AtomicU64; 4] = Default::default();
    // The version the chains are trimmed at: a reader at it or above is
    // given a page version.
    let oldest = AtomicU64::new(0);
    thread::scope(|scope| {
        // The readers and the scan end when the writer does, however it
        // ends.
        let _done = SetWhenDropped(&done);
        for (reader, round) in rounds[..3].iter().enumerate() {
            let (table, raw_pages, done, oldest) = (&table, &raw_pages, &done, &oldest);
            let ended = &ended;
            scope.spawn(move || {
                let _ended = SetWhenDropped(ended);
                let mut chain = Vec::new();
                while !done.load(Ordering::Acquire) {
                    // The newest version, and two requests at versions
                    // that a trim may have taken away by the time they
                    // are read: the first reader's two are the same.
                    let trimmed_at = oldest.load(Ordering::Acquire);
                    for at in [u64::MAX - 1, trimmed_at, trimmed_at + reader as u64] {
                        for raw in raw_pages {
                            let Ok(visible) =
                                table.read_version(page(*raw), version(at), &mut chain)
                            else {
                                assert!(at < oldest.load(Ordering::Acquire));
                                continue;
                            };
                            let first = (chain[0].offset - 20) / 64;
                            for (step, block) in chain.iter().enumerate() {
                                assert_eq!(*block, location(first + step as u64));
                            }
                            // Every version has a link of every page, so
                            // a reader that is not given the newest link
                            // is given the link of its own version.
                            let born = visible.born.get();
                            assert_eq!(born, first + chain.len() as u64 - 1);
                            match visible.next {
                                Some(next) => assert_eq!((born, next.get()), (at, at + 1)),
                                None => assert!(born <= at),
                            }
                        }
                    }
                    round.fetch_add(1, Ordering::Release);
                }
            });
        }
        scope.spawn(|| {
            let _ended = SetWhenDropped(&ended);
            let mut links = Vec::new();
            while !done.load(Ordering::Acquire) {
                let mut pages = 0;
                let mut next = Some(PageId::MIN);
                while let Some(from) = next {
                    links.clear();
                    next = table.scan(from, &mut links);
                    for of_page in links.chunk_by(|one, other| one.0 == other.0) {
                        pages += 1;
                        assert!(matches!(of_page[0].1.kind, LinkKind::Base(_)));
                        for (at, (_, link)) in of_page.iter().enumerate() {
                            let born = of_page[0].1.version.get() + at as u64;
                            assert_eq!(link.version.get(), born);
                            assert_eq!(link.location(), Some(location(born)));
                        }
                    }
                }
                assert_eq!(pages, raw_pages.len());
                rounds[3].fetch_add(1, Ordering::Release);
            }
        });

        // Waits until each reader and the scan have made a whole round
        // that began after the call.
        let others_go_on = || {
            let before = rounds.each_ref().map(|round| round.load(Ordering::Acquire));
            while (rounds.iter().zip(before))
                .any(|(round, before)| round.load(Ordering::Acquire) < before + 2)
            {
                assert!(!ended.load(Ordering::Acquire), "a reader or the scan ended");
                thread::yield_now();
            }
        };
        let mut born = 0;
        let mut push = |kind: fn(CommitVersion, BlockLocation) -> Link| {
            born += 1;
            for raw in &raw_pages {
                table
                    .push(page(*raw), kind(version(born), location(born)))
                    .unwrap();
            }
            born
        };
        let mut removed = Vec::new();
        for _ in 0..3 {
            // A reader that stays: 200 links more on every chain.
            for _ in 0..200 {
                push(Link::delta);
            }
            let grown = table.memory_usage();
            // It goes: an image, three deltas after it, and a trim at the
            // image leave three older links on every chain.
            let image = push(Link::base);
            for _ in 0..3 {
                push(Link::delta);
            }
            oldest.store(image, Ordering::Release);
            for raw in &raw_pages {
                table.trim(page(*raw), version(image), &mut removed);
            }
            // The arena is over its bound, and its compaction takes a
            // step for each of the three chunks and one more at least.
            let mut steps = 0;
            while step(&table) {
                steps += 1;
                assert!(steps < 100_000, "a compaction that does not end");
                others_go_on();
                push(Link::delta);
                others_go_on();
            }
            assert!(steps >= 4, "{steps}");
            assert!(table.memory_usage() < grown);
        }
    });
}
