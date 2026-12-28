//! A session of the writer: what its transactions share.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    ops::Bound,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, MutexGuard, PoisonError, Weak,
    },
};

use lignin_format::CellAddress;
use lignin_tree::{
    layer::{of_cell, Generation, Identity, Layers, Ordered, Source},
    node::NodeHandle,
};

use super::{
    base::Base,
    error::WriterError,
    fault::{planted, Fault},
    group::GroupNamed,
    namespaces::Namespaces,
    read::Pages,
    set::{holds, Wrote},
    stands::{PagesEntry, PagesHosted, Standing, Subtrees},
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

/// One committed version of a session: what every operation that reads it
/// is answered from, with the pages under the layer.
///
/// A view shares with the view before it everything that the commit
/// between them did not write, so a commit costs by what it wrote,
/// however long the session has run. Nothing takes an entry out of this
/// layer: it holds every node and flat record that the session's commits
/// wrote, each once.
#[derive(Debug, Clone, Default)]
pub struct View {
    pub(super) version: u64,
    pub(super) nodes: Layers,
    /// The flat records the commits wrote, each put or removed, by
    /// [`flat_key`].
    pub(super) flat: Ordered<Option<Arc<[u8]>>>,
    /// What the commits entered, took out and left under the prefixes.
    pub(super) subtrees: Subtrees,
}

impl View {
    /// How many commits of the session the view holds.
    pub const fn version(&self) -> u64 {
        self.version
    }

    /// The groups of nodes the view is read through.
    pub const fn nodes(&self) -> &Layers {
        &self.nodes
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

    /// What the pages' directory holds of the subtree under `subtree`.
    fn entry(&self, subtree: Subtree) -> Result<Option<PagesEntry>, E>;

    /// What the record of `host` says of the subtree under `subtree`.
    fn hosted(
        &self,
        subtree: Subtree,
        host: &HostName,
        at: Option<NodeHandle>,
    ) -> Result<PagesHosted, E>;

    /// Whether the cell of the node under the key of `host` names the
    /// root of a Merk at the position of `host` or at a later one.
    fn hosts_any(&self, host: &HostName, at: Option<NodeHandle>) -> Result<bool, E>;
}

/// The pages as a read goes to them, asked for `1`.
pub(super) struct OfPages<'a, P: ?Sized>(pub(super) &'a P, pub(super) Asker);

impl<P: Pages + ?Sized> Asks<P::Error> for OfPages<'_, P> {
    fn who(&self) -> Asker {
        self.1
    }

    fn entry(&self, subtree: Subtree) -> Result<Option<PagesEntry>, P::Error> {
        self.0.entry(subtree)
    }

    fn hosted(
        &self,
        subtree: Subtree,
        host: &HostName,
        at: Option<NodeHandle>,
    ) -> Result<PagesHosted, P::Error> {
        self.0.hosted(subtree, host, at)
    }

    fn hosts_any(&self, host: &HostName, at: Option<NodeHandle>) -> Result<bool, P::Error> {
        self.0.hosts_any(host, at)
    }
}

/// The pages as a write reads them, asked for `1`.
pub(super) struct OfBase<'a>(pub(super) &'a dyn Base, pub(super) Asker);

impl Asks<WriterError> for OfBase<'_> {
    fn who(&self) -> Asker {
        self.1
    }

    fn entry(&self, subtree: Subtree) -> Result<Option<PagesEntry>, WriterError> {
        self.0.entry(subtree).map_err(WriterError::Base)
    }

    fn hosted(
        &self,
        subtree: Subtree,
        host: &HostName,
        at: Option<NodeHandle>,
    ) -> Result<PagesHosted, WriterError> {
        (self.0.hosted(subtree, host, at)).map_err(WriterError::Base)
    }

    fn hosts_any(&self, host: &HostName, at: Option<NodeHandle>) -> Result<bool, WriterError> {
        (self.0.hosts_any(host, at)).map_err(WriterError::Base)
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

/// What a session knows of a prefix.
struct Known {
    /// The generation it gives to the Merk that the pages have there.
    generation: Generation,
    /// What the pages hold of the subtree, once that was asked: it does
    /// not change while the session lives.
    pages: Option<Option<Arc<Standing>>>,
    /// The element that hosts the subtree, where a caller that opens
    /// the subtree by its path told it before the pages were asked,
    /// with the place of that element's cell where the caller had it.
    host: Option<ToldHost>,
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
    pub(super) at: Option<NodeHandle>,
    /// Whether the position of the subtree among those the element
    /// hosts is said. Where it is not, the position of `host` is the
    /// first that the subtree can have, and the cell of the element
    /// answers only where it names no root from there on.
    pub(super) placed: bool,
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
    /// The first page number that no cell under the layer has.
    pages: u32,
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
    pub(super) commit: Mutex<()>,
    /// The group of the newest commit, as the log of the new store
    /// would hold it (`super::group`): kept until the next commit. With
    /// it, whether that commit held a move or a clear: its group then
    /// leaves out the rows of the flat tree that the move or the clear
    /// writes.
    pub(super) group: Mutex<(Vec<u8>, bool)>,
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
    /// The transactions that are open, each by what it holds: a commit
    /// compares its key set with each of them when it is published
    /// (`transactions.md` CF3).
    open: Mutex<Vec<Weak<Mutex<State>>>>,
    counts: Counts,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("version", &self.view().version)
            .finish_non_exhaustive()
    }
}

/// How many commits a session keeps the key sets of: what a write that
/// keeps a value of the committed state is dated against
/// (`transactions.md` CF2a, CF3). A read from further back is one that
/// cannot be dated. The conflict rule itself needs none of them: a commit
/// is compared with every open transaction when it is published.
const KEPT_COMMITS: usize = 64;

impl Session {
    /// A session over pages whose numbers are below `pages`.
    pub fn over(pages: u32) -> Result<Self, WriterError> {
        Ok(Self {
            source: Source::above(pages).ok_or(WriterError::BaseTooLarge)?,
            pages: pages.max(1),
            namespaces: None,
            known: Mutex::default(),
            seen: Mutex::default(),
            published: Mutex::new(Published {
                view: Arc::default(),
                commits: VecDeque::new(),
            }),
            latest: AtomicU64::new(0),
            commit: Mutex::default(),
            group: Mutex::default(),
            base: None,
            flat_kinds: None,
            places: None,
            merk_trees: None,
            open: Mutex::default(),
            counts: Counts::default(),
        })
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

    /// The identity of the node whose cell the pages under the layer
    /// have at `address` ([`of_cell`]). A cell of a page that the session
    /// was not made over is refused: its identity is one that the
    /// session gives, or has given, to a node it makes.
    pub(super) fn of_base(&self, address: CellAddress) -> Result<Option<Identity>, WriterError> {
        let page = address.page().get();
        if page >= self.pages {
            return Err(WriterError::Base(format!(
                "a cell of the page {page} is read, and the layer was made over the pages below {}",
                self.pages
            )));
        }
        Ok(of_cell(address))
    }

    /// The identity of the node that the handle `at` names: of a node
    /// that has no cell its own, and of a cell that of [`Self::of_base`].
    pub(super) fn identity_at(&self, at: NodeHandle) -> Result<Option<Identity>, WriterError> {
        match at.has_no_cell() {
            true => Ok(of_cell(at.address())),
            false => self.of_base(at.address()),
        }
    }

    /// The newest view.
    pub fn view(&self) -> Arc<View> {
        Arc::clone(&self.published().view)
    }

    /// The first page number that no cell under the layer has.
    pub(super) const fn pages(&self) -> u32 {
        self.pages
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
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(known) = known.get(&subtree) {
            return Ok(known.generation);
        }
        let generation = self.new_generation()?;
        let (pages, host) = (None, None);
        let first = Known {
            generation,
            pages,
            host,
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

    /// What the pages hold of the subtree under `subtree`, where that
    /// was asked already: `Some(None)` where they hold none.
    pub(super) fn cached(&self, subtree: Subtree) -> Option<Option<Arc<Standing>>> {
        let known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        known.get(&subtree)?.pages.clone()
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
    fn of_pages_inside<E: From<WriterError>>(
        &self,
        subtree: Subtree,
        asks: &dyn Asks<E>,
        outside: Option<&Asked<'_>>,
    ) -> Result<Result<Option<Arc<Standing>>, Circle>, E> {
        if let Some(pages) = self.cached(subtree) {
            return Ok(Ok(pages));
        }
        if outside.is_some_and(|outside| outside.holds(subtree)) {
            return Ok(Err(Circle));
        }
        let generation = self.generation(subtree)?;
        let asked = Asked { subtree, outside };
        let (entry, listed) = match self.through_the_host(subtree, asks, &asked)? {
            Some(found) => {
                #[cfg(debug_assertions)]
                self.hold_to_the_directory(subtree, found.as_ref(), asks)?;
                (found, false)
            }
            None => {
                Counts::add(&self.counts.directory_asks[asks.who() as usize]);
                (asks.entry(subtree)?, true)
            }
        };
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
                debug_assert!(
                    !listed || above.len() == entry.above.len(),
                    "{subtree:?}: {entry:?}"
                );
                Some(Arc::new(Standing::of_pages(
                    subtree, generation, entry, above,
                )))
            }
            None => None,
        };
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        let known = known.get_mut(&subtree);
        Ok(Ok(known.and_then(|known| {
            known.pages.get_or_insert(entry).clone()
        })))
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
        let Some(namespaces) = &self.namespaces else {
            return Ok(None);
        };
        if !planted(Fault::NamespacesLeftOut)
            && let Some(entry) = namespaces.get(subtree)
        {
            Counts::add(&self.counts.among_namespaces);
            return Ok(Some(Some(entry.clone())));
        }
        let told = {
            let known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
            known.get(&subtree).and_then(|known| known.host.clone())
        };
        let Some(ToldHost { host, at, placed }) = told else {
            return Ok(None);
        };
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
            (Some(_), false) => match asks.hosts_any(&host, at)? {
                true => PagesHosted::Unsaid,
                false => PagesHosted::Nothing,
            },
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
            } => Some(PagesEntry {
                id: 0,
                above: Vec::new(),
                tree_type,
                host: Some(host),
                root_key: Some(root_key),
            }),
        };
        Counts::add(&self.counts.through_hosts);
        Ok(Some(entry))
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
        if planted(Fault::NamespacesLeftOut) {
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
    pub(super) fn tell(&self, subtree: Subtree, host: impl FnOnce() -> Option<ToldHost>) -> bool {
        if self.namespaces.is_none() || self.generation(subtree).is_err() {
            return false;
        }
        let untold = |known: &HashMap<Subtree, Known>| {
            let known = known.get(&subtree);
            known.is_some_and(|known| known.pages.is_none() && known.host.is_none())
        };
        if !untold(&self.known.lock().unwrap_or_else(PoisonError::into_inner)) {
            return false;
        }
        let Some(host) = host() else {
            return false;
        };
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        if untold(&known)
            && let Some(known) = known.get_mut(&subtree)
        {
            known.host = Some(host);
            return true;
        }
        false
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
