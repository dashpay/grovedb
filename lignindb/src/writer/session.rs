//! A session of the writer: what its transactions share.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    ops::Bound,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, MutexGuard, PoisonError, Weak,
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
        MerkStated, Ordered, Part, Root, Source, Stated, Value,
    },
    maker::group::Group as _,
};

use super::{
    base::Base,
    error::WriterError,
    fault::{planted, Fault},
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
    /// held nodes over two hand-overs.
    pub(super) refused_over_hand_overs: AtomicU64,
    /// How many hand-overs were refused because the node that hosts a
    /// Merk was stated by no commit of the group and its record in the
    /// pages did not name the Merk as it is, or because the node that
    /// hosted a Merk before a move named it still.
    refused_unstated_hosts: AtomicU64,
    /// The prefixes of the Merks whose root a commit since the last
    /// hand-over stated where the record of the host names none: the
    /// hand-over has the host name each.
    pub(super) owed_hosts: Mutex<Vec<Subtree>>,
    /// The prefixes of the Merks that the commits since the last
    /// hand-over touched: what the next hand-over goes over.
    touched: Mutex<BTreeSet<Subtree>>,
    /// The epochs of the pages that a view may still be read over, each
    /// with the pages as its views hold them: an epoch whose pages no
    /// view holds is read by nobody again.
    epochs: Mutex<Vec<(u64, Weak<dyn Epoch>)>>,
    /// Whether the pages hold only what this session handed over to
    /// them ([`Self::over_empty_pages`]): what is entered under a
    /// prefix is then what the views say, and the pages are not asked
    /// for it.
    made_every_page: bool,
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
pub type Make<'a> = dyn FnMut(&Given<'_>) -> Result<Arc<dyn Epoch>, String> + 'a;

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
}

/// How many answers of what the pages hold under one prefix a session
/// keeps before it looks for those of epochs that no view reads any
/// more. Readers of two epochs are a transaction and a cursor or a
/// snapshot that was opened before a hand-over.
const KEPT_EPOCHS: usize = 4;

/// How many commits a session keeps the key sets of: what a write that
/// keeps a value of the committed state is dated against
/// (`transactions.md` CF2a, CF3). A read from further back is one that
/// cannot be dated. The conflict rule itself needs none of them: a commit
/// is compared with every open transaction when it is published.
const KEPT_COMMITS: usize = 64;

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
            owed_hosts: Mutex::default(),
            touched: Mutex::default(),
            epochs: Mutex::default(),
            made_every_page: false,
            made_whole: Default::default(),
            outstanding: Mutex::default(),
            commit: Mutex::default(),
            group: Mutex::default(),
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

    /// A view is read over the pages `under` of the epoch `epoch` from
    /// here on.
    fn read_over(&self, epoch: u64, under: &Arc<dyn Epoch>) {
        let mut epochs = self.epochs.lock().unwrap_or_else(PoisonError::into_inner);
        epochs.retain(|(_, pages)| pages.strong_count() > 0);
        epochs.push((epoch, Arc::downgrade(under)));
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
    /// The session has to be over pages ([`Self::over_pages`]) and to
    /// know the prefix of the base Merk ([`Self::with_base`]).
    pub fn hand_over(&self, make: &mut Make<'_>) -> Result<bool, WriterError> {
        let _one_at_a_time = self.commit.lock().unwrap_or_else(PoisonError::into_inner);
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
            touched.extend(owed.iter().copied());
            touched
        };
        let counted = self.made_whole();
        let made = self.made_of(&view, &under, base, &outstanding, (&owed, &touched), make);
        let next = match made {
            Ok(next) => next,
            Err(why) => {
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
        after.under = Under(Some(next));
        let before = {
            let mut published = self.published();
            self.epoch.store(after.epoch, Ordering::Release);
            std::mem::replace(&mut published.view, Arc::new(after))
        };
        drop((before, view));
        Ok(true)
    }

    /// The epoch that `make` makes of the outstanding groups over
    /// `under`, with the identity counter that those groups end with.
    fn made_of(
        &self,
        view: &View,
        under: &Arc<dyn Epoch>,
        base: Subtree,
        outstanding: &Outstanding,
        (owed, touched): (&[Subtree], &BTreeSet<Subtree>),
        make: &mut Make<'_>,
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
        for (_, group) in groups.by_ref() {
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
        let walked: Vec<(Subtree, &Arc<Standing>)> = (touched.iter())
            .filter_map(|prefix| match view.subtrees.stands.get(prefix.as_bytes()) {
                Some(Some(merk)) => Some((*prefix, merk)),
                Some(None) | None => None,
            })
            .collect();
        #[cfg(debug_assertions)]
        Self::walks_every_named_merk(view, &stated, &walked);
        let mut whole: Vec<(Subtree, Arc<Standing>)> = Vec::new();
        for (prefix, merk) in &walked {
            if !lies_under(merk, *prefix) || owed.contains(prefix) {
                whole.push((*prefix, Arc::clone(merk)));
            }
        }
        for prefix in owed {
            if view.subtrees.stands.get(prefix.as_bytes()).is_none()
                && let Some(Some(merk)) = self.cached(*prefix, view.epoch)
            {
                whole.push((*prefix, merk));
            }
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
        for (prefix, merk) in &whole {
            let prefix = *prefix;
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
            if !stands_in(view, merk) && !Self::host_is_in_the_merk_above(view, under, merk, host)?
            {
                continue;
            }
            // The root of the Merk as the view has it, where no commit
            // of the group stated it in a record: what a commit stated
            // by its key, else what the pages name.
            // A root that an earlier commit of the group said in the
            // record of the host is no word on a Merk whose host a
            // later commit left out: the view has the root as the last
            // commit left it.
            let later = owed.contains(&prefix) && !planted(Fault::RootOfAnEarlierCommit);
            if !stated.says_root(merk.generation) || later {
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
            let marks = &view.subtrees.unreached;
            let hosted = MerkStated {
                generation: merk.generation,
                tree_type: self.kind_of(&merk.tree_type),
                unlinked: marks.get(&merk.generation.get().to_be_bytes()).is_some(),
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
            for (prefix, merk) in &walked {
                let (Some(nodes), Some(pages)) = (of_merks.get(&merk.generation), merk.pages)
                else {
                    continue;
                };
                let entries = (&stated, &group, &brought);
                let root = Self::root_in_view(view, under, entries, merk.generation, pages);
                let root = root.map_err(|why| {
                    format!(
                        "the nodes that the commits stated of the Merk under {prefix:?} are not \
                         held to its root: {why}"
                    )
                })?;
                let Some(root) = root else {
                    continue;
                };
                let alone: Vec<(Identity, Key)> = {
                    let entry = |identity| brought.get(identity).or_else(|| group.get(identity));
                    // The layer may hold an entry of a node that
                    // changed nothing, which no commit stated: whoever
                    // is given the group is given no such entry, and
                    // reaches nothing through it.
                    let mut reached = BTreeSet::new();
                    let mut ahead = vec![root.identity];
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
                let merk = (prefix, generation, Some(prefix), named.as_slice(), true);
                self.unlinked_as_rows(under, merk, &group, &mut stated, &mut gone)?;
            }
        }
        if !gone.is_empty() {
            group.lay(gone);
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
        // The nodes that it does not reach, each by its identity where
        // that is known, and by its key.
        let mut loose: Vec<(Option<Identity>, Key)> = Vec::new();
        for identity in named {
            if !reached.contains(identity)
                && let Some(record) = record_of(*identity)
            {
                loose.push((Some(*identity), record.key.clone()));
            }
        }
        if let Some((pages, identity, key)) = &below {
            if !reached.contains(identity) && group.get(*identity).is_none() {
                loose.push((Some(*identity), Key::new(key)));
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
                        && group.get(child).is_none()
                    {
                        loose.push((Some(child), link.key.clone()));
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
            // The node: its entry in the group, else its record in the
            // pages, which is found by its key.
            let entry = identity.and_then(|identity| group.get(identity));
            let (identity, record, at) = match (identity, entry) {
                (_, Some(Entry::Removed(_))) => continue,
                (Some(identity), Some(Entry::Record(record) | Entry::Hashes(record))) => {
                    let at = Below::moved(&**under, identity).or(record.cell);
                    (identity, lignin_tree::layer::Record::clone(record), at)
                }
                (identity, _) => {
                    let Some((pages, ..)) = &below else {
                        continue;
                    };
                    let Some((found, record)) = Base::find(&**under, *pages, &key)? else {
                        continue;
                    };
                    if identity.is_some_and(|identity| identity != found) {
                        continue;
                    }
                    let at = record.cell;
                    (found, record, at)
                }
            };
            if reached.contains(&identity) || !seen.insert(identity) {
                continue;
            }
            let hangs = [&record.left, &record.right].into_iter().flatten();
            let hangs =
                hangs.filter(|link| link.child.is_none_or(|child| !reached.contains(&child)));
            if leaves {
                // A node that a commit stated with nothing over it is
                // a node of the tree still: the drop takes it through
                // the records of the pages, and it is named no more.
                let on_its_way = match (at, &below, said.flatten()) {
                    (Some(_), Some((pages, of_pages, key)), Some(root)) if *of_pages == root => {
                        let root = Root {
                            identity: root,
                            hint: None,
                            key: Key::new(key),
                        };
                        let entries = (group, &*gone);
                        let way = Self::way_in_view(under, entries, *pages, &root, &record.key);
                        way.is_ok_and(|(_, found)| found == Some(identity))
                    }
                    _ => false,
                };
                match (at, on_its_way) {
                    (_, true) | (None, _) => stated.unsay(identity),
                    (Some(place), false) => {
                        let removed = (record.key.clone(), Some(place));
                        gone.put(identity, Entry::Removed(Arc::new(removed)));
                        stated.node(identity, generation);
                    }
                }
                if !on_its_way {
                    loose.extend(hangs.map(|link| (link.child, link.key.clone())));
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
            loose.extend(hangs.map(|link| (link.child, link.key.clone())));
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
    #[allow(clippy::type_complexity)]
    fn way_in_view(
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
            at = match link.child {
                Some(child) => (child, link.hint, link.key.clone()),
                None => match Base::find(&**under, pages, &link.key)? {
                    Some((child, record)) => (child, record.cell, link.key.clone()),
                    None => break None,
                },
            };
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
            let (merk, pages, above, kind) = match view.subtrees.stands.get(subtree.as_bytes()) {
                Some(Some(merk)) => {
                    let kind = self.kind_of(&merk.tree_type);
                    (merk.generation, merk.pages, merk.host.clone(), kind)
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
                    (named.generation, Some(subtree), entry.host.clone(), kind)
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
            let way = Self::way_in_view(under, entries, pages, &root, &to.key);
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
                unlinked: marks.get(&merk.get().to_be_bytes()).is_some(),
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
    /// pages did not name the Merk as it is, or because the node that
    /// hosted a Merk before a move named it still.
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
        }
    }

    /// How many transactions were refused at their commit because they
    /// held nodes over two hand-overs.
    pub fn refused_over_hand_overs(&self) -> u64 {
        self.refused_over_hand_overs.load(Ordering::Relaxed)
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

    /// Keeps the prefixes of the Merks whose root a commit stated where
    /// the record of the host names none, of those that a commit stated
    /// anew, and of those of which a commit stated a node and nothing
    /// of the host, for the next hand-over.
    pub(super) fn owe_hosts(&self, prefixes: Vec<Subtree>) {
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
    /// was asked already of the epoch `epoch` of them: `Some(None)`
    /// where they hold none. An answer of other pages is none for that
    /// reader.
    pub(super) fn cached(&self, subtree: Subtree, epoch: u64) -> Option<Option<Arc<Standing>>> {
        let known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        let known = known.get(&subtree)?;
        let at = known.pages.binary_search_by_key(&epoch, |(of, _)| *of);
        at.ok().map(|at| known.pages[at].1.clone())
    }

    /// [`Self::cached`], and what the session can say of the epoch
    /// `epoch` with no read where that was not asked: pages that hold
    /// only what the session handed over hold nothing that a view does
    /// not say, whichever epoch they are of. A transaction that goes
    /// onto the pages of another epoch at its commit has asked those
    /// pages nothing.
    pub(super) fn held_by_pages(
        &self,
        subtree: Subtree,
        epoch: u64,
    ) -> Option<Option<Arc<Standing>>> {
        let views_say = self.made_every_page
            && !planted(Fault::PagesSayWhatIsEntered)
            && !planted(Fault::PagesOfAnotherEpochUnasked);
        self.cached(subtree, epoch).or(views_say.then_some(None))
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
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(known) = known.get_mut(&subtree) else {
            return Ok(Ok(None));
        };
        // An answer is kept by the epoch of the pages that gave it.
        let epoch = asks.epoch();
        let pages = match known.pages.binary_search_by_key(&epoch, |(of, _)| *of) {
            Ok(at) => known.pages[at].1.clone(),
            Err(at) => {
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
    pub(super) fn tell(&self, subtree: Subtree, host: impl FnOnce() -> Option<ToldHost>) -> bool {
        if !self.tells_hosts() || self.numbered(subtree, false).is_err() {
            return false;
        }
        let untold = |known: &HashMap<Subtree, Known>| {
            let known = known.get(&subtree);
            known.is_some_and(|known| known.pages.is_empty() && known.host.is_none())
        };
        if !untold(&self.known.lock().unwrap_or_else(PoisonError::into_inner)) {
            return false;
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
