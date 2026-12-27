//! Runs of the maker of one group over a store, counted: a forest whose
//! changes are written back group by group, with a relayout beside them.
//!
//! [`Run`] stands where the writer of a store stands. It holds a forest
//! in memory ([`Forest`]), which whoever drives the run changes: the
//! writes of a workload through a [`Driver`](super::drive::Driver), or
//! the nodes of a state put one by one ([`Source`]). A block of changes
//! is a commit; a group of blocks is laid out by the maker
//! ([`lay_out_relaying`]), written, and carried out by a [`Target`]: a
//! store in memory, or a store of pages in a directory ([`Disk`]).
//!
//! What a run counts is the maker's own account of each layout
//! ([`MakeReport`]), the images of each write-back and the runs they
//! make where their places lie one behind the other, and the time of the
//! maker and of the store apart. What the pages then hold is measured
//! from the forest, which knows the place of every record ([`ways`],
//! [`Reads`]), and from the pages themselves ([`scan`]).

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    time::{Duration, Instant},
};

use lignin_format::{
    v2::{
        log::GroupWriter,
        long::LongShape,
        rows::{NamespaceEntry, Row},
        spine::{self, Hosting, SpinePage, Value, ValueKind, SHORT_FEATURE},
        value::{self, ValuePage},
        Counter, Generation, NodePlace, PageKind, PageNumber, Place, PAGE_SIZE,
    },
    CommitVersion,
};
use lignin_store::v2::{Error as StoreError, Pages, Store};
use lignin_tree::maker::{
    check::{CheckError, Seen, Walk},
    forest::{BaseRow, Forest, MerkId, NodeId, Shape},
    group::Group,
    lay_out, lay_out_relaying,
    mem::MemStore,
    Layout, Made, MakeError, MakeReport, Pass,
};

use super::{feed::ROOT, measure::Ways};
use crate::workload::Rng;

const DOMAIN_RUN: u64 = 0x12B5;

/// The pages that the store writes with one call where their places lie
/// one behind the other, at most.
const RUN_PAGES: usize = 256;

/// Why a run stopped.
#[derive(Debug)]
pub enum RunError {
    /// The maker refused a group or failed.
    Make(MakeError),
    /// The store refused or failed.
    Store(StoreError),
    /// The pages are none that a reader may rely on.
    Check(CheckError),
    /// The store or the run is not what the run takes it to be.
    State(String),
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Make(error) => write!(f, "the maker: {error}"),
            Self::Store(error) => write!(f, "the store: {error}"),
            Self::Check(error) => write!(f, "the pages: {error}"),
            Self::State(what) => write!(f, "{what}"),
        }
    }
}

impl std::error::Error for RunError {}

impl From<MakeError> for RunError {
    fn from(error: MakeError) -> Self {
        Self::Make(error)
    }
}

impl From<StoreError> for RunError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

impl From<CheckError> for RunError {
    fn from(error: CheckError) -> Self {
        Self::Check(error)
    }
}

/// The time of a run's write-backs: the maker's layout, its images with
/// the naming of the top, and the store's part.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Spent {
    /// In [`lay_out_relaying`].
    pub lay_out: Duration,
    /// In [`Layout::write`] and the naming of the top.
    pub write: Duration,
    /// In the store: the write-back carried out and handed over, and the
    /// log cut behind it.
    pub store: Duration,
}

impl Spent {
    fn add(&mut self, other: &Self) {
        self.lay_out += other.lay_out;
        self.write += other.write;
        self.store += other.store;
    }
}

/// What is done over the pages of a target's newest epoch.
pub trait OverPages {
    /// What it gives.
    type Out;

    /// Does it over `pages`.
    fn over<P: Pages>(self, pages: &P) -> Self::Out;
}

/// Where the pages of a run go.
pub trait Target {
    /// A commit happened: its version, and the identity counter after
    /// it.
    fn commit(&mut self, version: CommitVersion, counter: Counter) -> Result<(), RunError>;

    /// Lays `group` out over the newest epoch, whose flat tree has the
    /// root `flat_root`, with the next `count` pages of `pass`, and
    /// writes it back.
    fn write_back<G: Group>(
        &mut self,
        group: &G,
        flat_root: Option<PageNumber>,
        pass: &Pass,
        count: u32,
        spent: &mut Spent,
    ) -> Result<Made, RunError>;

    /// Does `over` over the pages of the newest epoch.
    fn pages<O: OverPages>(&self, over: O) -> O::Out;
}

fn lay<P: Pages, G: Group>(
    pages: &P,
    flat_root: Option<PageNumber>,
    group: &G,
    pass: &Pass,
    count: u32,
) -> Result<Layout, MakeError> {
    match count {
        0 => lay_out(pages, flat_root, group),
        count => lay_out_relaying(pages, flat_root, group, pass, count),
    }
}

impl Target for MemStore {
    fn commit(&mut self, _: CommitVersion, _: Counter) -> Result<(), RunError> {
        Ok(())
    }

    fn write_back<G: Group>(
        &mut self,
        group: &G,
        flat_root: Option<PageNumber>,
        pass: &Pass,
        count: u32,
        spent: &mut Spent,
    ) -> Result<Made, RunError> {
        // A store in memory that a builder filled knows no root of a
        // flat tree: the run does.
        let began = Instant::now();
        let layout = lay(&*self, flat_root, group, pass, count)?;
        spent.lay_out += began.elapsed();
        let began = Instant::now();
        let written = layout.write(self)?;
        let made = written.name_top(&*self)?;
        spent.write += began.elapsed();
        let began = Instant::now();
        self.carry_out(made.back())?;
        spent.store += began.elapsed();
        Ok(made)
    }

    fn pages<O: OverPages>(&self, over: O) -> O::Out {
        over.over(self)
    }
}

/// A store of pages in a directory, as a run writes to it: each commit
/// is a group of the log that states nothing but its version and the
/// counter, each write-back is carried out and handed over, and the log
/// is cut behind it.
#[derive(Debug)]
pub struct Disk {
    store: Store,
    /// The calls that the store was not ready for: each was made again.
    pub not_ready: u64,
}

impl Disk {
    /// A target over `store`.
    pub fn new(store: Store) -> Self {
        Self {
            store,
            not_ready: 0,
        }
    }

    /// The store.
    pub fn store(&self) -> &Store {
        &self.store
    }

    /// The store, when the run has ended.
    pub fn into_store(self) -> Store {
        self.store
    }
}

/// Makes a call of the store again while it answers that it is not ready
/// and nothing was taken, and counts each such answer.
fn ready<T>(
    not_ready: &mut u64,
    mut call: impl FnMut() -> Result<T, StoreError>,
) -> Result<T, StoreError> {
    loop {
        match call() {
            Err(StoreError::NotReady { .. }) => {
                *not_ready += 1;
                std::thread::yield_now();
            }
            other => return other,
        }
    }
}

impl Target for Disk {
    fn commit(&mut self, version: CommitVersion, counter: Counter) -> Result<(), RunError> {
        let mut group = Vec::new();
        GroupWriter::new(version, counter, &mut group)
            .finish()
            .map_err(|error| RunError::State(format!("the group of a commit: {error}")))?;
        let Self { store, not_ready } = self;
        ready(not_ready, || store.commit(&group, None).map(|_| ()))?;
        Ok(())
    }

    fn write_back<G: Group>(
        &mut self,
        group: &G,
        flat_root: Option<PageNumber>,
        pass: &Pass,
        count: u32,
        spent: &mut Spent,
    ) -> Result<Made, RunError> {
        let Self { store, not_ready } = self;
        loop {
            let view = store.view();
            if view.table().head().flat_root != flat_root {
                return Err(RunError::State(
                    "the store has another flat tree than the run".into(),
                ));
            }
            let mut session = ready(not_ready, || store.write_back())?;
            let began = Instant::now();
            let layout = lay(&view, flat_root, group, pass, count)?;
            spent.lay_out += began.elapsed();
            let began = Instant::now();
            let made = layout.write(&mut session)?.name_top(&view)?;
            spent.write += began.elapsed();
            let began = Instant::now();
            // A write-back that the store was not ready for took nothing:
            // its numbers and places are free again, and it is made anew.
            let carried = match session.carry_out(made.back()) {
                Err(StoreError::NotReady { .. }) => {
                    *not_ready += 1;
                    std::thread::yield_now();
                    continue;
                }
                carried => carried?,
            };
            carried.hand_over()?;
            ready(not_ready, || store.cut_log())?;
            spent.store += began.elapsed();
            return Ok(made);
        }
    }

    fn pages<O: OverPages>(&self, over: O) -> O::Out {
        over.over(&self.store.view())
    }
}

/// What a run counted.
#[derive(Debug, Clone, Copy, Default)]
pub struct Totals {
    /// The steps, as whoever drives the run counts them.
    pub steps: u64,
    /// The commits and the write-backs.
    pub commits: u64,
    /// See [`Self::commits`].
    pub groups: u64,
    /// What the layouts counted, summed.
    pub report: MakeReport,
    /// The images of the write-backs, and the runs they make: images at
    /// places that lie one behind the other in one file are one write.
    pub images: u64,
    /// See [`Self::images`].
    pub runs: u64,
    /// The time of the write-backs.
    pub spent: Spent,
}

/// The pages of each kind that a store holds, as the layouts' counts say.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Held {
    /// Spine pages.
    pub spine: u64,
    /// Value pages, those of a Merk's own and the shared ones.
    pub value: u64,
    /// The pages of values longer than a page, with their index pages.
    pub long: u64,
    /// The pages of the flat tree.
    pub flat: u64,
}

impl Held {
    /// All of them.
    pub fn pages(&self) -> u64 {
        self.spine + self.value + self.long + self.flat
    }

    fn take(&mut self, report: &MakeReport) {
        let after = |held: u64, new: u64, gone: u64| (held + new).saturating_sub(gone);
        self.spine = after(self.spine, report.new, report.given_up);
        self.value = after(self.value, report.value_new, report.value_given_up);
        self.long = after(self.long, report.long_made, report.long_given_up);
        self.flat = after(self.flat, report.flat_new, report.flat_given_up);
    }
}

/// The runs that images at `places` make.
fn runs_of(mut places: Vec<Place>) -> u64 {
    places.sort_unstable();
    let (mut runs, mut length) = (0, 0);
    let mut last: Option<Place> = None;
    for place in places {
        let follows = last.is_some_and(|last| {
            last.file() == place.file()
                && u64::from(last.index()) + 1 == u64::from(place.index())
                && length < RUN_PAGES
        });
        match follows {
            true => length += 1,
            false => {
                runs += 1;
                length = 1;
            }
        }
        last = Some(place);
    }
    runs
}

/// A forest whose changes are written back to a target, group by group.
#[derive(Debug)]
pub struct Run<T: Target> {
    /// Where the pages go.
    pub target: T,
    /// The forest: whoever drives the run changes it between the calls.
    pub forest: Forest,
    /// Where the relayout stands.
    pub pass: Pass,
    /// The version of the last commit.
    version: u64,
    /// The root of the flat tree of the newest epoch.
    flat_root: Option<PageNumber>,
    /// What the run counted from its beginning, and since the last call
    /// of [`Self::lap`].
    pub totals: Totals,
    since: Totals,
    /// The pages that the store holds, by the layouts' counts.
    pub held: Held,
    /// The most pages it held after a write-back, and the steps then.
    pub most: (u64, u64),
}

impl<T: Target> Run<T> {
    /// The place of the root Merk's root, and whether every value of the
    /// root Merk lies in value pages of its own.
    pub fn base(&self) -> (Option<NodePlace>, bool) {
        let root = self.forest.root(self.forest.base());
        (
            root.and_then(|root| self.forest.place(root)),
            self.forest.base_own(),
        )
    }

    /// The root of the flat tree of the newest epoch.
    pub fn flat_root(&self) -> Option<PageNumber> {
        self.flat_root
    }

    /// A run over `target`, whose pages `forest` was read from and whose
    /// flat tree has the root `flat_root`, after the commit `version`.
    /// `held` is what the target holds.
    pub fn new(
        target: T,
        forest: Forest,
        flat_root: Option<PageNumber>,
        version: CommitVersion,
        held: Held,
    ) -> Self {
        Self {
            target,
            forest,
            pass: Pass::new(),
            version: version.get(),
            flat_root,
            totals: Totals::default(),
            since: Totals::default(),
            held,
            most: (held.pages(), 0),
        }
    }

    /// Counts `steps` steps.
    pub fn step(&mut self, steps: u64) {
        self.totals.steps += steps;
        self.since.steps += steps;
    }

    /// A commit of what the forest took since the last.
    pub fn commit(&mut self) -> Result<(), RunError> {
        self.version += 1;
        let version = CommitVersion::new(self.version)
            .ok_or_else(|| RunError::State("no version is left".into()))?;
        self.target.commit(version, self.forest.counter())?;
        self.totals.commits += 1;
        self.since.commits += 1;
        Ok(())
    }

    /// The write-back of what the forest took since the last one, which
    /// covers the last commit, with the next `relay` pages of the pass.
    pub fn group(&mut self, relay: u32) -> Result<Made, RunError> {
        let covers = CommitVersion::new(self.version)
            .ok_or_else(|| RunError::State("a write-back before the first commit".into()))?;
        let mut spent = Spent::default();
        let made = {
            let group = self.forest.group(covers);
            let flat_root = self.flat_root;
            (self.target).write_back(&group, flat_root, &self.pass, relay, &mut spent)?
        };
        self.flat_root = made.back().flat_root();
        self.forest.taken(&made);
        self.pass.taken(&made);
        let report = made.report();
        let places: Vec<Place> = made.back().images().map(|((_, place), _)| place).collect();
        let images = places.len() as u64;
        let runs = runs_of(places);
        for totals in [&mut self.totals, &mut self.since] {
            totals.groups += 1;
            totals.report.add(&report);
            totals.images += images;
            totals.runs += runs;
            totals.spent.add(&spent);
        }
        self.held.take(&report);
        if self.held.pages() > self.most.0 {
            self.most = (self.held.pages(), self.totals.steps);
        }
        Ok(made)
    }

    /// What the run counted since the last call of this.
    pub fn lap(&mut self) -> Totals {
        std::mem::take(&mut self.since)
    }
}

/// The root Merk of a store, as its entry among the namespaces of the
/// flat tree states it.
#[derive(Debug, Clone)]
pub struct Base {
    /// The entry without the root: what a forest states it with.
    pub row: BaseRow,
    /// The generation of the root Merk.
    pub generation: Generation,
    /// The place of its root's record, or `None` where it has no node.
    pub root: Option<NodePlace>,
    /// Whether every value of it lies in value pages of its own.
    pub own_value_pages: bool,
}

/// Reads the entry of the root Merk from the flat tree under
/// `flat_root`.
pub fn base_of<P: Pages>(pages: &P, flat_root: Option<PageNumber>) -> Result<Base, RunError> {
    let no_base = || RunError::State("the flat tree has no entry of the root Merk".into());
    let mut base: Option<Base> = None;
    Walk::new(pages).flat(flat_root.ok_or_else(no_base)?, &mut |key, value| {
        let Ok(Row::Namespace { prefix, generation }) = Row::of(key) else {
            return;
        };
        let Ok(entry) = NamespaceEntry::read(value) else {
            return;
        };
        if let (true, Some(merk)) = (*prefix == ROOT, entry.unhosted) {
            base = Some(Base {
                row: BaseRow {
                    key: key.to_vec(),
                    tree_type: entry.tree_type,
                    columns: entry.columns,
                    unlinked: entry.unlinked,
                },
                generation,
                root: merk.root,
                own_value_pages: merk.own_value_pages,
            });
        }
    })?;
    base.ok_or_else(no_base)
}

/// Reads the forest that the pages of a store hold: the root Merk by its
/// entry among the namespaces of the flat tree under `flat_root`, and
/// every Merk below it. `counter` is the store's counter of identities.
pub fn forest_of<P: Pages>(
    pages: &P,
    flat_root: Option<PageNumber>,
    counter: Counter,
) -> Result<Forest, RunError> {
    let base = base_of(pages, flat_root)?;
    Ok(Forest::from_pages(
        pages,
        base.root,
        base.own_value_pages,
        base.generation,
        base.row,
        counter,
    )?)
}

/// Counts the pages of each kind that `pages` holds.
pub fn held_of<P: Pages>(pages: &P) -> Result<Held, RunError> {
    let mut held = Held::default();
    for number in pages.numbers() {
        let kind = PageKind::from_code(pages.page(number)?[0])
            .map_err(|error| RunError::State(format!("{number}: {error}")))?;
        match kind {
            PageKind::Spine => held.spine += 1,
            PageKind::ValueOwn | PageKind::ValueShared => held.value += 1,
            PageKind::Long | PageKind::LongIndex => held.long += 1,
            PageKind::FlatLeaf | PageKind::FlatBranch => held.flat += 1,
            _ => {}
        }
    }
    Ok(held)
}

/// How full the pages of a kind are.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Fill {
    /// The pages.
    pub pages: u64,
    /// The bytes that what they hold takes, and the bytes they have room
    /// for.
    pub bytes: u64,
    /// See [`Self::bytes`].
    pub room: u64,
}

impl Fill {
    /// The share of the room that is taken, of a hundred.
    pub fn percent(&self) -> f64 {
        100.0 * self.bytes as f64 / self.room.max(1) as f64
    }

    fn take(&mut self, bytes: usize, room: usize) {
        self.pages += 1;
        self.bytes += bytes as u64;
        self.room += room as u64;
    }
}

/// The values of one Merk that lie outside their records.
#[derive(Debug, Clone, Default)]
pub struct MerkValues {
    /// The nodes of the Merk.
    pub nodes: u64,
    /// Those whose value lies outside its record, the bytes of those
    /// values, and the value pages that the records name.
    pub outside: u64,
    /// See [`Self::outside`].
    pub bytes: u64,
    /// See [`Self::outside`].
    pub pages: HashSet<PageNumber>,
    /// What the Merk's host says: every value lies in pages of its own.
    pub own: bool,
    /// The entries of its values that lie in value pages of a Merk's
    /// own, and those that lie in shared pages, by the kind of the page
    /// that holds each.
    pub in_own: Entries,
    /// See [`Self::in_own`].
    pub in_shared: Entries,
}

/// The entries of one Merk in the value pages of one kind.
#[derive(Debug, Clone, Default)]
pub struct Entries {
    /// How many they are.
    pub count: u64,
    /// The bytes they take in their pages, each with its slot.
    pub bytes: u64,
    /// The pages they lie in.
    pub pages: HashSet<PageNumber>,
}

/// What the pages of a store hold, read page by page.
#[derive(Debug, Clone, Default)]
pub struct Scan {
    /// The pages by the code of their kind.
    pub kinds: BTreeMap<u8, u64>,
    /// The records.
    pub records: u64,
    /// The spine pages, those of them under half, the value pages of a
    /// Merk's own, and the shared ones.
    pub spine: Fill,
    /// See [`Self::spine`].
    pub spine_under_half: u64,
    /// See [`Self::spine`].
    pub own: Fill,
    /// See [`Self::spine`].
    pub shared: Fill,
    /// The Merks that hold a value outside its record.
    pub merks: HashMap<MerkId, MerkValues>,
}

impl Scan {
    /// The Merks that have a value in a page of a Merk's own, and those
    /// that have one in a shared page, by the kind of the pages. A Merk
    /// with values in both is in both.
    pub fn merks_with_values(&self) -> (u64, u64) {
        let (mut own, mut shared) = (0, 0);
        for merk in self.merks.values() {
            own += u64::from(merk.in_own.count > 0);
            shared += u64::from(merk.in_shared.count > 0);
        }
        (own, shared)
    }

    /// The Merks of more than `nodes` nodes whose entries in shared
    /// pages take half the room of a page of a Merk's own or more, which
    /// is what gives a Merk that is read whole pages of its own: how
    /// many, the bytes of those entries, and of the one with the most
    /// its nodes, its entries in shared pages, their bytes and the
    /// shared pages they lie in.
    pub fn large_in_shared(&self, nodes: u64) -> (u64, u64, [u64; 4]) {
        let half = value::OWN_ROOM as u64 / 2;
        let large = |merk: &&MerkValues| merk.nodes > nodes && merk.in_shared.bytes >= half;
        let (mut count, mut bytes, mut worst) = (0, 0, [0; 4]);
        for merk in self.merks.values().filter(large) {
            let shared = &merk.in_shared;
            count += 1;
            bytes += shared.bytes;
            if shared.bytes > worst[2] {
                worst = [
                    merk.nodes,
                    shared.count,
                    shared.bytes,
                    shared.pages.len() as u64,
                ];
            }
        }
        (count, bytes, worst)
    }
}

/// Reads every page of `pages`: its kind, how full it is, and of every
/// record of `forest` whether its value lies outside it. `base_own` is
/// what the root Merk's row says of its values.
pub fn scan<P: Pages>(pages: &P, forest: &Forest, base_own: bool) -> Result<Scan, RunError> {
    let format = |page: PageNumber| {
        move |error: lignin_format::v2::Error| RunError::State(format!("{page}: {error}"))
    };
    let fault = |page: PageNumber| {
        move |error: lignin_format::v2::Fault| RunError::State(format!("{page}: {error}"))
    };
    let mut scan = Scan::default();
    let mut nodes: HashMap<MerkId, u64> = HashMap::new();
    let mut own: HashMap<MerkId, bool> = HashMap::from([(forest.base(), base_own)]);
    for number in pages.numbers() {
        let image = pages.page(number)?;
        *scan.kinds.entry(image[0]).or_default() += 1;
        match PageKind::from_code(image[0]).map_err(format(number))? {
            PageKind::Spine => {
                let page = SpinePage::from_opened(&image).map_err(format(number))?;
                let (mut bytes, mut slots) = (0, 0);
                for found in page.nodes() {
                    let (slot, node) = found.map_err(format(number))?;
                    bytes += node.encoded_len(number).map_err(fault(number))?;
                    slots = slots.max(slot.index() + 1);
                    scan.records += 1;
                    let Some(held) = forest.node_of(node.identity) else {
                        continue;
                    };
                    let merk = forest.merk_of(held);
                    *nodes.entry(merk).or_default() += 1;
                    if let Value::Outside { page, len, .. } = node.value {
                        let values = scan.merks.entry(merk).or_default();
                        values.outside += 1;
                        values.bytes += u64::from(len);
                        values.pages.insert(page);
                    }
                    if let Hosting::Merks(merks) = node.hosting {
                        for (position, hosted) in merks.iter().enumerate() {
                            if let Some(merk) = forest.hosted(held, position) {
                                own.insert(merk, hosted.own_value_pages);
                            }
                        }
                    }
                }
                let bytes = bytes + 2 * slots;
                scan.spine.take(bytes, spine::ROOM);
                scan.spine_under_half += u64::from(bytes * 2 < spine::ROOM);
            }
            PageKind::ValueOwn | PageKind::ValueShared => {
                let page = ValuePage::from_opened(&image).map_err(format(number))?;
                let mut bytes = 0;
                for entry in page.entries() {
                    let entry = entry.map_err(format(number))?;
                    let len = 2 + entry.encoded_len().map_err(fault(number))?;
                    bytes += len;
                    // The entry of a node that the forest does not hold
                    // is of no Merk here.
                    let Some(held) = forest.node_of(entry.identity) else {
                        continue;
                    };
                    let values = scan.merks.entry(forest.merk_of(held)).or_default();
                    let kind = match page.is_own() {
                        true => &mut values.in_own,
                        false => &mut values.in_shared,
                    };
                    kind.count += 1;
                    kind.bytes += len as u64;
                    kind.pages.insert(number);
                }
                match page.is_own() {
                    true => scan.own.take(bytes, value::OWN_ROOM),
                    false => scan.shared.take(bytes, value::SHARED_ROOM),
                }
            }
            _ => {}
        }
    }
    for (merk, values) in &mut scan.merks {
        values.nodes = nodes.get(merk).copied().unwrap_or(0);
        values.own = own.get(merk).copied().unwrap_or(false);
    }
    Ok(scan)
}

/// The ways from the root Merk's root to the records of a forest, in
/// spine pages.
#[derive(Debug, Clone, Default)]
pub struct WaysOf {
    /// How many records lie on a way of each number of pages: every
    /// record, and those whose node hosts nothing, which a get reads.
    pub all: Ways,
    /// See [`Self::all`].
    pub gets: Ways,
    /// The pages of the first three levels: what an open keeps.
    pub top: [HashSet<PageNumber>; 3],
}

impl WaysOf {
    /// The mean of the pages that a get passes, and of those that it
    /// passes behind the pages of the first three levels.
    pub fn get(&self) -> (f64, f64) {
        let records: u64 = self.gets.values().sum();
        let sum = |less: u32| -> u64 {
            (self.gets.iter())
                .map(|(&pages, &records)| u64::from(pages.saturating_sub(less)) * records)
                .sum()
        };
        let mean = |sum: u64| sum as f64 / records.max(1) as f64;
        (mean(sum(0)), mean(sum(3)))
    }

    /// How many pages the first three levels have.
    pub fn top_pages(&self) -> usize {
        self.top.iter().map(HashSet::len).sum()
    }
}

fn place_of(forest: &Forest, node: NodeId) -> Result<NodePlace, RunError> {
    (forest.place(node)).ok_or_else(|| RunError::State("a node that has no record".into()))
}

/// Measures the ways to every record of `forest`, whose every node has
/// its record: down the links of each Merk, and from a host to the roots
/// it hosts.
pub fn ways(forest: &Forest) -> Result<WaysOf, RunError> {
    let mut out = WaysOf::default();
    // A node, the pages on the way to the record that names it, and the
    // page of that record.
    let mut waiting: Vec<(NodeId, u32, Option<PageNumber>)> = Vec::new();
    waiting.extend(forest.root(forest.base()).map(|root| (root, 0, None)));
    while let Some((node, above, from)) = waiting.pop() {
        let page = place_of(forest, node)?.page();
        let pages = above + u32::from(from != Some(page));
        *out.all.entry(pages).or_default() += 1;
        let hosts = forest.hosts(node);
        if hosts == 0 {
            *out.gets.entry(pages).or_default() += 1;
        }
        if let Some(level) = out.top.get_mut(pages as usize - 1) {
            level.insert(page);
        }
        let hosted = (0..hosts)
            .filter_map(|position| forest.hosted(node, position))
            .filter_map(|merk| forest.root(merk));
        let below = forest.children(node).into_iter().flatten().chain(hosted);
        waiting.extend(below.map(|below| (below, pages, Some(page))));
    }
    Ok(out)
}

/// The value of the record at `place`, where it lies in the record or
/// whole in a value page.
pub fn value_at<P: Pages>(pages: &P, place: NodePlace) -> Result<Vec<u8>, RunError> {
    let format = |error: lignin_format::v2::Error| RunError::State(format!("{place}: {error}"));
    let image = pages.page(place.page())?;
    let page = SpinePage::from_opened(&image).map_err(format)?;
    let record = (page.node(place.slot()).map_err(format)?)
        .ok_or_else(|| RunError::State(format!("{place} holds no record")))?;
    let at = match record.value {
        Value::Inline(bytes) => return Ok(bytes.to_vec()),
        Value::Outside { page, .. } => page,
    };
    let image = pages.page(at)?;
    let page = ValuePage::from_opened(&image).map_err(format)?;
    match page.find(record.identity).map_err(format)? {
        Some((_, entry)) => match entry.value {
            value::EntryValue::Whole(bytes) => Ok(bytes.to_vec()),
            _ => Err(RunError::State(format!(
                "{place}: a value longer than a page"
            ))),
        },
        None => Err(RunError::State(format!("{place}: no entry of its value"))),
    }
}

/// Reads the value of the record at a place: for a driver that writes
/// the element of a host again ([`Driver::apply`](super::drive::Driver)).
#[derive(Debug, Clone, Copy)]
pub struct ValueAt(pub NodePlace);

impl OverPages for ValueAt {
    type Out = Option<Vec<u8>>;

    fn over<P: Pages>(self, pages: &P) -> Option<Vec<u8>> {
        value_at(pages, self.0).ok()
    }
}

/// The spine pages on the way to `node`, its own with them.
fn way_to(forest: &Forest, node: NodeId, into: &mut HashSet<PageNumber>) -> Result<(), RunError> {
    let mut at = Some(node);
    while let Some(node) = at {
        into.insert(place_of(forest, node)?.page());
        at = (forest.above(node)).or_else(|| forest.host_of(forest.merk_of(node)));
    }
    Ok(())
}

/// The node behind `node` in the order of the keys of its Merk.
fn next_in(forest: &Forest, node: NodeId) -> Option<NodeId> {
    if let Some(mut below) = forest.children(node)[1] {
        while let Some(left) = forest.children(below)[0] {
            below = left;
        }
        return Some(below);
    }
    let mut at = node;
    loop {
        let above = forest.above(at)?;
        if forest.children(above)[0] == Some(at) {
            return Some(above);
        }
        at = above;
    }
}

/// The pages that one read passes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reads {
    /// The records that were read, each once.
    pub records: u64,
    /// The spine pages on the ways to them, each counted once; those of
    /// them that are not of the first three levels; and the pages of
    /// their values, each counted once: value pages, and the long pages
    /// and index pages of values longer than a page.
    pub spine: u64,
    /// See [`Self::spine`].
    pub spine_below_top: u64,
    /// See [`Self::spine`].
    pub value: u64,
}

impl Reads {
    /// The bytes of the pages, and of those that an open of three levels
    /// does not hold.
    pub fn bytes(&self) -> (u64, u64) {
        let of = |spine: u64| (spine + self.value) * PAGE_SIZE as u64;
        (of(self.spine), of(self.spine_below_top))
    }
}

/// The pages behind the entry of a value that no entry holds whole: its
/// long pages and the index pages that name them, as the entry in the
/// value page `at` states them. None for a value that its entry holds.
fn long_pages<P: Pages>(
    pages: &P,
    at: PageNumber,
    identity: lignin_format::v2::Identity,
) -> Result<u64, RunError> {
    let format = |error: lignin_format::v2::Error| RunError::State(format!("{at}: {error}"));
    let image = pages.page(at)?;
    let page = ValuePage::from_opened(&image).map_err(format)?;
    let (_, entry) = (page.find(identity).map_err(format)?)
        .ok_or_else(|| RunError::State(format!("{at} has no entry of {identity:?}")))?;
    match entry.value {
        value::EntryValue::Whole(_) => Ok(0),
        value::EntryValue::Long {
            len, level, tail, ..
        } => {
            let shape = LongShape::of(len, tail.len(), level)
                .ok_or_else(|| RunError::State(format!("{at}: a long value of no shape")))?;
            Ok(u64::from(shape.pages) + u64::from(shape.index_pages) + u64::from(shape.top_pages))
        }
    }
}

/// What one read of `nodes` passes: the spine pages by the forest, and
/// the value pages by the records in `pages`.
pub fn read_of<P: Pages>(
    pages: &P,
    forest: &Forest,
    top: &WaysOf,
    nodes: &[NodeId],
) -> Result<Reads, RunError> {
    let format = |error: lignin_format::v2::Error| RunError::State(format!("a record: {error}"));
    let mut spine = HashSet::new();
    let mut values = HashSet::new();
    let mut long = 0u64;
    // A node that is asked for twice is read once.
    let mut read = HashSet::new();
    for &node in nodes {
        if !read.insert(node) {
            continue;
        }
        way_to(forest, node, &mut spine)?;
        let place = place_of(forest, node)?;
        let image = pages.page(place.page())?;
        let page = SpinePage::from_opened(&image).map_err(format)?;
        let record = (page.node(place.slot()).map_err(format)?)
            .ok_or_else(|| RunError::State("a place that holds no record".into()))?;
        if let Value::Outside { page, .. } = record.value {
            values.insert(page);
            long += long_pages(pages, page, record.identity)?;
        }
    }
    let below = (spine.iter())
        .filter(|page| !top.top.iter().any(|level| level.contains(page)))
        .count();
    Ok(Reads {
        records: read.len() as u64,
        spine: spine.len() as u64,
        spine_below_top: below as u64,
        value: values.len() as u64 + long,
    })
}

/// The nodes of a forest whose node hosts nothing, in the order a walk
/// from the root meets them: what a get may ask for.
pub fn gets(forest: &Forest) -> Vec<NodeId> {
    let mut found = Vec::new();
    let mut waiting: Vec<NodeId> = forest.root(forest.base()).into_iter().collect();
    while let Some(node) = waiting.pop() {
        let hosts = forest.hosts(node);
        if hosts == 0 {
            found.push(node);
        }
        let hosted = (0..hosts)
            .filter_map(|position| forest.hosted(node, position))
            .filter_map(|merk| forest.root(merk));
        waiting.extend(forest.children(node).into_iter().flatten().chain(hosted));
    }
    found
}

/// `count` of `nodes`, or all of them when they are fewer, drawn by
/// `seed`: each place of `nodes` at most once.
pub fn sample(nodes: &[NodeId], count: usize, seed: u64) -> Vec<NodeId> {
    let mut rng = Rng::derive(seed, DOMAIN_RUN, 1);
    let mut left = nodes.to_vec();
    let mut sample = Vec::new();
    while sample.len() < count && !left.is_empty() {
        let at = rng.below(left.len() as u64) as usize;
        sample.push(left.swap_remove(at));
    }
    sample
}

/// The `count` nodes of `merk` from `first` on, in the order of their
/// keys: what a range reads.
pub fn range(forest: &Forest, first: NodeId, count: usize) -> Vec<NodeId> {
    std::iter::successors(Some(first), |&node| next_in(forest, node))
        .take(count)
        .collect()
}

/// A node as a state has it, to be put into a forest that grows.
#[derive(Debug, Clone)]
struct Grown {
    key: Vec<u8>,
    value: Vec<u8>,
    kind: ValueKind,
    keeps_value_hash: bool,
    feature: Vec<u8>,
    /// The aggregate that the link to it states in the state.
    aggregate: Vec<u8>,
    /// The node that hosts its Merk, and the Merk's position there.
    host: Option<(u32, usize)>,
    /// The types of the trees of the Merks it hosts.
    hosts: Vec<u8>,
    /// How many hosts lie between it and the root Merk.
    depth: u32,
}

/// The nodes of a state, read from the pages of a store that holds it:
/// what a run puts node by node into a forest with no node, so that the
/// pages are made as groups make them.
#[derive(Debug, Clone, Default)]
pub struct Source {
    nodes: Vec<Grown>,
}

impl Source {
    /// Reads the nodes that the pages hold from the root Merk's root at
    /// `root` on. `own` is what the root Merk's row says of its values.
    pub fn read<P: Pages>(pages: &P, root: NodePlace, own: bool) -> Result<Self, RunError> {
        let mut nodes: Vec<Grown> = Vec::new();
        let mut hosts: Vec<Option<(lignin_format::v2::Identity, usize)>> = Vec::new();
        let mut by_identity = HashMap::new();
        let mut places: Vec<NodePlace> = Vec::new();
        // The aggregate that a link states, by the place it names.
        let mut aggregates: HashMap<NodePlace, Vec<u8>> = HashMap::new();
        Walk::new(pages).merk(root, own, &mut |seen: &Seen<'_>| {
            let node = &seen.node;
            // A root has no link that names it. In a forest that grows
            // it is a node like those under it, so it takes the longer
            // of the aggregates that its own links state.
            let mut like = SHORT_FEATURE;
            for link in node.left.iter().chain(&node.right) {
                aggregates.insert(link.child, link.aggregate.to_vec());
                if link.aggregate.len() > like.len() {
                    like = link.aggregate;
                }
            }
            by_identity.insert(node.identity, nodes.len() as u32);
            hosts.push(seen.host);
            places.push(seen.place);
            nodes.push(Grown {
                key: node.key.to_vec(),
                value: seen.value.to_vec(),
                kind: match node.value {
                    Value::Outside { kind, .. } => kind,
                    Value::Inline(bytes) => ValueKind([
                        bytes.first().copied().unwrap_or(0),
                        bytes.get(1).copied().unwrap_or(0),
                    ]),
                },
                keeps_value_hash: node.value_hash.is_some(),
                feature: node.feature.to_vec(),
                aggregate: like.to_vec(),
                host: None,
                hosts: match node.hosting {
                    Hosting::Merks(merks) => merks.iter().map(|merk| merk.tree_type).collect(),
                    _ => Vec::new(),
                },
                depth: 0,
            });
        })?;
        for index in 0..nodes.len() {
            if let Some(aggregate) = aggregates.remove(&places[index]) {
                nodes[index].aggregate = aggregate;
            }
            nodes[index].host = match hosts[index] {
                None => None,
                Some((host, position)) => {
                    let host = by_identity.get(&host).copied().ok_or_else(|| {
                        RunError::State("a Merk whose host the walk did not show".into())
                    })?;
                    Some((host, position))
                }
            };
        }
        let mut source = Self { nodes };
        source.depths();
        Ok(source)
    }

    fn depths(&mut self) {
        // A host is shown before the nodes it hosts.
        for index in 0..self.nodes.len() {
            if let Some((host, _)) = self.nodes[index].host {
                self.nodes[index].depth = self.nodes[host as usize].depth + 1;
            }
        }
    }

    /// How many nodes there are.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Whether there is no node.
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// The nodes in the order of their keys: those of a Merk one behind
    /// the other, and behind each host the nodes of the Merks it hosts.
    pub fn in_key_order(&self) -> Vec<u32> {
        let mut merks: HashMap<Option<(u32, usize)>, Vec<u32>> = HashMap::new();
        for (index, node) in self.nodes.iter().enumerate() {
            merks.entry(node.host).or_default().push(index as u32);
        }
        for merk in merks.values_mut() {
            merk.sort_unstable_by(|&one, &other| {
                self.nodes[one as usize]
                    .key
                    .cmp(&self.nodes[other as usize].key)
            });
            merk.reverse();
        }
        let mut order = Vec::with_capacity(self.nodes.len());
        // The Merks that are being put, each with the nodes still to
        // come, the last first.
        let mut open: Vec<Vec<u32>> = Vec::from_iter(merks.remove(&None));
        while let Some(merk) = open.last_mut() {
            let Some(node) = merk.pop() else {
                open.pop();
                continue;
            };
            order.push(node);
            let hosted = self.nodes[node as usize].hosts.len();
            for position in (0..hosted).rev() {
                open.extend(merks.remove(&Some((node, position))));
            }
        }
        order
    }

    /// The nodes in an order drawn by `seed`: no node before the node
    /// that hosts its Merk.
    pub fn in_random_order(&self, seed: u64) -> Vec<u32> {
        let mut rng = Rng::derive(seed, DOMAIN_RUN, 9);
        let mut time = vec![0u64; self.nodes.len()];
        let mut order = self.in_key_order();
        for &node in &order {
            let own = rng.below(u64::MAX >> 1);
            time[node as usize] = match self.nodes[node as usize].host {
                None => own,
                Some((host, _)) => own.max(time[host as usize]),
            };
        }
        order.sort_by_key(|&node| (time[node as usize], self.nodes[node as usize].depth));
        order
    }

    /// Puts the node `index` into `forest`, with the Merks it hosts, each
    /// with no node. `put` holds the node of each node that was put, by
    /// its index here: the node that hosts its Merk is among them.
    pub fn put(
        &self,
        forest: &mut Forest,
        put: &mut HashMap<u32, NodeId>,
        index: u32,
    ) -> Result<(), RunError> {
        let node = &self.nodes[index as usize];
        let merk = match node.host {
            None => forest.base(),
            Some((host, position)) => (put.get(&host))
                .and_then(|&host| forest.hosted(host, position))
                .ok_or_else(|| RunError::State("a node is put before its host".into()))?,
        };
        let shape = Shape {
            feature: &node.feature,
            aggregate: &node.aggregate,
        };
        let held = forest.put_shaped(
            merk,
            &node.key,
            &node.value,
            node.kind,
            node.keeps_value_hash,
            shape,
        );
        for &tree_type in &node.hosts {
            forest.host(held, tree_type);
        }
        put.insert(index, held);
        Ok(())
    }
}
