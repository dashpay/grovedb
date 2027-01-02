//! A session of the writer: what its transactions share.

use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    ops::Bound,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak,
    },
};

use lignin_format::v2::{
    file::{FileHeader, FileKind},
    log::{scan, write_file_start, LogStart},
    rows::{Column as RowColumn, Row},
};
use lignin_format::CommitVersion;
use lignin_tree::{
    layer::{
        Below, Counter, Entry, Generation, Given, Group, Handle, Hosts, Identity, Key, Layers,
        Link, MerkStated, Ordered, Part, Root, Source, Stated, Value,
    },
    maker::group::Group as _,
};

use super::{
    base::Base,
    error::WriterError,
    fault::{planted, Fault},
    fold::{self, fold, Folded, Named, Stood, Unfolded},
    group::GroupNamed,
    namespaces::Namespaces,
    over::{Epoch, TreeTypes},
    read::Pages,
    set::{holds, Wrote},
    stands::{Name, PagesEntry, PagesHosted, Standing, Subtrees},
    txn::{State, Txn},
};
use crate::txn::{Column, HostName, Subtree, Unit};

/// The flat records that a commit wrote, each put or removed.
pub(super) type FlatPart = BTreeMap<(Unit, Box<[u8]>), Option<Arc<[u8]>>>;

/// The key that the flat record under `key` has among the flat records
/// of a view, in `column` of the Merk whose flat records are kept under
/// `merk`: the column, that generation, and the record's key. The
/// records of one column of a Merk lie together, in the order of their
/// keys, and a Merk that is made again under a prefix has none of the
/// Merk before it.
pub(super) fn flat_key(column: Column, merk: Generation, key: &[u8]) -> Vec<u8> {
    let column = match column {
        Column::Data => 0,
        Column::Aux => 1,
        Column::Roots => 2,
        Column::Meta => 3,
    };
    let mut whole = Vec::with_capacity(9 + key.len());
    whole.push(column);
    whole.extend_from_slice(&merk.get().to_be_bytes());
    whole.extend_from_slice(key);
    whole
}

/// The pages under the layer of a view, where the view holds them: the
/// pages of one epoch, which the view is read over to its end.
#[derive(Clone, Default)]
pub struct Under(pub(super) Option<Arc<dyn Epoch>>);

impl Under {
    /// The pages, where the view holds them.
    pub fn pages(&self) -> Option<&Arc<dyn Epoch>> {
        self.0.as_ref()
    }
}

impl std::fmt::Debug for Under {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self.0 {
            Some(_) => "the pages of the view",
            None => "no pages of the view's own",
        })
    }
}

/// One committed version of a session: what every operation that reads it
/// is answered from, with the pages under the layer.
///
/// A view shares with the view before it everything that the commit
/// between them did not write, so a commit costs by what it wrote,
/// however long the session has run. Nothing takes an entry out of this
/// layer: it holds every node and flat record that the session's commits
/// wrote, each once.
#[derive(Debug, Clone)]
pub struct View {
    pub(super) version: u64,
    pub(super) nodes: Layers,
    /// The flat records the commits wrote, each put or removed, by
    /// [`flat_key`].
    pub(super) flat: Ordered<Option<Arc<[u8]>>>,
    /// What the commits entered, took out and left under the prefixes.
    pub(super) subtrees: Subtrees,
    /// The pages under the layer, where they name a Merk by a
    /// generation of their own: the session asks them for the name of
    /// the Merk under a prefix ([`Session::generation`]).
    pub(super) under: Under,
    /// Which epoch of the pages the view is read over: how many
    /// hand-overs made them.
    pub(super) epoch: u64,
    /// The counter of identities that the pages under the layer cover:
    /// every node of theirs has an identity that is not above it.
    pub(super) covered: Counter,
}

impl Default for View {
    fn default() -> Self {
        Self {
            version: 0,
            nodes: Layers::default(),
            flat: Ordered::default(),
            subtrees: Subtrees::default(),
            under: Under::default(),
            epoch: 0,
            covered: Counter::NONE,
        }
    }
}

impl View {
    /// Which epoch of the pages the view is read over.
    pub const fn epoch(&self) -> u64 {
        self.epoch
    }

    /// How many commits of the session the view holds.
    pub const fn version(&self) -> u64 {
        self.version
    }

    /// The groups of nodes the view is read through.
    pub const fn nodes(&self) -> &Layers {
        &self.nodes
    }

    /// The pages under the layer of the view, where the view holds
    /// them.
    pub const fn under(&self) -> &Under {
        &self.under
    }

    /// What the view holds of the flat record under `key` in `column`
    /// of the Merk whose flat records are kept under `merk`:
    /// `Some(None)` where a commit removed it.
    pub fn flat(&self, column: Column, merk: Generation, key: &[u8]) -> Option<Option<&Arc<[u8]>>> {
        let held = self.flat.get(&flat_key(column, merk, key));
        held.map(Option::as_ref)
    }
}

/// What a session counted, for whoever measures it.
#[derive(Debug, Default)]
pub struct Counts {
    /// Reads of a node that an entry of the layer answered.
    pub hits: AtomicU64,
    /// Reads of a node that the pages under the layer answered.
    pub misses: AtomicU64,
    /// Reads of a node by its key that the layer or the pages answered
    /// by a search.
    pub by_key: AtomicU64,
    /// Of those, the reads that came with a place which did not hold.
    pub by_key_lost: AtomicU64,
    /// Of those, the reads with no place of the root of a Merk as the
    /// pages have it, of which the transaction held no entry.
    pub by_key_root: AtomicU64,
    /// Of those, the other reads that came with no place.
    pub by_key_unplaced: AtomicU64,
    /// Reads with no place of the root of a Merk that an entry of the
    /// layer answered by the root's identity.
    pub roots: AtomicU64,
    /// Reads with no place of the root of a Merk that the record of its
    /// host named, where the pages' entry of the Merk did not: no key
    /// was looked for.
    pub roots_by_host: AtomicU64,
    /// Reads of the pages that the application of a write made.
    pub base_reads_at_writes: AtomicU64,
    /// Nodes written with their hashes alone changed.
    pub hashes: AtomicU64,
    /// Nodes written as records.
    pub records: AtomicU64,
    /// Nodes made.
    pub made: AtomicU64,
    /// Nodes removed.
    pub removed: AtomicU64,
    /// Values stated that the transaction held with other bytes or not at
    /// all.
    pub stated: AtomicU64,
    /// Values stated that the transaction held byte for byte.
    pub same: AtomicU64,
    /// Values stated over a node of the committed state that hosts a
    /// Merk, or that holds the element of a tree whose data is a Merk,
    /// where a commit outside the transaction wrote the key since the
    /// handles of the batch read: each is taken to be met
    /// (`transactions.md` CF9).
    pub stated_over_hosts: AtomicU64,
    /// Batches applied.
    pub applications: AtomicU64,
    /// Batches with a change set applied by key. In everything: the
    /// stamp their handles saw was not the transaction's any more, or
    /// none was told. In one Merk or more: the subtrees of the batch
    /// took the Merk out, made it again or brought it.
    pub by_key_applications: AtomicU64,
    /// Nodes that their handles made and that took their identities
    /// with nothing looked up, while another Merk than theirs may hold
    /// a record that its tree does not reach.
    pub made_beside_unreached: AtomicU64,
    /// Subtrees that a batch entered.
    pub entered: AtomicU64,
    /// Subtrees that a batch took out: by a drop or a clear.
    pub taken_out: AtomicU64,
    /// Enters if absent that found a committed subtree as they state
    /// it, each kept by its transaction.
    pub found: AtomicU64,
    /// Commits that were stated as a group of the log.
    pub groups: AtomicU64,
    /// Of those, the commits with a move or a clear, whose group leaves
    /// out the rows of it.
    pub groups_without_rows: AtomicU64,
    /// Of those, the commits that stated the root of a Merk under an
    /// element whose node names no Merk in the layer: a host that the
    /// pages alone hold, or one whose record keeps the hosts of its
    /// cell. The group cannot state the root there.
    pub groups_without_hosts: AtomicU64,
    /// The bytes of those groups.
    pub group_bytes: AtomicU64,
    /// Commits that a session whose commits go to a log refused, by
    /// the reason ([`Unlogged::ALL`](super::Unlogged::ALL)): none of
    /// them is a group, and none was appended.
    pub unlogged: [AtomicU64; super::Unlogged::ALL.len()],
    /// Asks of a prefix that were refused because the subtree was
    /// asked for by its prefix alone before, and answered as not
    /// entered, and the element that a caller told since names a Merk
    /// there ([`WriterError::PrefixAlone`]).
    pub prefix_alone: AtomicU64,
    /// Asks of the pages' directory for what they hold of a prefix, by
    /// who asked ([`Asker`]): every first ask of a session that was
    /// given no namespaces, and with them the asks of a prefix that
    /// came alone.
    pub directory_asks: [AtomicU64; Asker::ALL.len()],
    /// First asks of a prefix that the namespaces answered.
    pub among_namespaces: AtomicU64,
    /// First asks of a prefix that the record of its host answered.
    pub through_hosts: AtomicU64,
    /// First asks of a prefix whose host was told and did not say what
    /// hangs at the position: the directory was asked, and the ask is
    /// counted in [`Self::directory_asks`] too.
    pub unsaid_hosts: AtomicU64,
    /// Of the first asks that the record of a host answered
    /// ([`Self::through_hosts`]), those it answered with no subtree:
    /// the pages hold no Merk that the host could be in, no node under
    /// its key, or a cell that names no root at the position.
    pub hosts_none: AtomicU64,
    /// Of those, the asks for which the pages hold no Merk that the
    /// host could be in: no cell was read.
    pub hosts_absent: AtomicU64,
    /// Reads and cursors of the flat records of a data column that
    /// asked whether the subtree may hold a node
    /// ([`Txn::holds_nodes`](super::Txn::holds_nodes)): a read that
    /// found no flat record under its key, and a cursor at its first
    /// move.
    pub nodes_asked: AtomicU64,
    /// Of those, the asks whose answer was worked out. The others were
    /// answered as the last one was: the transaction stood as it was.
    pub nodes_worked_out: AtomicU64,
    /// The hosts that a commit brought into its group: the commit moved
    /// the root of a Merk and held no entry of the node that hosts it,
    /// and the log has the root of a hosted Merk in the record of its
    /// host.
    pub hosts_brought: AtomicU64,
    /// Cells that a commit asked what they host: to state it in the
    /// whole record of their node, whose entry keeps what its cell
    /// hosts while a record of the log says it whole; and to find the
    /// Merks that a node which the commit removes, or writes with what
    /// it hosts, names no more, where the layer holds no record of the
    /// node that says it.
    pub cells_asked: AtomicU64,
    /// Nodes that a commit asked what they host as they are committed:
    /// each node that its transaction removed, or wrote with what the
    /// node hosts and with fewer Merks than the layer's record of it
    /// names, in a Merk that is committed.
    pub hosts_asked: AtomicU64,
    /// Standings of the view that a commit looked at for the Merks
    /// that such a node hosted.
    pub standings_asked: AtomicU64,
    /// Hosts that a commit brought into its group for a tie: the node
    /// that hosts a Merk of which the commit states a node, where the
    /// transaction wrote nothing of that node.
    pub ties: AtomicU64,
    /// Of those, the hosts that the pages alone held, which the commit
    /// read by their key.
    pub ties_read: AtomicU64,
    /// Commits to a log that brought the way to a node: their group
    /// stated a node that no record of the log led to, and states the
    /// records from the root of its Merk down to it.
    pub ways: AtomicU64,
    /// The nodes that those commits brought on a way.
    pub ways_brought: AtomicU64,
    /// Commits to a log that were refused because they removed a node
    /// which a record of the tree names still.
    pub removed_and_named: AtomicU64,
    /// Commits to a log that were refused because they stated a node
    /// as the host of a Merk which another node hosts.
    pub second_hosts: AtomicU64,
}

/// Who asks what the pages hold of a prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asker {
    /// A read of a node or of a flat record.
    Read,
    /// The question what is entered under a prefix.
    Entry,
    /// A cursor.
    Cursor,
    /// What a batch states of a subtree as a whole.
    Statement,
    /// A change set or a record of a batch.
    Write,
    /// A claim of a scope.
    Claim,
    /// A move, for what is entered below the Merk it moves.
    Move,
}

impl Asker {
    /// Every one, in the order of [`Counts::directory_asks`].
    pub const ALL: [Self; 7] = [
        Self::Read,
        Self::Entry,
        Self::Cursor,
        Self::Statement,
        Self::Write,
        Self::Claim,
        Self::Move,
    ];
}

/// What a first ask of a prefix reads of the pages, and for whom.
pub(super) trait Asks<E> {
    fn who(&self) -> Asker;

    /// Which epoch of the pages answers.
    fn epoch(&self) -> u64;

    /// What the pages' directory holds of the subtree under `subtree`.
    fn entry(&self, subtree: Subtree) -> Result<Option<PagesEntry>, E>;

    /// What the record of `host` says of the subtree under `subtree`.
    fn hosted(
        &self,
        subtree: Subtree,
        host: &HostName,
        at: Option<Handle>,
    ) -> Result<PagesHosted, E>;

    /// Whether the cell of the node under the key of `host` names the
    /// root of a Merk at the position of `host` or at a later one.
    fn hosts_any(&self, host: &HostName, at: Option<Handle>) -> Result<bool, E>;

    /// What the record of `host` says of the subtree under `subtree`,
    /// which its element has beside the subtree `own` of its own path,
    /// with the place that the element gives it: `None` from pages
    /// that read no element.
    fn hosted_beside(
        &self,
        subtree: Subtree,
        host: &HostName,
        at: Option<Handle>,
        own: Subtree,
    ) -> Result<Option<(Option<u8>, PagesHosted)>, E>;
}

/// What a hand-over names, kept for the look that holds it to what a
/// reader had before it ([`Session::changed_no_stored_record`]): the
/// prefixes that its commits touched, those of the Merks that it names
/// a node of, those of the rows that it states, and the Merks that it
/// drops, each with the prefix of its drop record.
#[derive(Debug, Default)]
#[cfg_attr(not(debug_assertions), allow(dead_code))]
struct HandedOver {
    prefixes: BTreeSet<Subtree>,
    dropped: Vec<(Generation, Subtree)>,
    /// The nodes that the group states of Merks which stand behind its
    /// commits, as the fold of the commits says: each has its record in
    /// the pages that are made of the group.
    standing: Vec<Identity>,
}

impl HandedOver {
    /// Takes what the group of `stated` names over `view`, whose
    /// commits touched `touched`.
    fn take(&mut self, view: &View, stated: &Stated, touched: &BTreeSet<Subtree>) {
        self.prefixes.extend(touched.iter().copied());
        let of: BTreeSet<Generation> = stated.named().map(|(_, of)| of).collect();
        for (prefix, stands) in view.subtrees.stands.range(Bound::Unbounded, false) {
            if let (Some(merk), Ok(prefix)) = (stands, <[u8; 32]>::try_from(prefix))
                && of.contains(&merk.generation)
            {
                self.prefixes.insert(Subtree::new(prefix));
            }
        }
        for key in stated.rows() {
            if let Ok(Row::Record { prefix, .. }) = Row::of(key) {
                self.prefixes.insert(Subtree::new(*prefix));
            }
        }
        for (generation, prefix) in stated.dropped() {
            if let Some(prefix) = prefix {
                self.prefixes.insert(Subtree::new(prefix));
                self.dropped.push((generation, Subtree::new(prefix)));
            }
        }
    }
}

/// The records under one prefix as a reader has them
/// ([`Session::shown`]): each by its column, as its place among the
/// columns, and its key.
#[cfg(debug_assertions)]
type Records = BTreeMap<(u8, Vec<u8>), Vec<u8>>;

/// The records under each prefix ([`Records`]), with the counts of the
/// session as they stood before they were read.
#[cfg(debug_assertions)]
type Shown = (Vec<u64>, BTreeMap<Subtree, Records>);

/// The pages of one epoch as a read goes to them, for the reader that
/// holds a hand-over to what stood before it, and for a test that
/// reads through a transaction.
#[cfg(any(test, debug_assertions))]
pub(super) struct Through<'a>(pub(super) &'a dyn Epoch);

#[cfg(any(test, debug_assertions))]
impl Pages for Through<'_> {
    type Node = super::lower::Node;
    type Error = WriterError;

    fn epoch(&self) -> u64 {
        Pages::epoch(self.0)
    }

    fn node(
        &self,
        subtree: Subtree,
        key: &[u8],
        hint: Option<Handle>,
        with_value: bool,
    ) -> Result<Option<Self::Node>, WriterError> {
        Pages::node(self.0, subtree, key, hint, with_value)
    }

    fn root_at(&self, subtree: Subtree, key: &[u8]) -> Result<Option<Handle>, WriterError> {
        Pages::root_at(self.0, subtree, key)
    }

    fn entry(&self, subtree: Subtree) -> Result<Option<PagesEntry>, WriterError> {
        Pages::entry(self.0, subtree)
    }

    fn hosted(
        &self,
        subtree: Subtree,
        host: &HostName,
        at: Option<Handle>,
    ) -> Result<PagesHosted, WriterError> {
        Pages::hosted(self.0, subtree, host, at)
    }

    fn hosts_any(&self, host: &HostName, at: Option<Handle>) -> Result<bool, WriterError> {
        Pages::hosts_any(self.0, host, at)
    }

    fn hosted_beside(
        &self,
        subtree: Subtree,
        host: &HostName,
        at: Option<Handle>,
        own: Subtree,
    ) -> Result<Option<(Option<u8>, PagesHosted)>, WriterError> {
        Pages::hosted_beside(self.0, subtree, host, at, own)
    }

    fn beside(
        &self,
        subtree: Subtree,
        from: Bound<&[u8]>,
        back: bool,
    ) -> Result<Option<Vec<u8>>, WriterError> {
        Pages::beside(self.0, subtree, from, back)
    }

    fn flat_beside(
        &self,
        unit: Unit,
        from: Bound<&[u8]>,
        back: bool,
    ) -> Result<Option<Vec<u8>>, WriterError> {
        Pages::flat_beside(self.0, unit, from, back)
    }

    fn neighbour(
        &self,
        column: Column,
        from: Subtree,
        back: bool,
    ) -> Result<Option<Subtree>, WriterError> {
        Pages::neighbour(self.0, column, from, back)
    }

    fn handle(&self, node: &Self::Node) -> Option<Handle> {
        Pages::handle(self.0, node)
    }

    fn record(&self, key: &[u8], node: &Self::Node) -> Option<lignin_tree::layer::Record> {
        Pages::record(self.0, key, node)
    }
}

/// The pages as a read goes to them, asked for `1`.
pub(super) struct OfPages<'a, P: ?Sized>(pub(super) &'a P, pub(super) Asker);

impl<P: Pages + ?Sized> Asks<P::Error> for OfPages<'_, P> {
    fn who(&self) -> Asker {
        self.1
    }

    fn epoch(&self) -> u64 {
        self.0.epoch()
    }

    fn entry(&self, subtree: Subtree) -> Result<Option<PagesEntry>, P::Error> {
        self.0.entry(subtree)
    }

    fn hosted(
        &self,
        subtree: Subtree,
        host: &HostName,
        at: Option<Handle>,
    ) -> Result<PagesHosted, P::Error> {
        self.0.hosted(subtree, host, at)
    }

    fn hosts_any(&self, host: &HostName, at: Option<Handle>) -> Result<bool, P::Error> {
        self.0.hosts_any(host, at)
    }

    fn hosted_beside(
        &self,
        subtree: Subtree,
        host: &HostName,
        at: Option<Handle>,
        own: Subtree,
    ) -> Result<Option<(Option<u8>, PagesHosted)>, P::Error> {
        self.0.hosted_beside(subtree, host, at, own)
    }
}

/// The pages as a write reads them, asked for `1`.
pub(super) struct OfBase<'a>(pub(super) &'a dyn Base, pub(super) Asker);

impl Asks<WriterError> for OfBase<'_> {
    fn who(&self) -> Asker {
        self.1
    }

    fn epoch(&self) -> u64 {
        self.0.epoch()
    }

    fn entry(&self, subtree: Subtree) -> Result<Option<PagesEntry>, WriterError> {
        self.0.entry(subtree).map_err(WriterError::Base)
    }

    fn hosted(
        &self,
        subtree: Subtree,
        host: &HostName,
        at: Option<Handle>,
    ) -> Result<PagesHosted, WriterError> {
        (self.0.hosted(subtree, host, at)).map_err(WriterError::Base)
    }

    fn hosts_any(&self, host: &HostName, at: Option<Handle>) -> Result<bool, WriterError> {
        (self.0.hosts_any(host, at)).map_err(WriterError::Base)
    }

    fn hosted_beside(
        &self,
        subtree: Subtree,
        host: &HostName,
        at: Option<Handle>,
        own: Subtree,
    ) -> Result<Option<(Option<u8>, PagesHosted)>, WriterError> {
        (self.0.hosted_beside(subtree, host, at, own)).map_err(WriterError::Base)
    }
}

impl Counts {
    pub(super) fn add(counter: &AtomicU64) {
        counter.fetch_add(1, Ordering::Relaxed);
    }
}

pub(super) struct Published {
    pub(super) view: Arc<View>,
    /// What the newest commits wrote, each with its version.
    pub(super) commits: VecDeque<(u64, Arc<Wrote>)>,
}

/// The groups of the commits since the last hand-over, as the log holds
/// them, one after the other, with the version of the first.
#[derive(Debug, Default)]
pub(super) struct Outstanding {
    first: u64,
    bytes: Vec<u8>,
}

impl Outstanding {
    /// Takes the group of the commit `version`.
    pub(super) fn take(&mut self, version: u64, group: &[u8]) {
        if self.bytes.is_empty() {
            self.first = version;
        }
        self.bytes.extend_from_slice(group);
    }
}

/// The Merks that the pages of a session mark as ones that may hold a
/// record which no node links, as far as the session has read them:
/// each by its generation, from the first time that the session read
/// the entry of the Merk in the pages. No view has such a mark behind
/// an open.
///
/// A generation names one Merk, and a mark only goes on: no commit
/// takes the mark of a Merk away while the Merk stands. Every
/// statement of the Merk says the mark again, and what a clear leaves
/// is a Merk of another generation. So what the pages of one epoch
/// said of a generation holds of it over the pages of every later one,
/// and the Merks are kept by their generations alone.
///
/// Only marked Merks are kept. A Merk that is not here is one that the
/// session made, whose marks its views hold, or one whose entry it
/// read and found unmarked: a record names a Merk under a prefix, and
/// the session has the prefix of a Merk of the pages from the entry of
/// the Merk alone. A commit that would name a Merk whose prefix the
/// session does not hold is refused by name.
///
/// A Merk leaves when its drop is in the pages that every view is read
/// over: no view names it then.
#[derive(Debug, Default)]
struct MarkedByPages {
    merks: BTreeSet<Generation>,
    /// Those of them that a commit dropped, each with the epoch of the
    /// pages that a hand-over made of its drop, once one did.
    dropped: Vec<(Generation, Option<u64>)>,
}

/// What a session knows of a prefix.
struct Known {
    /// The generation of the Merk that the pages have there: the one
    /// that the pages say where they name a Merk by a generation, once
    /// they were asked, and one that the session gave otherwise.
    generation: Generation,
    /// Whether the generation was given out before the pages were
    /// asked, over pages that name a Merk by a generation of their own
    /// ([`Session::generation`]).
    given_unasked: bool,
    /// What the pages hold of the subtree, once that was asked, by the
    /// epoch of the pages that answered, the earliest first. An answer
    /// is of its epoch alone: the session works out what the pages hold
    /// under a prefix from what they hold under the prefix of its host,
    /// and the two have to be of the same pages. An answer is kept
    /// while a view is read over the pages of its epoch
    /// ([`Session::epochs`]): a reader asks the pages under a prefix
    /// and then takes the answer from here, however many hand-overs
    /// came since its view. The answers of the epochs that no view
    /// reads any more go when the prefix is next asked, so a prefix
    /// that is not asked again keeps those it had: the list grows with
    /// the prefixes that the session has asked for, and is counted
    /// ([`Session::holds`]).
    pages: Vec<(u64, Option<Arc<Standing>>)>,
    /// The element that hosts the subtree, where a caller that opens
    /// the subtree by its path told it before the pages were asked,
    /// with the place of that element's cell where the caller had it.
    host: Option<ToldHost>,
    /// Whether an answer that the pages hold nothing under the prefix
    /// is kept from an ask that came with the prefix alone: the
    /// session finds a Merk of its pages through the element that
    /// hosts it, no caller had told one, and the pages' directory was
    /// asked, which names no Merk that an element hosts.
    alone: bool,
    /// The element that a caller told as the host of the subtree
    /// behind such an answer, the first that was told. It is not taken
    /// for the answer: every later ask of the prefix holds the answer
    /// of its pages to it ([`Session::held_to_a_host_told_late`]).
    late: Option<ToldHost>,
}

/// A subtree whose first ask is under way, with those whose asks it is
/// made inside: the ask of a prefix asks the prefix of the Merk that
/// its host is in.
struct Asked<'a> {
    subtree: Subtree,
    outside: Option<&'a Asked<'a>>,
}

impl Asked<'_> {
    /// Whether the ask of `subtree` is under way.
    fn holds(&self, subtree: Subtree) -> bool {
        let mut at = Some(self);
        while let Some(asked) = at {
            if asked.subtree == subtree {
                return true;
            }
            at = asked.outside;
        }
        false
    }
}

/// An ask came back to a prefix whose ask is under way.
struct Circle;

/// The element that a caller told as the host of a subtree.
#[derive(Debug, Clone)]
pub(super) struct ToldHost {
    pub(super) host: HostName,
    /// The place of the element's cell in the pages, where the caller
    /// had it.
    pub(super) at: Option<Handle>,
    /// Whether the position of the subtree among those the element
    /// hosts is said. Where it is not, the position of `host` is the
    /// first that the subtree can have, and the cell of the element
    /// answers only where it names no root from there on.
    pub(super) placed: bool,
    /// The subtree of the element's own path, where the caller said it
    /// of a subtree whose position is not said: pages that read the
    /// element find the position from it at each ask, as the pages of
    /// that ask hold the element.
    pub(super) own: Option<Subtree>,
}

/// The subtrees that a session has given a generation, in the order of
/// their prefixes. A subtree is listed where it is first seen, which is
/// all that a read or a write pays, and is put in its place where the
/// order is asked for: by a step of a cursor from no key.
#[derive(Default)]
struct Seen {
    fresh: Vec<Subtree>,
    order: BTreeSet<Subtree>,
}

/// What the transactions of one writer share: the identities given out,
/// the newest view, and the lock that one commit holds at a time.
pub struct Session {
    pub(super) source: Source,
    /// Where the group of each commit is appended before anything of
    /// the commit is kept or published, for a session whose commits go
    /// to a log ([`Self::logging_to`]).
    pub(super) log: Option<LogSink>,
    /// The subtrees of the pages that no host's record answers for,
    /// where the session was given them: what the pages hold of a
    /// prefix is then found through its host, and not in their
    /// directory.
    namespaces: Option<Namespaces>,
    known: Mutex<HashMap<Subtree, Known>>,
    seen: Mutex<Seen>,
    published: Mutex<Published>,
    /// The version of the newest view.
    pub(super) latest: AtomicU64,
    /// The epoch of the pages under the newest view.
    pub(super) epoch: AtomicU64,
    /// How many transactions were refused at their commit because they
    /// held nodes over more hand-overs than they had the pages of.
    pub(super) refused_over_hand_overs: AtomicU64,
    /// How many hand-overs were refused because the node that hosts a
    /// Merk was stated by no commit of the group and its record in the
    /// pages did not name the Merk as it is, or because the node that
    /// hosted a Merk before a move named it still.
    refused_unstated_hosts: AtomicU64,
    /// How many transactions were refused at their commit for a Merk
    /// that no element hosts and that is not the base Merk: a move
    /// would leave it under another prefix than the pages have it
    /// under, a tree above it is dropped or cleared before the pages
    /// have it so, or a node is written into it behind its hand-over.
    pub(super) refused_with_no_host: AtomicU64,
    /// The records that the commits stated which name a Merk under an
    /// element that is no tree ([`Self::named_under_no_tree`]).
    pub(super) named_under_no_tree: AtomicU64,
    /// The commits that were refused because their group would have
    /// stated one node twice ([`Self::refused_stated_twice`]).
    pub(super) refused_stated_twice: AtomicU64,
    /// The hand-overs that were refused for a link that names no node
    /// ([`Self::refused_links_by_key`]).
    refused_links_by_key: AtomicU64,
    /// The Merks that a commit let go as Merks which no element hosts
    /// because their host's node was removed, or written without
    /// them, while they held something ([`Self::unnamed_holding`]).
    pub(super) unnamed_holding: AtomicU64,
    /// The prefixes of the Merks whose root a commit since the last
    /// hand-over stated where the record of the host names none: the
    /// hand-over has the host name each.
    pub(super) owed_hosts: Mutex<Vec<(Subtree, Option<Generation>)>>,
    /// The prefixes of the Merks that the commits since the last
    /// hand-over touched: what the next hand-over goes over.
    touched: Mutex<BTreeSet<Subtree>>,
    /// The epochs of the pages that a view may still be read over, each
    /// with the pages as its views hold them: an epoch whose pages no
    /// view holds is read by nobody again.
    epochs: Mutex<Vec<(u64, Weak<dyn Epoch>)>>,
    /// Why the session takes no commit, where it takes none
    /// ([`Self::stopped`]).
    stopped: OnceLock<String>,
    /// Why the pages of an epoch could not be asked what they hold
    /// under a prefix, where an ask at a first use failed
    /// ([`Self::unread`]).
    unread: OnceLock<String>,
    /// The nodes that the records link which the commits stated since
    /// the pages under the session were made: what an open that lays
    /// the groups of the log over those pages reaches through them
    /// ([`Self::linked`]).
    linked: Mutex<BTreeSet<Identity>>,
    /// The Merks that the pages mark as ones that may hold a record
    /// which no node links, as far as the session has read them
    /// ([`MarkedByPages`], [`Self::marked_by_pages`]).
    marked_by_pages: Mutex<MarkedByPages>,
    /// Whether the pages hold only what this session handed over to
    /// them ([`Self::over_empty_pages`]): what is entered under a
    /// prefix is then what the views say, and the pages are not asked
    /// for it.
    made_every_page: bool,
    /// Whether a hand-over is held to what a reader had under every
    /// prefix, and not under those alone that it names
    /// ([`Self::held_under_every_prefix`]).
    #[cfg(debug_assertions)]
    every_prefix: bool,
    /// What the hand-overs made whole of groups that were stated in
    /// part: the hosts that were made to name a Merk, the Merks whose
    /// rows were written under another prefix or generation, and those
    /// rows.
    pub(super) made_whole: [AtomicU64; 5],
    /// The groups of the commits since the last hand-over, where the
    /// session is over pages that such groups are made into.
    pub(super) outstanding: Mutex<Outstanding>,
    pub(super) commit: Mutex<()>,
    /// The group of the newest commit, as the log of the new store
    /// would hold it (`super::group`): kept until the next commit. With
    /// it, whether that commit held a move or a clear: its group then
    /// leaves out the rows of the flat tree that the move or the clear
    /// writes.
    pub(super) group: Mutex<(Vec<u8>, bool)>,
    /// In a debug build: the commits since the last hand-over, folded
    /// one by one ([`Self::fold_on`]).
    #[cfg(debug_assertions)]
    folding: Mutex<Option<FoldedOn>>,
    /// The prefix of the base Merk of the store, where the session was
    /// told it: the log names that Merk as what it is.
    pub(super) base: Option<Subtree>,
    /// Which tree types keep their data as flat records, where the
    /// session was told ([`Self::with_flat_kinds`]).
    pub(super) flat_kinds: Option<crate::txn::FlatKinds>,
    /// How many Merks an element hosts by its kind, where the session
    /// was told ([`Self::with_places`]).
    places: Option<crate::txn::Places>,
    /// Which elements are trees whose data is a Merk, where the
    /// session was told ([`Self::with_merk_trees`]).
    pub(super) merk_trees: Option<fn(&[u8]) -> bool>,
    /// The byte that stands for a subtree which is entered with no tree
    /// type, where the session was told ([`Self::with_no_tree_type`]).
    no_tree_type: Option<u8>,
    /// What the caller knows of the tree types, where the session was
    /// told ([`Self::with_tree_types`]).
    types: Option<Arc<dyn TreeTypes>>,
    /// The transactions that are open, each by what it holds: a commit
    /// compares its key set with each of them when it is published
    /// (`transactions.md` CF3).
    open: Mutex<Vec<Weak<Mutex<State>>>>,
    /// How many pages of hand-overs the open transactions hold
    /// ([`Self::pages_held_for_transactions`]).
    held_for_transactions: Arc<AtomicU64>,
    counts: Counts,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("version", &self.view().version)
            .finish_non_exhaustive()
    }
}

/// What makes pages of a group of commits that is given to it, and
/// answers the epoch of those pages ([`Session::hand_over`]).
pub type Make<'a> = dyn FnMut(&Given<'_>) -> Result<Arc<dyn Epoch>, NotMade> + 'a;

/// A session of which no commit and no hand-over runs: the lock that
/// both hold is held until this is let go ([`Session::held`]).
pub(super) struct Held<'a> {
    session: &'a Session,
    _one_at_a_time: MutexGuard<'a, ()>,
}

impl Held<'_> {
    /// [`Session::would_hand_over`].
    pub(super) fn would_hand_over(&self, make: &mut Make<'_>) -> Result<bool, WriterError> {
        self.session.handed_over_held(make, None, true, None)
    }

    /// [`Session::would_recover`], over `pages`.
    pub(super) fn would_recover(
        &self,
        pages: Arc<dyn Epoch>,
        make: &mut Make<'_>,
    ) -> Result<Recovered, WriterError> {
        let session = self.session;
        let (first, groups) = {
            let outstanding = session
                .outstanding
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            (outstanding.first, outstanding.bytes.clone())
        };
        if groups.is_empty() {
            return Ok(Recovered::default());
        }
        let covered = first - 1;
        let opened = session.as_opened(session.view().covered, covered, pages);
        opened.recover(covered, &groups, make)
    }
}

/// Why a maker made no pages of the group that it was given
/// ([`Session::hand_over`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotMade {
    /// The group is none that pages are made of, for the reason that
    /// is named: what was made of it is the same each time.
    Group(String),
    /// The store did not carry the write-back out, or no more than a
    /// try was asked for: nothing is said of the group.
    Store(String),
}

/// [`Make`], as the fold of a hand-over calls it: the reason alone.
type Sealed<'a> = dyn FnMut(&Given<'_>) -> Result<Arc<dyn Epoch>, String> + 'a;

/// Where a session appends the group of a commit
/// ([`Session::logging_to`]): it answers why the group was not taken,
/// where it was not.
pub type LogSink = Arc<dyn Fn(&[u8]) -> Result<(), String> + Send + Sync>;

/// What a recovery made of the commits that an open read from the log
/// ([`Session::recover`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Recovered {
    /// How many commits there were: each a group of the log.
    pub commits: u64,
    /// How many records of the pages were read for a change that a
    /// group states of a node.
    pub read: u64,
}

/// The rows that the commits of a group stated, by the generation and
/// the column they are of: each with the prefix it was stated under and
/// its key.
type Said = BTreeMap<(u64, u8), Vec<(Subtree, Box<[u8]>)>>;

/// A Merk that is looked through for the nodes that its root does not
/// reach ([`Session::unlinked_as_rows`]): the prefix it stands under or
/// was dropped from, its generation, the prefix that its pages are
/// under, the nodes that the commits named of it, and whether the
/// group drops it.
type Unlinked<'a> = (Subtree, Generation, Option<Subtree>, &'a [Identity], bool);

/// What a hand-over is told of the group that it makes pages of: the
/// Merks that are owed their host, each under its prefix; the prefixes
/// that the commits of the group touched; and where it notes what it
/// names, for the check behind it.
type OfTheGroup<'a> = (
    &'a [(Subtree, Option<Generation>)],
    &'a BTreeSet<Subtree>,
    &'a mut HandedOver,
);

/// What a session holds that grows while it runs, as counts
/// ([`Session::holds`]). Nothing takes an entry out of what the newest
/// view says of the prefixes, and a hand-over leaves it as it is: it
/// grows with the prefixes and the Merks that the commits of the
/// session have met. What the session knows of a prefix it keeps to its
/// end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Holds {
    /// The prefixes of which the newest view says what stands there.
    pub stands: usize,
    /// The names of Merks that the commits left.
    pub gone: usize,
    /// The Merks whose root a commit stated.
    pub roots: usize,
    /// The Merks that are marked as holding a record which their tree
    /// may not reach.
    pub unreached: usize,
    /// The prefixes that the session has named a Merk for.
    pub prefixes: usize,
    /// The answers of what the pages hold under those prefixes: one
    /// for a prefix and an epoch of the pages.
    pub answers: usize,
    /// The prefixes that the commits since the last hand-over touched,
    /// those of the Merks that they dropped among them: the next
    /// hand-over goes over the Merks that stand under them, and over
    /// those that the commits owe it besides.
    pub touched: usize,
    /// The Merks that the pages mark as ones that may hold a record
    /// which no node links, as far as the session has read them.
    pub marked_by_pages: usize,
}

/// How many answers of what the pages hold under one prefix a session
/// keeps before it looks for those of epochs that no view reads any
/// more. Readers of two epochs are a transaction and a cursor or a
/// snapshot that was opened before a hand-over.
const KEPT_EPOCHS: usize = 4;

/// How many groups of commits are to stand at once behind the pages
/// of a session at most, each of which a hand-over of its own makes
/// into pages: so many hand-overs can end between two operations of a
/// transaction that does nothing wrong. Nothing lets more than one
/// group stand yet, and nothing is held to this number but
/// [`HAND_OVERS_KEPT`], which has to stay above it.
pub(super) const GROUPS_AT_ONCE: usize = 4;

/// How many hand-overs a transaction that has written goes through
/// between two of its operations, and is given the pages of
/// ([`Session::passes`]). Each has the list of the places that its
/// hand-over gave, and the transaction makes its own exact by them, in
/// their order, where it goes onto the newest. One that does nothing
/// while more are made holds places that it cannot follow: its commit
/// is refused by name where it holds such a place still and nothing
/// refuses the commit before. The pages of a hand-over are held while
/// a transaction holds them, so the number is small. It has to stay
/// above [`GROUPS_AT_ONCE`].
pub(super) const HAND_OVERS_KEPT: usize = 8;

const _: () = assert!(HAND_OVERS_KEPT > GROUPS_AT_ONCE);

/// The pages that a hand-over made, as an open transaction holds them
/// until it goes onto them or ends: for the list of the places that
/// the hand-over gave. They are counted while they are held
/// ([`Session::pages_held_for_transactions`]).
pub(super) struct Passed {
    pub(super) pages: Arc<dyn Epoch>,
    held: Arc<AtomicU64>,
}

impl Passed {
    pub(super) fn new(pages: &Arc<dyn Epoch>, held: &Arc<AtomicU64>) -> Self {
        held.fetch_add(1, Ordering::Relaxed);
        Self {
            pages: Arc::clone(pages),
            held: Arc::clone(held),
        }
    }
}

impl Drop for Passed {
    fn drop(&mut self) {
        self.held.fetch_sub(1, Ordering::Relaxed);
    }
}

/// How many commits a session keeps the key sets of: what a write that
/// keeps a value of the committed state is dated against
/// (`transactions.md` CF2a, CF3). A read from further back is one that
/// cannot be dated. The conflict rule itself needs none of them: a commit
/// is compared with every open transaction when it is published.
const KEPT_COMMITS: usize = 64;

/// The commits of a group as the fold reads them, one list for each,
/// with the generation of the base Merk where a commit names it, and
/// the prefix of each Merk that a commit names with one.
type Commits = (
    Vec<Vec<fold::Said<Generation, Identity>>>,
    Option<Generation>,
    BTreeMap<Generation, [u8; 32]>,
);

/// The commits since the last hand-over, folded one by one in a debug
/// build ([`Session::fold_on`]).
#[cfg(debug_assertions)]
#[derive(Debug)]
struct FoldedOn {
    folding: fold::Folding<Generation, Identity>,
    /// The base Merk and the prefixes that the commits name, as
    /// [`Commits`] has them.
    base: Option<Generation>,
    prefixes: BTreeMap<Generation, [u8; 32]>,
    /// The version of the commit that was taken last.
    last: u64,
    /// Whether a commit was not taken: one under a planted fault, one
    /// whose group is not read, or one that the commits before make no
    /// group with. Nothing is held to a view until the next hand-over.
    void: bool,
}

/// What the pages under a group name, for the fold: what the cell of a
/// node hosts, where the layer keeps none of it, and whether a Merk
/// has its entry among the namespaces, under the prefix that a commit
/// names it with.
struct NamedBelow<'a>(
    &'a Arc<dyn Epoch>,
    &'a Group,
    &'a BTreeMap<Generation, [u8; 32]>,
);

impl Named<Generation, Identity> for NamedBelow<'_> {
    fn hosted(&self, node: Identity) -> Option<Vec<Generation>> {
        let (Entry::Record(record) | Entry::Hashes(record)) = self.1.get(node)? else {
            return None;
        };
        match (&record.hosts, record.cell) {
            (Hosts::These(hosted), _) => Some(hosted.iter().map(|merk| merk.generation).collect()),
            (Hosts::Cell, None) => Some(Vec::new()),
            (Hosts::Cell, Some(at)) => {
                let known = Below::hosted(&**self.0, node, at).ok()?;
                Some(known.iter().map(|known| known.generation).collect())
            }
        }
    }

    fn entered(&self, merk: Generation) -> bool {
        let Some(prefix) = self.2.get(&merk) else {
            return false;
        };
        let named = Below::under(&**self.0, prefix);
        matches!(named, Ok(Some(named)) if named.generation == merk)
    }
}

impl Session {
    /// A session over pages whose nodes have identities below the first
    /// of `pages << 16`: the identities of the nodes that the session
    /// makes lie above them. `None` where that leaves less than half of
    /// the identities for new nodes.
    pub fn over(pages: u32) -> Result<Self, WriterError> {
        let last = (u64::from(pages.max(1)) << 16) | 0xFFFF;
        let last = Identity::new(last).filter(|last| last.get() < Identity::MAX.get() / 2);
        Ok(Self::after(Counter::at(
            last.ok_or(WriterError::BaseTooLarge)?,
        )))
    }

    /// A session over pages whose store gave the identities up to
    /// `given`: the identities of the nodes that the session makes lie
    /// above them.
    pub fn after(given: Counter) -> Self {
        let first = View {
            covered: given,
            ..View::default()
        };
        Self {
            source: Source::after(given),
            log: None,
            namespaces: None,
            known: Mutex::default(),
            seen: Mutex::default(),
            published: Mutex::new(Published {
                view: Arc::new(first),
                commits: VecDeque::new(),
            }),
            latest: AtomicU64::new(0),
            epoch: AtomicU64::new(0),
            refused_over_hand_overs: AtomicU64::new(0),
            refused_unstated_hosts: AtomicU64::new(0),
            refused_with_no_host: AtomicU64::new(0),
            named_under_no_tree: AtomicU64::new(0),
            refused_stated_twice: AtomicU64::new(0),
            refused_links_by_key: AtomicU64::new(0),
            unnamed_holding: AtomicU64::new(0),
            owed_hosts: Mutex::default(),
            touched: Mutex::default(),
            epochs: Mutex::default(),
            stopped: OnceLock::new(),
            unread: OnceLock::new(),
            held_for_transactions: Arc::default(),
            linked: Mutex::default(),
            marked_by_pages: Mutex::default(),
            made_every_page: false,
            #[cfg(debug_assertions)]
            every_prefix: false,
            made_whole: Default::default(),
            outstanding: Mutex::default(),
            commit: Mutex::default(),
            group: Mutex::default(),
            #[cfg(debug_assertions)]
            folding: Mutex::default(),
            base: None,
            flat_kinds: None,
            places: None,
            merk_trees: None,
            no_tree_type: None,
            types: None,
            open: Mutex::default(),
            counts: Counts::default(),
        }
    }

    /// The session, with the group of each commit given to `log` before
    /// anything of the commit is kept or published. A commit whose
    /// group `log` does not take has not happened
    /// ([`WriterError::Log`]): its transaction is empty afterwards, as
    /// after a commit that could not be stated.
    #[must_use]
    pub fn logging_to(mut self, log: LogSink) -> Self {
        self.log = Some(log);
        self
    }

    /// Whether the commits of the session go to a log
    /// ([`Self::logging_to`]).
    pub const fn logs(&self) -> bool {
        self.log.is_some()
    }

    /// The refusal of a commit that the log of the session does not
    /// take, for a caller that knows the reason before it writes
    /// anything of that commit: counted as the commit counts it
    /// ([`Counts::unlogged`]). `None` from a session whose commits go
    /// to no log, which takes the commit.
    pub fn unlogged(&self, why: super::Unlogged) -> Option<WriterError> {
        if !self.logs() {
            return None;
        }
        let at = super::Unlogged::ALL.iter().position(|known| *known == why);
        Counts::add(&self.counts.unlogged[at.unwrap_or(0)]);
        Some(WriterError::Unlogged(why))
    }

    /// The session, with its first view at the commit `version`: its
    /// first commit is the one after. It has to be called before the
    /// session is read or written.
    #[must_use]
    pub fn beginning_at(self, version: u64) -> Self {
        {
            let mut published = self.published();
            let mut view = View::clone(&published.view);
            view.version = version;
            published.view = Arc::new(view);
        }
        self.latest.store(version, Ordering::Release);
        self
    }

    /// The session over pages that name a Merk by a generation of
    /// their own, which are `under` its first view: a prefix is found
    /// through the element that hosts it, as a caller tells it, or by
    /// the entry it has in the pages, and the Merk there has the name
    /// that the pages give it.
    #[must_use]
    pub fn over_pages(self, under: Arc<dyn Epoch>) -> Self {
        {
            let mut published = self.published();
            let mut view = View::clone(&published.view);
            view.epoch = Base::epoch(&*under);
            self.read_over(view.epoch, &under);
            view.under = Under(Some(under));
            self.epoch.store(view.epoch, Ordering::Release);
            published.view = Arc::new(view);
        }
        self
    }

    /// The session over pages that hold nothing ([`Self::over_pages`]):
    /// every Merk of theirs is one that a hand-over of this session
    /// writes. The views of the session then say of every prefix what
    /// is entered there, and the pages are not asked for it: they are
    /// read for the nodes and the flat records of the Merks that a
    /// view names.
    ///
    /// The record of a host names a Merk at each place of its element,
    /// also where nothing is entered under the prefix: a put names such
    /// a subtree with no tree type, and a Merk with no node that a move
    /// left keeps its place in the record of its host. Pages that find a
    /// Merk through its host answer for such a place as for a subtree
    /// that is entered. That the pages are empty is the caller's word.
    #[must_use]
    pub fn over_empty_pages(self, under: Arc<dyn Epoch>) -> Self {
        let mut over = self.over_pages(under);
        over.made_every_page = true;
        over
    }

    /// The session, with every hand-over held to what a reader had
    /// under every prefix that the views or the pages know, and not
    /// under those alone that the hand-over names
    /// ([`Self::changed_no_stored_record`]): for a store that is
    /// small. A build without debug assertions holds a hand-over to
    /// nothing.
    #[cfg(test)]
    #[cfg_attr(not(debug_assertions), allow(unused_mut))]
    #[must_use]
    pub(super) fn held_under_every_prefix(mut self) -> Self {
        #[cfg(debug_assertions)]
        {
            self.every_prefix = true;
        }
        self
    }

    /// A view is read over the pages `under` of the epoch `epoch` from
    /// here on.
    fn read_over(&self, epoch: u64, under: &Arc<dyn Epoch>) {
        let mut epochs = self.epochs.lock().unwrap_or_else(PoisonError::into_inner);
        epochs.retain(|(_, pages)| pages.strong_count() > 0);
        epochs.push((epoch, Arc::downgrade(under)));
        let oldest = epochs.iter().map(|(read, _)| *read).min();
        drop(epochs);
        // A marked Merk that a commit dropped is in no pages from these
        // on, and leaves what is kept of the marks once every view is
        // read over pages that were made of its drop.
        let mut marked = (self.marked_by_pages.lock()).unwrap_or_else(PoisonError::into_inner);
        let MarkedByPages { merks, dropped } = &mut *marked;
        dropped.retain_mut(|(generation, made)| {
            let made = *made.get_or_insert(epoch);
            let read_before = oldest.is_some_and(|oldest| oldest < made);
            if !read_before {
                merks.remove(generation);
            }
            read_before
        });
    }

    /// Makes the commits since the last hand-over into pages, and says
    /// whether there was one to make.
    ///
    /// `make` is given the group of those commits as the maker of pages
    /// reads it, sealed over the pages under the newest view, and
    /// answers the epoch of the pages that it made of the group over
    /// those. The newest view is then read over that epoch, with
    /// nothing in its layer: what the commits wrote is read from the
    /// pages from here on. Of a Merk that stands and that no element
    /// hosts any more, the pages hold nothing. A view that was taken
    /// before is read as it was, over the pages it was taken with.
    ///
    /// No commit runs beside: the call holds the lock that a commit
    /// holds. Where the group cannot be sealed or `make` fails, nothing
    /// is changed, and the commits stay to be handed over.
    ///
    /// **A session whose commits go to a log takes no commit behind a
    /// hand-over that failed for its group** ([`Self::stopped`]): one
    /// whose group could not be sealed, or of which `make` answered
    /// that it is none that pages are made of ([`NotMade::Group`]).
    /// That group is in the log, an open makes of it what this
    /// hand-over made, and a commit that were appended behind it would
    /// be one that no open comes to. A hand-over that failed for the
    /// store ([`NotMade::Store`]) leaves the session as it was.
    ///
    /// The session has to be over pages ([`Self::over_pages`]) and to
    /// know the prefix of the base Merk ([`Self::with_base`]).
    pub fn hand_over(&self, make: &mut Make<'_>) -> Result<bool, WriterError> {
        self.handed_over(make, None, false, None)
    }

    /// [`Self::hand_over`] as a try: `make` is to write nothing and to
    /// answer that it made no pages, and the session holds its commits
    /// as before. A try stops no session, whatever it is refused for.
    pub fn would_hand_over(&self, make: &mut Make<'_>) -> Result<bool, WriterError> {
        self.handed_over(make, None, true, None)
    }

    /// [`Self::hand_over`] of a session whose commits go to a log: the
    /// group that `make` is given is the one that an open of the store
    /// makes of that log. A session as an open makes it, over `pages`
    /// and told what this one was told, takes the groups that this
    /// session holds as an open takes them, and hands them over
    /// ([`Self::recover`]). `pages` gives the pages under this session
    /// as an open finds them, with nothing that this session asked of
    /// them. It is asked under the lock that a commit holds, as the
    /// groups are taken: a hand-over that ran before this one has made
    /// its pages by then, and the groups lie over those. Neither
    /// `pages` nor `make` may ask this session for a commit, a
    /// hand-over or the try of one: each takes that lock.
    ///
    /// So the pages are made of the groups and of the pages under
    /// them, and of nothing that this session's views hold beside: a
    /// store that is cut off before the hand-over opens with the pages
    /// that the hand-over would have made, under a tree that a commit
    /// of the group deleted too. This session then reads over them as
    /// behind any hand-over, and the other one is let go.
    pub fn hand_over_as_opened(
        &self,
        pages: &dyn Fn() -> Arc<dyn Epoch>,
        make: &mut Make<'_>,
    ) -> Result<bool, WriterError> {
        self.handed_over(make, None, false, Some(pages))
    }

    /// [`Self::hand_over_as_opened`] as a try
    /// ([`Self::would_hand_over`]).
    pub fn would_hand_over_as_opened(
        &self,
        pages: &dyn Fn() -> Arc<dyn Epoch>,
        make: &mut Make<'_>,
    ) -> Result<bool, WriterError> {
        self.handed_over(make, None, true, Some(pages))
    }

    /// Why the session takes no commit, where it takes none
    /// ([`WriterError::Stopped`]): the reason that a hand-over of its
    /// commits failed for ([`Self::hand_over`]).
    pub fn stopped(&self) -> Option<&str> {
        self.stopped.get().map(String::as_str)
    }

    /// The nodes that a record of the log leads to: every child of a
    /// record which a commit stated since the pages under the session
    /// were made, whole or by a change of its hashes alone. A record
    /// of the second kind names no child in the log: an open lays it
    /// over the record that an earlier group states of the node, or
    /// over the record of its page where none does, which links the
    /// same children, and goes on through them. A commit adds the
    /// links of its group once
    /// the group is appended, and a hand-over that made pages lets all
    /// of them go: the pages are what an open goes on from then, and
    /// the groups before them are laid over nothing. Both hold the
    /// lock of a commit.
    pub(super) fn linked(&self) -> MutexGuard<'_, BTreeSet<Identity>> {
        self.linked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// [`Self::hand_over`]. With `replayed` the commits are those that
    /// an open read from the log ([`Self::recover`]): the view holds
    /// them as entries of its layer and no Merk of theirs under its
    /// prefix, so the check of a debug build that reads the same
    /// before and after is left out. In its place the caller is given,
    /// in a debug build, the nodes that the group states of Merks
    /// which stand behind it, and holds each to its page
    /// ([`Self::recovered_as_stated`]).
    ///
    /// With `as_opened` the group is made by a session as an open
    /// makes it, over the pages that `as_opened` gives
    /// ([`Self::hand_over_as_opened`]). They are asked for under the
    /// lock of a commit, as the groups are taken.
    fn handed_over(
        &self,
        make: &mut Make<'_>,
        replayed: Option<&mut Vec<Identity>>,
        tried: bool,
        as_opened: Option<&dyn Fn() -> Arc<dyn Epoch>>,
    ) -> Result<bool, WriterError> {
        let _one_at_a_time = self.commit.lock().unwrap_or_else(PoisonError::into_inner);
        self.handed_over_held(make, replayed, tried, as_opened)
    }

    /// [`Self::handed_over`] for a caller that holds the lock of a
    /// commit.
    fn handed_over_held(
        &self,
        make: &mut Make<'_>,
        replayed: Option<&mut Vec<Identity>>,
        tried: bool,
        as_opened: Option<&dyn Fn() -> Arc<dyn Epoch>>,
    ) -> Result<bool, WriterError> {
        let refused = |why: String| WriterError::HandOver(why);
        let view = self.view();
        let Some(under) = view.under.0.clone() else {
            return Err(refused("the session is over no pages".to_owned()));
        };
        let Some(base) = self.base else {
            return Err(refused("the session was not told the base Merk".to_owned()));
        };
        let outstanding = {
            let mut outstanding = self
                .outstanding
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut *outstanding)
        };
        if outstanding.bytes.is_empty() {
            return Ok(false);
        }
        let owed = {
            let mut owed = self
                .owed_hosts
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut *owed)
        };
        let touched = {
            let mut touched = self.touched.lock().unwrap_or_else(PoisonError::into_inner);
            let mut touched = std::mem::take(&mut *touched);
            touched.extend(owed.iter().map(|(prefix, _)| *prefix));
            touched
        };
        let counted = self.made_whole();
        let mut named = HandedOver::default();
        let told = (&owed[..], &touched, &mut named);
        // Whether the maker answered that the store is why.
        let mut of_the_store = false;
        let made = {
            let mut make = |given: &Given<'_>| {
                make(given).map_err(|not| match not {
                    NotMade::Group(why) => why,
                    NotMade::Store(why) => {
                        of_the_store = true;
                        why
                    }
                })
            };
            match as_opened {
                None => self.made_of(&view, &under, base, &outstanding, told, &mut make),
                Some(pages) => {
                    self.made_as_opened(&view, pages(), base, &outstanding, told, &mut make)
                }
            }
        };
        let next = match made {
            Ok(next) => next,
            Err(why) => {
                // The group is in the log, and no pages are made of
                // it: the session takes no commit behind it.
                if !tried && !of_the_store && self.log.is_some() {
                    let _ = self.stopped.set(why.clone());
                }
                // What a refused hand-over made whole was given to
                // nobody: the next one makes it again.
                for (count, before) in self.made_whole.iter().zip(counted) {
                    count.store(before, Ordering::Relaxed);
                }
                let mut kept = self.touched.lock().unwrap_or_else(PoisonError::into_inner);
                kept.extend(touched);
                let mut kept = self
                    .outstanding
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                *kept = outstanding;
                let mut kept = self
                    .owed_hosts
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                *kept = owed;
                return Err(refused(why));
            }
        };
        let (next, covered) = next;
        // The pages that were made are what an open goes on from, and
        // it lays the groups of the commits behind them alone.
        self.linked().clear();
        // What a reader has under the prefixes that the group names,
        // before the pages of the group are read.
        #[cfg(debug_assertions)]
        let stood = (replayed.is_none())
            .then(|| self.shown_before(&view, &named))
            .flatten();
        // The commits are pages now: the next group is folded anew.
        #[cfg(debug_assertions)]
        {
            let mut folding = self.folding.lock().unwrap_or_else(PoisonError::into_inner);
            *folding = None;
        }
        let mut after = View::clone(&view);
        after.nodes = Layers::default();
        after.flat = Ordered::default();
        // A place is of one epoch.
        after.subtrees.page_roots = Ordered::default();
        // A Merk that a commit made is in the pages now, under its
        // prefix and through its host. The pages find a Merk through
        // its host at the place where the record of the host names it,
        // and a commit that stated the host again may have named its
        // Merks in another order: the new pages are told the host of
        // every Merk that the commits of the group touched, at the
        // place it has now. Of a Merk that no commit touched they are
        // told what the pages before were.
        let mut made: Vec<(Vec<u8>, Arc<Standing>)> = Vec::new();
        for subtree in &touched {
            let prefix = subtree.as_bytes();
            if let Some(Some(merk)) = view.subtrees.stands.get(prefix) {
                let subtree = *subtree;
                let lies = lies_under(merk, subtree);
                if let Some(host) = &merk.host
                    && (!lies || !planted(Fault::HostsToldOnce))
                {
                    Base::told(&*next, subtree, host);
                }
                if lies {
                    continue;
                }
                // The pages have its nodes and its flat records under
                // its own prefix and generation from here on.
                let merk = Standing {
                    pages: Some(subtree),
                    flat: merk.generation,
                    flat_pages: Some(subtree),
                    ..Standing::clone(merk)
                };
                made.push((prefix.to_vec(), Arc::new(merk)));
            }
        }
        for (prefix, merk) in made {
            after.subtrees.stands.insert(&prefix, Some(merk));
        }
        after.epoch = Base::epoch(&*next);
        after.covered = covered;
        self.read_over(after.epoch, &next);
        let made = Arc::clone(&next);
        after.under = Under(Some(next));
        let before = {
            let mut published = self.published();
            self.epoch.store(after.epoch, Ordering::Release);
            std::mem::replace(&mut published.view, Arc::new(after))
        };
        drop((before, view));
        self.passes(&made);
        #[cfg(debug_assertions)]
        if let Some(stood) = stood {
            self.changed_no_stored_record(stood, &named);
        }
        if let Some(standing) = replayed {
            *standing = std::mem::take(&mut named.standing);
        }
        Ok(true)
    }

    /// Makes the commits that an open read from the log into pages:
    /// `groups` are the groups of the commits above the commit
    /// `covered`, which is the last that the pages under the session
    /// hold, one behind the other as the log had them. They are made
    /// entries of the layer (`replay`) and handed over at once
    /// ([`Self::hand_over`], with `make`), so the session is read and
    /// written over pages that hold every commit of the store.
    ///
    /// The session has to be over those pages, with its first view at
    /// `covered` ([`Self::beginning_at`]) and its identities behind
    /// the counter that the pages cover ([`Self::after`]), and it must
    /// not have been read or written: a view that is read between the
    /// replay and the hand-over finds no Merk by its prefix. The
    /// identities go on behind the counter of the last group.
    ///
    /// Where this fails ([`WriterError::Recover`]) the session is to be
    /// dropped: its layer may hold the commits, and nothing reads it
    /// rightly. Nothing is lost by it: the groups are in the log, the
    /// pages are as the open found them, and the next open makes the
    /// same recovery.
    pub fn recover(
        &self,
        covered: u64,
        groups: &[u8],
        make: &mut Make<'_>,
    ) -> Result<Recovered, WriterError> {
        if groups.is_empty() {
            return Ok(Recovered::default());
        }
        let refused = |why: String| WriterError::Recover(why);
        #[cfg(debug_assertions)]
        let mut laid: Vec<(Identity, Entry)> = Vec::new();
        let recovered = {
            let _one_at_a_time = self.commit.lock().unwrap_or_else(PoisonError::into_inner);
            let view = self.view();
            let Some(under) = view.under.0.clone() else {
                return Err(refused("the session is over no pages".to_owned()));
            };
            if view.version != covered || !view.nodes.groups().is_empty() {
                return Err(refused(format!(
                    "the session is at the commit {} with commits of its own, and the pages cover the \
                     commit {covered}",
                    view.version
                )));
            }
            // What the session keeps of a prefix is of the pages that
            // answered: nothing is asked of the pages that the log's
            // commits are not in yet.
            let asked = {
                let known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
                known.len()
            };
            if asked != 0 {
                return Err(refused(format!(
                    "the session was asked for {asked} subtrees before the commits of the log were \
                     made into pages"
                )));
            }
            let places = |value: &lignin_tree::layer::Value| self.places_of(value);
            let beside = super::replay::Beside {
                base: self.base,
                places: &places,
            };
            let replayed = super::replay::replay(&*under, covered, groups, &beside);
            let replayed = replayed.map_err(refused)?;
            #[cfg(debug_assertions)]
            laid.extend(
                replayed
                    .part
                    .entries()
                    .map(|(node, entry)| (node, entry.clone())),
            );
            let mut next = View::clone(&view);
            next.nodes.lay(replayed.part);
            next.version = replayed.last;
            self.published().view = Arc::new(next);
            self.latest.store(replayed.last, Ordering::Release);
            self.source.behind(replayed.counter);
            let mut outstanding = self
                .outstanding
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            outstanding.take(covered + 1, groups);
            Recovered {
                commits: replayed.groups,
                read: replayed.read,
            }
        };
        let mut standing = Vec::new();
        let handed = self.handed_over(make, Some(&mut standing), false, None);
        handed.map_err(|error| match error {
            WriterError::HandOver(why) => refused(why),
            other => other,
        })?;
        // The pages are made, and the log is cut behind them: nothing
        // from here on refuses the recovery. A debug build holds what
        // the replay laid to those pages and panics on a difference;
        // where it cannot read one of them the check is left unmade,
        // and a reader of that page is answered by its own read.
        #[cfg(debug_assertions)]
        let _ = self.recovered_as_stated(&laid, &standing);
        Ok(recovered)
    }

    /// Whether a store that is opened now would make the commits of
    /// this session since its last hand-over into pages: a session as
    /// an open makes it, over `pages` and told what this one was told,
    /// takes the groups that this session holds for its hand-over as an
    /// open takes them from the log ([`Self::recover`]), and `make` is
    /// given the group that it would make pages of. `pages` gives the
    /// pages under this session as an open finds them, with nothing
    /// that this session asked of them. It is asked under the lock
    /// that a commit holds, which is held until the answer: the groups
    /// lie over those pages. Neither `pages` nor `make` may ask this
    /// session for a commit, a hand-over or the try of one: each takes
    /// that lock.
    ///
    /// The other session is let go whatever is answered, and this one
    /// is as it was: nothing of it is read but its groups.
    pub fn would_recover(
        &self,
        pages: &dyn Fn() -> Arc<dyn Epoch>,
        make: &mut Make<'_>,
    ) -> Result<Recovered, WriterError> {
        let held = self.held();
        held.would_recover(pages(), make)
    }

    /// Holds the lock that a commit and a hand-over hold, until the
    /// answer is let go: what is asked through it is asked of one state
    /// of the session, with no commit and no hand-over between.
    pub(super) fn held(&self) -> Held<'_> {
        Held {
            session: self,
            _one_at_a_time: self.commit.lock().unwrap_or_else(PoisonError::into_inner),
        }
    }

    /// A session as an open of the store makes it: over `pages`, which
    /// cover the commit `covered` and the identities up to `given`,
    /// and told what this one was told. Nothing of this session's
    /// views, of its layer or of what it asked of its pages is in it.
    fn as_opened(&self, given: Counter, covered: u64, pages: Arc<dyn Epoch>) -> Self {
        let opened = Self::after(given).beginning_at(covered);
        let opened = opened.over_pages(pages);
        let mut opened = opened.with_namespaces(Namespaces::these(std::iter::empty()));
        opened.base = self.base;
        opened.flat_kinds = self.flat_kinds;
        opened.places = self.places;
        opened.merk_trees = self.merk_trees;
        opened.no_tree_type = self.no_tree_type;
        opened.types.clone_from(&self.types);
        opened
    }

    /// The epoch that `make` makes of the outstanding groups as an
    /// open of the store makes pages of them, with the identity
    /// counter that those groups end with
    /// ([`Self::hand_over_as_opened`]): a session as an open makes it,
    /// over `pages`, recovers the groups. What it answers of the group
    /// is answered here by the reason alone.
    ///
    /// A debug build notes what the group names over `view`, for the
    /// check that a reader has behind the hand-over what it had
    /// before.
    fn made_as_opened(
        &self,
        view: &View,
        pages: Arc<dyn Epoch>,
        base: Subtree,
        outstanding: &Outstanding,
        (_, touched, looked): OfTheGroup<'_>,
        make: &mut Sealed<'_>,
    ) -> Result<(Arc<dyn Epoch>, Counter), String> {
        let covered = (outstanding.first.checked_sub(1)).ok_or("a group of no commit")?;
        // What the group names is noted before anything is made of
        // it: nothing behind pages that are made refuses the
        // hand-over. A debug build holds the new pages to what a
        // reader had before, and panics on a difference alone.
        if cfg!(debug_assertions) {
            let fault =
                |error: lignin_format::v2::Error| format!("the groups of the commits: {error}");
            let start = LogStart {
                base: 0,
                after: CommitVersion::new(covered).ok_or("a group of no commit")?,
            };
            let header = FileHeader::new(FileKind::Log, 1).map_err(fault)?;
            let mut file = Vec::with_capacity(outstanding.bytes.len() + 64);
            write_file_start(&header, &start, &mut file).map_err(fault)?;
            file.extend_from_slice(&outstanding.bytes);
            let (_, _, mut groups) = scan(&file).map_err(fault)?;
            let mut stated = Stated::default();
            for (_, group) in groups.by_ref() {
                let read = stated.read(&group, base.as_bytes());
                read.map_err(|error| format!("a group of the commits: {error}"))?;
            }
            looked.take(view, &stated, touched);
        }
        let opened = self.as_opened(view.covered, covered, pages);
        let mut make = |given: &Given<'_>| make(given).map_err(NotMade::Group);
        match opened.recover(covered, &outstanding.bytes, &mut make) {
            Ok(_) => {}
            Err(WriterError::Recover(why) | WriterError::HandOver(why)) => return Err(why),
            Err(other) => return Err(other.to_string()),
        }
        let made = opened.view();
        let Some(next) = made.under.0.clone() else {
            return Err("the session that made the pages is over none".to_owned());
        };
        Ok((next, made.covered))
    }

    /// In a debug build, behind the hand-over of a recovery: holds what
    /// the replay laid to the pages that were made of it, by the
    /// identity of each node and by no prefix. This stands where the
    /// check that reads the same before and behind a hand-over cannot
    /// ([`Self::handed_over`]).
    ///
    /// - A node that the log removed has no record: not at the place
    ///   that its removal names, and not at one that the hand-over
    ///   gave.
    /// - A node whose Merk stands behind the commits (`standing`, by
    ///   the fold of the commits) has its record, at the place that
    ///   the hand-over gave it or else at the one it had, and that
    ///   record has the key, the feature, the hashes, the length of the
    ///   value and the two links that the replay laid.
    ///
    /// Of a node whose Merk the commits dropped, or one below such a
    /// Merk, nothing is asked: the pages may hold what it was before,
    /// until its drop record is drained.
    #[cfg(debug_assertions)]
    pub(super) fn recovered_as_stated(
        &self,
        laid: &[(Identity, Entry)],
        standing: &[Identity],
    ) -> Result<(), WriterError> {
        let view = self.view();
        let Some(pages) = view.under.pages() else {
            return Ok(());
        };
        let standing: BTreeSet<Identity> = standing.iter().copied().collect();
        let side = |link: &Option<Link>| {
            (link.as_ref()).map(|link| (link.child, link.key.clone(), link.side.clone()))
        };
        for (identity, entry) in laid {
            let identity = *identity;
            let was = match entry {
                Entry::Record(record) | Entry::Hashes(record) => record.cell,
                Entry::Removed(gone) => gone.1,
            };
            let mut held = None;
            for place in [Below::moved(&**pages, identity), was] {
                let Some(place) = place.filter(|_| held.is_none()) else {
                    continue;
                };
                let at = Handle {
                    identity,
                    place: Some(place),
                };
                held = Base::at(&**pages, at).map_err(WriterError::Base)?;
            }
            match (entry, held) {
                (Entry::Removed(_), held) => debug_assert!(
                    held.is_none(),
                    "the log removes the node {identity:?}, and the pages of the recovery hold it"
                ),
                (Entry::Record(_) | Entry::Hashes(_), None) => debug_assert!(
                    !standing.contains(&identity),
                    "the log states the node {identity:?} of a Merk that stands, and the pages of \
                     the recovery hold no record of it"
                ),
                (Entry::Record(stated) | Entry::Hashes(stated), Some(held)) => {
                    let same = stated.key == held.key
                        && stated.feature == held.feature
                        && stated.value_hash == held.value_hash
                        && stated.kv_hash == held.kv_hash
                        && stated.value_len == held.value_len
                        && side(&stated.left) == side(&held.left)
                        && side(&stated.right) == side(&held.right);
                    debug_assert!(
                        same || !standing.contains(&identity),
                        "the pages of the recovery hold another record of the node {identity:?} \
                         than the log states: {held:?}, and stated {stated:?}"
                    );
                }
            }
        }
        Ok(())
    }

    /// Every count of the session, in the order of its fields.
    #[cfg(debug_assertions)]
    fn counters(&self) -> Vec<&AtomicU64> {
        let counts = &self.counts;
        let mut all = vec![
            &counts.hits,
            &counts.misses,
            &counts.by_key,
            &counts.by_key_lost,
            &counts.by_key_root,
            &counts.by_key_unplaced,
            &counts.roots,
            &counts.roots_by_host,
            &counts.base_reads_at_writes,
            &counts.hashes,
            &counts.records,
            &counts.made,
            &counts.removed,
            &counts.stated,
            &counts.same,
            &counts.stated_over_hosts,
            &counts.applications,
            &counts.by_key_applications,
            &counts.made_beside_unreached,
            &counts.entered,
            &counts.taken_out,
            &counts.found,
            &counts.groups,
            &counts.groups_without_rows,
            &counts.groups_without_hosts,
            &counts.group_bytes,
            &counts.among_namespaces,
            &counts.through_hosts,
            &counts.unsaid_hosts,
            &counts.hosts_none,
            &counts.hosts_absent,
            &counts.nodes_asked,
            &counts.nodes_worked_out,
            &counts.hosts_brought,
            &counts.cells_asked,
            &counts.hosts_asked,
            &counts.standings_asked,
            &counts.ties,
            &counts.ties_read,
            &counts.prefix_alone,
        ];
        all.extend(&counts.directory_asks);
        all
    }

    /// What a reader has under `subtree` over the view `at`, in every
    /// column: under each key the record that stands there. A node of
    /// the data column is given as the record that its maker encodes
    /// of it, whatever links it ([`Base::unlinked`]), and a flat record
    /// as its bytes. A node that no node links is a flat row with those
    /// bytes once a hand-over wrote it, so the two read alike.
    ///
    /// It is read as a cursor reads, through a transaction that takes
    /// no write: the keys by its steps, and each record by the read
    /// that such a cursor makes on its key.
    #[cfg(debug_assertions)]
    fn shown(&self, at: &Arc<View>, subtree: Subtree) -> Result<Records, WriterError> {
        use super::read::{Flat, Read};

        let mut shown = Records::new();
        let Some(pages) = at.under.0.as_ref() else {
            return Ok(shown);
        };
        let through = Through(&**pages);
        let reader = Txn::at_one_version(self);
        let unread = |what: &str| WriterError::Base(format!("{what} under {subtree:?}"));
        let flat = |unit: Unit, key: &[u8]| -> Result<Vec<u8>, WriterError> {
            match reader.flat_at(&through, at, unit, key)? {
                Flat::Held(Some(bytes)) => Ok(bytes.to_vec()),
                Flat::Held(None) => Err(unread("a key of the cursor with no record")),
                Flat::Pages(prefix) => {
                    let unit = Unit::new(unit.column, prefix);
                    let row = Base::record(&**pages, unit, key).map_err(WriterError::Base)?;
                    row.ok_or_else(|| unread("a key of the cursor with no row in the pages"))
                }
            }
        };
        for (column, of) in Column::ALL.into_iter().enumerate() {
            let unit = Unit::new(of, subtree);
            let mut last: Option<Vec<u8>> = None;
            loop {
                let from = last.as_deref().map_or(Bound::Unbounded, Bound::Excluded);
                let key = match of {
                    Column::Data => reader.data_step(&through, at, subtree, from, false)?,
                    _ => reader.flat_step(&through, at, unit, from, false)?,
                };
                let Some(key) = key else {
                    break;
                };
                let read = match of {
                    Column::Data => reader.read_at(&through, at, subtree, &key, true)?,
                    _ => Read::None,
                };
                let record = match read {
                    Read::Entry(identity, record) => {
                        let value = reader.value_of_at(&through, at, subtree, identity, &record)?;
                        Base::unlinked(&**pages, &record, &value).map_err(WriterError::Base)?
                    }
                    Read::Page(node) => {
                        let record = Pages::record(&through, &key, &node);
                        let record = record.ok_or_else(|| unread("a node that is no cell"))?;
                        let value = node.value.as_deref();
                        let value = value.ok_or_else(|| unread("a node read with no value"))?;
                        Base::unlinked(&**pages, &record, value).map_err(WriterError::Base)?
                    }
                    Read::None => flat(unit, &key)?,
                };
                shown.insert((column as u8, key.clone()), record);
                last = Some(key);
            }
        }
        Ok(shown)
    }

    /// Every prefix that the view `at` or the pages under it know:
    /// those that the view says something of, and those under which
    /// the pages may hold a record of a column.
    #[cfg(debug_assertions)]
    fn every_prefix_of(at: &View) -> Result<BTreeSet<Subtree>, WriterError> {
        let mut all = BTreeSet::new();
        for (prefix, _) in at.subtrees.stands.range(Bound::Unbounded, false) {
            if let Ok(prefix) = <[u8; 32]>::try_from(prefix) {
                all.insert(Subtree::new(prefix));
            }
        }
        if let Some(pages) = at.under.0.as_ref() {
            for column in Column::ALL {
                let mut from = Subtree::new([0; 32]);
                all.insert(from);
                while let Some(next) = Pages::neighbour(&**pages, column, from, false)? {
                    all.insert(next);
                    from = next;
                }
            }
        }
        Ok(all)
    }

    /// The prefixes that a hand-over is held under, over the view
    /// `at`: those that it names, or every one where the session is
    /// told so ([`Self::held_under_every_prefix`]).
    #[cfg(debug_assertions)]
    fn held_under(&self, at: &View, named: &HandedOver) -> Result<BTreeSet<Subtree>, WriterError> {
        match self.every_prefix {
            false => Ok(named.prefixes.clone()),
            true => Self::every_prefix_of(at),
        }
    }

    /// What a reader has under every prefix that the hand-over is held
    /// under, over the view `view` that it is made of
    /// ([`Self::shown`]), with the counts of the session as they stand:
    /// the look counts as a reader does, and the counts are set back
    /// behind it.
    ///
    /// `None` where one of those reads fails. The pages of the
    /// hand-over are made by then and its view is not published yet,
    /// so nothing is answered here but what was read: the check that
    /// this is for is left unmade, and the counts are set back.
    #[cfg(debug_assertions)]
    fn shown_before(&self, view: &Arc<View>, named: &HandedOver) -> Option<Shown> {
        let counted: Vec<u64> = (self.counters().iter())
            .map(|count| count.load(Ordering::Relaxed))
            .collect();
        let shown = self.held_under(view, named).and_then(|held| {
            (held.into_iter())
                .map(|prefix| self.shown(view, prefix).map(|shown| (prefix, shown)))
                .collect::<Result<BTreeMap<Subtree, Records>, WriterError>>()
        });
        match shown {
            Ok(shown) => Some((counted, shown)),
            Err(_) => {
                for (count, before) in self.counters().iter().zip(counted) {
                    count.store(before, Ordering::Relaxed);
                }
                None
            }
        }
    }

    /// Holds the hand-over that made the newest view to what a reader
    /// had before it (`stood`): **a hand-over changes no stored
    /// record.** Under every prefix that it names, each column holds
    /// the keys that it held, each with the record that it had, as a
    /// reader over the new pages has them; and the new pages name no
    /// Merk that the group dropped. A session that is told so is held
    /// under every prefix that its views or its pages know, before and
    /// after ([`Self::held_under_every_prefix`]). A debug build asks
    /// at every hand-over, and a difference is a panic that names the
    /// prefix, and of a record the column and the key. A read that
    /// fails is no difference: what is left of the check is left
    /// unmade.
    #[cfg(debug_assertions)]
    fn changed_no_stored_record(&self, (counted, stood): Shown, named: &HandedOver) {
        let _ = self.held_to_what_stood(&stood, named);
        for (count, before) in self.counters().iter().zip(counted) {
            count.store(before, Ordering::Relaxed);
        }
    }

    /// [`Self::changed_no_stored_record`], up to the first read that
    /// fails.
    #[cfg(debug_assertions)]
    fn held_to_what_stood(
        &self,
        stood: &BTreeMap<Subtree, Records>,
        named: &HandedOver,
    ) -> Result<(), WriterError> {
        let view = self.view();
        let pages = view.under.0.as_ref();
        let pages = pages.expect("a hand-over leaves the view over pages");
        let mut held: BTreeSet<Subtree> = stood.keys().copied().collect();
        held.extend(self.held_under(&view, named)?);
        let nothing = Records::new();
        for prefix in &held {
            let before = stood.get(prefix).unwrap_or(&nothing);
            let after = self.shown(&view, *prefix)?;
            if *before == after {
                continue;
            }
            let keys: BTreeSet<&(u8, Vec<u8>)> = before.keys().chain(after.keys()).collect();
            let differs = |key: &&&(u8, Vec<u8>)| before.get(**key) != after.get(**key);
            let said = |record: Option<&Vec<u8>>| match record {
                Some(record) => format!("a record of {} bytes", record.len()),
                None => "no record".to_owned(),
            };
            let shown: Vec<String> = (keys.iter().filter(differs).take(4))
                .map(|at| {
                    let (before, after) = (said(before.get(*at)), said(after.get(*at)));
                    let (column, key) = at;
                    let column = Column::ALL[usize::from(*column)];
                    format!(
                        "the key {key:02x?} of the column {column} had {before} and has {after}"
                    )
                })
                .collect();
            panic!(
                "a hand-over changed a stored record: under {prefix:?} a reader had {} records \
                 and has {}; {}",
                before.len(),
                after.len(),
                shown.join("; ")
            );
        }
        let dropped: BTreeSet<Generation> = named.dropped.iter().map(|(merk, _)| *merk).collect();
        for prefix in &named.prefixes {
            let entry = Base::entry(&**pages, *prefix).map_err(WriterError::Base)?;
            let merk = entry.and_then(|entry| entry.merk);
            assert!(
                !merk.is_some_and(|merk| dropped.contains(&merk.generation)),
                "a hand-over changed a stored record: the new pages name a Merk under \
                 {prefix:?} that the group dropped"
            );
        }
        Ok(())
    }

    /// The epoch that `make` makes of the outstanding groups over
    /// `under`, with the identity counter that those groups end with.
    fn made_of(
        &self,
        view: &View,
        under: &Arc<dyn Epoch>,
        base: Subtree,
        outstanding: &Outstanding,
        (owed, touched, looked): OfTheGroup<'_>,
        make: &mut Sealed<'_>,
    ) -> Result<(Arc<dyn Epoch>, Counter), String> {
        let fault = |error: lignin_format::v2::Error| format!("the groups of the commits: {error}");
        let after = outstanding
            .first
            .checked_sub(1)
            .and_then(CommitVersion::new);
        let start = LogStart {
            base: 0,
            after: after.ok_or("a group of no commit")?,
        };
        let header = FileHeader::new(FileKind::Log, 1).map_err(fault)?;
        let mut file = Vec::with_capacity(outstanding.bytes.len() + 64);
        write_file_start(&header, &start, &mut file).map_err(fault)?;
        file.extend_from_slice(&outstanding.bytes);
        let (_, _, mut groups) = scan(&file).map_err(fault)?;
        let mut stated = Stated::default();
        stated.over(view.covered);
        let mut last = outstanding.first - 1;
        let mut commits: Commits = (Vec::new(), None, BTreeMap::new());
        for (_, group) in groups.by_ref() {
            let of = Self::said_of(&group, base.as_bytes(), &mut commits.1, &mut commits.2);
            commits.0.push(of);
            stated
                .read(&group, base.as_bytes())
                .map_err(|error| format!("the group of the commit {}: {error}", last + 1))?;
            last = group.version().get();
        }
        if let Some(failure) = groups.failure() {
            return Err(format!("the groups of the commits end badly: {failure:?}"));
        }
        if last != view.version {
            return Err(format!(
                "the groups of the commits end with the version {last}, and the view is the \
                 version {}",
                view.version
            ));
        }
        if view.nodes.groups().len() > 1 {
            return Err("the layer holds more than the group of the commits".to_owned());
        }
        let group = (view.nodes.groups().first().cloned()).unwrap_or_default();
        // What stands after the commits is what they state, folded over
        // what the pages name: a Merk is held to its host by its
        // generation and the node, whatever stands under its prefix
        // now.
        let folded = Self::folded(under, base, &group, &commits)?;
        #[cfg(debug_assertions)]
        Self::fold_held_to_the_view(view, &folded, self.made_every_page);
        // The fold that took the commits one by one says what this one
        // says of the whole group.
        #[cfg(debug_assertions)]
        {
            let folding = self.folding.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(on) = folding.as_ref()
                && !on.void
                && on.last == view.version
                && super::fault::planted_now().is_none()
            {
                debug_assert!(
                    on.folding.hosts() == &folded.hosts,
                    "the fold of the commits one by one has other hosts than the fold of the \
                     group"
                );
            }
        }
        // A host that a commit brought for a tie, and that the pages
        // alone hold, is named by the group and has no entry in the
        // layer. The looks below bring such a node with the way to
        // it, as they bring a host that no commit stated.
        let tied: Vec<Identity> = (stated.named().map(|(identity, _)| identity))
            .filter(|identity| group.get(*identity).is_none())
            .collect();
        for identity in tied {
            stated.unsay(identity);
        }
        // A Merk that a commit made under an element is found in the
        // pages through the record of that element alone: the record
        // names it from here on, also where it has no node and nothing
        // else was written of its host.
        //
        // The same makes a group whole that its commit stated in part:
        // a Merk whose root was stated where the record of its host
        // names none, a Merk that a commit stated anew, whose tree type
        // and place the record of its host has, a Merk of which a
        // commit stated a node and nothing of its host, through which
        // a group reaches its root, a Merk that a move
        // brought under another prefix,
        // whose pages are under the prefix it came from, and a Merk
        // that a clear left, whose flat records are under the
        // generation before. Their hosts name them, and their rows are
        // written under their own prefix and generation: by a walk of
        // the rows that the pages hold of them, which is counted.
        //
        // The hand-over goes over the Merks that the commits of the
        // group touched, as they stand, and over no other Merk of the
        // session: what it costs is by the group.
        //
        // A view holds what stands under a prefix once a commit of the
        // session said something of it there. Of a Merk of the pages
        // that no commit said anything of so, the session has what
        // the pages of the view answered for its prefix, where a
        // commit asked them and they hold a Merk there: so, at first,
        // of every Merk for a session over pages that it did not
        // make, as one that an open made. A touched prefix that no
        // view holds and of which the pages answered nothing is not
        // gone over.
        let of_pages: Vec<(Subtree, Arc<Standing>)> = (touched.iter())
            .filter(|prefix| view.subtrees.stands.get(prefix.as_bytes()).is_none())
            .filter_map(|prefix| Some((*prefix, self.asked(*prefix, view.epoch)??)))
            .collect();
        if let Some(why) = self.unread() {
            return Err(why.to_owned());
        }
        // They come in the order of the touched prefixes.
        let mut from_pages = of_pages.iter().peekable();
        let under_touched: Touched<'_> = (touched.iter())
            .filter_map(|prefix| match view.subtrees.stands.get(prefix.as_bytes()) {
                Some(Some(merk)) => Some((*prefix, merk)),
                Some(None) => None,
                None => {
                    let known = from_pages.next_if(|(known, _)| known == prefix);
                    known.map(|(_, merk)| (*prefix, merk))
                }
            })
            .collect();
        // A Merk that is owed its host is owed it under the prefix
        // that it stands under now: a move may have brought it there
        // since the commit that owes.
        let owed: Vec<Subtree> = {
            let carried = |(_, merk): &&(Subtree, &Arc<Standing>)| {
                owed.iter().any(|(_, of)| *of == Some(merk.generation))
            };
            let carried = under_touched
                .iter()
                .filter(carried)
                .map(|(prefix, _)| *prefix);
            owed.iter()
                .map(|(prefix, _)| *prefix)
                .chain(carried)
                .collect()
        };
        let owed = &owed[..];
        // The check asks of every Merk that the view has, whatever
        // the hand-over makes of it below.
        #[cfg(debug_assertions)]
        Self::walks_every_named_merk(view, &stated, &under_touched);
        // Every look below takes its Merks from here: those that
        // stand, and beside them those that stand no more.
        //
        // A Merk that stands no more is read by nobody, and nothing is
        // brought for it: no way to a node of it that a commit stated
        // alone, no way to the node that hosts it, and no row for a
        // node that its root does not reach. It is named in the node
        // of its host where the Merk of that node is the one it was
        // entered below, and a commit states the node or its page
        // names the Merk as it is.
        // A Merk of which the commits say nothing is as the view has
        // it.
        let stands = |merk: &Standing| match folded.of(merk.generation) {
            Some(stood) => stood == Stood::Stands,
            None => stands_in(view, merk),
        };
        let (walked, left): (Touched<'_>, Touched<'_>) = match planted(Fault::LeftMerkGoneOver) {
            true => (under_touched, Vec::new()),
            false => (under_touched.into_iter()).partition(|(_, merk)| stands(merk)),
        };
        // No commit leaves a Merk under nothing. One that the node of
        // its host names no more is taken out by its commit, which
        // states its drop record, or stands on by an entry of its own
        // ([`Txn::commit`](super::Txn::commit)). Commits that name
        // such a Merk all the same left something unsaid, and nothing
        // is made of them.
        let nothing = |merk: Generation| folded.of(merk) == Some(Stood::Nothing);
        if let Some((prefix, _)) = left.iter().find(|(_, merk)| nothing(merk.generation)) {
            (self.refused_unstated_hosts).fetch_add(1, Ordering::Relaxed);
            return Err(format!(
                "the commits state no node that hosts the Merk under {prefix:?}, no entry of it \
                 and no drop record: it is under nothing"
            ));
        }
        let under_nothing = folded
            .stood
            .iter()
            .find(|(_, stood)| **stood == Stood::Nothing);
        if let Some((merk, _)) = under_nothing {
            (self.refused_unstated_hosts).fetch_add(1, Ordering::Relaxed);
            return Err(format!(
                "the commits state no node that hosts the Merk of the {merk:?}, no entry of it \
                 and no drop record: it is under nothing"
            ));
        }
        // The prefix that the pages have a Merk under which the group
        // drops, with their entry of it: the prefix of its drop
        // record, or, where a move of the group brought it there
        // before the drop, the prefix that it came from, which the
        // commits touched.
        let in_pages = |generation: Generation, prefix: Subtree| {
            let there = |at: Subtree| -> Result<Option<PagesEntry>, String> {
                let names = |entry: &PagesEntry| {
                    (entry.merk.as_ref()).is_some_and(|merk| merk.generation == generation)
                };
                Ok(Base::entry(&**under, at)?.filter(names))
            };
            if let Some(entry) = there(prefix)? {
                return Ok::<_, String>(Some((prefix, entry)));
            }
            if !planted(Fault::DroppedWhereItsRecordSays) {
                for at in touched {
                    if let Some(entry) = there(*at)? {
                        return Ok(Some((*at, entry)));
                    }
                }
            }
            Ok(None)
        };
        // A Merk that the group drops is named by the record of its
        // host in the pages until that record is given without it, or
        // goes. Where the hand-over gives no entry of that node, its
        // page stays as it is and names the Merk: so under a Merk
        // that a drop takes as the pages have it. The drop of such a
        // Merk leaves the group with everything that the commits state
        // of the Merk (`withheld`): the pages hold it on as they held
        // it, and whatever takes the page of its host takes it too.
        //
        // The Merks that the group drops and the pages have, each with
        // the node that hosts it there:
        let mut hosted_below: Vec<(Generation, Identity)> = Vec::new();
        if !planted(Fault::DropBesideTheRecordThatNamesIt) {
            for (generation, prefix) in stated.dropped() {
                let Some(prefix) = prefix else {
                    continue;
                };
                let Some((_, entry)) = in_pages(generation, Subtree::new(prefix))? else {
                    continue;
                };
                let Some(host) = entry.host else {
                    continue;
                };
                if let Some((identity, _)) = Base::find(&**under, host.subtree, &host.key)? {
                    hosted_below.push((generation, identity));
                }
            }
        }
        let withheld: RefCell<BTreeSet<Generation>> = RefCell::default();
        // A Merk whose drop record is withheld: no root of the group
        // leads to it, and every entry of it leaves.
        let under_nothing = |generation: Generation| {
            withheld.borrow().contains(&generation) && !planted(Fault::UnderNothingStays)
        };
        // The generations of which a commit stated a flat row under a
        // prefix that the Merk does not stand under now: a move brought
        // the Merk from there since, and where a second move brought
        // it back, it lies under the prefix that the pages have it
        // under, with a row of it stated elsewhere, whatever stands
        // under that other prefix now. One step for each namespace of
        // which a row was said.
        let mut strays: BTreeSet<Generation> = BTreeSet::new();
        let stood =
            |prefix: &Subtree| matches!(view.subtrees.stands.get(prefix.as_bytes()), Some(Some(_)));
        let unsought = planted(Fault::RowsOfAMoveBackLeft)
            || (planted(Fault::RowsLeftWhereAnotherMerkStands) && touched.iter().all(stood));
        let mut from = (!unsought).then(Vec::new);
        while let Some(key) = from.as_deref().and_then(|from| stated.row_from(from)) {
            let Ok(Row::Record {
                prefix,
                generation,
                key: own,
                ..
            }) = Row::of(key)
            else {
                from = Some([key, &[0]].concat());
                continue;
            };
            let there = match view.subtrees.stands.get(prefix) {
                Some(Some(merk)) => merk.generation == generation || merk.flat == generation,
                Some(None) | None => false,
            };
            if !there {
                strays.insert(generation);
            }
            from = super::over::past(&key[..key.len() - own.len()]);
        }
        let strayed = |merk: &Standing| {
            !strays.is_empty() && (strays.contains(&merk.generation) || strays.contains(&merk.flat))
        };
        // A Merk to make whole, with whether it stands for a reader.
        let mut whole: Vec<(Subtree, Arc<Standing>, bool)> = Vec::new();
        for (stands, merks) in [(true, &walked), (false, &left)] {
            for (prefix, merk) in merks {
                if !lies_under(merk, *prefix) || owed.contains(prefix) || strayed(merk) {
                    whole.push((*prefix, Arc::clone(merk), stands));
                }
            }
        }
        // A Merk that is owed its host and that no view holds is
        // among those as the pages answered for it, where a commit
        // touched its prefix: it is made whole once.
        for prefix in owed {
            if view.subtrees.stands.get(prefix.as_bytes()).is_none()
                && !whole.iter().any(|(known, ..)| known == prefix)
                && let Some(Some(merk)) = self.asked(*prefix, view.epoch)
            {
                whole.push((*prefix, merk, true));
            }
        }
        if let Some(why) = self.unread() {
            return Err(why.to_owned());
        }
        let [hosts_named, merks_rewritten, rows_rewritten, ..] = &self.made_whole;
        // The nodes that the hand-over states as their pages have
        // them, on the way to a host that no commit states.
        let mut brought = Part::default();
        // The rows that the commits stated, by the generation and the
        // column they were stated of, each with the prefix it was
        // stated under.
        let code = |column: Column| match column {
            Column::Data => RowColumn::Data as u8,
            Column::Aux => RowColumn::Aux as u8,
            Column::Roots => RowColumn::Roots as u8,
            Column::Meta => RowColumn::Meta as u8,
        };
        // The Merks that a move brought to another node than the one
        // that the pages have as their host: each with the prefix it
        // stands under, and that node with the position it names the
        // Merk at.
        let mut brought_from: Vec<(Subtree, Generation, Identity, u8)> = Vec::new();
        let mut said: Said = BTreeMap::new();
        if !whole.is_empty() {
            for key in stated.rows() {
                if let Ok(Row::Record {
                    column,
                    prefix,
                    generation,
                    ..
                }) = Row::of(key)
                {
                    let of = (generation.get(), column as u8);
                    let at = (Subtree::new(*prefix), Box::from(key));
                    said.entry(of).or_default().push(at);
                }
            }
        }
        for (prefix, merk, stands) in &whole {
            let (prefix, stands) = (*prefix, *stands);
            if under_nothing(merk.generation) {
                continue;
            }
            // The rows of its namespace that lie elsewhere.
            let mut rewritten = 0;
            for column in [Column::Data, Column::Aux, Column::Roots, Column::Meta] {
                let (from, in_pages) = match column {
                    Column::Data => (merk.generation, merk.pages),
                    Column::Aux | Column::Roots | Column::Meta => (merk.flat, merk.flat_pages),
                };
                // What the commits of the group stated of these rows
                // elsewhere: under the prefix that the Merk stood under
                // before a move, or under the generation before a
                // clear.
                let own = from == merk.generation;
                let stale: Vec<&[u8]> = (said.get(&(from.get(), code(column))).into_iter())
                    .flatten()
                    .filter(|(under, _)| !own || *under != prefix)
                    .map(|(_, key)| &**key)
                    .collect();
                let in_place = own && in_pages.is_none_or(|pages| pages == prefix);
                if in_place && stale.is_empty() {
                    continue;
                }
                for key in stale {
                    stated.unsay_row(key);
                }
                // The rows as the view has them: those of the pages,
                // which go from where they lie, and over them what the
                // layer holds.
                let mut rows: BTreeMap<Vec<u8>, Option<Arc<[u8]>>> = BTreeMap::new();
                if let Some(pages) = in_pages
                    && !in_place
                {
                    let unit = Unit::new(column, pages);
                    for key in Base::flat_keys(&**under, unit, &[], None)? {
                        let value = Base::record(&**under, unit, &key)?;
                        stated.row(&super::over::row_key(unit, from, &key)?, None);
                        rows.insert(key, value.map(|value| Arc::from(value.as_slice())));
                    }
                }
                let head = flat_key(column, from, &[]);
                for (key, value) in view.flat.range(Bound::Included(&head), false) {
                    let Some(own) = key.strip_prefix(&head[..]) else {
                        break;
                    };
                    rows.insert(own.to_vec(), value.clone());
                }
                let unit = Unit::new(column, prefix);
                for (key, value) in rows {
                    let row = super::over::row_key(unit, merk.generation, &key)?;
                    match value {
                        Some(value) => {
                            stated.row(&row, Some(value));
                            rewritten += 1;
                        }
                        // A row that the pages hold under the Merk's
                        // own prefix, and that a commit removed.
                        None if in_place => stated.row(&row, None),
                        None => {}
                    }
                }
            }
            // A Merk that a move brought has its nodes in the pages;
            // one that a clear left has none there, and has rows.
            if rewritten > 0 || (!lies_under(merk, prefix) && merk.pages.is_some()) {
                Counts::add(merks_rewritten);
                rows_rewritten.fetch_add(rewritten, Ordering::Relaxed);
            }
            let Some(host) = &merk.host else {
                if merk.pages.is_some_and(|pages| pages != prefix) {
                    return Err(format!(
                        "the Merk under {prefix:?} is hosted by no element and was moved: its \
                         entry among the namespaces is not written under its new prefix"
                    ));
                }
                continue;
            };
            // What is entered under a prefix stays in the view when a
            // Merk above it leaves, and stands for no reader from then
            // on. Its host was a node of the Merk it was entered below:
            // where another Merk was entered since under the prefix of
            // that one, the node under the key of the host there is no
            // host of it. It is named in no node then, and nothing is
            // said of its root.
            if !stands && !Self::host_is_in_the_merk_above(view, under, merk, host)? {
                continue;
            }
            // The root of the Merk as the view has it, where no commit
            // of the group stated it in a record: what a commit stated
            // by its key, else what the pages name. The newest record
            // of a host states the root that its Merk has then, so one
            // that a commit said is the root.
            if !stated.says_root(merk.generation) {
                let bytes = merk.generation.get().to_be_bytes();
                let root = match (view.subtrees.roots.get(&bytes), merk.pages) {
                    (Some(None), _) | (None, None) => None,
                    (Some(Some(key)), pages) => match view.nodes.noted(merk.generation, key) {
                        Some(Some(identity)) => Some(Root {
                            identity,
                            hint: None,
                            key: key.clone(),
                        }),
                        Some(None) => None,
                        None => match pages {
                            Some(pages) => {
                                let found = Base::find(&**under, pages, key)?;
                                found.map(|(identity, record)| Root {
                                    identity,
                                    hint: record.cell,
                                    key: key.clone(),
                                })
                            }
                            None => None,
                        },
                    },
                    (None, Some(pages)) => {
                        let entry = Base::entry(&**under, pages)?;
                        let named = entry.and_then(|entry| entry.merk);
                        let named = named.filter(|named| named.generation == merk.generation);
                        named.and_then(|named| named.root).map(|root| Root {
                            identity: root.identity,
                            hint: root.place,
                            key: Key::new(b""),
                        })
                    }
                };
                stated.rooted(merk.generation, root);
            }
            // The Merk that the host is in, as the view has it.
            let above = match view.subtrees.stands.get(host.subtree.as_bytes()) {
                Some(above) => (above.as_ref()).map(|above| (above.generation, above.pages)),
                None => {
                    let entry = Base::entry(&**under, host.subtree)?;
                    let named = entry.and_then(|entry| entry.merk);
                    named.map(|named| (named.generation, Some(host.subtree)))
                }
            };
            let Some((above, in_pages)) = above else {
                continue;
            };
            // The node that hosts the Merk: what the layer notes under
            // the key, else the pages' node there; with the place of
            // its record in the pages.
            let found = match (view.nodes.noted(above, &host.key), in_pages) {
                (Some(noted), _) => noted.map(|identity| {
                    let at = group.get(identity).and_then(|entry| match entry {
                        Entry::Record(record) | Entry::Hashes(record) => record.cell,
                        Entry::Removed(_) => None,
                    });
                    (identity, at)
                }),
                (None, None) => None,
                (None, Some(pages)) => {
                    let found = Base::find(&**under, pages, &host.key)?;
                    found.map(|(identity, record)| (identity, record.cell))
                }
            };
            let Some((identity, at)) = found else {
                continue;
            };
            // A host that no commit of the group states has its record
            // in the pages, and that record names what it hosts: under
            // a Merk that a move brought, the hosts are as they were.
            // The layer may hold an entry of such a node that changed
            // nothing, which the group leaves out.
            if !stated.states(identity) {
                let names = match at {
                    Some(at) if !owed.contains(&prefix) => {
                        let hosted = Below::hosted(&**under, identity, at)?;
                        let at = hosted.get(usize::from(host.position));
                        at.is_some_and(|known| known.generation == merk.generation)
                    }
                    Some(_) | None => false,
                };
                if names {
                    continue;
                }
                // Nothing is brought for a Merk that stands no more:
                // nobody reads it, and the way to its host may lead
                // through a Merk that left. It is named in no node
                // then.
                if !stands {
                    continue;
                }
                // The group would hold the host with no record on the
                // way to it: the hand-over states the node as its page
                // has it, and every node on the way to it.
                let way = match planted(Fault::WayNotBrought) {
                    true => Err("the way to it is not stated".to_owned()),
                    false => {
                        let over = (view, under, &group);
                        let to = (host, None);
                        match self.bring_the_way(over, base, &mut stated, &mut brought, to) {
                            Ok(true) => Ok(()),
                            Ok(false) => Err("no node is under the key of the host".to_owned()),
                            Err(why) => Err(why),
                        }
                    }
                };
                if let Err(why) = way {
                    (self.refused_unstated_hosts).fetch_add(1, Ordering::Relaxed);
                    return Err(format!(
                        "the node that hosts the Merk under {prefix:?} is stated by no commit, \
                         and its record in the pages does not name the Merk as it is: {why}"
                    ));
                }
            }
            // Its mark is one that a commit of the session set, or
            // the one that the pages it was read from have.
            let marks = &view.subtrees.unreached;
            let marked = marks.get(&merk.generation.get().to_be_bytes()).is_some();
            let hosted = MerkStated {
                generation: merk.generation,
                tree_type: self.kind_of(&merk.tree_type),
                unlinked: marked || self.marked_by_pages(merk.generation),
            };
            if planted(Fault::MadeMerkUnnamed) {
                continue;
            }
            if let Some(pages) = merk.pages.filter(|pages| *pages != prefix) {
                let entry = Base::entry(&**under, pages)?;
                let names = |entry: &PagesEntry| {
                    let named = entry.merk.as_ref();
                    named.is_some_and(|named| named.generation == merk.generation)
                };
                if let Some(before) = entry.filter(names).and_then(|entry| entry.host)
                    && let Some((was, _)) = Base::find(&**under, before.subtree, &before.key)?
                    && was != identity
                {
                    brought_from.push((prefix, merk.generation, was, before.position));
                }
            }
            stated.hosts(identity, host.position, hosted);
            if merk.pages.is_some() {
                Counts::add(hosts_named);
            }
        }
        // A Merk is named by one node. The node that hosted a Merk
        // before a move names it no more where a commit removed the
        // node, or stated what it hosts without the Merk, or where
        // another Merk is said at the place. A node that no commit
        // states has its record in the pages, which names the Merk,
        // and so has one whose record keeps what its cell hosts.
        for (prefix, generation, was, position) in brought_from {
            let entry = match stated.states(was) {
                true => brought.get(was).or_else(|| group.get(was)),
                false => None,
            };
            let names = match entry {
                None => true,
                Some(Entry::Removed(_)) => false,
                Some(Entry::Record(record) | Entry::Hashes(record)) => match &record.hosts {
                    Hosts::Cell => !stated.hosts_at(was, position),
                    Hosts::These(named) => named.iter().enumerate().any(|(at, named)| {
                        let taken = u8::try_from(at).is_ok_and(|at| stated.hosts_at(was, at));
                        named.generation == generation && !taken
                    }),
                },
            };
            if names {
                (self.refused_unstated_hosts).fetch_add(1, Ordering::Relaxed);
                return Err(format!(
                    "the node that hosted the Merk under {prefix:?} before its move names it \
                     still: no commit states what that node hosts since"
                ));
            }
        }
        // A commit may state a node with nothing over it: one whose
        // value changes and whose hashes do not. Of every Merk that
        // stands, a node that the commits named and that the root does
        // not reach through the entries is given with the way to it,
        // where it is a node of the tree as the view has it.
        if !planted(Fault::WayNotBrought) {
            let mut of_merks: BTreeMap<Generation, Vec<Identity>> = BTreeMap::new();
            for (identity, of) in stated.named() {
                of_merks.entry(of).or_default().push(identity);
            }
            let standing = walked.iter().map(|merk| (merk, true));
            for ((prefix, merk), stands) in standing.chain(left.iter().map(|merk| (merk, false))) {
                let (Some(nodes), Some(pages)) = (of_merks.get(&merk.generation), merk.pages)
                else {
                    continue;
                };
                let entries = (&stated, &group, &brought);
                let root = Self::root_in_view(view, under, entries, merk.generation, pages);
                // Of a Merk that stands no more the root may be found
                // no more: nothing of it is reached then.
                let root = match (root, stands) {
                    (Ok(root), _) => root,
                    (Err(_), false) => None,
                    (Err(why), true) => {
                        return Err(format!(
                            "the nodes that the commits stated of the Merk under {prefix:?} are \
                             not held to its root: {why}"
                        ));
                    }
                };
                if root.is_none() && stands {
                    continue;
                }
                let alone: Vec<(Identity, Key)> = {
                    let entry = |identity| brought.get(identity).or_else(|| group.get(identity));
                    // The layer may hold an entry of a node that
                    // changed nothing, which no commit stated: whoever
                    // is given the group is given no such entry, and
                    // reaches nothing through it.
                    let mut reached = BTreeSet::new();
                    let mut ahead: Vec<Identity> = root.iter().map(|root| root.identity).collect();
                    while let Some(identity) = ahead.pop() {
                        if reached.insert(identity)
                            && stated.states(identity)
                            && let Some(Entry::Record(record) | Entry::Hashes(record)) =
                                entry(identity)
                        {
                            let links = [&record.left, &record.right].into_iter().flatten();
                            ahead.extend(links.filter_map(|link| link.child));
                        }
                    }
                    let alone = nodes.iter().filter(|identity| !reached.contains(identity));
                    // A node that the commits made has no record in a
                    // page, and no way there.
                    let of_pages = alone.filter_map(|identity| match entry(*identity) {
                        Some(Entry::Record(record) | Entry::Hashes(record))
                            if record.cell.is_some() =>
                        {
                            Some((*identity, record.key.clone()))
                        }
                        _ => None,
                    });
                    of_pages.collect()
                };
                for (identity, key) in alone {
                    // Nothing is brought for a Merk that stands no
                    // more: the node leaves the group with its Merk,
                    // and its record in the pages stays as it is.
                    if !stands {
                        stated.unsay(identity);
                        continue;
                    }
                    let to = HostName {
                        subtree: *prefix,
                        key: key.to_vec().into(),
                        position: 0,
                    };
                    let over = (view, under, &group);
                    let to = (&to, Some(identity));
                    self.bring_the_way(over, base, &mut stated, &mut brought, to)?;
                }
            }
        }
        let mut group = group;
        if !brought.is_empty() {
            group.lay(brought);
        }
        // The pages keep a node that no node of its Merk links as a
        // flat row of the data column, and a group holds no entry that
        // no root reaches: the Merks that may hold such a node are
        // looked through. Of every Merk, the root that the pages have
        // is one that the group leaves where a reader finds it.
        let mut gone = Part::default();
        let marks = &view.subtrees.unreached;
        let dropped: Vec<(Generation, Option<Subtree>)> = (stated.dropped())
            .map(|(generation, prefix)| (generation, prefix.map(Subtree::new)))
            .collect();
        let mut named: BTreeMap<Generation, Vec<Identity>> = BTreeMap::new();
        if !marks.is_empty() || !dropped.is_empty() {
            for (identity, of) in stated.named() {
                named.entry(of).or_default().push(identity);
            }
        }
        // A Merk that the group drops leaves with every node, and the
        // drop takes what its root reaches. A node of it that the root
        // does not reach leaves too: its record in the pages is stated
        // removed, and an entry that has no record there is named no
        // more.
        if !planted(Fault::UnlinkedLeftAsEntries) {
            for (generation, prefix) in dropped {
                let (Some(prefix), Some(named)) = (prefix, named.get(&generation)) else {
                    continue;
                };
                let pages = in_pages(generation, prefix)?.map_or(prefix, |(pages, _)| pages);
                let merk = (prefix, generation, Some(pages), named.as_slice(), true);
                self.unlinked_as_rows(under, merk, &group, &mut stated, &mut gone)?;
            }
        }
        // What the commits state of a Merk that stands no more under
        // the drop record of a Merk above it. The drop takes that Merk
        // as the root of its record leads to it: through the entries
        // of the group, by their links and by the roots of the Merks
        // that they host, and from there on as the pages have it. An
        // entry that the root does not reach so leaves: nothing of the
        // group leads to it, and what the pages hold under it stays as
        // it is for the drop. The nodes of the dropped Merks are as
        // the look above left them: a node of one that says what it
        // hosts is given with the way to it, and what it hosts is
        // reached through that way.
        //
        // Then the drops are held to the pages of their hosts: one
        // whose host has no entry left is withheld, what the commits
        // state of its Merk leaves, and the entries are gone through
        // once more without it.
        //
        // The loop gives the Merks that a reached entry hosts, as its
        // last pass has them.
        let led_to: BTreeSet<Generation> = loop {
            // What the commits state of a Merk that no root of the
            // group leads to leaves first.
            let nothing: Vec<Identity> = (stated.named())
                .filter(|(_, of)| under_nothing(*of))
                .map(|(identity, _)| identity)
                .collect();
            for identity in nothing {
                stated.unsay(identity);
            }
            named.retain(|generation, _| !under_nothing(*generation));
            let mut reached = BTreeSet::new();
            // The Merks that the entries which are reached host: the
            // group is given the tree of each.
            let mut given: BTreeSet<Generation> = BTreeSet::new();
            let mut ahead: Vec<Identity> = (stated.dropped())
                .filter(|(generation, _)| !withheld.borrow().contains(generation))
                .filter_map(|(generation, _)| stated.said_root(generation).flatten())
                .map(|root| root.identity)
                .collect();
            while let Some(identity) = ahead.pop() {
                if !reached.insert(identity) || !stated.states(identity) {
                    continue;
                }
                let entry = match planted(Fault::BelowADropByTheGroupAlone) {
                    true => group.get(identity),
                    false => gone.get(identity).or_else(|| group.get(identity)),
                };
                let Some(Entry::Record(record) | Entry::Hashes(record)) = entry else {
                    continue;
                };
                let links = [&record.left, &record.right].into_iter().flatten();
                ahead.extend(links.filter_map(|link| link.child));
                let named: Vec<Generation> = match &record.hosts {
                    Hosts::These(hosted) => hosted.iter().map(|merk| merk.generation).collect(),
                    Hosts::Cell => Vec::new(),
                };
                let hosted: Vec<Generation> =
                    (named.into_iter().chain(stated.hosted_beside(identity))).collect();
                let roots = (hosted.iter()).filter_map(|merk| stated.said_root(*merk).flatten());
                ahead.extend(roots.map(|root| root.identity));
                given.extend(hosted);
            }
            let below_a_drop = |of: Generation| match folded.of(of) {
                Some(Stood::Under(by)) => by != of && !planted(Fault::UnreachedBelowADropStays),
                Some(Stood::Stands | Stood::Nothing) | None => false,
            };
            // A Merk that an entry which is reached hosts leaves as
            // the group states it: the record of its host is given, and
            // names the root that the Merk has now. A node of it that
            // this root does not reach, and that the pages have as a
            // record, is under no root that the drop takes. Its record
            // is stated removed with what hangs under it there, as
            // that of a node of a Merk that the group drops is. The
            // layer may hold no entry of the Merk any more: the commit
            // that dropped the tree above took them, and what an
            // earlier commit of the group stated of its root stands.
            if !planted(Fault::UnreachedOfAHostedMerkLeft) {
                let hosted: Vec<Generation> =
                    (given.iter().copied().filter(|of| below_a_drop(*of))).collect();
                for generation in hosted {
                    let Some((pages, _)) = in_pages(generation, base)? else {
                        continue;
                    };
                    let nodes = named.get(&generation).map_or(&[][..], Vec::as_slice);
                    let merk = (pages, generation, Some(pages), nodes, true);
                    self.unlinked_as_rows(under, merk, &group, &mut stated, &mut gone)?;
                }
            }
            // The entry of a node that is removed is linked by nothing.
            // It stays where an entry that is reached hosts its Merk:
            // the record of that host names the root that the Merk has
            // now, and a record that the pages keep of the removed
            // node would name what hangs under the new root as well.
            let removed_of_given = |identity: Identity, of: Generation| {
                let entry = gone.get(identity).or_else(|| group.get(identity));
                given.contains(&of)
                    && matches!(entry, Some(Entry::Removed(_)))
                    && !planted(Fault::RemovedBelowADropLeaves)
            };
            let leaving: Vec<Identity> = (stated.named())
                .filter(|(identity, of)| {
                    below_a_drop(*of)
                        && !reached.contains(identity)
                        && !removed_of_given(*identity, *of)
                })
                .map(|(identity, _)| identity)
                .collect();
            // The looks below go over what stays.
            for identity in &leaving {
                stated.unsay(*identity);
            }
            for nodes in named.values_mut() {
                nodes.retain(|identity| !leaving.contains(identity));
            }
            let beside: Vec<Generation> = (hosted_below.iter())
                .filter(|(merk, host)| !withheld.borrow().contains(merk) && !stated.states(*host))
                .map(|(merk, _)| *merk)
                .collect();
            if beside.is_empty() {
                break given;
            }
            withheld.borrow_mut().extend(beside);
        };
        for (prefix, merk) in &walked {
            let prefix = *prefix;
            let marked = marks.get(&merk.generation.get().to_be_bytes()).is_some();
            if marked && !planted(Fault::UnlinkedLeftAsEntries) {
                let named = named.get(&merk.generation).map_or(&[][..], Vec::as_slice);
                let merk = (prefix, merk.generation, merk.pages, named, false);
                self.unlinked_as_rows(under, merk, &group, &mut stated, &mut gone)?;
            }
            if !planted(Fault::RootOfThePagesLeft) {
                Self::keeps_the_root_of_the_pages(under, prefix, merk, (&group, &gone), &stated)?;
            }
        }
        // A Merk that stands no more leaves with every node, as one
        // that the group drops: of a node that its root does not reach
        // no row is stated. So of a Merk that the group leads to: by
        // its own drop record, or through an entry that is reached and
        // hosts it. A Merk that nothing of the group leads to is taken
        // as the pages have it, through the record that the pages keep
        // of its host: what the commits stated of it left above, and
        // nothing is stated of it here. A record of it that this look
        // stated removed would be one that the page of its host names.
        if !planted(Fault::UnlinkedLeftAsEntries) {
            let dropped: BTreeSet<Generation> = (stated.dropped())
                .map(|(generation, _)| generation)
                .collect();
            for (prefix, merk) in &left {
                let marked = marks.get(&merk.generation.get().to_be_bytes()).is_some();
                let led = dropped.contains(&merk.generation)
                    || led_to.contains(&merk.generation)
                    || planted(Fault::LeftMerkLookedThroughAsThePagesTakeIt);
                if let (true, Some(named)) = (marked && led, named.get(&merk.generation)) {
                    let merk = (*prefix, merk.generation, merk.pages, named.as_slice(), true);
                    self.unlinked_as_rows(under, merk, &group, &mut stated, &mut gone)?;
                }
            }
        }
        if !gone.is_empty() {
            group.lay(gone);
        }
        // What the commits state of a Merk that stands no more with no
        // drop record over it: every entry and every row of it leaves.
        {
            let leaving: Vec<Identity> = (stated.named())
                .filter(|(_, of)| under_nothing(*of))
                .map(|(identity, _)| identity)
                .collect();
            for identity in leaving {
                stated.unsay(identity);
            }
            let rows: Vec<Box<[u8]>> = (stated.rows())
                .filter(|key| match Row::of(key) {
                    Ok(Row::Record { generation, .. }) => under_nothing(generation),
                    _ => false,
                })
                .map(Box::from)
                .collect();
            for key in rows {
                stated.unsay_row(&key);
            }
            for generation in withheld.borrow().iter() {
                stated.undrop(*generation);
            }
        }
        if cfg!(debug_assertions) {
            looked.take(view, &stated, touched);
            looked.standing = (folded.nodes.iter())
                .filter(|(_, (merk, _))| folded.of(*merk) == Some(Stood::Stands))
                .map(|(node, _)| *node)
                .collect();
        }
        let given = stated
            .seal(&group, &**under)
            .map_err(|error| error.to_string())?;
        let counter = given.counter();
        Ok((make(&given)?, counter))
    }

    /// Whether the Merk that the view has under the prefix of `host`,
    /// the host of `merk`, is the Merk that `merk` was entered below,
    /// by its name. Where the view and the pages have none there, the
    /// answer is yes: nothing else took its place.
    fn host_is_in_the_merk_above(
        view: &View,
        under: &Arc<dyn Epoch>,
        merk: &Standing,
        host: &HostName,
    ) -> Result<bool, String> {
        if planted(Fault::LeftMerkHandedOver) {
            return Ok(true);
        }
        let there = match view.subtrees.stands.get(host.subtree.as_bytes()) {
            Some(there) => there.as_ref().map(|there| there.name),
            None => {
                let entry = Base::entry(&**under, host.subtree)?;
                let named = entry.and_then(|entry| entry.merk);
                named.map(|named| Name::Pages(named.generation.get()))
            }
        };
        Ok(there.is_none_or(|there| merk.above.last() == Some(&there)))
    }

    /// States as flat rows the nodes of the Merk `merk`, which stands
    /// under `prefix` and may hold a record that its tree does not
    /// reach, that its root does not reach after the commits of the
    /// group: the pages keep such a node as a flat row of the data
    /// column, with the bytes that the maker of the tree keeps under
    /// its key ([`Base::unlinked`]), and a group holds no entry that no
    /// root reaches.
    ///
    /// The root is the one that the group states, else the one that the
    /// pages have. What it reaches is followed through the entries of
    /// the group; a record of the pages that a reached entry links is
    /// reached with all that hangs under it there. The nodes that are
    /// not reached are the entries of the group that nothing reached
    /// links; the root of the pages, where the root of the group is
    /// another and does not link it; and a record of the pages that an
    /// entry of the group linked in the pages and links no more, where
    /// nothing reached links it and the group does not say that it is
    /// removed. Each of them is stated as a row with what hangs under
    /// it; its record in the pages is stated removed (`gone`), and an
    /// entry that has no record there is named no more.
    ///
    /// The group is what the commits state. An entry of the layer that
    /// the group does not state is given to nobody: one of a node that
    /// its transaction wrote as it was, and one of which the looks
    /// before took the statement back, as they do of an entry that no
    /// root reaches in a Merk that stands no more. Such a node is a
    /// record of the pages here, whatever the layer holds of it.
    ///
    /// A change set that is tight states every node that leaves its
    /// tree as removed, and lets go of none. So the Merks that are
    /// looked through are those with the mark, and a transaction reads
    /// a flat row under the key of a node in such a Merk
    /// ([`Txn::keeps_flat_under`]).
    ///
    /// With `leaves` the Merk is one that the group drops, whose pages
    /// are under `pages`: no row is stated of a node that its root does
    /// not reach, which leaves with the Merk.
    fn unlinked_as_rows(
        &self,
        under: &Arc<dyn Epoch>,
        (prefix, generation, pages, named, leaves): Unlinked<'_>,
        group: &Group,
        stated: &mut Stated,
        gone: &mut Part,
    ) -> Result<(), String> {
        let said = stated
            .said_root(generation)
            .map(|root| root.map(|root| root.identity));
        if named.is_empty() && said.is_none() {
            return Ok(());
        }
        // The root of the Merk in the pages, with its key.
        let below = match pages {
            Some(pages) => {
                let entry = Base::entry(&**under, pages)?;
                entry.and_then(|entry| {
                    let merk = entry.merk.filter(|merk| merk.generation == generation)?;
                    Some((pages, merk.root?.identity, entry.root_key?))
                })
            }
            None => None,
        };
        let root = match said {
            Some(root) => root,
            None => below.as_ref().map(|(_, identity, _)| *identity),
        };
        let record_of = |identity: Identity| match group.get(identity) {
            Some(Entry::Record(record) | Entry::Hashes(record)) => Some(record),
            Some(Entry::Removed(_)) | None => None,
        };
        // What the root reaches through the entries of the group that
        // the commits stated.
        let mut reached = BTreeSet::new();
        let mut ahead: Vec<Identity> = root.into_iter().collect();
        while let Some(identity) = ahead.pop() {
            if reached.insert(identity)
                && stated.states(identity)
                && let Some(record) = record_of(identity)
            {
                let links = [&record.left, &record.right].into_iter().flatten();
                ahead.extend(links.filter_map(|link| link.child));
            }
        }
        // A node that the group does not state is as the pages have
        // it, whatever the layer holds of it. A change set that is not
        // tight can put a node as it was and leave it with nothing
        // over it, as a storage batch does that keeps a put over a
        // later delete of its key: no commit states a node that is
        // put as it was, and the layer holds its entry. And a node is
        // left with nothing over it in a Merk that a later commit of
        // the group takes with a tree above: its statement was taken
        // back above, the record of its host is given with the root
        // that the Merk has now, and the node is under no root that
        // the drop takes.
        let of_the_pages = |identity: Identity| match planted(Fault::UnlinkedAsItWasLeft) {
            true => group.get(identity).is_none(),
            false => !stated.states(identity),
        };
        // The nodes that it does not reach, each by its identity, with
        // its key.
        let mut loose: Vec<(Identity, Key)> = Vec::new();
        for identity in named {
            if !reached.contains(identity)
                && let Some(record) = record_of(*identity)
            {
                loose.push((*identity, record.key.clone()));
            }
        }
        if let Some((pages, identity, key)) = &below {
            if !reached.contains(identity) && of_the_pages(*identity) {
                loose.push((*identity, Key::new(key)));
            }
            // What an entry of the group linked in the pages and links
            // no more.
            for identity in named.iter().copied() {
                let key = match group.get(identity) {
                    Some(Entry::Record(record) | Entry::Hashes(record)) => record.key.clone(),
                    Some(Entry::Removed(gone)) => gone.0.clone(),
                    None => continue,
                };
                let Some((found, before)) = Base::find(&**under, *pages, &key)? else {
                    continue;
                };
                if found != identity {
                    continue;
                }
                for link in [&before.left, &before.right].into_iter().flatten() {
                    if let Some(child) = link.child
                        && !reached.contains(&child)
                        && of_the_pages(child)
                    {
                        loose.push((child, link.key.clone()));
                    }
                }
            }
        }
        if loose.is_empty() {
            return Ok(());
        }
        let unit = Unit::data(prefix);
        let mut seen = BTreeSet::new();
        while let Some((identity, key)) = loose.pop() {
            // The node: its entry in the group, asked by its identity,
            // else its record in the pages, which is found by its key
            // and held to that identity.
            let entry = group.get(identity);
            // Whether the layer has a record of the node that says
            // what the node hosts.
            let says = matches!(
                entry,
                Some(Entry::Record(record) | Entry::Hashes(record))
                    if matches!(record.hosts, Hosts::These(_))
            );
            let (record, at) = match entry {
                Some(Entry::Removed(_)) => continue,
                Some(Entry::Record(record) | Entry::Hashes(record)) => {
                    let at = Below::moved(&**under, identity).or(record.cell);
                    (lignin_tree::layer::Record::clone(record), at)
                }
                None => {
                    let Some((pages, ..)) = &below else {
                        continue;
                    };
                    let Some((found, record)) = Base::find(&**under, *pages, &key)? else {
                        continue;
                    };
                    if found != identity {
                        continue;
                    }
                    let at = record.cell;
                    (record, at)
                }
            };
            if reached.contains(&identity) || !seen.insert(identity) {
                continue;
            }
            // The entry is what is stated of the node. One that the
            // group does not state says what the page says: a page
            // keeps the feature, the links and the value of a node, and
            // its two hashes are made from the value.
            #[cfg(debug_assertions)]
            if let (true, Some((pages, ..))) = (
                entry.is_some() && !leaves && !stated.states(identity),
                &below,
            ) {
                let page = Base::find(&**under, *pages, &record.key)?;
                let page = page.filter(|(found, _)| *found == identity);
                let same = match page {
                    Some((_, page)) => {
                        let side = |link: &Option<Link>| {
                            (link.as_ref()).map(|link| (link.key.clone(), link.side.clone()))
                        };
                        let stated = match &record.value {
                            Value::Cell => true,
                            Value::Bytes(bytes) => {
                                let at = Handle {
                                    identity,
                                    place: page.cell,
                                };
                                Base::value(&**under, *pages, &record.key, at)? == **bytes
                            }
                        };
                        stated
                            && page.feature == record.feature
                            && page.value_len == record.value_len
                            && side(&page.left) == side(&record.left)
                            && side(&page.right) == side(&record.right)
                    }
                    None => false,
                };
                debug_assert!(
                    same,
                    "the layer holds an entry of the node under {:?} in {prefix:?} that the group \
                     does not state, and it is not as the page has the node",
                    record.key
                );
            }
            let hangs = [&record.left, &record.right].into_iter().flatten();
            let hangs =
                hangs.filter(|link| link.child.is_none_or(|child| !reached.contains(&child)));
            if leaves {
                // A node that a commit stated with nothing over it is
                // a node of the tree still: the drop takes it through
                // the records of the pages, and it is named no more.
                // The way starts at the root that the drop record
                // states: a node of the pages, or one that a commit
                // made the root, over the root of the pages.
                let on_its_way = match (at, &below, said.flatten()) {
                    (Some(_), Some((pages, of_pages, key)), Some(root)) => {
                        let stated_key = match record_of(root) {
                            Some(stated) if !planted(Fault::WayFromTheRootOfThePagesAlone) => {
                                Some(stated.key.clone())
                            }
                            _ => (*of_pages == root).then(|| Key::new(key)),
                        };
                        stated_key.and_then(|key| {
                            let root = Root {
                                identity: root,
                                hint: None,
                                key,
                            };
                            let entries = (group, &*gone);
                            let way = self.way_in_view(under, entries, *pages, &root, &record.key);
                            let way = way.ok().filter(|(_, found)| *found == Some(identity));
                            way.map(|(way, _)| way)
                        })
                    }
                    _ => None,
                };
                let hangs_on = on_its_way.is_some();
                match (at, on_its_way) {
                    // One whose record says what it hosts is given, with
                    // the way to it as the pages have it: the record of
                    // its page may name a Merk that the node hosts no
                    // more, which a drop record of its own takes.
                    (_, Some(way)) if says && !planted(Fault::HostOfADroppedMerkAsItsPage) => {
                        for (node, read) in way {
                            if let Some(read) = read {
                                gone.put(node, Entry::Hashes(read));
                            }
                            if !stated.states(node) {
                                stated.node(node, generation);
                            }
                        }
                    }
                    (_, Some(_)) | (None, _) => stated.unsay(identity),
                    (Some(place), None) => {
                        let removed = (record.key.clone(), Some(place));
                        gone.put(identity, Entry::Removed(Arc::new(removed)));
                        stated.node(identity, generation);
                    }
                }
                if !hangs_on {
                    for link in hangs {
                        loose.push((self.followed(link, prefix)?, link.key.clone()));
                    }
                }
                continue;
            }
            let hosts = match (&record.hosts, at) {
                (Hosts::These(merks), _) => !merks.is_empty(),
                (Hosts::Cell, Some(at)) => !Below::hosted(&**under, identity, at)?.is_empty(),
                (Hosts::Cell, None) => false,
            };
            if hosts {
                return Err(format!(
                    "the Merk under {prefix:?} holds a record that no node links, and that record or one under it hosts a Merk: the pages keep no such record as a flat row"
                ));
            }
            let value = match (&record.value, pages, at) {
                (Value::Bytes(bytes), ..) => bytes.to_vec(),
                (Value::Cell, Some(pages), Some(place)) => {
                    let at = Handle {
                        identity,
                        place: Some(place),
                    };
                    Base::value(&**under, pages, &record.key, at)?
                }
                (Value::Cell, ..) => {
                    return Err(format!(
                        "the Merk under {prefix:?} holds a record that no node links, and the value of that record or of one under it is its page's while it has no place in the pages"
                    ));
                }
            };
            let row = super::over::row_key(unit, generation, &record.key)?;
            let bytes = Base::unlinked(&**under, &record, &value)?;
            stated.row(&row, Some(Arc::from(bytes)));
            match at {
                Some(place) => {
                    let removed = (record.key.clone(), Some(place));
                    gone.put(identity, Entry::Removed(Arc::new(removed)));
                    stated.node(identity, generation);
                }
                None => stated.unsay(identity),
            }
            Counts::add(&self.made_whole[3]);
            for link in hangs {
                loose.push((self.followed(link, prefix)?, link.key.clone()));
            }
        }
        Ok(())
    }

    /// The root of the Merk `merk`, whose pages are under `pages`, as
    /// the view has it: what a commit of the group stated, else what an
    /// earlier one did by its key, else what the pages name. It is
    /// given with its key. A group names a root by its identity alone.
    /// A root that a commit made or wrote has its key in its entry
    /// (`brought` and `group`). One that no commit wrote is a node of
    /// the pages: the node under the key that the view has of the
    /// Merk's root, where a commit moved the root to it and wrote
    /// nothing of it, else the root that the pages have.
    fn root_in_view(
        view: &View,
        under: &Arc<dyn Epoch>,
        (stated, group, brought): (&Stated, &Group, &Part),
        merk: Generation,
        pages: Subtree,
    ) -> Result<Option<Root>, String> {
        let entered = || -> Result<Option<(Handle, Vec<u8>)>, String> {
            let entry = Base::entry(&**under, pages)?;
            Ok(entry.and_then(|entry| {
                let named = entry.merk.filter(|named| named.generation == merk)?;
                Some((named.root?, entry.root_key?))
            }))
        };
        let root = match stated.said_root(merk) {
            Some(said) => said.cloned(),
            None => match view.subtrees.roots.get(&merk.get().to_be_bytes()) {
                Some(None) => None,
                Some(Some(key)) => match view.nodes.noted(merk, key) {
                    Some(Some(identity)) => Some(Root {
                        identity,
                        hint: None,
                        key: key.clone(),
                    }),
                    Some(None) => None,
                    None => {
                        let found = Base::find(&**under, pages, key)?;
                        found.map(|(identity, record)| Root {
                            identity,
                            hint: record.cell,
                            key: key.clone(),
                        })
                    }
                },
                None => entered()?.map(|(root, key)| Root {
                    identity: root.identity,
                    hint: root.place,
                    key: Key::new(&key),
                }),
            },
        };
        match root {
            Some(root) if root.key.is_empty() => {
                let entry = match planted(Fault::RootKeyOfThePagesAlone) {
                    true => None,
                    false => (brought.get(root.identity)).or_else(|| group.get(root.identity)),
                };
                if let Some(Entry::Record(record) | Entry::Hashes(record)) = entry {
                    return Ok(Some(Root {
                        key: record.key.clone(),
                        ..root
                    }));
                }
                // The key that the commits stated of the root, where
                // the node under it in the pages is this one.
                if !planted(Fault::RootKeyOfThePagesAlone)
                    && let Some(Some(key)) = view.subtrees.roots.get(&merk.get().to_be_bytes())
                    && view.nodes.noted(merk, key).is_none()
                    && let Some((found, _)) = Base::find(&**under, pages, key)?
                    && found == root.identity
                {
                    return Ok(Some(Root {
                        key: key.clone(),
                        ..root
                    }));
                }
                match entered()? {
                    Some((handle, key)) if handle.identity == root.identity => Ok(Some(Root {
                        key: Key::new(&key),
                        ..root
                    })),
                    _ => Err("the key of its root is not known".to_owned()),
                }
            }
            root => Ok(root),
        }
    }

    /// The nodes on the way from the root `root` of the Merk whose
    /// pages are under `pages` to the node under `key`, as the view has
    /// the tree: each with the record of its page where no entry of the
    /// layer has it, and the node under the key at its end, or `None`
    /// where the tree has no node under the key.
    ///
    /// A link that names no node is followed by its key into no page:
    /// it is refused by name and counted ([`Self::followed`]).
    #[allow(clippy::type_complexity)]
    fn way_in_view(
        &self,
        under: &Arc<dyn Epoch>,
        (group, brought): (&Group, &Part),
        pages: Subtree,
        root: &Root,
        key: &[u8],
    ) -> Result<
        (
            Vec<(Identity, Option<Arc<lignin_tree::layer::Record>>)>,
            Option<Identity>,
        ),
        String,
    > {
        let mut way = Vec::new();
        let mut at = (root.identity, root.hint, root.key.clone());
        let identity = loop {
            let (identity, place, at_key) = at;
            let known = brought.get(identity).or_else(|| group.get(identity));
            let (record, read) = match known {
                Some(Entry::Record(record) | Entry::Hashes(record)) => (Arc::clone(record), false),
                Some(Entry::Removed(_)) => return Err("a node on it is removed".to_owned()),
                None => {
                    let read = match place {
                        Some(_) => {
                            Base::node(&**under, pages, &at_key, Handle { identity, place })?
                        }
                        None => None,
                    };
                    let record = match read {
                        Some(record) => record,
                        None => match Base::find(&**under, pages, &at_key)? {
                            Some((found, record)) if found == identity => record,
                            _ => return Err("a node on it is not read".to_owned()),
                        },
                    };
                    (Arc::new(record), true)
                }
            };
            way.push((identity, read.then(|| Arc::clone(&record))));
            let link = match key.cmp(&*record.key) {
                std::cmp::Ordering::Equal => break Some(identity),
                std::cmp::Ordering::Less => &record.left,
                std::cmp::Ordering::Greater => &record.right,
            };
            let Some(link) = link else {
                break None;
            };
            at = (self.followed(link, pages)?, link.hint, link.key.clone());
        };
        Ok((way, identity))
    }

    /// States every node on the way to the node under the key of `to`,
    /// from the root of its Merk, as its page has it, where no commit of
    /// the group states it: a group holds no entry that no root reaches.
    /// The node at the end is one that the hand-over is to name a Merk
    /// in the record of, which is stated so too, or one that a commit
    /// stated with nothing over it (`wanted`): one whose value changes
    /// and whose hashes do not.
    ///
    /// The root of a Merk is reached through the node that hosts the
    /// Merk, so the same is done for that node, with what it hosts
    /// said, and on until a host is one that a commit stated, whose
    /// commit stated the way above it, or the Merk is the base Merk,
    /// which is among the roots of every group.
    ///
    /// A node that is stated so is given with the hashes and the links
    /// of its page: nothing of it changes but what a host among them
    /// hosts. `false` where the node `wanted` is not the one that the
    /// way under its key leads to: nothing is stated then.
    fn bring_the_way(
        &self,
        (view, under, group): (&View, &Arc<dyn Epoch>, &Group),
        base: Subtree,
        stated: &mut Stated,
        brought: &mut Part,
        (to, wanted): (&HostName, Option<Identity>),
    ) -> Result<bool, String> {
        let lost = |subtree: Subtree, why: &str| {
            format!("the way to it through the Merk under {subtree:?} is not found, {why}")
        };
        let marks = &view.subtrees.unreached;
        // The Merk that the node at the end of the way hosts, where the
        // hand-over says it here: none for the first, which the caller
        // names.
        let mut below: Option<(u8, MerkStated, Root)> = None;
        let mut wanted = wanted;
        let mut to = to.clone();
        loop {
            let subtree = to.subtree;
            let stands = view.subtrees.stands.get(subtree.as_bytes());
            let (merk, pages, above, kind, in_pages) = match stands {
                Some(Some(merk)) => {
                    let kind = self.kind_of(&merk.tree_type);
                    let marked = self.marked_by_pages(merk.generation);
                    (merk.generation, merk.pages, merk.host.clone(), kind, marked)
                }
                Some(None) => return Err(lost(subtree, "nothing stands under the prefix")),
                None => {
                    let entry = Base::entry(&**under, subtree)?;
                    let named = entry.as_ref().and_then(|entry| entry.merk.as_ref());
                    let Some(named) = named else {
                        return Err(lost(subtree, "the pages have no Merk under the prefix"));
                    };
                    let entry = entry.as_ref().expect("an entry with a Merk");
                    let kind = self.kind_of(&entry.tree_type);
                    let host = entry.host.clone();
                    (named.generation, Some(subtree), host, kind, named.unlinked)
                }
            };
            let Some(pages) = pages else {
                return Err(lost(subtree, "no page has its nodes"));
            };
            let root = Self::root_in_view(view, under, (stated, group, brought), merk, pages);
            let root = root.map_err(|why| lost(subtree, &why))?;
            let Some(root) = root else {
                return Err(lost(subtree, "the Merk has no node"));
            };
            let entries = (group, &*brought);
            let way = self.way_in_view(under, entries, pages, &root, &to.key);
            let (way, identity) = way.map_err(|why| lost(subtree, &why))?;
            // The node that is asked for is under its key no more: it
            // is no node of the tree, and nothing is stated.
            let first = below.is_none();
            let identity = match (identity, wanted.take()) {
                (Some(identity), None) => identity,
                (Some(identity), Some(wanted)) if identity == wanted => identity,
                (_, Some(_)) => return Ok(false),
                (None, None) if first => return Ok(false),
                (None, None) => return Err(lost(subtree, "no node is under the key of the host")),
            };
            let stated_before = stated.states(identity);
            for (node, read) in way {
                if let Some(record) = read {
                    brought.put(node, Entry::Hashes(record));
                }
                if !stated.states(node) {
                    stated.node(node, merk);
                    Counts::add(&self.made_whole[4]);
                }
            }
            if let Some((position, hosted, root)) = below.take() {
                if !stated.says_root(hosted.generation) {
                    stated.rooted(hosted.generation, Some(root));
                }
                stated.hosts(identity, position, hosted);
                // The way above a host that a commit stated is stated.
                if stated_before {
                    return Ok(true);
                }
            }
            if subtree == base {
                return Ok(true);
            }
            let Some(above) = above else {
                return Err(lost(
                    subtree,
                    "no element hosts it and it is not the base Merk",
                ));
            };
            let hosted = MerkStated {
                generation: merk,
                tree_type: kind,
                unlinked: in_pages || marks.get(&merk.get().to_be_bytes()).is_some(),
            };
            below = Some((above.position, hosted, root));
            to = above;
        }
    }

    /// Refuses a group that would leave the root which the pages have
    /// of the Merk `merk`, under `prefix`, as a record that no node
    /// links: the group states another root of the Merk, and that root
    /// does not link the root of the pages through the entries of the
    /// group, which the group neither removes nor states as a flat
    /// record (`gone` holds what [`Self::unlinked_as_rows`] stated so).
    /// No record of the pages links their root, so the node that links
    /// it is one that a commit wrote. A node on the way down to that
    /// node which no commit wrote is an entry all the same when this is
    /// asked: the hand-over stated it before, with the way to the node
    /// under it.
    ///
    /// A change set that is tight removes the root where it does not
    /// keep it in the tree, and a Merk whose change sets are not tight
    /// has its records that no node links stated as flat records. This
    /// holds a hand-over to that whatever was applied: such a record
    /// would be lost to every reader, and nothing would say so.
    fn keeps_the_root_of_the_pages(
        under: &Arc<dyn Epoch>,
        prefix: Subtree,
        merk: &Standing,
        (group, gone): (&Group, &Part),
        stated: &Stated,
    ) -> Result<(), String> {
        let Some(said) = stated.said_root(merk.generation) else {
            return Ok(());
        };
        let Some(pages) = merk.pages else {
            return Ok(());
        };
        let entry = Base::entry(&**under, pages)?;
        let before = entry.and_then(|entry| {
            let named = entry
                .merk
                .filter(|named| named.generation == merk.generation)?;
            Some((named.root?.identity, entry.root_key?))
        });
        let Some((before, key)) = before else {
            return Ok(());
        };
        let leaves = |entry: Option<&Entry>| matches!(entry, Some(Entry::Removed(_)));
        if leaves(gone.get(before)) || leaves(group.get(before)) {
            return Ok(());
        }
        let mut seen = BTreeSet::new();
        let mut ahead: Vec<Identity> = said.map(|root| root.identity).into_iter().collect();
        while let Some(identity) = ahead.pop() {
            if identity == before {
                return Ok(());
            }
            if seen.insert(identity)
                && let Some(Entry::Record(record) | Entry::Hashes(record)) = group.get(identity)
            {
                for link in [&record.left, &record.right].into_iter().flatten() {
                    match link.child {
                        Some(child) => ahead.push(child),
                        None if *link.key == *key => return Ok(()),
                        None => {}
                    }
                }
            }
        }
        Err(format!(
            "the Merk under {prefix:?} is stated with a root that does not link the root it has \
             in the pages, which is neither removed nor stated as a flat record: a record that \
             no node links would be left in a page"
        ))
    }

    /// The session, told the byte that stands for no tree type: pages
    /// that name a Merk by its generation keep one byte of a tree type,
    /// and a subtree that is entered with no bytes has this one there.
    /// The pages give it back as no bytes
    /// ([`MemPages::naming_no_tree_type`](super::MemPages::naming_no_tree_type)).
    /// A tree type that begins with the byte is refused.
    #[must_use]
    pub const fn with_no_tree_type(mut self, byte: u8) -> Self {
        self.no_tree_type = Some(byte);
        self
    }

    /// The one byte that names the tree type `tree_type` in a group of
    /// the log and in a page: its first, and for no bytes the byte that
    /// the session was told, or zero where it was told none.
    pub(super) fn kind_of(&self, tree_type: &[u8]) -> u8 {
        match tree_type.first() {
            Some(first) => *first,
            None => self.no_tree_type.unwrap_or(0),
        }
    }

    /// The session, told what its caller knows of the tree types: the
    /// pages keep one byte of a tree type, and the parameter of a type
    /// that has one is read from the element that hosts the tree
    /// ([`MemPages::with_tree_types`](super::MemPages::with_tree_types)).
    /// A subtree with such a type that no element hosts is refused at
    /// its enter.
    #[must_use]
    pub fn with_tree_types(mut self, types: Arc<dyn TreeTypes>) -> Self {
        self.types = Some(types);
        self
    }

    /// Whether a subtree can be entered with `tree_type` over pages
    /// that keep one byte of it; `hosted` says whether an element hosts
    /// it.
    pub(super) fn takes(
        &self,
        subtree: Subtree,
        tree_type: &[u8],
        hosted: bool,
    ) -> Result<(), WriterError> {
        let has_parameter = |kind: &u8| {
            let types = self.types.as_ref();
            types.is_some_and(|types| types.has_parameter(*kind))
        };
        if !hosted && tree_type.first().is_some_and(has_parameter) {
            return Err(WriterError::TreeType(format!(
                "the subtree under {subtree:?} has a tree type that has a parameter, and no \
                 element hosts it"
            )));
        }
        match (tree_type.first(), self.no_tree_type) {
            (None, None) => Err(WriterError::TreeType(format!(
                "the subtree under {subtree:?} is entered with no tree type, and the session \
                 was told no byte that stands for none"
            ))),
            (Some(first), Some(none)) if *first == none => Err(WriterError::TreeType(format!(
                "the subtree under {subtree:?} is entered with a tree type that begins with \
                 the byte {none:#04x}, which stands for none"
            ))),
            (Some(_), _) | (None, Some(_)) => Ok(()),
        }
    }

    /// How many bytes the groups of the commits since the last
    /// hand-over are.
    pub fn outstanding_bytes(&self) -> usize {
        let outstanding = self
            .outstanding
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        outstanding.bytes.len()
    }

    /// How many hand-overs were refused because the node that hosts a
    /// Merk was stated by no commit of the group, and its record in the
    /// pages did not name the Merk as it is, because the node that
    /// hosted a Merk before a move named it still, or because the
    /// commits name a Merk and state no node that hosts it, no entry
    /// of it and no drop record.
    pub fn refused_unstated_hosts(&self) -> u64 {
        self.refused_unstated_hosts.load(Ordering::Relaxed)
    }

    /// How much the session holds of what grows while it runs.
    pub fn holds(&self) -> Holds {
        let view = self.view();
        let known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        Holds {
            stands: view.subtrees.stands.len(),
            gone: view.subtrees.gone.len(),
            roots: view.subtrees.roots.len(),
            unreached: view.subtrees.unreached.len(),
            prefixes: known.len(),
            answers: known.values().map(|known| known.pages.len()).sum(),
            touched: (self.touched.lock())
                .unwrap_or_else(PoisonError::into_inner)
                .len(),
            marked_by_pages: (self.marked_by_pages.lock())
                .unwrap_or_else(PoisonError::into_inner)
                .merks
                .len(),
        }
    }

    /// How many transactions were refused at their commit because they
    /// held nodes over more hand-overs than they had the pages of.
    pub fn refused_over_hand_overs(&self) -> u64 {
        self.refused_over_hand_overs.load(Ordering::Relaxed)
    }

    /// How many transactions were refused at their commit for a Merk
    /// that no element hosts and that is not the base Merk: one that a
    /// move would leave under another prefix than the pages have it
    /// under, one above which a tree is dropped or cleared before the
    /// pages have it so, and one that a node is written into behind
    /// its hand-over.
    pub fn refused_with_no_host(&self) -> u64 {
        self.refused_with_no_host.load(Ordering::Relaxed)
    }

    /// How many records the commits stated that name a Merk under an
    /// element which is no tree, at the place 0: a subtree that was
    /// entered under what is no tree. Pages that are made of such a
    /// record are not in the frozen form, in which the host says that
    /// something hangs under it and counts no Merk, and the Merk
    /// stands by its entry among the namespaces.
    pub fn named_under_no_tree(&self) -> u64 {
        self.named_under_no_tree.load(Ordering::Relaxed)
    }

    /// How many transactions were refused at their commit because the
    /// group would have stated one node twice: by the entry of the
    /// transaction and by a record that the commit brought. A node is
    /// stated once in a group; no caller is known to reach this.
    pub fn refused_stated_twice(&self) -> u64 {
        self.refused_stated_twice.load(Ordering::Relaxed)
    }

    /// How many hand-overs were refused because a record that the
    /// hand-over followed, in a Merk that may hold a record which no
    /// node links, links a key and names no node. No commit lays such
    /// a link; no caller is known to reach this.
    pub fn refused_links_by_key(&self) -> u64 {
        self.refused_links_by_key.load(Ordering::Relaxed)
    }

    /// How many Merks held a node or a flat record when a commit
    /// removed the node of their host with no drop of them, or wrote
    /// it with what it hosts and without them. Such a Merk stands on
    /// by its entry, as one that no element hosts; one that holds
    /// nothing leaves with the commit and is not counted. No caller is
    /// known to reach this.
    pub fn unnamed_holding(&self) -> u64 {
        self.unnamed_holding.load(Ordering::Relaxed)
    }

    /// The node that the link `link` of a record names, for the
    /// hand-over that follows the link in the Merk under `prefix`.
    ///
    /// A link names its child by its identity in every record that a
    /// commit lays. One that names the child by the key alone is laid
    /// only where no node was under the key and a commit had met the
    /// transaction, and such a transaction commits nothing
    /// ([`Txn::commit`]). So the hand-over knows every node that it
    /// follows by its identity, and asks the layer for it before the
    /// pages. It looks no key up in the pages for a link that names no
    /// node: the page's record of the node under that key could be
    /// older than the layer's. Such a link is refused by name and
    /// counted.
    fn followed(&self, link: &Link, prefix: Subtree) -> Result<Identity, String> {
        link.child.ok_or_else(|| {
            (self.refused_links_by_key).fetch_add(1, Ordering::Relaxed);
            format!(
                "a record of the Merk under {prefix:?} links the key {:02x?} and names no node: no \
                 commit lays such a link, and the hand-over follows none by its key alone",
                link.key.as_slice()
            )
        })
    }

    /// How many places for a Merk the element of a node has whose
    /// record states `value`: `None` where the session was told
    /// nothing of it ([`Self::with_places`]), and for a value that is
    /// its cell's.
    pub(super) fn places_of(&self, value: &lignin_tree::layer::Value) -> Option<usize> {
        match (self.places, value) {
            (Some(places), lignin_tree::layer::Value::Bytes(bytes)) => Some(places(bytes)),
            (Some(_), lignin_tree::layer::Value::Cell) | (None, _) => None,
        }
    }

    /// What the hand-overs that were taken made whole of groups that
    /// their commits stated in part: the hosts that were made to name a
    /// Merk of the pages, the Merks whose rows were written under
    /// another prefix or generation, how many rows that were, the nodes
    /// that were made flat rows since no node linked them, and the
    /// nodes that were stated as their pages have them on the way to a
    /// host that no commit stated or to a node that a commit stated
    /// with nothing over it.
    pub fn made_whole(&self) -> [u64; 5] {
        [0, 1, 2, 3, 4].map(|at| self.made_whole[at].load(Ordering::Relaxed))
    }

    /// Keeps the prefixes of the Merks that a commit touched, for the
    /// next hand-over.
    pub(super) fn touch(&self, prefixes: impl Iterator<Item = Subtree>) {
        let mut touched = self.touched.lock().unwrap_or_else(PoisonError::into_inner);
        touched.extend(prefixes);
    }

    /// Every Merk that stands and that the commits of the group named a
    /// node of is one that the hand-over goes over: the check of a
    /// build with debug assertions, which goes over every Merk that
    /// stands for it. It asks for the nodes alone: a Merk that the
    /// record of a host names, and of which the commits wrote no node,
    /// no row and no root, is not gone over, and is found in the new
    /// pages where it was.
    #[cfg(debug_assertions)]
    fn walks_every_named_merk(view: &View, stated: &Stated, walked: &[(Subtree, &Arc<Standing>)]) {
        let named: BTreeSet<Generation> = stated.named().map(|(_, of)| of).collect();
        for (prefix, stands) in view.subtrees.stands.range(Bound::Unbounded, false) {
            if let Some(merk) = stands
                && named.contains(&merk.generation)
            {
                let known =
                    |(_, walked): &(Subtree, &Arc<Standing>)| walked.generation == merk.generation;
                debug_assert!(
                    walked.iter().any(known),
                    "the commits named a node of the Merk under {prefix:02x?}, and the hand-over \
                     does not go over it"
                );
            }
        }
    }

    /// What the commit of `group` states, as the fold reads it
    /// ([`super::fold`]): the entries of its nodes behind the entries
    /// of their Merks, the entries of the Merks that no element hosts
    /// and the removals of their rows, and the drop records. The base
    /// Merk and the prefix of each Merk that the group names with one
    /// are kept beside.
    fn said_of(
        group: &lignin_format::v2::log::Group<'_>,
        base: &[u8; 32],
        base_merk: &mut Option<Generation>,
        prefixes: &mut BTreeMap<Generation, [u8; 32]>,
    ) -> Vec<super::fold::Said<Generation, Identity>> {
        use lignin_format::v2::log::{Entry as Logged, LogHosting, MerkEntry};

        use super::fold::{Said, Told};

        let mut said = Vec::new();
        let mut merk = None;
        for entry in group.entries() {
            match entry {
                Logged::Merk(named) => {
                    merk = Some(named.generation());
                    match named {
                        MerkEntry::Base(generation) => *base_merk = Some(generation),
                        MerkEntry::Unhosted(generation, prefix) => {
                            prefixes.insert(generation, *prefix);
                        }
                        MerkEntry::Hosted(_) => {}
                    }
                }
                Logged::Record(record) => {
                    let hosts = match record.hosting {
                        LogHosting::Merks(merks) => {
                            merks.iter().map(|merk| merk.generation).collect()
                        }
                        LogHosting::Nothing | LogHosting::Under => Vec::new(),
                    };
                    if let Some(merk) = merk {
                        said.push(Said::Node {
                            merk,
                            node: record.identity,
                            told: Told::Record(hosts),
                        });
                    }
                }
                Logged::Change(change) => {
                    if let Some(merk) = merk {
                        said.push(Said::Node {
                            merk,
                            node: change.identity,
                            told: Told::Change,
                        });
                    }
                }
                Logged::Removed { identity, .. } => {
                    if let Some(merk) = merk {
                        said.push(Said::Node {
                            merk,
                            node: identity,
                            told: Told::Removed,
                        });
                    }
                }
                Logged::Namespace(entry) if entry.unhosted.is_some() => {
                    if entry.prefix == base {
                        *base_merk = Some(entry.generation);
                    } else {
                        prefixes.insert(entry.generation, *entry.prefix);
                        said.push(Said::Entry(entry.generation));
                    }
                }
                Logged::FlatRemove(key) => {
                    if let Ok(Row::Namespace { generation, .. }) = Row::of(key) {
                        said.push(Said::EntryGone(generation));
                    }
                }
                Logged::Dropped(record) => said.push(Said::Dropped(record.generation)),
                _ => {}
            }
        }
        said
    }

    /// What became of each Merk that the commits of the group name, as
    /// they state it and as the pages name it ([`super::fold`]): by no
    /// view of the session and by no prefix.
    fn folded(
        under: &Arc<dyn Epoch>,
        base: Subtree,
        layer: &Group,
        (commits, base_merk, prefixes): &Commits,
    ) -> Result<Folded<Generation, Identity>, String> {
        let below = Below::under(&**under, base.as_bytes())?;
        let base_merk = base_merk.or(below.map(|named| named.generation));
        let pages = NamedBelow(under, layer, prefixes);
        fold(base_merk, commits, &pages).map_err(|why| match why {
            Unfolded::TwoMerks(node) => {
                format!("the commits state the node {node:?} as a node of two Merks")
            }
            Unfolded::NoRecord(node) => {
                format!("the commits state hashes of the node {node:?}, which has no record")
            }
            Unfolded::TwoHosts(merk) => {
                format!("two nodes that the commits leave name the Merk of the {merk:?}")
            }
            Unfolded::Circle(merk) => {
                format!("the hosts of the Merk of the {merk:?} lead back to it")
            }
        })
    }

    /// Holds what the fold says of the Merks that the commits name to
    /// the newest view, in a debug build. The two differ in one case,
    /// which the views have no word for: a Merk that no element hosts,
    /// below a tree that was dropped or cleared, stands by its entry
    /// for the fold and stands no more in the view. A Merk that is
    /// under nothing for the fold stands in no view: a commit takes
    /// out, or lets go as one that no element hosts, what the node of
    /// its host names no more ([`Txn::commit`]).
    ///
    /// The views of a session that did not make every page say nothing
    /// of a Merk that no commit of the session met: `every` is whether
    /// they say of every Merk what stands, and with it unset a Merk
    /// that the fold has standing and no view names is not asked of.
    #[cfg(debug_assertions)]
    fn fold_held_to_the_view(view: &View, folded: &Folded<Generation, Identity>, every: bool) {
        Self::held_to_the_view(view, &folded.stood, &folded.hosts, every);
    }

    /// [`Self::fold_held_to_the_view`], of what a fold says became of
    /// the Merks and of the node that hosts each.
    #[cfg(debug_assertions)]
    fn held_to_the_view(
        view: &View,
        stood: &BTreeMap<Generation, Stood<Generation>>,
        hosts: &BTreeMap<Generation, (Generation, Identity)>,
        every: bool,
    ) {
        if super::fault::planted_now().is_some() {
            return;
        }
        let mut standing: BTreeMap<Generation, bool> = BTreeMap::new();
        for (_, stands) in view.subtrees.stands.range(Bound::Unbounded, false) {
            if let Some(merk) = stands {
                *standing.entry(merk.generation).or_default() |= stands_in(view, merk);
            }
        }
        for (merk, stood) in stood {
            let in_view = standing.get(merk).copied().unwrap_or(false);
            let unnamed = !every && !standing.contains_key(merk);
            let known = match stood {
                Stood::Stands => in_view || unnamed || !hosts.contains_key(merk),
                Stood::Nothing | Stood::Under(_) => !in_view,
            };
            debug_assert!(
                known,
                "the fold says {stood:?} of the Merk of the {merk:?}, hosted by {:?}, and the view \
                 has it standing: {in_view}",
                hosts.get(merk)
            );
        }
    }

    /// In a debug build: takes the commit that made `view` into the
    /// fold of the commits since the last hand-over, and holds what
    /// that fold says of the Merks to the view
    /// ([`Self::fold_held_to_the_view`]). The hand-over holds the group
    /// so once; this holds every commit, so that a statement and a
    /// view that differ stop at the commit that made them differ.
    #[cfg(debug_assertions)]
    pub(super) fn fold_on(&self, view: &View) {
        let (Some(under), Some(base)) = (view.under.0.as_ref(), self.base) else {
            return;
        };
        let mut folding = self.folding.lock().unwrap_or_else(PoisonError::into_inner);
        let on = folding.get_or_insert_with(|| FoldedOn {
            folding: fold::Folding::new(),
            base: None,
            prefixes: BTreeMap::new(),
            last: view.version.saturating_sub(1),
            void: false,
        });
        let FoldedOn {
            folding,
            base: base_merk,
            prefixes,
            last,
            void,
        } = on;
        // A commit that was not taken leaves nothing to hold.
        let follows = *last + 1 == view.version;
        *last = view.version;
        if *void || !follows || super::fault::planted_now().is_some() {
            *void = true;
            return;
        }
        let bytes = {
            let group = self.group.lock().unwrap_or_else(PoisonError::into_inner);
            group.0.clone()
        };
        let start = view.version.checked_sub(1).and_then(CommitVersion::new);
        let header = FileHeader::new(FileKind::Log, 1);
        let (Some(after), Ok(header)) = (start, header) else {
            *void = true;
            return;
        };
        let mut file = Vec::with_capacity(bytes.len() + 64);
        if write_file_start(&header, &LogStart { base: 0, after }, &mut file).is_err() {
            *void = true;
            return;
        }
        file.extend_from_slice(&bytes);
        let Ok((_, _, mut groups)) = scan(&file) else {
            *void = true;
            return;
        };
        let Some((_, group)) = groups.next() else {
            *void = true;
            return;
        };
        let said = Self::said_of(&group, base.as_bytes(), base_merk, prefixes);
        let layer = (view.nodes.groups().first().cloned()).unwrap_or_default();
        let pages = NamedBelow(under, &layer, prefixes);
        if folding.take(&said, &pages).is_err() {
            *void = true;
            return;
        }
        let below = Below::under(&**under, base.as_bytes()).ok().flatten();
        let base_merk = base_merk.or(below.map(|named| named.generation));
        match folding.stood(base_merk, &pages) {
            Ok(stood) => {
                Self::held_to_the_view(view, &stood, folding.hosts(), self.made_every_page);
            }
            Err(_) => *void = true,
        }
    }

    /// Whether a commit since the last hand-over touched the prefix
    /// `subtree`: the next hand-over goes over the Merk under it.
    pub(super) fn touched_since(&self, subtree: Subtree) -> bool {
        let touched = self.touched.lock().unwrap_or_else(PoisonError::into_inner);
        touched.contains(&subtree)
    }

    /// Keeps the prefixes of the Merks whose root a commit stated where
    /// the record of the host names none, of those that a commit stated
    /// anew, and of those of which a commit stated a node and nothing
    /// of the host, for the next hand-over: each with the generation of
    /// the Merk that stood there for the commit, by which the hand-over
    /// finds a Merk that a move brought under another prefix since.
    pub(super) fn owe_hosts(&self, prefixes: Vec<(Subtree, Option<Generation>)>) {
        let mut owed = self
            .owed_hosts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for prefix in prefixes {
            if !owed.contains(&prefix) {
                owed.push(prefix);
            }
        }
    }

    /// Whether a prefix is found through the element that a caller
    /// tells as its host: where the session was given the namespaces,
    /// and over pages that name a Merk by its generation.
    fn tells_hosts(&self) -> bool {
        self.namespaces.is_some() || self.view().under.0.is_some()
    }

    /// A transaction of the session.
    pub fn begin(&self) -> Txn<'_> {
        Txn::new(self)
    }

    /// A transaction of the session that reads one version: the newest
    /// view where it is made, whatever is committed after, as a
    /// snapshot does (`transactions.md` RD1). It takes no write.
    pub fn begin_reading(&self) -> Txn<'_> {
        Txn::at_one_version(self)
    }

    /// The identity of the node that the handle `at` names.
    pub(super) fn identity_at(&self, at: Handle) -> Result<Option<Identity>, WriterError> {
        Ok(Some(at.identity))
    }

    /// The newest view.
    pub fn view(&self) -> Arc<View> {
        Arc::clone(&self.published().view)
    }

    /// The version of the newest view.
    pub fn version(&self) -> u64 {
        self.latest.load(Ordering::Acquire)
    }

    /// The session, given the namespaces of the pages it is over: every
    /// subtree there that the record of no host answers for. From then
    /// on a subtree of the pages is found among them or through the
    /// element that a caller names as its host ([`Txn::tell_host`]),
    /// and the pages' directory is asked only for a prefix that comes
    /// with no host.
    ///
    /// The host is the caller's word, and the session does not ask the
    /// directory whether the subtree hangs from it: a host that is not
    /// the one has the pages read as holding no subtree under the
    /// prefix, or another. In a build with debug assertions every
    /// answer that was found without the directory is held to it.
    #[must_use]
    pub fn with_namespaces(mut self, namespaces: Namespaces) -> Self {
        self.namespaces = Some(namespaces);
        self
    }

    /// The session, with the namespaces that `left_out` names taken
    /// from those it was given: what a test plants, to see that the
    /// pages' directory, which a build with debug assertions asks
    /// beside every answer, does not agree. **No API of this crate.**
    #[doc(hidden)]
    #[must_use]
    pub fn leaving_out(mut self, left_out: impl Fn(&PagesEntry) -> bool) -> Self {
        if let Some(namespaces) = &mut self.namespaces {
            namespaces.leave_out(left_out);
        }
        self
    }

    /// The session, with the namespaces it was given taken from it: it
    /// asks the pages' directory for every prefix, whatever host comes
    /// with one. For a test that holds a session which finds the
    /// subtrees of its pages through their hosts to one that does not.
    /// **No API of this crate.**
    #[doc(hidden)]
    #[must_use]
    pub fn asking_the_directory(mut self) -> Self {
        self.namespaces = None;
        self
    }

    /// The session, told that the Merk under `base` is the base Merk of
    /// the store: the one that no element hosts and that every other
    /// hangs below.
    #[must_use]
    pub fn with_base(mut self, base: Subtree) -> Self {
        self.base = Some(base);
        self
    }

    /// The session, told which tree types keep their data as flat
    /// records of the data column: `kinds` says it of the bytes that a
    /// subtree was entered with. Under a subtree of such a type a key
    /// holds a flat record or a node of the Merk of its keyed children,
    /// and not both, so a node that a batch puts there takes the flat
    /// record under its key (`transactions.md` ST1). A session that is
    /// told nothing looks for no flat record under a node.
    #[must_use]
    pub fn with_flat_kinds(mut self, kinds: crate::txn::FlatKinds) -> Self {
        self.flat_kinds = Some(kinds);
        self
    }

    /// The session, told how many Merks an element hosts by its kind:
    /// `places` says it of the bytes of a node's value. A put that says
    /// what its node hosts and leaves out a Merk which hangs under the
    /// node has its record name that Merk all the same where the
    /// element has a place for it, with no root. A Merk at a place that
    /// the element has not is one that no element hosts: no record of a
    /// host says anything of it. A session that is told nothing takes
    /// every position as a place.
    #[must_use]
    pub fn with_places(mut self, places: crate::txn::Places) -> Self {
        self.places = Some(places);
        self
    }

    /// The session, told which elements are trees whose data is a
    /// Merk: `trees` says it of the bytes of a node's value, and says
    /// no of what is no tree and of a tree that keeps flat records. A
    /// value that a batch states over a node of such an element is
    /// dated at the read of the batch's handles, as one over a node
    /// whose record names a Merk is (`transactions.md` CF9). A session
    /// that is told nothing dates such a value by what the record
    /// names alone.
    #[must_use]
    pub fn with_merk_trees(mut self, trees: fn(&[u8]) -> bool) -> Self {
        self.merk_trees = Some(trees);
        self
    }

    /// Whether the element of a node whose record states `value` has
    /// the place `position` for a Merk. A record whose value is its
    /// cell's is of an element that no entry wrote again: what hangs
    /// under it hangs at a place it has.
    pub(super) fn has_place(&self, value: &lignin_tree::layer::Value, position: u8) -> bool {
        match (self.places, value) {
            (Some(places), lignin_tree::layer::Value::Bytes(bytes)) => {
                usize::from(position) < places(bytes)
            }
            (Some(_), lignin_tree::layer::Value::Cell) | (None, _) => true,
        }
    }

    /// The group of the newest commit, as the log of the new store
    /// would hold it: no bytes before the first commit.
    pub fn group(&self) -> Vec<u8> {
        let group = self.group.lock().unwrap_or_else(PoisonError::into_inner);
        group.0.clone()
    }

    /// Whether the group of the newest commit leaves rows out: the
    /// commit held a move or a clear of a subtree, or it stated the
    /// root of a Merk under an element whose node names no Merk in the
    /// layer. A move writes the entries and the flat records of what it
    /// moves under their new prefixes, and a clear the flat records
    /// that stay under the new generation; this writer states neither.
    /// The hosts of a cell are read from its page, and the group has
    /// the root of a hosted Merk in the record of its host alone.
    /// Whoever reads a group as the whole of its commit asks this
    /// first.
    pub fn group_leaves_rows_out(&self) -> bool {
        let group = self.group.lock().unwrap_or_else(PoisonError::into_inner);
        group.1
    }

    /// What the group of the newest commit names, held to the rules of
    /// a group as far as this writer states one ([`GroupNamed`]). No
    /// API: a test reads it.
    #[doc(hidden)]
    pub fn group_named(&self) -> Result<GroupNamed, String> {
        let version = self.version();
        let group = self.group.lock().unwrap_or_else(PoisonError::into_inner);
        super::group::named(&group.0, version)
    }

    /// The drop records of the group of the newest commit
    /// ([`super::group::drops`]).
    #[cfg(test)]
    pub(super) fn group_drops(&self) -> Result<Vec<super::group::Drop>, String> {
        let version = self.version();
        let group = self.group.lock().unwrap_or_else(PoisonError::into_inner);
        super::group::drops(&group.0, version)
    }

    /// The roots that the whole records of the group of the newest
    /// commit state of the Merks that their nodes host, in the order of
    /// the group. No API: a test reads it.
    #[doc(hidden)]
    pub fn group_roots(&self) -> Result<Vec<Identity>, String> {
        let version = self.version();
        let group = self.group.lock().unwrap_or_else(PoisonError::into_inner);
        super::group::roots(&group.0, version)
    }

    /// What the next hand-over would fold: of each Merk that the
    /// commits since the last one name, whether it stands; and of each
    /// Merk that a whole record of theirs names as hosted, the root
    /// that the newest such record states. A test reads it.
    #[cfg(test)]
    #[allow(clippy::type_complexity)]
    pub(super) fn folded_now(
        &self,
    ) -> Result<
        (
            Vec<(Generation, bool)>,
            BTreeMap<Generation, Option<Identity>>,
        ),
        String,
    > {
        use lignin_format::v2::log::{Entry as Logged, LogHosting};

        let _one_at_a_time = self.commit.lock().unwrap_or_else(PoisonError::into_inner);
        let view = self.view();
        let under = view.under.0.clone().ok_or("the session is over no pages")?;
        let base = self.base.ok_or("the session was not told the base Merk")?;
        let outstanding = self
            .outstanding
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if outstanding.bytes.is_empty() {
            return Ok((Vec::new(), BTreeMap::new()));
        }
        let fault = |error: lignin_format::v2::Error| format!("the groups of the commits: {error}");
        let after = outstanding
            .first
            .checked_sub(1)
            .and_then(CommitVersion::new);
        let start = LogStart {
            base: 0,
            after: after.ok_or("a group of no commit")?,
        };
        let header = FileHeader::new(FileKind::Log, 1).map_err(fault)?;
        let mut file = Vec::with_capacity(outstanding.bytes.len() + 64);
        write_file_start(&header, &start, &mut file).map_err(fault)?;
        file.extend_from_slice(&outstanding.bytes);
        let (_, _, mut groups) = scan(&file).map_err(fault)?;
        let mut commits: Commits = (Vec::new(), None, BTreeMap::new());
        let mut roots = BTreeMap::new();
        for (_, group) in groups.by_ref() {
            let of = Self::said_of(&group, base.as_bytes(), &mut commits.1, &mut commits.2);
            commits.0.push(of);
            for entry in group.entries() {
                if let Logged::Record(record) = entry
                    && let LogHosting::Merks(merks) = record.hosting
                {
                    for merk in merks.iter() {
                        roots.insert(merk.generation, merk.root.map(|root| root.0));
                    }
                }
            }
        }
        if let Some(failure) = groups.failure() {
            return Err(format!("the groups of the commits end badly: {failure:?}"));
        }
        let layer = (view.nodes.groups().first().cloned()).unwrap_or_default();
        let folded = Self::folded(&under, base, &layer, &commits)?;
        let stood = (folded.stood.iter()).map(|(merk, stood)| (*merk, *stood == Stood::Stands));
        Ok((stood.collect(), roots))
    }

    /// What the session counted.
    pub const fn counts(&self) -> &Counts {
        &self.counts
    }

    pub(super) fn published(&self) -> MutexGuard<'_, Published> {
        self.published
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// A generation that no Merk has had.
    pub(super) fn new_generation(&self) -> Result<Generation, WriterError> {
        let identity = self.source.take().ok_or(WriterError::NoIdentityLeft)?;
        Generation::new(identity.get()).ok_or(WriterError::NoIdentityLeft)
    }

    /// The generation of the Merk that the pages have under `subtree`:
    /// the same for every transaction and view of the session.
    pub fn generation(&self, subtree: Subtree) -> Result<Generation, WriterError> {
        self.generation_at(&self.view(), subtree)
    }

    /// [`Self::generation`], for a reader of `view`: the pages of that
    /// view are asked.
    pub(super) fn generation_at(
        &self,
        view: &View,
        subtree: Subtree,
    ) -> Result<Generation, WriterError> {
        let Some(under) = view.under.0.as_ref() else {
            return self.numbered(subtree, false);
        };
        // The pages name a Merk by a generation of their own, so they
        // are asked first wherever they can answer: the prefix was told
        // its host, or it has an entry of its own in them. A prefix
        // that neither holds of is numbered, and that is noted: where
        // the pages turn out to hold a Merk there after all, the read
        // that finds it is refused.
        let asked = self.cached(subtree, view.epoch).is_some();
        let told = || {
            let known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
            known
                .get(&subtree)
                .is_some_and(|known| known.host.is_some())
        };
        if !asked {
            let entered = Base::entry(&**under, subtree).map_err(WriterError::Base)?;
            let answers = told() || entered.is_some();
            if !answers {
                return self.numbered(subtree, true);
            }
            let pages: &dyn Base = &**under;
            self.of_pages::<WriterError>(subtree, &OfBase(pages, Asker::Entry))?;
        }
        self.numbered(subtree, false)
    }

    /// The generation that the session has for `subtree`, which it
    /// gives where it has none: the name of the Merk that the pages
    /// have there until they say another. With `unasked`, the
    /// generation goes out before the pages were asked.
    fn numbered(&self, subtree: Subtree, unasked: bool) -> Result<Generation, WriterError> {
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(known) = known.get_mut(&subtree) {
            known.given_unasked |= unasked && known.pages.is_empty();
            return Ok(known.generation);
        }
        let generation = self.new_generation()?;
        let (pages, host) = (Vec::new(), None);
        let first = Known {
            generation,
            given_unasked: unasked,
            pages,
            host,
            alone: false,
            late: None,
        };
        known.insert(subtree, first);
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        seen.fresh.push(subtree);
        Ok(generation)
    }

    /// The nearest subtree after `from` in the order of the prefixes,
    /// or with `back` before it, that the session has given a
    /// generation: every subtree that a transaction of it has read or
    /// written a node under is one.
    pub(super) fn seen_beside(&self, from: Subtree, back: bool) -> Option<Subtree> {
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        let Seen { fresh, order } = &mut *seen;
        order.extend(fresh.drain(..));
        let near = match back {
            false => (order.range((Bound::Excluded(from), Bound::Unbounded))).next(),
            true => order.range(..from).next_back(),
        };
        near.copied()
    }

    /// Whether the pages mark the Merk of the generation `generation`
    /// as one that may hold a record which no node links, where the
    /// session has read the entry of the Merk in them. Whatever states
    /// the mark of a Merk asks this beside the marks of the commits:
    /// the drop record of the Merk, its entry where no element hosts
    /// it, and the record of its host, as a commit states it and as a
    /// hand-over states it from the views.
    pub(super) fn marked_by_pages(&self, generation: Generation) -> bool {
        let marked = (self.marked_by_pages.lock()).unwrap_or_else(PoisonError::into_inner);
        marked.merks.contains(&generation)
    }

    /// A commit that dropped the Merks of `dropped` is published. Those
    /// of them that the pages mark leave what the session keeps of the
    /// marks ([`MarkedByPages`]) when a hand-over has made pages of
    /// the drop and no view is read over pages from before it.
    pub(super) fn dropped_marked(&self, dropped: impl Iterator<Item = Generation>) {
        let mut marked = (self.marked_by_pages.lock()).unwrap_or_else(PoisonError::into_inner);
        if marked.merks.is_empty() {
            return;
        }
        for generation in dropped {
            if marked.merks.contains(&generation) {
                marked.dropped.push((generation, None));
            }
        }
    }

    /// What the pages hold of the subtree under `subtree`, where that
    /// was asked already of the epoch `epoch` of them: `Some(None)`
    /// where they hold none. An answer of other pages is none for that
    /// reader.
    pub(super) fn cached(&self, subtree: Subtree, epoch: u64) -> Option<Option<Arc<Standing>>> {
        let known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        let known = known.get(&subtree)?;
        let at = known.pages.binary_search_by_key(&epoch, |(of, _)| *of);
        at.ok().map(|at| known.pages[at].1.clone())
    }

    /// [`Self::asked`], and what the session can say of the epoch
    /// `epoch` with no read where that was not asked: pages that hold
    /// only what the session handed over hold nothing that a view does
    /// not say, whichever epoch they are of. Those are not asked
    /// again: no read of them can fail here, and no answer of theirs
    /// stands before what the views say. A transaction that goes onto
    /// the pages of another epoch at its commit has asked those pages
    /// nothing.
    pub(super) fn held_by_pages(
        &self,
        subtree: Subtree,
        epoch: u64,
    ) -> Option<Option<Arc<Standing>>> {
        let views_say = self.made_every_page
            && !planted(Fault::PagesSayWhatIsEntered)
            && !planted(Fault::PagesOfAnotherEpochUnasked);
        match views_say {
            true => self.cached(subtree, epoch).or(Some(None)),
            false => self.asked(subtree, epoch),
        }
    }

    /// [`Self::cached`], and for a prefix that the pages of another
    /// epoch were asked under, what the pages of `epoch` hold there:
    /// they are asked here where they were not. So a reader that went
    /// onto the pages of `epoch` behind a hand-over has, of the pages
    /// that it reads, what the session asked the pages before.
    /// `None` for a prefix that no pages were asked under, and where
    /// no view is read over the pages of `epoch`.
    ///
    /// Where those pages cannot be read there is no answer, and the
    /// session stops ([`Self::unread`]). The reader that asked is told
    /// at once where it can be ([`Self::answered`]). A reader that has
    /// no error to give is one of an operation that holds itself to
    /// [`Self::asks_read`] before it answers its caller: an operation
    /// of a transaction where it begins, which is behind what its
    /// begin asked, a batch before anything of it is taken, and a
    /// commit before it appends anything. So no caller is answered
    /// from a prefix that was taken for one with nothing under it. A
    /// commit that is appended stays: an ask that fails where it is
    /// held against the other open transactions afterwards stops what
    /// comes behind it. What a transaction answers of itself alone is
    /// held to nothing here: its stamp, its version, its own entries
    /// and the places that it keeps.
    pub(super) fn asked(&self, subtree: Subtree, epoch: u64) -> Option<Option<Arc<Standing>>> {
        if let Some(pages) = self.cached(subtree, epoch) {
            return Some(pages);
        }
        let before = {
            let known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
            (known.get(&subtree)).is_some_and(|known| !known.pages.is_empty())
        };
        if !before || planted(Fault::PagesOfAnotherEpochUnasked) {
            return None;
        }
        let pages = {
            let epochs = self.epochs.lock().unwrap_or_else(PoisonError::into_inner);
            let read = epochs.iter().find(|(read, _)| *read == epoch);
            read.and_then(|(_, pages)| pages.upgrade())
        }?;
        let base: &dyn Base = &*pages;
        // Pages that hold only what the session handed over are not
        // read for the answer: nothing fails there.
        let read = !self.made_every_page || planted(Fault::PagesSayWhatIsEntered);
        let answer = match read && planted(Fault::AskOfTheFirstUseUnread) {
            true => Err(WriterError::Base("a page was not read".to_owned())),
            false => self.of_pages::<WriterError>(subtree, &OfBase(base, Asker::Entry)),
        };
        match answer {
            Ok(pages) => Some(pages),
            Err(why) => {
                let why = match why {
                    WriterError::Base(why) => why,
                    other => other.to_string(),
                };
                let _ = self.unread.set(format!(
                    "the pages of the epoch {epoch} were asked what they hold under {subtree:?}: \
                     {why}"
                ));
                None
            }
        }
    }

    /// [`Self::asked`], for a reader that can tell its caller: an
    /// error where there is no answer and an ask of the session failed
    /// ([`Self::unread`]).
    pub(super) fn answered(
        &self,
        subtree: Subtree,
        epoch: u64,
    ) -> Result<Option<Option<Arc<Standing>>>, WriterError> {
        match (self.asked(subtree, epoch), self.unread()) {
            (None, Some(why)) => Err(WriterError::Base(why.to_owned())),
            (answer, _) => Ok(answer),
        }
    }

    /// Why an ask of the pages at a first use failed, where one did
    /// ([`Self::asked`]): the pages could not be read. The session
    /// takes no commit from there on, makes no pages of its commits,
    /// and no operation of a transaction that answers its caller or
    /// takes a write begins ([`Self::asks_read`]): what was read
    /// beside the failed ask may have taken a prefix for one with
    /// nothing under it.
    pub(super) fn unread(&self) -> Option<&str> {
        self.unread.get().map(String::as_str)
    }

    /// An error where an ask of the pages at a first use failed
    /// ([`Self::unread`]): what an operation is refused with that
    /// would answer its caller behind such an ask.
    pub(super) fn asks_read(&self) -> Result<(), WriterError> {
        match self.unread() {
            Some(why) => Err(WriterError::Base(why.to_owned())),
            None => Ok(()),
        }
    }

    /// What a reader is refused with that finds no answer for a
    /// prefix: the failed ask where there was one, and else that the
    /// pages were not asked, which is a fault of the caller.
    pub(super) fn not_asked(&self) -> WriterError {
        let why = self.unread().map_or_else(
            || "what the pages hold of a subtree was not asked".to_owned(),
            str::to_owned,
        );
        WriterError::Base(why)
    }

    /// What the pages hold of the subtree under `subtree`, as the Merk
    /// it is for every transaction of the session. The pages are asked
    /// once for a prefix, through `read`, which answers for the prefix
    /// it is given.
    ///
    /// The Merk is named by the session, and the Merks it is below are
    /// those of the Merk that its host is in, with that Merk: so the
    /// prefix of the host is asked too, where it was not.
    pub(super) fn of_pages<E: From<WriterError>>(
        &self,
        subtree: Subtree,
        asks: &dyn Asks<E>,
    ) -> Result<Option<Arc<Standing>>, E> {
        match self.of_pages_inside(subtree, asks, None)? {
            Ok(pages) => Ok(pages),
            // Every told host in the circle was left by then: it is the
            // directory that names a subtree below itself.
            Err(Circle) => Err(E::from(WriterError::Base(format!(
                "the directory of the pages names the subtree under {subtree:?} below itself"
            )))),
        }
    }

    /// [`Self::of_pages`], inside the first asks of `outside`: the ask
    /// of a prefix asks the prefix of the Merk that its host is in, and
    /// an ask that comes back to a prefix which is under way says so
    /// and keeps nothing.
    ///
    /// An answer that the pages hold nothing under the prefix is held
    /// to the host that a caller told behind an ask by the prefix
    /// alone, where there is one ([`Self::held_to_a_host_told_late`]).
    fn of_pages_inside<E: From<WriterError>>(
        &self,
        subtree: Subtree,
        asks: &dyn Asks<E>,
        outside: Option<&Asked<'_>>,
    ) -> Result<Result<Option<Arc<Standing>>, Circle>, E> {
        let pages = self.of_pages_asked(subtree, asks, outside)?;
        // What is known of the prefix is looked at under its lock at
        // each such answer: a host that another thread told is seen by
        // every ask that comes behind the telling.
        if matches!(pages, Ok(None)) && !outside.is_some_and(|outside| outside.holds(subtree)) {
            self.held_to_a_host_told_late(subtree, asks, outside)?;
        }
        Ok(pages)
    }

    /// What [`Self::of_pages_inside`] answers with: the answer that is
    /// kept for the epoch of the pages, or their first ask.
    fn of_pages_asked<E: From<WriterError>>(
        &self,
        subtree: Subtree,
        asks: &dyn Asks<E>,
        outside: Option<&Asked<'_>>,
    ) -> Result<Result<Option<Arc<Standing>>, Circle>, E> {
        if let Some(pages) = self.cached(subtree, asks.epoch()) {
            return Ok(Ok(pages));
        }
        if outside.is_some_and(|outside| outside.holds(subtree)) {
            return Ok(Err(Circle));
        }
        let generation = self.numbered(subtree, false)?;
        let asked = Asked { subtree, outside };
        let views_say = self.made_every_page && !planted(Fault::PagesSayWhatIsEntered);
        let found = match views_say {
            // What is entered is what the views say.
            true => Some(None),
            false => self.through_the_host(subtree, asks, &asked)?,
        };
        let (entry, listed) = match found {
            Some(found) => {
                #[cfg(debug_assertions)]
                if !self.made_every_page {
                    self.hold_to_the_directory(subtree, found.as_ref(), asks)?;
                }
                (found, false)
            }
            None => {
                Counts::add(&self.counts.directory_asks[asks.who() as usize]);
                (asks.entry(subtree)?, true)
            }
        };
        // A session that finds a Merk through the element that hosts
        // it asked the directory: the prefix came alone, unless a host
        // was told that did not answer.
        let alone = listed && entry.is_none() && self.tells_hosts();
        let entry = match entry {
            Some(entry) => {
                let hosting = match &entry.host {
                    Some(host) => match self.of_pages_inside(host.subtree, asks, Some(&asked))? {
                        Ok(hosting) => hosting,
                        Err(circle) => return Ok(Err(circle)),
                    },
                    None => None,
                };
                let above = hosting.map_or_else(Box::default, |hosting| hosting.below());
                // An entry of the directory names as many Merks above.
                // Pages that name a Merk by its generation list none.
                debug_assert!(
                    !listed || entry.merk.is_some() || above.len() == entry.above.len(),
                    "{subtree:?}: {entry:?}"
                );
                Some(Arc::new(Standing::of_pages(
                    subtree, generation, entry, above,
                )))
            }
            None => None,
        };
        // What the pages say of the mark of a Merk is said of the Merk
        // from here on.
        if let Some(marked) = entry.as_ref().filter(|merk| merk.marked_in_pages) {
            let mut kept = (self.marked_by_pages.lock()).unwrap_or_else(PoisonError::into_inner);
            kept.merks.insert(marked.generation);
        }
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(known) = known.get_mut(&subtree) else {
            return Ok(Ok(None));
        };
        // An answer is kept by the epoch of the pages that gave it.
        let epoch = asks.epoch();
        let pages = match known.pages.binary_search_by_key(&epoch, |(of, _)| *of) {
            Ok(at) => known.pages[at].1.clone(),
            Err(at) => {
                known.alone |= alone && known.host.is_none();
                known.pages.insert(at, (epoch, entry.clone()));
                // The answers of the epochs that a view is read over
                // are kept, and this one, which a reader has just
                // asked for.
                if known.pages.len() > KEPT_EPOCHS {
                    let mut epochs = self.epochs.lock().unwrap_or_else(PoisonError::into_inner);
                    epochs.retain(|(_, pages)| pages.strong_count() > 0);
                    if !epochs.is_empty() {
                        let read = |of: u64| epochs.iter().any(|(read, _)| *read == of);
                        known.pages.retain(|(of, _)| *of == epoch || read(*of));
                    }
                }
                entry
            }
        };
        // The pages' own name of the Merk is the session's from here.
        if let Some(named) = pages.as_ref().map(|pages| pages.generation)
            && named != known.generation
        {
            if known.given_unasked {
                return Err(E::from(WriterError::Base(format!(
                    "the subtree under {subtree:?} was named before the pages were asked for it, \
                     and the pages hold a Merk there"
                ))));
            }
            known.generation = named;
        }
        Ok(Ok(pages))
    }

    /// What the pages hold of the subtree under `subtree`, found without
    /// their directory: among the namespaces, or through the element
    /// that a caller told as its host. `None` where the session was
    /// given no namespaces, and for a prefix that is in none of them
    /// and comes with no host: the directory is asked then.
    ///
    /// A host under whose key the pages have no node, or whose cell
    /// names no root for the subtree, hosts none there: with nothing
    /// among the namespaces, the pages hold no subtree under the
    /// prefix, where the host is the one that such a subtree would hang
    /// from. That it is, is the caller's word
    /// ([`Self::with_namespaces`]).
    ///
    /// A host that is told in a circle is not followed: a caller can
    /// name a subtree as the one that holds its own element, or two as
    /// each other's. Where the ask of the Merk that the host is in
    /// comes back to a prefix whose ask is under way (`asked` and those
    /// outside it), the host is left and the directory is asked.
    fn through_the_host<E: From<WriterError>>(
        &self,
        subtree: Subtree,
        asks: &dyn Asks<E>,
        asked: &Asked<'_>,
    ) -> Result<Option<Option<PagesEntry>>, E> {
        if !self.tells_hosts() {
            return Ok(None);
        }
        if !planted(Fault::NamespacesLeftOut)
            && let Some(entry) = self
                .namespaces
                .as_ref()
                .and_then(|given| given.get(subtree))
        {
            Counts::add(&self.counts.among_namespaces);
            return Ok(Some(Some(entry.clone())));
        }
        let told = {
            let known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
            known.get(&subtree).and_then(|known| known.host.clone())
        };
        let Some(told) = told else {
            return Ok(None);
        };
        let ToldHost {
            mut host,
            at,
            placed,
            own,
        } = told;
        // The Merk that the host is in, as the pages have it: with none
        // there, nothing hangs under a node of it. A host that is told
        // with no position answers where its cell names no root.
        let above = match self.of_pages_inside(host.subtree, asks, Some(asked))? {
            Ok(above) => above,
            Err(Circle) => return Ok(None),
        };
        let hosted = match (above, placed) {
            (None, _) => {
                Counts::add(&self.counts.hosts_absent);
                PagesHosted::Nothing
            }
            (Some(_), true) => asks.hosted(subtree, &host, at)?,
            (Some(_), false) => {
                // Pages that read the element say which place it gives
                // the subtree, by their own record of it: the place is
                // not kept from one epoch to the next.
                let beside = match own {
                    Some(own) => asks.hosted_beside(subtree, &host, at, own)?,
                    None => None,
                };
                match beside {
                    Some((place, hosted)) => {
                        host.position = place.unwrap_or(host.position);
                        hosted
                    }
                    None => match asks.hosts_any(&host, at)? {
                        true => PagesHosted::Unsaid,
                        false => PagesHosted::Nothing,
                    },
                }
            }
        };
        let entry = match hosted {
            PagesHosted::Unsaid => {
                Counts::add(&self.counts.unsaid_hosts);
                return Ok(None);
            }
            PagesHosted::Nothing => {
                Counts::add(&self.counts.hosts_none);
                None
            }
            PagesHosted::Merk {
                root_key,
                tree_type,
                merk,
            } => Some(PagesEntry {
                id: 0,
                above: Vec::new(),
                tree_type,
                host: Some(host),
                root_key,
                merk,
            }),
        };
        Counts::add(&self.counts.through_hosts);
        Ok(Some(entry))
    }

    /// Holds the answer that the pages of `asks` have nothing under
    /// `subtree` to the element that a caller told as its host behind
    /// an ask by the prefix alone ([`Known::late`]). Where the record
    /// of that element names a Merk there, in the Merk that those
    /// pages have of the element's own prefix, the answer is wrong for
    /// certain: the ask is refused by name
    /// ([`WriterError::PrefixAlone`]) and counted
    /// ([`Counts::prefix_alone`]). The answer stays as it is kept, so
    /// every ask of the prefix over those pages is refused so.
    ///
    /// An element that names no Merk there leaves the answer, and so
    /// does one that does not say the place of the subtree, and one
    /// whose own Merk the pages do not have: nothing is certain then.
    fn held_to_a_host_told_late<E: From<WriterError>>(
        &self,
        subtree: Subtree,
        asks: &dyn Asks<E>,
        outside: Option<&Asked<'_>>,
    ) -> Result<(), E> {
        let late = {
            let known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
            known.get(&subtree).and_then(|known| known.late.clone())
        };
        let Some(ToldHost {
            host,
            at,
            placed,
            own,
        }) = late
        else {
            return Ok(());
        };
        let asked = Asked { subtree, outside };
        let Ok(Some(_)) = self.of_pages_inside(host.subtree, asks, Some(&asked))? else {
            return Ok(());
        };
        let hosted = match (placed, own) {
            (true, _) => asks.hosted(subtree, &host, at)?,
            (false, Some(own)) => match asks.hosted_beside(subtree, &host, at, own)? {
                Some((_, hosted)) => hosted,
                None => return Ok(()),
            },
            (false, None) => return Ok(()),
        };
        if !matches!(hosted, PagesHosted::Merk { .. }) {
            return Ok(());
        }
        Counts::add(&self.counts.prefix_alone);
        Err(E::from(WriterError::PrefixAlone(subtree)))
    }

    /// In a build with debug assertions: what was found of the subtree
    /// under `subtree` without the pages' directory is what the
    /// directory holds of it, unless a planted fault is what is looked
    /// for.
    #[cfg(debug_assertions)]
    fn hold_to_the_directory<E: From<WriterError>>(
        &self,
        subtree: Subtree,
        found: Option<&PagesEntry>,
        asks: &dyn Asks<E>,
    ) -> Result<(), E> {
        // Pages that name a Merk by its generation have no directory
        // that names a hosted Merk by its prefix.
        if planted(Fault::NamespacesLeftOut) || found.is_some_and(|found| found.merk.is_some()) {
            return Ok(());
        }
        let directory = asks.entry(subtree)?;
        let said = |entry: &PagesEntry| {
            let host = entry.host.clone();
            (entry.tree_type.clone(), host, entry.root_key.clone())
        };
        assert_eq!(
            found.map(said),
            directory.as_ref().map(said),
            "what the pages hold of the subtree under {subtree:?}, through its host and by their \
             directory"
        );
        Ok(())
    }

    /// Whether the session was given the namespaces of its pages, and
    /// so finds a subtree of the pages through its host.
    pub(super) const fn finds_through_hosts(&self) -> bool {
        self.namespaces.is_some()
    }

    /// How many namespaces of its pages the session was given, where
    /// it was given them.
    pub fn namespaces(&self) -> Option<usize> {
        self.namespaces.as_ref().map(Namespaces::len)
    }

    /// Tells the session the element that hosts the subtree under
    /// `subtree`, as a caller that opens the subtree by its path knows
    /// it, with the place of that element's cell in the pages where the
    /// caller has it. It is taken for the first ask of the pages under
    /// the prefix, the first that is told, and only by a session that
    /// was given the namespaces. `host` is asked with no lock of the
    /// session held, and only where the session would take its answer;
    /// with `None` nothing is told.
    ///
    /// Says whether a host was taken: `false` where the session asks
    /// its pages' directory, where it has asked the pages for the
    /// prefix or was told a host before, and where `host` gave none.
    ///
    /// A prefix that was asked for alone, and answered as not entered,
    /// keeps the first host that is told behind that beside the
    /// answer, and `true` is said: the host is not taken for the
    /// answer, and every later ask of the prefix holds the answer to
    /// it ([`Self::held_to_a_host_told_late`]).
    pub(super) fn tell(&self, subtree: Subtree, host: impl FnOnce() -> Option<ToldHost>) -> bool {
        if !self.tells_hosts() || self.numbered(subtree, false).is_err() {
            return false;
        }
        let untold = |known: &HashMap<Subtree, Known>| {
            let known = known.get(&subtree);
            known.is_some_and(|known| known.pages.is_empty() && known.host.is_none())
        };
        let behind = |known: &HashMap<Subtree, Known>| {
            let known = known.get(&subtree);
            known.is_some_and(|known| known.alone && known.host.is_none() && known.late.is_none())
        };
        {
            let known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
            if !untold(&known) && !behind(&known) {
                return false;
            }
        }
        let Some(host) = host() else {
            return false;
        };
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        if untold(&known)
            && let Some(of) = known.get_mut(&subtree)
        {
            // Pages that find a Merk through its host alone are told
            // the host as well, where its position is said: they are
            // asked by the prefix alone too.
            let said = host.placed.then(|| host.host.clone());
            of.host = Some(host);
            drop(known);
            if let (Some(host), Some(under)) = (said, self.view().under.pages()) {
                Base::told(&**under, subtree, &host);
            }
            return true;
        }
        if behind(&known)
            && let Some(of) = known.get_mut(&subtree)
        {
            of.late = Some(host);
            return true;
        }
        false
    }

    /// Whether the session keeps a host of `subtree` that was told
    /// behind an ask by the prefix alone ([`Known::late`]): a
    /// transaction that kept the answer of such an ask asks again.
    pub(super) fn has_a_late_host(&self, subtree: Subtree) -> bool {
        let known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        known
            .get(&subtree)
            .is_some_and(|known| known.late.is_some())
    }

    /// Gives every open transaction that has written the pages
    /// `pages`, which a hand-over has just made and the newest view is
    /// read over ([`State::passed_by`]). The caller holds the commit
    /// lock and the lock of no transaction, and the lock of the
    /// published view is not held: a transaction that begins an
    /// operation meanwhile, which takes its own lock and then that
    /// one, waits for nothing this waits for. Such a transaction can
    /// come to the view over `pages` before it is given them here: it
    /// has them with that view, and takes none here.
    pub(super) fn passes(&self, pages: &Arc<dyn Epoch>) {
        if planted(Fault::PagesOfAHandOverGivenLate) {
            return;
        }
        let open: Vec<Arc<Mutex<State>>> = {
            let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
            open.retain(|state| state.strong_count() > 0);
            open.iter().filter_map(Weak::upgrade).collect()
        };
        for state in &open {
            let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
            state.passed_by(pages, &self.held_for_transactions);
        }
    }

    /// How many pages of hand-overs the open transactions of the
    /// session hold, each until its transaction goes onto it or ends.
    /// A transaction holds those of `HAND_OVERS_KEPT` hand-overs at most.
    pub fn pages_held_for_transactions(&self) -> u64 {
        self.held_for_transactions.load(Ordering::Relaxed)
    }

    /// Takes in that a transaction is open, by what it holds.
    pub(super) fn register(&self, state: &Arc<Mutex<State>>) {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        open.retain(|state| state.strong_count() > 0);
        open.push(Arc::downgrade(state));
    }

    /// Compares what the commit `version` wrote, which is published,
    /// with what every open transaction but `mine` wrote
    /// (`transactions.md` CF3): each remembers the keys it met. The
    /// caller holds the commit lock, and of the locks of transactions
    /// its own alone; the lock of the published view is not held, so a
    /// transaction that begins an operation meanwhile, which takes its
    /// own lock and then that one, waits for nothing this waits for.
    pub(super) fn meet_others(&self, mine: &Arc<Mutex<State>>, version: u64, wrote: &Wrote) {
        let others: Vec<Arc<Mutex<State>>> = {
            let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
            open.retain(|state| state.strong_count() > 0);
            open.iter().filter_map(Weak::upgrade).collect()
        };
        for other in others.iter().filter(|other| !Arc::ptr_eq(other, mine)) {
            let mut state = other.lock().unwrap_or_else(PoisonError::into_inner);
            state.meet(self, version, wrote);
        }
    }

    /// Whether a commit after the version `after` and up to the version
    /// `through` wrote `key` of `unit`. `None` where the key set of such
    /// a commit is no longer kept, which a caller takes as written.
    pub(super) fn written_since(
        &self,
        unit: Unit,
        key: &[u8],
        after: u64,
        through: u64,
    ) -> Option<bool> {
        if after >= through {
            return Some(false);
        }
        let published = self.published();
        let kept_from = (published.commits.front()).map_or(u64::MAX, |(version, _)| *version);
        if kept_from > after + 1 {
            return None;
        }
        let since = (published.commits.iter())
            .filter(|(version, _)| *version > after && *version <= through);
        // A commit that took the subtree out whole wrote every key
        // under it.
        let data = unit.column == Column::Data;
        let wrote = |wrote: &Wrote| {
            holds(&wrote.keys, unit, key)
                || (wrote.took.iter())
                    .any(|took| took.covers(&unit.subtree, data, &[]) || took.holds(unit, key))
        };
        Some(since.into_iter().any(|(_, theirs)| wrote(theirs)))
    }

    /// Whether a commit after the version `after` and up to the version
    /// `through` took out the subtree under `subtree` as a whole, or a
    /// Merk among `names`, which the subtree is below. `false` where
    /// what such a commit wrote is no longer kept.
    pub(super) fn took_since(
        &self,
        subtree: Subtree,
        names: &[super::stands::Name],
        after: u64,
        through: u64,
    ) -> bool {
        let published = self.published();
        let since = (published.commits.iter())
            .filter(|(version, _)| *version > after && *version <= through);
        let mut took = since.flat_map(|(_, theirs)| theirs.took.iter());
        took.any(|took| took.covers(&subtree, false, names))
    }

    /// Publishes the version after the newest, whose commit wrote `keys`:
    /// `write` lays the commit's writes over a view that shares with the
    /// newest everything it does not write. The caller holds the commit
    /// lock, so the newest view is the same one from the copy to the
    /// swap.
    ///
    /// The new view is made beside the published one, always. Nobody
    /// who takes a view waits for a lay, and a `write` that does not
    /// come to its end leaves the published view and its version as
    /// they were. The lock of the published view is held for the swap
    /// alone, and what the swap takes out is let go of after the lock is
    /// released: the view before, and the key set of the commit that is
    /// kept no longer.
    pub(super) fn publish(&self, wrote: Arc<Wrote>, write: impl FnOnce(&mut View)) -> Arc<View> {
        let before = self.view();
        let mut view = View::clone(&before);
        view.version += 1;
        write(&mut view);
        let view = Arc::new(view);
        let taken_out = {
            let mut published = self.published();
            published.commits.push_back((view.version, wrote));
            let oldest = match published.commits.len() > KEPT_COMMITS {
                true => published.commits.pop_front(),
                false => None,
            };
            self.latest.store(view.version, Ordering::Release);
            (
                std::mem::replace(&mut published.view, Arc::clone(&view)),
                oldest,
            )
        };
        drop((taken_out, before));
        view
    }
}

/// The Merks that a view has under prefixes, each with its prefix.
type Touched<'v> = Vec<(Subtree, &'v Arc<Standing>)>;

/// Whether `merk`, which a view has under a prefix, stands for whoever
/// reads that view: neither its name nor a name it is below is among
/// those that were left (`super::stands`).
fn stands_in(view: &View, merk: &Standing) -> bool {
    let gone = &view.subtrees.gone;
    if gone.is_empty() {
        return true;
    }
    let left = |name: &Name| gone.get(&name.bytes()).is_some();
    !left(&merk.name) && !merk.above.iter().any(left)
}

/// Whether the pages have the nodes and the flat records of `merk`
/// under `prefix`, the prefix it stands under, and under its own
/// generation.
fn lies_under(merk: &Standing, prefix: Subtree) -> bool {
    merk.pages == Some(prefix) && merk.flat_pages == Some(prefix) && merk.flat == merk.generation
}
