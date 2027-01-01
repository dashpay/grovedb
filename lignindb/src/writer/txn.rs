//! A transaction of the writer.

use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::{btree_map, BTreeMap, BTreeSet, HashMap, HashSet},
    ops::Bound,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, MutexGuard, PoisonError,
    },
};

use lignin_tree::layer::{
    Below, Brought, Changed, Entry, Generation, Handle, HostedMerk, HostedRoot, Hosts, IdMap,
    Identity, Key, Link, Part, Place, Record, Root, Side, Small, Value,
};

use super::{
    after::{self, After},
    base::Base,
    error::{Unlogged, WriterError},
    fault::{fail_where_planted, planted, Fault},
    group, loose,
    over::Epoch,
    read::{Flat, Pages, Read},
    session::{
        flat_key, Asker, Asks, Counts, FlatPart, OfBase, OfPages, Passed, Session, ToldHost, View,
        HAND_OVERS_KEPT,
    },
    set::{self, Dated, Held, Keys, Wrote, WroteUnder},
    stands::{
        Dropped, Entered, First, Name, Own, OwnUnder, PagesEntry, PagesHosted, Standing, Stood,
        Took,
    },
};
use crate::savepoint::SavepointError;
use crate::scope::table::{Lineage, Refused, ScopeId, Scopes, Who};
use crate::txn::{
    Batch, BatchError, Column, Differs, HostName, HostPut, Hosted, LinkPut, MerkWrite, NodePut,
    RecordWrite, RootPut, StandIns, Subtree, SubtreeWrite, Unit, ValuePut,
};

/// The node that hosts a Merk as it is committed now, for a group that
/// states it with nothing of it changed ([`Txn::host_now`]).
struct HostNow {
    /// The Merk that the node is in.
    parent: Arc<Standing>,
    /// The generation that the nodes of that Merk are committed under.
    merk: Generation,
    /// The node, where one is found under the key.
    node: Option<Identity>,
    /// The record of the node, where the group has to bring it: the
    /// transaction states nothing of the node, and the group brings it
    /// not yet.
    bring: Option<(Identity, Record)>,
}

/// A node of which the transaction changed what it hosts with no word
/// in a record of the node: the Merks that its moves took from under
/// it, and those that it entered under it or that a clear of it left
/// there, each with its place and its prefix.
struct Changing {
    host: HostName,
    left: Vec<Generation>,
    entered: Vec<(u8, Subtree, Arc<Standing>)>,
}

impl Changing {
    /// Where `host` is among `changing`, which holds it from here on.
    fn of(changing: &mut Vec<Self>, host: &HostName) -> usize {
        let same = |known: &Self| known.host.subtree == host.subtree && known.host.key == host.key;
        changing.iter().position(same).unwrap_or_else(|| {
            changing.push(Self {
                host: host.clone(),
                left: Vec::new(),
                entered: Vec::new(),
            });
            changing.len() - 1
        })
    }
}

/// A Merk that stands for a transaction under a host whose node names
/// it no more ([`State::let_go`]).
struct Unnamed {
    subtree: Subtree,
    merk: Arc<Standing>,
    /// Whether it is the Merk that is committed under the prefix, and
    /// not one that the transaction entered itself.
    committed: bool,
    /// Whether a flat record of the transaction took the node of its
    /// host.
    taken: bool,
}

/// A host that a transaction removed, or wrote with what it hosts: the
/// prefix of its Merk, its key, the Merks that its record names, with
/// `None` where the node is removed, and the node as the transaction
/// holds it, where it holds a record of it.
type WrittenHost<'a> = (Subtree, &'a [u8], Option<&'a [HostedMerk]>, Option<Handle>);

/// The record that says what a node hosts from a commit on, which the
/// commit made of the newest record of the node ([`Txn::commit`]).
struct HostingNow {
    node: Identity,
    /// The generation that the nodes of the node's Merk are committed
    /// under, and the prefix of that Merk.
    merk: Generation,
    subtree: Subtree,
    record: Arc<Record>,
}

/// What the application of a batch reports.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Applied {
    /// For each written node, in the order of the batch, the handle that
    /// names it from here on: its cell's, or one of a node with no cell.
    pub nodes: Vec<Handle>,
}

/// What the handles that staged a batch held beside it, for the
/// transaction that the batch waited for.
///
/// A handle makes its change set from what it read. The stamp says
/// whether the transaction is still as the handle read it
/// ([`Txn::stamp`]): where it is, each written node is the one its handle
/// named, and nothing is looked for. Where it is not, or no stamp is
/// told, the batch is applied by key in everything: each node and each
/// child a link names is found again by its key, and a node that keeps
/// its value takes the bytes its handle held.
#[derive(Clone, Copy)]
pub struct Staged<'a> {
    /// The stamp that every handle which staged into the batch saw when
    /// it was opened, or `None` where two of them saw different ones or
    /// none was told. A batch with none is applied by key, and a value
    /// that it keeps is dated by the stamp of the handle that held it
    /// ([`Kept::stamp`]); a keep of a committed value whose handle told
    /// no stamp is refused, as one that names no read
    /// (`BatchError::NoRead`).
    pub stamp: Option<(u64, u64)>,
    /// The oldest stamp among those that the handles which staged into
    /// the batch saw when they were opened, where one of them told one.
    /// A value that the batch states over a node which hosts a Merk is
    /// dated at it where the handles saw different stamps
    /// (`transactions.md` CF9).
    pub oldest: Option<(u64, u64)>,
    /// What the handle of a staged put that keeps the value of the node
    /// under a key of a Merk held of that value.
    pub kept: &'a dyn Fn(Subtree, &[u8]) -> Option<Kept<'a>>,
    /// Whether the handle that staged the put of the node under a key of
    /// a Merk made the node: its Merk had no node under the key as the
    /// handle read it. Such a put takes a new identity and nothing is
    /// looked up for it, where the transaction is as the handle read it,
    /// the batch is tight, and every application of the session before
    /// it was made as its handles read and tight: only then is a key
    /// that a handle does not find in its Merk a key with no node.
    pub made: &'a dyn Fn(Subtree, &[u8]) -> bool,
    /// Whether the nodes of each Merk of the batch are one change set of
    /// one handle, as that handle's Merk made it. A batch that is not,
    /// or that is applied by key, can leave a record under a key that
    /// the tree of its Merk does not reach.
    pub tight: bool,
}

/// The value of a node as the handle held it that staged a put which
/// keeps it.
#[derive(Debug, Clone, Copy)]
pub struct Kept<'a> {
    /// The value's bytes.
    pub bytes: &'a [u8],
    /// The version the handle read the value at, where that is not the
    /// version of its stamp.
    pub read: Option<u64>,
    /// The stamp the handle was opened under, where the batch tells none
    /// for all its handles: two of them saw different ones.
    pub stamp: Option<(u64, u64)>,
}

impl std::fmt::Debug for Staged<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Staged")
            .field("stamp", &self.stamp)
            .finish_non_exhaustive()
    }
}

fn no_value(_: Subtree, _: &[u8]) -> Option<Kept<'static>> {
    None
}

const fn not_made(_: Subtree, _: &[u8]) -> bool {
    false
}

impl Staged<'static> {
    /// A batch of which nothing is told: it is applied by key.
    pub const UNTOLD: Self = Self {
        stamp: None,
        oldest: None,
        kept: &no_value,
        made: &not_made,
        tight: false,
    };

    /// A batch whose handles all saw `stamp` and held no value: each of
    /// its Merks one change set of one handle.
    pub const fn at(stamp: (u64, u64)) -> Self {
        Self {
            stamp: Some(stamp),
            oldest: None,
            kept: &no_value,
            made: &not_made,
            tight: true,
        }
    }
}

/// How a commit ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Committed {
    /// The transaction had written nothing: no version was taken.
    Empty,
    /// The writes are the version with this number.
    Published(u64),
}

/// What a write changed, for the rewind that takes it back.
enum Undo {
    /// What the transaction held of a node before.
    Node(Identity, Option<Entry>),
    /// What it noted of a key before.
    Note(Generation, Key, Option<Option<Identity>>),
    /// A record key that it had not written before.
    Date(Unit, Key),
    /// What its newest write of a record key was before.
    Held(Unit, Key, Held),
    /// A record key whose kept value it had not taken to be met before
    /// (`transactions.md` CF2a).
    Taken(Unit, Key),
    /// What it held of a flat record before.
    Flat((Unit, Box<[u8]>), Option<Option<Arc<[u8]>>>),
    /// What it held of a prefix before.
    Stands(Subtree, Option<OwnUnder>),
    /// A name that it had not left before.
    Gone(Name),
    /// One of what it took out as a whole, by its number.
    Took(u64),
    /// What it held as the root of a Merk before.
    Root(Generation, Option<Option<Key>>),
    /// A subtree that it found not entered under a node. It is kept
    /// outside the entry, which stays as small as the others make it.
    Look(Box<Look>),
    /// A subtree that an enter if absent of it had not found before.
    Found(Subtree),
    /// It kept under the second Merk what it kept under the first.
    Renoted(Generation, Generation),
    /// What it had stated anew of a subtree before.
    Anew(Subtree, Option<(Small, Option<u8>)>),
    /// A Merk that it had not taken to hold a record which its tree
    /// does not reach before.
    Unreached(Generation),
    /// A batch that it took with a node under this subtree which hosts
    /// a Merk and which no node links.
    LeftHost(Subtree),
    /// A pending mark that it set, or with `false` took off. It is kept
    /// outside the entry, as a look is.
    Pending(Box<(bool, Subtree, Key)>),
}

/// What the application of a batch is told of its subtrees, which are
/// applied before the rest of it: the subtrees that it entered a Merk
/// under, those that a move of it brought a Merk to, where it took
/// a subtree out, what stood under the prefix of each of its change
/// sets before, in their order, and the nodes that hosted, before the
/// batch, the Merks that its moves took.
type Named<'a> = (
    &'a [Subtree],
    &'a [Subtree],
    Option<&'a [Option<Under>]>,
    &'a [HostName],
);

/// How a transaction reads and writes the nodes under a prefix
/// (`super::stands`).
#[derive(Debug, Clone, Copy)]
pub(super) struct Under {
    /// The generation that its own changed nodes there are kept under:
    /// that of the Merk it entered there itself, else that of the
    /// committed one.
    pub(super) own: Generation,
    /// The generation of the Merk that is committed there, where one
    /// stands for the transaction.
    pub(super) committed: Option<Generation>,
    /// The prefix under which the pages have the nodes of that Merk,
    /// where they have them.
    pub(super) pages: Option<Subtree>,
    /// Whether the Merk is the first that its prefix has had
    /// (`Standing::first`), and the only one that stands there for the
    /// transaction: a place that was kept for a key under the prefix
    /// names a node of it.
    pub(super) first: bool,
}

/// What a read by the key finds of a node ([`State::by_key_at`]).
enum ByKey {
    /// No node is under the key.
    None,
    /// The node and its record, as the transaction or the view holds
    /// it.
    Entry(Identity, Arc<Record>),
    /// Neither holds anything of the key: the pages' node, under the
    /// prefix they have the Merk under, where they have it.
    Pages(Option<Subtree>),
}

/// What a read of a node begins with.
pub(super) struct Reading {
    /// The version the read is made at.
    pub(super) version: u64,
    /// For a transaction that a commit has met, its own newest write of
    /// the key: the identity of its node with what the transaction
    /// reads of that node outside the pages, or `Some(None)` where it
    /// removed the key. The entry is taken where the read begins: the
    /// transaction is not held against the commits a second time for
    /// it.
    pub(super) wrote: Option<Option<(Identity, Option<Entry>)>>,
    /// Whether a subtree is entered under the prefix for the
    /// transaction.
    pub(super) entered: bool,
    /// The prefix under which the pages have the nodes of the Merk that
    /// stands there, where they have them.
    pub(super) pages: Option<Subtree>,
    /// Whether a place that a caller kept names a node of the Merk that
    /// stands: no Merk was left, as this transaction has them, or the
    /// Merk is the first that its prefix has had.
    pub(super) places: bool,
    /// Whether the pages are to be asked what they hold of the subtree
    /// that the host is in, before the record of the host is read: the
    /// transaction or its view holds something of the subtrees.
    pub(super) asks_host: bool,
    /// Whether a commit has met the transaction and a move of it
    /// decides what is under the prefix: the read is refused.
    pub(super) moved: bool,
}

/// What a transaction holds.
#[derive(Default)]
pub(super) struct State {
    /// The view of the transaction's last operation.
    view: Arc<View>,
    /// The epoch of the pages that every place which the transaction
    /// holds is of. It follows the view over the hand-overs that the
    /// transaction goes through with the pages of each, which makes
    /// its places exact ([`Self::onto_other_pages`]), and over any
    /// hand-over while the transaction holds no place. It stays behind
    /// where the transaction went over a hand-over whose pages it did
    /// not have while it held a place.
    from_epoch: u64,
    /// Whether the transaction reads one version: its view is the one
    /// it was made at, and it takes no write (`Txn::at_one_version`).
    reads_one_version: bool,
    /// The version through which the commits outside the transaction
    /// were compared with what it wrote: by the commits themselves as
    /// they were published, or by an operation of the transaction that
    /// came before such a comparison.
    through: u64,
    /// What the count was when the transaction last ended: a batch
    /// whose handles were opened before that names reads that cannot be
    /// dated.
    since: u64,
    own: Part,
    flat: FlatPart,
    /// What the transaction entered, took out and left itself.
    subtrees: Own,
    /// What it took out as a whole, each a write of every key under it
    /// (`transactions.md` CF5).
    took: Vec<Took>,
    /// The subtrees that a batch of the transaction found not entered
    /// under a node, each with the subtree and the key of that node: a
    /// drop if entered that took nothing, and a statement that the
    /// subtree is not under the node. The commit is refused where one is
    /// entered under its node then (`transactions.md` CV9a).
    looks: Vec<Look>,
    /// The subtrees that an enter if absent of the transaction found
    /// committed as it states them, each with the Merk it found. Such
    /// an enter is a statement of the transaction all the same: once a
    /// commit beside it has taken the subtree out, the transaction has
    /// the subtree entered itself, as the enter states it
    /// ([`Txn::lay_found`]), and its commit holds the enter against what
    /// is committed under the prefix then (`transactions.md` CV9a).
    found: Vec<(Subtree, Arc<Standing>)>,
    /// Whether the subtrees of a batch are being applied: each change
    /// says what it was, so that a batch that is refused after them
    /// leaves nothing of them.
    applying: bool,
    /// The record keys the transaction wrote, with their dates and its
    /// newest write of each.
    keys: Keys,
    /// The records that reads of this transaction found in the pages, by
    /// the identity of each node. A transaction reads the pages of one
    /// epoch until it goes onto a view over other pages, and gives
    /// these records up there: so each stands for the page's while the
    /// transaction holds it, and the application of a write asks it
    /// where it would read the page.
    seen: IdMap<Arc<Record>>,
    /// How many marks its record keys have that fail its commit: of a
    /// commit outside the transaction that met a key, and of a kept
    /// value that is taken to be met.
    met: usize,
    /// Where a node was last found by its key.
    places: HashMap<(Subtree, Key), Handle>,
    /// What each write under a mark changed, the newest last. Empty
    /// while no mark is open.
    undo: Vec<Undo>,
    /// The savepoints, each the length the undo list had when it was
    /// set (`transactions.md` WT8).
    savepoints: Vec<usize>,
    /// The open undo scopes, each such a length too (WT8a). Every one
    /// is newer than every savepoint.
    undo_scopes: Vec<usize>,
    /// Whether a savepoint was asked for inside an undo scope.
    poisoned: bool,
    /// A count that every applied write and every rewind raises, and
    /// nothing lowers.
    count: u64,
    /// How many entries `took` has had.
    taken: u64,
    /// What the session says of the Merk that the pages have under a
    /// prefix, as far as this transaction asked: its generation, and
    /// whether the pages hold a subtree there, once that was asked.
    /// Both are the session's for good, so a read and a write under a
    /// prefix that was asked before take no lock of the session and
    /// hash nothing.
    known: RefCell<BTreeMap<Subtree, (Generation, Option<bool>)>>,
    /// The same of the prefix that was asked last.
    last: Cell<Option<(Subtree, Generation, Option<bool>)>>,
    /// How the transaction reads and writes under each prefix that it
    /// resolved since what it holds of the subtrees, or its view, last
    /// changed ([`Self::under`]): the answer holds until one of them
    /// changes again.
    resolved: RefCell<BTreeMap<Subtree, Option<Under>>>,
    /// The same of the prefix that was resolved last.
    resolved_last: Cell<Option<(Subtree, Option<Under>)>>,
    /// Whether the data column of a subtree may hold a node
    /// ([`Self::holds_nodes`]), as it was last asked: with the count
    /// and the version of the view it was asked at. The answer holds
    /// while both stand.
    nodes_under: Cell<Option<(u64, u64, Subtree, bool)>>,
    /// What stands under each prefix, as the transaction last worked it
    /// out ([`Self::stood`]). The answer holds until the transaction
    /// leaves a name or takes a subtree out, rewinds, or takes a commit
    /// in; under one prefix alone it holds until the transaction
    /// enters a Merk there.
    standing: RefCell<BTreeMap<Subtree, Stood>>,
    /// The Merks, by the generations the transaction writes them
    /// under, that may hold a record which their tree does not reach:
    /// the transaction applied a batch to each by key, or one that was
    /// not tight.
    unreached: BTreeSet<Generation>,
    /// The subtrees under which a batch that the transaction took
    /// leaves a node which hosts a Merk with no link to it. Such a
    /// batch is taken only while a commit outside has met the
    /// transaction or the batch, and no commit publishes it
    /// ([`Txn::commit`]).
    left_hosts: Vec<Subtree>,
    /// The pending marks that stand: the elements, each by its subtree
    /// and its key, that a write stopped below (`transactions.md`
    /// SC9). No commit is taken while one stands (CM1).
    pending: BTreeSet<(Subtree, Key)>,
    /// The nodes that the transaction holds an entry of, each with the
    /// generation of the Merk it was written into, in the order of
    /// their first writes: what its commit states, Merk by Merk
    /// (`super::group`).
    laid: Vec<(Generation, Identity)>,
    /// The write scopes of the transaction: which are open, and what
    /// each claims (`transactions.md` section 9).
    scopes: Scopes,
    /// What the writes of each open write scope changed, the newest
    /// last: an undo list of its own, which stands in `undo` for each
    /// call that is made through the scope.
    scoped: Vec<(ScopeId, Vec<Undo>)>,
    /// The write scope that the call which holds the state is made
    /// through.
    within: Option<ScopeId>,
    /// The pages of the hand-overs that were made since the
    /// transaction last went onto the pages of one, the oldest first,
    /// where it had written by then ([`Self::passed_by`]): each has
    /// the list of the places that its hand-over gave. The transaction
    /// goes through them in their order where it goes onto the newest
    /// ([`Self::onto_other_pages`]), and lets them go there and where
    /// it ends.
    passed: Vec<Passed>,
    /// Whether more hand-overs were made since then than a transaction
    /// is given the pages of ([`HAND_OVERS_KEPT`]): it holds none of
    /// them any more.
    behind: bool,
}

impl State {
    /// A transaction that has written nothing and reads `view`, with the
    /// count `count`.
    fn fresh(view: Arc<View>, count: u64) -> Self {
        Self {
            through: view.version,
            since: count,
            count,
            from_epoch: view.epoch,
            view,
            ..Self::default()
        }
    }

    /// Takes in what the commit `version` wrote, as that commit is
    /// published: the keys of it that the transaction first wrote before
    /// are met (`transactions.md` CF2, CF3), and so is what either took
    /// out as a whole where the other wrote under it (CF5). A commit that
    /// an operation of the transaction compared already, and one that
    /// is not the next, is left to that operation.
    pub(super) fn meet(&mut self, session: &Session, version: u64, theirs: &Wrote) {
        if version == self.through + 1 {
            if !planted(Fault::CommitsNotCompared) {
                self.met += self.compare(session, version, theirs);
            }
            self.through = version;
        }
    }

    /// Compares what the commit `version` wrote with what the
    /// transaction wrote, and gives back how many marks that makes: a
    /// key of both (CF2), and what either took out as a whole against
    /// what the other wrote under it (CF5).
    fn compare(&mut self, session: &Session, version: u64, theirs: &Wrote) -> usize {
        let mut met = set::meet(&mut self.keys, version, &theirs.keys);
        if !theirs.took.is_empty() {
            // What they took out meets every entry that the transaction
            // made before under one of those prefixes, and under a
            // subtree that it found below one of those Merks at its
            // last look at the committed state.
            let written: BTreeSet<Subtree> = self.keys.keys().map(|unit| unit.subtree).collect();
            for subtree in written {
                let above = self.above(session, subtree);
                for column in Column::ALL {
                    let data = column == Column::Data;
                    if !(theirs.took.iter()).any(|took| took.covers(&subtree, data, &above)) {
                        continue;
                    }
                    let dated = self.keys.get_mut(&Unit::new(column, subtree));
                    for dated in dated.into_iter().flat_map(BTreeMap::values_mut) {
                        if !dated.met && dated.first < version {
                            dated.met = true;
                            met += 1;
                        }
                    }
                }
            }
        }
        // A range of flat records that they removed meets every entry
        // that the transaction made before under a key in it.
        for (unit, start, end) in theirs.took.iter().filter_map(|took| took.range.as_ref()) {
            let Some(dated) = self.keys.get_mut(unit) else {
                continue;
            };
            let from = Key::new(start);
            let in_range = dated
                .range_mut(from..)
                .take_while(|(key, _)| end.as_deref().is_none_or(|end| key.as_slice() < end));
            for (_, dated) in in_range {
                if !dated.met && dated.first < version {
                    dated.met = true;
                    met += 1;
                }
            }
        }
        // What the transaction took out is a write of every key under
        // it: a commit that wrote one of them, or took out a subtree
        // among them, meets it.
        for mine in &mut self.took {
            if mine.met || mine.first >= version {
                continue;
            }
            // A range of flat records that it removed, against a key in
            // it that they wrote.
            let in_range = mine.range.as_ref().is_some_and(|(unit, start, end)| {
                theirs.keys.get(unit).is_some_and(|keys| {
                    let mut from = keys.range(Key::new(start)..);
                    let first = from.next();
                    first.is_some_and(|(key, _)| {
                        end.as_deref().is_none_or(|end| key.as_slice() < end)
                    })
                })
            });
            if in_range {
                mine.met = true;
                met += 1;
                continue;
            }
            let wrote = theirs.under.iter().any(|under| {
                (under.data && mine.covers(&under.subtree, true, &under.above))
                    || (under.other && mine.covers(&under.subtree, false, &under.above))
            });
            let took = theirs.took.iter().any(|took| mine.meets(took));
            if wrote || took {
                mine.met = true;
                met += 1;
            }
        }
        met
    }

    /// The names of the Merks that the transaction found `subtree`
    /// below at its last look at the committed state: what a commit
    /// that takes one of them out meets the transaction's entries under
    /// the subtree by (CF5). A subtree that the transaction entered if
    /// it was absent is held to the names its enter recorded, which are
    /// those of the Merk its stated host is in and of the Merks above
    /// that; one that it entered as new records none.
    fn above(&self, session: &Session, subtree: Subtree) -> Box<[Name]> {
        let held = self.subtrees.stands.get(&subtree);
        match held.and_then(|held| held.merk.as_ref()) {
            Some(own) if own.if_absent => own.above.clone(),
            Some(_) => Box::default(),
            None => self.committed_above(session, subtree),
        }
    }

    /// The names that what is committed under `subtree` is below, as
    /// the transaction last saw it.
    fn committed_above(&self, session: &Session, subtree: Subtree) -> Box<[Name]> {
        let committed = match self.view.subtrees.stands.get(subtree.as_bytes()) {
            Some(entry) => entry.clone(),
            None => session.asked(subtree, self.view.epoch).flatten(),
        };
        committed.map_or_else(Box::default, |entry| entry.above.clone())
    }

    /// The names that the Merk which the transaction writes into under
    /// `subtree` is below: what a commit of the transaction says of
    /// each subtree it wrote a key under.
    fn lineage(&self, session: &Session, subtree: Subtree) -> Box<[Name]> {
        let held = self.subtrees.stands.get(&subtree);
        match held.and_then(|held| held.merk.as_ref()) {
            Some(own) => own.above.clone(),
            None => self.committed_above(session, subtree),
        }
    }

    /// The generation that the session gives the Merk of the pages
    /// under `subtree`.
    fn generation(&self, session: &Session, subtree: Subtree) -> Result<Generation, WriterError> {
        if let Some((last, generation, _)) = self.last.get()
            && last == subtree
        {
            return Ok(generation);
        }
        let mut known = self.known.borrow_mut();
        let held = match known.get(&subtree) {
            Some(held) => *held,
            None => {
                let held = (session.generation_at(&self.view, subtree)?, None);
                known.insert(subtree, held);
                held
            }
        };
        self.last.set(Some((subtree, held.0, held.1)));
        Ok(held.0)
    }

    /// The generation that the session gives the Merk of the pages
    /// under `subtree`, and whether the pages hold a subtree there:
    /// asked through `read` once in a session.
    fn in_pages(
        &self,
        session: &Session,
        subtree: Subtree,
        read: &dyn Asks<WriterError>,
    ) -> Result<(Generation, bool), WriterError> {
        if let Some((last, generation, Some(entered))) = self.last.get()
            && last == subtree
        {
            return Ok((generation, entered));
        }
        let mut known = self.known.borrow_mut();
        if let Some((generation, Some(entered))) = known.get(&subtree).copied() {
            self.last.set(Some((subtree, generation, Some(entered))));
            return Ok((generation, entered));
        }
        let pages = session.of_pages(subtree, read)?;
        let generation = match &pages {
            Some(pages) => pages.generation,
            None => session.generation_at(&self.view, subtree)?,
        };
        let entered = pages.is_some();
        known.insert(subtree, (generation, Some(entered)));
        self.last.set(Some((subtree, generation, Some(entered))));
        Ok((generation, entered))
    }

    /// Whether the transaction and its view hold nothing of the
    /// subtrees: every prefix then has the Merk that the pages have
    /// there, and nothing is asked.
    fn quiet(&self) -> bool {
        self.subtrees.is_empty() && self.view.subtrees.is_empty()
    }

    /// Whether `entry` stands for the transaction: neither its name nor
    /// a name it is below was left, by the transaction itself or, for a
    /// Merk that is `committed`, by a commit of its view.
    ///
    /// A committed Merk stands no more for it either where it is below
    /// what is committed now under a prefix that the transaction
    /// dropped: a commit outside may have made the subtree there again
    /// since, and the transaction's drop is of every record under the
    /// prefix and below it, whoever wrote it (`transactions.md` CV9,
    /// RD3).
    fn stands(&self, entry: &Standing, committed: bool) -> bool {
        let theirs = match committed {
            true => Some(&self.view.subtrees.gone).filter(|gone| !gone.is_empty()),
            false => None,
        };
        if self.subtrees.gone.is_empty() && theirs.is_none() {
            return true;
        }
        let left = |name: &Name| {
            self.subtrees.gone.contains(name)
                || theirs.is_some_and(|gone| gone.get(&name.bytes()).is_some())
        };
        if left(&entry.name) || entry.above.iter().any(left) {
            return false;
        }
        if !committed || entry.above.is_empty() {
            return true;
        }
        // The names of what is committed now under the prefixes that
        // the transaction dropped, where a commit entered it since the
        // drop: its own drop left the name of what stood then.
        let dropped = self.subtrees.stands.iter().filter(|(_, held)| held.taken);
        let mut since = dropped.filter_map(|(subtree, _)| {
            let committed = self.view.subtrees.stands.get(subtree.as_bytes())?;
            committed.as_ref().map(|committed| committed.name)
        });
        !since.any(|name| entry.above.contains(&name))
    }

    /// Whether a subtree is committed under `subtree` in the view of
    /// the transaction, whatever the transaction did under the prefix
    /// itself.
    fn committed_stands(&self, session: &Session, subtree: Subtree) -> bool {
        self.committed_under(session, subtree).is_some()
    }

    /// The subtree that is committed under `subtree` in the view of
    /// the transaction, whatever the transaction did under the prefix
    /// itself.
    fn committed_under(&self, session: &Session, subtree: Subtree) -> Option<Arc<Standing>> {
        let committed = match self.view.subtrees.stands.get(subtree.as_bytes()) {
            Some(entry) => entry.clone(),
            None => session.asked(subtree, self.view.epoch).flatten(),
        };
        committed.filter(|entry| {
            let gone = &self.view.subtrees.gone;
            let left = |name: &Name| gone.get(&name.bytes()).is_some();
            !left(&entry.name) && !entry.above.iter().any(left)
        })
    }

    /// What stands under `subtree` for the transaction
    /// (`super::stands`): the Merk it entered there itself, and the one
    /// that is committed there. What the pages hold of the subtree was
    /// asked before, by the read or the write that this is for.
    ///
    /// The answer is kept ([`Self::standing`]) and given again until
    /// something that decides it changes.
    fn stood(&self, session: &Session, subtree: Subtree) -> Result<Stood, WriterError> {
        if let Some(kept) = self.standing.borrow().get(&subtree) {
            #[cfg(test)]
            self.hold_standing(session, subtree, kept);
            return Ok(kept.clone());
        }
        let stood = self.stood_afresh(session, subtree)?;
        (self.standing.borrow_mut()).insert(subtree, stood.clone());
        Ok(stood)
    }

    /// In a test build: what is kept of what stands under `subtree` is
    /// what is worked out afresh, wherever it is given, unless a
    /// planted fault keeps it over a change.
    #[cfg(test)]
    fn hold_standing(&self, session: &Session, subtree: Subtree, kept: &Stood) {
        // Behind an ask that failed nothing is worked out afresh: the
        // operation is refused.
        if Fault::OF_STANDING.into_iter().any(planted) || session.unread().is_some() {
            return;
        }
        let afresh = match self.stood_afresh(session, subtree) {
            Ok(afresh) => afresh,
            // An ask of this working out failed.
            Err(_) if session.unread().is_some() => return,
            Err(error) => panic!("what stands is worked out: {error}"),
        };
        assert!(
            kept.own == afresh.own && kept.committed == afresh.committed,
            "what stands under {subtree:?} is kept as {kept:?} and is {afresh:?}"
        );
    }

    /// Whether what the transaction keeps of what stands under
    /// `subtree` is what it works out afresh: so where it keeps
    /// nothing of the prefix.
    #[cfg(test)]
    fn keeps_what_stands(&self, session: &Session, subtree: Subtree) -> bool {
        let kept = self.standing.borrow().get(&subtree).cloned();
        kept.is_none_or(|kept| {
            let afresh = self.stood_afresh(session, subtree);
            afresh.is_ok_and(|afresh| kept.own == afresh.own && kept.committed == afresh.committed)
        })
    }

    /// What stands under `subtree` for the transaction, worked out
    /// from what it holds of the subtrees and from its view.
    fn stood_afresh(&self, session: &Session, subtree: Subtree) -> Result<Stood, WriterError> {
        let held = self.subtrees.stands.get(&subtree);
        let own = held.and_then(|held| held.merk.as_ref());
        // What a clear left of a subtree that the transaction did not
        // enter itself is that subtree with no node: it stands while a
        // subtree is committed under the prefix, and has the host, the
        // tree type and the Merks above of the one that is committed
        // there now, which a commit may have made again since.
        let own = own.filter(|entry| self.stands(entry, false));
        let own = match own {
            Some(own) if own.cleared => self.committed_under(session, subtree).map(|now| {
                let same = now.host == own.host
                    && now.tree_type == own.tree_type
                    && now.above == own.above;
                match same {
                    true => Arc::clone(own),
                    false => Arc::new(Standing {
                        host: now.host.clone(),
                        tree_type: now.tree_type.clone(),
                        above: now.above.clone(),
                        ..Standing::clone(own)
                    }),
                }
            }),
            own => own.cloned(),
        };
        // What is committed under the prefix of a Merk that was
        // cleared was asked for that.
        session.asks_read()?;
        let of_pages = || {
            let asked = session.held_by_pages(subtree, self.view.epoch);
            asked.ok_or_else(|| session.not_asked())
        };
        let committed = match self.view.subtrees.stands.get(subtree.as_bytes()) {
            Some(entry) => entry.clone(),
            None => of_pages()?,
        };
        // What the transaction took out itself is not there for it,
        // whatever is committed under the prefix.
        let taken = held.is_some_and(|held| held.taken);
        let committed = committed.filter(|entry| !taken && self.stands(entry, true));
        // What the transaction stated anew of the subtree is said of
        // whatever stands under the prefix.
        let (own, committed) = match self.subtrees.anew.get(&subtree) {
            Some((tree_type, position)) => {
                let anew = |merk: Arc<Standing>| {
                    let host = merk.host.clone().map(|host| HostName {
                        position: position.unwrap_or(host.position),
                        ..host
                    });
                    Arc::new(Standing {
                        tree_type: tree_type.clone(),
                        host,
                        ..Standing::clone(&merk)
                    })
                };
                (own.map(anew), committed.map(anew))
            }
            None => (own, committed),
        };
        if planted(Fault::EntryWhateverItsGeneration)
            && let Some(pages) = of_pages()?
        {
            let committed = match committed {
                Some(made) if made.pages.is_none() => Arc::new(Standing {
                    pages: Some(subtree),
                    ..Standing::clone(&made)
                }),
                Some(committed) => committed,
                None => pages,
            };
            return Ok(Stood {
                own,
                committed: Some(committed),
            });
        }
        Ok(Stood { own, committed })
    }

    /// How the transaction reads and writes the nodes under `subtree`,
    /// or `None` where nothing is entered there. Nothing is asked while
    /// the transaction and its view hold nothing of the subtrees.
    fn under(&self, session: &Session, subtree: Subtree) -> Result<Option<Under>, WriterError> {
        if self.quiet() {
            let generation = self.generation(session, subtree)?;
            return Ok(Some(Under {
                own: generation,
                committed: Some(generation),
                pages: Some(subtree),
                first: true,
            }));
        }
        if let Some(under) = self.resolved(subtree) {
            return Ok(under);
        }
        let stood = self.stood(session, subtree)?;
        // A Merk of its own that the transaction moved here is a
        // committed Merk under the generation and the pages' prefix
        // that it brought along; one that it made has neither.
        let committed = stood.committed.as_ref();
        let first = match (&stood.own, committed) {
            (Some(own), None) => own.first,
            (None, Some(committed)) => committed.first,
            (Some(_), Some(_)) | (None, None) => false,
        };
        let under = stood.merk().map(|merk| Under {
            own: merk.generation,
            committed: Some(committed.map_or(merk.generation, |committed| committed.generation)),
            pages: match committed {
                Some(committed) => committed.pages,
                None => merk.pages,
            },
            first,
        });
        self.resolved.borrow_mut().insert(subtree, under);
        self.resolved_last.set(Some((subtree, under)));
        Ok(under)
    }

    /// How the transaction reads and writes under `subtree`, where it
    /// resolved that since its subtrees and its view last changed.
    fn resolved(&self, subtree: Subtree) -> Option<Option<Under>> {
        if let Some((last, under)) = self.resolved_last.get()
            && last == subtree
        {
            return Some(under);
        }
        let under = *self.resolved.borrow().get(&subtree)?;
        self.resolved_last.set(Some((subtree, under)));
        Some(under)
    }

    /// Lets go of what was resolved: what the transaction holds of the
    /// subtrees, or its view, changes.
    fn forget_resolved(&mut self) {
        self.resolved.get_mut().clear();
        self.resolved_last.set(None);
    }

    /// Lets go of what stands under every prefix, and of what was
    /// resolved from it. `kept` is the planted fault that keeps it.
    fn forget_standing(&mut self, kept: Option<Fault>) {
        self.forget_resolved();
        if !kept.is_some_and(planted) {
            self.standing.get_mut().clear();
        }
    }

    /// Lets go of what stands under `subtree` alone, and of what was
    /// resolved from it: the transaction enters a Merk there and takes
    /// nothing out, so what stands under every other prefix is as it
    /// was.
    fn forget_under(&mut self, subtree: Subtree) {
        self.resolved.get_mut().remove(&subtree);
        if (self.resolved_last.get()).is_some_and(|(last, _)| last == subtree) {
            self.resolved_last.set(None);
        }
        if !planted(Fault::StandingKeptOverAnEnter) {
            self.standing.get_mut().remove(&subtree);
        }
    }

    /// Lets go of what the transaction keeps of what the pages hold
    /// under `subtree`, and of what stands there by it: its next use
    /// of the prefix asks the session, which holds an answer that
    /// nothing is entered to a host that was told behind an ask by the
    /// prefix alone ([`Session::has_a_late_host`]).
    fn forget_what_the_pages_hold(&mut self, subtree: Subtree) {
        self.forget_under(subtree);
        if let Some((_, entered)) = self.known.get_mut().get_mut(&subtree) {
            *entered = None;
        }
        if (self.last.get()).is_some_and(|(last, ..)| last == subtree) {
            self.last.set(None);
        }
    }

    /// Runs `read` with the transaction as it is over the view `at`, in
    /// the place of the view of its last operation: what stands under
    /// a prefix and what the commits note are as `at` has them, and the
    /// transaction's own writes are as they are. How it reads under a
    /// prefix was resolved for its own view, and is set aside for the
    /// call.
    ///
    /// A Merk that a move of the transaction brought, or that a clear
    /// of it left, is held as the pages of the transaction's own view
    /// have it. Where `at` is read over the pages of another epoch, a
    /// cursor that was opened before a hand-over, each such Merk is
    /// as those pages have it for the call ([`Backing`]). That walks
    /// the standings of both views at each call, and only for a
    /// transaction that holds a move or a clear.
    fn at_view<T>(&mut self, at: &Arc<View>, read: impl FnOnce(&Self) -> T) -> T {
        if Arc::ptr_eq(&self.view, at) {
            return read(self);
        }
        let newest = std::mem::replace(&mut self.view, Arc::clone(at));
        let resolved = std::mem::take(self.resolved.get_mut());
        let last = self.resolved_last.take();
        let standing = std::mem::take(self.standing.get_mut());
        let mut held: Vec<(Subtree, Arc<Standing>)> = Vec::new();
        let other_pages = newest.epoch != at.epoch && took_committed(&self.took);
        if other_pages && !planted(Fault::StandingsOfThePagesBefore) {
            let backing = Backing::between(&newest, at);
            for (subtree, under) in &mut self.subtrees.stands {
                if let Some(merk) = &mut under.merk
                    && let Some(there) = backing.of(merk)
                {
                    held.push((*subtree, std::mem::replace(merk, Arc::new(there))));
                }
            }
        }
        let answer = read(self);
        for (subtree, merk) in held {
            if let Some(under) = self.subtrees.stands.get_mut(&subtree) {
                under.merk = Some(merk);
            }
        }
        self.view = newest;
        *self.resolved.get_mut() = resolved;
        self.resolved_last.set(last);
        *self.standing.get_mut() = standing;
        answer
    }

    /// The nearest key from `from` on, or with `back` from `from` back,
    /// under which the Merk that stands under `subtree` has a node
    /// otherwise than the pages have it, or has none where they may
    /// have one: by the transaction's own newest write of the key,
    /// else by what the view notes of the committed Merk. With the
    /// key, whether a node is under it. Beside it, the prefix under
    /// which the pages have the nodes of that Merk, where they have
    /// them. `None` where nothing is entered under the prefix.
    #[allow(clippy::type_complexity)]
    fn changed_beside(
        &self,
        session: &Session,
        subtree: Subtree,
        from: Bound<&[u8]>,
        back: bool,
    ) -> Result<Option<(Option<Subtree>, Option<(Vec<u8>, bool)>)>, WriterError> {
        let Some(under) = self.under(session, subtree)? else {
            return Ok(None);
        };
        let nearer = |one: &[u8], other: &[u8]| match back {
            true => one > other,
            false => one < other,
        };
        // Its own side. While no commit has met the transaction, what
        // it changed of the Merk is noted under the generation it
        // writes the Merk under: the nodes it made and those it
        // removed. Beside the notes, its removals by prefix and key: a
        // removal that found no node left no note, and hides the record
        // that the view of the cursor has under the key all the same.
        // Its key set is asked for nothing else then: under a prefix
        // that a move of it names it has the writes into the Merk that
        // stands there now ([`Self::carry`]). Once a commit has met the
        // transaction, its records are found by prefix and key (WT7b):
        // its newest write of each key, a node or none; a flat record
        // there is no node of the Merk.
        let noted = match self.met {
            0 => self.own.changed(under.own, from, back).next(),
            _ => None,
        };
        let noted = noted.map(|(key, identity)| (key, identity.is_some()));
        let by_key = self.keys.get(&Unit::data(subtree));
        let removals_alone = self.met == 0;
        let keyed = by_key.and_then(|keys| {
            let range: (Bound<Key>, Bound<Key>) = match (back, from) {
                (_, Bound::Unbounded) => (Bound::Unbounded, Bound::Unbounded),
                (false, Bound::Included(key)) => (Bound::Included(Key::new(key)), Bound::Unbounded),
                (false, Bound::Excluded(key)) => (Bound::Excluded(Key::new(key)), Bound::Unbounded),
                (true, Bound::Included(key)) => (Bound::Unbounded, Bound::Included(Key::new(key))),
                (true, Bound::Excluded(key)) => (Bound::Unbounded, Bound::Excluded(Key::new(key))),
            };
            fn node<'k>((key, dated): (&'k Key, &'k Dated)) -> Option<(&'k [u8], bool)> {
                match dated.newest {
                    Held::Node { .. } => Some((key.as_slice(), true)),
                    Held::Removed => Some((key.as_slice(), false)),
                    Held::Flat | Held::Before => None,
                }
            }
            fn removed<'k>(written: (&'k Key, &'k Dated)) -> Option<(&'k [u8], bool)> {
                node(written).filter(|(_, present)| !present)
            }
            let shown: for<'k> fn((&'k Key, &'k Dated)) -> Option<(&'k [u8], bool)> =
                match removals_alone {
                    true => removed,
                    false => node,
                };
            let mut within = keys.range(range);
            match back {
                true => within.rev().find_map(shown),
                false => within.find_map(shown),
            }
        });
        // A note stands before a removal by key under the same key.
        let own = match (noted, keyed) {
            (Some(noted), Some(keyed)) => Some(match nearer(keyed.0, noted.0) {
                true => keyed,
                false => noted,
            }),
            (noted, keyed) => noted.or(keyed),
        };
        // What the view notes of the committed Merk: the nearest key of
        // each of its groups, and of two groups that note one key the
        // newer, which comes first.
        let theirs = under.committed.and_then(|committed| {
            let mut nearest: Option<(&[u8], bool)> = None;
            for group in self.view.nodes.groups() {
                let Some((key, identity)) = group.changed(committed, from, back).next() else {
                    continue;
                };
                if nearest.is_none_or(|(known, _)| nearer(key, known)) {
                    nearest = Some((key, identity.is_some()));
                }
            }
            nearest
        });
        // Its own write of a key stands before what is committed there.
        let changed = match (own, theirs) {
            (Some(own), Some(theirs)) => Some(match nearer(theirs.0, own.0) {
                true => theirs,
                false => own,
            }),
            (own, theirs) => own.or(theirs),
        };
        let changed = changed.map(|(key, present)| (key.to_vec(), present));
        Ok(Some((under.pages, changed)))
    }

    /// Whether the Merk that stands under `subtree` may hold a node,
    /// as the transaction reads it: one that it wrote or removed
    /// itself, one that a commit of its view noted, or one of the
    /// pages. Where there is none, the data column of the subtree
    /// holds flat records alone. What the pages hold of the subtree
    /// was asked.
    ///
    /// A Merk of the pages holds a node where its entry names a root,
    /// and none where it names none
    /// ([`PagesEntry::root_key`](super::PagesEntry::root_key)): the
    /// pages find a node by its key from the root of its Merk, so a
    /// Merk with no root has no node that a key finds.
    ///
    /// Where the pages answer for no Merk under the prefix and have the
    /// nodes of one all the same, the Merk is one that the commits of
    /// the session made and a hand-over wrote: the views say that it is
    /// entered, and the pages are not asked. It holds a node where a
    /// root is stated of it, and may hold one where it is marked as a
    /// Merk whose tree does not reach every record.
    fn holds_nodes(&self, session: &Session, subtree: Subtree) -> Result<bool, WriterError> {
        let beside = self.changed_beside(session, subtree, Bound::Unbounded, false)?;
        let Some((pages, changed)) = beside else {
            return Ok(false);
        };
        if changed.is_some() {
            return Ok(true);
        }
        let Some(prefix) = pages else {
            return Ok(false);
        };
        match session.answered(prefix, self.view.epoch)? {
            // The pages were not asked under that prefix: nothing says
            // that they hold no node there.
            None => Ok(true),
            Some(Some(of_pages)) => Ok(of_pages.root.is_some()),
            Some(None) if planted(Fault::NoNodeOfAMadeMerk) => Ok(false),
            Some(None) => {
                let stood = self.stood(session, subtree)?;
                let root = match (&stood.own, &stood.committed) {
                    (Some(own), _) => self.root_of(own, false),
                    (None, Some(committed)) => self.root_of(committed, true),
                    (None, None) => None,
                };
                let under = self.under(session, subtree)?;
                let unreached = under.is_some_and(|under| self.may_hold_unreached(&under));
                Ok(root.is_some() || unreached)
            }
        }
    }

    /// The nearest key from `from` on, or with `back` from `from` back,
    /// under which the transaction holds a flat record of `unit`
    /// otherwise than the pages do, or holds that there is none: by
    /// its own write of the key, else by what the commits of its view
    /// wrote into the Merk that stands under the prefix. With the key,
    /// whether a record is under it. Beside it, the unit under which
    /// the pages have the flat records of that Merk, where they have
    /// them.
    #[allow(clippy::type_complexity)]
    fn flat_changed_beside(
        &self,
        session: &Session,
        unit: Unit,
        from: Bound<&[u8]>,
        back: bool,
    ) -> Result<(Option<Unit>, Option<(Vec<u8>, bool)>), WriterError> {
        let nearer = |one: &[u8], other: &[u8]| match back {
            true => one > other,
            false => one < other,
        };
        // Its own writes of the unit, each a record or none.
        let at = |key: &[u8]| (unit, Box::<[u8]>::from(key));
        let after = |from: Bound<(Unit, Box<[u8]>)>| self.flat.range((from, Bound::Unbounded));
        let own = match (back, from) {
            (false, Bound::Unbounded) => after(Bound::Included(at(&[]))).next(),
            (false, Bound::Included(key)) => after(Bound::Included(at(key))).next(),
            (false, Bound::Excluded(key)) => after(Bound::Excluded(at(key))).next(),
            (true, Bound::Unbounded) => {
                let of_unit = after(Bound::Included(at(&[])));
                of_unit.take_while(|((of, _), _)| *of == unit).last()
            }
            (true, Bound::Included(key)) => self.flat.range(..=at(key)).next_back(),
            (true, Bound::Excluded(key)) => self.flat.range(..at(key)).next_back(),
        };
        let own = own.filter(|((of, _), _)| *of == unit);
        let own = own.map(|((_, key), value)| (&**key, value.is_some()));
        // The Merk whose flat records the commits wrote: the committed
        // one where one stands and else its own, as a read by the key
        // takes it (`Txn::flat`).
        let (merk, prefix) = match self.quiet() {
            true if self.view.flat.is_empty() => (None, Some(unit.subtree)),
            true => (
                Some(session.generation_at(&self.view, unit.subtree)?),
                Some(unit.subtree),
            ),
            false => {
                let stood = self.stood(session, unit.subtree)?;
                match stood.committed.as_ref().or(stood.own.as_ref()) {
                    Some(merk) => {
                        let (merk, prefix) = flat_of(merk, unit.column);
                        (Some(merk), prefix)
                    }
                    None => (None, None),
                }
            }
        };
        let under = merk.map(|merk| flat_key(unit.column, merk, &[]));
        let theirs = under.as_ref().and_then(|under| {
            let flat = &self.view.flat;
            let found = match (back, from) {
                (false, Bound::Unbounded) => flat.range(Bound::Included(under), false).next(),
                (true, Bound::Unbounded) => match past(under) {
                    Some(past) => flat.range(Bound::Excluded(&past), true).next(),
                    None => flat.range(Bound::Unbounded, true).next(),
                },
                (_, Bound::Included(key)) => {
                    let sought = [under.as_slice(), key].concat();
                    flat.range(Bound::Included(&sought), back).next()
                }
                (_, Bound::Excluded(key)) => {
                    let sought = [under.as_slice(), key].concat();
                    flat.range(Bound::Excluded(&sought), back).next()
                }
            };
            let (key, value) = found?;
            Some((key.strip_prefix(under.as_slice())?, value.is_some()))
        });
        // Its own write of a key stands before what is committed there.
        let changed = match (own, theirs) {
            (Some(own), Some(theirs)) => Some(match nearer(theirs.0, own.0) {
                true => theirs,
                false => own,
            }),
            (own, theirs) => own.or(theirs),
        };
        let changed = changed.map(|(key, present)| (key.to_vec(), present));
        Ok((prefix.map(|prefix| Unit::new(unit.column, prefix)), changed))
    }

    /// The nearest subtree after `from` in the order of the prefixes,
    /// or with `back` before it, that the transaction or a commit of
    /// its view holds something of: one that either entered, took out
    /// or brought with a move, and one that the transaction wrote a
    /// record of `column` under.
    fn held_beside(&self, column: Column, from: Subtree, back: bool) -> Option<Subtree> {
        let own = match back {
            false => (self.subtrees.stands)
                .range((Bound::Excluded(from), Bound::Unbounded))
                .next(),
            true => self.subtrees.stands.range(..from).next_back(),
        };
        let own = own.map(|(subtree, _)| *subtree);
        let stands = &self.view.subtrees.stands;
        let committed = stands.range(Bound::Excluded(from.as_bytes()), back).next();
        let committed =
            committed.and_then(|(prefix, _)| Some(Subtree::new(prefix.try_into().ok()?)));
        let unit = Unit::new(column, from);
        let wrote = match back {
            false => self
                .keys
                .range((Bound::Excluded(unit), Bound::Unbounded))
                .next(),
            true => self.keys.range(..unit).next_back(),
        };
        let wrote = wrote.map(|(unit, _)| *unit);
        let wrote = wrote
            .filter(|unit| unit.column == column)
            .map(|unit| unit.subtree);
        nearest(back, nearest(back, own, committed), wrote)
    }

    /// Refuses a call of a cursor that reads the view `at` where a move
    /// of the transaction decides what is under `subtree`
    /// (`transactions.md` MV7). Once a commit has met the transaction,
    /// it serves its records by key and answers for no move: the
    /// refusal is that conflict. Otherwise its moves are those of the
    /// newest view, and the cursor reads `at`: once a commit was
    /// published after `at`, whichever, the two are not one version,
    /// and the refusal is of this cursor alone and no conflict. Which
    /// subtrees the committed state has below a prefix is asked of the
    /// view the cursor reads.
    fn cursor_beside_a_move(
        &mut self,
        session: &Session,
        at: &Arc<View>,
        subtree: Subtree,
    ) -> Result<(), WriterError> {
        if !self.took.iter().any(|took| took.moved) {
            return Ok(());
        }
        let behind = at.version < self.view.version;
        if self.met == 0 && !behind {
            return Ok(());
        }
        let decided = self.at_view(at, |state| state.decided_by_a_move(session, subtree));
        // What the committed state has above the prefix was asked for
        // that: the cursor is answered only where the ask was read.
        session.asks_read()?;
        if !decided {
            return Ok(());
        }
        Err(WriterError::Batch(match self.met {
            0 => BatchError::MoveBeside { subtree },
            _ => BatchError::MovedByKey { subtree },
        }))
    }

    /// The node under `key` of the Merk that stands under `subtree`,
    /// found by the key: the transaction's own newest write of it, else
    /// the node that the view notes under the key of the committed
    /// Merk, else the pages' under the prefix they have that Merk
    /// under.
    fn by_key_at(
        &self,
        session: &Session,
        subtree: Subtree,
        key: &[u8],
    ) -> Result<ByKey, WriterError> {
        let Some(under) = self.under(session, subtree)? else {
            return Ok(ByKey::None);
        };
        let record_of = |entry: Option<&Entry>, what: &str| match entry {
            Some(Entry::Record(record) | Entry::Hashes(record)) => Ok(Arc::clone(record)),
            Some(Entry::Removed(_)) | None => Err(WriterError::Base(what.to_owned())),
        };
        // A transaction that a commit has met is asked for its own
        // write of the key first, by prefix and key (WT7b). One that no
        // commit has met holds what it made and removed as notes of the
        // Merk it writes, and a node that it wrote again by the node's
        // identity: by the key it is asked for its removal alone, which
        // left no note where it found no node ([`Self::changed_beside`]).
        let wrote = self.newest(Unit::data(subtree), key);
        let wrote = wrote.filter(|held| match self.met {
            0 => *held == Held::Removed,
            _ => true,
        });
        match wrote {
            Some(Held::Node { identity, .. }) => {
                let entry = (self.own.get(identity)).or_else(|| self.view.nodes.get(identity));
                let record = record_of(entry, "a written node has no record")?;
                return Ok(ByKey::Entry(identity, record));
            }
            Some(Held::Removed) => return Ok(ByKey::None),
            Some(Held::Flat | Held::Before) | None => {}
        }
        match Txn::noted_in(self, &under, key) {
            Some(None) => Ok(ByKey::None),
            Some(Some(identity)) => {
                let record = record_of(self.held_of(identity), "a noted node has no record")?;
                Ok(ByKey::Entry(identity, record))
            }
            None => Ok(ByKey::Pages(under.pages)),
        }
    }

    /// The prefix under which the Merk of `generation` stands, as the
    /// transaction or else its view holds it: the standings are walked,
    /// since nothing is kept by a generation. `None` of a Merk that
    /// neither holds.
    fn prefix_of(&self, generation: Generation) -> Option<Subtree> {
        let own = self.subtrees.stands.iter();
        let own = own.filter_map(|(prefix, under)| Some((*prefix, under.merk.as_ref()?)));
        let committed = self.view.subtrees.stands.range(Bound::Unbounded, false);
        let committed = committed.filter_map(|(prefix, merk)| {
            Some((Subtree::new(prefix.try_into().ok()?), merk.as_ref()?))
        });
        let mut standings = own.chain(committed);
        standings.find_map(|(prefix, merk)| (merk.generation == generation).then_some(prefix))
    }

    /// Every Merk that stands for the view of the transaction and that
    /// is, or is below, a Merk whose name the transaction left: what a
    /// drop, a clear or a move of the transaction took, with everything
    /// below it, whether a batch named it or not. The standings of the
    /// view are walked, and only where the transaction left a name.
    ///
    /// So a commit that leaves a name costs with the Merks that stand:
    /// about 900 instructions for each on x86-64, measured with 100,
    /// 1,000 and 10,000 standing. A commit that leaves none does not
    /// walk them.
    fn stood_under_left_names(&self) -> Vec<(Subtree, Arc<Standing>)> {
        if self.subtrees.gone.is_empty() {
            return Vec::new();
        }
        let theirs = &self.view.subtrees.gone;
        let committed = |name: &Name| theirs.get(&name.bytes()).is_some();
        let left = |name: &Name| self.subtrees.gone.contains(name);
        let mut found = Vec::new();
        let stands = self.view.subtrees.stands.range(Bound::Unbounded, false);
        for (prefix, merk) in stands {
            let (Ok(prefix), Some(merk)) = (<[u8; 32]>::try_from(prefix), merk) else {
                continue;
            };
            let stood = !committed(&merk.name) && !merk.above.iter().any(committed);
            if stood && (left(&merk.name) || merk.above.iter().any(left)) {
                found.push((Subtree::new(prefix), Arc::clone(merk)));
            }
        }
        found
    }

    /// The prefix of the Merk that the record of a host is to name at
    /// one of its places: `named` is what the record names there now,
    /// `position` the place, and the host the node under `key` of the
    /// Merk whose nodes the transaction writes under the generation
    /// `above`. It is the prefix under which the Merk of `named`
    /// stands for the transaction, wherever a move has brought it;
    /// where that Merk stands no more, the prefix of the Merk that
    /// hangs under the node at the place now, which was entered since;
    /// and `None` where nothing hangs there.
    ///
    /// Nothing is found by the prefix that the record names. It is the
    /// prefix that the Merk stood under when the record was stated: a
    /// move rewrites no node of the subtree that goes, so the record
    /// of a node of it names the subtree below by the prefix it had
    /// before. The record's prefix is where the look begins, and what
    /// stands there is taken only by its generation, or by the node
    /// and the place it hangs at; the other standings are walked
    /// otherwise, those of the transaction and then those of its view.
    /// While neither holds anything of the subtrees, no subtree was
    /// moved and the prefix is the one the record names.
    fn prefix_now(
        &self,
        session: &Session,
        named: &HostedMerk,
        (above, key): (Generation, &[u8]),
        position: usize,
    ) -> Result<Option<Subtree>, WriterError> {
        let there = Subtree::new(named.subtree);
        if self.quiet() || planted(Fault::HostedByThePrefixOfTheRecord) {
            return Ok(Some(there));
        }
        let of_it = |merk: &Arc<Standing>| merk.generation == named.generation;
        let holds = |stood: &Stood, is: &dyn Fn(&Arc<Standing>) -> bool| {
            stood.own.as_ref().is_some_and(is) || stood.committed.as_ref().is_some_and(is)
        };
        if holds(&self.stood(session, there)?, &of_it) {
            return Ok(Some(there));
        }
        // Every standing that the layer holds. What stands under a
        // prefix for the transaction is asked of `stood`: a standing of
        // the view can be one that the transaction took out.
        let own = self.subtrees.stands.iter();
        let own = own.filter_map(|(prefix, under)| Some((*prefix, under.merk.as_ref()?)));
        let committed = self.view.subtrees.stands.range(Bound::Unbounded, false);
        let committed = committed.filter_map(|(prefix, merk)| {
            Some((Subtree::new(prefix.try_into().ok()?), merk.as_ref()?))
        });
        let candidates: Vec<(Subtree, &Arc<Standing>)> = own.chain(committed).collect();
        for (prefix, _) in candidates.iter().filter(|(_, merk)| of_it(merk)) {
            if holds(&self.stood(session, *prefix)?, &of_it) {
                return Ok(Some(*prefix));
            }
        }
        // The Merk of the record stands nowhere: it was dropped or
        // cleared. The record is to name what hangs at its place now.
        let at_the_place = |merk: &Arc<Standing>| {
            (merk.host.as_ref())
                .is_some_and(|host| *host.key == *key && usize::from(host.position) == position)
        };
        let places = candidates.iter().filter(|(_, merk)| at_the_place(merk));
        for prefix in [there].into_iter().chain(places.map(|(prefix, _)| *prefix)) {
            let stood = self.stood(session, prefix)?;
            for merk in [stood.own, stood.committed].into_iter().flatten() {
                let Some(host) = merk.host.as_ref().filter(|_| at_the_place(&merk)) else {
                    continue;
                };
                let under = self.under(session, host.subtree)?;
                if under.is_some_and(|under| under.own == above) {
                    return Ok(Some(prefix));
                }
            }
        }
        Ok(None)
    }

    /// What the transaction reads of the node `identity` outside the
    /// pages, where the node is not one that it found as its own write
    /// of a key: its own entry while no commit has met it, else that of
    /// its view (`Txn::committed_node`).
    fn held_of(&self, identity: Identity) -> Option<&Entry> {
        let own = match self.met {
            0 => self.own.get(identity),
            _ => None,
        };
        own.or_else(|| self.view.nodes.get(identity))
    }

    /// Whether no subtree was ever entered under `subtree`: the pages
    /// hold none, no commit of the view left anything there, and the
    /// transaction holds nothing of the prefix. The pages were asked,
    /// and an ask of them that fails here is the caller's error.
    fn never_entered(&self, session: &Session, subtree: Subtree) -> Result<bool, WriterError> {
        let pages = session.answered(subtree, self.view.epoch)?;
        Ok(pages.is_some_and(|pages| pages.is_none())
            && self.view.subtrees.stands.get(subtree.as_bytes()).is_none()
            && !self.subtrees.stands.contains_key(&subtree))
    }

    /// Whether the transaction holds a move.
    fn holds_a_move(&self) -> bool {
        self.took.iter().any(|took| took.moved)
    }

    /// Whether a move of the transaction decides what is under
    /// `subtree` (`transactions.md` MV7): a move names it, on either
    /// side; the committed state has it below a Merk that a move took;
    /// or the transaction entered it under a host in a subtree that a
    /// move names.
    fn decided_by_a_move(&self, session: &Session, subtree: Subtree) -> bool {
        let mut moves = self.took.iter().filter(|took| took.moved).peekable();
        if moves.peek().is_none() {
            return false;
        }
        let above = self.committed_above(session, subtree);
        let held = self.subtrees.stands.get(&subtree);
        let host = held.and_then(|held| held.merk.as_ref());
        let host = host.and_then(|merk| merk.host.as_ref());
        moves.any(|took| {
            took.prefixes.contains(&subtree)
                || above.iter().any(|name| took.names.contains(name))
                || host.is_some_and(|host| took.prefixes.contains(&host.subtree))
        })
    }

    /// Every subtree that stands for the transaction below the Merk
    /// `name`, at any depth, with the Merk it has there. `of_pages` are
    /// the subtrees that the pages have below that Merk, as the session
    /// has them.
    fn all_below(
        &self,
        session: &Session,
        name: Name,
        of_pages: Vec<(Subtree, Arc<Standing>)>,
    ) -> Vec<(Subtree, Arc<Standing>, bool)> {
        let mut found: BTreeMap<Subtree, (Arc<Standing>, bool)> = BTreeMap::new();
        // What the pages have, where no commit of the view left
        // something else under the prefix.
        for (subtree, merk) in of_pages {
            if self.view.subtrees.stands.get(subtree.as_bytes()).is_none() {
                found.insert(subtree, (merk, true));
            }
        }
        let committed = self
            .view
            .subtrees
            .stands
            .range(std::ops::Bound::Unbounded, false);
        for (prefix, merk) in committed {
            let (Ok(prefix), Some(merk)) = (<[u8; 32]>::try_from(prefix), merk) else {
                continue;
            };
            found.insert(Subtree::new(prefix), (Arc::clone(merk), true));
        }
        // What the transaction did under a prefix itself stands before
        // what is committed there.
        for (subtree, held) in &self.subtrees.stands {
            if held.taken {
                found.remove(subtree);
            }
            if let Some(merk) = &held.merk {
                found.insert(*subtree, (Arc::clone(merk), false));
            }
        }
        let below = found.into_iter().filter(|(subtree, (merk, committed))| {
            let stands = self.stands(merk, *committed)
                && (!merk.cleared || self.committed_stands(session, *subtree));
            stands && merk.above.contains(&name)
        });
        below
            .map(|(subtree, (merk, committed))| (subtree, merk, committed))
            .collect()
    }

    /// The Merks that stand for the transaction under a host whose
    /// node names them no more.
    ///
    /// - A flat record of the transaction took the node: the
    ///   transaction's newest write of the host's key is the removal
    ///   of the node, and it holds a flat record write under the key
    ///   ([`Txn::host_stands`]).
    /// - Over pages that are made of the commits: the transaction
    ///   removed the node and wrote nothing else under its key, with
    ///   no drop of the Merk; or it wrote the node with what the node
    ///   hosts, and that names the Merk no more, which is committed
    ///   and which the transaction neither entered nor took out nor
    ///   moved. A record that names every Merk which the layer's
    ///   record of the node named before leaves none, and nothing is
    ///   gone over for it.
    ///
    /// Each with its prefix, whether it is the Merk that is committed
    /// there and not one that the transaction entered itself, and
    /// whether a flat record took the node.
    ///
    /// The committed ones are those that the node hosted as it is
    /// committed ([`Self::hosted_as_committed`]), each under the prefix
    /// that it stands under ([`Self::stands_as_committed_under`]); the
    /// transaction's own are among its own standings. So the work is
    /// as much as the transaction removed and wrote, and the standings
    /// of the view are gone over only for a Merk that is found under
    /// no prefix which a record or the transaction names. A debug
    /// build goes over them beside, and holds both to one answer.
    ///
    /// Over no pages only a flat record lets a Merk go, and no record
    /// says what a cell hosts: the standings of the view are gone over
    /// for the Merks under the node that it took.
    fn let_go(&self, session: &Session) -> Result<Vec<Unnamed>, WriterError> {
        let taken: Vec<(Subtree, &[u8])> = (self.flat.keys())
            .filter(|(unit, key)| {
                unit.column == Column::Data && self.newest(*unit, key) == Some(Held::Removed)
            })
            .map(|(unit, key)| (unit.subtree, &**key))
            .collect();
        // The hosts that the transaction removed, or wrote with what
        // they host.
        let mut written: Vec<WrittenHost<'_>> = Vec::new();
        if self.view.under.pages().is_some() && !planted(Fault::GoneHostKeepsItsMerk) {
            let units = (self.keys.iter()).filter(|(unit, _)| unit.column == Column::Data);
            for (unit, keys) in units {
                for (key, dated) in keys {
                    match dated.newest {
                        Held::Removed => {
                            let by_flat = !self.flat.is_empty()
                                && (self.flat)
                                    .contains_key(&(*unit, Box::<[u8]>::from(key.as_slice())));
                            if !by_flat {
                                written.push((unit.subtree, key.as_slice(), None, None));
                            }
                        }
                        Held::Node { identity, .. } => {
                            let Some(Entry::Record(record) | Entry::Hashes(record)) =
                                self.own.get(identity)
                            else {
                                continue;
                            };
                            let Hosts::These(named) = &record.hosts else {
                                continue;
                            };
                            let in_pages = || {
                                let covered = self.view.covered.last();
                                covered.is_some_and(|last| identity <= last)
                            };
                            let before = match self.view.nodes.get(identity) {
                                Some(Entry::Record(before) | Entry::Hashes(before)) => {
                                    Some(&before.hosts)
                                }
                                Some(Entry::Removed(_)) => continue,
                                None if in_pages() => None,
                                // A node that the transaction made.
                                None => continue,
                            };
                            let names = |merk: &HostedMerk| {
                                (named.iter()).any(|now| now.generation == merk.generation)
                            };
                            if matches!(before, Some(Hosts::These(was)) if was.iter().all(names)) {
                                continue;
                            }
                            let own = Handle {
                                identity,
                                place: record.cell,
                            };
                            let named = Some(named.as_slice());
                            written.push((unit.subtree, key.as_slice(), named, Some(own)));
                        }
                        Held::Flat | Held::Before => {}
                    }
                }
            }
        }
        if taken.is_empty() && written.is_empty() {
            return Ok(Vec::new());
        }
        let took = |merk: &Standing| {
            merk.host.as_ref().is_some_and(|host| {
                (taken.iter()).any(|(subtree, key)| host.subtree == *subtree && *host.key == **key)
            })
        };
        // `stated` says whether a record that says what its node hosts
        // is asked too: of a committed Merk that the transaction did
        // nothing to.
        let unnamed = |merk: &Standing, stated: bool| {
            merk.host.as_ref().is_some_and(|host| {
                written.iter().any(|(subtree, key, named, _)| {
                    let names = |named: &[HostedMerk]| {
                        (named.iter()).any(|named| named.generation == merk.generation)
                    };
                    host.subtree == *subtree
                        && *host.key == **key
                        && named.is_none_or(|named| stated && !names(named))
                })
            })
        };
        // What the transaction entered itself under such a host.
        let mut own: BTreeSet<Subtree> = BTreeSet::new();
        for (subtree, held) in &self.subtrees.stands {
            if (held.merk.as_deref()).is_some_and(|merk| took(merk) || unnamed(merk, false)) {
                own.insert(*subtree);
            }
        }
        // What is committed under such a host: over pages the host
        // says it, and over none the standings do.
        let over_pages = self.view.under.pages().is_some();
        let by_the_standings = |prefixes: &mut BTreeSet<Subtree>| {
            let committed = (self.view.subtrees.stands).range(Bound::Unbounded, false);
            for (prefix, merk) in committed {
                if let (Ok(prefix), Some(merk)) = (<[u8; 32]>::try_from(prefix), merk)
                    && (took(merk) || unnamed(merk, true))
                {
                    prefixes.insert(Subtree::new(prefix));
                }
            }
        };
        let mut prefixes = own.clone();
        if over_pages {
            let mut touched = None;
            let flat = taken
                .iter()
                .map(|(subtree, key)| (*subtree, *key, None, None));
            for (subtree, key, named, held) in flat.chain(written.iter().copied()) {
                let hosted = self.hosted_as_committed(session, subtree, key, held)?;
                for (generation, stated) in hosted {
                    let names = |named: &[HostedMerk]| {
                        (named.iter()).any(|named| named.generation == generation)
                    };
                    if named.is_some_and(names) {
                        continue;
                    }
                    let under =
                        self.stands_as_committed_under(session, generation, stated, &mut touched);
                    prefixes.extend(under);
                }
            }
        } else {
            by_the_standings(&mut prefixes);
        }
        let listed = |prefixes: BTreeSet<Subtree>| -> Result<Vec<Unnamed>, WriterError> {
            let mut let_go = Vec::with_capacity(prefixes.len());
            for subtree in prefixes {
                let stood = self.stood(session, subtree)?;
                let (merk, committed) = match (stood.committed, stood.own) {
                    (Some(merk), _) => (merk, true),
                    (None, Some(merk)) => (merk, false),
                    (None, None) => continue,
                };
                let by_flat = took(&merk);
                // What the transaction entered, took out or moved under
                // the prefix is as its batches left it.
                let untouched = committed && !self.subtrees.stands.contains_key(&subtree);
                if by_flat || (unnamed(&merk, untouched) && self.stands(&merk, committed)) {
                    let_go.push(Unnamed {
                        subtree,
                        merk,
                        committed,
                        taken: by_flat,
                    });
                }
            }
            Ok(let_go)
        };
        let let_go = listed(prefixes)?;
        // The standings say the same: a Merk whose standing names such
        // a host is one that the host hosted as it is committed.
        #[cfg(debug_assertions)]
        if over_pages {
            let mut walked = own;
            by_the_standings(&mut walked);
            let said = |found: &[Unnamed]| -> Vec<(Subtree, Generation, bool, bool)> {
                let said = found.iter();
                said.map(|gone| {
                    (
                        gone.subtree,
                        gone.merk.generation,
                        gone.committed,
                        gone.taken,
                    )
                })
                .collect()
            };
            let walked = listed(walked)?;
            debug_assert_eq!(
                said(&let_go),
                said(&walked),
                "the Merks that their host names no more: by what the host hosted as it is \
                 committed, and by the standings that name the host"
            );
        }
        Ok(let_go)
    }

    /// What the node under `key` of the Merk under `subtree` hosts as
    /// it is committed, in the view that the transaction is laid on:
    /// each Merk by its generation, with the prefix that the record of
    /// the node states of it where a record of the layer names it.
    ///
    /// The node is found as the host of a Merk is ([`Txn::host_now`]):
    /// as the transaction holds it (`held`), else by the note of its
    /// key in the layer, else under its key in the pages. Its record
    /// is the layer's wherever the layer holds one, and the page's
    /// where it holds none; what a record keeps of its cell is asked
    /// of the cell in the pages of that view, by the place that the
    /// node has in them. Nothing where no Merk is committed under the
    /// prefix for the transaction, and where no node is committed
    /// under the key.
    fn hosted_as_committed(
        &self,
        session: &Session,
        subtree: Subtree,
        key: &[u8],
        held: Option<Handle>,
    ) -> Result<Vec<(Generation, Option<Subtree>)>, WriterError> {
        let Some(under) = self.under(session, subtree)? else {
            return Ok(Vec::new());
        };
        let Some(committed) = under.committed else {
            return Ok(Vec::new());
        };
        Counts::add(&session.counts().hosts_asked);
        let pages = self.view.under.pages();
        let of = |identity: Identity, record: &Record| match (&record.hosts, record.cell, pages) {
            (Hosts::These(named), ..) => {
                let named = named.iter();
                Ok(named
                    .map(|merk| (merk.generation, Some(Subtree::new(merk.subtree))))
                    .collect())
            }
            (Hosts::Cell, Some(at), Some(pages)) => {
                Counts::add(&session.counts().cells_asked);
                if planted(Fault::CellOfAGoneHostUnread) {
                    return Err(WriterError::Base("a cell that is not read".to_owned()));
                }
                let known = Below::hosted(&**pages, identity, at).map_err(WriterError::Base)?;
                Ok(known.iter().map(|known| (known.generation, None)).collect())
            }
            (Hosts::Cell, ..) => Ok(Vec::new()),
        };
        let known = match held {
            Some(held) => Some(held.identity),
            None => match self.view.nodes.noted(committed, key) {
                // The key has no node: a commit removed it.
                Some(None) => return Ok(Vec::new()),
                Some(noted) => noted,
                None => None,
            },
        };
        if let Some(identity) = known {
            match self.view.nodes.get(identity) {
                Some(Entry::Record(record) | Entry::Hashes(record)) => return of(identity, record),
                Some(Entry::Removed(_)) => return Ok(Vec::new()),
                None => {}
            }
        }
        // The pages alone hold the node.
        let (Some(pages), Some(at)) = (pages, under.pages) else {
            return Ok(Vec::new());
        };
        match held {
            Some(held) => {
                let found = Base::node(&**pages, at, key, held).map_err(WriterError::Base)?;
                match found {
                    Some(record) => of(held.identity, &record),
                    None => Ok(Vec::new()),
                }
            }
            None => {
                let found = Base::find(&**pages, at, key).map_err(WriterError::Base)?;
                let Some((identity, record)) = found else {
                    return Ok(Vec::new());
                };
                // The layer is asked by the identity.
                match self.view.nodes.get(identity) {
                    Some(Entry::Removed(_)) => Ok(Vec::new()),
                    Some(Entry::Record(newest) | Entry::Hashes(newest)) => of(identity, newest),
                    None => of(identity, &record),
                }
            }
        }
    }

    /// The prefix that the view has the Merk of `generation` under: the
    /// one that a record states of it (`stated`), where the view has it
    /// there still; else one that the transaction touched (`touched`,
    /// kept from one Merk to the next); else the standings of the view
    /// are walked, as for [`Self::prefix_of`], for a Merk that a cell
    /// names and that the transaction did nothing to. A Merk that the
    /// transaction moved is found under the prefix it was moved from,
    /// where it stands no more; under the new one it is among the
    /// transaction's own. Each standing that is looked at is counted.
    fn stands_as_committed_under(
        &self,
        session: &Session,
        generation: Generation,
        stated: Option<Subtree>,
        touched: &mut Option<Vec<(Generation, Subtree)>>,
    ) -> Option<Subtree> {
        let stands = &self.view.subtrees.stands;
        let asked = &session.counts().standings_asked;
        let at = |prefix: Subtree| {
            Counts::add(asked);
            let merk = stands.get(prefix.as_bytes())?.as_ref()?;
            Some((merk.generation, prefix))
        };
        let of = |(known, prefix): (Generation, Subtree)| (known == generation).then_some(prefix);
        if let Some(found) = stated.and_then(at).and_then(of) {
            return Some(found);
        }
        let touched = touched.get_or_insert_with(|| {
            self.subtrees
                .stands
                .keys()
                .copied()
                .filter_map(at)
                .collect()
        });
        if let Some(found) = touched.iter().copied().find_map(of) {
            return Some(found);
        }
        let committed = stands.range(Bound::Unbounded, false);
        let mut committed = committed.filter_map(|(prefix, merk)| {
            Counts::add(asked);
            Some((
                merk.as_ref()?.generation,
                Subtree::new(prefix.try_into().ok()?),
            ))
        });
        committed.find_map(of)
    }

    /// Of the Merks that [`Self::let_go`] found, those that it would
    /// find now: the transaction took some of them out since, and
    /// wrote no key.
    fn let_go_still(
        &self,
        session: &Session,
        found: Vec<Unnamed>,
    ) -> Result<Vec<Unnamed>, WriterError> {
        let mut still = Vec::with_capacity(found.len());
        for Unnamed { subtree, taken, .. } in found {
            let stood = self.stood(session, subtree)?;
            let (merk, committed) = match (stood.committed, stood.own) {
                (Some(merk), _) => (merk, true),
                (None, Some(merk)) => (merk, false),
                (None, None) => continue,
            };
            if taken || self.stands(&merk, committed) {
                still.push(Unnamed {
                    subtree,
                    merk,
                    committed,
                    taken,
                });
            }
        }
        Ok(still)
    }

    /// Whether a key finds a node of the Merk that stands under
    /// `subtree`, which has no root: a node that the pages do not have
    /// so, which the transaction wrote or the view notes of the
    /// committed Merk, or a node of the pages that no write removed.
    ///
    /// A Merk with no root has such a node where a change set that is
    /// not tight left one that no node links: one that it put, and one
    /// of the pages that hung under a node which it removed or wrote
    /// with no link to it, and that it does not name. Both are found
    /// by their keys until a hand-over makes flat rows of them.
    ///
    /// The pages are asked of a Merk with the mark alone, as a cursor
    /// asks them ([`Txn::step`]): a change set that is tight removes
    /// every node that it takes out of its tree, so a Merk with no
    /// mark and no root has no node in the pages that the transaction
    /// reads. The steps are as many as the keys that were removed
    /// before the first node that stays.
    ///
    /// A Merk has no mark only while every change set that left it a
    /// node which no node links put or removed a node
    /// (`flat-store.md`, "The mark of the Merk"). A debug build holds
    /// a Merk with no mark to it: where no key finds a node of it by
    /// the notes, none finds one in the pages either.
    fn a_key_finds_a_node(&self, session: &Session, subtree: Subtree) -> Result<bool, WriterError> {
        let marked = match self.under(session, subtree)? {
            Some(under) => self.may_hold_unreached(&under),
            None => false,
        };
        let unasked = planted(Fault::NodeOfThePagesUnasked);
        let pages = match marked && !unasked {
            true => self.view.under.pages(),
            false => None,
        };
        let found = self.a_key_finds_a_node_over(session, subtree, pages)?;
        if cfg!(debug_assertions) && !marked && !found && !unasked {
            let pages = self.view.under.pages();
            assert!(
                !self.a_key_finds_a_node_over(session, subtree, pages)?,
                "the Merk under {subtree:?} has no root and no mark, and the pages hold a node of it \
                 that no write removed"
            );
        }
        Ok(found)
    }

    /// [`Self::a_key_finds_a_node`], over what the transaction and its
    /// view note of the Merk and, with `pages`, over the nodes that
    /// those pages have of it.
    fn a_key_finds_a_node_over(
        &self,
        session: &Session,
        subtree: Subtree,
        pages: Option<&Arc<dyn Epoch>>,
    ) -> Result<bool, WriterError> {
        let mut from: Bound<Vec<u8>> = Bound::Unbounded;
        loop {
            let bound = match &from {
                Bound::Included(key) => Bound::Included(key.as_slice()),
                Bound::Excluded(key) => Bound::Excluded(key.as_slice()),
                Bound::Unbounded => Bound::Unbounded,
            };
            let Some((prefix, changed)) = self.changed_beside(session, subtree, bound, false)?
            else {
                return Ok(false);
            };
            let page = match (prefix, pages) {
                (Some(prefix), Some(pages)) => Pages::beside(&**pages, prefix, bound, false)?,
                _ => None,
            };
            let Some((key, present)) = changed else {
                return Ok(page.is_some());
            };
            if present || page.is_some_and(|page| page < key) {
                return Ok(true);
            }
            from = Bound::Excluded(key);
        }
    }

    /// Whether the transaction reads a flat record under `subtree`, in
    /// any column: its own writes, what the commits of its view wrote
    /// into the Merk that stands under the prefix, and what the pages
    /// under the view have of it, merged as a cursor merges them
    /// ([`Txn::flat_step`]).
    fn holds_a_flat_record(
        &self,
        session: &Session,
        subtree: Subtree,
    ) -> Result<bool, WriterError> {
        let pages = self.view.under.pages();
        for column in Column::ALL {
            let unit = Unit::new(column, subtree);
            let mut from: Bound<Vec<u8>> = Bound::Unbounded;
            loop {
                let bound = match &from {
                    Bound::Included(key) => Bound::Included(key.as_slice()),
                    Bound::Excluded(key) => Bound::Excluded(key.as_slice()),
                    Bound::Unbounded => Bound::Unbounded,
                };
                let (under, changed) = self.flat_changed_beside(session, unit, bound, false)?;
                let page = match (under, pages) {
                    (Some(under), Some(pages)) => pages.flat_beside(under, bound, false)?,
                    _ => None,
                };
                let Some((changed, present)) = changed else {
                    if page.is_some() {
                        return Ok(true);
                    }
                    break;
                };
                if present || page.is_some_and(|page| page < changed) {
                    return Ok(true);
                }
                from = Bound::Excluded(changed);
            }
        }
        Ok(false)
    }

    /// The Merk under `subtree` as the record of its host states it:
    /// its generation, its tree type where an entry entered it, and
    /// whether the pages have its nodes. Where the transaction entered
    /// a Merk under the prefix and a commit has entered one since, it
    /// is the committed one, which the transaction's commit writes
    /// into. `None` where nothing is entered there.
    fn hosted(
        &self,
        session: &Session,
        subtree: Subtree,
    ) -> Result<Option<(Generation, Option<Small>, bool)>, WriterError> {
        if self.quiet() {
            return Ok(Some((
                session.generation_at(&self.view, subtree)?,
                None,
                true,
            )));
        }
        let stood = self.stood(session, subtree)?;
        let merk = stood.committed.as_ref().or(stood.own.as_ref());
        Ok(merk.map(|merk| {
            let tree_type = merk.pages.is_none().then(|| merk.tree_type.clone());
            (merk.generation, tree_type, merk.pages.is_some())
        }))
    }

    /// The key of the root of the Merk `merk`, which was entered with
    /// the root `entered`: what the transaction stated last, else what
    /// a commit of its view did where the Merk is a committed one, else
    /// what it was entered with.
    fn root_of(&self, merk: &Standing, committed: bool) -> Option<Key> {
        if let Some(own) = self.subtrees.roots.get(&merk.generation) {
            return own.clone();
        }
        let theirs = match committed && !self.view.subtrees.roots.is_empty() {
            true => (self.view.subtrees.roots).get(&merk.generation.get().to_be_bytes()),
            false => None,
        };
        theirs.map_or_else(|| merk.root.clone(), Clone::clone)
    }

    /// What is said of the root of the Merk `named`, which the record
    /// of a host names and which stands under `subtree`: the statement
    /// of its generation, the transaction's own before a commit's. The
    /// record of a host says nothing of a root. Where no write stated
    /// one, a Merk of the pages has the root that it was entered with,
    /// and one that an entry entered has no node. The root is named by
    /// its node: the transaction's newest write of the key, else what
    /// the layer notes under it, else the node of the pages that was
    /// kept for that key (`Own::page_roots`); a key that was left with
    /// no node names no root, and a root of the pages that nothing
    /// notes and nothing kept is the pages' to name.
    fn root_said(
        &self,
        session: &Session,
        subtree: Subtree,
        named: &HostedMerk,
    ) -> Result<HostedRoot, WriterError> {
        let generation = named.generation;
        let under = self.under(session, subtree)?;
        let own = (under.as_ref()).and_then(|under| self.subtrees.roots.get(&under.own));
        let bytes = generation.get().to_be_bytes();
        let stated = match own {
            Some(own) => Some(own.clone()),
            None => self.view.subtrees.roots.get(&bytes).cloned(),
        };
        let kept = || {
            let own = (under.as_ref()).and_then(|under| self.subtrees.page_roots.get(&under.own));
            own.or_else(|| self.view.subtrees.page_roots.get(&bytes))
        };
        let key = match stated {
            // No write stated a root: a Merk of the pages has the root
            // that it was entered with.
            None if named.tree_type.is_none() => {
                let entered = match self.quiet() {
                    true => session.answered(subtree, self.view.epoch)?.flatten(),
                    false => self.stood(session, subtree)?.merk().cloned(),
                };
                let entered = entered.filter(|merk| merk.generation == generation);
                match entered.and_then(|merk| merk.root.clone()) {
                    Some(key) => key,
                    None => return Ok(HostedRoot::Pages),
                }
            }
            None | Some(None) => return Ok(HostedRoot::Empty),
            Some(Some(key)) => key,
        };
        let noted = match self.newest(Unit::data(subtree), &key) {
            Some(Held::Node { identity, .. }) => Some(Some(identity)),
            Some(Held::Removed) => Some(None),
            Some(Held::Flat | Held::Before) | None => {
                (under.as_ref()).and_then(|under| Txn::noted_in(self, under, &key))
            }
        };
        let identity = match noted {
            Some(Some(identity)) => identity,
            Some(None) => return Ok(HostedRoot::Empty),
            None => {
                let kept = kept().filter(|(kept, ..)| *kept == key);
                return Ok(match kept {
                    Some((_, identity, hint)) => HostedRoot::Node(Root {
                        identity: *identity,
                        hint: *hint,
                        key,
                    }),
                    None => HostedRoot::Pages,
                });
            }
        };
        let entry = self.own.get(identity);
        let entry = entry.or_else(|| self.view.nodes.get(identity));
        let hint = match entry {
            Some(Entry::Record(record) | Entry::Hashes(record)) => record.cell,
            Some(Entry::Removed(_)) | None => None,
        };
        Ok(HostedRoot::Node(Root {
            identity,
            hint,
            key,
        }))
    }

    /// Whether the Merk `named`, which a record of a host names, has a
    /// root by the statement of its generation, or is a Merk of the
    /// pages that no write stated a root for.
    fn had_nodes(&self, named: &HostedMerk) -> bool {
        let bytes = named.generation.get().to_be_bytes();
        let own = self.subtrees.roots.get(&named.generation);
        match own.or_else(|| self.view.subtrees.roots.get(&bytes)) {
            Some(root) => root.is_some(),
            None => named.tree_type.is_none(),
        }
    }

    /// Whether the node of the root of the Merk `merk` is kept as the
    /// pages have it, or a write stated a root for the Merk: the root of
    /// a Merk of the pages is then known without its page.
    fn root_is_kept_or_stated(&self, merk: Generation) -> bool {
        let bytes = merk.get().to_be_bytes();
        self.view.subtrees.page_roots.get(&bytes).is_some()
            || self.subtrees.page_roots.contains_key(&merk)
            || self.subtrees.roots.contains_key(&merk)
            || self.view.subtrees.roots.get(&bytes).is_some()
    }

    /// Holds `root` as the key of the root of the Merk `merk`.
    fn set_root(&mut self, merk: Generation, root: Option<Key>) {
        let before = self.subtrees.roots.insert(merk, root);
        if self.marked() {
            self.undo.push(Undo::Root(merk, before));
        }
    }

    /// States the subtree under `subtree` anew, as `anew` says, or with
    /// `None` takes back what the transaction stated anew of it.
    fn state_anew(&mut self, subtree: Subtree, anew: Option<(Small, Option<u8>)>) {
        self.forget_standing(None);
        let before = match anew {
            Some(anew) => self.subtrees.anew.insert(subtree, anew),
            None => self.subtrees.anew.remove(&subtree),
        };
        if self.marked() {
            self.undo.push(Undo::Anew(subtree, before));
        }
    }

    /// Keeps under the Merk `to` everything that the transaction keeps
    /// under the Merk `from`: its changed nodes in the order of their
    /// keys, and the root it stated.
    fn renote(&mut self, from: Generation, to: Generation) {
        self.forget_standing(None);
        if self.unreached.contains(&from) {
            self.reach_no_more(to);
        }
        self.own.renote(from, to);
        for (merk, _) in &mut self.laid {
            if *merk == from {
                *merk = to;
            }
        }
        if let Some(root) = self.subtrees.roots.remove(&from) {
            self.subtrees.roots.insert(to, root);
        }
        if self.marked() {
            self.undo.push(Undo::Renoted(from, to));
        }
    }

    /// Holds `merk` as the Merk that the transaction has under
    /// `subtree`, or with `None` that it has none there. `takes` says
    /// that the transaction took out what was under the prefix: it
    /// dropped the subtree, or cleared its Merk. What it took out under
    /// a prefix stays taken for it, whatever it enters there afterwards.
    /// `first` is the enter that this is, where it is one of a subtree
    /// under a prefix that has none committed: it is kept where it is
    /// the first thing the transaction states of the prefix.
    fn stand(
        &mut self,
        subtree: Subtree,
        merk: Option<Arc<Standing>>,
        takes: bool,
        first: Option<First>,
    ) {
        // What the transaction took out under a prefix decides what
        // stands below what is committed there, under other prefixes
        // too. An enter decides what stands under its own prefix.
        match takes {
            true => self.forget_standing(Some(Fault::StandingKeptOverATake)),
            false => self.forget_under(subtree),
        }
        let first = first.map(Arc::new);
        let before = self.subtrees.stands.get(&subtree).cloned();
        let held = OwnUnder {
            merk,
            taken: takes || before.as_ref().is_some_and(|before| before.taken),
            first: match &before {
                Some(before) => before.first.clone(),
                None => first,
            },
        };
        self.subtrees.stands.insert(subtree, held);
        if self.marked() {
            self.undo.push(Undo::Stands(subtree, before));
        }
    }

    /// Leaves the name `name`: the Merk of that name, and what is
    /// entered below it, stands no more for the transaction.
    fn leave(&mut self, name: Name) {
        self.forget_standing(Some(Fault::StandingKeptOverATake));
        if self.subtrees.gone.insert(name) && self.marked() {
            self.undo.push(Undo::Gone(name));
        }
    }

    /// Takes the transaction onto the view `to`, which is read over
    /// other pages than its own: a hand-over made the commits under
    /// its view into pages. It is the one place where that is done
    /// ([`Txn::begin_over`]), for an operation and for the commit
    /// alike, and whatever the transaction keeps of the pages before
    /// goes one of three ways. Nothing that it reads afterwards is of
    /// those pages.
    ///
    /// - **Let go**: what it read in the pages, and what it worked out
    ///   from what they answered. The next use reads the pages of `to`.
    /// - **Made exact**: each place that it holds, which is of one
    ///   epoch: the place of each node that it wrote or removed, the
    ///   place that a link names its child at, and the place of the
    ///   root of each Merk that it dropped; in its entries, and in the
    ///   entries that its undo lists hold for a rewind. The pages of
    ///   `to` have the place that their hand-over gave each node
    ///   ([`Below::moved`]), and a node that it gave none lies where
    ///   it lay: at the place that the transaction read it at, or
    ///   where the entry of the view before says its record lay. A
    ///   node that the log alone held had no place, and has one
    ///   there. And each Merk that a record of it names with the tree
    ///   type of an entry, which says that the pages do not have the
    ///   Merk: the pages of `to` have every Merk that a commit
    ///   entered, and the record names it as theirs.
    /// - **Asked again**: what the pages hold under a prefix. The
    ///   transaction keeps no answer: the session keeps each by the
    ///   epoch of the pages that gave it, and asks the pages of an
    ///   epoch, at the first use, what it asked those before
    ///   ([`Session::asked`]).
    ///
    /// The list of a hand-over is of that hand-over alone. A
    /// transaction that had written when a hand-over was made holds
    /// the pages of each since its last operation ([`Self::passed`]),
    /// and makes its places exact by them in their order. Where it
    /// does not hold each (more were made than a transaction is given
    /// the pages of, or it wrote over the pages before without going
    /// onto those of a hand-over that it was not given), its places
    /// are not exact, and the commit of a transaction that holds one
    /// is refused ([`Self::holds_places`]).
    fn onto_other_pages(&mut self, to: &View) {
        let holds = self.holds_places();
        // Every field of the state, with what the crossing does to it.
        // None is left out: a field that is added does not compile
        // here until that is said.
        let Self {
            // Set by the caller, once the commits of `to` are compared
            // with the transaction.
            view,
            from_epoch,
            // Of no pages: what the transaction stated, by the key,
            // the prefix, the name and the generation, and the counts
            // and the marks of its own course.
            reads_one_version: _,
            through: _,
            since: _,
            flat: _,
            looks: _,
            found: _,
            applying: _,
            keys: _,
            met: _,
            savepoints: _,
            undo_scopes: _,
            poisoned: _,
            count: _,
            taken: _,
            unreached: _,
            left_hosts: _,
            pending: _,
            laid: _,
            scopes: _,
            within: _,
            // Let go: the records that it read in the pages, and what
            // the session said of the Merk that the pages have under a
            // prefix.
            seen,
            known,
            last,
            nodes_under,
            // Let go by the caller, as at every change of the view:
            // where a node was found by its key, and what stands under
            // a prefix.
            places: _,
            resolved: _,
            resolved_last: _,
            standing: _,
            // Let go: a node of the pages that was kept as the root of
            // a Merk is the pages' to name again. Made exact: where
            // the pages have the nodes and the flat records of a Merk
            // that a move of the transaction brought or that a clear
            // of it left, and what they mark of it. The rest is by the
            // prefix, the name and the generation.
            subtrees,
            // Made exact: the places in its entries, with the roots of
            // the Merks that it dropped, and in the entries that a
            // rewind puts back; and the Merks that a rewind puts back,
            // as those that stand.
            own,
            took,
            undo,
            scoped,
            // The pages of the hand-overs since the view, by which the
            // places are made exact: let go here.
            passed,
            behind,
        } = self;
        *seen = IdMap::default();
        known.get_mut().clear();
        last.set(None);
        nodes_under.set(None);
        subtrees.page_roots.clear();
        // The transaction goes through every hand-over between its
        // view and `to` where it has the pages of each: those that the
        // session gave it of each epoch between the two, and those of
        // `to`, which the view has itself. So it lacks nothing where
        // it comes here before the session has given it the pages of
        // the newest hand-over. What it was given of an epoch that it
        // does not go through here is let go of with the rest.
        let given = std::mem::take(passed);
        let between: Vec<&Arc<dyn Epoch>> = (given.iter())
            .map(|passed| &passed.pages)
            .filter(|pages| (view.epoch + 1..to.epoch).contains(&Base::epoch(&***pages)))
            .collect();
        let many = to.epoch.saturating_sub(view.epoch);
        let kept = u64::try_from(HAND_OVERS_KEPT).unwrap_or(u64::MAX);
        let each = !std::mem::take(behind)
            && many <= kept
            && u64::try_from(between.len()).is_ok_and(|held| held + 1 == many)
            && (between.iter().zip(view.epoch + 1..))
                .all(|(pages, epoch)| Base::epoch(&***pages) == epoch);
        let newest = to.under.pages();
        let over: Vec<&Arc<dyn Epoch>> = match each {
            true => between.into_iter().chain(newest).collect(),
            // The pages of `to` alone: the places that they do not
            // make exact stay of the epoch that they were read in.
            false => newest.into_iter().collect(),
        };
        // The places are exact for `to` where they were for the view
        // before and the transaction goes through each hand-over
        // between the two.
        let one = *from_epoch == view.epoch && each;
        // The Merks that stand for the view `to`, in the order of
        // their generations, where one has to be found by its
        // generation: the standings of the view are walked for them
        // once.
        let by_generation: OnceCell<Vec<&Arc<Standing>>> = OnceCell::new();
        let standings = || {
            let stands = to.subtrees.stands.range(Bound::Unbounded, false);
            stands.filter_map(|(_, merk)| merk.as_ref())
        };
        let by_generation = || {
            by_generation.get_or_init(|| {
                let mut held: Vec<&Arc<Standing>> = standings().collect();
                held.sort_unstable_by_key(|merk| merk.generation);
                held
            })
        };
        for (at, pages) in over.into_iter().enumerate() {
            let below: &dyn Epoch = &**pages;
            // A node that a commit under the view before stated is
            // named with no place where the transaction read it in
            // the entry of that commit: the log held the entry. The
            // entry says where the record of the node lay, and a
            // hand-over that gave the node no place left it there.
            let lay = |node: Identity| match view.nodes.get(node).filter(|_| at == 0)? {
                Entry::Record(record) | Entry::Hashes(record) => record.cell,
                Entry::Removed(_) => None,
            };
            let exact = |node: Identity, was: Option<Place>| {
                (Below::moved(below, node).or(was)).or_else(|| lay(node))
            };
            // The Merks that the view `to` says the pages have: every
            // one that a commit entered. A record names a Merk by the
            // prefix that it stood under when the record was stated:
            // for the transaction, which may have moved the Merk
            // itself before it stated the record, and a move rewrites
            // no record. So where no Merk of that generation stands
            // under the prefix for the view, the Merk is the one that
            // stands elsewhere by its generation, or none of the
            // view: one that the transaction entered.
            let in_pages = |named: &HostedMerk| {
                let of_it = |merk: &&Arc<Standing>| merk.generation == named.generation;
                let there = to.subtrees.stands.get(&named.subtree);
                if let Some(merk) = there.and_then(Option::as_ref).filter(of_it) {
                    return merk.pages.is_some();
                }
                if planted(Fault::MovedMerkByThePrefixOfItsRecord) {
                    return false;
                }
                let held = by_generation();
                let found = held.binary_search_by_key(&named.generation, |merk| merk.generation);
                found.is_ok_and(|at| held[at].pages.is_some())
            };
            let placed = |node: Identity, entry: &Entry| placed(node, entry, &exact, &in_pages);
            if !planted(Fault::PlacesOfThePagesBefore) {
                let anew: Vec<(Identity, Entry)> = (own.entries())
                    .filter_map(|(node, entry)| Some((node, placed(node, entry)?)))
                    .collect();
                for (identity, entry) in anew {
                    own.put(identity, entry);
                }
                for merk in took.iter_mut().flat_map(|took| &mut took.dropped) {
                    if let Some((root, at)) = &mut merk.root {
                        *at = exact(*root, *at);
                    }
                }
            }
            if !planted(Fault::UndoOfThePagesBefore) {
                let scoped = scoped.iter_mut().flat_map(|(_, undo)| undo);
                for undo in undo.iter_mut().chain(scoped) {
                    if let Undo::Node(identity, Some(entry)) = undo
                        && let Some(now) = placed(*identity, entry)
                    {
                        *entry = now;
                    }
                }
            }
        }
        // A Merk that a move of the transaction brought, and one that
        // a clear of it left, stands for the transaction as the
        // committed Merk stood when it took it. What the view `to`
        // says of that Merk is what holds now ([`Backing`]). A Merk
        // that the transaction entered is none of the view, and stays
        // as it is.
        if took_committed(took) && !planted(Fault::StandingsOfThePagesBefore) {
            let backing = Backing::between(view, to);
            let exact = |merk: &mut Arc<Standing>| {
                if let Some(now) = backing.of(merk) {
                    *merk = Arc::new(now);
                }
            };
            for merk in subtrees
                .stands
                .values_mut()
                .filter_map(|held| held.merk.as_mut())
            {
                exact(merk);
            }
            let scoped = scoped.iter_mut().flat_map(|(_, undo)| undo);
            for undo in undo.iter_mut().chain(scoped) {
                if let Undo::Stands(_, Some(before)) = undo
                    && let Some(merk) = &mut before.merk
                {
                    exact(merk);
                }
            }
        }
        if one || !holds {
            *from_epoch = to.epoch;
        }
    }

    /// Whether the transaction has written nothing, whatever its
    /// batches found: a drop if entered that took nothing, and what
    /// was said a subtree is not under, are no writes.
    fn wrote_nothing(&self) -> bool {
        self.own.is_empty()
            && self.flat.is_empty()
            && self.keys.is_empty()
            && self.subtrees.is_empty()
            && self.subtrees.roots.is_empty()
            && self.took.is_empty()
    }

    /// Takes the pages `pages` of a hand-over that was just made, for
    /// the list of the places that it gave ([`Self::passed`]). A
    /// transaction that has written nothing holds no place and takes
    /// none, and neither does one that reads one version, which goes
    /// onto no other pages. One that came to the view over these
    /// pages before the session gave them has them with its view. One
    /// that holds as many as a transaction is given lets them all go
    /// where one more is made: it can follow its places no further.
    pub(super) fn passed_by(&mut self, pages: &Arc<dyn Epoch>, held: &Arc<AtomicU64>) {
        let reached = Base::epoch(&**pages) <= self.view.epoch;
        if self.reads_one_version || self.behind || reached || self.wrote_nothing() {
            return;
        }
        if self.passed.len() == HAND_OVERS_KEPT {
            self.passed.clear();
            self.behind = true;
            return;
        }
        self.passed.push(Passed::new(pages, held));
    }

    /// Whether the transaction holds a place that it read in the pages,
    /// or a node whose place the pages of a later epoch have to give:
    /// in an entry of a node, or with the root of a Merk that it took
    /// out, which it read in the pages or in an entry of the log. Such
    /// a place is made exact where the transaction goes onto other
    /// pages, by the list of the hand-over that made them
    /// ([`Self::onto_other_pages`]).
    fn holds_places(&self) -> bool {
        let placed = |merk: &Dropped| merk.root.is_some();
        !self.own.is_empty() || self.took.iter().any(|took| took.dropped.iter().any(placed))
    }

    /// Takes out what stands under `subtree` (`transactions.md` CV9).
    /// No record of the Merk is read or written for it.
    ///
    /// - A drop: the Merk leaves its name, nothing is entered under the
    ///   prefix, and what the transaction wrote under it, and under
    ///   every subtree that was entered below it, goes with it.
    ///
    /// `root` is the root of the committed Merk under the prefix, as
    /// the drop record of the commit names it ([`Txn::committed_root`]).
    ///
    /// - A clear, with `clear`: the subtree stays entered, with a Merk
    ///   that has no node and another name, and keeps its host and its
    ///   flat records but for those of the data column. What was
    ///   entered below the Merk before goes as with a drop. A Merk with
    ///   no node has nothing to clear and keeps its name: what is
    ///   entered below it stays.
    fn take_out(
        &mut self,
        session: &Session,
        subtree: Subtree,
        stood: &Stood,
        version: u64,
        clear: bool,
        root: Option<(Identity, Option<Place>)>,
    ) -> Result<(), WriterError> {
        // Every field of the state, with what a drop or a clear does to
        // it. None is left out: a field that is added does not compile
        // here until that is said.
        let Self {
            // Of no prefix.
            view: _,
            from_epoch: _,
            passed: _,
            behind: _,
            reads_one_version: _,
            through: _,
            since: _,
            applying: _,
            met: _,
            left_hosts: _,
            savepoints: _,
            undo_scopes: _,
            poisoned: _,
            count: _,
            taken: _,
            within: _,
            // By the identity of a node and by the generation of a
            // Merk: what the transaction holds of a Merk that goes is
            // read no more, since nothing stands under its prefix, and
            // is left as it is.
            own: _,
            seen: _,
            unreached: _,
            laid: _,
            // What the transaction stated of a prefix for the conflict
            // rule stays as it was stated; the drop or the clear is
            // one more entry of what it took out as a whole.
            took: _,
            looks: _,
            found: _,
            // What the session says of the pages under a prefix.
            known: _,
            last: _,
            // By the unit and by the element, as they were named: the
            // claims and the marks of the write scopes, and the
            // pending marks that stand (`transactions.md` SC9).
            scopes: _,
            pending: _,
            // Each entry of what is taken back names the prefix that
            // held when it was made.
            undo: _,
            scoped: _,
            // What stands under the prefix and below it, the names
            // that are left, the roots of the Merks that go and what
            // was stated anew of the subtree: further down.
            subtrees: _,
            resolved: _,
            resolved_last: _,
            nodes_under: _,
            standing: _,
            // What the transaction wrote by key under the prefix, and
            // under every prefix below it where nothing stands any
            // more, becomes a removal, and so do its flat records
            // there ([`Self::forget`]).
            keys: _,
            flat: _,
            // A place is kept for a key under a prefix, and is asked
            // only while the first Merk of the prefix stands there
            // (`Standing::first`): a Merk that is made again is read by
            // key.
            places: _,
        } = self;
        Counts::add(&session.counts().taken_out);
        let mut took = Took {
            serial: 0,
            first: version,
            met: false,
            prefixes: Vec::new(),
            cleared: Vec::new(),
            names: Vec::new(),
            above: Vec::new(),
            moved: false,
            range: None,
            dropped: Vec::new(),
        };
        match clear {
            true => took.cleared.push(subtree),
            false => took.prefixes.push(subtree),
        }
        // The Merk that a clear leaves under the prefix: one with no
        // node, whose nodes are kept under a generation of its own. It
        // has another name where the Merk before had a node, and the
        // name of that Merk where it had none: what is entered below a
        // Merk with no node stays.
        let cleared = match (clear, stood.merk()) {
            (true, Some(merk)) => {
                let committed = stood.own.is_none();
                let generation = session.new_generation()?;
                let name = match self.root_of(merk, committed) {
                    Some(_) => Name::Made(generation.get()),
                    None => merk.name,
                };
                Some(Arc::new(Standing {
                    name,
                    generation,
                    pages: None,
                    root: None,
                    cleared: merk.cleared || committed,
                    first: false,
                    marked_in_pages: false,
                    ..Standing::clone(merk)
                }))
            }
            (true, None) | (false, _) => None,
        };
        let keeps_its_name = |merk: &Arc<Standing>| {
            cleared
                .as_ref()
                .is_some_and(|cleared| cleared.name == merk.name)
        };
        // The subtrees that the transaction wrote under, and that
        // stand for it before.
        let written: BTreeSet<Subtree> = self.keys.keys().map(|unit| unit.subtree).collect();
        let mut stood_before = Vec::new();
        for under in written {
            let before = self.stood(session, under)?;
            if !before.is_nothing() {
                stood_before.push((under, before));
            }
        }
        // The names under which a Merk stands no more once the subtree
        // is taken out: those that are left here, and that of what is
        // committed now under the prefix, which the transaction reads
        // nothing below from here on ([`Self::stands`]).
        let mut left = Vec::new();
        if let Some(now) = self.view.subtrees.stands.get(subtree.as_bytes()) {
            left.extend(now.as_ref().map(|now| now.name));
        } else if let Some(Some(now)) = session.answered(subtree, self.view.epoch)? {
            left.push(now.name);
        }
        if let Some(own) = stood.own.as_ref().filter(|own| !keeps_its_name(own)) {
            left.push(own.name);
            self.leave(own.name);
        }
        if let Some(committed) = &stood.committed {
            // A Merk with no node keeps its name under a clear, and
            // what is entered below it stays. Its drop record is
            // stated all the same, with no root: commits that are not
            // made into pages yet may have removed its last nodes, and
            // what they say of it is then said of a Merk that the
            // group names.
            if !keeps_its_name(committed) {
                left.push(committed.name);
                self.leave(committed.name);
                took.names.push(committed.name);
                took.above.extend(committed.above.iter().copied());
            }
            let generation = committed.generation;
            let marked = &self.view.subtrees.unreached;
            took.dropped.push(Dropped {
                subtree,
                generation,
                tree_type: session.kind_of(&committed.tree_type),
                root,
                unreached: self.unreached.contains(&generation)
                    || marked.get(&generation.get().to_be_bytes()).is_some()
                    || session.marked_by_pages(generation),
                hosted: committed.host.is_some(),
                at: committed.host.clone(),
                cleared: clear,
            });
        }
        // The root that the transaction stated for a Merk goes with the
        // Merk: nothing is read under its generation again.
        for merk in [&stood.own, &stood.committed].into_iter().flatten() {
            if let Some(before) = self.subtrees.roots.remove(&merk.generation)
                && self.marked()
            {
                self.undo.push(Undo::Root(merk.generation, Some(before)));
            }
        }
        self.stand(subtree, cleared, true, None);
        // What it stated anew of the subtree is in what a clear left,
        // and went with a drop.
        if self.subtrees.anew.contains_key(&subtree) {
            self.state_anew(subtree, None);
        }
        // What it wrote under one that stands no more went with it, and
        // so did the nodes it wrote into a Merk that it cleared. What
        // it wrote under a prefix where nothing stood for it before is
        // left as it is: a commit outside took that subtree, and the
        // transaction reads its records there by prefix and key once
        // something is entered under the prefix again
        // (`transactions.md` WT7b).
        for (under, before) in stood_before {
            // Only what hung below a name that is left can stand no
            // more: nothing else is asked again.
            let hung = |merk: &Arc<Standing>| {
                left.contains(&merk.name) || merk.above.iter().any(|name| left.contains(name))
            };
            let below = [&before.own, &before.committed]
                .into_iter()
                .flatten()
                .any(hung);
            if under != subtree && !below {
                continue;
            }
            if self.stood(session, under)?.is_nothing() {
                self.forget(under, false);
            } else if clear && under == subtree {
                self.forget(under, true);
            }
        }
        self.take_whole(took);
        Ok(())
    }

    /// Makes every record that the transaction wrote under `subtree`
    /// one that it removed: its Merk was taken out. With `data_alone`
    /// those of the data column alone: its Merk was cleared.
    fn forget(&mut self, subtree: Subtree, data_alone: bool) {
        let marked = self.marked();
        for column in Column::ALL {
            if data_alone && column != Column::Data {
                continue;
            }
            let unit = Unit::new(column, subtree);
            let Some(dated) = self.keys.get_mut(&unit) else {
                continue;
            };
            for (key, dated) in dated.iter_mut() {
                match dated.newest {
                    Held::Node { .. } => {
                        let before = std::mem::replace(&mut dated.newest, Held::Removed);
                        if marked {
                            self.undo.push(Undo::Held(unit, key.clone(), before));
                        }
                    }
                    Held::Flat | Held::Removed | Held::Before => {}
                }
            }
            // Its flat records are those it holds under the unit,
            // whatever their keys are dated as: a record that took a
            // node is dated as the removal of that node.
            let first = (unit, Box::<[u8]>::default());
            let held = (self.flat.range(first..)).take_while(|((of, _), _)| *of == unit);
            let held = held.filter(|(_, record)| record.is_some());
            let flat: Vec<_> = held.map(|((_, key), _)| key.clone()).collect();
            for key in flat {
                self.put_flat(unit, &key, None);
            }
        }
    }

    /// The node that hosts the Merk which stands under `subtree` for
    /// the transaction. What the pages hold of the subtree was asked
    /// before.
    fn host_of(
        &self,
        session: &Session,
        subtree: Subtree,
    ) -> Result<Option<HostName>, WriterError> {
        if self.quiet() {
            let pages = session.answered(subtree, self.view.epoch)?.flatten();
            return Ok(pages.and_then(|pages| pages.host.clone()));
        }
        let stood = self.stood(session, subtree)?;
        Ok(stood.merk().and_then(|merk| merk.host.clone()))
    }

    /// Notes that an enter if absent found `merk` committed under
    /// `subtree`, as the enter states the subtree.
    fn find(&mut self, session: &Session, subtree: Subtree, merk: &Arc<Standing>) {
        let known = self.found.iter().any(|(found, _)| *found == subtree);
        if known || planted(Fault::FoundEnterForgotten) {
            return;
        }
        Counts::add(&session.counts().found);
        self.found.push((subtree, Arc::clone(merk)));
        if self.marked() {
            self.undo.push(Undo::Found(subtree));
        }
    }

    /// Notes that a batch found `subtree` not entered under the node
    /// `key` of `host`. What the pages hold of the subtree was asked
    /// before.
    fn look(&mut self, session: &Session, subtree: Subtree, host: Subtree, key: &[u8]) {
        // A subtree that is committed under the node, and that the
        // transaction took before this batch, is out of the way
        // wherever its writes are laid out in their order.
        let committed = self.committed_under(session, subtree);
        let taken = committed.filter(|committed| {
            let under = committed.host.as_ref();
            let hangs = under.is_some_and(|under| under.subtree == host && *under.key == *key);
            hangs && !self.stands(committed, true)
        });
        let found = Look {
            subtree,
            host,
            key: Key::new(key),
            over: taken.map(|taken| taken.name),
        };
        if self.marked() {
            self.undo.push(Undo::Look(Box::new(found.clone())));
        }
        self.looks.push(found);
    }

    /// Whether the Merk that the transaction reads and writes as
    /// `under` may hold a record which its tree does not reach: by an
    /// application of the transaction itself, or of a commit. While
    /// no Merk may, nothing is looked up.
    fn may_hold_unreached(&self, under: &Under) -> bool {
        let merks = [Some(under.own), under.committed];
        let theirs = &self.view.subtrees.unreached;
        if self.unreached.is_empty() && theirs.is_empty() {
            return false;
        }
        merks.into_iter().flatten().any(|merk| {
            self.unreached.contains(&merk) || theirs.get(&merk.get().to_be_bytes()).is_some()
        })
    }

    /// Whether a Merk is marked as one that may hold a record which its
    /// tree does not reach, by the transaction or by a commit of its
    /// view.
    fn marks_any(&self) -> bool {
        !self.unreached.is_empty() || !self.view.subtrees.unreached.is_empty()
    }

    /// Whether the Merk of the generation `merk` may hold a record that
    /// its tree does not reach, by the word of the transaction or of a
    /// commit. Nothing else says it: the record of a host names a Merk
    /// and no mark.
    fn holds_unreached(&self, merk: Generation) -> bool {
        let theirs = &self.view.subtrees.unreached;
        self.unreached.contains(&merk)
            || (!theirs.is_empty() && theirs.get(&merk.get().to_be_bytes()).is_some())
    }

    /// Takes the Merk `merk` to hold a record that its tree may not
    /// reach.
    fn reach_no_more(&mut self, merk: Generation) {
        if self.unreached.insert(merk) && self.marked() {
            self.undo.push(Undo::Unreached(merk));
        }
    }

    /// Notes that a batch which the transaction took leaves a node
    /// under `subtree` that hosts a Merk and that no node links.
    fn leaves_host(&mut self, subtree: Subtree) {
        self.left_hosts.push(subtree);
        if self.marked() {
            self.undo.push(Undo::LeftHost(subtree));
        }
    }

    /// Adds `took` to what the transaction took out as a whole.
    fn take_whole(&mut self, mut took: Took) {
        took.serial = self.taken;
        self.taken += 1;
        if self.marked() {
            self.undo.push(Undo::Took(took.serial));
        }
        self.took.push(took);
    }

    /// Puts the undo list of the open write scope `id` where the list
    /// in `undo` is, and that one in its place.
    fn swap_undo(&mut self, id: ScopeId) {
        let Self { scoped, undo, .. } = self;
        if let Some((_, list)) = scoped.iter_mut().find(|(of, _)| *of == id) {
            std::mem::swap(undo, list);
        }
    }

    /// Takes the kept value of `key` in `unit`, which the transaction
    /// wrote, to be met (CF2a).
    fn take(&mut self, unit: Unit, key: &Key) {
        let keys = self.keys.get_mut(&unit);
        let Some(dated) = keys.and_then(|keys| keys.get_mut(key.as_slice())) else {
            return;
        };
        if !dated.taken {
            dated.taken = true;
            self.met += 1;
            if self.marked() {
                self.undo.push(Undo::Taken(unit, key.clone()));
            }
        }
    }

    /// Whether a mark is open: a write then says what it changed. A
    /// write through a write scope always does, into the scope's own
    /// list.
    fn marked(&self) -> bool {
        self.applying
            || self.within.is_some()
            || !self.savepoints.is_empty()
            || !self.undo_scopes.is_empty()
    }

    fn put(&mut self, merk: Generation, identity: Identity, entry: Entry) {
        let before = self.own.put(identity, entry);
        if before.is_none() {
            self.laid.push((merk, identity));
        }
        if self.marked() {
            self.undo.push(Undo::Node(identity, before));
        }
    }

    /// Puts back what the transaction held of the node `identity`
    /// before a write that is taken back.
    fn put_back(&mut self, identity: Identity, before: Option<Entry>) {
        // The writes of two write scopes come in any order: each takes
        // back its own.
        if before.is_none()
            && let Some(at) = self.laid.iter().rposition(|(_, laid)| *laid == identity)
        {
            self.laid.remove(at);
        }
        self.own.put_back(identity, before);
    }

    fn note(&mut self, merk: Generation, key: &[u8], identity: Option<Identity>) {
        let before = self.own.note(merk, key, identity);
        if self.marked() {
            self.undo.push(Undo::Note(merk, Key::new(key), before));
        }
    }

    /// Notes that the transaction wrote each of `keys` in an operation
    /// that read the version `version`, each with the write that is its
    /// newest of the key from here on. The keys of one unit come
    /// together, so a unit is looked for once.
    fn date(&mut self, keys: &[(Unit, Key, Held, bool)], version: u64) {
        let marked = self.marked();
        let mut at = 0;
        while at < keys.len() {
            let unit = keys[at].0;
            let same = |(other, ..): &&(Unit, Key, Held, bool)| *other == unit;
            let run = keys[at..].iter().take_while(same).count();
            let dated = self.keys.entry(unit).or_default();
            for (_, key, newest, as_before) in &keys[at..at + run] {
                match dated.entry(key.clone()) {
                    btree_map::Entry::Vacant(vacant) => {
                        vacant.insert(Dated {
                            first: version,
                            met: false,
                            taken: false,
                            newest: *newest,
                        });
                        if marked {
                            self.undo.push(Undo::Date(unit, key.clone()));
                        }
                    }
                    // A key that was written before keeps its first
                    // date (`transactions.md` WT5).
                    btree_map::Entry::Occupied(mut held) => {
                        let mut newest = *newest;
                        // A value that is kept is the transaction's own
                        // where the write before stated it.
                        if let (true, Held::Node { stated, .. }) = (*as_before, &mut newest) {
                            let before = held.get().newest;
                            *stated = matches!(before, Held::Node { stated: true, .. });
                        }
                        let newest = &newest;
                        let before = std::mem::replace(&mut held.get_mut().newest, *newest);
                        if marked && before != *newest {
                            self.undo.push(Undo::Held(unit, key.clone(), before));
                        }
                    }
                }
            }
            at += run;
        }
    }

    /// The transaction's newest write of `key` in `unit`, if it wrote
    /// the key into the Merk that stands under the prefix now.
    fn newest(&self, unit: Unit, key: &[u8]) -> Option<Held> {
        let newest = self.keys.get(&unit)?.get(key)?.newest;
        (newest != Held::Before).then_some(newest)
    }

    /// Carries what the transaction keeps under the prefix of each
    /// Merk that a move takes to the prefix that the move brings it
    /// to: `going` has each such Merk with the prefix it leaves, the
    /// prefix it comes to, and the Merk as it stands there. `version`
    /// is what the operation of the moves read.
    ///
    /// Every Merk is taken from its prefix before one is entered: two
    /// can change places. What the transaction holds under a prefix
    /// that a Merk comes to is of a Merk that stood there before, and
    /// is let go of before what comes is laid there.
    ///
    /// The first statement names every field of the state, each with
    /// what a move does to it, and leaves none out: a field that is
    /// added does not compile here until that is said.
    fn carry(
        &mut self,
        session: &Session,
        going: Vec<(Subtree, Subtree, Arc<Standing>)>,
        version: u64,
    ) {
        let marked = self.marked();
        let Self {
            // Of no prefix: the view and the version that the
            // transaction reads, its counts, and what is open of its
            // marks and scopes.
            view: _,
            from_epoch: _,
            passed: _,
            behind: _,
            reads_one_version: _,
            through: _,
            since: _,
            applying: _,
            met: _,
            left_hosts: _,
            savepoints: _,
            undo_scopes: _,
            poisoned: _,
            count: _,
            taken: _,
            within: _,
            // By the identity of a node, and by the generation of a
            // Merk, which a move leaves to the Merk: the nodes with
            // the notes of their keys, the records that reads found
            // in the pages, the Merks that may hold a record which
            // their tree does not reach, and the first writes in their
            // order. The record of a node names the Merks that the
            // node hosts, each with the prefix it stood under when the
            // record was stated: such a Merk is found by its
            // generation ([`names`], [`Self::prefix_now`]).
            own: _,
            seen: _,
            unreached: _,
            laid: _,
            // What the transaction stated of a prefix for the conflict
            // rule, as it was when it was stated: what it took out as
            // a whole, of which the moves of a batch are one entry
            // that names the prefixes of both sides (`transactions.md`
            // MV6), what it found not entered, and what an enter if
            // absent found. Each stays with its prefix.
            took: _,
            looks: _,
            found: _,
            // What the session says of the pages under a prefix, which
            // no write changes.
            known: _,
            last: _,
            // The claims and the marks of the write scopes, and the
            // pending marks that stand: a claim is of a unit, and a
            // mark is of a prefix and a key, whether or not a subtree
            // is entered there and an element is under the key
            // (`transactions.md` MV8, SC9). Each stays with its place.
            scopes: _,
            pending: _,
            // What the writes of the open write scopes changed, each
            // entry naming the prefix that held when it was made: they
            // are taken back in their order.
            scoped: _,
            // What the transaction entered, took out and left: further
            // down, through [`Self::stand`]. The roots it stated are
            // kept by the generation.
            subtrees: _,
            // What was worked out from the standings: let go of where
            // one changes ([`Self::stand`]).
            resolved: _,
            resolved_last: _,
            nodes_under: _,
            standing: _,
            // Carried here, and each change said in `undo`.
            keys,
            flat,
            places,
            undo,
        } = self;
        let mut said = |change: Undo| {
            if marked {
                undo.push(change);
            }
        };
        // Each Merk is taken from its prefix. Of a record key that the
        // transaction wrote, the date and the marks are of the place
        // and stay there (CF1 to CF4); its newest write of the key is
        // of the Merk, and goes with it.
        let mut written = Vec::new();
        let mut records = Vec::new();
        for (old, new, _) in &going {
            for column in Column::ALL {
                let unit = Unit::new(column, *old);
                let mut of_merk = Vec::new();
                let dated = keys.get_mut(&unit).into_iter().flatten();
                for (key, dated) in dated.filter(|_| !planted(Fault::MoveLeavesOwnWrites)) {
                    if dated.newest != Held::Before {
                        let newest = std::mem::replace(&mut dated.newest, Held::Before);
                        said(Undo::Held(unit, key.clone(), newest));
                        of_merk.push((key.clone(), newest));
                    }
                }
                written.push((Unit::new(column, *new), of_merk));
                if column != Column::Data && planted(Fault::MoveLeavesFlatRecords) {
                    continue;
                }
                let first = (unit, Box::<[u8]>::default());
                let of_old = flat.range(first..).take_while(|((of, _), _)| *of == unit);
                let of_old: Vec<_> = of_old.map(|(at, _)| at.clone()).collect();
                for at in of_old {
                    if let Some(value) = flat.remove(&at) {
                        said(Undo::Flat(at.clone(), Some(value.clone())));
                        records.push(((Unit::new(column, *new), at.1), value));
                    }
                }
            }
        }
        // What the transaction holds under a prefix that a Merk comes
        // to, of a Merk that stood there before: its newest writes by
        // key say nothing of the Merk that comes, and its flat records
        // went with the Merk they were of.
        for (_, new, _) in &going {
            if planted(Fault::MoveKeepsWhatStoodThere) {
                break;
            }
            for column in Column::ALL {
                let unit = Unit::new(column, *new);
                for (key, dated) in keys.get_mut(&unit).into_iter().flatten() {
                    if dated.newest != Held::Before {
                        let newest = std::mem::replace(&mut dated.newest, Held::Before);
                        said(Undo::Held(unit, key.clone(), newest));
                    }
                }
                let first = (unit, Box::<[u8]>::default());
                let there = flat.range(first..).take_while(|((of, _), _)| *of == unit);
                let there: Vec<_> = there.map(|(at, _)| at.clone()).collect();
                for at in there {
                    let before = flat.remove(&at);
                    said(Undo::Flat(at, before));
                }
            }
        }
        // Each Merk comes to its prefix with what was taken. A key
        // that the transaction had not written under the prefix is
        // written there by the move, at the version the move read.
        for (unit, of_merk) in written {
            if of_merk.is_empty() {
                continue;
            }
            let dated = keys.entry(unit).or_default();
            for (key, newest) in of_merk {
                match dated.entry(key.clone()) {
                    btree_map::Entry::Vacant(vacant) => {
                        vacant.insert(Dated {
                            first: version,
                            met: false,
                            taken: false,
                            newest,
                        });
                        said(Undo::Date(unit, key));
                    }
                    btree_map::Entry::Occupied(mut held) => {
                        let before = std::mem::replace(&mut held.get_mut().newest, newest);
                        said(Undo::Held(unit, key, before));
                    }
                }
            }
        }
        for (at, value) in records {
            let before = flat.insert(at.clone(), value);
            said(Undo::Flat(at, before));
        }
        // A place names a node of the Merk that stood under the prefix
        // when the place was kept.
        places.retain(|(under, _), _| {
            !(going.iter()).any(|(old, new, _)| under == old || under == new)
        });
        for (old, ..) in &going {
            self.stand(*old, None, true, None);
            if self.subtrees.anew.contains_key(old) {
                self.state_anew(*old, None);
            }
        }
        // A prefix that a subtree is brought to is taken by the move:
        // what a commit enters there afterwards is not read through the
        // moved Merk, and where the prefix had no committed subtree the
        // move is the transaction's enter of one that is new there,
        // which its commit is held to (`transactions.md` MV3, MV6).
        for (_, new, merk) in going {
            let first = (!self.committed_stands(session, new)).then_some(First::New);
            self.stand(new, Some(merk), true, first);
        }
    }

    fn put_flat(&mut self, unit: Unit, key: &[u8], value: Option<Arc<[u8]>>) {
        let at = (unit, Box::<[u8]>::from(key));
        let before = self.flat.insert(at.clone(), value);
        if self.marked() {
            self.undo.push(Undo::Flat(at, before));
        }
    }

    /// Takes back every write since the undo list had the length `to`
    /// ([`Self::unwind`]), as the rewind of a mark does: the stamp
    /// changes, and no place holds.
    fn rewind(&mut self, to: usize) {
        self.unwind(to, true);
        if !planted(Fault::RewindKeepsStamp) {
            self.count += 1;
        }
        self.places.clear();
        // What was taken back may have held every place that the
        // transaction had of pages before its view. Where it holds
        // none now, and no entry that a later rewind would put back,
        // what it writes from here on has places of the pages of its
        // view.
        if self.from_epoch != self.view.epoch && !self.holds_places() && !self.puts_places_back() {
            self.from_epoch = self.view.epoch;
        }
    }

    /// Whether a rewind of the transaction would put back an entry of
    /// a node: such an entry has the places that it was read with.
    fn puts_places_back(&self) -> bool {
        let scoped = self.scoped.iter().flat_map(|(_, undo)| undo);
        let mut undo = self.undo.iter().chain(scoped);
        undo.any(|undo| matches!(undo, Undo::Node(_, Some(_))))
    }

    /// Takes back every write since the undo list had the length `to`:
    /// the newest first, each node, note, date, flat record and subtree
    /// as it was. `of_a_mark` says that a mark is rewound, and not a
    /// batch that was refused after its subtrees were applied.
    fn unwind(&mut self, to: usize, of_a_mark: bool) {
        if self.undo.len() > to {
            self.forget_standing(Some(Fault::StandingKeptOverARewind));
        }
        let planted = |fault| of_a_mark && planted(fault);
        while self.undo.len() > to {
            match self.undo.pop() {
                Some(Undo::Node(..)) if planted(Fault::RewindKeepsNodes) => {}
                Some(Undo::Note(..)) if planted(Fault::RewindKeepsNotes) => {}
                Some(Undo::Date(..) | Undo::Held(..)) if planted(Fault::RewindKeepsDates) => {}
                Some(Undo::Flat(..)) if planted(Fault::RewindKeepsFlat) => {}
                Some(Undo::Node(identity, before)) => {
                    let before = match before {
                        Some(Entry::Record(mut record))
                            if planted(Fault::RewindForgetsWhatChanged) =>
                        {
                            Arc::make_mut(&mut record).changed = Changed::NOTHING;
                            Some(Entry::Record(record))
                        }
                        Some(Entry::Hashes(mut record))
                            if planted(Fault::RewindForgetsWhatChanged) =>
                        {
                            Arc::make_mut(&mut record).changed = Changed::NOTHING;
                            Some(Entry::Hashes(record))
                        }
                        before => before,
                    };
                    self.put_back(identity, before)
                }
                Some(Undo::Note(merk, key, before)) => self.own.note_back(merk, &key, before),
                Some(Undo::Date(unit, key)) => {
                    let keys = self.keys.get_mut(&unit);
                    let dated = keys.and_then(|keys| keys.remove(key.as_slice()));
                    self.met -= dated.map_or(0, |dated| dated.marks());
                    if self.keys.get(&unit).is_some_and(BTreeMap::is_empty) {
                        self.keys.remove(&unit);
                    }
                }
                // The key was written before the mark: it keeps its
                // date, and whether a commit met it (WT8, CF4).
                Some(Undo::Held(unit, key, before)) => {
                    let keys = self.keys.get_mut(&unit);
                    if let Some(dated) = keys.and_then(|keys| keys.get_mut(key.as_slice())) {
                        dated.newest = before;
                    }
                }
                // A rollback that takes the write back forgets its mark
                // (CF2a, CF4).
                Some(Undo::Taken(unit, key)) => {
                    let keys = self.keys.get_mut(&unit);
                    if let Some(dated) = keys.and_then(|keys| keys.get_mut(key.as_slice()))
                        && dated.taken
                    {
                        dated.taken = false;
                        self.met -= 1;
                    }
                }
                Some(Undo::Flat(at, before)) => {
                    match before {
                        Some(before) => self.flat.insert(at, before),
                        None => self.flat.remove(&at),
                    };
                }
                Some(Undo::Stands(subtree, before)) => {
                    match before {
                        Some(before) => self.subtrees.stands.insert(subtree, before),
                        None => self.subtrees.stands.remove(&subtree),
                    };
                }
                Some(Undo::Gone(name)) => {
                    self.subtrees.gone.remove(&name);
                }
                Some(Undo::Root(merk, before)) => {
                    match before {
                        Some(before) => self.subtrees.roots.insert(merk, before),
                        None => self.subtrees.roots.remove(&merk),
                    };
                }
                // The writes of two write scopes come in any order:
                // each takes back its own.
                Some(Undo::Look(found)) => {
                    if let Some(at) = self.looks.iter().rposition(|look| *look == *found) {
                        self.looks.remove(at);
                    }
                }
                Some(Undo::Found(subtree)) => {
                    self.found.retain(|(found, _)| *found != subtree);
                }
                Some(Undo::Anew(subtree, before)) => {
                    match before {
                        Some(before) => self.subtrees.anew.insert(subtree, before),
                        None => self.subtrees.anew.remove(&subtree),
                    };
                }
                // The records that the tree did not reach went with
                // the writes before this.
                Some(Undo::Unreached(merk)) => {
                    self.unreached.remove(&merk);
                }
                // The batch goes, and what it left with it. The writes
                // of two write scopes come in any order.
                Some(Undo::LeftHost(subtree)) => {
                    let at = self.left_hosts.iter().rposition(|left| *left == subtree);
                    if let Some(at) = at {
                        self.left_hosts.remove(at);
                    }
                }
                Some(Undo::Pending(change)) => {
                    let (set, subtree, key) = *change;
                    match (set, planted(Fault::RewindKeepsMarks)) {
                        (_, true) => {}
                        (true, false) => {
                            self.pending.remove(&(subtree, key));
                        }
                        (false, false) => {
                            self.pending.insert((subtree, key));
                        }
                    }
                }
                // Every write under the second Merk since was taken
                // back before this: what is under it is what was under
                // the first.
                Some(Undo::Renoted(from, to)) => {
                    self.own.renote(to, from);
                    for (merk, _) in &mut self.laid {
                        if *merk == to {
                            *merk = from;
                        }
                    }
                    if let Some(root) = self.subtrees.roots.remove(&to) {
                        self.subtrees.roots.insert(from, root);
                    }
                }
                // What was taken out goes with its mark, as an entry
                // does (CF4).
                Some(Undo::Took(serial)) => {
                    let at = self.took.iter().rposition(|took| took.serial == serial);
                    if at
                        .map(|at| self.took.remove(at))
                        .is_some_and(|took| took.met)
                    {
                        self.met -= 1;
                    }
                }
                None => break,
            }
        }
    }
}

/// What the application of one change set does, read before anything of
/// it is written.
#[derive(Default)]
struct Planned<'a> {
    /// The nodes that go: each with its key and its cell.
    removed: Vec<(Generation, Identity, Key, Option<Place>)>,
    /// The nodes that are put: each with whether it is noted.
    put: Vec<(Generation, Identity, Entry, bool)>,
    /// The record keys that are written, each with the write, and with
    /// whether the write keeps a value as the key's newest write had
    /// it: stated by the transaction, or not.
    dated: Vec<(Unit, Key, Held, bool)>,
    /// The record keys whose kept value is taken to be met.
    taken: Vec<(Unit, Key)>,
    /// The flat records that a node of the batch takes: each under the
    /// key of a node that is put, in the data column of a subtree whose
    /// tree type keeps flat records.
    flats: Vec<(Unit, Key)>,
    /// The Merks whose root the batch states as another than it was.
    roots: Vec<(Generation, Option<Key>)>,
    /// The nodes of the pages that are kept as the roots of their
    /// Merks: of those roots, the ones that no write named, and the
    /// roots that the batch is the first to tell as the pages have
    /// them (`Own::page_roots`).
    page_roots: Vec<(Generation, Key, Identity, Option<Place>)>,
    /// The subtrees of those Merks, and of the Merks that the batch is
    /// the first to mark as ones that may hold a record which their
    /// tree does not reach: the record of the host of each names the
    /// Merk.
    rooted: Vec<Subtree>,
    /// The places that no longer hold.
    unplaced: Vec<(Subtree, Key)>,
    /// The Merks that the batch writes by key, or as one that is not
    /// tight: each may hold a record that its tree does not reach from
    /// here on.
    unreached: Vec<Generation>,
    /// The first subtree in whose Merk a change set of the batch would
    /// leave a node that hosts a Merk with no link to it, over pages
    /// ([`Txn::left_hosts`]).
    left_host: Option<Subtree>,
    /// The nodes whose record states the Merks their element hosts:
    /// where each is among the puts, the Merks by position where the
    /// batch names them, and what the node's record said of them
    /// before.
    hosts: Vec<(usize, Option<&'a [Subtree]>, Hosts)>,
    /// The nodes whose put says nothing of what their element hosts,
    /// and that host a Merk which the batch enters or whose root it
    /// moves: where each is among the puts, the Merks by position, and
    /// what the node's record said of them before.
    owed: Vec<(usize, Vec<Option<Subtree>>, Hosts)>,
    /// The Merks that a change of the batch asks a put for which says
    /// itself what its node hosts, and leaves them out: where each such
    /// put is among the puts, the subtree, and its position under the
    /// node (`Txn::left_out`).
    left_out: Vec<(usize, Subtree, u8)>,
    /// Whether a change set of a batch whose stamp stands is applied
    /// by key: its Merk is not the one that its handle read.
    by_key: bool,
}

/// The pages as a move asks them for the Merks above a subtree that its
/// walk found below the Merk it moves: the walk gave the entry of that
/// subtree, and any other prefix is asked of the pages.
struct Walked<'a> {
    base: &'a dyn Base,
    subtree: Subtree,
    entry: &'a PagesEntry,
}

impl Asks<WriterError> for Walked<'_> {
    fn who(&self) -> Asker {
        Asker::Move
    }

    fn epoch(&self) -> u64 {
        self.base.epoch()
    }

    fn entry(&self, subtree: Subtree) -> Result<Option<PagesEntry>, WriterError> {
        match subtree == self.subtree {
            true => Ok(Some(self.entry.clone())),
            false => self.base.entry(subtree).map_err(WriterError::Base),
        }
    }

    fn hosted(
        &self,
        subtree: Subtree,
        host: &HostName,
        at: Option<Handle>,
    ) -> Result<PagesHosted, WriterError> {
        (self.base.hosted(subtree, host, at)).map_err(WriterError::Base)
    }

    fn hosts_any(&self, host: &HostName, at: Option<Handle>) -> Result<bool, WriterError> {
        (self.base.hosts_any(host, at)).map_err(WriterError::Base)
    }

    fn hosted_beside(
        &self,
        subtree: Subtree,
        host: &HostName,
        at: Option<Handle>,
        own: Subtree,
    ) -> Result<Option<(Option<u8>, PagesHosted)>, WriterError> {
        (self.base.hosted_beside(subtree, host, at, own)).map_err(WriterError::Base)
    }
}

/// Whether a commit from outside the transaction can have been applied
/// since the handles that staged a batch read: one answer for the batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outside {
    /// None can: the handles read the version that the application
    /// reads, or none of them told a stamp, as where a write is made
    /// with no handle.
    Nothing,
    /// One can: the oldest read of the handles was made at this
    /// version, which is not the one that the application reads.
    Read(u64),
    /// A handle was opened in an earlier life of the transaction: its
    /// read cannot be dated.
    Undated,
}

impl Outside {
    /// The answer for a batch that was staged as `staged` says, in a
    /// transaction whose count was `since` when it last ended, and that
    /// is applied at the version `now`.
    fn of(staged: &Staged<'_>, since: u64, now: u64) -> Self {
        match staged.stamp.or(staged.oldest) {
            None => Self::Nothing,
            Some((count, _)) if count < since => Self::Undated,
            Some((_, read)) if read != now => Self::Read(read),
            Some(_) => Self::Nothing,
        }
    }
}

/// What an application was told of its batch.
#[derive(Clone, Copy)]
struct Told<'a, 'b> {
    /// Whether the transaction is as the handles of the batch read it.
    /// For one change set it is so only where the Merk under its prefix
    /// is the one its handle read ([`Txn::plan_merk`]).
    as_read: bool,
    kept: &'a dyn Fn(Subtree, &[u8]) -> Option<Kept<'a>>,
    made: &'a dyn Fn(Subtree, &[u8]) -> bool,
    /// Whether the batch is tight and applied as its handles read: a
    /// node that its handle made is then one that no key has, in a
    /// Merk whose tree reaches every record.
    tight: bool,
    /// The stamp the batch tells for all its handles.
    stamp: Option<(u64, u64)>,
    /// The count of the transaction when it last ended: a stamp from
    /// before it is of an earlier life, and dates no read.
    since: u64,
    /// The version the application reads.
    now: u64,
    /// Whether a commit from outside can have been applied since the
    /// handles of the batch read.
    outside: Outside,
    /// Whether the batch entered a Merk under a subtree: one that has
    /// no node but those the batch puts.
    entered: &'b dyn Fn(Subtree) -> bool,
    /// Whether a move of the batch brought a Merk to a subtree: the
    /// node that hosts it from here on states its generation.
    brought: &'b dyn Fn(Subtree) -> bool,
    /// Whether a move of the batch took a Merk that the node under a
    /// key of a subtree hosted before the batch: a put of that node
    /// which names what it hosts states it, whatever its record kept.
    left: &'b dyn Fn(Subtree, &[u8]) -> bool,
    /// The root that a change set of the batch states for the Merk of
    /// a subtree: the key of the root node, or `Some(None)` for a Merk
    /// that it leaves with no node. `None` where no change set of the
    /// batch states one.
    root_of: &'b dyn Fn(Subtree) -> Option<Option<Key>>,
}

/// A written node as the application lays it.
struct Laid {
    record: Record,
    /// Whether the node's value is one the transaction stated itself:
    /// `None` for a value that is kept as the key's newest write had it.
    stated: Option<bool>,
    /// Whether the node keeps a value of the committed state that a
    /// commit wrote since its read, or whose read cannot be dated: the
    /// write is taken to be met (CF2a). So is a value that is stated
    /// over a node of the committed state which hosts a Merk, or holds
    /// the element of a tree whose data is a Merk, where a commit wrote
    /// the key since the handles of the batch read (CF9).
    taken: bool,
}

/// Why a written node is not laid.
enum Stop {
    /// It keeps its value, and no node is under its key. `by_others`
    /// says that commits outside the transaction are the cause: the read
    /// can be dated, a commit since wrote the key, and nothing the
    /// transaction wrote took the node away.
    NoValue {
        by_others: bool,
    },
    Error(WriterError),
}

impl From<WriterError> for Stop {
    fn from(error: WriterError) -> Self {
        Self::Error(error)
    }
}

/// The change set a written node is of, as far as the application has
/// read it.
#[derive(Clone, Copy)]
struct Shape<'a, 'b> {
    merk: &'a MerkWrite<'b>,
    /// How the transaction reads and writes under the Merk's prefix.
    under: Under,
    /// The identity of each written node and what it replaces.
    nodes: &'a [(Identity, Old)],
    /// Whether the nodes come in the order of their keys.
    in_order: bool,
    /// Whether the removed keys come in their order.
    removed_in_order: bool,
}

/// A transaction of a [`Session`]: it reads its own writes and otherwise
/// the newest view at each operation, and its commit publishes its writes
/// as one group.
///
/// A [`Scope`] of it is written through such a handle too
/// ([`Scope::txn`]): it reads and writes what the transaction holds,
/// under the claims of its scope.
pub struct Txn<'s> {
    session: &'s Session,
    /// What the transaction holds. The session knows it too, to compare
    /// each commit with it (`Session::meet_others`).
    state: Arc<Mutex<State>>,
    /// Who reads and writes through this handle: the transaction
    /// itself, or one of its write scopes.
    who: Who,
}

/// The state of a transaction, held for one call. Through a write scope
/// the scope's own undo list stands in the place of the transaction's
/// for the call: every write then says what it changed, and says it to
/// the scope.
struct Locked<'a> {
    state: MutexGuard<'a, State>,
    /// The Merks of its own that a commit of the transaction made such
    /// as no element hosts, each as the transaction held it before.
    /// They are put back when the call ends, unless the commit got
    /// past its last refusal that keeps the transaction as it is: a
    /// commit that is refused so changes nothing of its transaction
    /// ([`Txn::commit`]).
    as_entered: Vec<(Subtree, Option<Arc<Standing>>)>,
}

impl std::ops::Deref for Locked<'_> {
    type Target = State;

    fn deref(&self) -> &State {
        &self.state
    }
}

impl std::ops::DerefMut for Locked<'_> {
    fn deref_mut(&mut self) -> &mut State {
        &mut self.state
    }
}

impl Drop for Locked<'_> {
    fn drop(&mut self) {
        if !planted(Fault::LetGoKeptOverARefusal) {
            for (subtree, merk) in std::mem::take(&mut self.as_entered) {
                if let Some(held) = self.state.subtrees.stands.get_mut(&subtree) {
                    held.merk = merk;
                }
                self.state.forget_under(subtree);
            }
        }
        if let Some(id) = self.state.within.take() {
            self.state.swap_undo(id);
        }
    }
}

/// Which subtree hangs below which, for the claims of write scopes
/// (`transactions.md` SC3): by every place a subtree hangs for the
/// transaction, or hung before a write of a scope that is open took it
/// out. That is where the batch that asks enters it, where the
/// transaction entered it, where a commit entered it, and where the
/// pages have it, whether or not the subtree still stands there: a
/// claim of another scope is on the subtree as it was before, so what
/// is below a subtree that an open scope took out is refused, and not
/// read as nothing.
struct Hung<'a, F> {
    state: &'a State,
    /// The subtrees that the batch which asks enters, each with the
    /// subtree of its host.
    entering: &'a [(Subtree, Subtree)],
    /// What the pages hold of a subtree.
    pages: F,
}

impl<E, F> Lineage for Hung<'_, F>
where
    F: FnMut(Subtree) -> Result<Option<Arc<Standing>>, E>,
{
    type Error = E;

    fn below(&mut self, subtree: &Subtree, above: &Subtree) -> Result<bool, E> {
        let host = |merk: &Standing| merk.host.as_ref().map(|host| host.subtree);
        let mut seen = BTreeSet::from([*subtree]);
        let mut reached = vec![*subtree];
        while let Some(at) = reached.pop() {
            let stated = self.entering.iter().filter(|(entered, _)| *entered == at);
            let mut hosts: Vec<Subtree> = stated.map(|(_, host)| *host).collect();
            let own = self.state.subtrees.stands.get(&at);
            hosts.extend(own.and_then(|held| held.merk.as_deref()).and_then(host));
            // What a write of an open scope replaced is in that scope's
            // list, and in the list of the call that asks.
            let lists = self.state.scoped.iter().map(|(_, list)| list);
            for undone in lists.chain([&self.state.undo]).flatten() {
                if let Undo::Stands(
                    of,
                    Some(OwnUnder {
                        merk: Some(merk), ..
                    }),
                ) = undone
                    && *of == at
                {
                    hosts.extend(host(merk));
                }
            }
            if let Some(Some(committed)) = self.state.view.subtrees.stands.get(at.as_bytes()) {
                hosts.extend(host(committed));
            }
            hosts.extend((self.pages)(at)?.as_deref().and_then(host));
            for host in hosts {
                if host == *above {
                    return Ok(true);
                }
                if seen.insert(host) {
                    reached.push(host);
                }
            }
        }
        Ok(false)
    }
}

/// What a claim that was not granted is to the caller.
fn overlap<E: From<WriterError>>(refused: Refused<E>) -> E {
    match refused {
        Refused::Overlap(unit) => WriterError::ScopeOverlap(unit).into(),
        Refused::Lineage(error) => error,
    }
}

/// A write scope of a transaction (`transactions.md` section 9): what
/// one thread writes the transaction through, beside the scopes of
/// other threads.
///
/// - **It claims the units it touches**, a column of a subtree each: a
///   unit that it read is read by any number of scopes and written by
///   none, and a unit that it wrote is its own until it ends (SC3). A
///   call that a claim of another open scope stands against is refused
///   at once ([`WriterError::ScopeOverlap`]) and has no effect. A
///   batch claims as the engine's scope has it (`crate::scope`): what
///   it writes, the Merks that a node it puts names as hosted, and
///   everything below a subtree that it drops, clears or moves.
/// - **It reads its own writes, then the transaction's, then what is
///   committed** (SC4). The writes of all scopes are in the one part
///   of the layer that the transaction has: the claims keep a scope
///   from every unit that another open scope wrote.
/// - **It ends by its merge or its rollback** (SC6). What each of its
///   writes changed is in an undo list of its own. A merge puts that
///   list onto the transaction's where a savepoint or an undo scope of
///   the transaction is open, so that a rewind of that mark takes the
///   scope's writes with what came before them; with no mark open the
///   list is let go. A rollback takes the list back, the newest first,
///   and what the other scopes wrote stays: their units are others. A
///   scope that is dropped is rolled back.
/// - **The transaction's savepoints, its undo scopes, its commit and
///   its rollback need every scope closed** (SC8).
pub struct Scope<'s> {
    txn: Txn<'s>,
}

impl std::fmt::Debug for Scope<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Scope").finish_non_exhaustive()
    }
}

impl<'s> Scope<'s> {
    /// The handle that reads and writes through the scope.
    pub const fn txn(&self) -> &Txn<'s> {
        &self.txn
    }

    /// Ends the scope: its writes are the transaction's from here on.
    pub fn merge(self) {
        self.txn.end_scope(true);
    }

    /// Ends the scope and takes back what was written through it.
    pub fn rollback(self) {
        self.txn.end_scope(false);
    }
}

impl Drop for Scope<'_> {
    fn drop(&mut self) {
        self.txn.end_scope(false);
    }
}

impl std::fmt::Debug for Txn<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Txn").finish_non_exhaustive()
    }
}

/// What a written node replaces.
enum Old {
    /// Nothing: the node is new.
    None,
    /// A record of the layer.
    Record(Arc<Record>),
    /// A record that differs from the page's in its hashes alone, or the
    /// page's own.
    Page(Arc<Record>),
}

impl Old {
    fn record(&self) -> Option<&Arc<Record>> {
        match self {
            Self::None => None,
            Self::Record(record) | Self::Page(record) => Some(record),
        }
    }
}

/// A move of a batch ([`SubtreeWrite::Move`]).
#[derive(Clone, Copy)]
struct Moving<'a> {
    /// The prefix the subtree is entered under before the batch.
    from: Subtree,
    /// The prefix it has afterwards.
    to: Subtree,
    /// The element that hosts it afterwards.
    host: HostPut<'a>,
    /// Whether the move names a read of the node that hosts it before.
    read: bool,
    /// The prefixes of the subtrees below it, before and afterwards.
    below: &'a [(Subtree, Subtree)],
}

/// The move that `write` is, where it is one.
fn moving<'a>(write: &SubtreeWrite<'a>) -> Option<Moving<'a>> {
    match *write {
        SubtreeWrite::Move {
            from,
            to,
            host,
            read,
            below,
        } => Some(Moving {
            from,
            to,
            host,
            read: read.is_some(),
            below,
        }),
        _ => None,
    }
}

/// The generation that the flat records of `column` of `merk` are kept
/// under, and the prefix under which the pages have them, where they
/// have them. Those of the data column go with the Merk's nodes: a
/// clear takes them, and leaves those of the other columns.
/// The nearer of two subtrees in the order of the prefixes: the first
/// of them, or with `back` the last.
fn nearest(back: bool, one: Option<Subtree>, other: Option<Subtree>) -> Option<Subtree> {
    match (one, other) {
        (Some(one), Some(other)) => Some(match back {
            false => one.min(other),
            true => one.max(other),
        }),
        (one, other) => one.or(other),
    }
}

/// The first key after every key that begins with `prefix`, where there
/// is one.
fn past(prefix: &[u8]) -> Option<Vec<u8>> {
    let mut past = prefix.to_vec();
    while let Some(last) = past.pop() {
        if last < u8::MAX {
            past.push(last + 1);
            return Some(past);
        }
    }
    None
}

fn flat_of(merk: &Standing, column: Column) -> (Generation, Option<Subtree>) {
    match column {
        Column::Data => (merk.generation, merk.pages),
        Column::Aux | Column::Roots | Column::Meta => (merk.flat, merk.flat_pages),
    }
}

/// The place that a group states with the root of a Merk, where that
/// root is a node of the pages and `place` is where its record lies.
fn of_root(place: Option<Place>) -> Option<Place> {
    place.filter(|_| !planted(Fault::RootOfPagesUnplaced))
}

/// Whether `named`, of the record of a host, is the Merk of the
/// generation `merk`, which stands under `subtree`. A Merk is found by
/// its generation: the prefix that the record names is the one the
/// Merk stood under when the record was stated
/// ([`State::prefix_now`]).
fn names(named: &HostedMerk, subtree: Subtree, merk: Generation) -> bool {
    let by_prefix = planted(Fault::HostedByThePrefixOfTheRecord);
    named.generation == merk && !(by_prefix && named.subtree != *subtree.as_bytes())
}

/// The Merks that the record of a host is to state, by their places.
#[derive(Clone, Copy)]
enum Wanted<'a> {
    /// Those that the put names.
    Named(&'a [Subtree]),
    /// Those that the record named before, each under the prefix of
    /// now where one is to be named at its place
    /// ([`State::prefix_now`]), with what a change of the batch hung
    /// among them.
    Carried(&'a [Option<Subtree>]),
    /// Those that the record named before.
    AsBefore,
}

/// Whether a transaction that took `took` holds a Merk as a move of it
/// brought it or as a clear of it left it: a copy of the committed
/// Merk as it stood then ([`Backing`]).
fn took_committed(took: &[Took]) -> bool {
    (took.iter()).any(|took| took.moved || took.dropped.iter().any(|merk| merk.cleared))
}

/// Where the pages of a view have a Merk that a transaction holds as a
/// move of it brought it, or as a clear of it left it. The transaction
/// holds such a Merk as the committed one stood when it took it, and a
/// hand-over changes where the pages have the nodes and the flat
/// records of a Merk, what they mark of it, and, for a Merk that a
/// commit cleared, the generation that its flat records are kept
/// under: it writes them under the generation of the nodes. `current`
/// is the view that the transaction's Merks are exact for, and
/// `target` the view whose pages are read.
struct Backing<'a> {
    /// The Merks that stand for the target view, in the order of the
    /// generations of their nodes.
    target: Vec<&'a Arc<Standing>>,
    /// Those that stand for the current view, in the order of the
    /// generations that their flat records are kept under.
    current: Vec<&'a Arc<Standing>>,
}

impl<'a> Backing<'a> {
    /// Walks the standings of both views.
    fn between(current: &'a View, target: &'a View) -> Self {
        let stands = |view: &'a View| -> Vec<&'a Arc<Standing>> {
            let stands = view.subtrees.stands.range(Bound::Unbounded, false);
            stands.filter_map(|(_, merk)| merk.as_ref()).collect()
        };
        let (mut current, mut target) = (stands(current), stands(target));
        current.sort_unstable_by_key(|merk| merk.flat);
        target.sort_unstable_by_key(|merk| merk.generation);
        Self { target, current }
    }

    /// `merk` as the pages of the target view have it, where that is
    /// otherwise than it says. A Merk that a move brought keeps the
    /// generation of its nodes: it is that Merk of the target view,
    /// and has its nodes, its mark and its flat records as that one.
    /// A Merk that a clear left has a generation of the transaction's
    /// for its nodes, and the flat records of the Merk that it
    /// cleared: the one whose flat records the current view has under
    /// the same generation, which is followed to the target view by
    /// the generation of its nodes. A Merk that the transaction
    /// entered is neither.
    fn of(&self, merk: &Standing) -> Option<Standing> {
        let now = |generation: Generation| {
            let target = &self.target;
            let at = target.binary_search_by_key(&generation, |now| now.generation);
            at.ok().map(|at| target[at])
        };
        let (theirs, nodes) = match now(merk.generation) {
            Some(theirs) => (theirs, true),
            None => {
                let current = &self.current;
                let at = current.binary_search_by_key(&merk.flat, |stood| stood.flat);
                (at.ok().and_then(|at| now(current[at].generation))?, false)
            }
        };
        let (pages, marked_in_pages) = match nodes {
            true => (theirs.pages, theirs.marked_in_pages),
            false => (merk.pages, merk.marked_in_pages),
        };
        let exact = (pages, marked_in_pages, theirs.flat, theirs.flat_pages);
        let held = (merk.pages, merk.marked_in_pages, merk.flat, merk.flat_pages);
        (exact != held).then(|| Standing {
            pages,
            marked_in_pages,
            flat: theirs.flat,
            flat_pages: theirs.flat_pages,
            ..merk.clone()
        })
    }
}

/// What the commit of a transaction is refused with that holds a node
/// which it read before more hand-overs than it has the pages of
/// ([`State::onto_other_pages`], [`HAND_OVERS_KEPT`]).
const OVER_HAND_OVERS: &str =
    "the transaction holds nodes that it read before more hand-overs than it has the pages of";

/// The entry `entry` of the node `identity` as it is over other pages:
/// with each place in it as `exact` gives it, the place of the node
/// and the place that each link names its child at, and with each
/// Merk that its record names and that those pages have (`in_pages`)
/// named as theirs, with no tree type of an entry. `None` where
/// nothing changes.
fn placed(
    identity: Identity,
    entry: &Entry,
    exact: &dyn Fn(Identity, Option<Place>) -> Option<Place>,
    in_pages: &dyn Fn(&HostedMerk) -> bool,
) -> Option<Entry> {
    let record = match entry {
        Entry::Record(record) | Entry::Hashes(record) => record,
        Entry::Removed(gone) => {
            let at = exact(identity, gone.1);
            return (at != gone.1).then(|| Entry::Removed(Arc::new((gone.0.clone(), at))));
        }
    };
    let named = |link: &Option<Link>| {
        let link = link.as_ref()?;
        match link.child {
            Some(child) => exact(child, link.hint),
            None => link.hint,
        }
    };
    let said = |link: &Option<Link>| link.as_ref().and_then(|link| link.hint);
    let cell = exact(identity, record.cell);
    let (left, right) = (named(&record.left), named(&record.right));
    let of_pages = |merk: &HostedMerk| merk.tree_type.is_some() && in_pages(merk);
    let hosts = match &record.hosts {
        Hosts::These(merks) if merks.iter().any(of_pages) => {
            let merks = merks.iter().map(|merk| HostedMerk {
                tree_type: merk.tree_type.clone().filter(|_| !in_pages(merk)),
                ..merk.clone()
            });
            Some(Hosts::these(merks.collect()))
        }
        Hosts::These(_) | Hosts::Cell => None,
    };
    let places = cell == record.cell && left == said(&record.left) && right == said(&record.right);
    if places && hosts.is_none() {
        return None;
    }
    let mut now = Record::clone(record);
    now.cell = cell;
    if let Some(hosts) = hosts {
        now.hosts = hosts;
    }
    if let Some(link) = &mut now.left {
        link.hint = left;
    }
    if let Some(link) = &mut now.right {
        link.hint = right;
    }
    let now = Arc::new(now);
    Some(match entry.is_hashes() {
        true => Entry::Hashes(now),
        false => Entry::Record(now),
    })
}

/// A subtree that a batch found not entered under a node.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Look {
    subtree: Subtree,
    /// The subtree and the key of the node.
    host: Subtree,
    key: Key,
    /// The name of the subtree that was committed under the node when
    /// the batch looked, where the transaction had taken it by then.
    over: Option<Name>,
}

/// Checks that `entered`, the Merk that stands under `subtree`, has the
/// tree type and the host that an enter of the subtree if it is absent
/// states.
fn same(
    subtree: Subtree,
    entered: &Standing,
    tree_type: &[u8],
    stated: Option<HostName>,
) -> Result<(), WriterError> {
    let differs = |differs| {
        let differs = Box::new(differs);
        Err(WriterError::Batch(BatchError::EnteredOtherwise {
            subtree,
            differs,
        }))
    };
    if *entered.tree_type != *tree_type {
        return differs(Differs::TreeType {
            entered: entered.tree_type.as_slice().into(),
            stated: tree_type.into(),
        });
    }
    if entered.host == stated {
        return Ok(());
    }
    let entered = entered.host.clone();
    differs(Differs::Host { entered, stated })
}

/// What a transaction says of the root of a Merk
/// ([`Txn::said_of_root`]). No API: a test asks the layer through it.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootSaid {
    /// The generation of the Merk, by which the group of a commit names
    /// it.
    pub generation: u64,
    /// The statement of the Merk's generation, the transaction's own
    /// before that of its view: `None` where no write stated a root,
    /// and `Some(None)` for a Merk that was left with no root.
    pub stated: Option<Option<Vec<u8>>>,
    /// Whether a node stands under the key that the statement names, by
    /// what the transaction wrote and what the layer notes: `None`
    /// where it names no key, and where neither says.
    pub node: Option<bool>,
    /// Whether the Merk is marked as one that may hold a record which
    /// its tree does not reach.
    pub marked: bool,
    /// Whether the record of the host names the Merk.
    pub named: bool,
}

impl<'s> Txn<'s> {
    pub(super) fn new(session: &'s Session) -> Self {
        let state = Arc::new(Mutex::new(State::fresh(session.view(), 0)));
        session.register(&state);
        Self {
            session,
            state,
            who: Who::OUTSIDE,
        }
    }

    /// A transaction that reads the newest view of `session` as it is
    /// now, and no view after it. It writes nothing, so no commit is
    /// compared with it, and the session does not keep it among its
    /// open transactions.
    pub(super) fn at_one_version(session: &'s Session) -> Self {
        let state = State {
            reads_one_version: true,
            ..State::fresh(session.view(), 0)
        };
        Self {
            session,
            state: Arc::new(Mutex::new(state)),
            who: Who::OUTSIDE,
        }
    }

    /// The session.
    pub const fn session(&self) -> &'s Session {
        self.session
    }

    fn lock(&self) -> Locked<'_> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(id) = self.who.id() {
            state.swap_undo(id);
            state.within = Some(id);
        }
        Locked {
            state,
            as_entered: Vec::new(),
        }
    }

    /// Holds the transaction for a call on its savepoints or its undo
    /// scopes, which none takes while a write scope is open, nor
    /// through one (`transactions.md` SC8).
    fn unscoped(&self) -> Result<Locked<'_>, SavepointError> {
        let state = self.lock();
        match self.who.id().is_some() || state.scopes.any_open() {
            true => Err(SavepointError::ScopesOpen),
            false => Ok(state),
        }
    }

    /// Opens a write scope of the transaction ([`Scope`]). Any number
    /// may be open. None is opened on a transaction that is poisoned,
    /// nor through a scope.
    pub fn scope(&self) -> Result<Scope<'s>, WriterError> {
        if self.who.id().is_some() {
            return Err(WriterError::ScopesOpen);
        }
        let mut state = self.lock();
        if state.poisoned {
            return Err(WriterError::Poisoned);
        }
        let id = state.scopes.open();
        state.scoped.push((id, Vec::new()));
        let txn = Self {
            session: self.session,
            state: Arc::clone(&self.state),
            who: Who::scope(id),
        };
        Ok(Scope { txn })
    }

    /// Whether a write scope of the transaction is open.
    pub fn scopes_open(&self) -> bool {
        self.lock().scopes.any_open()
    }

    /// Ends the write scope that this handle is of, where it is open:
    /// with its merge, or with its rollback.
    fn end_scope(&self, merge: bool) {
        let Some(id) = self.who.id() else {
            return;
        };
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(at) = state.scoped.iter().position(|(of, _)| *of == id) else {
            return;
        };
        let (_, mut list) = state.scoped.remove(at);
        state.scopes.close(id);
        match merge {
            // What a merged scope wrote is the transaction's: a mark of
            // the transaction that was set before takes it back with
            // what was written before the scope (WT8).
            true => {
                if state.marked() && !planted(Fault::MergeForgetsItsWrites) {
                    state.undo.append(&mut list);
                }
            }
            false => {
                std::mem::swap(&mut state.undo, &mut list);
                state.rewind(0);
                std::mem::swap(&mut state.undo, &mut list);
            }
        }
    }

    /// Takes the read claim of this handle on `unit`
    /// (`transactions.md` SC3): kept for a write scope until it ends,
    /// and checked alone for the transaction itself, which reads as a
    /// scope that ends with the call. `pages` says what the pages hold
    /// of a subtree.
    fn claim_read<E: From<WriterError>>(
        &self,
        state: &mut State,
        unit: Unit,
        pages: impl FnMut(Subtree) -> Result<Option<Arc<Standing>>, E>,
    ) -> Result<(), E> {
        if !state.scopes.any_open() {
            return Ok(());
        }
        let mut scopes = std::mem::take(&mut state.scopes);
        let mut hung = Hung {
            state,
            entering: &[],
            pages,
        };
        let claimed = scopes.read(self.who, unit, &mut hung);
        state.scopes = scopes;
        claimed.map_err(overlap)
    }

    /// Takes the claims of `batch` for this handle (SC3), all of them
    /// or none: as the engine's scope takes them
    /// (`crate::scope`, "Claims"). The transaction itself writes as a
    /// scope that is opened for the batch and merged with it: that
    /// scope is given back, to be closed after the application.
    fn claim_batch(
        &self,
        state: &mut State,
        batch: &Batch<'_>,
        base: &dyn Base,
    ) -> Result<Option<ScopeId>, WriterError> {
        if !state.scopes.any_open() {
            return Ok(None);
        }
        let mut units: Vec<Unit> = (batch.merks.iter())
            .map(|merk| Unit::data(merk.subtree))
            .collect();
        units.extend(batch.records.iter().map(RecordWrite::unit));
        let mut whole = batch.leaving();
        let mut entering = Vec::new();
        let every = |subtree| Column::ALL.map(|column| Unit::new(column, subtree));
        for write in batch.subtrees {
            let subtree = write.subtree();
            match write {
                SubtreeWrite::Enter { host, .. } | SubtreeWrite::EnterIfAbsent { host, .. } => {
                    units.push(Unit::data(subtree));
                    entering.extend(host.map(|host| (subtree, host.subtree)));
                }
                SubtreeWrite::Clear { .. } | SubtreeWrite::Convert { .. } => {
                    units.push(Unit::data(subtree));
                }
                SubtreeWrite::Drop { .. }
                | SubtreeWrite::DropUnder { .. }
                | SubtreeWrite::DropIfEntered { .. } => units.extend(every(subtree)),
                SubtreeWrite::Move { .. }
                | SubtreeWrite::RemoveIfEntered { .. }
                | SubtreeWrite::NotUnder { .. } => {}
            }
        }
        // A move claims every prefix it names, on either side, whole
        // and in every column, with what is below each (MV8).
        for named in batch
            .moves()
            .flat_map(|moving| moving.named().collect::<Vec<_>>())
        {
            units.extend(every(named));
            whole.push(named);
        }
        units.sort_unstable();
        units.dedup();
        // What is written is no read beside: the Merks that a node
        // names as hosted, the Merk of a node that a drop is dated by,
        // and a subtree that is said not to be under a node.
        let nodes = batch.merks.iter().flat_map(|merk| merk.nodes);
        let hosted = nodes.filter_map(|node| match node.hosted {
            Hosted::Set(hosted) => Some(hosted),
            Hosted::Keep => None,
        });
        let mut reads: Vec<Unit> = (hosted.flatten())
            .map(|hosted| Unit::data(*hosted))
            .collect();
        reads.extend(batch.subtrees.iter().filter_map(|write| match write {
            SubtreeWrite::DropUnder {
                host,
                read: Some(_),
                ..
            } => Some(Unit::data(host.subtree)),
            _ => None,
        }));
        reads.extend(batch.not_under().map(|(subtree, _)| Unit::data(subtree)));
        reads.retain(|unit| units.binary_search(unit).is_err());
        reads.sort_unstable();
        reads.dedup();
        let mut scopes = std::mem::take(&mut state.scopes);
        let (id, alone) = match self.who.id() {
            Some(id) => (id, None),
            None => {
                let id = scopes.open();
                (id, Some(id))
            }
        };
        let session = self.session;
        let mut hung = Hung {
            state,
            entering: &entering,
            pages: |at| session.of_pages(at, &OfBase(base, Asker::Claim)),
        };
        let claimed = scopes.write(id, &units, &reads, &whole, &mut hung);
        if let (Err(_), Some(id)) = (&claimed, alone) {
            scopes.close(id);
        }
        state.scopes = scopes;
        claimed.map_err(overlap)?;
        Ok(alone)
    }

    /// Begins an operation: it reads the newest view (`transactions.md`
    /// RD4), and the commits since the view of the operation before are
    /// compared with what the transaction wrote (CF3).
    ///
    /// A caller hands the pages of a view to each operation. So an
    /// operation stays on the view of the operation before where the
    /// newest is read over other pages: the transaction goes over a
    /// hand-over where its caller takes the pages anew ([`Self::pin`]),
    /// and at its commit, which reads no page of the caller's. A
    /// rollback of the whole transaction ([`Self::rollback`]) sets it
    /// on the newest view, with nothing held of any pages.
    ///
    /// An operation that answers its caller or takes a write is
    /// refused here where an ask of the pages at a first use failed
    /// ([`Session::asks_read`]), whichever transaction asked, and the
    /// ask that its own begin made among them: what was read beside
    /// such an ask may have taken a prefix for one with nothing under
    /// it.
    fn begin(&self, state: &mut State) -> Result<(), WriterError> {
        self.begin_over(state, false);
        self.session.asks_read()
    }

    /// [`Self::begin`], and with `over` also onto a view that is read
    /// over other pages than the view of the operation before. What the
    /// transaction keeps of those pages is let go or made exact then,
    /// here and nowhere else ([`State::onto_other_pages`]).
    fn begin_over(&self, state: &mut State, over: bool) {
        if state.reads_one_version {
            return;
        }
        if self.session.latest.load(Ordering::Acquire) == state.view.version
            && self.session.epoch.load(Ordering::Acquire) == state.view.epoch
        {
            return;
        }
        let published = self.session.published();
        let crossing = published.view.epoch != state.view.epoch;
        if crossing && !over {
            return;
        }
        if crossing {
            state.onto_other_pages(&published.view);
        }
        let newest = published.view.version;
        // The commits are compared with the transaction as they are
        // published. One that was published and has not come to that
        // yet is compared here, from the key sets the session keeps.
        let kept_from = (published.commits.front()).map_or(u64::MAX, |(version, _)| *version);
        if newest > state.through && kept_from > state.through + 1 {
            // The key set of such a commit is no longer kept: every
            // write is taken to be met.
            for dated in state.keys.values_mut().flat_map(BTreeMap::values_mut) {
                if !dated.met && dated.first < newest {
                    dated.met = true;
                    state.met += 1;
                }
            }
            let mut met = 0;
            for took in state.took.iter_mut() {
                if !took.met && took.first < newest {
                    took.met = true;
                    met += 1;
                }
            }
            state.met += met;
        }
        let through = state.through;
        for (version, theirs) in (published.commits.iter()).filter(|(at, _)| *at > through) {
            if !planted(Fault::CommitsNotCompared) {
                state.met += state.compare(self.session, *version, theirs);
            }
        }
        state.through = state.through.max(newest);
        state.view = Arc::clone(&published.view);
        state.forget_standing(Some(Fault::StandingKeptOverACommit));
        state.places.clear();
        if !state.found.is_empty() {
            self.lay_found(state);
        }
    }

    /// Lays out again the enters if absent that found a committed
    /// subtree, over the commits that the view has taken in since: the
    /// engine applies such an enter again where the transaction's
    /// writes are laid out over a commit, and so the subtree is
    /// entered, with no record, where that commit took it out.
    ///
    /// Where the Merk that an enter found stands no more, nothing is
    /// committed under its prefix, and the transaction states nothing
    /// of the prefix itself but a clear of that Merk, the transaction
    /// enters the subtree: with
    /// the tree type, the host and the Merks above of the one it found,
    /// as an enter if absent of a subtree that is absent does. Its
    /// commit then holds that Merk as it holds any that an enter if
    /// absent made (`Self::settle`). Where a commit has entered a
    /// subtree there again, the commit holds the enter against that
    /// one, and nothing is done here. A subtree that went with a Merk
    /// above it is not entered: its host is in no Merk that stands.
    ///
    /// It is made where an operation takes in a newer view, and again
    /// at the commit: a rewind can have taken the enter back.
    fn lay_found(&self, state: &mut State) {
        for at in 0..state.found.len() {
            let (subtree, was) = (state.found[at].0, Arc::clone(&state.found[at].1));
            if state.stands(&was, true) || state.committed_under(self.session, subtree).is_some() {
                continue;
            }
            // What the transaction made of the prefix itself stands in
            // the enter's place, but for what its clear left of the
            // Merk it found: that stood while the Merk was committed.
            let held = state.subtrees.stands.get(&subtree);
            let cleared = match held.map(|held| held.merk.as_ref()) {
                None => None,
                Some(Some(own)) if own.cleared => Some(Arc::clone(own)),
                Some(_) => continue,
            };
            let theirs = &state.view.subtrees.gone;
            let left = |name: &Name| {
                state.subtrees.gone.contains(name) || theirs.get(&name.bytes()).is_some()
            };
            if was.above.iter().any(left) {
                continue;
            }
            if let Some(cleared) = cleared {
                // Laid out again, the enter makes the subtree and the
                // clear leaves it with no node: the Merk that the
                // clear left stands by itself from here on.
                // It has a name of its own: a Merk with no node
                // kept its name when it was cleared, and the view has
                // left that name with the Merk that was found.
                let merk = Standing {
                    name: Name::Made(cleared.generation.get()),
                    if_absent: true,
                    cleared: false,
                    host_in_pages: was.host.as_ref().map(|_| true),
                    ..Standing::clone(&cleared)
                };
                state.stand(subtree, Some(Arc::new(merk)), false, None);
                continue;
            }
            let Ok(generation) = self.session.new_generation() else {
                state.poisoned = true;
                return;
            };
            let merk = Standing {
                name: Name::Made(generation.get()),
                above: was.above.clone(),
                generation,
                pages: None,
                flat: generation,
                flat_pages: None,
                tree_type: was.tree_type.clone(),
                host: was.host.clone(),
                root: None,
                if_absent: true,
                cleared: false,
                // The Merk it found hung under the node: a commit that
                // removed the node since has noted its key.
                host_in_pages: was.host.as_ref().map(|_| true),
                first: false,
                marked_in_pages: false,
            };
            let first = First::IfAbsent {
                tree_type: merk.tree_type.clone(),
                host: merk.host.clone(),
            };
            state.stand(subtree, Some(Arc::new(merk)), false, Some(first));
            Counts::add(&self.session.counts().entered);
        }
    }

    /// The view that a cursor of the transaction reads the committed
    /// side from: the newest, taken where the cursor is opened
    /// (`transactions.md` RD6).
    pub fn pin(&self) -> Arc<View> {
        let mut state = self.lock();
        self.begin_over(&mut state, true);
        Arc::clone(&state.view)
    }

    /// The key that a cursor over the nodes of the Merk under `subtree`
    /// comes to from `from` on, or with `back` from `from` back: the
    /// nearest key on that side under which the Merk has a node, as the
    /// transaction reads it over the view `at` (`transactions.md` RD6).
    ///
    /// Two sides are merged in the order of their keys. The committed
    /// side is that of `at`, the view of the cursor's open
    /// ([`Self::pin`]): the nodes that the pages have of the Merk which
    /// stands under the prefix, with what the commits of `at` note of
    /// that Merk. A commit after `at` is not seen. The transaction's
    /// own writes are as they are at this call, and stand before the
    /// committed side under their keys: a key that it removed has no
    /// node, whatever is committed there.
    ///
    /// `None` where no key on that side has a node, and where nothing
    /// is entered under the prefix. It is a read of the Merk's nodes
    /// for the claims of the write scopes (SC2). Where a move of the
    /// transaction decides what is under the prefix, the call is
    /// refused once a commit has met the transaction, as its read is,
    /// and once a commit was published that `at` does not hold (MV7):
    /// it has then taken no claim.
    pub fn step<P: Pages>(
        &self,
        pages: &P,
        at: &Arc<View>,
        subtree: Subtree,
        from: Bound<&[u8]>,
        back: bool,
    ) -> Result<Option<Vec<u8>>, P::Error> {
        let mut state = self.lock();
        self.begin(&mut state)?;
        let session = self.session;
        session.of_pages(subtree, &OfPages(pages, Asker::Cursor))?;
        state.cursor_beside_a_move(session, at, subtree)?;
        self.claim_read(&mut state, Unit::data(subtree), |of| {
            session.of_pages(of, &OfPages(pages, Asker::Cursor))
        })?;
        let at = match planted(Fault::CursorReadsTheNewestView) {
            true => Arc::clone(&state.view),
            false => Arc::clone(at),
        };
        let nearer = |one: &[u8], other: &[u8]| match back {
            true => one > other,
            false => one < other,
        };
        let mut from: Bound<Vec<u8>> = match from {
            Bound::Included(key) => Bound::Included(key.to_vec()),
            Bound::Excluded(key) => Bound::Excluded(key.to_vec()),
            Bound::Unbounded => Bound::Unbounded,
        };
        loop {
            let bound = match &from {
                Bound::Included(key) => Bound::Included(key.as_slice()),
                Bound::Excluded(key) => Bound::Excluded(key.as_slice()),
                Bound::Unbounded => Bound::Unbounded,
            };
            let beside = state.at_view(&at, |state| {
                state.changed_beside(session, subtree, bound, back)
            });
            let Some((prefix, changed)) = beside? else {
                return Ok(None);
            };
            let page = match prefix {
                Some(prefix) => pages.beside(prefix, bound, back)?,
                None => None,
            };
            let Some((changed, present)) = changed else {
                return Ok(page);
            };
            if let Some(page) = page
                && nearer(&page, &changed)
            {
                return Ok(Some(page));
            }
            // The changed key is the nearest, or the page's own: it is
            // shown where it has a node, and stepped over where it has
            // none, with the page's node under it.
            let shown = match present {
                true => !planted(Fault::CursorMissesWhatChanged),
                false => planted(Fault::CursorShowsWhatWasRemoved),
            };
            if shown {
                return Ok(Some(changed));
            }
            from = Bound::Excluded(changed);
        }
    }

    /// Whether a reader of rows over the view `at` has the node under
    /// `key` of the Merk under `subtree` from the layer and not from a
    /// page: the key is one under which that Merk has a node otherwise
    /// than the pages have it, or none ([`Self::step`]). Such a reader
    /// takes a node's key, its value and the length of Merk's record of
    /// it from the pages, so a key that this answers `false` for has all
    /// three as the pages have them.
    pub fn listed<P: Pages>(
        &self,
        pages: &P,
        at: &Arc<View>,
        subtree: Subtree,
        key: &[u8],
    ) -> Result<bool, P::Error> {
        let mut state = self.lock();
        self.begin(&mut state)?;
        let session = self.session;
        session.of_pages(subtree, &OfPages(pages, Asker::Cursor))?;
        state.cursor_beside_a_move(session, at, subtree)?;
        self.claim_read(&mut state, Unit::data(subtree), |of| {
            session.of_pages(of, &OfPages(pages, Asker::Cursor))
        })?;
        let beside = state.at_view(at, |state| {
            state.changed_beside(session, subtree, Bound::Included(key), false)
        });
        let nearest = beside?.and_then(|(_, changed)| changed);
        Ok(nearest.is_some_and(|(found, _)| found == key))
    }

    /// The node under `key` of the Merk under `subtree`, as a cursor
    /// that stands on the key reads it over the view `at` of its open
    /// ([`Self::step`]): by the key, the transaction's own newest write
    /// of it first, then what `at` notes under it, then the pages' node
    /// with what `at` holds of that node.
    ///
    /// The node is of the cursor's open. A put that keeps its value by
    /// the handle it is shown with is staged under the stamp of that
    /// moment ([`Self::stamp`] where [`Self::pin`] was taken), as a put
    /// of a handle that was opened then: where a commit was taken in or
    /// the transaction was rewound since, the stamp stands no more, and
    /// the keep is applied by key and dated by it (`transactions.md`
    /// CF2a).
    pub fn read_at<P: Pages>(
        &self,
        pages: &P,
        at: &Arc<View>,
        subtree: Subtree,
        key: &[u8],
        with_value: bool,
    ) -> Result<Read<P::Node>, P::Error> {
        let mut state = self.lock();
        self.begin(&mut state)?;
        let session = self.session;
        session.of_pages(subtree, &OfPages(pages, Asker::Cursor))?;
        state.cursor_beside_a_move(session, at, subtree)?;
        self.claim_read(&mut state, Unit::data(subtree), |of| {
            session.of_pages(of, &OfPages(pages, Asker::Cursor))
        })?;
        let at = match planted(Fault::CursorReadsTheNewestView) {
            true => Arc::clone(&state.view),
            false => Arc::clone(at),
        };
        let found = state.at_view(&at, |state| state.by_key_at(session, subtree, key));
        let mut held = |identity| state.at_view(&at, |state| state.held_of(identity).cloned());
        Self::found_by_key(session, pages, &mut held, found?, key, with_value)
    }

    /// The read that `found` is of the node under `key`, which was
    /// looked for by the key ([`State::by_key_at`]): where neither the
    /// transaction nor its view notes anything under the key, the
    /// pages' node, with what `held` says is read of that node outside
    /// the pages ([`State::held_of`]).
    fn found_by_key<P: Pages>(
        session: &Session,
        pages: &P,
        held: &mut dyn FnMut(Identity) -> Option<Entry>,
        found: ByKey,
        key: &[u8],
        with_value: bool,
    ) -> Result<Read<P::Node>, P::Error> {
        let prefix = match found {
            ByKey::Entry(identity, record) => return Ok(Read::Entry(identity, record)),
            ByKey::None | ByKey::Pages(None) => return Ok(Read::None),
            ByKey::Pages(Some(prefix)) => prefix,
        };
        let Some(node) = pages.node(prefix, key, None, with_value)? else {
            return Ok(Read::None);
        };
        // What is held of the page's node outside the pages stands
        // before the page: its hashes and its links, where a write left
        // its value. A node that is held as removed, or under another
        // key, is none of this key.
        let Some(cell) = pages.handle(&node) else {
            return Ok(Read::Page(node));
        };
        let Some(identity) = session.identity_at(cell)? else {
            return Ok(Read::None);
        };
        Ok(match held(identity) {
            None => Read::Page(node),
            Some(Entry::Record(record) | Entry::Hashes(record)) if *record.key == *key => {
                Read::Entry(identity, record)
            }
            Some(_) => Read::None,
        })
    }

    /// The committed read of the node under `key` of the Merk under
    /// `subtree` (`transactions.md` RD10): the node as the committed
    /// state of this operation has it, whatever the transaction wrote
    /// under the key or of the subtree. It is what a transaction reads
    /// there that has written nothing: by the key, what the view notes
    /// under it, else the pages' node with what the view holds of it.
    ///
    /// It is a read of the Merk's nodes for the claims of the write
    /// scopes, and no move of the transaction refuses it (MV5).
    pub fn committed_read<P: Pages>(
        &self,
        pages: &P,
        subtree: Subtree,
        key: &[u8],
        with_value: bool,
    ) -> Result<Read<P::Node>, P::Error> {
        let mut state = self.lock();
        self.begin(&mut state)?;
        let session = self.session;
        self.claim_read(&mut state, Unit::data(subtree), |of| {
            session.of_pages(of, &OfPages(pages, Asker::Read))
        })?;
        session.of_pages(subtree, &OfPages(pages, Asker::Read))?;
        // What a transaction reads that has written nothing, at the
        // view of this operation.
        let committed = State::fresh(Arc::clone(&state.view), 0);
        let reads: &State = match planted(Fault::CommittedReadShowsItsWrites) {
            true => &state,
            false => &committed,
        };
        let found = reads.by_key_at(session, subtree, key)?;
        let mut held = |identity| reads.held_of(identity).cloned();
        Self::found_by_key(session, pages, &mut held, found, key, with_value)
    }

    /// The committed read of the flat record under `key` in `unit`
    /// (`transactions.md` RD10): what the commits wrote into the Merk
    /// that is committed under the prefix, else that the pages are to
    /// be asked, and under which prefix; whatever the transaction
    /// wrote under the key or of the subtree.
    pub fn committed_flat_read<P: Pages>(
        &self,
        pages: &P,
        unit: Unit,
        key: &[u8],
    ) -> Result<Flat, P::Error> {
        let mut state = self.lock();
        self.begin(&mut state)?;
        let session = self.session;
        self.claim_read(&mut state, unit, |of| {
            session.of_pages(of, &OfPages(pages, Asker::Read))
        })?;
        session.of_pages(unit.subtree, &OfPages(pages, Asker::Read))?;
        if planted(Fault::CommittedReadShowsItsWrites)
            && let Some(own) = state.flat.get(&(unit, Box::<[u8]>::from(key)))
        {
            return Ok(Flat::Held(own.clone()));
        }
        let committed = State::fresh(Arc::clone(&state.view), 0);
        Ok(Self::committed_flat(&committed, session, unit, key)?)
    }

    /// The key that a cursor over the flat records of `unit` comes to
    /// from `from` on, or with `back` from `from` back: the nearest key
    /// on that side under which the unit has a record, as the
    /// transaction reads it over the view `at` of the cursor's open
    /// (`transactions.md` RD6). The two sides are merged as
    /// [`Self::step`] merges them: the flat records that the pages
    /// have of the Merk which stands under the prefix, with what the
    /// commits of `at` wrote of them, and the transaction's own writes
    /// as they are at this call. It is a read of the unit for the
    /// claims of the write scopes (SC2).
    pub fn flat_step<P: Pages>(
        &self,
        pages: &P,
        at: &Arc<View>,
        unit: Unit,
        from: Bound<&[u8]>,
        back: bool,
    ) -> Result<Option<Vec<u8>>, P::Error> {
        let mut state = self.lock();
        self.begin(&mut state)?;
        let session = self.session;
        session.of_pages(unit.subtree, &OfPages(pages, Asker::Cursor))?;
        state.cursor_beside_a_move(session, at, unit.subtree)?;
        self.claim_read(&mut state, unit, |of| {
            session.of_pages(of, &OfPages(pages, Asker::Cursor))
        })?;
        let at = match planted(Fault::CursorReadsTheNewestView) {
            true => Arc::clone(&state.view),
            false => Arc::clone(at),
        };
        let nearer = |one: &[u8], other: &[u8]| match back {
            true => one > other,
            false => one < other,
        };
        let mut from: Bound<Vec<u8>> = match from {
            Bound::Included(key) => Bound::Included(key.to_vec()),
            Bound::Excluded(key) => Bound::Excluded(key.to_vec()),
            Bound::Unbounded => Bound::Unbounded,
        };
        loop {
            let bound = match &from {
                Bound::Included(key) => Bound::Included(key.as_slice()),
                Bound::Excluded(key) => Bound::Excluded(key.as_slice()),
                Bound::Unbounded => Bound::Unbounded,
            };
            let beside = state.at_view(&at, |state| {
                state.flat_changed_beside(session, unit, bound, back)
            });
            let (under, changed) = beside?;
            let page = match under {
                Some(under) => pages.flat_beside(under, bound, back)?,
                None => None,
            };
            let Some((changed, present)) = changed else {
                return Ok(page);
            };
            if let Some(page) = page
                && nearer(&page, &changed)
            {
                return Ok(Some(page));
            }
            let shown = match present {
                true => !planted(Fault::CursorMissesWhatChanged),
                false => planted(Fault::CursorShowsWhatWasRemoved),
            };
            if shown {
                return Ok(Some(changed));
            }
            from = Bound::Excluded(changed);
        }
    }

    /// The flat record under `key` in `unit`, as a cursor that stands
    /// on the key reads it over the view `at` of its open
    /// ([`Self::flat_step`]): the transaction's own write of the key,
    /// else what the commits of `at` wrote into the Merk that stands
    /// under the prefix, else that the pages are to be asked, and
    /// under which prefix.
    pub fn flat_at<P: Pages>(
        &self,
        pages: &P,
        at: &Arc<View>,
        unit: Unit,
        key: &[u8],
    ) -> Result<Flat, P::Error> {
        let mut state = self.lock();
        self.begin(&mut state)?;
        let session = self.session;
        session.of_pages(unit.subtree, &OfPages(pages, Asker::Cursor))?;
        state.cursor_beside_a_move(session, at, unit.subtree)?;
        self.claim_read(&mut state, unit, |of| {
            session.of_pages(of, &OfPages(pages, Asker::Cursor))
        })?;
        if let Some(own) = state.flat.get(&(unit, Box::<[u8]>::from(key))) {
            return Ok(Flat::Held(own.clone()));
        }
        let at = match planted(Fault::CursorReadsTheNewestView) {
            true => Arc::clone(&state.view),
            false => Arc::clone(at),
        };
        let found = state.at_view(&at, |state| Self::committed_flat(state, session, unit, key));
        Ok(found?)
    }

    /// Whether the data column of `subtree` may hold a node of a Merk
    /// beside its flat records, as the transaction reads it at this
    /// call. RocksDB keeps one record under a key of that column,
    /// whichever way it was written and whichever way it is asked for:
    /// where a node can stand, a read of flat records and a cursor of
    /// them show it as the record it is, and where none can, they ask
    /// for flat records alone.
    ///
    /// It is asked once for a subtree while the transaction stands as
    /// it is: the answer is kept with the count and the version of the
    /// view, and a read that finds no flat record under its key asks
    /// nothing again.
    pub fn holds_nodes<P: Pages + ?Sized>(
        &self,
        pages: &P,
        subtree: Subtree,
    ) -> Result<bool, P::Error> {
        if planted(Fault::NoNodeBesideFlatRecords) {
            return Ok(false);
        }
        let mut state = self.lock();
        self.begin(&mut state)?;
        let session = self.session;
        Counts::add(&session.counts().nodes_asked);
        let (count, version) = (state.count, state.view.version);
        if let Some(kept) = state.nodes_under.get()
            && (kept.0, kept.1, kept.2) == (count, version, subtree)
        {
            return Ok(kept.3);
        }
        Counts::add(&session.counts().nodes_worked_out);
        session.of_pages(subtree, &OfPages(pages, Asker::Read))?;
        let holds = state.holds_nodes(session, subtree)?;
        (state.nodes_under).set(Some((count, version, subtree, holds)));
        Ok(holds)
    }

    /// [`Self::holds_nodes`], as a cursor reads the subtree over the
    /// view `at` of its open: asked where the cursor first moves.
    pub fn holds_nodes_at<P: Pages + ?Sized>(
        &self,
        pages: &P,
        at: &Arc<View>,
        subtree: Subtree,
    ) -> Result<bool, P::Error> {
        if planted(Fault::NoNodeBesideFlatRecords) {
            return Ok(false);
        }
        let mut state = self.lock();
        self.begin(&mut state)?;
        let session = self.session;
        Counts::add(&session.counts().nodes_asked);
        Counts::add(&session.counts().nodes_worked_out);
        session.of_pages(subtree, &OfPages(pages, Asker::Cursor))?;
        let holds = state.at_view(at, |state| state.holds_nodes(session, subtree));
        Ok(holds?)
    }

    /// [`Self::holds_nodes`], of the Merk that is committed under the
    /// prefix, whatever the transaction did there: for the committed
    /// read of a key (`transactions.md` RD10).
    pub fn committed_holds_nodes<P: Pages + ?Sized>(
        &self,
        pages: &P,
        subtree: Subtree,
    ) -> Result<bool, P::Error> {
        if planted(Fault::NoNodeBesideFlatRecords) {
            return Ok(false);
        }
        let mut state = self.lock();
        self.begin(&mut state)?;
        let session = self.session;
        Counts::add(&session.counts().nodes_asked);
        Counts::add(&session.counts().nodes_worked_out);
        session.of_pages(subtree, &OfPages(pages, Asker::Read))?;
        let committed = State::fresh(Arc::clone(&state.view), 0);
        Ok(committed.holds_nodes(session, subtree)?)
    }

    /// The key that a cursor over the data column of `subtree` comes to
    /// from `from` on, or with `back` from `from` back, as the
    /// transaction reads it over the view `at`: the nearest key on that
    /// side under which the column has a record, which is a node of the
    /// Merk ([`Self::step`]) or a flat record ([`Self::flat_step`]).
    /// RocksDB keeps both in one column family, in the order of their
    /// keys, and so does this step.
    ///
    /// The pages keep both under one prefix too, and their cursor of
    /// the nodes comes to a flat record of theirs, whatever the layer
    /// did to it since. A key of that cursor under which the layer
    /// notes no node, and under which it removed a flat record, holds
    /// no record and is stepped over.
    pub fn data_step<P: Pages>(
        &self,
        pages: &P,
        at: &Arc<View>,
        subtree: Subtree,
        from: Bound<&[u8]>,
        back: bool,
    ) -> Result<Option<Vec<u8>>, P::Error> {
        let unit = Unit::data(subtree);
        let record = self.flat_step(pages, at, unit, from, back)?;
        let past_the_record = |key: &[u8]| match (&record, back) {
            (Some(record), false) => key >= record.as_slice(),
            (Some(record), true) => key <= record.as_slice(),
            (None, _) => false,
        };
        let mut over: Option<Vec<u8>> = None;
        let node = loop {
            let on = match &over {
                Some(key) => Bound::Excluded(key.as_slice()),
                None => from,
            };
            let Some(key) = self.step(pages, at, subtree, on, back)? else {
                break None;
            };
            if past_the_record(&key) {
                break None;
            }
            // Nearer than every flat record that the layer shows: a
            // node, or a flat record of the pages that the layer
            // removed.
            let removed = !self.listed(pages, at, subtree, &key)?
                && matches!(self.flat_at(pages, at, unit, &key)?, Flat::Held(None));
            if !removed {
                break Some(key);
            }
            over = Some(key);
        };
        Ok(node.or(record))
    }

    /// How many records the column of `unit` holds in the subtrees
    /// after the unit's own in the order of their prefixes, or with
    /// `back` in those before it, as a cursor of the transaction over
    /// each of them shows them which was opened at the view `at`:
    /// counted from the nearest subtree on and up to `limit`. It is
    /// what a step of a cursor from no key asks, where the records of
    /// every subtree of a column lie in one order
    /// (`flat-store.md`, rule 6).
    ///
    /// With `stand_ins`, as the engine's cursor counts
    /// ([`Cursor::beside_with`](crate::txn::Cursor::beside_with)):
    /// where their unit is of the same column, its subtree is passed
    /// as one with no record, and each of its keys from
    /// [`StandIns::low`] on and below [`StandIns::high`] counts as one
    /// record, after those of the subtrees and up to `limit` with them.
    ///
    /// **What is counted.** What the column family of RocksDB holds
    /// beside the subtree, whoever wrote a record and wherever it
    /// stands: in the pages, in a commit of the session, or among the
    /// transaction's own writes. The kinds of record, and how each is
    /// come to:
    ///
    /// - a node of a Merk, in the data column: [`Self::step`], which
    ///   merges what the layer notes of the Merk with the pages'
    ///   cursor;
    /// - a flat record, in every column: [`Self::flat_step`], which
    ///   merges the layer's flat records with the pages'. In the data
    ///   column the nodes and the flat records of a subtree lie on one
    ///   line, in the order of their keys ([`Self::data_step`]), and a
    ///   flat record of the pages that the layer removed is no record;
    /// - a key that stands for a record (`stand_ins`), which whoever
    ///   asks passes: the marks of a flat drop, counted after the
    ///   subtrees;
    /// - what a drop took out is no record: nothing stands under a
    ///   dropped prefix for the transaction, whatever the pages still
    ///   hold under it, and neither step comes to a key there;
    /// - what a plain delete of a batch leaves behind on RocksDB, the
    ///   records under the prefix of a tree that it removed with what
    ///   the tree held: **not counted**. The engine drops that subtree,
    ///   here as on today's pages, and RocksDB keeps its records: the
    ///   stated difference of `engine.md` ("A plain delete of a batch
    ///   removes a tree with what it holds").
    ///
    /// The subtrees it comes to are those the pages have a record
    /// under ([`Pages::neighbour`]), those that the transaction or a
    /// commit of `at` entered, took out or brought, and every subtree
    /// that the session has read or written a node under: a subtree
    /// with no record for this cursor is passed, at the cost of a step
    /// in it. Each is read as [`Self::step`] and [`Self::flat_step`]
    /// read it, and is refused where they are.
    pub fn beside<P: Pages>(
        &self,
        pages: &P,
        at: &Arc<View>,
        unit: Unit,
        back: bool,
        limit: usize,
        stand_ins: Option<StandIns<'_>>,
    ) -> Result<usize, P::Error> {
        let column = unit.column;
        let apart = stand_ins
            .filter(|stand_ins| stand_ins.unit.column == column)
            .map(|stand_ins| stand_ins.unit.subtree);
        let (mut from, mut found) = (unit.subtree, 0);
        while found < limit {
            let held = {
                let mut state = self.lock();
                self.begin(&mut state)?;
                state.at_view(at, |state| state.held_beside(column, from, back))
            };
            let known = match planted(Fault::BesideAsksThePagesAlone) {
                true => None,
                false => nearest(back, held, self.session.seen_beside(from, back)),
            };
            let next = nearest(back, known, pages.neighbour(column, from, back)?);
            let Some(next) = next else {
                break;
            };
            if Some(next) != apart {
                let of = Unit::new(column, next);
                found += self.count(pages, at, of, None, limit - found)?;
            }
            from = next;
        }
        if let Some(stand_ins) = stand_ins.filter(|_| found < limit) {
            let range = Some((stand_ins.low, stand_ins.high));
            found += self.count(pages, at, stand_ins.unit, range, limit - found)?;
        }
        Ok(found)
    }

    /// How many records of `unit` a cursor of the transaction shows
    /// which was opened at the view `at`, up to `limit`: the nodes of
    /// its Merk for the data column, and its flat records for another.
    /// With `range`, those whose key is at or after its first key and
    /// below its second.
    fn count<P: Pages>(
        &self,
        pages: &P,
        at: &Arc<View>,
        unit: Unit,
        range: Option<(&[u8], &[u8])>,
        limit: usize,
    ) -> Result<usize, P::Error> {
        let mut found = 0;
        let mut from: Bound<Vec<u8>> = match range {
            Some((low, _)) => Bound::Included(low.to_vec()),
            None => Bound::Unbounded,
        };
        while found < limit {
            let bound = match &from {
                Bound::Included(key) => Bound::Included(key.as_slice()),
                Bound::Excluded(key) => Bound::Excluded(key.as_slice()),
                Bound::Unbounded => Bound::Unbounded,
            };
            let came = match unit.column {
                Column::Data if planted(Fault::BesideCountsNodesAlone) => {
                    self.step(pages, at, unit.subtree, bound, false)?
                }
                Column::Data => self.data_step(pages, at, unit.subtree, bound, false)?,
                Column::Aux | Column::Roots | Column::Meta => {
                    self.flat_step(pages, at, unit, bound, false)?
                }
            };
            let within = |came: &Vec<u8>| range.is_none_or(|(_, high)| came.as_slice() < high);
            let Some(came) = came.filter(within) else {
                break;
            };
            found += 1;
            from = Bound::Excluded(came);
        }
        Ok(found)
    }

    /// Sets the pending mark on the element under `key` of `subtree`,
    /// or with `pending` false takes it off (`transactions.md` SC9): a
    /// write stopped below that element, and the transaction is not
    /// committed while the mark stands (CM1).
    ///
    /// A mark is no claim and writes no record: nothing is read for
    /// it, and the stamp of the transaction stays. It is taken back
    /// with the write scope, the savepoint or the undo scope that it
    /// was set in, as a write is, and so is its taking off.
    pub fn set_pending(&self, subtree: Subtree, key: &[u8], pending: bool) {
        let mut state = self.lock();
        let at = (subtree, Key::new(key));
        let changed = match pending {
            true => state.pending.insert(at.clone()),
            false => state.pending.remove(&at),
        };
        if changed && state.marked() {
            let (subtree, key) = at;
            state
                .undo
                .push(Undo::Pending(Box::new((pending, subtree, key))));
        }
    }

    /// Whether the pending mark stands on the element under `key` of
    /// `subtree`.
    pub fn is_pending(&self, subtree: Subtree, key: &[u8]) -> bool {
        self.lock().pending.contains(&(subtree, Key::new(key)))
    }

    /// The version of the view that the transaction is on: the newest,
    /// but where the newest is read over other pages than the
    /// transaction took last, the last one over its own.
    pub fn version(&self) -> u64 {
        let mut state = self.lock();
        self.begin_over(&mut state, false);
        state.view.version
    }

    /// Whether the transaction has written nothing.
    pub fn is_empty(&self) -> bool {
        let state = self.lock();
        state.own.is_empty()
            && state.flat.is_empty()
            && state.keys.is_empty()
            && state.subtrees.is_empty()
            && state.subtrees.roots.is_empty()
            && state.took.is_empty()
    }

    /// What the transaction reads of the node `identity` outside the
    /// pages: its own newest entry, else the newest of the view.
    pub fn node(&self, identity: Identity) -> Option<Entry> {
        let mut state = self.lock();
        self.begin_over(&mut state, false);
        let own = state.own.get(identity);
        own.or_else(|| state.view.nodes.get(identity)).cloned()
    }

    /// What the transaction reads of the node `identity` outside the
    /// pages, where the node is not one that it found as its own write
    /// of the key it reads: its own entry, else that of the view. A
    /// transaction that a commit has met reads the view's alone. Its
    /// own entries are found by prefix and key then (`transactions.md`
    /// WT7b): an identity names the committed side only, which can have
    /// the node under another prefix than the transaction wrote it
    /// under, once a commit moved its Merk.
    ///
    /// The commits that were published since the operation before are
    /// compared with the transaction here, and the answer is by what
    /// that comparison met: an ask of the pages that failed in it is
    /// the error of this read.
    pub(super) fn committed_node(&self, identity: Identity) -> Result<Option<Entry>, WriterError> {
        let mut state = self.lock();
        self.begin(&mut state)?;
        let own = match state.met {
            0 => state.own.get(identity),
            _ => None,
        };
        Ok(own.or_else(|| state.view.nodes.get(identity)).cloned())
    }

    /// What the transaction reads of `key` in the Merk of `subtree`
    /// outside the pages, where its node there is not the pages': the
    /// node's identity, or `Some(None)` where the key has no node, and
    /// where nothing is entered under the prefix. What the pages hold
    /// of the subtree is not asked here: a read or a write of the
    /// transaction under the prefix asked it, or nothing was entered,
    /// taken out or left in the session.
    pub fn noted(
        &self,
        subtree: Subtree,
        key: &[u8],
    ) -> Result<Option<Option<Identity>>, WriterError> {
        let mut state = self.lock();
        self.begin(&mut state)?;
        let epoch = state.view.epoch;
        let asked = |at| Ok(self.session.answered(at, epoch)?.flatten());
        self.claim_read::<WriterError>(&mut state, Unit::data(subtree), asked)?;
        let Some(under) = state.under(self.session, subtree)? else {
            return Ok(Some(None));
        };
        // A transaction that a commit has met finds its own writes by
        // prefix and key.
        let wrote = match state.met {
            0 => None,
            _ => state.newest(Unit::data(subtree), key),
        };
        Ok(match wrote {
            Some(Held::Node { identity, .. }) => Some(Some(identity)),
            Some(Held::Removed) => Some(None),
            Some(Held::Flat | Held::Before) | None => Self::noted_in(&state, &under, key),
        })
    }

    /// The prefix under which the pages have the Merk that stands under
    /// `subtree` for the transaction, where they have it: another than
    /// `subtree` for a Merk that was moved. With `at`, the Merk that
    /// stands there over that view, which is the view of a cursor's
    /// open and the one that `pages` are of.
    pub(super) fn pages_prefix<P: Pages>(
        &self,
        pages: &P,
        at: Option<&Arc<View>>,
        subtree: Subtree,
    ) -> Result<Option<Subtree>, P::Error> {
        let mut state = self.lock();
        self.begin(&mut state)?;
        let session = self.session;
        let asker = match at {
            Some(_) => Asker::Cursor,
            None => Asker::Read,
        };
        let under = |state: &State| -> Result<Option<Subtree>, P::Error> {
            if state.quiet() {
                return Ok(Some(subtree));
            }
            session.of_pages(subtree, &OfPages(pages, asker))?;
            let under = state.under(session, subtree)?;
            Ok(under.and_then(|under| under.pages))
        };
        match at {
            Some(at) => state.at_view(at, under),
            None => under(&state),
        }
    }

    /// Brings into `brought` the node that hosts each Merk of `ahead`,
    /// as it is committed now and with nothing of it changed, where
    /// the transaction states nothing of it; and the node that hosts
    /// the Merk of that node, up to the base Merk or to a Merk that no
    /// element hosts ([`Self::commit`], the tie). `stated` says of a
    /// node that the group states a record of it which the commit
    /// made: none is brought of it.
    fn tie(
        &self,
        state: &State,
        brought: &mut Vec<group::Brought>,
        mut ahead: Vec<Arc<Standing>>,
        let_go_of: &dyn Fn(&Standing) -> bool,
        stated: &dyn Fn(Identity) -> bool,
    ) -> Result<(), WriterError> {
        let mut tied: BTreeSet<Generation> = BTreeSet::new();
        while let Some(merk) = ahead.pop() {
            if !tied.insert(merk.generation) || let_go_of(&merk) {
                continue;
            }
            let Some(host) = &merk.host else {
                continue;
            };
            let Some(now) = self.host_now(state, brought, host)? else {
                continue;
            };
            if let Some((identity, record)) = now.bring
                && !stated(identity)
            {
                let hosted = now.parent.host.is_some() && !let_go_of(&now.parent);
                let kind = match (hosted, self.session.base == Some(host.subtree)) {
                    (true, _) => group::Kind::Hosted,
                    (false, true) => group::Kind::Base,
                    (false, false) => group::Kind::Unhosted(host.subtree),
                };
                brought.push(group::Brought {
                    merk: now.merk,
                    kind,
                    under: host.subtree,
                    identity,
                    record: Arc::new(Record {
                        changed: Changed::WHOLE,
                        ..record
                    }),
                });
                Counts::add(&self.session.counts().ties);
            }
            ahead.push(now.parent);
        }
        Ok(())
    }

    /// The node `host` as it is committed now, with its record where a
    /// group that states the node with nothing of it changed has to
    /// bring it: the newest record of the node, read through the view.
    /// The node is found by its key: what the transaction wrote, else
    /// what the layer notes, else what the pages have under the key.
    /// Its record is then asked by its identity: the layer's wherever
    /// the layer holds one, and the page's where it holds none. A key
    /// is noted only where a reader of rows needs the note, so a node
    /// that the pages give by its key can have a newer record in the
    /// layer, and one that the layer has removed is no node.
    ///
    /// None is brought of a node that the transaction states itself,
    /// or that `brought` holds. `None` where no Merk stands under the
    /// prefix of the host, and where the node is removed.
    fn host_now(
        &self,
        state: &State,
        brought: &[group::Brought],
        host: &HostName,
    ) -> Result<Option<HostNow>, WriterError> {
        let Some(above) = state.under(self.session, host.subtree)? else {
            return Ok(None);
        };
        let parent = state.stood(self.session, host.subtree)?;
        let Some(parent) = parent.merk().cloned() else {
            return Ok(None);
        };
        let by_note = planted(Fault::HostByTheNoteOfItsKey);
        let noted = match state.newest(Unit::data(host.subtree), &host.key) {
            Some(Held::Node { identity, .. }) => Some(identity),
            Some(Held::Removed) => return Ok(None),
            Some(Held::Flat | Held::Before) | None => {
                match Self::noted_in(state, &above, &host.key) {
                    // The key has no node: a commit removed it.
                    Some(None) if !by_note => return Ok(None),
                    noted => noted.flatten(),
                }
            }
        };
        // An entry of the host that the group leaves out, of a node
        // that the transaction wrote as it was, states nothing of it.
        let moves = |generation: Generation| {
            let theirs = &state.view.subtrees.unreached;
            state.subtrees.roots.contains_key(&generation)
                || (state.unreached.contains(&generation)
                    && theirs.get(&generation.get().to_be_bytes()).is_none())
        };
        let stated = |identity: Identity| {
            let own = match state.own.get(identity) {
                Some(Entry::Record(record) | Entry::Hashes(record)) => {
                    !group::left_out(record, &moves)
                }
                Some(Entry::Removed(_)) => true,
                None => false,
            };
            own || brought.iter().any(|known| known.identity == identity)
        };
        let mut now = HostNow {
            parent,
            merk: above.committed.unwrap_or(above.own),
            node: noted,
            bring: None,
        };
        match noted {
            Some(identity) if stated(identity) => return Ok(Some(now)),
            Some(identity) => match state.view.nodes.get(identity) {
                Some(Entry::Record(record) | Entry::Hashes(record)) => {
                    now.bring = Some((identity, Record::clone(record)));
                    return Ok(Some(now));
                }
                Some(Entry::Removed(_)) => return Ok(None),
                None => {}
            },
            None => {}
        }
        // The pages alone hold the host.
        if let (Some(pages), Some(under)) = (state.view.under.pages(), above.pages) {
            Counts::add(&self.session.counts().ties_read);
            let found = Base::find(&**pages, under, &host.key);
            if let Some((identity, record)) = found.map_err(WriterError::Base)? {
                // The layer is asked by the identity.
                let newest = match state.view.nodes.get(identity) {
                    _ if by_note => record,
                    Some(Entry::Removed(_)) => return Ok(None),
                    Some(Entry::Record(newest) | Entry::Hashes(newest)) => Record::clone(newest),
                    None => record,
                };
                now.node = now.node.or(Some(identity));
                if !stated(identity) {
                    now.bring = Some((identity, newest));
                }
            }
        }
        Ok(Some(now))
    }

    /// What `state` reads of `key` outside the pages, under the prefix
    /// that it reads and writes as `under` says: its own note first,
    /// then that of the Merk that is committed there. A transaction
    /// that a commit has met is asked for its own write of the key by
    /// prefix and key before this, and its own notes are not asked: a
    /// generation names the committed side only then.
    fn noted_in(state: &State, under: &Under, key: &[u8]) -> Option<Option<Identity>> {
        let own = match state.met {
            0 => state.own.noted(under.own, key),
            _ => None,
        };
        own.or_else(|| {
            let committed = under.committed?;
            state.view.nodes.noted(committed, key)
        })
    }

    /// What the transaction reads of `key` outside the pages, in the
    /// Merk that stands under `subtree` for it ([`Self::noted`]). A
    /// read asks for the generations of that Merk here, and nowhere
    /// before: a node that a handle or a place names is read by its
    /// identity.
    pub(super) fn noted_under(
        &self,
        subtree: Subtree,
        key: &[u8],
    ) -> Result<Option<Option<Identity>>, WriterError> {
        let mut state = self.lock();
        self.begin(&mut state)?;
        Ok(match state.under(self.session, subtree)? {
            Some(under) => Self::noted_in(&state, &under, key),
            None => Some(None),
        })
    }

    /// Keeps `record` as what the pages have of the node `identity`, which
    /// a read of this transaction found there.
    pub fn saw(&self, identity: Identity, record: Arc<Record>) {
        self.lock().seen.insert(identity, record);
    }

    /// What a read of this transaction found in the pages of the node
    /// `identity`, if one did.
    pub fn seen(&self, identity: Identity) -> Option<Arc<Record>> {
        self.lock().seen.get(&identity).cloned()
    }

    /// What a read of the node under `key` in the Merk of `subtree`
    /// begins with: the version the read is made at (`transactions.md`
    /// RD4), and how the transaction reads under the prefix.
    ///
    /// With it comes what a transaction that a commit has met holds of
    /// the key as its own newest write: the identity of its node, or
    /// `Some(None)` where it removed the key. Such a transaction reads
    /// by record key, its own write first (RD3, RD5, WT7b). `None` where
    /// it did not write the key, and for a transaction that no commit
    /// has met: the node it holds under a key is then the committed
    /// node of that key, or one it made, and it reads by identity.
    ///
    /// What the pages hold of the subtree, and of the subtree `host`
    /// that the element which hosts it is in, is asked here where it is
    /// needed: once in a session for each, and not at all while nothing
    /// was entered, taken out or left.
    pub(super) fn reading<P: Pages>(
        &self,
        pages: &P,
        subtree: Subtree,
        key: &[u8],
    ) -> Result<Reading, P::Error> {
        let mut state = self.lock();
        self.begin(&mut state)?;
        let session = self.session;
        let unit = Unit::data(subtree);
        self.claim_read(&mut state, unit, |at| {
            session.of_pages(at, &OfPages(pages, Asker::Read))
        })?;
        let version = state.view.version;
        // While nothing was entered, taken out or left, the Merk under
        // the prefix is the one the pages have there. Otherwise the
        // prefix is resolved, once while the transaction's subtrees and
        // its view stay: the pages are asked what they hold of the
        // subtree where it is resolved first.
        let quiet = state.quiet();
        let (entered, prefix, first) = match quiet {
            // A session that finds a subtree of its pages through its
            // host asks for the prefix here too, once in the session:
            // the pages are read under it as that ask found the
            // subtree, and not at all where they hold none there.
            true if session.finds_through_hosts() => {
                let held = session.of_pages(subtree, &OfPages(pages, Asker::Read))?;
                (true, held.map(|_| subtree), true)
            }
            true => (true, Some(subtree), true),
            false => {
                let under = match state.resolved(subtree) {
                    Some(under) => under,
                    None => {
                        session.of_pages(subtree, &OfPages(pages, Asker::Read))?;
                        state.under(session, subtree)?
                    }
                };
                match under {
                    Some(under) => (true, under.pages, under.first),
                    None => (false, None, false),
                }
            }
        };
        // A place names a node of the Merk that stood where the place
        // was given. That is the Merk that stands now where no name was
        // left, and where the Merk is the first its prefix has had:
        // whatever was dropped, cleared or moved under other prefixes.
        let unleft = state.subtrees.gone.is_empty() && state.view.subtrees.gone.is_empty();
        let places = unleft || first;
        let wrote = match state.met == 0 || planted(Fault::MetReadsByIdentity) {
            true => None,
            false => match state.newest(Unit::data(subtree), key) {
                Some(Held::Node { identity, .. }) => {
                    let own = state.own.get(identity);
                    let held = own.or_else(|| state.view.nodes.get(identity)).cloned();
                    Some(Some((identity, held)))
                }
                Some(Held::Removed) => Some(None),
                Some(Held::Flat | Held::Before) | None => None,
            },
        };
        let moved = state.met > 0 && state.decided_by_a_move(self.session, subtree);
        // The same for what that asked of the pages.
        self.session.asks_read()?;
        Ok(Reading {
            version,
            wrote,
            entered,
            pages: prefix,
            places,
            asks_host: !quiet,
            moved,
        })
    }

    /// The root of the Merk of `subtree`, which the element of the node
    /// under `host_key` in the Merk of `host` hosts, where the record
    /// of that node names the Merk. The record names it by its
    /// generation and says nothing of a root: the root is what the
    /// statement of that generation says (`State::root_said`). `None`
    /// where the transaction reads no record of that node outside the
    /// pages, or the record names nothing of the Merk that stands under
    /// the prefix: its root is then the one the pages have, or is found
    /// by its key. What a record names of a Merk that was entered under
    /// the prefix before the one that stands is not taken: a host that
    /// was not written since still names that one.
    ///
    /// The node of the host is found by its key: the transaction's own
    /// newest write of it, else the node that the layer notes under the
    /// key.
    pub fn hosted_root(
        &self,
        host: Subtree,
        host_key: &[u8],
        subtree: Subtree,
    ) -> Result<Option<HostedRoot>, WriterError> {
        let mut state = self.lock();
        self.begin(&mut state)?;
        Self::hosted_root_in(&state, self.session, host, host_key, subtree)
    }

    /// Whether the Merk under `subtree` may hold a record which its
    /// tree does not reach, by the mark of its generation, where the
    /// record of the node `host_key` of `host` names that Merk: `None`
    /// where it does not ([`Self::hosted_root`]).
    #[cfg(test)]
    pub(super) fn hosted_mark(
        &self,
        host: Subtree,
        host_key: &[u8],
        subtree: Subtree,
    ) -> Result<Option<bool>, WriterError> {
        let mut state = self.lock();
        self.begin(&mut state)?;
        let named = Self::hosted_in(&state, self.session, host, host_key, subtree)?;
        Ok(named.map(|merk| state.holds_unreached(merk.generation)))
    }

    /// The node that hosts the Merk which the transaction has entered
    /// under `subtree` itself: `None` where it holds none there, and
    /// `Some(None)` for one that no element hosts.
    #[cfg(test)]
    pub(super) fn own_host(&self, subtree: Subtree) -> Option<Option<HostName>> {
        let state = self.lock();
        let held = state.subtrees.stands.get(&subtree)?;
        held.merk.as_ref().map(|merk| merk.host.clone())
    }

    /// The name of the Merk that the transaction has entered under
    /// `subtree` itself, where it has one.
    #[cfg(test)]
    pub(super) fn own_name(&self, subtree: Subtree) -> Option<Name> {
        let state = self.lock();
        let held = state.subtrees.stands.get(&subtree)?;
        held.merk.as_ref().map(|merk| merk.name)
    }

    /// What the transaction says of the root of the Merk under
    /// `subtree`: its own statement, else that of its view, each with
    /// `None` for a Merk that was left with no node. `None` where no
    /// write stated a root for the Merk.
    #[cfg(test)]
    pub(super) fn root_stated(&self, subtree: Subtree) -> Option<Option<Vec<u8>>> {
        let mut state = self.lock();
        self.begin(&mut state).ok()?;
        let under = state.under(self.session, subtree).ok().flatten()?;
        let bytes = |root: &Option<Key>| root.as_ref().map(|key| key.to_vec());
        if let Some(own) = state.subtrees.roots.get(&under.own) {
            return Some(bytes(own));
        }
        let committed = under.committed?.get().to_be_bytes();
        state.view.subtrees.roots.get(&committed).map(bytes)
    }

    /// What the transaction says of the root of the Merk that stands
    /// under `subtree` for it, which the node `host` hosts where one
    /// does: `None` where nothing stands under the prefix. The pages
    /// are asked for one thing: whether the record that they hold of
    /// the host names the Merk, where no entry of the layer states what
    /// the node hosts. No API: a test asks the layer through it.
    #[doc(hidden)]
    pub fn said_of_root(
        &self,
        subtree: Subtree,
        host: Option<(Subtree, &[u8])>,
    ) -> Result<Option<RootSaid>, WriterError> {
        let mut state = self.lock();
        self.begin(&mut state)?;
        let Some(under) = state.under(self.session, subtree)? else {
            return Ok(None);
        };
        let bytes = |root: &Option<Key>| root.as_ref().map(|key| key.to_vec());
        let own = state.subtrees.roots.get(&under.own).map(bytes);
        let stated = own.or_else(|| {
            let committed = under.committed?.get().to_be_bytes();
            state.view.subtrees.roots.get(&committed).map(bytes)
        });
        let node = match &stated {
            Some(Some(key)) => match state.newest(Unit::data(subtree), key) {
                Some(Held::Node { .. }) => Some(true),
                Some(Held::Removed) => Some(false),
                Some(Held::Flat | Held::Before) | None => {
                    Self::noted_in(&state, &under, key).map(|noted| noted.is_some())
                }
            },
            Some(None) | None => None,
        };
        let named = match host {
            Some((above, key)) => {
                Self::hosted_in(&state, self.session, above, key, subtree)?.is_some()
                    || Self::named_in_pages(&state, self.session, above, key, subtree)?
            }
            None => false,
        };
        Ok(Some(RootSaid {
            generation: under.own.get(),
            stated,
            node,
            marked: state.may_hold_unreached(&under),
            named,
        }))
    }

    /// Whether the record that the pages under the view hold of the
    /// node `host_key` of `host` names the Merk that stands under
    /// `subtree`, where no entry of the layer states what that node
    /// hosts ([`Self::said_of_root`]).
    fn named_in_pages(
        state: &State,
        session: &Session,
        host: Subtree,
        host_key: &[u8],
        subtree: Subtree,
    ) -> Result<bool, WriterError> {
        let Some(pages) = state.view.under.pages() else {
            return Ok(false);
        };
        let Some((generation, ..)) = state.hosted(session, subtree)? else {
            return Ok(false);
        };
        if matches!(
            state.newest(Unit::data(host), host_key),
            Some(Held::Removed)
        ) {
            return Ok(false);
        }
        let above = state.under(session, host)?;
        let Some(prefix) = above.and_then(|above| above.pages) else {
            return Ok(false);
        };
        let found = Base::find(&**pages, prefix, host_key).map_err(WriterError::Base)?;
        let Some((identity, record)) = found else {
            return Ok(false);
        };
        // An entry that states what the node hosts, or that takes the
        // node out, stands before its page.
        let entry = state.own.get(identity);
        match entry.or_else(|| state.view.nodes.get(identity)) {
            Some(Entry::Removed(_)) => return Ok(false),
            Some(Entry::Record(held) | Entry::Hashes(held))
                if matches!(held.hosts, Hosts::These(_)) =>
            {
                return Ok(false);
            }
            Some(Entry::Record(_) | Entry::Hashes(_)) | None => {}
        }
        let Some(at) = record.cell else {
            return Ok(false);
        };
        let hosted = Below::hosted(&**pages, identity, at).map_err(WriterError::Base)?;
        Ok(hosted.iter().any(|known| known.generation == generation))
    }

    /// [`Self::hosted_root`], of a transaction that is held.
    fn hosted_root_in(
        state: &State,
        session: &Session,
        host: Subtree,
        host_key: &[u8],
        subtree: Subtree,
    ) -> Result<Option<HostedRoot>, WriterError> {
        match Self::hosted_in(state, session, host, host_key, subtree)? {
            Some(named) => state.root_said(session, subtree, &named).map(Some),
            None => Ok(None),
        }
    }

    /// What the record of the node `host_key` of `host` states of the
    /// Merk that stands under `subtree` ([`Self::hosted_root`]).
    fn hosted_in(
        state: &State,
        session: &Session,
        host: Subtree,
        host_key: &[u8],
        subtree: Subtree,
    ) -> Result<Option<HostedMerk>, WriterError> {
        let Some((generation, ..)) = state.hosted(session, subtree)? else {
            return Ok(None);
        };
        let identity = match state.newest(Unit::data(host), host_key) {
            Some(Held::Node { identity, .. }) => identity,
            Some(Held::Removed) => return Ok(None),
            Some(Held::Flat | Held::Before) | None => {
                let Some(under) = state.under(session, host)? else {
                    return Ok(None);
                };
                match Self::noted_in(state, &under, host_key) {
                    Some(Some(identity)) => identity,
                    Some(None) | None => return Ok(None),
                }
            }
        };
        let entry = state.own.get(identity);
        let entry = entry.or_else(|| state.view.nodes.get(identity));
        let Some(Entry::Record(record) | Entry::Hashes(record)) = entry else {
            return Ok(None);
        };
        let Hosts::These(hosted) = &record.hosts else {
            return Ok(None);
        };
        let named = hosted.iter().find(|merk| names(merk, subtree, generation));
        Ok(named.cloned())
    }

    /// Where the node under `key` of `subtree` was last found by its key
    /// in this view, if it was.
    pub fn placed(&self, subtree: Subtree, key: &[u8]) -> Option<Handle> {
        let mut state = self.lock();
        self.begin_over(&mut state, false);
        state.places.get(&(subtree, Key::new(key))).copied()
    }

    /// Keeps where the node under `key` of `subtree` was found.
    pub fn place(&self, subtree: Subtree, key: &[u8], at: Handle) {
        self.lock().places.insert((subtree, Key::new(key)), at);
    }

    /// What the transaction reads of the flat record under `key` in
    /// `unit` outside the pages: its own write of the key, else what
    /// the commits wrote into the Merk that stands under the prefix.
    pub fn flat<P: Pages>(&self, pages: &P, unit: Unit, key: &[u8]) -> Result<Flat, P::Error> {
        let mut state = self.lock();
        self.begin(&mut state)?;
        let session = self.session;
        self.claim_read(&mut state, unit, |at| {
            session.of_pages(at, &OfPages(pages, Asker::Read))
        })?;
        if let Some(own) = state.flat.get(&(unit, Box::<[u8]>::from(key))) {
            return Ok(Flat::Held(own.clone()));
        }
        if !state.quiet() {
            (self.session).of_pages(unit.subtree, &OfPages(pages, Asker::Read))?;
        }
        Ok(Self::committed_flat(&state, self.session, unit, key)?)
    }

    /// What `state` reads of the flat record under `key` in `unit`
    /// where it did not write the key itself: what the commits wrote
    /// into the Merk that stands under the prefix, the committed one
    /// where one stands and else its own, and nothing where none does.
    fn committed_flat(
        state: &State,
        session: &Session,
        unit: Unit,
        key: &[u8],
    ) -> Result<Flat, WriterError> {
        let (merk, prefix) = match state.quiet() {
            true if state.view.flat.is_empty() => return Ok(Flat::Pages(unit.subtree)),
            true => (
                session.generation_at(&state.view, unit.subtree)?,
                Some(unit.subtree),
            ),
            false => {
                let stood = state.stood(session, unit.subtree)?;
                match stood.committed.as_ref().or(stood.own.as_ref()) {
                    Some(merk) => flat_of(merk, unit.column),
                    None => return Ok(Flat::Held(None)),
                }
            }
        };
        if let Some(committed) = state.view.flat(unit.column, merk, key) {
            return Ok(Flat::Held(committed.cloned()));
        }
        Ok(prefix.map_or(Flat::Held(None), Flat::Pages))
    }

    /// Applies `batch` as one operation: all of it or nothing. `staged`
    /// is what the handles that staged it held, and `base` the pages
    /// under the layer.
    ///
    /// Where the stamp of `staged` is the transaction's now, each written
    /// node is the one its handle named, and the transaction reads no
    /// page for it that one of its reads found already. Otherwise the
    /// batch is applied by key in everything.
    ///
    /// The parts of a batch are applied in this order, wherever they
    /// stand in it: what it says a subtree is not under, the drops and
    /// the clears, the moves, the subtrees it states anew, the enters of
    /// both kinds in the order they are given, the change sets, and the
    /// records in the order they are given.
    pub fn apply(
        &self,
        batch: &Batch<'_>,
        staged: &Staged<'_>,
        base: &dyn Base,
    ) -> Result<Applied, WriterError> {
        let mut state = self.lock();
        self.begin(&mut state)?;
        if state.reads_one_version {
            return Err(WriterError::ReadOnly);
        }
        if state.poisoned {
            return Err(WriterError::Poisoned);
        }
        let alone = self.claim_batch(&mut state, batch, base)?;
        let applied = self.apply_claimed(&mut state, batch, staged, base);
        if let Some(id) = alone {
            state.scopes.close(id);
        }
        // A batch that is refused beside an ask of the pages which
        // failed is refused for that ask, whatever else its readers
        // made of the answer that they did not have. Nothing of it was
        // taken ([`Self::apply_rest`]).
        match (applied, self.session.asks_read()) {
            (Err(_), Err(unread)) => Err(unread),
            (applied, _) => applied,
        }
    }

    /// Applies `batch`, whose claims are taken ([`Self::apply`]).
    fn apply_claimed(
        &self,
        state: &mut State,
        batch: &Batch<'_>,
        staged: &Staged<'_>,
        base: &dyn Base,
    ) -> Result<Applied, WriterError> {
        if batch.subtrees.is_empty() {
            return self.apply_rest(state, batch, staged, base, (&[], &[], None, &[]));
        }
        // A batch that states something of a subtree is held to the
        // engine's own check of a batch before anything of it is
        // taken, so what it may state of a subtree, and beside what, is
        // the engine's rule and refusal. A flat record among the nodes
        // of a Merk is not refused there: this writer does not hold
        // the data column of a subtree to one or the other. A batch
        // that states nothing of a subtree is taken as its caller made
        // it.
        crate::txn::check_form(batch, true).map_err(WriterError::Batch)?;
        // The subtrees of a batch come before its change sets and its
        // records, which are read as the subtrees stand afterwards. Each
        // change of them says what it was, so a batch that is refused
        // after them leaves nothing (`transactions.md` WT10).
        // What stands under the prefix of each change set before the
        // subtrees of the batch are applied, where the batch can take
        // one out and the transaction is as its handles read it: a
        // handle read the Merk that stood under its prefix then.
        let takes = batch.has_leaves() || batch.moves().next().is_some();
        let mut stood = Vec::new();
        if takes && Self::stamp_stands(state, staged) {
            stood.reserve(batch.merks.len());
            for merk in batch.merks {
                stood.push(self.stands_under(state, base, merk.subtree)?);
            }
        }
        let mark = state.undo.len();
        state.applying = true;
        let taken = state.took.len();
        let entered = self.apply_subtrees(state, batch, staged, base);
        state.applying = false;
        let applied = entered.and_then(|(entered, brought, left)| {
            // What a drop, a clear or a move of the batch took out: a
            // drop of a subtree if it is entered that found nothing
            // took nothing.
            let took = (state.took.len() != taken).then_some(stood.as_slice());
            let named = (entered.as_slice(), brought.as_slice(), took, &left[..]);
            self.apply_rest(state, batch, staged, base, named)
        });
        if applied.is_err() {
            state.unwind(mark, false);
        }
        if !state.marked() {
            state.undo.clear();
        }
        // A place names a node of the Merk that stood where it was
        // given.
        state.places.clear();
        applied
    }

    /// Applies what `batch` does to subtrees as a whole: what it says
    /// a subtree is not under, then the drops and the clears, then the
    /// moves, then the enters in the order they are given. Gives back
    /// the subtrees that it entered a Merk under, those that a move
    /// of it brought a Merk to, and the nodes that hosted the moved
    /// Merks before.
    #[allow(clippy::type_complexity)]
    fn apply_subtrees(
        &self,
        state: &mut State,
        batch: &Batch<'_>,
        staged: &Staged<'_>,
        base: &dyn Base,
    ) -> Result<(Vec<Subtree>, Vec<Subtree>, Vec<HostName>), WriterError> {
        let version = state.view.version;
        // A transaction that a commit has met does not answer for a
        // move (`transactions.md` MV7): it takes none, and while it
        // holds one it takes no drop and no clear.
        let moves: Vec<Moving<'_>> = batch.subtrees.iter().filter_map(moving).collect();
        if state.met > 0 {
            let leaving = batch.subtrees.iter().find(|write| write.leaves());
            let refused = match (moves.first(), leaving) {
                (Some(moving), _) => Some(moving.from),
                (None, Some(leaving)) if state.holds_a_move() => Some(leaving.subtree()),
                (None, _) => None,
            };
            let stated = batch.subtrees.iter().map(SubtreeWrite::subtree);
            let refused = refused.or_else(|| {
                let mut stated = stated.filter(|_| state.holds_a_move());
                stated.find(|subtree| state.decided_by_a_move(self.session, *subtree))
            });
            if let Some(subtree) = refused {
                return Err(WriterError::Batch(BatchError::MovedByKey { subtree }));
            }
        }
        // An enter names the element that hosts its subtree: what the
        // pages hold under the prefix is asked through that element.
        for write in batch.subtrees {
            // A statement that names the node and no position: the
            // cell of that node says whether anything hangs under it.
            let (subtree, under, key, position) = match *write {
                SubtreeWrite::Enter {
                    subtree,
                    host: Some(host),
                    ..
                }
                | SubtreeWrite::EnterIfAbsent {
                    subtree,
                    host: Some(host),
                    ..
                } => (subtree, host.subtree, host.key, Some(host.position)),
                SubtreeWrite::NotUnder { subtree, host }
                | SubtreeWrite::DropIfEntered { subtree, host }
                | SubtreeWrite::DropUnder { subtree, host, .. } => {
                    (subtree, host.subtree, host.key, None)
                }
                _ => continue,
            };
            self.session.tell(subtree, || {
                let at = state.places.get(&(under, Key::new(key)));
                Some(ToldHost {
                    host: HostName {
                        subtree: under,
                        key: key.into(),
                        position: position.unwrap_or(0),
                    },
                    at: at.copied().filter(|at| !at.has_no_cell()),
                    placed: position.is_some(),
                    own: None,
                })
            });
            if self.session.has_a_late_host(subtree) {
                state.forget_what_the_pages_hold(subtree);
            }
        }
        let moving = self.plan_moves(state, batch, &moves, base)?;
        let asked =
            |subtree: Subtree| (self.session).of_pages(subtree, &OfBase(base, Asker::Statement));
        // Whether the subtree that stands as `stood` is entered under
        // the node `key` of `host`, at any position.
        let hangs = |stood: &Stood, host: Subtree, key: &[u8]| {
            let under = stood.merk().and_then(|merk| merk.host.as_ref());
            under.is_some_and(|under| under.subtree == host && *under.key == *key)
        };
        // What the batch says a subtree is not under is held first,
        // whatever the batch writes (`transactions.md` CV9a).
        for write in batch.subtrees {
            let SubtreeWrite::NotUnder { subtree, host } = *write else {
                continue;
            };
            asked(subtree)?;
            let stood = state.stood(self.session, subtree)?;
            if hangs(&stood, host.subtree, host.key) {
                return Err(WriterError::Batch(BatchError::EnteredSince { subtree }));
            }
            state.look(self.session, subtree, host.subtree, host.key);
        }
        // A move is dated at the read of the node that hosts its
        // subtree before the batch.
        let mut left = Vec::new();
        for moving in &moves {
            asked(moving.from)?;
            let stood = state.stood(self.session, moving.from)?;
            let Some(host) = stood.merk().and_then(|merk| merk.host.clone()) else {
                continue;
            };
            asked(host.subtree)?;
            self.date_move(state, base, staged, moving.read, &host)?;
            left.push(host);
        }
        for write in batch.subtrees {
            match *write {
                SubtreeWrite::Drop { subtree } | SubtreeWrite::Clear { subtree } => {
                    asked(subtree)?;
                    let stood = state.stood(self.session, subtree)?;
                    if stood.is_nothing() {
                        return Err(WriterError::Batch(BatchError::NotEntered { subtree }));
                    }
                    let clear = matches!(write, SubtreeWrite::Clear { .. });
                    let root = self.committed_root(state, base, &stood)?;
                    state.take_out(self.session, subtree, &stood, version, clear, root)?;
                }
                // The drop of a subtree under the node its writer found
                // it under.
                SubtreeWrite::DropUnder {
                    subtree,
                    host,
                    read,
                } => {
                    asked(subtree)?;
                    let stood = state.stood(self.session, subtree)?;
                    if stood.is_nothing() {
                        return Err(WriterError::Batch(BatchError::NotEntered { subtree }));
                    }
                    if !hangs(&stood, host.subtree, host.key) {
                        return Err(WriterError::Batch(BatchError::HungOtherwise { subtree }));
                    }
                    // A drop that names the read of its node is dated
                    // at it: a commit that wrote the node since took
                    // what the drop was made for. The read is the one
                    // the handles of the batch were opened at; one that
                    // cannot be dated is taken as written since.
                    if read.is_some() {
                        let dated = staged.stamp.filter(|(count, _)| *count >= state.since);
                        let unit = Unit::data(host.subtree);
                        let untouched = dated.is_some_and(|(_, read)| {
                            let since = self.session.written_since(unit, host.key, read, version);
                            since == Some(false)
                        });
                        // No date is needed where the transaction gave
                        // the node its value itself: a commit that wrote
                        // its key since meets that write.
                        let own = matches!(
                            state.newest(unit, host.key),
                            Some(Held::Node { stated: true, .. } | Held::Removed | Held::Flat)
                        );
                        if !untouched && !own {
                            return Err(WriterError::Batch(BatchError::ValueTaken { subtree }));
                        }
                    }
                    let root = self.committed_root(state, base, &stood)?;
                    state.take_out(self.session, subtree, &stood, version, false, root)?;
                }
                // The drop of a subtree where it is entered under the
                // node its writer names, and nothing where it is not:
                // also where a drop or a clear of this batch took it
                // already, with a Merk it was below.
                SubtreeWrite::DropIfEntered { subtree, host } => {
                    asked(subtree)?;
                    let stood = state.stood(self.session, subtree)?;
                    match hangs(&stood, host.subtree, host.key) {
                        true => {
                            let root = self.committed_root(state, base, &stood)?;
                            state.take_out(self.session, subtree, &stood, version, false, root)?;
                        }
                        false => state.look(self.session, subtree, host.subtree, host.key),
                    }
                }
                _ => {}
            }
        }
        // The moves are made together, from the state that the drops
        // and the clears leave: every Merk is taken from its prefix
        // before one is entered under its new prefix (MV4).
        let brought = self.make_moves(state, &moves, moving, base, version)?;
        // The subtrees that are stated anew: each stays entered and
        // keeps its Merk, its host and what is below it.
        for write in batch.subtrees {
            let SubtreeWrite::Convert {
                subtree,
                tree_type,
                position,
            } = *write
            else {
                continue;
            };
            asked(subtree)?;
            let stood = state.stood(self.session, subtree)?;
            let Some(merk) = stood.merk() else {
                return Err(WriterError::Batch(BatchError::NotEntered { subtree }));
            };
            if state.view.under.pages().is_some() {
                // The tree type and the place of a Merk are in the
                // record of its host, where the hand-over writes them
                // anew. A Merk that no element hosts has its tree type
                // in its entry among the namespaces, which no commit
                // states for a statement anew.
                if merk.host.is_none() {
                    return Err(WriterError::TreeType(format!(
                        "the subtree under {subtree:?} is stated anew, and no element hosts it"
                    )));
                }
                self.session.takes(subtree, tree_type, true)?;
            }
            state.state_anew(subtree, Some((Small::new(tree_type), position)));
        }
        let mut entered = Vec::new();
        for write in batch.subtrees {
            let (subtree, tree_type, host, if_absent) = match *write {
                SubtreeWrite::Enter {
                    subtree,
                    tree_type,
                    host,
                } => (subtree, tree_type, host, false),
                SubtreeWrite::EnterIfAbsent {
                    subtree,
                    tree_type,
                    host,
                } => (subtree, tree_type, host, true),
                _ => continue,
            };
            if state.view.under.pages().is_some() {
                self.session.takes(subtree, tree_type, host.is_some())?;
            }
            asked(subtree)?;
            let stood = state.stood(self.session, subtree)?;
            let stated = host.map(|host| HostName {
                subtree: host.subtree,
                key: host.key.into(),
                position: host.position,
            });
            if let Some(merk) = stood.merk() {
                match if_absent {
                    true => same(subtree, merk, tree_type, stated)?,
                    false => return Err(WriterError::Batch(BatchError::Entered { subtree })),
                }
                // The enter stands among what the transaction states,
                // where the subtree it found is a committed one.
                if stood.own.is_none() {
                    state.find(self.session, subtree, merk);
                }
                continue;
            }
            // The Merk that the host is in is entered, and the new Merk
            // is below it and below what that one is below.
            let above = match host {
                Some(host) => {
                    asked(host.subtree)?;
                    let stood = state.stood(self.session, host.subtree)?;
                    let Some(merk) = stood.merk() else {
                        let subtree = host.subtree;
                        return Err(WriterError::Batch(BatchError::NotEntered { subtree }));
                    };
                    merk.below()
                }
                None => Box::default(),
            };
            let host_in_pages = match host {
                Some(host) if if_absent => self.host_in_pages(state, batch, base, &host)?,
                Some(_) | None => None,
            };
            // The enter itself states the generation and the tree type
            // of the Merk, whether or not a put of the batch names what
            // the host hosts: here, among what stands under the
            // prefixes. The record of the host states the same where
            // it states what it hosts.
            let generation = self.session.new_generation()?;
            let merk = Standing {
                name: Name::Made(generation.get()),
                above,
                generation,
                pages: None,
                flat: generation,
                flat_pages: None,
                tree_type: Small::new(tree_type),
                host: stated,
                root: None,
                if_absent,
                cleared: false,
                host_in_pages,
                first: state.never_entered(self.session, subtree)?,
                marked_in_pages: false,
            };
            // An enter of a prefix that has a committed subtree, which
            // the transaction took out with a Merk above it, is no
            // enter that a commit beside it could have met.
            let first = match (state.committed_stands(self.session, subtree), if_absent) {
                (true, _) => None,
                (false, false) => Some(First::New),
                (false, true) => Some(First::IfAbsent {
                    tree_type: merk.tree_type.clone(),
                    host: merk.host.clone(),
                }),
            };
            state.stand(subtree, Some(Arc::new(merk)), false, first);
            Counts::add(&self.session.counts().entered);
            entered.push(subtree);
        }
        Ok((entered, brought, left))
    }

    /// Dates a move at the read of the node `host` that hosts its
    /// subtree before the batch, as a kept value is dated at its read
    /// (`transactions.md` MV2, CF2a). `read` says whether the move
    /// names one: it is the read that the handles of the batch were
    /// opened at.
    ///
    /// The batch is refused where a commit outside the transaction
    /// wrote that node's key since the read, or may have
    /// (`ValueTaken`), and where the node is one that the transaction
    /// did not write and the move names no read (`NoRead`). A node
    /// that the transaction wrote itself with its value stated needs
    /// no date: a commit that wrote its key since meets that write.
    fn date_move(
        &self,
        state: &State,
        base: &dyn Base,
        staged: &Staged<'_>,
        read: bool,
        host: &HostName,
    ) -> Result<(), WriterError> {
        let subtree = host.subtree;
        let unit = Unit::data(subtree);
        let version = state.view.version;
        // A read that was made of the transaction as it is now has
        // nothing written since.
        if read && staged.stamp == Some((state.count, version)) {
            return Ok(());
        }
        let untouched = read.then(|| {
            let dated = staged.stamp.filter(|(count, _)| *count >= state.since);
            dated.is_some_and(|(_, at)| {
                self.session.written_since(unit, &host.key, at, version) == Some(false)
            })
        });
        let refused = match (state.newest(unit, &host.key), untouched) {
            (_, Some(true)) => None,
            (None, None) => {
                let there = match state.under(self.session, subtree)? {
                    Some(under) => {
                        (self.by_key(state, base, &under, subtree, &host.key)?).is_some()
                    }
                    None => false,
                };
                there.then_some(BatchError::NoRead { subtree })
            }
            (None | Some(Held::Node { stated: false, .. }), Some(false)) => {
                Some(BatchError::ValueTaken { subtree })
            }
            _ => None,
        };
        refused.map_or(Ok(()), |refused| Err(WriterError::Batch(refused)))
    }

    /// Holds the moves of `batch` against what the batch states
    /// besides, before anything of the batch is applied
    /// (`transactions.md` MV3). Gives back the prefixes that the moves
    /// name: those a subtree is taken from, and those one is brought to.
    fn plan_moves(
        &self,
        state: &State,
        batch: &Batch<'_>,
        moves: &[Moving<'_>],
        base: &dyn Base,
    ) -> Result<(Vec<Subtree>, Vec<Subtree>), WriterError> {
        let (mut from, mut to): (Vec<Subtree>, Vec<Subtree>) = (Vec::new(), Vec::new());
        if moves.is_empty() {
            return Ok((from, to));
        }
        let refuse = |refused: BatchError| Err(WriterError::Batch(refused));
        for moving in moves {
            let pairs = [(moving.from, moving.to)].into_iter();
            for (taken, brought) in pairs.chain(moving.below.iter().copied()) {
                if from.contains(&taken) {
                    return refuse(BatchError::SubtreeTwice { subtree: taken });
                }
                if to.contains(&brought) {
                    return refuse(BatchError::SubtreeTwice { subtree: brought });
                }
                from.push(taken);
                to.push(brought);
            }
        }
        let named = |subtree: &Subtree| from.contains(subtree) || to.contains(subtree);
        // What else the batch states of a prefix that a move names. The
        // one statement it may hold there is the drop of a subtree under
        // a prefix that a subtree goes to and none is taken from.
        for write in batch.subtrees {
            let subtree = write.subtree();
            if matches!(write, SubtreeWrite::Convert { .. }) && named(&subtree) {
                return refuse(BatchError::ConvertMoved { subtree });
            }
            let refused = match write {
                SubtreeWrite::Move { .. } => false,
                SubtreeWrite::Drop { .. }
                | SubtreeWrite::DropUnder { .. }
                | SubtreeWrite::DropIfEntered { .. } => from.contains(&subtree),
                _ => named(&subtree),
            };
            if refused {
                return refuse(BatchError::Moved { subtree });
            }
        }
        if let Some(merk) = batch.merks.iter().find(|merk| named(&merk.subtree)) {
            let subtree = merk.subtree;
            return refuse(BatchError::Moved { subtree });
        }
        let under = |record: &&RecordWrite<'_>| named(&record.unit().subtree);
        if let Some(record) = batch.records.iter().find(under) {
            let subtree = record.unit().subtree;
            return refuse(BatchError::Moved { subtree });
        }
        let asked = |subtree: Subtree| (self.session).of_pages(subtree, &OfBase(base, Asker::Move));
        for moving in moves {
            // The host that the move states is in no Merk that a move
            // of the batch names.
            if named(&moving.host.subtree) {
                let subtree = moving.host.subtree;
                return refuse(BatchError::Moved { subtree });
            }
            // The batch puts the node that the move states as the
            // host, and that node names the moved subtree at no other
            // position than the stated one.
            let of_host = (batch.merks.iter()).filter(|merk| merk.subtree == moving.host.subtree);
            let put = of_host
                .flat_map(|merk| merk.nodes)
                .find(|node| node.key == moving.host.key);
            let at = usize::from(moving.host.position);
            let misplaced = |hosted: &[Subtree]| {
                let mut places = hosted.iter().enumerate();
                places.any(|(place, hosted)| *hosted == moving.to && place != at)
            };
            let hosts = match put.map(|put| put.hosted) {
                None => false,
                Some(Hosted::Keep) => true,
                Some(Hosted::Set(hosted)) => !misplaced(hosted),
            };
            if !hosts {
                let subtree = moving.from;
                return refuse(BatchError::MoveHost { subtree });
            }
            asked(moving.from)?;
            let Some(moved) = state.stood(self.session, moving.from)?.merk().cloned() else {
                continue;
            };
            // The batch drops or clears no subtree that the moved one is
            // below, and none that is below the moved one.
            for write in batch.subtrees.iter().filter(|write| write.leaves()) {
                asked(write.subtree())?;
                let stood = state.stood(self.session, write.subtree())?;
                let names = [stood.own.as_ref(), stood.committed.as_ref()];
                for leaving in names.into_iter().flatten() {
                    if moved.above.contains(&leaving.name) || leaving.above.contains(&moved.name) {
                        let subtree = moving.from;
                        return refuse(BatchError::Moved { subtree });
                    }
                }
            }
        }
        Ok((from, to))
    }

    /// Makes the moves of a batch, which name the prefixes `named`
    /// ([`Self::plan_moves`]), from the state that the drops and the
    /// clears of the batch left (`transactions.md` MV1, MV2, MV4).
    /// Gives back the prefixes that a Merk was brought to.
    ///
    /// No node and no flat record is copied. A moved Merk goes to its
    /// new prefix with the generation its nodes are kept under, the
    /// generation of its flat records, the prefix under which the
    /// pages have both, and the root it has when the move is made. It takes another name there and leaves the one
    /// it had: what is entered below it, and that the move does not
    /// name, stands no more, as below a Merk that is dropped. A subtree
    /// that the move names goes to its new prefix with the new name in
    /// place of the old among the Merks it is below, and its host in
    /// the Merk above it under that Merk's new prefix.
    fn make_moves(
        &self,
        state: &mut State,
        moves: &[Moving<'_>],
        named: (Vec<Subtree>, Vec<Subtree>),
        base: &dyn Base,
        version: u64,
    ) -> Result<Vec<Subtree>, WriterError> {
        if moves.is_empty() {
            return Ok(Vec::new());
        }
        let (from, to) = named;
        let refuse = |refused: BatchError| Err(WriterError::Batch(refused));
        let asked = |subtree: Subtree| (self.session).of_pages(subtree, &OfBase(base, Asker::Move));
        let mut entry = Took {
            serial: 0,
            first: version,
            met: false,
            prefixes: from.iter().chain(&to).copied().collect(),
            cleared: Vec::new(),
            names: Vec::new(),
            above: Vec::new(),
            moved: true,
            range: None,
            dropped: Vec::new(),
        };
        // Each Merk that goes: the prefix it is taken from, the prefix
        // it is brought to, and the Merk as it stands there.
        let mut going: Vec<(Subtree, Subtree, Arc<Standing>)> = Vec::new();
        let mut left = Vec::new();
        // The Merks of its own that the transaction entered where a
        // commit has entered one since, and that a move takes: the
        // generation of its own, and that of the committed one.
        let mut merged = Vec::new();
        for moving in moves {
            asked(moving.from)?;
            let stood = state.stood(self.session, moving.from)?;
            let merk = match (&stood.own, &stood.committed) {
                // Both stand under the prefix: the transaction's records
                // go into the committed Merk, as they do at its commit
                // ([`Self::settle`]), and that Merk is moved.
                (Some(own), Some(committed)) => {
                    let subtree = moving.from;
                    match own.if_absent {
                        true => same(subtree, committed, &own.tree_type, own.host.clone())?,
                        false => return refuse(BatchError::Entered { subtree }),
                    }
                    merged.push((own.generation, committed.generation));
                    left.push(own.name);
                    Arc::clone(committed)
                }
                (Some(merk), None) | (None, Some(merk)) => Arc::clone(merk),
                (None, None) => {
                    let subtree = moving.from;
                    return refuse(BatchError::NotEntered { subtree });
                }
            };
            // The host that the move states is in the Merk of the host
            // the subtree has, at its position, and the batch puts it.
            let subtree = moving.from;
            let hangs = (merk.host.as_ref()).is_some_and(|host| {
                host.subtree == moving.host.subtree && host.position == moving.host.position
            });
            if !hangs {
                return refuse(BatchError::MoveHost { subtree });
            }
            // The node that the Merk leaves, where the move states
            // another for its host, is said to host it no more by the
            // commit, which holds what stands after it against the
            // view before ([`after::changes`]).
            //
            // What the move names below: each a subtree below the moved
            // one, or no subtree.
            let mut pairs = Vec::new();
            for (old, new) in moving.below {
                asked(*old)?;
                let under = state.stood(self.session, *old)?;
                let Some(below) = under.merk().cloned() else {
                    continue;
                };
                if !below.above.contains(&merk.name) {
                    return refuse(BatchError::Moved { subtree: *old });
                }
                // The root goes with the Merk, as it is when the move
                // is made.
                let root = state.root_of(&below, under.own.is_none());
                let below = Arc::new(Standing {
                    root,
                    ..Standing::clone(&below)
                });
                pairs.push((*old, *new, below));
            }
            // What it does not name: a subtree with a node, and one that
            // is named below one that leaves, refuse the batch.
            let of_pages = match (merk.name, merk.pages) {
                (Name::Pages(_), Some(prefix)) => {
                    let below = base.below(prefix).map_err(WriterError::Base)?;
                    let mut entries = Vec::with_capacity(below.len());
                    for (subtree, entry) in below {
                        // The walk gave the entry of this one: a Merk
                        // above it that was not asked is asked.
                        let walked = Walked {
                            base,
                            subtree,
                            entry: &entry,
                        };
                        let cached = (self.session).of_pages(subtree, &walked)?;
                        entries.extend(cached.map(|merk| (subtree, merk)));
                    }
                    entries
                }
                _ => Vec::new(),
            };
            let goes = |name: &Name| pairs.iter().any(|(_, _, below)| below.name == *name);
            for (subtree, below, committed) in state.all_below(self.session, merk.name, of_pages) {
                let is_named = pairs.iter().any(|(old, ..)| *old == subtree);
                let has_node = state.root_of(&below, committed).is_some();
                // The Merks between it and the moved one all go.
                let at = below.above.iter().position(|name| *name == merk.name);
                let between = at.map_or(&[][..], |at| &below.above[at + 1..]);
                let carried = between.iter().all(goes);
                if (!is_named && has_node) || (is_named && !carried) {
                    return refuse(BatchError::MoveUnnamed { subtree });
                }
            }
            // A new name: the generation stays.
            let name = Name::Made(self.session.new_generation()?.get());
            let stated = HostName {
                subtree: moving.host.subtree,
                key: moving.host.key.into(),
                position: moving.host.position,
            };
            if let Some(committed) = &stood.committed {
                entry.names.push(committed.name);
                entry.above.extend(committed.above.iter().copied());
            }
            left.push(merk.name);
            let prefix_of = |subtree: Subtree| {
                let moved = [(moving.from, moving.to)].into_iter();
                let mut pairs = moved.chain(moving.below.iter().copied());
                pairs.find(|(old, _)| *old == subtree).map(|(_, new)| new)
            };
            for (old, new, below) in pairs {
                let renamed = |above: &Name| match *above == merk.name {
                    true => name,
                    false => *above,
                };
                let host = below.host.clone().map(|host| HostName {
                    subtree: prefix_of(host.subtree).unwrap_or(host.subtree),
                    ..host
                });
                let below = Standing {
                    above: below.above.iter().map(renamed).collect(),
                    host,
                    cleared: false,
                    first: false,
                    ..Standing::clone(&below)
                };
                going.push((old, new, Arc::new(below)));
            }
            let moved = Standing {
                name,
                host: Some(stated),
                root: state.root_of(&merk, stood.committed.is_some()),
                if_absent: false,
                cleared: false,
                host_in_pages: None,
                first: false,
                ..Standing::clone(&merk)
            };
            going.push((moving.from, moving.to, Arc::new(moved)));
        }
        // A prefix that a subtree is brought to has no subtree that no
        // move of the batch takes from there, unless that one leaves
        // with a move of the batch: a Merk below a moved one that no
        // move names, which has no node (MV2).
        for brought in to.iter().filter(|brought| !from.contains(brought)) {
            asked(*brought)?;
            let stood = state.stood(self.session, *brought)?;
            let leaves = |merk: &Arc<Standing>| merk.above.iter().any(|name| left.contains(name));
            let there = [stood.own.as_ref(), stood.committed.as_ref()];
            if there.into_iter().flatten().any(|merk| !leaves(merk)) {
                let subtree = *brought;
                return refuse(BatchError::Entered { subtree });
            }
        }
        for (own, committed) in merged {
            state.renote(own, committed);
        }
        for name in left {
            state.leave(name);
        }
        // Everything that the transaction keeps under a prefix goes
        // with the Merk.
        state.carry(self.session, going, version);
        state.take_whole(entry);
        Ok(to)
    }

    /// Whether a flat record that takes the node under `key` takes the
    /// root of the Merk under `subtree`: the key is the root as the
    /// batch leaves it, by the change set of the batch that states one,
    /// else by the statement before. The Merk has no root from that
    /// write on. What it holds besides is found by its keys, and its
    /// mark, which it has from its first node on where its host names
    /// no root for it, says so.
    fn uproots(
        &self,
        state: &State,
        told: &Told<'_, '_>,
        subtree: Subtree,
        under: &Under,
        key: &[u8],
    ) -> Result<bool, WriterError> {
        if planted(Fault::RecordOverTheRootSaysNothing) {
            return Ok(false);
        }
        let root = match (told.root_of)(subtree) {
            Some(stated) => stated,
            None => self.root_under(state, subtree, under)?,
        };
        Ok(root.as_deref() == Some(key))
    }

    /// The key of the root of the Merk that the transaction writes
    /// into under `subtree`, which it reads and writes as `under` says.
    fn root_under(
        &self,
        state: &State,
        subtree: Subtree,
        under: &Under,
    ) -> Result<Option<Key>, WriterError> {
        if let Some(own) = state.subtrees.roots.get(&under.own) {
            return Ok(own.clone());
        }
        if state.quiet() {
            let pages = (self.session).answered(subtree, state.view.epoch)?;
            let entered = pages.flatten().and_then(|pages| pages.root.clone());
            return Ok(match state.view.subtrees.roots.is_empty() {
                true => entered,
                false => {
                    let theirs = (state.view.subtrees.roots).get(&under.own.get().to_be_bytes());
                    theirs.map_or(entered, Clone::clone)
                }
            });
        }
        let stood = state.stood(self.session, subtree)?;
        Ok(match (&stood.own, &stood.committed) {
            (Some(own), _) => state.root_of(own, false),
            (None, Some(committed)) => state.root_of(committed, true),
            (None, None) => None,
        })
    }

    /// What the transaction has entered under `subtree`: the tree type
    /// and the host of the subtree that stands there for it, and the
    /// key of the root of its Merk. While the session holds nothing of
    /// any subtree and no root that a change set stated, the answer is
    /// the pages' and nothing is asked.
    pub fn entry<P: Pages>(&self, pages: &P, subtree: Subtree) -> Result<Entered, P::Error> {
        let mut state = self.lock();
        self.begin(&mut state)?;
        let session = self.session;
        let unit = Unit::data(subtree);
        self.claim_read(&mut state, unit, |at| {
            session.of_pages(at, &OfPages(pages, Asker::Entry))
        })?;
        let rooted = state.subtrees.roots.is_empty() && state.view.subtrees.roots.is_empty();
        if state.quiet() && rooted {
            return Ok(Entered::Pages);
        }
        (self.session).of_pages(subtree, &OfPages(pages, Asker::Entry))?;
        let stood = state.stood(self.session, subtree)?;
        let (merk, committed) = match (&stood.own, &stood.committed) {
            (Some(own), _) => (own, false),
            (None, Some(committed)) => (committed, true),
            (None, None) => return Ok(Entered::Nothing),
        };
        Ok(Entered::This {
            tree_type: merk.tree_type.to_vec(),
            host: merk.host.clone(),
            root_key: state.root_of(merk, committed).map(|root| root.to_vec()),
        })
    }

    /// For a subtree that is entered if it is absent under `host`:
    /// whether the pages have a node under the host's key, which the
    /// commit of the transaction holds the subtree to
    /// (`transactions.md` CV9a). `None` where that is not asked: the
    /// transaction's newest write under the host's key is a node, of
    /// this batch or of one before.
    fn host_in_pages(
        &self,
        state: &State,
        batch: &Batch<'_>,
        base: &dyn Base,
        host: &HostPut<'_>,
    ) -> Result<Option<bool>, WriterError> {
        let puts = |merk: &MerkWrite<'_>| {
            merk.subtree == host.subtree && merk.nodes.iter().any(|node| node.key == host.key)
        };
        let wrote = state.newest(Unit::data(host.subtree), host.key);
        if batch.merks.iter().any(puts) || matches!(wrote, Some(Held::Node { .. })) {
            return Ok(None);
        }
        let under = state.under(self.session, host.subtree)?;
        let Some(prefix) = under.and_then(|under| under.pages) else {
            return Ok(Some(false));
        };
        Counts::add(&self.session.counts().base_reads_at_writes);
        let found = base.find(prefix, host.key).map_err(WriterError::Base)?;
        Ok(Some(found.is_some()))
    }

    /// How the transaction writes under `subtree`, where a subtree is
    /// entered there. Where none is, the write is refused: as a
    /// conflict where a commit took the subtree out since the batch was
    /// staged, which its caller answers by making its reads and writes
    /// again, and as a write into a subtree that is not entered
    /// otherwise.
    fn written_under(
        &self,
        state: &State,
        base: &dyn Base,
        subtree: Subtree,
        told: &Told<'_, '_>,
    ) -> Result<Under, WriterError> {
        let under = self.stands_under(state, base, subtree)?;
        under.ok_or_else(|| {
            let staged = told.stamp.filter(|(count, _)| *count >= told.since);
            let names = state.committed_above(self.session, subtree);
            let taken = staged.is_some_and(|(_, version)| {
                (self.session).took_since(subtree, &names, version, told.now)
            });
            WriterError::Batch(match taken {
                true => BatchError::ValueTaken { subtree },
                false => BatchError::NotEntered { subtree },
            })
        })
    }

    /// How the transaction reads and writes under `subtree` as it is
    /// now, or `None` where nothing is entered there. What the pages
    /// hold of the subtree is asked where it was not.
    fn stands_under(
        &self,
        state: &State,
        base: &dyn Base,
        subtree: Subtree,
    ) -> Result<Option<Under>, WriterError> {
        let asked = OfBase(base, Asker::Write);
        Ok(match state.quiet() {
            true => {
                let (generation, entered) = state.in_pages(self.session, subtree, &asked)?;
                entered.then_some(Under {
                    own: generation,
                    committed: Some(generation),
                    pages: Some(subtree),
                    first: true,
                })
            }
            false => match state.resolved(subtree) {
                Some(under) => under,
                None => {
                    self.session.of_pages(subtree, &asked)?;
                    state.under(self.session, subtree)?
                }
            },
        })
    }

    /// Whether the transaction is as the handles that staged a batch
    /// read it: the stamp they saw is its own.
    fn stamp_stands(state: &State, staged: &Staged<'_>) -> bool {
        staged.stamp == Some((state.count, state.view.version))
    }

    /// Applies the change sets and the records of `batch`, whose
    /// subtrees are applied: `named` are the subtrees that it entered
    /// a Merk under, those that a move of it brought a Merk to,
    /// where it took a subtree out, what stood under the prefix of each
    /// of its change sets before, in their order, and the nodes that
    /// hosted the Merks which its moves took
    /// ([`Self::apply_claimed`]).
    fn apply_rest(
        &self,
        state: &mut State,
        batch: &Batch<'_>,
        staged: &Staged<'_>,
        base: &dyn Base,
        named: Named<'_>,
    ) -> Result<Applied, WriterError> {
        let (entered, brought, took, left) = named;
        // A transaction that a commit has met writes under no subtree
        // that a move of it decides (`transactions.md` MV7).
        if state.met > 0 && state.holds_a_move() {
            let merks = batch.merks.iter().map(|merk| merk.subtree);
            let records = batch.records.iter().map(|record| record.unit().subtree);
            let mut written = merks.chain(records);
            let decided = written.find(|subtree| state.decided_by_a_move(self.session, *subtree));
            if let Some(subtree) = decided {
                return Err(WriterError::Batch(BatchError::MovedByKey { subtree }));
            }
        }
        // A drop, a clear and a move end the places that were read
        // before of the Merks they take out or bring (PN8): the change
        // set of each Merk of such a batch is judged where it is
        // planned. A drop of a subtree if it is entered that found
        // none changed nothing, and ends no place.
        let as_read = Self::stamp_stands(state, staged) || planted(Fault::StampIgnored);
        let took = match planted(Fault::ByKeyBesideWhatWasTaken) {
            true => took.map(|_| &[][..]),
            false => took.filter(|_| !planted(Fault::StampIgnored)),
        };
        Counts::add(&self.session.counts().applications);
        if !as_read {
            Counts::add(&self.session.counts().by_key_applications);
        }
        let since = state.since;
        let brought_to = brought;
        // An application by key, or of a batch that is not tight, can
        // leave a record that the tree of its Merk does not reach: from
        // then on a key that a handle does not find in that Merk may
        // have a node.
        let tight = as_read && staged.tight;
        let entered = |subtree: Subtree| entered.contains(&subtree);
        let brought = |subtree: Subtree| brought.contains(&subtree);
        let left = |subtree: Subtree, key: &[u8]| {
            let hosted = |host: &HostName| host.subtree == subtree && *host.key == *key;
            left.iter().any(hosted)
        };
        let root_of = |subtree: Subtree| {
            let stated = |merk: &MerkWrite<'_>| match merk.root {
                RootPut::Set(root) if merk.subtree == subtree => Some(root.map(Key::new)),
                RootPut::Set(_) | RootPut::Keep => None,
            };
            batch.merks.iter().find_map(stated)
        };
        let told = Told {
            as_read,
            kept: staged.kept,
            made: staged.made,
            tight,
            stamp: staged.stamp,
            since,
            now: state.view.version,
            outside: Outside::of(staged, since, state.view.version),
            entered: &entered,
            brought: &brought,
            left: &left,
            root_of: &root_of,
        };
        let version = state.view.version;
        let mut applied = Applied::default();
        let mut planned = Planned::default();
        // The subtrees that the batch removes under if they are entered
        // (`transactions.md` CV9a), and that are not: each removal is a
        // write of its key all the same, and nothing else.
        let mut not_entered = Vec::new();
        for write in batch.subtrees {
            let SubtreeWrite::RemoveIfEntered { subtree } = *write else {
                continue;
            };
            let asked = OfBase(base, Asker::Write);
            let pages = self.session.of_pages(subtree, &asked)?;
            let nothing = match state.quiet() {
                true => pages.is_none(),
                false => state.stood(self.session, subtree)?.is_nothing(),
            };
            if nothing {
                not_entered.push(subtree);
            }
        }
        for (at, merk) in batch.merks.iter().enumerate() {
            if not_entered.contains(&merk.subtree) {
                let puts = !merk.nodes.is_empty() || matches!(merk.root, RootPut::Set(Some(_)));
                if puts {
                    let subtree = merk.subtree;
                    return Err(WriterError::Batch(BatchError::IfEntered { subtree }));
                }
                let unit = Unit::data(merk.subtree);
                for key in merk.removed {
                    planned
                        .dated
                        .push((unit, Key::new(key), Held::Removed, false));
                }
                continue;
            }
            let stood = took.map(|stood| stood.get(at).copied().flatten());
            self.plan_merk(
                state,
                merk,
                base,
                (&told, stood),
                &mut planned,
                &mut applied,
            )?;
        }
        if as_read && planned.by_key {
            Counts::add(&self.session.counts().by_key_applications);
        }
        let owes = !batch.subtrees.is_empty() || !planned.rooted.is_empty();
        if owes {
            self.plan_owed(state, batch, base, (&told, brought_to), &mut planned)?;
        }
        // A host that the batch puts names each Merk it hosts as the
        // whole batch leaves it, wherever the host stands in the
        // batch: so after every change set is planned.
        let left_asked = std::mem::take(&mut planned.left_out);
        for (at, hosted, before) in std::mem::take(&mut planned.hosts) {
            let put = (at, hosted, &before);
            let left = self.left_out(state, base, &told, &mut planned, put, &left_asked)?;
            let wanted = match hosted {
                Some(named) => Wanted::Named(named),
                None => Wanted::AsBefore,
            };
            let put = (at, wanted, &before);
            let hosts = self.state_hosts(state, base, put, &left, &planned)?;
            if let (_, _, Entry::Record(record) | Entry::Hashes(record), _) = &mut planned.put[at] {
                let record = Arc::make_mut(record);
                // What a node hosts is stated by its whole record.
                if hosts != before {
                    record.changed = record.changed.with(Changed::WHOLE);
                }
                record.hosts = hosts;
            }
        }
        for (at, hosted, before) in std::mem::take(&mut planned.owed) {
            let put = (at, Wanted::Carried(&hosted), &before);
            let hosts = self.state_hosts(state, base, put, &[], &planned)?;
            let (_, _, entry, noted) = &mut planned.put[at];
            // A record that states what its element hosts is a record,
            // and is noted under its key.
            if let Entry::Hashes(record) = entry {
                *entry = Entry::Record(Arc::clone(record));
            }
            if let Entry::Record(record) = entry {
                let record = Arc::make_mut(record);
                if hosts != before {
                    record.changed = record.changed.with(Changed::WHOLE);
                }
                record.hosts = hosts;
            }
            *noted = true;
        }
        // A flat record is written under a subtree that is entered.
        let mut nodes_under: Vec<(Subtree, bool)> = Vec::new();
        let mut over_nodes: Vec<(Unit, Key)> = Vec::new();
        // The nodes that a change set of this batch puts and a flat
        // record of it takes: the records are applied after the change
        // sets.
        let mut over_puts: Vec<(Generation, Identity, Key, Option<Place>)> = Vec::new();
        for record in batch.records {
            let subtree = record.unit().subtree;
            if not_entered.contains(&subtree) {
                if matches!(record, RecordWrite::Put { .. }) {
                    return Err(WriterError::Batch(BatchError::IfEntered { subtree }));
                }
                continue;
            }
            let under = self.written_under(state, base, subtree, &told)?;
            // A key of the data column holds one record: a flat record
            // that is put or removed under the key of a node takes the
            // node, as an engine with one record for a key has it.
            // Whether the subtree may hold a node is asked once for it.
            let (unit, key) = match *record {
                RecordWrite::Put { unit, key, .. } | RecordWrite::Delete { unit, key } => {
                    (unit, key)
                }
                RecordWrite::DeleteRange { .. } => continue,
            };
            if unit.column != Column::Data || planted(Fault::FlatRecordLeavesNode) {
                continue;
            }
            let put_here = (planned.put.iter())
                .find(|(merk, _, entry, _)| *merk == under.own && *entry.key() == *key);
            if let Some((merk, identity, entry, _)) = put_here {
                let cell = entry.record().and_then(|record| record.cell);
                over_puts.push((*merk, *identity, Key::new(key), cell));
                planned.unplaced.push((subtree, Key::new(key)));
                over_nodes.push((unit, Key::new(key)));
                if self.uproots(state, &told, subtree, &under, key)? {
                    planned.roots.push((under.own, None));
                }
                continue;
            }
            let holds = match nodes_under.iter().find(|(known, _)| *known == subtree) {
                Some((_, holds)) => *holds,
                None => {
                    let holds = state.holds_nodes(self.session, subtree)?;
                    nodes_under.push((subtree, holds));
                    holds
                }
            };
            if !holds {
                continue;
            }
            let found = self.by_key(state, base, &under, subtree, key)?;
            // What a transaction that a commit has met holds under the
            // node's identity as its write of another key stays.
            let found = found.filter(|(identity, _)| {
                let held = state.own.get(*identity).is_some();
                !(state.met > 0 && held && !Self::wrote_as(state, subtree, key, *identity))
            });
            let Some((identity, page)) = found else {
                // No node is under the key. Where a write of the
                // transaction took it before, the key stays dated as
                // the removal of that node.
                if state.newest(unit, key) == Some(Held::Removed) {
                    over_nodes.push((unit, Key::new(key)));
                }
                continue;
            };
            let cell = match page {
                Some(page) => page.cell,
                None => {
                    let entry =
                        (state.own.get(identity)).or_else(|| state.view.nodes.get(identity));
                    entry.and_then(Entry::record).and_then(|record| record.cell)
                }
            };
            (planned.removed).push((under.own, identity, Key::new(key), cell));
            planned.unplaced.push((subtree, Key::new(key)));
            over_nodes.push((unit, Key::new(key)));
            if self.uproots(state, &told, subtree, &under, key)? {
                planned.roots.push((under.own, None));
            }
        }
        // The keys that each removal of a range removes of what is
        // committed: those of the view, and those of the pages.
        let mut ranged = Vec::new();
        for record in batch.records {
            if let RecordWrite::DeleteRange { unit, start, end } = *record {
                ranged.push(self.committed_in(state, base, unit, start, end)?);
            }
        }
        let mut ranged = ranged.into_iter();
        // A batch that would leave a node which hosts a Merk with no
        // link to it is refused: its commit could not be made into
        // pages. The refusal does not stand before a conflict. A batch
        // that was worked out before a commit changed what it writes
        // can state such a node only for that; a transaction that a
        // commit has met, or whose batch takes a value that a commit
        // wrote since it was read, does not commit, and is answered as
        // a conflict there. The batch is noted with what it leaves:
        // the mark of a commit that met the transaction goes with the
        // rollback of the write scope that it is of, and the commit
        // refuses what is noted then (`Self::commit`).
        if let Some(subtree) = planned.left_host
            && ((state.met == 0 && planned.taken.is_empty())
                || planted(Fault::LeftHostBeforeAConflict))
        {
            return Err(WriterError::Batch(BatchError::HostUnlinked { subtree }));
        }
        // An ask of the pages that failed while the batch was read may
        // have left a reader with a prefix that it took for one with
        // nothing under it. The batch is refused while nothing of it
        // is taken, and what its subtrees did is unwound as for any
        // other refusal (`transactions.md` WT10).
        self.session.asks_read()?;
        // Everything was read: from here nothing fails.
        if let Some(subtree) = planned.left_host {
            state.leaves_host(subtree);
        }
        for (generation, identity, key, cell) in planned.removed {
            state.put(
                generation,
                identity,
                Entry::Removed(Arc::new((key.clone(), cell))),
            );
            state.note(generation, &key, None);
        }
        for (generation, identity, entry, noted) in planned.put {
            if noted {
                let key = Key::new(entry.key());
                state.note(generation, &key, Some(identity));
            }
            state.put(generation, identity, entry);
        }
        for (generation, identity, key, cell) in over_puts {
            state.put(
                generation,
                identity,
                Entry::Removed(Arc::new((key.clone(), cell))),
            );
            state.note(generation, &key, None);
        }
        for place in planned.unplaced {
            state.places.remove(&place);
        }
        for (merk, root) in planned.roots {
            state.set_root(merk, root);
        }
        for (merk, key, identity, hint) in planned.page_roots {
            (state.subtrees.page_roots).insert(merk, (key, identity, hint));
        }
        for merk in planned.unreached {
            state.reach_no_more(merk);
        }
        state.date(&planned.dated, version);
        for (unit, key) in &planned.taken {
            state.take(*unit, key);
        }
        // The key is dated by the write of its node.
        for (unit, key) in &planned.flats {
            state.put_flat(*unit, key.as_slice(), None);
        }
        for record in batch.records {
            let (unit, key, value) = match *record {
                RecordWrite::Put { unit, key, value } => {
                    (unit, key, Some(Arc::<[u8]>::from(value)))
                }
                RecordWrite::Delete { unit, key } => (unit, key, None),
                // The records are applied in their order: the range
                // takes what the transaction holds in it now, an earlier
                // put of the batch among it, and what is committed in
                // it. It is one entry of the write set, and each record
                // it removes is a write of its key.
                RecordWrite::DeleteRange { unit, start, end } => {
                    let mut keys: BTreeSet<Vec<u8>> = ranged.next().unwrap_or_default();
                    let first = (unit, Box::<[u8]>::from(start));
                    let own = (state.flat.range(first..)).take_while(|((of, key), _)| {
                        *of == unit && end.is_none_or(|end| &**key < end)
                    });
                    keys.extend(own.map(|((_, key), _)| key.to_vec()));
                    for key in keys {
                        state.put_flat(unit, &key, None);
                        state.date(&[(unit, Key::new(&key), Held::Flat, false)], version);
                    }
                    state.take_whole(Took {
                        serial: 0,
                        first: version,
                        met: false,
                        prefixes: Vec::new(),
                        cleared: Vec::new(),
                        names: Vec::new(),
                        above: Vec::new(),
                        moved: false,
                        range: Some((unit, start.into(), end.map(Into::into))),
                        dropped: Vec::new(),
                    });
                    continue;
                }
            };
            // The removal of a record that is not there is a write of
            // its key all the same (ST5).
            let undated = value.is_none()
                && planted(Fault::RemovalOfNothingUndated)
                && !self.has_flat(state, base, unit, key)?;
            state.put_flat(unit, key, value);
            // Where the record took a node, the transaction's newest
            // write of the key is the removal of that node for whoever
            // asks for a node: the flat record is read as it is put.
            // So it is where a write before took the node, and this
            // record finds none.
            let took_a_node =
                (over_nodes.iter()).any(|(of, taken)| *of == unit && taken.as_slice() == key);
            let newest = match took_a_node {
                true => Held::Removed,
                false => Held::Flat,
            };
            if !undated {
                state.date(&[(unit, Key::new(key), newest, false)], version);
            }
        }
        if !planted(Fault::ApplicationKeepsStamp) {
            state.count += 1;
        }
        Ok(applied)
    }

    /// The keys of the flat records of `unit` from `start` to before
    /// `end` that are committed, as the transaction reads them: those
    /// that the commits of its view wrote, and those of the pages.
    fn committed_in(
        &self,
        state: &State,
        base: &dyn Base,
        unit: Unit,
        start: &[u8],
        end: Option<&[u8]>,
    ) -> Result<BTreeSet<Vec<u8>>, WriterError> {
        let (merk, prefix) = match state.quiet() {
            true => (
                self.session.generation_at(&state.view, unit.subtree)?,
                Some(unit.subtree),
            ),
            false => {
                let stood = state.stood(self.session, unit.subtree)?;
                match stood.committed.as_ref().or(stood.own.as_ref()) {
                    Some(merk) => flat_of(merk, unit.column),
                    None => return Ok(BTreeSet::new()),
                }
            }
        };
        let mut keys = BTreeSet::new();
        // The records of one column of a Merk lie together in the view,
        // in the order of their keys.
        let before = flat_key(unit.column, merk, &[]).len();
        let first = flat_key(unit.column, merk, start);
        let held = state
            .view
            .flat
            .range(std::ops::Bound::Included(&first), false);
        for (at, value) in held {
            let of_merk = at.len() >= before && at[..before] == first[..before];
            let key = at.get(before..).unwrap_or_default();
            if !of_merk || end.is_some_and(|end| key >= end) {
                break;
            }
            if value.is_some() {
                keys.insert(key.to_vec());
            }
        }
        if let Some(prefix) = prefix {
            let unit = Unit::new(unit.column, prefix);
            let of_pages = base
                .flat_keys(unit, start, end)
                .map_err(WriterError::Base)?;
            keys.extend(of_pages);
        }
        Ok(keys)
    }

    /// Whether a key of the data column under `subtree` that has no
    /// node can hold a flat record, which a read by key and a cursor of
    /// the subtree show, for a reader. It can under a Merk of a tree
    /// type that keeps its data as flat records, by what the session
    /// was told ([`Session::with_flat_kinds`]), and under a Merk that
    /// may hold a record which its tree does not reach: pages that are
    /// made of the commits keep such a record as a flat record of the
    /// data column. `false` where nothing stands, and in a session
    /// that was told nothing and marked no Merk.
    pub fn keeps_flat_under<P: Pages>(
        &self,
        pages: &P,
        subtree: Subtree,
    ) -> Result<bool, P::Error> {
        let kinds = self.session.flat_kinds;
        let mut state = self.lock();
        self.begin(&mut state)?;
        if kinds.is_none() && !state.marks_any() {
            return Ok(false);
        }
        let flat = |merk: &Standing| kinds.is_some_and(|kinds| kinds(merk.tree_type.as_slice()));
        let of_pages = (self.session).of_pages(subtree, &OfPages(pages, Asker::Read))?;
        if state.quiet() {
            return Ok(of_pages.is_some_and(|merk| flat(&merk)));
        }
        let stood = state.stood(self.session, subtree)?;
        let merk = stood.own.as_ref().or(stood.committed.as_ref());
        if merk.is_some_and(|merk| flat(merk)) {
            return Ok(true);
        }
        let under = state.under(self.session, subtree)?;
        Ok(under.is_some_and(|under| state.may_hold_unreached(&under)))
    }

    /// [`Self::keeps_flat_under`], as a cursor reads the subtree over
    /// the view `at` of its open, which `pages` are of: asked where the
    /// cursor first moves. What the transaction itself entered or
    /// marked under the prefix is as it is at this call.
    pub fn keeps_flat_under_at<P: Pages>(
        &self,
        pages: &P,
        at: &Arc<View>,
        subtree: Subtree,
    ) -> Result<bool, P::Error> {
        let kinds = self.session.flat_kinds;
        let mut state = self.lock();
        self.begin(&mut state)?;
        let session = self.session;
        let flat = |merk: &Standing| kinds.is_some_and(|kinds| kinds(merk.tree_type.as_slice()));
        state.at_view(at, |state| -> Result<bool, P::Error> {
            if kinds.is_none() && !state.marks_any() {
                return Ok(false);
            }
            let of_pages = session.of_pages(subtree, &OfPages(pages, Asker::Cursor))?;
            if state.quiet() {
                return Ok(of_pages.is_some_and(|merk| flat(&merk)));
            }
            let stood = state.stood(session, subtree)?;
            let merk = stood.own.as_ref().or(stood.committed.as_ref());
            if merk.is_some_and(|merk| flat(merk)) {
                return Ok(true);
            }
            let under = state.under(session, subtree)?;
            Ok(under.is_some_and(|under| state.may_hold_unreached(&under)))
        })
    }

    /// [`Self::keeps_flat_under`], of the Merk that is committed under
    /// the prefix, whatever the transaction did there: for the
    /// committed read of a key (`transactions.md` RD10).
    pub fn committed_keeps_flat_under<P: Pages>(
        &self,
        pages: &P,
        subtree: Subtree,
    ) -> Result<bool, P::Error> {
        let kinds = self.session.flat_kinds;
        let mut state = self.lock();
        self.begin(&mut state)?;
        let committed = State::fresh(Arc::clone(&state.view), 0);
        if kinds.is_none() && !committed.marks_any() {
            return Ok(false);
        }
        let flat = |merk: &Standing| kinds.is_some_and(|kinds| kinds(merk.tree_type.as_slice()));
        let of_pages = (self.session).of_pages(subtree, &OfPages(pages, Asker::Read))?;
        if committed.quiet() {
            return Ok(of_pages.is_some_and(|merk| flat(&merk)));
        }
        let stood = committed.stood(self.session, subtree)?;
        if stood.committed.as_ref().is_some_and(|merk| flat(merk)) {
            return Ok(true);
        }
        let under = committed.under(self.session, subtree)?;
        Ok(under.is_some_and(|under| committed.may_hold_unreached(&under)))
    }

    /// Whether the Merk that stands under `subtree` is of a tree type
    /// that keeps its data as flat records, by what the session was
    /// told ([`Session::with_flat_kinds`]): the nodes of such a Merk are
    /// those of the keyed children of its tree. `false` in a session
    /// that was told nothing, and where nothing stands.
    fn keeps_flat(
        &self,
        state: &State,
        base: &dyn Base,
        subtree: Subtree,
    ) -> Result<bool, WriterError> {
        let Some(kinds) = self.session.flat_kinds else {
            return Ok(false);
        };
        if state.quiet() {
            let asked = OfBase(base, Asker::Write);
            let of_pages = self.session.of_pages(subtree, &asked)?;
            return Ok(of_pages.is_some_and(|merk| kinds(merk.tree_type.as_slice())));
        }
        let stood = state.stood(self.session, subtree)?;
        let merk = stood.own.as_ref().or(stood.committed.as_ref());
        Ok(merk.is_some_and(|merk| kinds(merk.tree_type.as_slice())))
    }

    /// Whether the transaction reads a flat record under `key` of `unit`.
    fn has_flat(
        &self,
        state: &State,
        base: &dyn Base,
        unit: Unit,
        key: &[u8],
    ) -> Result<bool, WriterError> {
        if let Some(own) = state.flat.get(&(unit, Box::<[u8]>::from(key))) {
            return Ok(own.is_some());
        }
        match Self::committed_flat(state, self.session, unit, key)? {
            Flat::Held(held) => Ok(held.is_some()),
            Flat::Pages(prefix) => {
                let under = base.record(Unit::new(unit.column, prefix), key);
                Ok(under.map_err(WriterError::Base)?.is_some())
            }
        }
    }

    /// Whether the node under `key` of the Merk under `subtree`, or a
    /// node that hangs under it, hosts a Merk once the change set
    /// `merk` is applied: asked of a node that the change set leaves
    /// with no link to it. A node that the change set puts is as it
    /// puts it, with what it links; any other is as the transaction
    /// holds it by its key, and a key that the change set removes holds
    /// none. A node that keeps what its record hosts is asked for what
    /// the record names, whatever the batch drops of it. A node that
    /// the tree of the change set keeps (`kept`) hangs under the node
    /// by a link that the tree has no more: it is not asked, and
    /// neither is what hangs under it.
    fn left_hosts(
        &self,
        state: &State,
        base: &dyn Base,
        (subtree, under): (Subtree, &Under),
        (merk, kept): (&MerkWrite<'_>, &HashSet<&[u8]>),
        key: &[u8],
    ) -> Result<bool, WriterError> {
        let mut ahead: Vec<Key> = vec![Key::new(key)];
        let mut seen: BTreeSet<Key> = BTreeSet::new();
        while let Some(key) = ahead.pop() {
            if !seen.insert(key.clone())
                || merk.removed.iter().any(|removed| **removed == *key)
                || kept.contains(&*key)
            {
                continue;
            }
            let put = merk.nodes.iter().find(|node| *node.key == *key);
            if let Some(put) = put {
                let below = [&put.left, &put.right].into_iter().flatten();
                ahead.extend(below.map(|link| Key::new(link.key)));
                if let Hosted::Set(hosted) = put.hosted {
                    if !hosted.is_empty() {
                        return Ok(true);
                    }
                    continue;
                }
            }
            let Some((identity, page)) = self.by_key(state, base, under, subtree, &key)? else {
                continue;
            };
            let record = match page {
                Some(record) => Arc::new(record),
                None => {
                    let entry =
                        (state.own.get(identity)).or_else(|| state.view.nodes.get(identity));
                    match entry {
                        Some(Entry::Record(record) | Entry::Hashes(record)) => Arc::clone(record),
                        Some(Entry::Removed(_)) | None => continue,
                    }
                }
            };
            let hosts = match (&record.hosts, record.cell, under.pages) {
                (Hosts::These(merks), ..) => !merks.is_empty(),
                (Hosts::Cell, Some(place), Some(pages)) => {
                    let host = HostName {
                        subtree: pages,
                        key: (*key).into(),
                        position: 0,
                    };
                    let at = Handle {
                        identity,
                        place: Some(place),
                    };
                    base.hosts_any(&host, Some(at)).map_err(WriterError::Base)?
                }
                (Hosts::Cell, ..) => false,
            };
            if hosts {
                return Ok(true);
            }
            if put.is_none() {
                let below = [&record.left, &record.right].into_iter().flatten();
                ahead.extend(below.map(|link| link.key.clone()));
            }
        }
        Ok(false)
    }

    /// The node under `key` as the transaction holds it by its key
    /// (`transactions.md` RD3): the node of its own newest write of the
    /// key, else the committed node under the key, in the Merk that
    /// stands under the prefix as `under` says. Its identity and, where
    /// the pages were asked, their record.
    fn by_key(
        &self,
        state: &State,
        base: &dyn Base,
        under: &Under,
        subtree: Subtree,
        key: &[u8],
    ) -> Result<Option<(Identity, Option<Record>)>, WriterError> {
        let own = match planted(Fault::OwnWriteNotAskedByKey) {
            true => None,
            false => state.newest(Unit::data(subtree), key),
        };
        match own {
            Some(Held::Node { identity, .. }) => return Ok(Some((identity, None))),
            Some(Held::Removed) => return Ok(None),
            Some(Held::Flat | Held::Before) | None => {}
        }
        if let Some(noted) = Self::noted_in(state, under, key) {
            return Ok(noted.map(|identity| (identity, None)));
        }
        // The pages are asked only for a Merk of theirs that stands.
        let Some(prefix) = under.pages else {
            return Ok(None);
        };
        Counts::add(&self.session.counts().base_reads_at_writes);
        let Some((identity, record)) = base.find(prefix, key).map_err(WriterError::Base)? else {
            return Ok(None);
        };
        Ok(Some((identity, Some(record))))
    }

    /// Whether the newest write of `key` under `subtree` by the
    /// transaction is the node `identity`. It is asked of a transaction
    /// that a commit has met: any other holds a node under one key.
    fn wrote_as(state: &State, subtree: Subtree, key: &[u8], identity: Identity) -> bool {
        let newest = state.newest(Unit::data(subtree), key);
        matches!(newest, Some(Held::Node { identity: own, .. }) if own == identity)
    }

    /// What the transaction holds of the node `identity`, which the pages
    /// have as `page` where they were asked already. `pages` is the
    /// prefix under which the pages have the node's Merk, where they
    /// have it.
    #[allow(clippy::too_many_arguments)]
    fn old(
        &self,
        state: &State,
        base: &dyn Base,
        pages: Option<Subtree>,
        key: &[u8],
        identity: Identity,
        at: Option<Handle>,
        page: Option<Record>,
        own: bool,
    ) -> Result<Option<Old>, WriterError> {
        // A transaction that a commit has met holds an entry of its own
        // for a node only where its newest write of the key names that
        // node: the identity alone names the committed side.
        let held = match own || state.met == 0 {
            true => state.own.get(identity),
            false => None,
        };
        let entry = held.or_else(|| state.view.nodes.get(identity));
        match entry {
            Some(Entry::Record(record)) => return Ok(Some(Old::Record(Arc::clone(record)))),
            Some(Entry::Hashes(record)) => return Ok(Some(Old::Page(Arc::clone(record)))),
            Some(Entry::Removed(_)) => return Ok(None),
            None => {}
        }
        if let Some(page) = page {
            return Ok(Some(Old::Page(Arc::new(page))));
        }
        if let Some(seen) = state.seen.get(&identity) {
            return Ok((*seen.key == *key).then(|| Old::Page(Arc::clone(seen))));
        }
        match (at.filter(|at| !at.has_no_cell()), pages) {
            (Some(at), Some(prefix)) => {
                Counts::add(&self.session.counts().base_reads_at_writes);
                let page = base.node(prefix, key, at).map_err(WriterError::Base)?;
                Ok(page.map(|page| Old::Page(Arc::new(page))))
            }
            (None, _) | (_, None) => Ok(None),
        }
    }

    /// Reads the node under `root`, the key that the Merk of the change
    /// set `merk` has as its root once the batch is applied, where a
    /// group will name it and the commit cannot: a Merk that nothing
    /// hosts states its entry with the root by its node where a
    /// transaction moves the root or is the first to mark the Merk, and
    /// the record of a host is stated with the root of each Merk it
    /// names. The commit has the node from a write of it or from the
    /// layer's note of its key, and reads no page: a root that is
    /// neither is read here, once, and kept (`Own::page_roots`).
    fn plan_page_root(
        &self,
        state: &State,
        base: &dyn Base,
        under: &Under,
        merk: &MerkWrite<'_>,
        (root, moved): (&[u8], bool),
        planned: &mut Planned<'_>,
    ) -> Result<(), WriterError> {
        let subtree = merk.subtree;
        let written = merk.nodes.iter().any(|node| node.key == root);
        if written || merk.removed.contains(&root) {
            return Ok(());
        }
        // A Merk under a host is named by the record of the host, which
        // names no root: the node is asked for only where the root is
        // another than it was.
        if !moved && state.host_of(self.session, subtree)?.is_some() {
            return Ok(());
        }
        if let Some((identity, Some(page))) = self.by_key(state, base, under, subtree, root)? {
            (planned.page_roots).push((under.own, Key::new(root), identity, page.cell));
        }
        Ok(())
    }

    /// In a build with debug assertions: `key` is the key of a node that
    /// its handle says it made, in a change set that is taken as tight.
    /// Such a node takes its identity with nothing looked up, on the
    /// handle's word that the key had no node. A handle that was opened
    /// with no root says so of every node it puts, whatever its Merk
    /// holds, and a batch that believed it would make a second node
    /// under a key. So the word is held to what a read of the key finds
    /// outside the pages, in the Merk that stands under the prefix: the
    /// transaction's own note of the key, else that of the committed
    /// Merk. A key that has a node there fails the application by name.
    /// The pages are not asked: the check reads no page that the
    /// application does not read, so a build with it counts the reads
    /// of its pages as one without it does. A made node over a node
    /// that the pages alone have is not found by it.
    ///
    /// A transaction that a commit has met is not held to it: it reads
    /// its own writes before the commit's, so a handle of it can miss a
    /// node that the commit made, and its commit is refused.
    #[cfg(debug_assertions)]
    fn made_under_no_node(state: &State, under: &Under, subtree: Subtree, key: &[u8]) {
        let stands = matches!(Self::noted_in(state, under, key), Some(Some(_)));
        assert!(
            !stands,
            "a node that its handle made is under a key that has a node: the key {key:02x?} of \
             {subtree}, in a change set that is taken as tight. The handle did not read its Merk \
             as it is"
        );
    }

    /// Reads what the change set `merk` does to the transaction, and
    /// changes nothing. `told` is what the application was told of the
    /// batch and, where the batch took a subtree out, what stood under
    /// the prefix of the change set before its subtrees were applied.
    fn plan_merk<'a>(
        &self,
        state: &State,
        merk: &MerkWrite<'a>,
        base: &dyn Base,
        told: (&Told<'_, '_>, Option<Option<Under>>),
        planned: &mut Planned<'a>,
        applied: &mut Applied,
    ) -> Result<(), WriterError> {
        let (told, stood) = told;
        let subtree = merk.subtree;
        let unit = Unit::data(subtree);
        let under = self.written_under(state, base, subtree, told)?;
        let generation = under.own;
        let counts = self.session.counts();
        // Under a tree that keeps flat records a key holds one record:
        // a node that is put takes the flat record under its key, and
        // so does the removal of a key. So it is in a Merk that may
        // hold a record which its tree does not reach, where the pages
        // keep such a record as a flat record of the data column.
        let writes = !merk.nodes.is_empty() || !merk.removed.is_empty();
        let keeps_flat = writes && self.keeps_flat(state, base, subtree)?;
        let under_flat = keeps_flat && !merk.nodes.is_empty();
        let rows = keeps_flat || (writes && state.may_hold_unreached(&under));
        let takes_flat = rows && !merk.nodes.is_empty() && !planted(Fault::NodeLeavesFlatRecord);
        let removal_takes_flat =
            rows && !merk.removed.is_empty() && !planted(Fault::RemovalLeavesFlatRecord);
        // A batch that took a subtree out is applied as its handles
        // read into the Merks that stand as they stood before its
        // subtrees were applied, and into no other: a Merk that it
        // took out and made again, cleared, or brought with a move has
        // no node that a handle named under its prefix, and neither
        // has one that stood below a Merk it took out. The change set
        // of such a Merk is applied by key, and is not tight (PN8). A
        // Merk that a move brought keeps its generation and has
        // another prefix: it is held by what stood under the prefix
        // that the change set names.
        let same = |stood: Under| {
            stood.own == under.own
                && stood.committed == under.committed
                && stood.pages == under.pages
        };
        let read_here = stood.is_none_or(|stood| stood.is_some_and(same))
            || planted(Fault::AsReadWhateverWasTaken);
        let by_key;
        let told = match told.as_read && !read_here {
            true => {
                planned.by_key = true;
                by_key = Told {
                    as_read: false,
                    tight: false,
                    ..*told
                };
                &by_key
            }
            false => told,
        };
        // The Merk under a tree that keeps flat records is that of the
        // keyed children of the tree, and the element of such a tree
        // names no root of it: a handle of the Merk is opened with no
        // root, whatever the Merk holds. A node that such a handle made
        // may be under a key that has one, and the root it states is no
        // word on the node that was the root. Its change set is not
        // tight, whatever the batch is told: its nodes are found by
        // their keys, and its Merk is marked.
        let blind;
        let told = match told.tight && under_flat && !planted(Fault::TightUnderFlatRecords) {
            true => {
                blind = Told {
                    tight: false,
                    ..*told
                };
                &blind
            }
            false => told,
        };
        // A node that its handle made is one that no key has where the
        // batch is tight and applied as its handles read, in a Merk
        // whose tree reaches every record: no application before left
        // one there that it does not.
        let reached = !state.may_hold_unreached(&under) || planted(Fault::MadeWhateverCameBefore);
        let made_is_new = (told.tight && reached) || planted(Fault::MadeWhateverTheStamp);
        let beside = !state.unreached.is_empty() || !state.view.subtrees.unreached.is_empty();
        // The first batch that marks the Merk: a put of its host names
        // the Merk from here on, and the group of the commit states it
        // with its mark, as it does the entry of a Merk that nothing
        // hosts.
        // A change set that neither puts nor removes a node leaves no
        // record behind, and marks nothing. So a Merk that a change set
        // marks has a key of its prefix among the writes of the
        // transaction, which is where the commit looks for the Merks it
        // has to state.
        let loose = !told.tight && writes;
        let marks = loose && !state.may_hold_unreached(&under);
        if loose {
            planned.unreached.push(generation);
            if marks {
                planned.rooted.push(subtree);
            }
        }
        // The root that the change set states is kept where it is
        // another than the Merk has: a commit of a Merk states its
        // root whether it changed or not.
        let mut moved = false;
        if let RootPut::Set(root) = merk.root {
            let known = self.root_under(state, subtree, &under)?;
            if known.as_deref() != root {
                planned.roots.push((generation, root.map(Key::new)));
                planned.rooted.push(subtree);
                moved = true;
                if let Some(root) = root {
                    self.plan_page_root(state, base, &under, merk, (root, true), planned)?;
                }
            } else if let Some(root) = root
                && under.pages.is_some()
                && !merk.nodes.iter().any(|node| node.key == root)
                && !state.root_is_kept_or_stated(generation)
            {
                // The root as it was, of a Merk of the pages, which the
                // change set tells and does not write. A host that is
                // stated whole names the root of its Merk by its node:
                // where nothing notes that node, it is read here, once,
                // and kept.
                self.plan_page_root(state, base, &under, merk, (root, true), planned)?;
            }
        }
        // A change set that removes the node under the key of the root
        // and puts none there leaves the Merk with no root, whatever it
        // says of the root: the statement names a root by its key, and
        // a node that comes under that key later is not the root for
        // having that key.
        if !merk.removed.is_empty() && !planted(Fault::RemovalOfTheRootSaysNothing) {
            let kept;
            let root = match merk.root {
                RootPut::Set(root) => root,
                RootPut::Keep => {
                    kept = self.root_under(state, subtree, &under)?;
                    kept.as_deref()
                }
            };
            if let Some(root) = root
                && merk.removed.contains(&root)
                && !merk.nodes.iter().any(|node| node.key == root)
            {
                planned.roots.push((generation, None));
                planned.rooted.push(subtree);
                moved = true;
            }
        }
        if marks
            && !moved
            && let Some(root) = self.root_under(state, subtree, &under)?
        {
            self.plan_page_root(state, base, &under, merk, (&root, false), planned)?;
        }
        // A change set has its nodes in the order of their keys, each
        // once. One that has not is searched node by node.
        let in_order = merk.nodes.windows(2).all(|pair| pair[0].key < pair[1].key);
        let removed_in_order = merk.removed.windows(2).all(|pair| pair[0] < pair[1]);
        // The identity of each written node, as its key has it now, and
        // what the node replaces.
        let mut nodes: Vec<(Identity, Old)> = Vec::with_capacity(merk.nodes.len());
        for node in merk.nodes {
            if takes_flat && self.has_flat(state, base, unit, node.key)? {
                planned.flats.push((unit, Key::new(node.key)));
            }
            // The handle's place of the node names it only while the
            // transaction is as the handle read it.
            let at = node.at.and_then(Handle::of_carried);
            let named = at.filter(|_| told.as_read);
            let named = named.map(|at| self.session.identity_at(at));
            let hinted = match named.transpose()?.flatten() {
                Some(identity) => {
                    let pages = under.pages;
                    let own = state.met > 0 && Self::wrote_as(state, subtree, node.key, identity);
                    let old = self.old(state, base, pages, node.key, identity, at, None, own)?;
                    old.map(|old| (identity, old))
                }
                None => None,
            };
            // A node that its handle made is under a key that had no
            // node as the handle read its Merk. While the transaction
            // is as the handle read it the key has none now, and the
            // node takes its identity with nothing looked up.
            let made = node.at.is_none() && made_is_new && (told.made)(subtree, node.key);
            let found = match hinted {
                Some(found) => found,
                None if made => {
                    if beside {
                        Counts::add(&counts.made_beside_unreached);
                    }
                    #[cfg(debug_assertions)]
                    if told.tight && state.met == 0 && !state.may_hold_unreached(&under) {
                        Self::made_under_no_node(state, &under, subtree, node.key);
                    }
                    let identity = self.session.source.take();
                    (identity.ok_or(WriterError::NoIdentityLeft)?, Old::None)
                }
                None => match self.by_key(state, base, &under, subtree, node.key)? {
                    Some((identity, page)) => {
                        let pages = under.pages;
                        let own =
                            state.met > 0 && Self::wrote_as(state, subtree, node.key, identity);
                        let old =
                            self.old(state, base, pages, node.key, identity, None, page, own)?;
                        (identity, old.unwrap_or(Old::None))
                    }
                    None => {
                        let identity = self.session.source.take();
                        (identity.ok_or(WriterError::NoIdentityLeft)?, Old::None)
                    }
                },
            };
            // A transaction that a commit has met finds its entries by
            // prefix and key. A commit that moved a Merk has its nodes
            // under another prefix, so the node of this key can be one
            // that the transaction holds as its write of another key:
            // this write then takes an identity of its own, and leaves
            // that entry as it is. Such a transaction does not commit.
            let (identity, old) = found;
            let elsewhere = state.met > 0
                && state.own.get(identity).is_some()
                && !Self::wrote_as(state, subtree, node.key, identity);
            let identity = match elsewhere {
                true => (self.session.source.take()).ok_or(WriterError::NoIdentityLeft)?,
                false => identity,
            };
            nodes.push((identity, old));
        }
        // A node that a change set makes is linked by a node that the
        // change set puts, or is the root that it states. One that is
        // neither is a record that no node links, whatever the change
        // set is told to be: a storage batch that keeps a put over a
        // later delete of the same key hands a store one. Pages keep
        // such a node as a flat record, and what a Merk holds so is
        // found by its keys: over pages the Merk is marked with this
        // batch.
        //
        // The mark is set by this change set alone, so it is set more
        // often than a record is left: a node that a later batch of the
        // transaction links, or that a change set of another handle in
        // the same batch links, marks its Merk too. A mark that no
        // record needs costs the looks of a marked Merk, and loses
        // nothing: the hand-over states as flat records only the nodes
        // that the root does not reach when it runs.
        //
        // Whether the change set links a key, by a node that it puts or
        // as the root that it states, is asked for every node that it
        // makes: the linked keys of a large change set are gathered
        // once.
        fn links_of<'n, 'k>(node: &'n NodePut<'k>) -> impl Iterator<Item = &'k [u8]> + 'n {
            let below = [&node.left, &node.right].into_iter().flatten();
            below.map(|link| link.key)
        }
        let gathered: OnceCell<HashSet<&[u8]>> = OnceCell::new();
        let linked = |key: &[u8]| {
            if merk.root == RootPut::Set(Some(key)) {
                return true;
            }
            if merk.nodes.len() <= 16 {
                return (merk.nodes.iter()).any(|node| links_of(node).any(|below| below == key));
            }
            let gathered = gathered.get_or_init(|| merk.nodes.iter().flat_map(links_of).collect());
            gathered.contains(key)
        };
        if told.tight && state.view.under.pages().is_some() && !planted(Fault::MadeUnlinkedUnmarked)
        {
            let made = (merk.nodes.iter().zip(&nodes))
                .filter(|(_, (_, old))| matches!(old, Old::None))
                .map(|(node, _)| node.key);
            let mut alone = made.filter(|key| !linked(key));
            if alone.next().is_some() && !planned.unreached.contains(&generation) {
                if !state.may_hold_unreached(&under) {
                    planned.rooted.push(subtree);
                }
                planned.unreached.push(generation);
            }
        }
        // Pages keep a node that no node links as a flat record, and a
        // flat record hosts nothing. A change set that leaves a node
        // which hosts a Merk with no link to it is found here, and its
        // batch is refused with nothing of it taken, as a batch over
        // the store's own pages is: the root that it leaves for
        // another with no link to it, a node that it makes and links
        // nowhere, and a child that a node which it puts lets go of,
        // each with what hangs under it.
        if state.view.under.pages().is_some() && !planted(Fault::LeftHostTaken) {
            let made = (merk.nodes.iter().zip(&nodes))
                .filter(|(_, (_, old))| matches!(old, Old::None))
                .map(|(node, _)| node.key);
            let mut left: Vec<&[u8]> = made.filter(|key| !linked(key)).collect();
            // A child that a node linked before and links no more is
            // let go of where the change set neither removes it nor
            // links it from another node.
            for (node, (_, old)) in merk.nodes.iter().zip(&nodes) {
                let Some(old) = old.record() else {
                    continue;
                };
                for had in [&old.left, &old.right].into_iter().flatten() {
                    let key: &[u8] = &had.key;
                    if links_of(node).any(|below| below == key) || linked(key) {
                        continue;
                    }
                    let goes = match removed_in_order {
                        true => merk.removed.binary_search(&key).is_ok(),
                        false => merk.removed.contains(&key),
                    };
                    if !goes {
                        left.push(key);
                    }
                }
            }
            let before = match merk.root {
                RootPut::Set(_) => self.root_under(state, subtree, &under)?,
                RootPut::Keep => None,
            };
            if let Some(before) = &before
                && merk.root != RootPut::Set(Some(&**before))
                && !linked(before)
            {
                left.push(before);
            }
            // A node that is left is left with what hangs under it as
            // far as the tree does not reach it. Its record, as the
            // change set puts it or as it stands, may link a node that
            // the root which the change set states reaches through the
            // nodes that it puts: a storage batch that keeps a put
            // over a later delete of its key hands over the node as
            // the put wrote it, with the links it had then. Such a
            // node stays in its tree with what it hosts, and is not
            // asked.
            let kept: HashSet<&[u8]> = match (left.is_empty(), merk.root) {
                (false, RootPut::Set(Some(root))) if !planted(Fault::LeftWithWhatTheTreeKeeps) => {
                    let puts: HashMap<&[u8], &NodePut<'_>> =
                        merk.nodes.iter().map(|node| (node.key, node)).collect();
                    let mut kept = HashSet::new();
                    let mut ahead = vec![root];
                    while let Some(key) = ahead.pop() {
                        if kept.insert(key)
                            && let Some(put) = puts.get(key)
                        {
                            ahead.extend(links_of(put));
                        }
                    }
                    kept
                }
                _ => HashSet::new(),
            };
            // What the batch is refused for is told where all of it is
            // read ([`Self::apply_rest`]).
            for key in left {
                if planned.left_host.is_some() {
                    break;
                }
                if self.left_hosts(state, base, (subtree, &under), (merk, &kept), key)? {
                    planned.left_host = Some(subtree);
                }
            }
        }
        for key in merk.removed {
            if removal_takes_flat && self.has_flat(state, base, unit, key)? {
                planned.flats.push((unit, Key::new(key)));
            }
            // A node that goes is named by its key alone. Where the
            // transaction is as its handle read it, the place the handle
            // told of the node names it.
            let told_at = (state.places.get(&(subtree, Key::new(key)))).filter(|_| told.as_read);
            let told_at = told_at.copied();
            let named = told_at.map(|at| self.session.identity_at(at));
            let placed = match named.transpose()?.flatten() {
                Some(identity) => {
                    let own = state.met > 0 && Self::wrote_as(state, subtree, key, identity);
                    let old =
                        self.old(state, base, under.pages, key, identity, told_at, None, own)?;
                    old.map(|_| (identity, None))
                }
                None => None,
            };
            let found = match placed {
                Some(found) => Some(found),
                None => self.by_key(state, base, &under, subtree, key)?,
            };
            let has_node = found.is_some();
            // What a transaction that a commit has met holds under the
            // node's identity as its write of another key stays: the
            // removal is its newest write of this key, by which it is
            // found.
            let found = found.filter(|(identity, _)| {
                let held = state.own.get(*identity).is_some();
                !(state.met > 0 && held && !Self::wrote_as(state, subtree, key, *identity))
            });
            if let Some((identity, page)) = found {
                let cell = match page {
                    Some(page) => page.cell,
                    None => {
                        let entry = state
                            .own
                            .get(identity)
                            .or_else(|| state.view.nodes.get(identity));
                        let held = entry.and_then(Entry::record).and_then(|record| record.cell);
                        // A node of the pages that no entry holds lies
                        // where its handle told.
                        let told_at = told_at.filter(|at| {
                            at.identity == identity && !planted(Fault::RemovedWithNoPlace)
                        });
                        held.or_else(|| told_at.and_then(|at| at.place))
                    }
                };
                planned
                    .removed
                    .push((generation, identity, Key::new(key), cell));
                planned.unplaced.push((subtree, Key::new(key)));
                Counts::add(&counts.removed);
            }
            // A removal of a key that has no node is a write of the key
            // all the same (ST5).
            if has_node || !planted(Fault::RemovalOfNothingUndated) {
                planned
                    .dated
                    .push((unit, Key::new(key), Held::Removed, false));
            }
        }
        let mut no_value: Option<bool> = None;
        for (at, node) in merk.nodes.iter().enumerate() {
            let (identity, old) = &nodes[at];
            let shape = Shape {
                merk,
                under,
                nodes: &nodes,
                in_order,
                removed_in_order,
            };
            let laid = match self.record(state, base, told, &shape, at, node) {
                Ok(laid) => laid,
                Err(Stop::Error(error)) => return Err(error),
                // The other nodes of the Merk are asked too: the refusal
                // names commits outside as the cause only where they are
                // the cause for every node with no value to keep.
                Err(Stop::NoValue { by_others }) => {
                    no_value = Some(no_value.unwrap_or(true) && by_others);
                    continue;
                }
            };
            let Laid {
                mut record,
                stated,
                taken,
            } = laid;
            if taken {
                planned.taken.push((unit, Key::new(node.key)));
            }
            // What the node's record said of the Merks its element
            // hosts stays, and is stated again from the batch
            // (`Self::state_hosts`). A record that said nothing of
            // them names them where the batch names them and enters
            // one, or where the entry is a record whatever is said of
            // them and a change set states the root of one: the group
            // of a commit states the root of a hosted Merk in the
            // record of its host, and finds the Merk by what that
            // record names. A node whose hashes alone change stays an
            // entry among the hashes: every commit of a Merk states
            // the Merk's root, changed or not, so a host that named
            // them at each would be a record at each.
            let carried = match old.record().map(|old| &old.hosts) {
                Some(Hosts::These(carried)) => {
                    record.hosts = Hosts::These(Arc::clone(carried));
                    true
                }
                Some(Hosts::Cell) | None => false,
            };
            // What the transaction changed of the node since the record
            // that its commit is laid over: what this write changes of
            // the record it replaces, and where that is the
            // transaction's own, what its writes before changed.
            let (now, before, other_length) = match old {
                Old::None => (Changed::VALUE, Changed::NOTHING, false),
                Old::Record(was) | Old::Page(was) => {
                    let before = match state.own.get(*identity) {
                        _ if planted(Fault::ChangeOfTheNewestWriteAlone) => Changed::NOTHING,
                        Some(Entry::Record(own) | Entry::Hashes(own)) if Arc::ptr_eq(own, was) => {
                            own.changed
                        }
                        _ => Changed::NOTHING,
                    };
                    let now = record.changed_since(was);
                    // Whether Merk's record of the node may be of
                    // another length than its page states: the record
                    // this write is laid over says so of itself, or
                    // this write changes what the length is made from.
                    // The record laid over is the page's own, which the
                    // write read, or an entry's, which says how it
                    // stands to the page: no page is read for it.
                    let said = was.other_length && !planted(Fault::LengthOfThisWriteAlone);
                    let other_length = (said
                        || (now.bears_on_length() && record.may_differ_in_length(was)))
                        && !planted(Fault::LengthUnnoted);
                    (now, before, other_length)
                }
            };
            record.changed = now.with(before);
            record.other_length = other_length;
            let hashes_alone = matches!(old, Old::Page(_)) && now.is_hashes_alone();
            let states = match node.hosted {
                Hosted::Keep => carried.then_some(None),
                Hosted::Set(hosted) => {
                    let entered =
                        |subtree: &Subtree| (told.entered)(*subtree) || (told.brought)(*subtree);
                    let rooted = |subtree: &Subtree| (told.root_of)(*subtree).is_some();
                    // A record that keeps what its cell hosts would
                    // keep a Merk that a move of the batch took from
                    // under the node: two nodes would name it.
                    let left =
                        (told.left)(subtree, node.key) && !planted(Fault::OldHostKeepsItsCell);
                    // A node that is made has no cell that says what
                    // it hosts: its record states the Merks that its
                    // put names.
                    let made = matches!(old, Old::None) && !hosted.is_empty();
                    let mut says = carried
                        || left
                        || made
                        || hosted.iter().any(entered)
                        || (!hashes_alone && hosted.iter().any(rooted));
                    // A Merk whose root an earlier write moved, with no
                    // write of this node, is named by the write that
                    // comes after it.
                    if !says && !hashes_alone {
                        for subtree in hosted {
                            says |= self.root_before(state, base, *subtree)?.is_some();
                        }
                    }
                    says.then_some(Some(hosted))
                }
            };
            if let Some(hosted) = states {
                let before = record.hosts.clone();
                planned.hosts.push((planned.put.len(), hosted, before));
            }
            let made = matches!(old, Old::None);
            // A record that states what its element hosts is noted under
            // its key, as one that states its value is: a read of a Merk
            // it hosts finds it by the host's key. So is one that keeps
            // the value of its cell and whose record Merk writes at
            // another length than its page states: a reader that takes
            // a row from a page takes the length of that record with
            // the value, and has both from the record where the key is
            // noted. A cursor reads the committed side as it was at its
            // open, so the write of a transaction over a committed
            // record of another length is noted as its own.
            let noted =
                made || states.is_some() || !matches!(record.value, Value::Cell) || other_length;
            let cell = record.cell;
            let entry = match old {
                Old::Page(_) if states.is_none() && hashes_alone => {
                    Counts::add(&counts.hashes);
                    Entry::Hashes(Arc::new(record))
                }
                _ => {
                    Counts::add(if made { &counts.made } else { &counts.records });
                    Entry::Record(Arc::new(record))
                }
            };
            planned.put.push((generation, *identity, entry, noted));
            planned.dated.push((
                unit,
                Key::new(node.key),
                Held::Node {
                    identity: *identity,
                    stated: stated.unwrap_or(false),
                },
                stated.is_none(),
            ));
            let handle = Handle {
                identity: *identity,
                place: cell,
            };
            applied.nodes.push(handle);
        }
        match no_value {
            None => Ok(()),
            Some(true) => Err(WriterError::Batch(BatchError::ValueTaken { subtree })),
            Some(false) => Err(WriterError::Batch(BatchError::NoValue { subtree })),
        }
    }

    /// The record that `node` is from here on.
    fn record(
        &self,
        state: &State,
        base: &dyn Base,
        told: &Told<'_, '_>,
        shape: &Shape<'_, '_>,
        at: usize,
        node: &NodePut<'_>,
    ) -> Result<Laid, Stop> {
        let Shape {
            merk,
            under,
            nodes,
            in_order,
            removed_in_order,
        } = *shape;
        let (identity, old) = (nodes[at].0, &nodes[at].1);
        let subtree = merk.subtree;
        let counts = self.session.counts();
        let link = |put: Option<LinkPut<'_>>| -> Result<Option<Link>, WriterError> {
            let Some(put) = put else {
                return Ok(None);
            };
            let side = Side {
                hash: *put.hash,
                heights: put.heights,
                aggregate: Small::new(put.aggregate),
            };
            let key = Key::new(put.key);
            // A child that the change set removes is no node from here
            // on, whatever the node linked before. A batch of several
            // operations can hold both: the put of a node with the link
            // that one of its handles read, and the removal of the
            // child by another. A transaction that a commit has met
            // lays such a link by its key, as it lays every link to no
            // node; any other is refused.
            let goes = !merk.removed.is_empty()
                && match removed_in_order {
                    true => merk.removed.binary_search(&put.key).is_ok(),
                    false => merk.removed.contains(&put.key),
                };
            if goes && !planted(Fault::RemovedChildLinked) {
                return match state.met > 0 || planted(Fault::NoChildLaid) {
                    true => Ok(Some(Link {
                        child: None,
                        hint: None,
                        key,
                        side,
                    })),
                    false => Err(WriterError::Batch(BatchError::NoChild { subtree })),
                };
            }
            // A child that the node had under the same key before is the
            // same node, whether the change set writes it or not, while
            // the transaction is as the handle read it: a key is put or
            // removed by a change set, never both.
            if told.as_read
                && let Some(old) = old.record()
                && let Some(had) = [old.left.as_ref(), old.right.as_ref()]
                    .into_iter()
                    .flatten()
                    .find(|link| *link.key == *put.key && link.child.is_some())
            {
                return Ok(Some(Link {
                    child: had.child,
                    hint: had.hint,
                    key,
                    side,
                }));
            }
            // A child that the same change set writes.
            let written = match in_order {
                true => (merk.nodes.binary_search_by(|node| node.key.cmp(put.key))).ok(),
                false => merk.nodes.iter().position(|node| node.key == put.key),
            };
            if let Some(at) = written {
                let (child, old) = &nodes[at];
                let hint = old.record().and_then(|record| record.cell);
                return Ok(Some(Link {
                    child: Some(*child),
                    hint,
                    key,
                    side,
                }));
            }
            // A child that the node had before, or that another node of
            // the change set had: a rotation hands a child that is not
            // written from one written node to another. What a record
            // linked names the child only while the transaction is as
            // the handle read it.
            let linked = |old: &Old| {
                let links = old
                    .record()
                    .map(|old| [old.left.as_ref(), old.right.as_ref()]);
                let mut links = links.into_iter().flatten().flatten();
                let names = |link: &&Link| *link.key == *put.key && link.child.is_some();
                links.find(names).cloned()
            };
            let had = match told.as_read {
                true => linked(old).or_else(|| nodes.iter().find_map(|(_, old)| linked(old))),
                false => None,
            };
            if let Some(had) = had {
                return Ok(Some(Link {
                    child: had.child,
                    hint: had.hint,
                    key,
                    side,
                }));
            }
            match self.by_key(state, base, &under, subtree, put.key)? {
                Some((child, page)) => {
                    let hint = match page {
                        Some(page) => page.cell,
                        None => {
                            let entry =
                                state.own.get(child).or_else(|| state.view.nodes.get(child));
                            entry.and_then(Entry::record).and_then(|record| record.cell)
                        }
                    };
                    Ok(Some(Link {
                        child: Some(child),
                        hint,
                        key,
                        side,
                    }))
                }
                // No node is under the key. A transaction that a commit
                // has met lays the record as it was staged, the link by
                // its key (`transactions.md` WT7b): whoever follows it
                // finds no node. Any other is refused.
                None if state.met > 0 || planted(Fault::NoChildLaid) => Ok(Some(Link {
                    child: None,
                    hint: None,
                    key,
                    side,
                })),
                None => Err(WriterError::Batch(BatchError::NoChild { subtree })),
            }
        };
        // Whether the node holds `bytes` as its value now.
        let holds = |old: &Record, bytes: &[u8]| -> Result<bool, WriterError> {
            if old.value_len as usize != bytes.len() {
                return Ok(false);
            }
            match (&old.value, old.brought.get(), old.cell) {
                (Value::Bytes(held), ..) | (Value::Cell, Some(held), _) => Ok(**held == *bytes),
                (Value::Cell, None, Some(cell)) => {
                    // The cell is of the Merk as the pages have it.
                    let Some(prefix) = under.pages else {
                        return Ok(false);
                    };
                    Counts::add(&counts.base_reads_at_writes);
                    let held = base.value(prefix, node.key, Handle::at(identity, cell));
                    let held = held.map_err(WriterError::Base)?;
                    old.brought.keep(Arc::from(held.as_slice()));
                    Ok(held == bytes)
                }
                (Value::Cell, None, None) => Ok(false),
            }
        };
        let keeps = |old: &Record| {
            let brought = match old.value {
                Value::Cell => old.brought.clone(),
                Value::Bytes(_) => Brought::default(),
            };
            (old.value.clone(), old.value_len, old.cell, brought)
        };
        let states = |bytes: &[u8], old: Option<&Arc<Record>>| {
            let cell = old.and_then(|old| old.cell);
            let value = Value::Bytes(bytes.into());
            (value, bytes.len() as u32, cell, Brought::default())
        };
        let unit = Unit::data(subtree);
        // The value the key has is one the transaction stated where its
        // newest write of the key says so.
        let own = || state.newest(unit, node.key);
        let stated_by = |own: Option<Held>| matches!(own, Some(Held::Node { stated: true, .. }));
        let mut taken = false;
        let mut stated_anew = false;
        let ((value, value_len, cell, brought), stated) = match (node.value, old.record()) {
            // The batch is applied as its handle read: the node keeps
            // the value it has, which the handle read at this version.
            (ValuePut::Keep, old) if told.as_read => {
                let Some(old) = old else {
                    return Err(Stop::NoValue { by_others: false });
                };
                // A keep of a value of the committed state names the
                // read it is of.
                if node.at.is_none() && !stated_by(own()) {
                    return Err(WriterError::Batch(BatchError::NoRead { subtree }).into());
                }
                (keeps(old), None)
            }
            (ValuePut::Keep, old) => {
                let own = own();
                let was_stated = stated_by(own);
                // The batch is applied by key: the value is the one its
                // handle held, whatever the key has now.
                let held = match planted(Fault::KeepTakesWhatIsThere) {
                    true => None,
                    false => (told.kept)(subtree, node.key),
                };
                // The stamp that the value's handle was opened under:
                // its own where the batch tells none for all, else the
                // batch's. The read is dated by it (CF2a): at the
                // version the handle said, else at the stamp's. A stamp
                // of an earlier life of the transaction dates nothing.
                let stamp = held.and_then(|held| held.stamp).or(told.stamp);
                let read = stamp
                    .filter(|(count, _)| *count >= told.since)
                    .map(|(_, version)| held.and_then(|held| held.read).unwrap_or(version));
                let written_since =
                    |read: u64| (self.session).written_since(unit, node.key, read, told.now);
                let Some(old) = old else {
                    // No node is under the key: nothing is there to keep
                    // (CF2a). Commits outside are the cause where the
                    // read can be dated, one of them wrote the key
                    // since, the transaction wrote the key not at all,
                    // and no commit has met it, so that it holds its
                    // writes as they were made.
                    let by_others = own.is_none()
                        && state.met == 0
                        && read.is_some_and(|read| written_since(read) == Some(true));
                    return Err(Stop::NoValue { by_others });
                };
                // A keep of a value of the committed state names the
                // read it is of: the handle of the node, which was
                // opened under a stamp. One that names none is refused
                // here and not at the commit, where its caller would
                // take the refusal for a conflict and try again for
                // ever.
                if !was_stated && (node.at.is_none() || stamp.is_none()) {
                    return Err(WriterError::Batch(BatchError::NoRead { subtree }).into());
                }
                if !was_stated && !planted(Fault::KeptValueUndated) {
                    taken = match read {
                        Some(read) => written_since(read) != Some(false),
                        None => true,
                    };
                }
                let value = match held {
                    Some(held) if !holds(old, held.bytes)? => states(held.bytes, Some(old)),
                    Some(_) | None => keeps(old),
                };
                (value, Some(was_stated))
            }
            (ValuePut::Value(bytes), Some(old)) if holds(old, bytes)? => {
                Counts::add(&counts.same);
                (keeps(old), Some(true))
            }
            (ValuePut::Value(bytes), old) => {
                Counts::add(&counts.stated);
                stated_anew = true;
                (states(bytes, old), Some(true))
            }
        };
        // A value that the batch states over a node of the committed
        // state which hosts a Merk, or holds the element of a tree
        // whose data is a Merk, is dated at the read of the batch's
        // handles, as a kept value is at its own: what hangs under the
        // node is part of what they read (`transactions.md` CF9). It is
        // asked in this order: whether a commit from outside can have
        // come since that read, which is one answer for the batch;
        // whether one wrote this key; and what stands under it. A read
        // that cannot be dated, and one that the key sets of the
        // session do not reach back to, is taken as one that a commit
        // wrote the key since, as for a kept value, and what stands
        // decides.
        if stated_anew
            && told.outside != Outside::Nothing
            && !planted(Fault::StatedOverAHostUndated)
            && let Some(old) = old.record()
            && own().is_none()
        {
            let written = match told.outside {
                Outside::Read(read) => {
                    let since = (self.session).written_since(unit, node.key, read, told.now);
                    since != Some(false)
                }
                Outside::Undated => true,
                Outside::Nothing => false,
            };
            let names = matches!(&old.hosts, Hosts::These(named) if !named.is_empty());
            let of = (node.key, identity);
            if written && (names || self.is_a_merk_tree(base, under.pages, of, old)?) {
                Counts::add(&counts.stated_over_hosts);
                taken = true;
            }
        }
        let record = Record {
            key: Key::new(node.key),
            feature: Small::new(node.feature),
            value_hash: *node.value_hash,
            kv_hash: *node.kv_hash,
            left: link(node.left)?,
            right: link(node.right)?,
            value,
            value_len,
            cell,
            brought,
            hosts: Hosts::Cell,
            changed: Default::default(),
            other_length: false,
            spare: Default::default(),
        };
        Ok(Laid {
            record,
            stated,
            taken,
        })
    }

    /// Whether the element of the node that stands as `old` under `key`
    /// is a tree whose data is a Merk, by what the session was told
    /// of the kinds ([`Session::with_merk_trees`]). The value of the
    /// node is read from its cell, under the prefix `pages`, where no
    /// reader brought it and no entry states it: an element that is no
    /// such tree is none whatever its size. A session that was told
    /// nothing takes no element for such a tree.
    fn is_a_merk_tree(
        &self,
        base: &dyn Base,
        pages: Option<Subtree>,
        (key, identity): (&[u8], Identity),
        old: &Record,
    ) -> Result<bool, WriterError> {
        let Some(trees) = self.session.merk_trees else {
            return Ok(false);
        };
        match (&old.value, old.brought.get(), old.cell) {
            (Value::Bytes(held), ..) | (Value::Cell, Some(held), _) => Ok(trees(held)),
            (Value::Cell, None, Some(cell)) => {
                let Some(prefix) = pages else {
                    return Ok(false);
                };
                Counts::add(&self.session.counts().base_reads_at_writes);
                let held = base.value(prefix, key, Handle::at(identity, cell));
                let held = held.map_err(WriterError::Base)?;
                let tree = trees(&held);
                old.brought.keep(Arc::from(held.as_slice()));
                Ok(tree)
            }
            (Value::Cell, None, None) => Ok(false),
        }
    }

    /// The root of the Merk that is committed under a prefix, of what
    /// stands there as `stood`: the node under the key that a commit of
    /// the view stated last, else under the one the Merk was entered
    /// with. It is what the drop record of a commit names, and is read
    /// where a batch takes the Merk out: by the layer's note of the
    /// key, else by one read of the pages under the Merk's prefix.
    /// `None` for a Merk with no node, and where neither names a node.
    /// A node that the pages name comes with the place of its record
    /// there: the group names the root by it, and the pages that the
    /// group is handed over to may name another root for the Merk.
    fn committed_root(
        &self,
        state: &State,
        base: &dyn Base,
        stood: &Stood,
    ) -> Result<Option<(Identity, Option<Place>)>, WriterError> {
        let Some(committed) = &stood.committed else {
            return Ok(None);
        };
        let stated = &state.view.subtrees.roots;
        let key = match stated.get(&committed.generation.get().to_be_bytes()) {
            Some(stated) => stated.clone(),
            None => committed.root.clone(),
        };
        let Some(key) = key else {
            return Ok(None);
        };
        if let Some(noted) = state.view.nodes.noted(committed.generation, &key) {
            return Ok(noted.map(|identity| (identity, None)));
        }
        let Some(prefix) = committed.pages else {
            return Ok(None);
        };
        Counts::add(&self.session.counts().base_reads_at_writes);
        let found = base.find(prefix, &key).map_err(WriterError::Base)?;
        Ok(found.map(|(identity, record)| {
            let place = record.cell.filter(|_| !planted(Fault::DroppedRootUnplaced));
            (identity, place)
        }))
    }

    /// Finds the puts that owe a statement of what their node hosts: a
    /// Merk that the batch enters under a node, one whose root a change
    /// set of the batch moves, and one that the batch is the first to
    /// mark as holding a record which its tree may not reach, is stated
    /// by the put of the node that hosts it, also where that put says
    /// nothing of what its node hosts. A handle that stages its change set as it is says
    /// nothing, and nothing else writes the record of the host.
    ///
    /// What the batch says itself of a node stands. Where the batch
    /// does not put the node, nothing is stated of it here. The root
    /// of the Merk is the statement of its generation whether or not
    /// its host is written, and a commit that holds no entry of the
    /// host brings the host into its group ([`Self::commit`]), as does
    /// one that is the first to mark the Merk. The Merk takes its
    /// position among those that the record named before; a position
    /// beyond the next free one is not stated.
    fn plan_owed<'a>(
        &self,
        state: &State,
        batch: &Batch<'a>,
        base: &dyn Base,
        told: (&Told<'_, '_>, &[Subtree]),
        planned: &mut Planned<'a>,
    ) -> Result<(), WriterError> {
        let (told, brought) = told;
        let mut under: Vec<(Subtree, HostName)> = Vec::new();
        for write in batch.subtrees {
            let (subtree, host) = match *write {
                SubtreeWrite::Enter {
                    subtree,
                    host: Some(host),
                    ..
                }
                | SubtreeWrite::EnterIfAbsent {
                    subtree,
                    host: Some(host),
                    ..
                } => (subtree, host),
                _ => continue,
            };
            let host = HostName {
                subtree: host.subtree,
                key: host.key.into(),
                position: host.position,
            };
            under.push((subtree, host));
        }
        for subtree in std::mem::take(&mut planned.rooted) {
            if under.iter().any(|(known, _)| *known == subtree) {
                continue;
            }
            if let Some(host) = state.host_of(self.session, subtree)? {
                under.push((subtree, host));
            }
        }
        // A Merk that a move of the batch brought hangs under the node
        // that hosts it from here on. Where the element of that node
        // names no Merk, the put of the node says nothing of it by
        // itself, and the record would not name it.
        let brought = match planted(Fault::MoveSaysNothingOfWhatHangs) {
            true => &[][..],
            false => brought,
        };
        for subtree in brought {
            if under.iter().any(|(known, _)| known == subtree) {
                continue;
            }
            if let Some(host) = state.host_of(self.session, *subtree)? {
                under.push((*subtree, host));
            }
        }
        // A put of the host names each of them. The mark of a Merk is
        // the word of its generation, which no put of a host says.
        for (subtree, host) in under {
            self.plan_host(state, batch, base, told, planned, (subtree, &host))?;
        }
        Ok(())
    }

    /// Has the put of a host, where `batch` puts its node, state a
    /// Merk among those that its element hosts: `hung` is the subtree
    /// of the Merk and its host. The Merk
    /// takes its position among those that the record named before; a
    /// position beyond the next free one is not stated.
    fn plan_host<'a>(
        &self,
        state: &State,
        batch: &Batch<'a>,
        base: &dyn Base,
        told: &Told<'_, '_>,
        planned: &mut Planned<'a>,
        hung: (Subtree, &HostName),
    ) -> Result<(), WriterError> {
        let (subtree, host) = hung;
        let puts = |merk: &MerkWrite<'_>| {
            merk.subtree == host.subtree && merk.nodes.iter().any(|node| *node.key == *host.key)
        };
        if !batch.merks.iter().any(puts) {
            return Ok(());
        }
        let above = self.written_under(state, base, host.subtree, told)?.own;
        let of_host = |(merk, _, entry, _): &(Generation, Identity, Entry, bool)| {
            *merk == above && *entry.key() == *host.key
        };
        let Some(at) = planned.put.iter().position(of_host) else {
            return Ok(());
        };
        let position = usize::from(host.position);
        if let Some((_, hosted, _)) = planned.owed.iter_mut().find(|(put, ..)| *put == at) {
            match position.cmp(&hosted.len()) {
                std::cmp::Ordering::Less => hosted[position] = Some(subtree),
                std::cmp::Ordering::Equal => hosted.push(Some(subtree)),
                std::cmp::Ordering::Greater => {}
            }
            return Ok(());
        }
        let said = planned.hosts.iter().position(|(put, ..)| *put == at);
        if let Some(named) = said.and_then(|said| planned.hosts[said].1) {
            if named.contains(&subtree) {
                return Ok(());
            }
            // The put leaves the Merk out. Where it hangs under the
            // node still, the record of the node names it at its place
            // all the same, or the element has no place for it and no
            // record names it (`Self::left_out`): either way nothing of
            // it is left for a later put to say.
            let stands = state.hosted(self.session, subtree)?.is_some();
            if !stands || planted(Fault::LeftOutUnnamed) {
                return Ok(());
            }
            let known = |(put, known, _): &(usize, Subtree, u8)| *put == at && *known == subtree;
            if !planned.left_out.iter().any(known) {
                planned.left_out.push((at, subtree, host.position));
            }
            return Ok(());
        }
        let before = match said {
            Some(said) => planned.hosts.remove(said).2,
            None => match planned.put[at].2.record() {
                // A record that keeps what its cell hosts names the
                // Merks of that cell. Where the cell hosts more than
                // one, a list with this Merk alone would leave out
                // every other Merk of the node, and the cell names
                // them by their generations alone: nothing is stated
                // in the put then. The commit states the record whole,
                // with the root that each Merk of the cell has now,
                // and the hand-over names this Merk at its place among
                // them.
                Some(record)
                    if matches!(record.hosts, Hosts::Cell)
                        && !planted(Fault::PutNamesOneMerkOverItsCell)
                        && self.cell_hosts_more(state, planned.put[at].1, record.cell)? =>
                {
                    return Ok(());
                }
                Some(record) => record.hosts.clone(),
                None => return Ok(()),
            },
        };
        let mut hosted: Vec<Option<Subtree>> = match &before {
            Hosts::These(named) => {
                let node = (above, &*host.key);
                let now = (named.iter().enumerate())
                    .map(|(place, merk)| state.prefix_now(self.session, merk, node, place));
                now.collect::<Result<_, _>>()?
            }
            Hosts::Cell => Vec::new(),
        };
        match position.cmp(&hosted.len()) {
            std::cmp::Ordering::Less => hosted[position] = Some(subtree),
            std::cmp::Ordering::Equal => hosted.push(Some(subtree)),
            // What was carried is stated again as it was.
            std::cmp::Ordering::Greater if said.is_some() => {}
            std::cmp::Ordering::Greater => return Ok(()),
        }
        planned.owed.push((at, hosted, before));
        Ok(())
    }

    /// Whether the cell of the node `identity` at `cell`, in the pages
    /// under the transaction's view, hosts more than one Merk.
    fn cell_hosts_more(
        &self,
        state: &State,
        identity: Identity,
        cell: Option<Place>,
    ) -> Result<bool, WriterError> {
        let (Some(at), Some(pages)) = (cell, state.view.under.pages()) else {
            return Ok(false);
        };
        Counts::add(&self.session.counts().cells_asked);
        let known = Below::hosted(&**pages, identity, at).map_err(WriterError::Base)?;
        Ok(known.len() > 1)
    }

    /// The Merks that hang under the node of the put `at`, which says
    /// itself what its node hosts (`named`), and that the put leaves
    /// out: those that a change of this batch asked the put for
    /// (`asked`, [`Self::plan_host`]), and those that the node's record
    /// named `before` and that hang there still. Each with its
    /// generation and its tree type, in the order of the places they
    /// hang at now, which a batch that states a Merk anew may have
    /// changed, and only where the element as the put writes it has the
    /// place ([`Session::with_places`]) and the place is the next
    /// behind those that the record states.
    ///
    /// An element is written as one that hosts nothing where its Merks
    /// are to be emptied: its node names no root. The Merks stay
    /// entered under it, so the record names each of them, and each
    /// is stated as one with no root from here on. A
    /// Merk that has a root once the batch is applied holds nodes that
    /// its tree, by the word of its host, does not reach: it is marked
    /// with this batch, and a later batch that removes those nodes by
    /// their keys finds it marked. So is a Merk under whose prefix the
    /// record named another one before, which had nodes or was marked:
    /// the batch stated it anew, and what that one held may lie there
    /// still.
    ///
    /// A Merk at a place that the element has not, as a secondary under
    /// what is written as a tree of one Merk, is named by no record: no
    /// element hosts it from here on.
    #[allow(clippy::type_complexity)]
    fn left_out(
        &self,
        state: &State,
        base: &dyn Base,
        told: &Told<'_, '_>,
        planned: &mut Planned<'_>,
        (at, named, before): (usize, Option<&[Subtree]>, &Hosts),
        asked: &[(usize, Subtree, u8)],
    ) -> Result<Vec<(Subtree, Generation, Option<Small>)>, WriterError> {
        let Some(named) = named else {
            return Ok(Vec::new());
        };
        if planted(Fault::LeftOutUnnamed) {
            return Ok(Vec::new());
        }
        let mut asked: Vec<Subtree> = (asked.iter())
            .filter(|(put, ..)| *put == at)
            .map(|(_, subtree, _)| *subtree)
            .collect();
        let before: &[HostedMerk] = match before {
            Hosts::These(before) => before,
            Hosts::Cell => &[],
        };
        let (above, _, entry, _) = &planned.put[at];
        let (above, host_key) = (*above, Key::new(entry.key()));
        for (place, merk) in before.iter().enumerate() {
            let node = (above, host_key.as_slice());
            let now = state.prefix_now(self.session, merk, node, place)?;
            if let Some(subtree) = now.filter(|subtree| !asked.contains(subtree)) {
                asked.push(subtree);
            }
        }
        asked.retain(|subtree| !named.contains(subtree));
        if asked.is_empty() {
            return Ok(Vec::new());
        }
        let Some(value) = entry.record().map(|record| record.value.clone()) else {
            return Ok(Vec::new());
        };
        // Those that stand and hang under this node, each at the place
        // it hangs at now.
        let mut hang: Vec<(u8, Subtree, Generation, Option<Small>)> = Vec::new();
        for subtree in asked {
            self.session
                .of_pages(subtree, &OfBase(base, Asker::Write))?;
            let Some((generation, tree_type, _)) = state.hosted(self.session, subtree)? else {
                continue;
            };
            let Some(host) = state.host_of(self.session, subtree)? else {
                continue;
            };
            let here = *host.key == *host_key
                && self.written_under(state, base, host.subtree, told)?.own == above;
            if here {
                hang.push((host.position, subtree, generation, tree_type));
            }
        }
        hang.sort_by_key(|(position, ..)| *position);
        let mut left = Vec::new();
        for (position, subtree, generation, tree_type) in hang {
            let next = usize::from(position) == named.len() + left.len();
            if !next || !self.session.has_place(&value, position) {
                continue;
            }
            // What another Merk left under the prefix, which the record
            // named with nodes or with a mark: a Merk of another
            // generation whose place is this one now.
            let mut held_before = false;
            for (place, merk) in before.iter().enumerate() {
                let held = state.holds_unreached(merk.generation) || state.had_nodes(merk);
                if merk.generation == generation || !held || held_before {
                    continue;
                }
                let node = (above, host_key.as_slice());
                let now = state.prefix_now(self.session, merk, node, place)?;
                held_before = now == Some(subtree);
            }
            if (held_before || self.rooted_after(state, base, subtree, told)?)
                && !planned.unreached.contains(&generation)
            {
                planned.unreached.push(generation);
            }
            // By the word of its host the Merk has no root from here
            // on: the element names none, and the root is said by the
            // statement of the generation alone. What the Merk holds is
            // found by its keys, which is what the mark says.
            let said = match (told.root_of)(subtree) {
                Some(stated) => Some(stated),
                None => self.root_before(state, base, subtree)?,
            };
            let rootless = match &said {
                Some(root) => root.is_none(),
                None => tree_type.is_some(),
            };
            if !rootless {
                let own = self.written_under(state, base, subtree, told)?.own;
                planned.roots.push((own, None));
            }
            left.push((subtree, generation, tree_type));
        }
        Ok(left)
    }

    /// Whether the Merk under `subtree` has a root once the batch is
    /// applied: by the change set of the batch that states one, else by
    /// the write before it that did, else as the Merk was entered.
    fn rooted_after(
        &self,
        state: &State,
        base: &dyn Base,
        subtree: Subtree,
        told: &Told<'_, '_>,
    ) -> Result<bool, WriterError> {
        if let Some(root) = (told.root_of)(subtree) {
            return Ok(root.is_some());
        }
        if let Some(root) = self.root_before(state, base, subtree)? {
            return Ok(root.is_some());
        }
        let stood = state.stood(self.session, subtree)?;
        Ok(stood.merk().is_some_and(|merk| merk.root.is_some()))
    }

    /// What the record of a host states of the Merks that its element
    /// hosts, by position: `hosted` where the batch names them, and
    /// those that `before` named where it does not. Of each it states
    /// what `before` said: the Merk by its generation and its tree
    /// type, and nothing of its root or of its mark, which are said by
    /// the generation alone. What it said of a Merk that was entered
    /// under the prefix before the one that stands there is said no
    /// more. A Merk that the record did not name takes the generation
    /// and the tree type of the Merk that stands under its prefix.
    /// Behind them it states the Merks that the put leaves out and
    /// that hang under the node still (`left`, [`Self::left_out`]).
    ///
    /// `put` is the put of the host, by its place among the puts that
    /// are planned, with the Merks it is to state and what its record
    /// named `before`. A Merk that the record named and that stands no
    /// more, at a place that nothing hangs at now, keeps the place.
    fn state_hosts(
        &self,
        state: &State,
        base: &dyn Base,
        (at, wanted, before): (usize, Wanted<'_>, &Hosts),
        left: &[(Subtree, Generation, Option<Small>)],
        planned: &Planned<'_>,
    ) -> Result<Hosts, WriterError> {
        let named: &[HostedMerk] = match before {
            Hosts::These(before) => before,
            Hosts::Cell => &[],
        };
        let places = match wanted {
            Wanted::Named(hosted) => hosted.len(),
            Wanted::Carried(hosted) => hosted.len(),
            Wanted::AsBefore => named.len(),
        };
        let (above, _, host, _) = &planned.put[at];
        let wanted_at = |place: usize| -> Result<Option<Subtree>, WriterError> {
            Ok(match (wanted, named.get(place)) {
                (Wanted::Named(hosted), _) => hosted.get(place).copied(),
                (Wanted::Carried(hosted), _) => hosted.get(place).copied().flatten(),
                (Wanted::AsBefore, Some(merk)) => {
                    state.prefix_now(self.session, merk, (*above, host.key()), place)?
                }
                (Wanted::AsBefore, None) => None,
            })
        };
        let mut stated = Vec::with_capacity(places);
        for place in 0..places {
            let Some(subtree) = wanted_at(place)? else {
                stated.extend(named.get(place).cloned());
                continue;
            };
            let subtree = &subtree;
            let asked = OfBase(base, Asker::Write);
            self.session.of_pages(*subtree, &asked)?;
            let (generation, tree_type) = match state.hosted(self.session, *subtree)? {
                Some((generation, tree_type, _)) => (generation, tree_type),
                // The put names a subtree that is not entered.
                None => (self.session.generation_at(&state.view, *subtree)?, None),
            };
            let named = named.iter().find(|merk| names(merk, *subtree, generation));
            stated.push(match named {
                // A record that is stated again names the prefix that
                // the Merk stands under now.
                Some(named) => HostedMerk {
                    subtree: *subtree.as_bytes(),
                    ..named.clone()
                },
                None => HostedMerk {
                    subtree: *subtree.as_bytes(),
                    generation,
                    tree_type,
                },
            });
        }
        for (subtree, generation, tree_type) in left {
            let named = named.iter().find(|merk| names(merk, *subtree, *generation));
            stated.push(HostedMerk {
                subtree: *subtree.as_bytes(),
                generation: *generation,
                tree_type: match named {
                    Some(named) => named.tree_type.clone(),
                    None => tree_type.clone(),
                },
            });
        }
        // What is stated again as it was shares what was stated.
        match before {
            Hosts::These(before) if before[..] == stated[..] => {
                Ok(Hosts::These(Arc::clone(before)))
            }
            _ => Ok(Hosts::these(stated)),
        }
    }

    /// The key of the root that a write before this batch stated for
    /// the Merk that stands under `subtree`, where one stated another
    /// than the Merk was entered with: a write of the transaction, else
    /// a commit. `Some(None)` for a Merk that was left with no node.
    /// Nothing is asked while no write stated any.
    fn root_before(
        &self,
        state: &State,
        base: &dyn Base,
        subtree: Subtree,
    ) -> Result<Option<Option<Key>>, WriterError> {
        if state.subtrees.roots.is_empty() && state.view.subtrees.roots.is_empty() {
            return Ok(None);
        }
        let asked = OfBase(base, Asker::Write);
        self.session.of_pages(subtree, &asked)?;
        let Some(under) = state.under(self.session, subtree)? else {
            return Ok(None);
        };
        if let Some(own) = state.subtrees.roots.get(&under.own) {
            return Ok(Some(own.clone()));
        }
        let theirs = under.committed.and_then(|merk| {
            let roots = &state.view.subtrees.roots;
            roots.get(&merk.get().to_be_bytes()).cloned()
        });
        Ok(theirs)
    }

    /// Commits the transaction: its writes become the newest view, as one
    /// group, unless a commit outside it wrote one of its keys after it
    /// first did (`transactions.md` CF2). The transaction is empty
    /// afterwards, however the commit ended, but for a commit that is
    /// refused for what the transaction entered: that leaves it as it
    /// was (CV9a).
    ///
    /// Over pages a commit is refused as a batch is
    /// ([`BatchError::HostUnlinked`]) where a batch that the transaction
    /// took leaves a node which hosts a Merk with no link to it, and no
    /// commit outside has met the transaction: such a batch is taken
    /// only behind a mark, and the mark can go with the rollback of the
    /// write scope that it is of.
    pub fn commit(&self) -> Result<Committed, WriterError> {
        let _one_at_a_time = (self.session.commit.lock()).unwrap_or_else(PoisonError::into_inner);
        let mut state = self.lock();
        if self.who.id().is_some() || state.scopes.any_open() {
            return Err(WriterError::ScopesOpen);
        }
        // A transaction that reads one version has nothing to commit,
        // and stays at its version.
        if state.reads_one_version {
            return Ok(Committed::Empty);
        }
        if state.poisoned {
            return Err(WriterError::Poisoned);
        }
        if !state.undo_scopes.is_empty() {
            return Err(WriterError::UndoScopeOpen);
        }
        if !state.pending.is_empty() && !planted(Fault::MarkLeftAtCommit) {
            return Err(WriterError::NotFinalized);
        }
        self.begin_over(&mut state, true);
        let count = state.count + 1;
        // A transaction that wrote nothing commits nothing, whatever
        // its batches found: a drop if entered that took nothing, and
        // what was said a subtree is not under, are no writes.
        let nothing = state.wrote_nothing();
        // Behind a hand-over that failed for its group the log holds a
        // group that no open makes pages of, and what is appended
        // behind it is one that no open comes to. A transaction that
        // wrote something is told so before a conflict is looked for:
        // no commit of it is taken, with whatever else it comes again.
        if !nothing && let Some(why) = self.session.stopped() {
            let before = Arc::clone(&state.view);
            *state = State::fresh(before, count);
            return Err(WriterError::Stopped(why.to_owned()));
        }
        // The same behind an ask of the pages that could not read
        // them: what the session read beside it may have taken a
        // prefix for one with nothing under it.
        if !nothing && let Some(why) = self.session.unread() {
            let before = Arc::clone(&state.view);
            *state = State::fresh(before, count);
            return Err(WriterError::Base(why.to_owned()));
        }
        if state.met > 0 {
            let before = Arc::clone(&state.view);
            *state = State::fresh(before, count);
            return Err(WriterError::Conflict);
        }
        // A batch that leaves a node which hosts a Merk with no link to
        // it is taken only while a commit outside has met the
        // transaction or the batch (`Self::apply_rest`). No mark
        // stands here, so no commit came before that batch: its commit
        // could not be made into pages, and is refused by the name the
        // batch would have been refused with.
        if let Some(subtree) = state.left_hosts.first().copied()
            && !planted(Fault::LeftHostCommitted)
        {
            let before = Arc::clone(&state.view);
            *state = State::fresh(before, count);
            return Err(WriterError::Batch(BatchError::HostUnlinked { subtree }));
        }
        // The group of the commit goes into a log that lies over the
        // pages of its view, and a place that it states is of those
        // pages. The places of the transaction are made exact by the
        // list of each hand-over that it goes over; one that did not
        // have the pages of each cannot follow its places
        // ([`State::onto_other_pages`]).
        if state.view.epoch != state.from_epoch && state.holds_places() {
            let before = Arc::clone(&state.view);
            *state = State::fresh(before, count);
            (self.session.refused_over_hand_overs).fetch_add(1, Ordering::Relaxed);
            return Err(WriterError::Group(OVER_HAND_OVERS.to_owned()));
        }
        if nothing {
            let before = Arc::clone(&state.view);
            *state = State::fresh(before, count);
            return Ok(Committed::Empty);
        }
        if !state.found.is_empty() {
            self.lay_found(&mut state);
        }
        // A Merk whose host's node the transaction removed with no
        // drop of the Merk, or wrote with what the node hosts and
        // without the Merk, hangs under no node from this commit on,
        // and no record names it. One that holds nothing, no node and
        // no flat record, also none that no node links, leaves with
        // the commit: it is taken out as a
        // drop of the transaction takes a Merk out, so the commit
        // states its drop record and the view that it publishes has
        // nothing under the prefix. One that holds something stands by
        // its entry, as one whose host's node a flat record took
        // (below), and is counted where the commit is published.
        let unnamed = state.let_go(self.session)?;
        for gone in &unnamed {
            if gone.taken {
                continue;
            }
            if state.root_of(&gone.merk, gone.committed).is_some()
                || state.a_key_finds_a_node(self.session, gone.subtree)?
                || state.holds_a_flat_record(self.session, gone.subtree)?
            {
                continue;
            }
            let stood = state.stood(self.session, gone.subtree)?;
            if stood.is_nothing() {
                continue;
            }
            let version = state.view.version;
            state.take_out(self.session, gone.subtree, &stood, version, false, None)?;
        }
        // What the transaction entered itself is held against what is
        // committed under the same prefix now, and to its host: after
        // the conflict rule, and before anything is written.
        let merged = self.settle(&state)?;
        // A flat record that took the node of a host leaves the Merk
        // that the node hosted entered with what it holds
        // ([`Self::host_stands`]), under a key that has no node from
        // this commit on. Such a Merk is one that no element hosts: the
        // commit states it by an entry of its own, and it stands so
        // from here on. One that the transaction entered itself is its
        // own to say so of; one that is committed is said so in the
        // view that this commit publishes. So is a Merk that holds
        // something and whose host's node the transaction removed, or
        // wrote without it (above).
        let mut let_go: Vec<(Subtree, Arc<Standing>)> = Vec::new();
        // How many of them a flat record did not take the host of.
        let mut unnamed_holding: u64 = 0;
        {
            let unhosted = |merk: &Standing| {
                Arc::new(Standing {
                    host: None,
                    ..Standing::clone(merk)
                })
            };
            for gone in state.let_go_still(self.session, unnamed)? {
                let Unnamed {
                    subtree,
                    merk,
                    committed,
                    taken,
                } = gone;
                if taken && planted(Fault::TakenHostKeepsItsMerk) {
                    continue;
                }
                unnamed_holding += u64::from(!taken);
                match committed {
                    true => let_go.push((subtree, unhosted(&merk))),
                    false => {
                        if let Some(held) = state.subtrees.stands.get_mut(&subtree) {
                            let was = held.merk.replace(unhosted(&merk));
                            state.as_entered.push((subtree, was));
                        }
                        state.forget_under(subtree);
                    }
                }
            }
        }
        let let_go_of =
            |merk: &Standing| (let_go.iter()).any(|(_, gone)| gone.generation == merk.generation);
        // A Merk that no element hosts is found by its entry among the
        // namespaces, under the prefix that the pages have it under.
        // One that a move of the transaction carries under another
        // prefix, and one that a move brought since the pages and
        // whose host a flat record takes now, would stand under a
        // prefix that no entry is written under: no hand-over could
        // state the commit, and it is refused here, with nothing of it
        // published.
        if state.view.under.pages().is_some() && !planted(Fault::MerkWithNoHostMoved) {
            let moved = |subtree: Subtree, merk: &Standing| {
                merk.host.is_none() && merk.pages.is_some_and(|pages| pages != subtree)
            };
            let own = (state.subtrees.stands.iter())
                .filter_map(|(subtree, held)| Some((*subtree, held.merk.as_ref()?)))
                .filter(|(_, merk)| state.stands(merk, false));
            let let_go = let_go.iter().map(|(subtree, merk)| (*subtree, merk));
            let found = let_go
                .chain(own)
                .find(|(subtree, merk)| moved(*subtree, merk));
            if let Some((subtree, _)) = found {
                let before = Arc::clone(&state.view);
                *state = State::fresh(before, count);
                Counts::add(&self.session.refused_with_no_host);
                return Err(WriterError::Group(format!(
                    "the Merk under {subtree:?} is hosted by no element, and a move brought it \
                     under that prefix: its entry among the namespaces is under the prefix that \
                     the pages have it under, and none is written under another"
                )));
            }
        }
        // A Merk that no element hosts is named by the page of the node
        // that hosted it until a hand-over makes pages of the commit
        // that let it go. A commit before that which drops or clears a
        // tree above it would leave that page to the drop of the tree,
        // and the Merk with it, which stands by its entry: no hand-over
        // could state both, and the commit is refused here, with
        // nothing of it published. The commit that let the Merk go is
        // one of those that the next hand-over goes over, and it
        // touched the prefix of the Merk.
        if state.view.under.pages().is_some() && !planted(Fault::TreeAboveAMerkWithNoHostTaken) {
            let taken: Vec<Name> = (state.took.iter())
                .flat_map(|took| took.names.iter().copied())
                .collect();
            let mut below = None;
            if !taken.is_empty() {
                let committed =
                    (state.view.subtrees.stands).range(std::ops::Bound::Unbounded, false);
                for (prefix, merk) in committed {
                    let (Ok(prefix), Some(merk)) = (<[u8; 32]>::try_from(prefix), merk) else {
                        continue;
                    };
                    let goes = merk.above.iter().any(|name| taken.contains(name));
                    let prefix = Subtree::new(prefix);
                    if goes
                        && merk.host.is_none()
                        && merk.pages.is_some()
                        && self.session.touched_since(prefix)
                    {
                        below = Some(prefix);
                        break;
                    }
                }
            }
            if let Some(subtree) = below {
                let before = Arc::clone(&state.view);
                *state = State::fresh(before, count);
                Counts::add(&self.session.refused_with_no_host);
                return Err(WriterError::Group(format!(
                    "a tree above the Merk under {subtree:?} is dropped or cleared, and no element \
                     hosts that Merk: the pages name it under the node that hosted it until the \
                     commits since the last hand-over are made into pages, and the drop of the \
                     tree would take it there"
                )));
            }
        }
        // The pages find a hosted Merk through the record of its node,
        // by its place among the Merks of that node. A hosted Merk that
        // the transaction drops while that node stays as it is, with
        // no write of its key by the transaction, leaves a record that
        // names the Merk still: before a Merk at a place behind it,
        // which no record can state without it, or in a page that no
        // commit of the group writes. No hand-over could state the
        // commit as it stands after it, and it is refused here, with
        // nothing of it published. A drop comes with a write of the
        // host, or where the host is gone. So over pages that are made
        // of the commits; a session over other pages hands nothing
        // over.
        let mut leaves_its_host = None;
        if state.view.under.pages().is_some() && !planted(Fault::DropLeavesItsHost) {
            let dropped = (state.took.iter()).flat_map(|took| &took.dropped);
            for gone in dropped.filter(|gone| !gone.cleared) {
                let Some(host) = &gone.at else {
                    continue;
                };
                if state.newest(Unit::data(host.subtree), &host.key).is_some() {
                    continue;
                }
                if self.node_stays(&state, host)? {
                    leaves_its_host = Some(gone.subtree);
                    break;
                }
            }
        }
        if let Some(subtree) = leaves_its_host {
            let before = Arc::clone(&state.view);
            *state = State::fresh(before, count);
            return Err(WriterError::Group(format!(
                "the Merk under {subtree:?} is dropped where the node that hosts it stays as it \
                 is: the record of that node names the Merk still, and the pages find a hosted \
                 Merk by its place there"
            )));
        }
        // The flat records of a subtree are committed under the
        // generation that the Merk which stands there keeps them by.
        // A subtree that the transaction stated anew is entered so from
        // here on: where nothing stands under its prefix any more, the
        // commit is refused.
        let mut anew = Vec::with_capacity(state.subtrees.anew.len());
        for subtree in state.subtrees.anew.keys() {
            let stood = state.stood(self.session, *subtree)?;
            let Some(merk) = stood.committed.or(stood.own) else {
                let subtree = *subtree;
                return Err(WriterError::Batch(BatchError::NotEntered { subtree }));
            };
            anew.push((*subtree, merk));
        }
        // The group says the tree type of such a Merk where a log
        // takes it: an open makes its pages of the log and the pages
        // before it, and has no view to read the statement from.
        let says_anew = self.session.log.is_some() && !planted(Fault::AnewUnsaidToTheLog);
        // The Merks that this commit enters: those that the
        // transaction entered itself and that stand as its own. The
        // group states the tree type of these and of those that were
        // stated anew, and of no other Merk.
        let entered: BTreeSet<Generation> = match says_anew {
            true => {
                let own = state.subtrees.stands.values();
                own.filter_map(|held| Some(held.merk.as_ref()?.generation))
                    .collect()
            }
            false => BTreeSet::new(),
        };
        // The byte that a record of the log names a tree type by says
        // nothing of the type where it is zero. So a Merk that has
        // another type cannot be stated anew as a tree of the type
        // whose byte is zero while the commits go to a log: an open
        // would read the type that the Merk had. The transaction is as
        // it was, and a later statement of its own may say another
        // type.
        if self.session.log.is_some() {
            for (subtree, merk) in &anew {
                let was = state.committed_under(self.session, *subtree);
                let was = was.filter(|was| was.generation == merk.generation);
                let other = was.is_some_and(|was| self.session.kind_of(&was.tree_type) != 0);
                if other && self.session.kind_of(&merk.tree_type) == 0 {
                    let subtree = *subtree;
                    return Err(WriterError::TreeType(format!(
                        "the subtree under {subtree:?} is stated anew as a tree of the type \
                         whose byte says nothing of a type in a record of the log"
                    )));
                }
            }
        }
        let mut flat_under: BTreeMap<Unit, Option<Generation>> = BTreeMap::new();
        for (unit, _) in state.flat.keys() {
            if flat_under.contains_key(unit) {
                continue;
            }
            let merk = match state.quiet() {
                true => Some(self.session.generation_at(&state.view, unit.subtree)?),
                false => {
                    let stood = state.stood(self.session, unit.subtree)?;
                    let merk = stood.committed.as_ref().or(stood.own.as_ref());
                    merk.map(|merk| flat_of(merk, unit.column).0)
                }
            };
            flat_under.insert(*unit, merk);
        }
        let mut under: Vec<WroteUnder> = Vec::new();
        for unit in state.keys.keys() {
            let data = unit.column == Column::Data;
            match under.last_mut().filter(|last| last.subtree == unit.subtree) {
                Some(last) => {
                    last.data |= data;
                    last.other |= !data;
                }
                None => under.push(WroteUnder {
                    subtree: unit.subtree,
                    data,
                    other: !data,
                    above: state.lineage(self.session, unit.subtree),
                }),
            }
        }
        under.sort_by_key(|under| under.subtree);
        under.dedup_by(|later, first| {
            let same = later.subtree == first.subtree;
            if same {
                first.data |= later.data;
                first.other |= later.other;
            }
            same
        });
        // The Merks that stand under the prefixes whose nodes the
        // transaction wrote, each as the log names it.
        let mut merks: Vec<(Generation, group::Kind)> = Vec::with_capacity(under.len());
        // Of those, the Merks under an element, in the order of their
        // generations.
        let mut under_hosts: Vec<(Subtree, Arc<Standing>)> = Vec::new();
        for wrote in under.iter().filter(|wrote| wrote.data) {
            let subtree = wrote.subtree;
            let stand = match state.quiet() {
                true => [
                    (self.session)
                        .answered(subtree, state.view.epoch)?
                        .flatten(),
                    None,
                ],
                false => {
                    let stood = state.stood(self.session, subtree)?;
                    [stood.committed, stood.own]
                }
            };
            for merk in stand.into_iter().flatten() {
                let hosted = merk.host.is_some() && !let_go_of(&merk);
                let kind = match (hosted, self.session.base == Some(subtree)) {
                    (true, _) => group::Kind::Hosted,
                    (false, true) => group::Kind::Base,
                    (false, false) => group::Kind::Unhosted(subtree),
                };
                merks.push((merk.generation, kind));
                if kind == group::Kind::Hosted {
                    under_hosts.push((subtree, merk));
                }
            }
        }
        under_hosts.sort_unstable_by_key(|(_, merk)| merk.generation);
        // A Merk that the transaction moved stands under another
        // prefix than its nodes were written under.
        for took in state.took.iter().filter(|took| took.moved) {
            for subtree in &took.prefixes {
                let stood = state.stood(self.session, *subtree)?;
                for merk in [stood.committed, stood.own].into_iter().flatten() {
                    if merks.iter().any(|(known, _)| *known == merk.generation) {
                        continue;
                    }
                    let hosted = merk.host.is_some() && !let_go_of(&merk);
                    let kind = match (hosted, self.session.base == Some(*subtree)) {
                        (true, _) => group::Kind::Hosted,
                        (false, true) => group::Kind::Base,
                        (false, false) => group::Kind::Unhosted(*subtree),
                    };
                    merks.push((merk.generation, kind));
                }
            }
        }
        // The log has the root of a hosted Merk in the whole record of
        // its host. Where the transaction stated the root of such a
        // Merk and holds no entry of the node that hosts it, the group
        // brings that node as it is committed now, with nothing of it
        // changed: the newest record of the host, which this commit is
        // laid over. Nothing is written of the host and its key is no
        // write of the transaction. A host that no entry states, or
        // whose record keeps the hosts of its cell, has its Merks from
        // the page, which the group cannot name: the group says that
        // it is stated in part.
        let mut brought: Vec<group::Brought> = Vec::new();
        let mut hosts_left_out = false;
        // The Merks whose root or mark is stated: where the group
        // leaves a host out, a hand-over over pages has each named.
        let mut stated_hosted: Vec<Subtree> = Vec::new();
        // The same Merks by their generations: the one that the
        // transaction wrote, and the one that stands from this commit
        // on.
        let mut stated_of: Vec<[Generation; 2]> = Vec::new();
        // The hosts of those Merks of which the transaction holds an
        // entry that keeps what its cell hosts: such a record names no
        // Merk, so nothing says that the root of one moved, and the
        // group would state it by what changed of it alone. Over pages
        // that are made of the commits the cell says what the node
        // hosts, and the group states the record whole.
        let mut whole_hosts: Vec<Identity> = Vec::new();
        // The hosts of the Merks that the transaction stated anew, of
        // which it holds an entry.
        let mut anew_hosts: Vec<Identity> = Vec::new();
        if !planted(Fault::HostNotBrought) {
            // A Merk that the transaction is the first to mark as one
            // that may hold a record which its tree does not reach is
            // stated with its mark in the same way: by the whole record
            // of its host. One at a place that the element of its host
            // has not is hosted by no element, and no record says
            // anything of it.
            let theirs = &state.view.subtrees.unreached;
            let marks = |merk: &Standing| {
                state.unreached.contains(&merk.generation)
                    && theirs.get(&merk.generation.get().to_be_bytes()).is_none()
            };
            let roots = |merk: &Standing| state.subtrees.roots.contains_key(&merk.generation);
            // A Merk that the transaction stated anew is said with
            // its tree type in the same way: by the whole record of
            // its host. Those of which it wrote no node are gone over
            // behind the others.
            let anew_alone: Vec<(Subtree, Arc<Standing>)> = (anew.iter())
                .filter(|(_, merk)| says_anew && merk.host.is_some() && !let_go_of(merk))
                .filter(|(_, merk)| {
                    let known =
                        |(_, known): &(Subtree, Arc<Standing>)| known.generation == merk.generation;
                    !under_hosts.iter().any(known)
                })
                .cloned()
                .collect();
            let is_anew = |merk: &Standing| {
                says_anew
                    && anew
                        .iter()
                        .any(|(_, known)| known.generation == merk.generation)
            };
            for (subtree, merk) in under_hosts.iter().chain(&anew_alone) {
                let rooted = roots(merk);
                let anew_here = is_anew(merk);
                if !rooted && !marks(merk) && !anew_here {
                    continue;
                }
                let subtree = *subtree;
                let Some(host) = &merk.host else {
                    continue;
                };
                stated_hosted.push(subtree);
                // A Merk that is marked and keeps its root, at a place
                // that the element of its host has not, as the record of
                // the host states its value: no element hosts it, and
                // nothing is said of it. A node that no entry states is
                // as its page has it, and what hangs under it hangs at
                // a place it has.
                let unplaced = |record: &Record| {
                    !rooted && !self.session.has_place(&record.value, host.position)
                };
                let passed = !rooted && planted(Fault::PlaceUnasked);
                // A Merk of its own that the transaction entered beside
                // a committed one is that one from this commit on.
                let generation = (merged.iter())
                    .find(|(under, from, _)| *under == subtree && *from == merk.generation)
                    .map_or(merk.generation, |(.., to)| *to);
                stated_of.push([merk.generation, generation]);
                // A host under whose prefix nothing stands, one whose
                // node the transaction removed, and one that no entry
                // notes have no record for the group to state the Merk
                // in.
                let Some(above) = state.under(self.session, host.subtree)? else {
                    hosts_left_out |= !passed;
                    continue;
                };
                let identity = match state.newest(Unit::data(host.subtree), &host.key) {
                    Some(Held::Node { identity, .. }) => Some(identity),
                    Some(Held::Removed) => None,
                    Some(Held::Flat | Held::Before) | None => {
                        Self::noted_in(&state, &above, &host.key).flatten()
                    }
                };
                let Some(identity) = identity else {
                    hosts_left_out |= !passed;
                    continue;
                };
                let names = |record: &Record| match &record.hosts {
                    Hosts::These(hosted) => hosted.iter().any(|named| {
                        named.generation == generation || named.generation == merk.generation
                    }),
                    Hosts::Cell => false,
                };
                // The transaction holds an entry of the host: the group
                // states it whole where its record names the Merk. One
                // that keeps the hosts of its cell names none.
                match state.own.get(identity) {
                    Some(Entry::Record(record) | Entry::Hashes(record)) => {
                        // The record of such a host is stated whole for
                        // the Merk that was stated anew: the tie
                        // brings none of it.
                        if anew_here {
                            anew_hosts.push(identity);
                        }
                        hosts_left_out |= !names(record) && !passed && !unplaced(record);
                        if matches!(record.hosts, Hosts::Cell)
                            && record.cell.is_some()
                            && state.view.under.pages().is_some()
                            && !planted(Fault::HostOfItsCellInPart)
                            && !planted(Fault::HostInPartToTheLog)
                        {
                            whole_hosts.push(identity);
                        }
                        continue;
                    }
                    Some(Entry::Removed(_)) => {
                        hosts_left_out |= !passed;
                        continue;
                    }
                    None => {}
                }
                if brought.iter().any(|known| known.identity == identity) {
                    continue;
                }
                let record = match state.view.nodes.get(identity) {
                    Some(Entry::Record(record) | Entry::Hashes(record)) => record,
                    _ => {
                        hosts_left_out |= !passed;
                        continue;
                    }
                };
                if passed || unplaced(record) {
                    continue;
                }
                if !names(record) {
                    hosts_left_out = true;
                    continue;
                }
                let parent = state.stood(self.session, host.subtree)?;
                let hosted =
                    (parent.merk()).is_some_and(|merk| merk.host.is_some() && !let_go_of(merk));
                let kind = match (hosted, self.session.base == Some(host.subtree)) {
                    (true, _) => group::Kind::Hosted,
                    (false, true) => group::Kind::Base,
                    (false, false) => group::Kind::Unhosted(host.subtree),
                };
                brought.push(group::Brought {
                    merk: above.committed.unwrap_or(above.own),
                    kind,
                    under: host.subtree,
                    identity,
                    record: Arc::new(Record {
                        changed: Changed::WHOLE,
                        ..Record::clone(record)
                    }),
                });
                Counts::add(&self.session.counts().hosts_brought);
            }
        }
        // The tie. A group names a hosted Merk by its generation, and
        // only the record of the node that hosts it says where it
        // hangs. A write that changes a hash states that node anyway,
        // since the hash goes up through it. Of every other hosted
        // Merk of which the commit states a node, the group brings the
        // node that hosts it, as it is committed now and with nothing
        // of it changed, and the host of that node's Merk, up to the
        // base Merk or to a Merk that no element hosts. It is no write
        // of the transaction: its key is not dated, and it meets no
        // other commit. So over pages that are made of the commits.
        let kind_of = |parent: &Standing, subtree: Subtree| {
            let hosted = parent.host.is_some() && !let_go_of(parent);
            match (hosted, self.session.base == Some(subtree)) {
                (true, _) => group::Kind::Hosted,
                (false, true) => group::Kind::Base,
                (false, false) => group::Kind::Unhosted(subtree),
            }
        };
        let tied = state.view.under.pages().is_some() && !planted(Fault::NoTie);
        if tied && (planted(Fault::TieBeforeTheHosts) || planted(Fault::NodeStatedTwice)) {
            let ahead = under_hosts.iter().map(|(_, merk)| Arc::clone(merk));
            self.tie(&state, &mut brought, ahead.collect(), &let_go_of, &|_| {
                false
            })?;
        }
        // What a node hosts can change with no word of it in a record
        // of the node. A move takes a Merk from under a node that its
        // batch leaves as it was, or puts as one that keeps what it
        // hosts. A drop takes a Merk from under a node that its batch
        // puts so, or puts as one that hosts no Merk that is entered
        // or rooted in the batch. A Merk is entered under a node, or a
        // clear leaves one there, and the batch does not write the
        // node, or puts it so. The record of such a node, in the layer
        // or in the pages, names what the node hosted before.
        //
        // The commit makes the record that says what the node hosts
        // now: its newest record, the transaction's or else the one
        // that is committed, with the Merks that it names, or those of
        // its cell where it keeps them, without a Merk that left and
        // with each Merk that was entered, at its place. The group
        // states that record whole, and the layer has it from this
        // commit on: whoever reads the node there, a later commit among
        // them, is told what the log says. It is no write of the
        // transaction: its key is not dated, and it meets no other
        // commit.
        //
        // A Merk of its own that the transaction entered beside a
        // committed one is that one, which its host names. One that
        // was entered below a Merk which left stands for nobody, and
        // the node under the key of its host now is no host of it.
        //
        // All of it comes from one list. The commit makes what stands
        // after it first, the Merk under each prefix that it changes
        // as the view that it publishes will have it, and holds that
        // against the view before ([`after::changes`]): each Merk that
        // stood and stands no more, that stands and did not, or that
        // hangs under another node. What a batch listed of a move or
        // of a drop decides nothing here.
        let after = After {
            stands: {
                let own = (state.subtrees.stands.iter())
                    .filter(|(subtree, _)| !merged.iter().any(|(merged, ..)| merged == *subtree))
                    .map(|(subtree, held)| {
                        // What a clear left is the subtree's Merk from
                        // here on.
                        let merk = held.merk.as_ref().map(|merk| match merk.cleared {
                            true => Arc::new(Standing {
                                cleared: false,
                                ..Standing::clone(merk)
                            }),
                            false => Arc::clone(merk),
                        });
                        (*subtree, merk)
                    });
                let anew = anew.iter().map(|(subtree, merk)| {
                    let merk = Standing {
                        cleared: false,
                        ..Standing::clone(merk)
                    };
                    (*subtree, Some(Arc::new(merk)))
                });
                // A committed Merk whose host's node a flat record of
                // the transaction took is hosted by no element from
                // here on.
                let let_go = let_go
                    .iter()
                    .map(|(subtree, merk)| (*subtree, Some(Arc::clone(merk))));
                own.chain(anew).chain(let_go).collect()
            },
        };
        let mut hosting: Vec<HostingNow> = Vec::new();
        // The Merks that those nodes are in.
        let mut hosted_in: Vec<Arc<Standing>> = Vec::new();
        // The drop records of the Merks that stand no more and that no
        // batch dropped: a Merk that a move let go below the moved one.
        let mut let_go_below: Vec<Dropped> = Vec::new();
        if state.view.under.pages().is_some() {
            let mut changing: Vec<Changing> = Vec::new();
            let committed = |subtree: Subtree| state.committed_under(self.session, subtree);
            let stands_after = |merk: &Standing| {
                let left = |name: &Name| state.subtrees.gone.contains(name);
                !left(&merk.name) && !merk.above.iter().any(left)
            };
            let below = state.stood_under_left_names();
            let changes = after::changes(&after, &committed, below, &stands_after);
            // What the batch that dropped or cleared a Merk knows of
            // it: the root that it found.
            let dropped_by_a_batch = |merk: Generation| {
                let mut dropped = state.took.iter().flat_map(|took| &took.dropped);
                dropped.find(|gone| gone.generation == merk)
            };
            for change in changes.iter() {
                // The Merk hangs under the node that hosted it no more.
                // The record of that node is stated without it where
                // the Merk of the node stands after the commit, under
                // the prefix that it stands under then; where that
                // Merk stands no more, this one follows from it and
                // nothing is said of it.
                //
                // Under the same node at another place the Merk does
                // not leave the node: the commit that states it anew
                // says its place.
                let comes_to = (change.after.as_ref()).and_then(|after| after.host.as_ref());
                if let Some(before) = &change.before
                    && let (Some(host), Some(named)) = (&before.host, &before.merk.host)
                    && !comes_to.is_some_and(|to| to.of == host.of && to.key == host.key)
                {
                    let subtree = match changes.after(host.of) {
                        Some(stands) => stands,
                        None => Some(named.subtree),
                    };
                    let dropped = dropped_by_a_batch(change.merk);
                    let unstated = match (&change.after, dropped) {
                        (Some(_), _) => planted(Fault::OldHostUnstated),
                        (None, Some(gone)) => {
                            !gone.cleared && planted(Fault::DroppedMerkNamedStill)
                        }
                        (None, None) => planted(Fault::LetGoBelowAMoveUnstated),
                    };
                    if let Some(subtree) = subtree.filter(|_| !unstated) {
                        let host = HostName {
                            subtree,
                            key: host.key.clone(),
                            position: host.position,
                        };
                        let at = Changing::of(&mut changing, &host);
                        changing[at].left.push(change.merk);
                        // A Merk that stands no more and that no batch
                        // dropped has no root: a move lets go of what
                        // it does not name below the moved Merk only
                        // where that has none. Its drop record says
                        // what the pages may hold of it, the records
                        // that no node links.
                        if change.after.is_none() && dropped.is_none() {
                            let merk = &before.merk;
                            debug_assert!(
                                state.root_of(merk, true).is_none(),
                                "the Merk of the {:?} stands no more after the commit, with a \
                                 root, and no batch dropped it",
                                change.merk
                            );
                            let marked = &state.view.subtrees.unreached;
                            let bytes = change.merk.get().to_be_bytes();
                            let_go_below.push(Dropped {
                                subtree: before.subtree,
                                generation: change.merk,
                                tree_type: self.session.kind_of(&merk.tree_type),
                                root: None,
                                unreached: state.unreached.contains(&change.merk)
                                    || marked.get(&bytes).is_some()
                                    || self.session.marked_by_pages(change.merk),
                                hosted: true,
                                at: Some(named.clone()),
                                cleared: false,
                            });
                        }
                    }
                }
                // The Merk hangs under a node that did not host it, or
                // at another place of the node.
                if let Some(stands) = &change.after
                    && let Some(host) = &stands.merk.host
                    && stands.host.is_some()
                    && !planted(Fault::EnteredMerkUnstated)
                {
                    let at = Changing::of(&mut changing, host);
                    let entered = (host.position, stands.subtree, Arc::clone(&stands.merk));
                    changing[at].entered.push(entered);
                }
            }
            for mut now in changing {
                let Some(host) = self.host_now(&state, &brought, &now.host)? else {
                    continue;
                };
                let Some(node) = host.node else {
                    continue;
                };
                let own = match state.own.get(node) {
                    Some(Entry::Record(record) | Entry::Hashes(record)) => Some(Arc::clone(record)),
                    Some(Entry::Removed(_)) | None => None,
                };
                // A record of the transaction that names what the node
                // hosts says it already: so where a batch puts a host
                // with what it hosts.
                if let Some(Hosts::These(named)) = own.as_ref().map(|record| &record.hosts) {
                    let names =
                        |merk: Generation| named.iter().any(|named| named.generation == merk);
                    let left = now.left.iter().any(|merk| names(*merk));
                    if !left && now.entered.iter().all(|(.., merk)| names(merk.generation)) {
                        continue;
                    }
                }
                let known = brought.iter().position(|known| known.identity == node);
                let record = match (own.as_ref(), known, host.bring) {
                    (Some(record), ..) => Arc::clone(record),
                    (None, Some(at), _) => Arc::clone(&brought[at].record),
                    (None, None, Some((_, record))) => Arc::new(record),
                    (None, None, None) => continue,
                };
                // What the record names: each Merk as it has it, or by
                // the generation that its cell names.
                let pages = state.view.under.pages();
                let named: Vec<Result<HostedMerk, Generation>> =
                    match (&record.hosts, record.cell, pages) {
                        (Hosts::These(named), ..) => named.iter().cloned().map(Ok).collect(),
                        (Hosts::Cell, Some(at), Some(pages)) => {
                            Counts::add(&self.session.counts().cells_asked);
                            let known = Below::hosted(&**pages, node, at);
                            let known = known.map_err(WriterError::Base)?;
                            known.iter().map(|known| Err(known.generation)).collect()
                        }
                        (Hosts::Cell, ..) => Vec::new(),
                    };
                let of = |named: &Result<HostedMerk, Generation>| match named {
                    Ok(named) => named.generation,
                    Err(generation) => *generation,
                };
                // A Merk that left is named no more, and each Merk that
                // stays keeps its place: a record names the Merks of
                // its node by their places.
                let mut changes = false;
                let mut places: Vec<Option<Result<HostedMerk, Generation>>> =
                    named.into_iter().map(Some).collect();
                for place in &mut places {
                    if (place.as_ref()).is_some_and(|named| now.left.contains(&of(named))) {
                        *place = None;
                        changes = true;
                    }
                }
                // A Merk that was entered is at its place: in the place
                // of the Merk that was there, or behind the last.
                now.entered.sort_by_key(|(position, ..)| *position);
                for (position, subtree, merk) in &now.entered {
                    let named = |place: &Option<Result<HostedMerk, Generation>>| {
                        (place.as_ref()).is_some_and(|named| of(named) == merk.generation)
                    };
                    if places.iter().any(named) {
                        continue;
                    }
                    let stated = Some(Ok(HostedMerk {
                        subtree: *subtree.as_bytes(),
                        generation: merk.generation,
                        tree_type: Some(merk.tree_type.clone()),
                    }));
                    let at = usize::from(*position);
                    match at.cmp(&places.len()) {
                        std::cmp::Ordering::Less => places[at] = stated,
                        std::cmp::Ordering::Equal => places.push(stated),
                        std::cmp::Ordering::Greater => {
                            return Err(WriterError::Group(format!(
                                "a Merk is entered under the node {node:?} at a place with \
                                 nothing before it, and its batch does not say what the node hosts"
                            )));
                        }
                    }
                    changes = true;
                }
                if !changes {
                    continue;
                }
                // None states a place with nothing before it: a place
                // that a Merk left and that nothing came to is the
                // last, or the record cannot be stated.
                while places.last().is_some_and(Option::is_none) {
                    places.pop();
                }
                let Some(stays) = places.into_iter().collect::<Option<Vec<_>>>() else {
                    return Err(WriterError::Group(format!(
                        "a Merk that a move or a drop took from under the node {node:?} lies \
                         before one that the node hosts still: the record of a node names its \
                         Merks by their places, and none states a place with nothing before it"
                    )));
                };
                // A Merk of the cell that stays is named with the
                // prefix that it stands under.
                let mut hosted = Vec::with_capacity(stays.len());
                for named in stays {
                    let named = match named {
                        Ok(named) => named,
                        Err(generation) => match state.prefix_of(generation) {
                            Some(subtree) => HostedMerk {
                                subtree: *subtree.as_bytes(),
                                generation,
                                tree_type: None,
                            },
                            None => {
                                return Err(WriterError::Group(format!(
                                    "what the node {node:?} hosts changes with no write of the \
                                     node, and the session holds no prefix of a Merk that it \
                                     hosts beside: its record cannot be stated"
                                )));
                            }
                        },
                    };
                    hosted.push(named);
                }
                let record = Arc::new(Record {
                    hosts: Hosts::these(hosted),
                    changed: record.changed.with(Changed::WHOLE),
                    ..Record::clone(&record)
                });
                // The transaction's own entry is stated with the group's
                // other entries; any other record is brought.
                let laid = own.is_some() && state.laid.iter().any(|(_, laid)| *laid == node);
                match (laid, known) {
                    (true, _) => {}
                    (false, Some(at)) => brought[at].record = Arc::clone(&record),
                    (false, None) => brought.push(group::Brought {
                        merk: host.merk,
                        kind: kind_of(&host.parent, now.host.subtree),
                        under: now.host.subtree,
                        identity: node,
                        record: Arc::clone(&record),
                    }),
                }
                hosting.push(HostingNow {
                    node,
                    merk: host.merk,
                    subtree: now.host.subtree,
                    record,
                });
                hosted_in.push(host.parent);
            }
        }
        // The tie runs last: a node is stated once in a group, and a
        // node of which the commit made a record above is brought by
        // nothing. Such a record is an entry of a node of its Merk:
        // the tie holds that Merk to its host too, and so on up.
        if tied {
            let stated = |identity: Identity| {
                hosting.iter().any(|now| now.node == identity) || anew_hosts.contains(&identity)
            };
            let mut ahead = hosted_in;
            ahead.extend(under_hosts.iter().map(|(_, merk)| Arc::clone(merk)));
            // The host of a Merk that was stated anew is in the group
            // too, also where the transaction wrote no node of the
            // Merk.
            if says_anew {
                ahead.extend(anew.iter().map(|(_, merk)| Arc::clone(merk)));
            }
            self.tie(&state, &mut brought, ahead, &let_go_of, &stated)?;
        }
        // A Merk that nothing hosts is stated by an entry of its own:
        // where the transaction entered it, where it moved its root,
        // where it is the first to mark it as one that may hold a
        // record which its tree does not reach, and where a flat
        // record of the transaction took the node that hosted it. One
        // that the transaction entered beside a committed one is that
        // one, and states nothing.
        let mut unhosted: Vec<group::Unhosted> = Vec::new();
        // A Merk that nothing hosts, and that is not the base Merk, has
        // its root from its entry among the namespaces. A commit that
        // writes a node into such a Merk and states nothing of the
        // entry leaves the node to a root that the group does not
        // name, unless a commit since the last hand-over stated the
        // entry: the pages do not keep it for a later group. No
        // hand-over could state the commit, and it is refused below,
        // with nothing of it published.
        let mut no_entry: Option<Subtree> = None;
        {
            let entered = (state.subtrees.stands.iter())
                .filter(|(subtree, _)| !merged.iter().any(|(merged, ..)| merged == *subtree))
                .filter_map(|(subtree, held)| Some((*subtree, held.merk.clone()?, true)));
            let written = merks.iter().filter_map(|(generation, kind)| {
                let subtree = match kind {
                    group::Kind::Hosted => return None,
                    group::Kind::Base => self.session.base?,
                    group::Kind::Unhosted(subtree) => *subtree,
                };
                let pages = (self.session).asked(subtree, state.view.epoch).flatten();
                let stands = state.view.subtrees.stands.get(subtree.as_bytes());
                let merk = stands.cloned().flatten().or(pages)?;
                (merk.generation == *generation).then_some((subtree, merk, false))
            });
            let gone = let_go
                .iter()
                .map(|(subtree, merk)| (*subtree, Arc::clone(merk), false));
            for (subtree, merk, entered) in entered.chain(written).chain(gone).collect::<Vec<_>>() {
                let generation = merk.generation;
                // A Merk of its own that the transaction entered beside
                // this one, whose records the commit writes into it:
                // what it stated of that one is said of this one.
                let own = (merged.iter())
                    .find(|(under, _, to)| *under == subtree && *to == generation)
                    .map(|(_, from, _)| *from);
                let of_own = own.and_then(|own| state.subtrees.roots.get(&own));
                let moved = of_own.or_else(|| state.subtrees.roots.get(&generation));
                let stands = merk.host.is_none() && (!entered || state.stands(&merk, false));
                let known = unhosted.iter().any(|known| known.generation == generation);
                let marked = &state.view.subtrees.unreached;
                let marked = marked.get(&generation.get().to_be_bytes()).is_some();
                let marking = state.unreached.contains(&generation)
                    || own.is_some_and(|own| state.unreached.contains(&own));
                let let_go_now = let_go_of(&merk);
                let says = entered || moved.is_some() || (marking && !marked) || let_go_now;
                if !stands || known || !says {
                    if stands
                        && !known
                        && self.session.base != Some(subtree)
                        && state.view.under.pages().is_some()
                        && !self.session.touched_since(subtree)
                        && !planted(Fault::NodeBehindTheHandOverOfAMerkWithNoHost)
                    {
                        no_entry = Some(subtree);
                        break;
                    }
                    continue;
                }
                // The root as the transaction has it: what it stated
                // last, else what a commit of its view did, else what
                // the Merk was entered with.
                let root = match moved {
                    Some(root) => root.clone(),
                    None => state.root_of(&merk, !entered),
                };
                // The node of the root: as the transaction wrote it,
                // else as the layer notes its key, else as the pages
                // had it where the root was stated. A key that the
                // transaction or a commit left with no node names none.
                let root = match root {
                    None => None,
                    Some(key) => {
                        let found = match state.newest(Unit::data(subtree), &key) {
                            Some(Held::Node { identity, .. }) => Some(Some((identity, None))),
                            Some(Held::Removed) => Some(None),
                            Some(Held::Flat | Held::Before) | None => {
                                match state.view.nodes.noted(generation, &key) {
                                    Some(noted) => Some(noted.map(|identity| (identity, None))),
                                    None => (state.subtrees.page_roots.get(&generation))
                                        .or_else(|| {
                                            let bytes = generation.get().to_be_bytes();
                                            state.view.subtrees.page_roots.get(&bytes)
                                        })
                                        .filter(|(named, ..)| *named == key)
                                        .map(|(_, identity, place)| {
                                            Some((*identity, of_root(*place)))
                                        }),
                                }
                            }
                        };
                        match (found, state.view.under.pages()) {
                            (Some(found), _) => found,
                            // The pages under the view name it.
                            (None, Some(pages)) => {
                                let read = Base::find(&**pages, subtree, &key);
                                read.map_err(WriterError::Base)?
                                    .map(|(identity, record)| (identity, of_root(record.cell)))
                            }
                            (None, None) => {
                                let why = "the root of a Merk that nothing hosts is no node \
                                           that the transaction wrote, the layer notes or the \
                                           pages had";
                                return Err(WriterError::Group(why.to_owned()));
                            }
                        }
                    }
                };
                unhosted.push(group::Unhosted {
                    subtree,
                    generation,
                    tree_type: self.session.kind_of(&merk.tree_type),
                    root,
                    unreached: marked || marking || self.session.marked_by_pages(generation),
                });
            }
        }
        if let Some(subtree) = no_entry {
            let before = Arc::clone(&state.view);
            *state = State::fresh(before, count);
            Counts::add(&self.session.refused_with_no_host);
            return Err(WriterError::Group(format!(
                "a node is written into the Merk under {subtree:?}, which no element hosts, \
                 behind its hand-over: its root hangs from its entry among the namespaces, \
                 which the pages do not keep for a later commit"
            )));
        }
        let State {
            view: before,
            mut own,
            flat,
            keys,
            subtrees,
            took,
            unreached,
            mut laid,
            ..
        } = std::mem::take(&mut *state);
        // From here on a refusal leaves the transaction empty: nothing
        // of it is put back.
        state.as_entered.clear();
        // The records that say what their nodes host now are the
        // layer's from this commit on, each noted under its key.
        for now in &hosting {
            own.put(now.node, Entry::Record(Arc::clone(&now.record)));
            own.note(now.merk, now.record.key.as_slice(), Some(now.node));
        }
        // The records of a Merk that the transaction entered where a
        // commit has entered one since are written into that one: under
        // the generation that stands, and not the one they were made
        // under.
        let mut roots = subtrees.roots;
        for (_, from, to) in &merged {
            own.renote(*from, *to);
            if let Some(root) = roots.remove(from) {
                roots.insert(*to, root);
            }
        }
        let now = |merk: Generation| {
            let merged = merged.iter().find(|(_, from, _)| *from == merk);
            merged.map_or(merk, |(.., to)| *to)
        };
        // The tree type of a Merk that the transaction stated anew, as
        // the one byte that a record of the log states. The log says
        // the tree type of a Merk in the whole record of its host, and
        // an open has the log and the pages: the record that names
        // such a Merk is stated whole, with this type.
        let stated_anew = |generation: Generation| -> Option<u8> {
            if !says_anew {
                return None;
            }
            let of = |(_, merk): &&(Subtree, Arc<Standing>)| now(merk.generation) == generation;
            let merk = anew.iter().find(of);
            merk.map(|(_, merk)| self.session.kind_of(&merk.tree_type))
        };
        // The byte that a whole record states of the tree type of a
        // Merk that it names, where the record or its cell says
        // `stated`. To a log a commit says the type of a Merk that it
        // enters or that its transaction stated anew. Of any other it
        // says nothing: the record of a host may name a Merk with the
        // type that it was entered with, which a statement anew behind
        // that left standing in the record, and an open reads the
        // last type that the log states.
        let kind = |generation: Generation, stated: u8| -> u8 {
            if !says_anew {
                return stated;
            }
            match stated_anew(generation) {
                Some(kind) => kind,
                None if entered.contains(&generation) && now(generation) == generation => stated,
                None => 0,
            }
        };
        let unreached: Vec<Generation> = unreached.into_iter().map(now).collect();
        let mut page_roots: BTreeMap<Generation, _> = (subtrees.page_roots.into_iter())
            .map(|(merk, kept)| (now(merk), kept))
            .collect();
        for (merk, _) in &mut laid {
            *merk = now(*merk);
        }
        // What the transaction wrote into a Merk that stands no more is
        // nothing that a reader reaches, and the group states none of
        // it: the view is not given it either.
        if !took.is_empty() {
            laid.retain(|(merk, identity)| {
                let stands = merks.iter().any(|(stood, _)| stood == merk);
                if !stands {
                    own.put_back(*identity, None);
                }
                stands
            });
            // A committed Merk whose nodes it took has no root from
            // this commit on, whatever a write before the drop stated
            // of it: a record that names the Merk still, at a place
            // where nothing hangs now, names a Merk with no root. The
            // drop record states the root that it was committed with.
            for gone in took.iter().flat_map(|took| &took.dropped) {
                roots.insert(gone.generation, None);
            }
        }
        for gone in &let_go_below {
            roots.insert(gone.generation, None);
        }
        // What the commit says of the root of a Merk, by its generation:
        // whether the transaction stated it, and its node. The record
        // of a host names the Merks it hosts and no root, and the group
        // states each with its root. The node is asked for a record
        // that is stated whole, and for no other.
        // A Merk that the commit is the first to mark is stated with its
        // mark, which the record of its host has not: that record is
        // stated whole as well.
        // A Merk that the pages alone mark is marked still: the
        // session keeps what they said of each Merk whose entry it
        // read, and a record names a Merk by a prefix that was asked.
        let marks = &before.subtrees.unreached;
        let marked = |generation: Generation| {
            unreached.contains(&generation)
                || (!marks.is_empty() && marks.get(&generation.get().to_be_bytes()).is_some())
                || self.session.marked_by_pages(generation)
        };
        let moved = |generation: Generation| {
            roots.contains_key(&generation)
                || stated_anew(generation).is_some()
                || (!planted(Fault::MarkLeavesTheHostInPart)
                    && unreached.contains(&generation)
                    && marks.get(&generation.get().to_be_bytes()).is_none())
        };
        // The roots that this commit names by a node of the pages which
        // nothing notes: kept from here on, so that a host which is
        // stated whole again names the root of a Merk that its
        // transaction did not write into.
        let named_first: RefCell<Vec<(Generation, Key, Identity)>> = RefCell::default();
        // Over pages that are made of the group, a root that nothing
        // notes is read from them: the group states the root of every
        // Merk that a record names, and one that it left to the pages
        // would be stated as none. What such a read fails with fails
        // the commit.
        let unread: RefCell<Option<WriterError>> = RefCell::default();
        let failed = |error: WriterError| {
            unread.borrow_mut().get_or_insert(error);
            None
        };
        let root_in_pages = |subtree: Subtree, key: &[u8]| {
            let pages = before.under.pages()?;
            match Base::find(&**pages, subtree, key) {
                Ok(Some((identity, record))) => Some((identity, of_root(record.cell))),
                Ok(None) => failed(WriterError::Group(format!(
                    "the root of the Merk under {subtree:?} is no node of the pages"
                ))),
                Err(error) => failed(WriterError::Base(error)),
            }
        };
        let rooted_in_pages = |subtree: Subtree, generation: Generation| {
            let pages = before.under.pages()?;
            match Base::entry(&**pages, subtree) {
                Ok(entry) => {
                    let merk = entry.and_then(|entry| entry.merk);
                    let merk = merk.filter(|merk| merk.generation == generation);
                    let root = merk.and_then(|merk| merk.root);
                    root.map(|root| (root.identity, of_root(root.place)))
                }
                Err(error) => failed(WriterError::Base(error)),
            }
        };
        // The Merk that a record names, as the transaction or else its
        // view holds it. A record names a Merk by the prefix that it
        // stood under when the record was stated, and a move rewrites
        // no record: where the Merk of that generation stands under
        // the prefix no more, it is the one that stands elsewhere by
        // its generation. `Err` where neither holds anything under the
        // prefix, and nothing of the generation.
        let standing_named = |named: &HostedMerk| -> Result<Option<Arc<Standing>>, ()> {
            let subtree = Subtree::new(named.subtree);
            let own = subtrees.stands.get(&subtree);
            let own = own.and_then(|own| own.merk.as_ref());
            let there = match (own, before.subtrees.stands.get(subtree.as_bytes())) {
                (Some(own), _) => Ok(Some(Arc::clone(own))),
                (None, Some(stands)) => Ok(stands.clone()),
                (None, None) => Err(()),
            };
            let of_it = |merk: &&Arc<Standing>| merk.generation == named.generation;
            if matches!(&there, Ok(Some(merk)) if of_it(&merk))
                || planted(Fault::RootByThePrefixOfTheRecord)
            {
                return there;
            }
            let own = subtrees.stands.values().filter_map(|own| own.merk.as_ref());
            let committed = (before.subtrees.stands)
                .range(std::ops::Bound::Unbounded, false)
                .filter_map(|(_, merk)| merk.as_ref());
            match own.chain(committed).find(of_it) {
                Some(merk) => Ok(Some(Arc::clone(merk))),
                None => there,
            }
        };
        let rooted = |named: &HostedMerk| -> Option<(Identity, Option<Place>)> {
            let generation = named.generation;
            let bytes = generation.get().to_be_bytes();
            let written =
                (under_hosts.binary_search_by_key(&generation, |(_, merk)| merk.generation)).ok();
            let cached;
            // The key of the root: what a write stated, the
            // transaction's before a commit's. Where none did, a Merk
            // that an entry entered has no node, and a Merk of the
            // pages has the root that it was entered with: of a Merk
            // that the transaction wrote into, else of the one that the
            // session holds under the prefix which the record names.
            let key = match roots.get(&generation) {
                Some(root) => root.as_ref()?,
                None => match before.subtrees.roots.get(&bytes) {
                    Some(root) => root.as_ref()?,
                    None if named.tree_type.is_some() => return None,
                    None => {
                        let entered = match written {
                            Some(at) => &under_hosts[at].1,
                            None => {
                                // What stands for the view, else what
                                // the pages hold under the prefix.
                                let subtree = Subtree::new(named.subtree);
                                cached = match standing_named(named) {
                                    Ok(stands) => stands?,
                                    Err(()) => match (self.session).asked(subtree, before.epoch) {
                                        Some(cached) => cached?,
                                        None => return rooted_in_pages(subtree, generation),
                                    },
                                };
                                &cached
                            }
                        };
                        if entered.generation != generation || entered.pages.is_none() {
                            return None;
                        }
                        entered.root.as_ref()?
                    }
                },
            };
            // Its node: what is noted under the key, which a node of
            // the pages that keeps its value is not; else the node that
            // was kept for the key; else the node that the transaction
            // wrote under the key, which is kept from here on.
            let noted =
                (own.noted(generation, key)).or_else(|| before.nodes.noted(generation, key));
            if let Some(noted) = noted {
                return noted.map(|identity| (identity, None));
            }
            let kept = (page_roots.get(&generation))
                .or_else(|| before.subtrees.page_roots.get(&bytes))
                .filter(|(kept, ..)| kept == key);
            if let Some((_, identity, place)) = kept {
                return Some((*identity, of_root(*place)));
            }
            let wrote = written.and_then(|at| {
                let unit = Unit::data(under_hosts[at].0);
                keys.get(&unit).and_then(|wrote| wrote.get(&**key))
            });
            let Some(wrote) = wrote else {
                // The prefix under which the pages have the Merk: its
                // own, or the one a move brought it from.
                let in_pages = match written {
                    Some(at) => under_hosts[at].1.pages,
                    None => match standing_named(named) {
                        Ok(stands) => stands.and_then(|merk| merk.pages),
                        Err(()) => Some(Subtree::new(named.subtree)),
                    },
                };
                return in_pages.and_then(|pages| root_in_pages(pages, key));
            };
            let Held::Node { identity, .. } = wrote.newest else {
                return None;
            };
            (named_first.borrow_mut()).push((generation, key.clone(), identity));
            Some((identity, None))
        };
        // The commit is stated as its group before anything of it is
        // published: one that cannot be stated publishes nothing.
        {
            let mut stated = (self.session.group.lock()).unwrap_or_else(PoisonError::into_inner);
            let (out, rows_left_out) = &mut *stated;
            out.clear();
            // A move and a clear write rows of the flat tree that the
            // group does not state, and neither does it state the root
            // of a Merk under a host that names none.
            *rows_left_out = hosts_left_out
                || took
                    .iter()
                    .any(|took| took.moved || !took.cleared.is_empty());
            // Pages are made of the groups of the commits over them. A
            // group that is stated in part is made whole where it is
            // handed over (`Session::hand_over`): the hosts that name
            // none are kept for it here, and a move and a clear are
            // found there by what stands under their prefixes.
            let mut owed: Vec<Subtree> = Vec::new();
            if hosts_left_out {
                owed.append(&mut stated_hosted);
            }
            // A record that the commit made of a node, to say what the
            // node hosts, is an entry of the Merk of that node: the
            // hand-over holds it to the root of the group as it holds
            // any Merk of which a commit stated a node and nothing of
            // the host.
            owed.extend(hosting.iter().map(|now| now.subtree));
            // A Merk that the transaction stated anew has its tree type
            // and its place in the record of its host, and the group
            // says neither of a Merk that the pages have: the hand-over
            // names it there as it stands.
            if !planted(Fault::StatedAnewUnnamed) {
                let hosted = anew.iter().filter(|(_, merk)| merk.host.is_some());
                owed.extend(hosted.map(|(subtree, _)| *subtree));
            }
            // A group reaches the root of a Merk through the node that
            // hosts the Merk. A commit that states a node of a Merk
            // states that host too, but for one whose change sets
            // leave the hashes of the Merk as they were: the host is
            // put as it is then, or not at all. Over pages the
            // hand-over states such a host as its page has it.
            if before.under.pages().is_some() && !planted(Fault::HostLeftOutUnowed) {
                let states = |identity: Identity| match own.get(identity) {
                    Some(Entry::Record(record) | Entry::Hashes(record)) => {
                        !group::left_out(record, &moved)
                    }
                    Some(Entry::Removed(_)) | None => false,
                };
                let left_out = |merk: &Standing| {
                    let Some(host) = &merk.host else {
                        return false;
                    };
                    let wrote = keys.get(&Unit::data(host.subtree));
                    let wrote = wrote.and_then(|wrote| wrote.get(&*host.key));
                    match wrote.map(|wrote| &wrote.newest) {
                        Some(Held::Node { identity, .. }) => !states(*identity),
                        _ => true,
                    }
                };
                let mut hosts = under_hosts.iter().filter(|(_, merk)| left_out(merk));
                let mut hosts = hosts.by_ref().peekable();
                if hosts.peek().is_some() {
                    let stated: BTreeSet<Generation> = (laid.iter())
                        .filter(|(_, identity)| states(*identity))
                        .map(|(merk, _)| *merk)
                        .collect();
                    let unreached =
                        hosts.filter(|(_, merk)| stated.contains(&now(merk.generation)));
                    owed.extend(unreached.map(|(subtree, _)| *subtree));
                }
            }
            // The Merks that this commit touched are what the next
            // hand-over goes over: those it wrote a key under, those it
            // entered, took or stated anew, and those of the nodes
            // that host a Merk it wrote, which its group may bring.
            let touched: Vec<Subtree> = {
                let wrote = under.iter().map(|wrote| wrote.subtree);
                let stood = subtrees.stands.keys().copied();
                let hosts = under_hosts.iter();
                let hosts = hosts.filter_map(|(_, merk)| Some(merk.host.as_ref()?.subtree));
                let taken = took
                    .iter()
                    .flat_map(|took| took.prefixes.iter().chain(&took.cleared));
                let anew = anew.iter().map(|(subtree, _)| *subtree);
                let let_go = let_go.iter().map(|(subtree, _)| *subtree);
                let touched = wrote.chain(stood).chain(hosts);
                let hosting = hosting.iter().map(|now| now.subtree);
                let below = let_go_below.iter().map(|gone| gone.subtree);
                (touched.chain(taken.copied()).chain(anew))
                    .chain(let_go)
                    .chain(hosting)
                    .chain(below)
                    .collect()
            };
            let dropped: Vec<&Dropped> = (took.iter())
                .flat_map(|took| &took.dropped)
                .chain(&let_go_below)
                .collect();
            // What the cell of a node hosts, for a whole record whose
            // entry keeps it: each Merk with the root that this commit
            // states of it, else the root that the cell has.
            let below = before.under.pages();
            let cell = |identity: Identity, at: Place| {
                let pages = below?;
                Counts::add(&self.session.counts().cells_asked);
                let known = match Below::hosted(&**pages, identity, at) {
                    Ok(known) => known,
                    Err(error) => {
                        unread.borrow_mut().get_or_insert(WriterError::Base(error));
                        return None;
                    }
                };
                let stated = |known: &lignin_tree::layer::HostedBelow| {
                    let generation = known.generation;
                    let written =
                        (under_hosts.iter()).find(|(_, merk)| merk.generation == generation);
                    // The root that the cell has is the root of the
                    // Merk while no commit stated another since the
                    // pages were made: this one, or one that the view
                    // is of. The Merk is then asked under its prefix:
                    // the one it is written under, else the one that
                    // the view has it under.
                    let bytes = generation.get().to_be_bytes();
                    let since = !planted(Fault::RootOfTheCellStated)
                        && (roots.contains_key(&generation)
                            || before.subtrees.roots.get(&bytes).is_some());
                    let under = match (since, written) {
                        (false, _) => None,
                        (true, Some((subtree, _))) => Some(*subtree),
                        (true, None) => {
                            let stands = &before.subtrees.stands;
                            let mut stands = stands.range(std::ops::Bound::Unbounded, false);
                            stands.find_map(|(prefix, merk)| {
                                let prefix = <[u8; 32]>::try_from(prefix).ok()?;
                                let named = merk.as_ref()?.generation == generation;
                                named.then_some(Subtree::new(prefix))
                            })
                        }
                    };
                    let root = match under {
                        Some(subtree) => rooted(&HostedMerk {
                            subtree: *subtree.as_bytes(),
                            generation,
                            tree_type: None,
                        }),
                        None => known.root.map(|root| (root.identity, root.at)),
                    };
                    lignin_format::v2::log::LogMerk {
                        tree_type: known.tree_type,
                        generation,
                        root,
                        unlinked: known.unlinked || marked(generation),
                    }
                };
                Some(known.iter().map(stated).collect())
            };
            let under_no_tree = std::cell::Cell::new(false);
            let named_by_a_host: RefCell<Vec<Generation>> = RefCell::default();
            let named_alone = std::cell::Cell::new(false);
            // The nodes that the group states with a record, each with
            // the generation of its Merk, and the nodes that those
            // records link.
            let stays: RefCell<Vec<(Generation, Identity)>> = RefCell::default();
            let links: RefCell<Vec<Identity>> = RefCell::default();
            // The nodes that the commit brings on the way to a node
            // which nothing of the log leads to: none until the group
            // was stated once.
            let way: RefCell<Vec<group::Brought>> = RefCell::default();
            // The nodes that the group states as removed, each with the
            // generation of its Merk and its key.
            let removed: RefCell<Vec<(Generation, Identity, Key)>> = RefCell::default();
            // The Merk of the record that the group states last, and a
            // Merk that such a record names while another node hosts
            // it.
            let stating: std::cell::Cell<Option<Generation>> = std::cell::Cell::new(None);
            let second_host: std::cell::Cell<Option<Generation>> = std::cell::Cell::new(None);
            let stated = group::Commit {
                version: before.version + 1,
                counter: self.session.source.given(),
                before: &before.nodes,
                pages: before.covered,
                own: &own,
                laid: &laid,
                merks: &merks,
                flat: &flat,
                flat_under: &flat_under,
                unhosted: &unhosted,
                dropped: &dropped,
                moved: &moved,
                rooted: &rooted,
                marked: &marked,
                brought: &brought,
                way: &way,
                kind: &kind,
                places: &|value| self.session.places_of(value),
                under_no_tree: &|| {
                    under_no_tree.set(true);
                    Counts::add(&self.session.named_under_no_tree);
                },
                named: &|merk| named_by_a_host.borrow_mut().push(merk),
                alone: &|| named_alone.set(true),
                whole: &|node| whole_hosts.contains(&node),
                gone: &|merk, node, key| {
                    removed.borrow_mut().push((merk, node, Key::new(key)));
                },
                // A Merk is hosted by one node: the node that the
                // transaction, or else its view, has as the host of the
                // Merk is the one whose record names it. Of a Merk of
                // the pages that neither holds, it is the host that the
                // pages of the view answered for the prefix.
                hosts: &|record, named| {
                    let standing = match standing_named(named) {
                        Ok(Some(standing)) => standing,
                        Ok(None) => return,
                        Err(()) => {
                            let subtree = Subtree::new(named.subtree);
                            let of_pages = self.session.asked(subtree, before.epoch);
                            match of_pages.flatten() {
                                Some(merk) if merk.generation == named.generation => merk,
                                _ => return,
                            }
                        }
                    };
                    let Some(host) = &standing.host else {
                        return;
                    };
                    let own = subtrees.stands.get(&host.subtree);
                    let above = match own.and_then(|own| own.merk.as_ref()) {
                        Some(merk) => Some(now(merk.generation)),
                        None => match before.subtrees.stands.get(host.subtree.as_bytes()) {
                            Some(stands) => stands.as_ref().map(|merk| merk.generation),
                            None => {
                                let cached = self.session.asked(host.subtree, before.epoch);
                                cached.flatten().map(|merk| merk.generation)
                            }
                        },
                    };
                    if *host.key != *record.key.as_slice() || above != stating.get() {
                        second_host.set(Some(named.generation));
                    }
                },
                stays: &|merk, node, record| {
                    stating.set(Some(merk));
                    stays.borrow_mut().push((merk, node));
                    let below = [&record.left, &record.right].into_iter().flatten();
                    (links.borrow_mut()).extend(below.filter_map(|link| link.child));
                },
                twice: &|| Counts::add(&self.session.refused_stated_twice),
                cell: &cell,
            };
            let encoded = group::encode(&stated, out);
            let encoded = match unread.borrow_mut().take() {
                Some(error) => Err(error),
                None => encoded,
            };
            let mut len = match encoded {
                Ok(len) => len,
                Err(error) => {
                    out.clear();
                    *state = State::fresh(Arc::clone(&before), count);
                    return Err(error);
                }
            };
            // A log takes a commit whose group says all of it, in the
            // form that the pages of a store keep: whoever opens the
            // store has the log and the pages, and nothing of what this
            // session holds beside them. Any other commit is refused
            // here, with nothing appended, kept or published.
            if self.session.log.is_some() && !planted(Fault::UnloggedToTheLog) {
                // A Merk that the transaction marked is one in which a
                // batch of it may have left a record that no node
                // links: whether it did is asked of what the commit
                // states of the Merk (`loose`).
                let stood = |generation: Generation| -> Option<Arc<Standing>> {
                    let hosted = &under_hosts;
                    let at = hosted.binary_search_by_key(&generation, |(_, merk)| merk.generation);
                    if let Ok(at) = at {
                        return Some(Arc::clone(&hosted[at].1));
                    }
                    let mut own = subtrees.stands.values().filter_map(|own| own.merk.as_ref());
                    if let Some(merk) = own.find(|merk| merk.generation == generation) {
                        return Some(Arc::clone(merk));
                    }
                    let base = self.session.base?;
                    let committed = match before.subtrees.stands.get(base.as_bytes()) {
                        Some(stands) => stands.clone(),
                        None => self.session.asked(base, before.epoch).flatten(),
                    };
                    committed.filter(|merk| merk.generation == generation)
                };
                let leaves = |generation: Generation| -> Result<bool, String> {
                    // A Merk that the commit takes leaves with every
                    // record under its root, and the group states none
                    // of what the transaction wrote into it.
                    if dropped.iter().any(|gone| gone.generation == generation) {
                        return Ok(false);
                    }
                    let bytes = generation.get().to_be_bytes();
                    // The root that the commit found: what a commit
                    // before stated, else what the pages have. `None`
                    // where neither is known.
                    let found: Option<Option<Key>> = match before.subtrees.roots.get(&bytes) {
                        Some(root) => Some(root.clone()),
                        None => stood(generation).map(|merk| match merk.pages {
                            Some(_) => merk.root.clone(),
                            None => None,
                        }),
                    };
                    let (root, found) = match (roots.get(&generation), found) {
                        (Some(stated), Some(found)) => (stated.clone(), found),
                        // Another root may be stated, and the one
                        // before is not known.
                        (Some(_), None) => return Ok(true),
                        (None, found) => {
                            let found = found.flatten();
                            (found.clone(), found)
                        }
                    };
                    let stated = laid.iter().filter(|(merk, _)| *merk == generation);
                    let stated = stated.filter_map(|(_, node)| Some((*node, own.get(*node)?)));
                    let pages = before.under.pages();
                    let nodes =
                        loose::nodes(stated, &|node| before.nodes.get(node).cloned(), &|at| {
                            match pages {
                                Some(pages) => Base::at(&**pages, at),
                                None => Ok(None),
                            }
                        })?;
                    let left = loose::first(&nodes, root.as_deref(), found.as_deref());
                    Ok(left.is_some())
                };
                let mut unlinked = false;
                for generation in &unreached {
                    match leaves(*generation) {
                        Ok(leaves) => unlinked |= leaves && !planted(Fault::UnlinkedToTheLog),
                        Err(why) => {
                            out.clear();
                            *state = State::fresh(Arc::clone(&before), count);
                            return Err(WriterError::Base(why));
                        }
                    }
                }
                // A node that the group states and that is not the
                // root of its Merk is one that a record of the log
                // links: of this group, or of a commit that no
                // hand-over has made pages of. An open reaches a node
                // from the root of its Merk through the records of the
                // log, and through none that the pages alone hold. A
                // commit that brings the host of a Merk states the
                // record of the host ([`Self::tie`]), and one whose
                // value changes with no hash states its node alone.
                //
                // A link that a later record of the log took back stays
                // in the session's set. No change set of a Merk comes
                // to use it: the record that lets go of a child is
                // stated with the child removed, or with the record
                // that links the child from then on. And no tie does:
                // it brings the host of a Merk, which the record over
                // it links for as long as the host is a node.
                //
                // The Merk of the generation `merk` as it stands for
                // the commit, where it is known by the generation
                // alone, else under the prefix `under`.
                let standing_of = |merk: Generation, under: Option<Subtree>| {
                    stood(merk).or_else(|| {
                        let prefix = under?;
                        let committed = match before.subtrees.stands.get(prefix.as_bytes()) {
                            Some(stands) => stands.clone(),
                            None => self.session.asked(prefix, before.epoch).flatten(),
                        };
                        committed.filter(|standing| standing.generation == merk)
                    })
                };
                // The key of the root of a Merk as the commit leaves
                // it: what it states, else what a commit before stated,
                // else what the pages have.
                let root_of = |merk: Generation, under: Option<Subtree>| -> Option<Key> {
                    if let Some(stated) = roots.get(&merk) {
                        return stated.clone();
                    }
                    if let Some(root) = before.subtrees.roots.get(&merk.get().to_be_bytes()) {
                        return root.clone();
                    }
                    let standing = standing_of(merk, under)?;
                    match standing.pages {
                        Some(_) => standing.root.clone(),
                        None => None,
                    }
                };
                // The nodes that the group states as it is stated now
                // and that nothing leads to.
                let unled = || -> Vec<(Generation, Identity)> {
                    let now: BTreeSet<Identity> = links.borrow().iter().copied().collect();
                    let kept = self.session.linked();
                    let way = way.borrow();
                    let is_root = |merk: Generation, node: Identity| -> bool {
                        let mut hosts = brought.iter().chain(way.iter());
                        let host = hosts.find(|host| host.identity == node);
                        let (key, under) = match (host, own.get(node)) {
                            (Some(host), _) => (&host.record.key, Some(host.under)),
                            (None, Some(Entry::Record(record) | Entry::Hashes(record))) => {
                                (&record.key, None)
                            }
                            (None, Some(Entry::Removed(_)) | None) => return false,
                        };
                        root_of(merk, under).is_some_and(|root| root == *key)
                    };
                    let stays = stays.borrow();
                    let unled = stays.iter().filter(|(merk, node)| {
                        !now.contains(node) && !kept.contains(node) && !is_root(*merk, *node)
                    });
                    unled.copied().collect()
                };
                // The newest record of a node: the transaction's, else
                // the layer's, else that of its page, which is read in
                // the Merk whose pages are under `in_pages`.
                let newest = |in_pages: Option<Subtree>, at: Handle, key: &[u8]| {
                    let entry = own.get(at.identity);
                    match entry.or_else(|| before.nodes.get(at.identity)) {
                        Some(Entry::Record(record) | Entry::Hashes(record)) => {
                            return Ok::<_, String>(Some(Arc::clone(record)));
                        }
                        Some(Entry::Removed(_)) => return Ok(None),
                        None => {}
                    }
                    let (Some(pages), Some(in_pages)) = (before.under.pages(), in_pages) else {
                        return Ok(None);
                    };
                    let read = match at.place {
                        Some(_) => Base::node(&**pages, in_pages, key, at)?,
                        None => None,
                    };
                    Ok(match read {
                        Some(record) => Some(Arc::new(record)),
                        None => match Base::find(&**pages, in_pages, key)? {
                            Some((found, record)) if found == at.identity => Some(Arc::new(record)),
                            Some(_) | None => None,
                        },
                    })
                };
                // The node of the root of a Merk as the commit leaves
                // it, by the prefix and the generation of the Merk.
                let root_node = &rooted;
                // The prefix that the Merk of the generation `merk`
                // stands under, of which the transaction wrote a node,
                // with what the log names the Merk as.
                let stands_under = |merk: &Generation| -> Option<(Subtree, group::Kind)> {
                    let (_, kind) = merks.iter().find(|(known, _)| known == merk)?;
                    let under = match kind {
                        group::Kind::Base => self.session.base,
                        group::Kind::Unhosted(subtree) => Some(*subtree),
                        group::Kind::Hosted => {
                            let written =
                                under_hosts.binary_search_by_key(merk, |(_, merk)| merk.generation);
                            written.ok().map(|at| under_hosts[at].0)
                        }
                    };
                    Some((under?, *kind))
                };
                let mut no_way = match planted(Fault::NoWayToTheLog) {
                    true => Vec::new(),
                    false => unled(),
                };
                // The way. Of each such node the commit brings the
                // record over it, as it is committed and with nothing
                // of it changed, and the record over that one, up to a
                // node that a record of the log links or to the root of
                // the Merk: the tree is walked from its root to the
                // key of the node, through the entries of the
                // transaction, then those of the layer, then the pages.
                // The group is stated once more with them. A node that
                // this walk does not come to is under no key of its
                // tree: nothing is brought for it, and the commit is
                // refused.
                let brings = !no_way.is_empty()
                    && !planted(Fault::WayNotBroughtToTheLog)
                    && before.under.pages().is_some();
                if brings {
                    let mut found: Vec<group::Brought> = Vec::new();
                    let mut lost: Option<String> = None;
                    {
                        let now: BTreeSet<Identity> = links.borrow().iter().copied().collect();
                        let kept = self.session.linked();
                        // The nodes from the root of the Merk down to
                        // the one over `node`, where the tree has
                        // `node` under `key`.
                        let over = |merk: Generation, under: Subtree, node: Identity, key: &Key| {
                            let none = Ok::<_, String>(Vec::new());
                            let Some(root_key) = root_of(merk, Some(under)) else {
                                return none;
                            };
                            let named = HostedMerk {
                                subtree: *under.as_bytes(),
                                generation: merk,
                                tree_type: None,
                            };
                            let Some((root, place)) = rooted(&named) else {
                                return none;
                            };
                            let standing = standing_of(merk, Some(under));
                            let in_pages = standing.and_then(|standing| standing.pages);
                            let mut path: Vec<(Identity, Arc<Record>)> = Vec::new();
                            let root = Handle {
                                identity: root,
                                place,
                            };
                            let mut at = (root, root_key);
                            // A tree of this height holds more nodes
                            // than identities are given.
                            while path.len() < 128 {
                                let (handle, at_key) = at;
                                let Some(record) = newest(in_pages, handle, &at_key)? else {
                                    return none;
                                };
                                let link = match key.as_slice().cmp(record.key.as_slice()) {
                                    std::cmp::Ordering::Equal => {
                                        return match handle.identity == node {
                                            true => Ok(path),
                                            false => none,
                                        };
                                    }
                                    std::cmp::Ordering::Less => record.left.clone(),
                                    std::cmp::Ordering::Greater => record.right.clone(),
                                };
                                path.push((handle.identity, record));
                                let Some(link) = link else {
                                    return none;
                                };
                                let Some(child) = link.child else {
                                    return none;
                                };
                                let child = Handle {
                                    identity: child,
                                    place: link.hint,
                                };
                                at = (child, link.key);
                            }
                            none
                        };
                        let stated: BTreeSet<Identity> =
                            stays.borrow().iter().map(|(_, node)| *node).collect();
                        for (merk, node) in &no_way {
                            let host = brought.iter().find(|host| host.identity == *node);
                            let of = match (host, own.get(*node)) {
                                (Some(host), _) => {
                                    Some((host.record.key.clone(), host.under, host.kind))
                                }
                                (None, Some(Entry::Record(record) | Entry::Hashes(record))) => {
                                    let stands = stands_under(merk);
                                    stands.map(|(under, kind)| (record.key.clone(), under, kind))
                                }
                                (None, Some(Entry::Removed(_)) | None) => None,
                            };
                            let Some((key, under, kind)) = of else {
                                continue;
                            };
                            let path = match over(*merk, under, *node, &key) {
                                Ok(path) => path,
                                Err(why) => {
                                    lost = Some(why);
                                    break;
                                }
                            };
                            for (identity, record) in path.into_iter().rev() {
                                let known = |known: &group::Brought| known.identity == identity;
                                if stated.contains(&identity) || found.iter().any(known) {
                                    break;
                                }
                                found.push(group::Brought {
                                    merk: *merk,
                                    kind,
                                    under,
                                    identity,
                                    record: Arc::new(Record {
                                        changed: Changed::WHOLE,
                                        ..Record::clone(&record)
                                    }),
                                });
                                if now.contains(&identity) || kept.contains(&identity) {
                                    break;
                                }
                            }
                        }
                    }
                    let lost = match (unread.borrow_mut().take(), lost) {
                        (Some(error), _) => Some(error),
                        (None, lost) => lost.map(WriterError::Base),
                    };
                    if let Some(error) = lost {
                        out.clear();
                        *state = State::fresh(Arc::clone(&before), count);
                        return Err(error);
                    }
                    if !found.is_empty() {
                        way.borrow_mut().extend(found);
                        stays.borrow_mut().clear();
                        links.borrow_mut().clear();
                        removed.borrow_mut().clear();
                        named_by_a_host.borrow_mut().clear();
                        out.clear();
                        let again = group::encode(&stated, out);
                        let again = match unread.borrow_mut().take() {
                            Some(error) => Err(error),
                            None => again,
                        };
                        len = match again {
                            Ok(len) => len,
                            Err(error) => {
                                out.clear();
                                *state = State::fresh(Arc::clone(&before), count);
                                return Err(error);
                            }
                        };
                        no_way = unled();
                    }
                }
                let no_way = !no_way.is_empty();
                let based = |subtree: Subtree| self.session.base == Some(subtree);
                // The entry of a namespace that no element hosts, with
                // no root and no mark, is all that is taken of one: it
                // is entered and holds flat records.
                let rooted = |merk: &group::Unhosted| {
                    !based(merk.subtree) && (merk.root.is_some() || merk.unreached)
                };
                let why = if took
                    .iter()
                    .any(|took| took.moved || !took.cleared.is_empty())
                {
                    Some(Unlogged::Rows)
                } else if hosts_left_out && !planted(Fault::HostInPartToTheLog) && {
                    // The commit found no record to state a host in.
                    // Over pages that are made of the commits it makes
                    // one of the host's page all the same, so the group
                    // is asked: each Merk whose root or mark the
                    // transaction stated is named by a whole record.
                    let named = named_by_a_host.borrow();
                    let unnamed =
                        |of: &[Generation; 2]| of.iter().all(|merk| !named.contains(merk));
                    stated_of.iter().any(unnamed)
                } {
                    Some(Unlogged::Host)
                } else if unlinked {
                    Some(Unlogged::Unlinked)
                } else if under_no_tree.get() {
                    Some(Unlogged::UnderNoTree)
                } else if named_alone.get()
                    || stated.unhosted.iter().any(rooted)
                    || dropped.iter().any(|merk| !merk.hosted)
                {
                    Some(Unlogged::Unhosted)
                } else if no_way {
                    Some(Unlogged::NoWay)
                } else {
                    None
                };
                if let Some(why) = why {
                    out.clear();
                    *state = State::fresh(Arc::clone(&before), count);
                    let at = Unlogged::ALL.iter().position(|known| *known == why);
                    Counts::add(&self.session.counts().unlogged[at.unwrap_or(0)]);
                    return Err(WriterError::Unlogged(why));
                }
                // What no Merk stages. A change set that removes a node
                // states the record that named it, which names it no
                // more, and a Merk hangs under one node. No pages are
                // made of a group that is otherwise, by a hand-over or
                // by an open, so its commit is refused here, with
                // nothing appended.
                //
                // Whether a record names a node that the commit removes
                // is asked by a walk from the root of its Merk to its
                // key, as the commit leaves the tree: the record that
                // named it lies on that way. A record that the group
                // states and that links the node names it on whichever
                // side the link is, where the walk by the key does not
                // come.
                let names = |merk: Generation, node: Identity, key: &Key| {
                    let gone = Ok::<_, String>(false);
                    if dropped.iter().any(|gone| gone.generation == merk) {
                        return gone;
                    }
                    let Some((under, _)) = stands_under(&merk) else {
                        return gone;
                    };
                    let Some(root_key) = root_of(merk, Some(under)) else {
                        return gone;
                    };
                    let named = HostedMerk {
                        subtree: *under.as_bytes(),
                        generation: merk,
                        tree_type: None,
                    };
                    let Some((root, place)) = root_node(&named) else {
                        return gone;
                    };
                    let standing = standing_of(merk, Some(under));
                    let in_pages = standing.and_then(|standing| standing.pages);
                    let root = Handle {
                        identity: root,
                        place,
                    };
                    let mut at = (root, root_key);
                    for _ in 0..128 {
                        let (handle, at_key) = at;
                        let Some(record) = newest(in_pages, handle, &at_key)? else {
                            return gone;
                        };
                        let link = match key.as_slice().cmp(record.key.as_slice()) {
                            std::cmp::Ordering::Equal => return gone,
                            std::cmp::Ordering::Less => record.left.clone(),
                            std::cmp::Ordering::Greater => record.right.clone(),
                        };
                        let Some((link, child)) =
                            link.and_then(|link| Some((link.clone(), link.child?)))
                        else {
                            return gone;
                        };
                        if child == node {
                            return Ok(true);
                        }
                        let child = Handle {
                            identity: child,
                            place: link.hint,
                        };
                        at = (child, link.key);
                    }
                    gone
                };
                if !planted(Fault::UnstagedToTheLog) {
                    let mut unstaged: Option<(&std::sync::atomic::AtomicU64, String)> = None;
                    let counts = self.session.counts();
                    let linked: BTreeSet<Identity> = match removed.borrow().is_empty() {
                        true => BTreeSet::new(),
                        false => {
                            let removed = removed.borrow();
                            let gone: BTreeSet<Identity> =
                                removed.iter().map(|(_, node, _)| *node).collect();
                            let links = links.borrow();
                            let named = links.iter().filter(|link| gone.contains(link));
                            named.copied().collect()
                        }
                    };
                    for (merk, node, key) in removed.borrow().iter() {
                        let stands = !dropped.iter().any(|gone| gone.generation == *merk);
                        let named = match stands && linked.contains(node) {
                            true => Ok(true),
                            false => names(*merk, *node, key),
                        };
                        match named {
                            Ok(false) => {}
                            Ok(true) => {
                                let why = format!(
                                    "the commit removes the node under the key {:02x?} of the \
                                     Merk of the {merk:?}, and leaves a record that names it",
                                    key.as_slice()
                                );
                                unstaged = Some((&counts.removed_and_named, why));
                                break;
                            }
                            Err(why) => {
                                out.clear();
                                *state = State::fresh(Arc::clone(&before), count);
                                return Err(WriterError::Base(why));
                            }
                        }
                    }
                    let lost = unread.borrow_mut().take();
                    if let Some(error) = lost {
                        out.clear();
                        *state = State::fresh(Arc::clone(&before), count);
                        return Err(error);
                    }
                    if let (None, Some(merk)) = (&unstaged, second_host.get()) {
                        let why = format!(
                            "the commit states a node as the host of the Merk of the {merk:?}, \
                             which another node hosts"
                        );
                        unstaged = Some((&counts.second_hosts, why));
                    }
                    if let Some((count_of, why)) = unstaged {
                        out.clear();
                        *state = State::fresh(Arc::clone(&before), count);
                        Counts::add(count_of);
                        return Err(WriterError::Group(why));
                    }
                }
            }
            // The group was made from what the pages of the view
            // answered. Where an ask of them failed while it was made,
            // some reader of the commit had no answer: nothing of the
            // group is appended.
            if let Some(why) = self.session.unread() {
                out.clear();
                *state = State::fresh(Arc::clone(&before), count);
                return Err(WriterError::Base(why.to_owned()));
            }
            // A session whose commits go to a log appends the group
            // before anything of the commit is kept or published: a
            // group that the log does not take leaves no commit.
            if let Some(log) = &self.session.log
                && let Err(why) = log(out)
            {
                out.clear();
                *state = State::fresh(Arc::clone(&before), count);
                return Err(WriterError::Log(why));
            }
            // The group is in the log: what its records link is what
            // an open reaches through them, until a hand-over makes
            // pages.
            if self.session.log.is_some() {
                self.session.linked().extend(links.take());
                // A way is counted where its group is in the log: a
                // commit that is refused behind it, or whose group the
                // log did not take, brought none.
                let brought = way.borrow().len() as u64;
                if brought > 0 {
                    let counts = self.session.counts();
                    Counts::add(&counts.ways);
                    (counts.ways_brought).fetch_add(brought, std::sync::atomic::Ordering::Relaxed);
                }
            }
            // The session keeps the group for the hand-over, with the
            // hosts that the hand-over owes and the Merks it goes over:
            // a commit that could not be stated leaves none of them.
            if before.under.pages().is_some() {
                // Each with the Merk that stands under the prefix for
                // this commit.
                let stands = |prefix: Subtree| -> Option<Generation> {
                    if let Some(own) = subtrees.stands.get(&prefix) {
                        return own.merk.as_ref().map(|merk| now(merk.generation));
                    }
                    match before.subtrees.stands.get(prefix.as_bytes()) {
                        Some(stands) => stands.as_ref().map(|merk| merk.generation),
                        None => {
                            let cached = self.session.asked(prefix, before.epoch).flatten();
                            cached.map(|merk| merk.generation)
                        }
                    }
                };
                let owed = owed.into_iter().map(|prefix| (prefix, stands(prefix)));
                self.session.owe_hosts(owed.collect());
                self.session.touch(touched.into_iter());
                (self.session).dropped_marked(dropped.iter().map(|gone| gone.generation));
                let mut outstanding =
                    (self.session.outstanding.lock()).unwrap_or_else(PoisonError::into_inner);
                outstanding.take(before.version + 1, out);
            }
            let counts = self.session.counts();
            Counts::add(&counts.groups);
            if *rows_left_out {
                Counts::add(&counts.groups_without_rows);
            }
            if hosts_left_out {
                Counts::add(&counts.groups_without_hosts);
            }
            (counts.group_bytes).fetch_add(len as u64, std::sync::atomic::Ordering::Relaxed);
        }
        for (merk, key, identity) in named_first.into_inner() {
            page_roots.insert(merk, (key, identity, None));
        }
        // The record keys the transaction wrote are the key set of its
        // commit (CF1), as they are, with what it took out as a whole
        // (CF5).
        let wrote = Arc::new(Wrote { keys, took, under });
        let view = self.session.publish(Arc::clone(&wrote), |view| {
            view.nodes.lay(own);
            fail_where_planted(Fault::CommitFailsInItsLay);
            for ((unit, key), value) in flat {
                if let Some(Some(merk)) = flat_under.get(&unit) {
                    view.flat.insert(&flat_key(unit.column, *merk, &key), value);
                }
            }
            // What the transaction entered under a prefix, or that it
            // dropped what was there, is what stands there from here
            // on. A Merk of its own that a commit entered beside it is
            // left as that commit entered it.
            // The view has what the commit made before it stated
            // anything, and what its statements were made from
            // ([`After`]).
            for (subtree, merk) in after.stands {
                view.subtrees.stands.insert(subtree.as_bytes(), merk);
            }
            for name in subtrees.gone {
                view.subtrees.gone.insert(&name.bytes(), ());
            }
            for (merk, root) in roots {
                (view.subtrees.roots).insert(&merk.get().to_be_bytes(), root);
            }
            for merk in unreached {
                (view.subtrees.unreached).insert(&merk.get().to_be_bytes(), ());
            }
            for (merk, kept) in page_roots {
                (view.subtrees.page_roots).insert(&merk.get().to_be_bytes(), kept);
            }
        });
        if unnamed_holding > 0 {
            (self.session.unnamed_holding).fetch_add(unnamed_holding, Ordering::Relaxed);
        }
        // In a debug build what the commits state is held to the view
        // after every commit.
        #[cfg(debug_assertions)]
        self.session.fold_on(&view);
        // The view the transaction read is let go of once the new one is
        // published: no commit and no reader waits for what that frees.
        drop(before);
        let version = view.version;
        *state = State::fresh(view, count);
        self.session.meet_others(&self.state, version, &wrote);
        Ok(Committed::Published(version))
    }

    /// Holds what the transaction did to subtrees against the
    /// committed state as it is now (`transactions.md` CV9a). Gives
    /// back, for each prefix under which a commit has entered a Merk
    /// beside an enter if absent of the transaction, the generation of
    /// the transaction's own Merk and that of the committed one, which
    /// takes the transaction's records.
    ///
    /// - Where a commit entered a subtree since the transaction entered
    ///   it as new, the commit is refused, as the enter is where the
    ///   subtree is entered when its batch is applied. An enter if
    ///   absent leaves the committed Merk as it is, where that has the
    ///   tree type and the host it stated, and is refused where it has
    ///   another. Both whatever the transaction did under the prefix
    ///   afterwards: a subtree that it entered and then dropped, or
    ///   whose Merk it cleared, is held to its enter all the same. The
    ///   enter is the first of its writes under the prefix, and each is
    ///   judged against the committed state as it is at the commit.
    /// - A Merk that an enter if absent made is held to its host: the
    ///   commit is refused where the Merk of the host has no node under
    ///   the host's key.
    /// - A subtree that a batch found not entered under a node, and
    ///   that a commit has entered under that node since, refuses the
    ///   commit. One that the transaction entered there itself after
    ///   it looked does not, and neither does one that it had taken
    ///   before it looked.
    fn settle(&self, state: &State) -> Result<Vec<(Subtree, Generation, Generation)>, WriterError> {
        let mut merged = Vec::new();
        for (subtree, held) in &state.subtrees.stands {
            let subtree = *subtree;
            match held.first.as_deref() {
                Some(First::New) if state.committed_stands(self.session, subtree) => {
                    return Err(WriterError::Batch(BatchError::Entered { subtree }));
                }
                Some(First::IfAbsent { tree_type, host }) => {
                    if let Some(committed) = state.committed_under(self.session, subtree) {
                        same(subtree, &committed, tree_type, host.clone())?;
                    }
                }
                Some(First::New) | None => {}
            }
            let Some(own) = held.merk.as_ref().filter(|own| state.stands(own, false)) else {
                continue;
            };
            let stood = state.stood(self.session, subtree)?;
            if let Some(committed) = &stood.committed {
                match own.if_absent {
                    true => same(subtree, committed, &own.tree_type, own.host.clone())?,
                    false => return Err(WriterError::Batch(BatchError::Entered { subtree })),
                }
                merged.push((subtree, own.generation, committed.generation));
            } else if own.if_absent
                && let Some(host) = &own.host
                && !self.host_stands(state, own, host)?
            {
                return Err(WriterError::Batch(BatchError::HostAbsent { subtree }));
            }
        }
        // A look is held against what is committed under its prefix,
        // and not against what the transaction entered there itself
        // after it looked: where its writes are laid out in their
        // order, the batch that looked comes before that enter.
        for look in &state.looks {
            let subtree = look.subtree;
            let Some(now) = state.committed_under(self.session, subtree) else {
                continue;
            };
            let under = now.host.as_ref();
            let hangs = under.is_some_and(|at| at.subtree == look.host && *at.key == *look.key);
            if hangs && look.over != Some(now.name) {
                return Err(WriterError::Batch(BatchError::EnteredSince { subtree }));
            }
        }
        // An enter if absent that found a committed subtree is held
        // against what is committed under the prefix now, as the enter
        // of a subtree that was absent is: where the Merk it found
        // stands no more and the transaction did not enter the subtree
        // itself in its place ([`Self::lay_found`]).
        for (subtree, was) in &state.found {
            let subtree = *subtree;
            if state.stands(was, true) || state.subtrees.stands.contains_key(&subtree) {
                continue;
            }
            match state.committed_under(self.session, subtree) {
                Some(now) => same(subtree, &now, &was.tree_type, was.host.clone())?,
                // It went with a Merk above it.
                None => return Err(WriterError::Batch(BatchError::HostAbsent { subtree })),
            }
        }
        Ok(merged)
    }

    /// Whether the Merk that `host` is in has a node under the host's
    /// key, for the transaction: its own newest write of the key, else
    /// what the layer notes under it, else the pages, which were asked
    /// when the subtree `entered` was entered.
    ///
    /// Where the transaction's newest write of the key is the removal
    /// of the node and it holds a flat record write under the key, put
    /// or removed, the key is answered as one that has the node: a
    /// flat record that is written under the key of a node takes the
    /// node, a key of the data column holds one record, and the
    /// subtree stays entered with what it holds. The date of a key
    /// does not say which write took the node, nor which of the two
    /// came first: a node that a change set of the transaction
    /// removed is answered so as well where the transaction wrote a
    /// flat record under the key, before the node was put or after it
    /// was removed. A node that a change set removed, under a key
    /// that the transaction wrote no flat record under, is not there.
    fn host_stands(
        &self,
        state: &State,
        entered: &Standing,
        host: &HostName,
    ) -> Result<bool, WriterError> {
        let unit = Unit::data(host.subtree);
        match state.newest(unit, &host.key) {
            Some(Held::Node { .. }) => return Ok(true),
            Some(Held::Removed) => {
                return Ok(state.flat.contains_key(&(unit, host.key.clone())));
            }
            Some(Held::Flat | Held::Before) | None => {}
        }
        let Some(under) = state.under(self.session, host.subtree)? else {
            return Ok(false);
        };
        Ok(match Self::noted_in(state, &under, &host.key) {
            Some(noted) => noted.is_some(),
            None => match (under.pages, state.view.under.pages()) {
                // The pages under the view are asked: a node that a
                // hand-over wrote into them is noted by no layer, and
                // what was asked at the enter is of the pages then.
                (Some(prefix), Some(pages)) => {
                    let found = Base::find(&**pages, prefix, &host.key);
                    found.map_err(WriterError::Base)?.is_some()
                }
                (in_pages, _) => in_pages.is_some() && entered.host_in_pages == Some(true),
            },
        })
    }

    /// Whether a node is under the key of `host` for the transaction,
    /// which wrote nothing under that key: what the layer notes under
    /// it in the Merk that stands under the host's prefix, else what
    /// the pages under the view have there. No node where nothing
    /// stands under the prefix.
    fn node_stays(&self, state: &State, host: &HostName) -> Result<bool, WriterError> {
        let Some(under) = state.under(self.session, host.subtree)? else {
            return Ok(false);
        };
        Ok(match Self::noted_in(state, &under, &host.key) {
            Some(noted) => noted.is_some(),
            None => match (under.pages, state.view.under.pages()) {
                (Some(prefix), Some(pages)) => {
                    let found = Base::find(&**pages, prefix, &host.key);
                    found.map_err(WriterError::Base)?.is_some()
                }
                _ => false,
            },
        })
    }

    /// Takes every write of the transaction back, with its savepoints,
    /// its undo scopes and its poison (`transactions.md` WT9). It is
    /// refused while a write scope is open, and through one (SC8).
    pub fn rollback(&self) -> Result<(), WriterError> {
        let mut state = self.lock();
        if self.who.id().is_some() || state.scopes.any_open() {
            return Err(WriterError::ScopesOpen);
        }
        // A transaction that reads one version has nothing to take
        // back, and stays at its version.
        if state.reads_one_version {
            return Ok(());
        }
        let count = state.count + 1;
        *state = State::fresh(self.session.view(), count);
        Ok(())
    }

    /// Tells the element that hosts the subtree under `subtree`, as a
    /// caller that opens the subtree by its path knows it: its Merk,
    /// its key there and the position of the subtree among those it
    /// hosts. A session that was given the namespaces of its pages
    /// reads what the pages hold of the subtree through the record of
    /// that element, and not through their directory
    /// ([`Session::with_namespaces`]). It says nothing of what the
    /// transaction or a commit made of the subtree, and is taken once,
    /// before the pages are asked. `host` is asked only where its
    /// answer would be taken, and with `None` nothing is told.
    ///
    /// The host is the caller's word: it has to be the element that a
    /// subtree under the prefix hangs from in the pages, and the
    /// directory is not asked whether it is, except in a build with
    /// debug assertions.
    ///
    /// Says whether the host was taken: a caller that knows the path
    /// tells the host of the Merk above next, since the first ask of a
    /// subtree asks the Merk that its host is in.
    pub fn tell_host(&self, subtree: Subtree, host: impl FnOnce() -> Option<HostName>) -> bool {
        let taken = self.session.tell(subtree, || {
            let host = host()?;
            // Where the transaction last found the node of the host by
            // its key: a place of a cell is one of the pages.
            let at = self.placed(host.subtree, &host.key);
            Some(ToldHost {
                host,
                at: at.filter(|at| !at.has_no_cell()),
                placed: true,
                own: None,
            })
        });
        self.asks_again_behind_a_late_host(subtree);
        taken
    }

    /// A caller that tells the host of `subtree` uses the subtree
    /// next. Where the session keeps a host of it that was told behind
    /// an ask by the prefix alone, the transaction lets go of what it
    /// keeps of the pages there: that use asks the session, which
    /// refuses it by name where the host names a Merk
    /// ([`WriterError::PrefixAlone`]).
    fn asks_again_behind_a_late_host(&self, subtree: Subtree) {
        if self.session.has_a_late_host(subtree) {
            self.lock().forget_what_the_pages_hold(subtree);
        }
    }

    /// Tells the session that the subtree under `subtree` is one that
    /// the element `host` hosts at the position it names or at a later
    /// one, as a caller knows it that opens a subtree beside the first
    /// of its element and cannot say which place it has
    /// ([`Self::tell_host`] where it can). The cell of the element then
    /// answers only where it names no root from that position on: with
    /// one there, the pages' directory is asked.
    ///
    /// With `own`, the subtree of the element's own path, pages that
    /// read the element find the place of the subtree from it at each
    /// ask, as they hold the element then
    /// ([`Base::hosted_beside`](super::Base::hosted_beside)), and no
    /// directory is asked.
    pub fn tell_host_from(
        &self,
        subtree: Subtree,
        own: Option<Subtree>,
        host: impl FnOnce() -> Option<HostName>,
    ) -> bool {
        let taken = self.session.tell(subtree, || {
            let host = host()?;
            let at = self.placed(host.subtree, &host.key);
            Some(ToldHost {
                host,
                at: at.filter(|at| !at.has_no_cell()),
                placed: false,
                own,
            })
        });
        self.asks_again_behind_a_late_host(subtree);
        taken
    }

    /// In a test: whether what the transaction keeps of what stands
    /// under `subtree` is what it works out afresh.
    #[cfg(test)]
    pub(super) fn keeps_what_stands(&self, subtree: Subtree) -> bool {
        self.lock().keeps_what_stands(self.session, subtree)
    }

    /// The count that every applied write and every rewind of the
    /// transaction raises, with the version of its last operation: what
    /// a batch that waits is held to where it is applied.
    pub fn stamp(&self) -> (u64, u64) {
        let mut state = self.lock();
        self.begin_over(&mut state, false);
        (state.count, state.view.version)
    }

    /// Sets a savepoint (`transactions.md` WT8). Inside an undo scope it
    /// sets none and poisons the transaction (WT8a).
    pub fn set_savepoint(&self) -> Result<(), SavepointError> {
        let mut state = self.unscoped()?;
        if state.poisoned {
            return Err(SavepointError::Poisoned);
        }
        if !state.undo_scopes.is_empty() {
            state.poisoned = true;
            return Err(SavepointError::Poisoned);
        }
        let at = state.undo.len();
        state.savepoints.push(at);
        Ok(())
    }

    /// Rolls back to the newest savepoint, which ends.
    pub fn rollback_to_savepoint(&self) -> Result<(), SavepointError> {
        let mut state = self.unscoped()?;
        if state.poisoned {
            return Err(SavepointError::Poisoned);
        }
        if !state.undo_scopes.is_empty() {
            return Err(SavepointError::UndoScopeOpen);
        }
        let at = state.savepoints.pop().ok_or(SavepointError::NoSavepoint)?;
        state.rewind(at);
        Ok(())
    }

    /// Ends the newest savepoint and undoes nothing.
    pub fn pop_savepoint(&self) -> Result<(), SavepointError> {
        let mut state = self.unscoped()?;
        if state.poisoned {
            return Err(SavepointError::Poisoned);
        }
        if !state.undo_scopes.is_empty() {
            return Err(SavepointError::UndoScopeOpen);
        }
        state.savepoints.pop().ok_or(SavepointError::NoSavepoint)?;
        if !state.marked() {
            state.undo.clear();
        }
        Ok(())
    }

    /// Opens an undo scope (WT8a).
    pub fn begin_undo_scope(&self) -> Result<(), SavepointError> {
        let mut state = self.unscoped()?;
        if state.poisoned {
            return Err(SavepointError::Poisoned);
        }
        let at = state.undo.len();
        state.undo_scopes.push(at);
        Ok(())
    }

    /// Ends the newest undo scope and undoes nothing.
    pub fn finish_undo_scope(&self) -> Result<(), SavepointError> {
        let mut state = self.unscoped()?;
        if state.poisoned {
            return Err(SavepointError::Poisoned);
        }
        state.undo_scopes.pop().ok_or(SavepointError::NoUndoScope)?;
        if !state.marked() {
            state.undo.clear();
        }
        Ok(())
    }

    /// Ends the newest undo scope and takes back what was written in it.
    pub fn rollback_undo_scope(&self) -> Result<(), SavepointError> {
        let mut state = self.unscoped()?;
        if state.poisoned {
            return Err(SavepointError::Poisoned);
        }
        let at = state.undo_scopes.pop().ok_or(SavepointError::NoUndoScope)?;
        state.rewind(at);
        if !state.marked() {
            state.undo.clear();
        }
        Ok(())
    }

    /// How many undo scopes are open.
    pub fn undo_scope_depth(&self) -> usize {
        self.lock().undo_scopes.len()
    }

    /// Whether a savepoint was asked for inside an undo scope: the
    /// transaction then takes no write and no commit until it is rolled
    /// back.
    pub fn is_poisoned(&self) -> bool {
        self.lock().poisoned
    }
}

#[cfg(test)]
mod sizes {
    use super::Undo;

    /// Every write of a transaction with a mark open pushes an entry of
    /// its undo list: an entry that grows moves the list into another
    /// size class of the allocator, which a transition pays for.
    #[test]
    fn an_entry_of_an_undo_list_is_no_larger_than_its_largest_common_variant() {
        let size = std::mem::size_of::<Undo>();
        println!("an entry of an undo list: {size} bytes");
        assert!(size <= 96, "{size} bytes");
    }
}
