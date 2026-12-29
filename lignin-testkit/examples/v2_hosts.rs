//! The walk over the hosts of a store of pages, and the pass over its
//! entries among the namespaces, counted.
//!
//! ```text
//! v2_hosts STORE [--most RECORDS] [--pool MIB]
//! ```
//!
//! `STORE` is a store of pages (`lignin_store::v2::Store`), as
//! `v2_bulk DIR --store STORE` makes one of a grove. It is opened as a
//! store is opened, which writes to its directory: give it a copy.
//!
//! The walk (`grovedb_merk::store::lignin::reader::hosts`) begins at the Merk
//! that no element hosts and is made three times:
//!
//! 1. in one piece on the pages as the open left them, for its time and
//!    for the images that the store brought in from its files;
//! 2. in one piece on pages that note each page they are asked for;
//! 3. in pieces of `--most` records (4,096 with no such option), each
//!    piece under a lower half of its own from the place where the piece
//!    before ended, on such pages too.
//!
//! The pass over the entries is made once on each kind of pages.
//! `--pool` is the room of the store's pool in MiB.
//!
//! Two more counts are of the whole store: the Merks by their prefixes
//! (`reader::walked::by_prefix`), with the bytes of memory that they
//! hold, and the flat records of the four columns, with how many
//! namespaces hold one that no entry among the namespaces names the
//! column of.

use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    path::PathBuf,
    sync::Arc,
    time::Instant,
};

use grovedb::engine::lignin::reader::hosts::GroveNames;
use grovedb_merk::store::lignin::reader::{
    hosts::{Place, Root, Shown, Walk},
    walked::{by_prefix, ByPrefix},
    Hosts, Hung, Spine, SpineMerk,
};
use lignin_format::v2::{flat, rows::Column, PageKind, PAGE_SIZE};
use lignin_io::StdVfs;
use lignin_store::v2::{
    Epoch, Error as StoreError, Identity, NodePlace, Options as StoreOptions, PageNumber, Pages,
    Store, View,
};
use lignin_tree::flat_rows::FlatRows;

/// The pages of a view, which note each page that they are asked for.
struct Asked<'s> {
    pages: &'s View,
    asked: Cell<u64>,
    /// One bit for each page number that was asked for.
    seen: RefCell<Vec<u64>>,
    /// The pages that were asked for and are no spine pages.
    others: Cell<u64>,
}

impl<'s> Asked<'s> {
    fn of(pages: &'s View) -> Self {
        Self {
            pages,
            asked: Cell::new(0),
            seen: RefCell::default(),
            others: Cell::new(0),
        }
    }

    /// How often a page was asked for, how many pages were, and how
    /// many of those are no spine pages; then nothing is noted.
    fn take(&self) -> (u64, u64, u64) {
        let seen = self.seen.take();
        let distinct = seen.iter().map(|word| u64::from(word.count_ones())).sum();
        (self.asked.take(), distinct, self.others.take())
    }
}

impl Pages for Asked<'_> {
    type Pin<'a>
        = <View as Pages>::Pin<'a>
    where
        Self: 'a;

    fn epoch(&self) -> Epoch {
        self.pages.epoch()
    }

    fn page(&self, page: PageNumber) -> Result<Self::Pin<'_>, StoreError> {
        let pin = self.pages.page(page)?;
        self.asked.set(self.asked.get() + 1);
        let (word, bit) = ((page.get() / 64) as usize, page.get() % 64);
        let mut seen = self.seen.borrow_mut();
        if seen.len() <= word {
            seen.resize(word + 1, 0);
        }
        if seen[word] & (1 << bit) == 0 {
            seen[word] |= 1 << bit;
            if pin[0] != PageKind::Spine.code() {
                self.others.set(self.others.get() + 1);
            }
        }
        Ok(pin)
    }

    fn moved(&self, identity: Identity) -> Option<NodePlace> {
        self.pages.moved(identity)
    }

    fn numbers(&self) -> impl Iterator<Item = PageNumber> + '_ {
        self.pages.numbers()
    }
}

/// What a walk showed.
#[derive(Debug, Default)]
struct Counts {
    pieces: u64,
    records: u64,
    shown: u64,
    with_a_node: u64,
    later: u64,
    under: u64,
    unlinked: u64,
    deepest: usize,
    path_bytes: u64,
    prefixes: HashSet<[u8; 32]>,
}

impl Counts {
    fn see<M>(&mut self, shown: &Shown<'_, M>) {
        self.shown += 1;
        self.with_a_node += u64::from(shown.hung.has_node);
        self.later += u64::from(shown.position > 0);
        self.under += u64::from(shown.under);
        self.unlinked += u64::from(shown.hung.unlinked);
        self.deepest = self.deepest.max(shown.path.len());
        self.path_bytes += shown.path.iter().map(|key| key.len() as u64).sum::<u64>();
        self.prefixes.insert(shown.prefix);
    }

    fn print(&self, name: &str, seconds: f64) {
        println!(
            "{name}: pieces={} records={} shown={} with_a_node={} later={} under={} unlinked={} deepest={} \
             path_bytes={} prefixes={} seconds={seconds:.3}",
            self.pieces,
            self.records,
            self.shown,
            self.with_a_node,
            self.later,
            self.under,
            self.unlinked,
            self.deepest,
            self.path_bytes,
            self.prefixes.len(),
        );
    }
}

/// The walk from the base in one piece.
fn whole<'v, P: Pages>(pages: &'v P, flat_root: Option<PageNumber>) -> Counts
where
    P::Pin<'v>: Clone,
{
    let mut lower = Spine::new(pages, flat_root);
    let mut counts = Counts::default();
    let Some(root) = Root::base(&mut lower).expect("the entries are read") else {
        return counts;
    };
    let mut walk = Walk::new(root);
    let ended = walk.piece(&mut lower, &mut GroveNames, usize::MAX, &mut |shown| {
        counts.see(&shown);
        Ok(())
    });
    assert!(ended.expect("the walk"));
    counts.pieces = 1;
    counts.records = walk.read();
    counts
}

/// The walk from the base in pieces of `most` records, each under a
/// lower half of its own, from the place where the piece before ended.
fn from_places<'v, P: Pages>(pages: &'v P, flat_root: Option<PageNumber>, most: usize) -> Counts
where
    P::Pin<'v>: Clone,
{
    let mut counts = Counts::default();
    let mut place = Some(Place::default());
    while let Some(from) = place {
        let mut lower = Spine::new(pages, flat_root);
        let Some(root) = Root::base(&mut lower).expect("the entries are read") else {
            return counts;
        };
        let mut walk =
            Walk::at(&mut lower, &mut GroveNames, root, &from).expect("the way down is read");
        let piece = walk.piece(&mut lower, &mut GroveNames, most, &mut |shown| {
            counts.see(&shown);
            Ok(())
        });
        piece.expect("a piece of the walk");
        counts.pieces += 1;
        counts.records += walk.read();
        place = walk.place();
    }
    counts
}

/// The pass over the entries: how many there are, how many name a Merk
/// that no element hosts, and how many hold records of each line.
fn entries<'v, P: Pages>(pages: &'v P, flat_root: Option<PageNumber>) -> (u64, u64, [u64; 4])
where
    P::Pin<'v>: Clone,
{
    let mut lower = Spine::new(pages, flat_root);
    let (mut shown, mut unhosted, mut lines) = (0, 0, [0; 4]);
    let last = lower.entries(None, usize::MAX, &mut |named| {
        shown += 1;
        unhosted += u64::from(named.unhosted.is_some());
        for (line, holds) in lines.iter_mut().zip(named.lines) {
            *line += u64::from(holds);
        }
        Ok(true)
    });
    assert!(last.expect("the entries are read").is_none());
    (shown, unhosted, lines)
}

/// The Merks of the store by their prefixes.
fn merks<'v, P: Pages>(pages: &'v P, flat_root: Option<PageNumber>) -> ByPrefix<SpineMerk>
where
    P::Pin<'v>: Clone,
{
    let mut lower = Spine::new(pages, flat_root);
    by_prefix(&mut lower, &mut GroveNames).expect("the Merks by their prefixes")
}

/// The flat records of the four columns: how many there are, how many
/// namespaces hold one in a column, each counted by its prefix and its
/// generation, and how many of those no entry among the namespaces names
/// that column of.
fn flat_records<'v, P: Pages>(pages: &'v P, flat_root: Option<PageNumber>) -> (u64, u64, u64)
where
    P::Pin<'v>: Clone,
{
    let mut lower = Spine::new(pages, flat_root);
    let mut named = HashSet::new();
    let last = lower.entries(None, usize::MAX, &mut |entry| {
        for (column, holds) in entry.lines.iter().enumerate() {
            if *holds {
                named.insert((entry.prefix, entry.generation, column));
            }
        }
        Ok(true)
    });
    assert!(last.expect("the entries are read").is_none());
    let mut rows = FlatRows::new(pages, flat_root);
    let (mut records, mut namespaces, mut unnamed) = (0, 0, 0);
    for (at, column) in Column::RECORDS.iter().enumerate() {
        let mut on = rows.seek(&[column.code()]).expect("a seek");
        let mut head = None;
        while on {
            let key = rows.key().expect("a row");
            if key[0] != column.code() {
                break;
            }
            let (_, prefix, generation, _) = flat::split_name(key).expect("a record's name");
            let this = (*prefix, generation.get(), at);
            records += 1;
            if head != Some(this) {
                namespaces += 1;
                unnamed += u64::from(!named.contains(&this));
                head = Some(this);
            }
            on = rows.step().expect("a step");
        }
    }
    (records, namespaces, unnamed)
}

fn main() {
    let mut args = std::env::args().skip(1);
    let (mut dir, mut most, mut pool) = (None, 4096_usize, None);
    while let Some(arg) = args.next() {
        let mut number = |name: &str| -> usize {
            let value = args
                .next()
                .unwrap_or_else(|| panic!("{name} takes a number"));
            value
                .parse()
                .unwrap_or_else(|_| panic!("{name} takes a number"))
        };
        match arg.as_str() {
            "--most" => most = number("--most"),
            "--pool" => pool = Some(number("--pool") << 20),
            _ => dir = Some(PathBuf::from(arg)),
        }
    }
    let dir = dir.expect("v2_hosts STORE [--most RECORDS] [--pool MIB]");
    let mut options = StoreOptions::default();
    if let Some(pool) = pool {
        options.pool_bytes = pool;
    }
    let store = Store::open(Arc::new(StdVfs), &dir, options).expect("the store opens");
    let view = store.view();
    let flat_root = view.table().head().flat_root;
    let pages = view.numbers().count() as u64;
    println!(
        "store: pages={pages} mb={:.2} pool_mb={} flat_root={flat_root:?}",
        (pages * PAGE_SIZE as u64) as f64 / 1e6,
        options.pool_bytes >> 20,
    );
    // 1. On the pages as the open left them.
    let before = store.stats().brought_in;
    let began = Instant::now();
    let (shown, unhosted, lines) = entries(&view, flat_root);
    let seconds = began.elapsed().as_secs_f64();
    let brought_in = store.stats().brought_in - before;
    println!(
        "entries, first: shown={shown} unhosted={unhosted} lines_data_aux_roots_meta={lines:?} \
         brought_in={brought_in} seconds={seconds:.3}"
    );
    let before = store.stats().brought_in;
    let began = Instant::now();
    let first = whole(&view, flat_root);
    first.print("walk, first", began.elapsed().as_secs_f64());
    let stats = store.stats();
    println!(
        "walk, first, images: brought_in={} of_them_spine={}",
        stats.brought_in - before,
        stats.brought_in_of(PageKind::Spine),
    );
    // 2. On pages that note what they are asked for.
    let noted = Asked::of(&view);
    let began = Instant::now();
    let again = entries(&noted, flat_root);
    assert_eq!(again, (shown, unhosted, lines));
    let (asked, distinct, _) = noted.take();
    println!(
        "entries, noted: asked={asked} pages={distinct} seconds={:.3}",
        began.elapsed().as_secs_f64()
    );
    let before = store.stats().brought_in;
    let began = Instant::now();
    let second = whole(&noted, flat_root);
    second.print("walk, noted", began.elapsed().as_secs_f64());
    let (asked, distinct, others) = noted.take();
    println!(
        "walk, noted, pages: asked={asked} pages={distinct} of_them_no_spine_pages={others} brought_in={}",
        store.stats().brought_in - before,
    );
    assert_eq!(
        (second.records, second.shown, second.prefixes.len()),
        (first.records, first.shown, first.prefixes.len())
    );
    // 3. In pieces, from places.
    let before = store.stats().brought_in;
    let began = Instant::now();
    let third = from_places(&noted, flat_root, most);
    third.print(
        &format!("walk, from places, pieces of {most}"),
        began.elapsed().as_secs_f64(),
    );
    let (asked, distinct, others) = noted.take();
    println!(
        "walk, from places, pages: asked={asked} pages={distinct} of_them_no_spine_pages={others} \
         brought_in={}",
        store.stats().brought_in - before,
    );
    assert_eq!(
        (third.records, third.shown, third.prefixes.len()),
        (first.records, first.shown, first.prefixes.len())
    );
    assert_eq!(third.prefixes, first.prefixes);
    // 4. The Merks by their prefixes.
    let began = Instant::now();
    let held = merks(&view, flat_root);
    let seconds = began.elapsed().as_secs_f64();
    assert!(first
        .prefixes
        .iter()
        .all(|prefix| held.get(prefix).is_some()));
    assert_eq!(held.len() as u64, first.shown - first.under + unhosted);
    println!(
        "merks by prefix: merks={} bytes={} bytes_each={} seconds={seconds:.3}",
        held.len(),
        held.bytes(),
        std::mem::size_of::<([u8; 32], Hung<SpineMerk>)>(),
    );
    // 5. The flat records, and the entries that name their columns.
    let began = Instant::now();
    let (records, namespaces, unnamed) = flat_records(&view, flat_root);
    println!(
        "flat records: records={records} namespaces_by_column={namespaces} \
         of_them_with_no_entry_that_names_the_column={unnamed} seconds={:.3}",
        began.elapsed().as_secs_f64()
    );
}
