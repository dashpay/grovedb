//! A transaction of the writer.

use std::{
    collections::{btree_map, BTreeMap, HashMap},
    sync::{atomic::Ordering, Arc, Mutex, MutexGuard, PoisonError},
};

use lignin_tree::{
    layer::{
        cell_of, Brought, Entry, Generation, HostedMerk, HostedRoot, Hosts, IdMap, Identity, Key,
        Link, Part, Record, Root, Side, Small, Value,
    },
    node::NodeHandle,
};

use super::{
    base::Base,
    error::WriterError,
    fault::{fail_where_planted, planted, Fault},
    session::{flat_key, Counts, FlatPart, Session, View},
    set::{self, Dated, Held, Keys},
};
use crate::savepoint::SavepointError;
use crate::txn::{
    Batch, BatchError, Hosted, LinkPut, MerkWrite, NodePut, RecordWrite, RootPut, Subtree,
    SubtreeWrite, Unit, ValuePut,
};

/// What the application of a batch reports.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Applied {
    /// For each written node, in the order of the batch, the handle that
    /// names it from here on: its cell's, or one of a node with no cell.
    pub nodes: Vec<NodeHandle>,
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
        kept: &no_value,
        made: &not_made,
        tight: false,
    };

    /// A batch whose handles all saw `stamp` and held no value: each of
    /// its Merks one change set of one handle.
    pub const fn at(stamp: (u64, u64)) -> Self {
        Self {
            stamp: Some(stamp),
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
}

/// What a transaction holds.
#[derive(Default)]
pub(super) struct State {
    /// The view of the transaction's last operation.
    view: Arc<View>,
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
    /// The record keys the transaction wrote, with their dates and its
    /// newest write of each.
    keys: Keys,
    /// The records that reads of this transaction found in the pages, by
    /// the identity of each node. The pages do not change while the
    /// session lives, so each stands for the page's until the transaction
    /// ends, and the application of a write asks it where it would read
    /// the page.
    seen: IdMap<Arc<Record>>,
    /// How many marks its record keys have that fail its commit: of a
    /// commit outside the transaction that met a key, and of a kept
    /// value that is taken to be met.
    met: usize,
    /// Where a node was last found by its key.
    places: HashMap<(Subtree, Key), NodeHandle>,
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
}

impl State {
    /// A transaction that has written nothing and reads `view`, with the
    /// count `count`.
    fn fresh(view: Arc<View>, count: u64) -> Self {
        Self {
            through: view.version,
            since: count,
            count,
            view,
            ..Self::default()
        }
    }

    /// Takes in the key set `theirs` of the commit `version`, as that
    /// commit is published: the keys of it that the transaction first
    /// wrote before are met (`transactions.md` CF2, CF3). A commit that
    /// an operation of the transaction compared already, and one that
    /// is not the next, is left to that operation.
    pub(super) fn meet(&mut self, version: u64, theirs: &Keys) {
        if version == self.through + 1 {
            if !planted(Fault::CommitsNotCompared) {
                self.met += set::meet(&mut self.keys, version, theirs);
            }
            self.through = version;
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

    /// Whether a mark is open: a write then says what it changed.
    fn marked(&self) -> bool {
        !self.savepoints.is_empty() || !self.undo_scopes.is_empty()
    }

    fn put(&mut self, identity: Identity, entry: Entry) {
        let before = self.own.put(identity, entry);
        if self.marked() {
            self.undo.push(Undo::Node(identity, before));
        }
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
    /// the key.
    fn newest(&self, unit: Unit, key: &[u8]) -> Option<Held> {
        Some(self.keys.get(&unit)?.get(key)?.newest)
    }

    fn put_flat(&mut self, unit: Unit, key: &[u8], value: Option<Arc<[u8]>>) {
        let at = (unit, Box::<[u8]>::from(key));
        let before = self.flat.insert(at.clone(), value);
        if self.marked() {
            self.undo.push(Undo::Flat(at, before));
        }
    }

    /// Takes back every write since the undo list had the length `to`:
    /// the newest first, each node, note, date and flat record as it was.
    fn rewind(&mut self, to: usize) {
        while self.undo.len() > to {
            match self.undo.pop() {
                Some(Undo::Node(..)) if planted(Fault::RewindKeepsNodes) => {}
                Some(Undo::Note(..)) if planted(Fault::RewindKeepsNotes) => {}
                Some(Undo::Date(..) | Undo::Held(..)) if planted(Fault::RewindKeepsDates) => {}
                Some(Undo::Flat(..)) if planted(Fault::RewindKeepsFlat) => {}
                Some(Undo::Node(identity, before)) => self.own.put_back(identity, before),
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
                None => break,
            }
        }
        if !planted(Fault::RewindKeepsStamp) {
            self.count += 1;
        }
        self.places.clear();
    }
}

/// What the application of one change set does, read before anything of
/// it is written.
#[derive(Default)]
struct Planned<'a> {
    /// The nodes that go: each with its key and its cell.
    removed: Vec<(Generation, Identity, Key, Option<NodeHandle>)>,
    /// The nodes that are put: each with whether it is noted.
    put: Vec<(Generation, Identity, Entry, bool)>,
    /// The record keys that are written, each with the write, and with
    /// whether the write keeps a value as the key's newest write had
    /// it: stated by the transaction, or not.
    dated: Vec<(Unit, Key, Held, bool)>,
    /// The record keys whose kept value is taken to be met.
    taken: Vec<(Unit, Key)>,
    /// The places that no longer hold.
    unplaced: Vec<(Subtree, Key)>,
    /// The nodes whose record states the Merks their element hosts:
    /// where each is among the puts, the Merks by position where the
    /// batch names them, and what the node's record said of them
    /// before.
    hosts: Vec<(usize, Option<&'a [Subtree]>, Hosts)>,
}

/// What an application was told of its batch.
struct Told<'a, 'b> {
    /// Whether the transaction is as the handles of the batch read it.
    as_read: bool,
    kept: &'a dyn Fn(Subtree, &[u8]) -> Option<Kept<'a>>,
    made: &'a dyn Fn(Subtree, &[u8]) -> bool,
    /// Whether a node that its handle made is one that no key has: the
    /// batch is tight and applied as its handles read, and so was every
    /// application of the session before it.
    made_is_new: bool,
    /// The stamp the batch tells for all its handles.
    stamp: Option<(u64, u64)>,
    /// The count of the transaction when it last ended: a stamp from
    /// before it is of an earlier life, and dates no read.
    since: u64,
    /// The version the application reads.
    now: u64,
    /// The tree type that the batch enters a subtree with, as the bytes
    /// it gives, where it enters the subtree.
    entered: &'b dyn Fn(Subtree) -> Option<Small>,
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
    /// write is taken to be met (CF2a).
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
    generation: Generation,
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
pub struct Txn<'s> {
    session: &'s Session,
    /// What the transaction holds. The session knows it too, to compare
    /// each commit with it (`Session::meet_others`).
    state: Arc<Mutex<State>>,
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

impl<'s> Txn<'s> {
    pub(super) fn new(session: &'s Session) -> Self {
        let state = Arc::new(Mutex::new(State::fresh(session.view(), 0)));
        session.register(&state);
        Self { session, state }
    }

    /// The session.
    pub const fn session(&self) -> &'s Session {
        self.session
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Begins an operation: it reads the newest view (`transactions.md`
    /// RD4), and the commits since the view of the operation before are
    /// compared with what the transaction wrote (CF3).
    fn begin(&self, state: &mut State) {
        if self.session.latest.load(Ordering::Acquire) == state.view.version {
            return;
        }
        let published = self.session.published();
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
        }
        let through = state.through;
        for (version, theirs) in (published.commits.iter()).filter(|(at, _)| *at > through) {
            if !planted(Fault::CommitsNotCompared) {
                state.met += set::meet(&mut state.keys, *version, theirs);
            }
        }
        state.through = state.through.max(newest);
        state.view = Arc::clone(&published.view);
        state.places.clear();
    }

    /// The version of the newest view.
    pub fn version(&self) -> u64 {
        let mut state = self.lock();
        self.begin(&mut state);
        state.view.version
    }

    /// Whether the transaction has written nothing.
    pub fn is_empty(&self) -> bool {
        let state = self.lock();
        state.own.is_empty() && state.flat.is_empty() && state.keys.is_empty()
    }

    /// What the transaction reads of the node `identity` outside the
    /// pages: its own newest entry, else the newest of the view.
    pub fn node(&self, identity: Identity) -> Option<Entry> {
        let mut state = self.lock();
        self.begin(&mut state);
        let own = state.own.get(identity);
        own.or_else(|| state.view.nodes.get(identity)).cloned()
    }

    /// What the transaction reads of `key` in the Merk of `subtree`
    /// outside the pages, where its node there is not the pages': the
    /// node's identity, or `Some(None)` where the key has no node.
    pub fn noted(
        &self,
        subtree: Subtree,
        key: &[u8],
    ) -> Result<Option<Option<Identity>>, WriterError> {
        let generation = self.session.generation(subtree)?;
        let mut state = self.lock();
        self.begin(&mut state);
        let own = state.own.noted(generation, key);
        Ok(own.or_else(|| state.view.nodes.noted(generation, key)))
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

    /// What a transaction that a commit has met holds of `key` in the
    /// Merk of `subtree` as its own newest write: the identity of its
    /// node, or `Some(None)` where it removed the key. Such a
    /// transaction reads by record key, its own write first
    /// (`transactions.md` RD3, RD5, WT7b). `None` where it did not write
    /// the key, and for a transaction that no commit has met: the node
    /// it holds under a key is then the committed node of that key, or
    /// one it made, and it reads by identity.
    ///
    /// With it comes the version that this read is made at
    /// (`transactions.md` RD4).
    pub fn wrote(&self, subtree: Subtree, key: &[u8]) -> (u64, Option<Option<Identity>>) {
        let mut state = self.lock();
        self.begin(&mut state);
        let version = state.view.version;
        if state.met == 0 || planted(Fault::MetReadsByIdentity) {
            return (version, None);
        }
        let wrote = match state.newest(Unit::data(subtree), key) {
            Some(Held::Node { identity, .. }) => Some(Some(identity)),
            Some(Held::Removed) => Some(None),
            Some(Held::Flat) | None => None,
        };
        (version, wrote)
    }

    /// What the record of the node under `host_key` in the Merk of
    /// `host` states of the root of the Merk of `subtree`, which the
    /// element of that node hosts. `None` where the transaction reads no
    /// record of that node outside the pages, or the record states
    /// nothing of the Merk: its root is then the one the pages have.
    ///
    /// The node is found by its key: the transaction's own newest write
    /// of it, else the node that the layer notes under the key.
    pub fn hosted_root(
        &self,
        host: Subtree,
        host_key: &[u8],
        subtree: Subtree,
    ) -> Result<Option<HostedRoot>, WriterError> {
        let mut state = self.lock();
        self.begin(&mut state);
        let identity = match state.newest(Unit::data(host), host_key) {
            Some(Held::Node { identity, .. }) => identity,
            Some(Held::Removed) => return Ok(None),
            Some(Held::Flat) | None => {
                let generation = self.session.generation(host)?;
                let own = state.own.noted(generation, host_key);
                match own.or_else(|| state.view.nodes.noted(generation, host_key)) {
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
        let named = hosted
            .iter()
            .find(|merk| merk.subtree == *subtree.as_bytes());
        Ok(named.map(|merk| merk.root.clone()))
    }

    /// Where the node under `key` of `subtree` was last found by its key
    /// in this view, if it was.
    pub fn placed(&self, subtree: Subtree, key: &[u8]) -> Option<NodeHandle> {
        let mut state = self.lock();
        self.begin(&mut state);
        state.places.get(&(subtree, Key::new(key))).copied()
    }

    /// Keeps where the node under `key` of `subtree` was found.
    pub fn place(&self, subtree: Subtree, key: &[u8], at: NodeHandle) {
        self.lock().places.insert((subtree, Key::new(key)), at);
    }

    /// What the transaction reads of the flat record under `key` in
    /// `unit` outside the pages: `Some(None)` where it is removed.
    pub fn flat(&self, unit: Unit, key: &[u8]) -> Option<Option<Arc<[u8]>>> {
        let mut state = self.lock();
        self.begin(&mut state);
        let at = (unit, Box::<[u8]>::from(key));
        if let Some(own) = state.flat.get(&at) {
            return Some(own.clone());
        }
        state.view.flat(unit, key).map(|value| value.cloned())
    }

    /// Applies `batch` as one operation: all of it or nothing. `staged`
    /// is what the handles that staged it held, and `base` the pages
    /// under the layer.
    ///
    /// Where the stamp of `staged` is the transaction's now, each written
    /// node is the one its handle named, and the transaction reads no
    /// page for it that one of its reads found already. Otherwise the
    /// batch is applied by key in everything.
    pub fn apply(
        &self,
        batch: &Batch<'_>,
        staged: &Staged<'_>,
        base: &dyn Base,
    ) -> Result<Applied, WriterError> {
        let mut state = self.lock();
        self.begin(&mut state);
        let as_read =
            staged.stamp == Some((state.count, state.view.version)) || planted(Fault::StampIgnored);
        Counts::add(&self.session.counts().applications);
        if !as_read {
            Counts::add(&self.session.counts().by_key_applications);
        }
        let since = state.since;
        // An application by key, or of a batch that is not tight, can
        // leave a record that the tree of its Merk does not reach: from
        // then on a key that a handle does not find may have a node.
        let tight = as_read && staged.tight;
        let loose = match tight {
            true => self.session.loose.load(Ordering::Relaxed),
            false => self.session.loose.swap(true, Ordering::Relaxed),
        };
        let entered = |subtree: Subtree| {
            batch.subtrees.iter().find_map(|write| match write {
                SubtreeWrite::Enter {
                    subtree: named,
                    tree_type,
                    ..
                }
                | SubtreeWrite::EnterIfAbsent {
                    subtree: named,
                    tree_type,
                    ..
                } if *named == subtree => Some(Small::new(tree_type)),
                _ => None,
            })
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
            made_is_new: (tight && (!loose || planted(Fault::MadeWhateverCameBefore)))
                || planted(Fault::MadeWhateverTheStamp),
            stamp: staged.stamp,
            since,
            now: state.view.version,
            entered: &entered,
            root_of: &root_of,
        };
        for subtree in batch.subtrees {
            match subtree {
                SubtreeWrite::Enter { .. } | SubtreeWrite::EnterIfAbsent { .. } => {}
                _ => {
                    return Err(WriterError::NotYet(
                        "a drop, a clear or a move of a subtree",
                    ))
                }
            }
        }
        if (batch.records.iter()).any(|record| matches!(record, RecordWrite::DeleteRange { .. })) {
            return Err(WriterError::NotYet("the removal of a range of records"));
        }
        if state.poisoned {
            return Err(WriterError::Poisoned);
        }
        let version = state.view.version;
        let mut applied = Applied::default();
        let mut planned = Planned::default();
        for merk in batch.merks {
            self.plan_merk(&state, merk, base, &told, &mut planned, &mut applied)?;
        }
        // A host that the batch puts states the root of each Merk it
        // hosts as the whole batch leaves it, wherever the host stands
        // in the batch: so after every change set is planned.
        for (at, hosted, before) in std::mem::take(&mut planned.hosts) {
            let hosts = self.state_hosts(&state, base, hosted, &before, &planned, &told)?;
            if let (_, _, Entry::Record(record) | Entry::Hashes(record), _) = &mut planned.put[at] {
                Arc::make_mut(record).hosts = hosts;
            }
        }
        // Everything was read: from here nothing fails.
        for (generation, identity, key, cell) in planned.removed {
            state.put(identity, Entry::Removed(Arc::new((key.clone(), cell))));
            state.note(generation, &key, None);
        }
        for (generation, identity, entry, noted) in planned.put {
            if noted {
                let key = Key::new(entry.key());
                state.note(generation, &key, Some(identity));
            }
            state.put(identity, entry);
        }
        for place in planned.unplaced {
            state.places.remove(&place);
        }
        state.date(&planned.dated, version);
        for (unit, key) in &planned.taken {
            state.take(*unit, key);
        }
        for record in batch.records {
            let (unit, key, value) = match *record {
                RecordWrite::Put { unit, key, value } => {
                    (unit, key, Some(Arc::<[u8]>::from(value)))
                }
                RecordWrite::Delete { unit, key } => (unit, key, None),
                RecordWrite::DeleteRange { .. } => unreachable!("refused above"),
            };
            // The removal of a record that is not there is a write of
            // its key all the same (ST5).
            let undated = value.is_none()
                && planted(Fault::RemovalOfNothingUndated)
                && !Self::has_flat(&state, base, unit, key)?;
            state.put_flat(unit, key, value);
            if !undated {
                state.date(&[(unit, Key::new(key), Held::Flat, false)], version);
            }
        }
        if !planted(Fault::ApplicationKeepsStamp) {
            state.count += 1;
        }
        Ok(applied)
    }

    /// Whether the transaction reads a flat record under `key` of `unit`.
    fn has_flat(
        state: &State,
        base: &dyn Base,
        unit: Unit,
        key: &[u8],
    ) -> Result<bool, WriterError> {
        if let Some(own) = state.flat.get(&(unit, Box::<[u8]>::from(key))) {
            return Ok(own.is_some());
        }
        if let Some(committed) = state.view.flat(unit, key) {
            return Ok(committed.is_some());
        }
        let under = base.record(unit, key).map_err(WriterError::Base)?;
        Ok(under.is_some())
    }

    /// The node under `key` as the transaction holds it by its key
    /// (`transactions.md` RD3): the node of its own newest write of the
    /// key, else the committed node under the key. Its identity and,
    /// where the pages were asked, their record.
    fn by_key(
        &self,
        state: &State,
        base: &dyn Base,
        generation: Generation,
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
            Some(Held::Flat) | None => {}
        }
        let noted = state.own.noted(generation, key);
        if let Some(noted) = noted.or_else(|| state.view.nodes.noted(generation, key)) {
            return Ok(noted.map(|identity| (identity, None)));
        }
        Counts::add(&self.session.counts().base_reads_at_writes);
        let Some(record) = base.find(subtree, key).map_err(WriterError::Base)? else {
            return Ok(None);
        };
        let identity = match record.cell {
            Some(cell) => self.session.identity_at(cell)?,
            None => None,
        };
        let identity = identity.ok_or(WriterError::BaseTooLarge)?;
        Ok(Some((identity, Some(record))))
    }

    /// What the transaction holds of the node `identity`, which the pages
    /// have as `page` where they were asked already.
    #[allow(clippy::too_many_arguments)]
    fn old(
        &self,
        state: &State,
        base: &dyn Base,
        subtree: Subtree,
        key: &[u8],
        identity: Identity,
        at: Option<NodeHandle>,
        page: Option<Record>,
    ) -> Result<Option<Old>, WriterError> {
        let entry = state
            .own
            .get(identity)
            .or_else(|| state.view.nodes.get(identity));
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
        match at.filter(|at| !at.has_no_cell()) {
            Some(at) => {
                Counts::add(&self.session.counts().base_reads_at_writes);
                let page = base.node(subtree, key, at).map_err(WriterError::Base)?;
                Ok(page.map(|page| Old::Page(Arc::new(page))))
            }
            None => Ok(None),
        }
    }

    /// Reads what the change set `merk` does to the transaction, and
    /// changes nothing.
    fn plan_merk<'a>(
        &self,
        state: &State,
        merk: &MerkWrite<'a>,
        base: &dyn Base,
        told: &Told<'_, '_>,
        planned: &mut Planned<'a>,
        applied: &mut Applied,
    ) -> Result<(), WriterError> {
        let subtree = merk.subtree;
        let unit = Unit::data(subtree);
        let generation = self.session.generation(subtree)?;
        let counts = self.session.counts();
        // A change set has its nodes in the order of their keys, each
        // once. One that has not is searched node by node.
        let in_order = merk.nodes.windows(2).all(|pair| pair[0].key < pair[1].key);
        let removed_in_order = merk.removed.windows(2).all(|pair| pair[0] < pair[1]);
        // The identity of each written node, as its key has it now, and
        // what the node replaces.
        let mut nodes: Vec<(Identity, Old)> = Vec::with_capacity(merk.nodes.len());
        for node in merk.nodes {
            // The handle's place of the node names it only while the
            // transaction is as the handle read it.
            let named = node.at.filter(|_| told.as_read);
            let named = named.map(|at| self.session.identity_at(at));
            let hinted = match named.transpose()?.flatten() {
                Some(identity) => {
                    let old = self.old(state, base, subtree, node.key, identity, node.at, None)?;
                    old.map(|old| (identity, old))
                }
                None => None,
            };
            // A node that its handle made is under a key that had no
            // node as the handle read its Merk. While the transaction
            // is as the handle read it the key has none now, and the
            // node takes its identity with nothing looked up.
            let made = node.at.is_none() && told.made_is_new && (told.made)(subtree, node.key);
            let found = match hinted {
                Some(found) => found,
                None if made => {
                    let identity = self.session.source.take();
                    (identity.ok_or(WriterError::NoIdentityLeft)?, Old::None)
                }
                None => match self.by_key(state, base, generation, subtree, node.key)? {
                    Some((identity, page)) => {
                        let old = self.old(state, base, subtree, node.key, identity, None, page)?;
                        (identity, old.unwrap_or(Old::None))
                    }
                    None => {
                        let identity = self.session.source.take();
                        (identity.ok_or(WriterError::NoIdentityLeft)?, Old::None)
                    }
                },
            };
            nodes.push(found);
        }
        for key in merk.removed {
            // A node that goes is named by its key alone. Where the
            // transaction is as its handle read it, the place the handle
            // told of the node names it.
            let placed = (state.places.get(&(subtree, Key::new(key)))).filter(|_| told.as_read);
            let placed = placed.copied();
            let named = placed.map(|at| self.session.identity_at(at));
            let placed = match named.transpose()?.flatten() {
                Some(identity) => {
                    let old = self.old(state, base, subtree, key, identity, placed, None)?;
                    old.map(|_| (identity, None))
                }
                None => None,
            };
            let found = match placed {
                Some(found) => Some(found),
                None => self.by_key(state, base, generation, subtree, key)?,
            };
            let has_node = found.is_some();
            if let Some((identity, page)) = found {
                let cell = match page {
                    Some(page) => page.cell,
                    None => {
                        let entry = state
                            .own
                            .get(identity)
                            .or_else(|| state.view.nodes.get(identity));
                        entry.and_then(Entry::record).and_then(|record| record.cell)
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
                generation,
                nodes: &nodes,
                in_order,
                removed_in_order,
            };
            let laid = match self.record(state, base, told, &shape, node, old) {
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
            // (`Self::state_hosts`): a root that a change set of the
            // batch states for one of them is the root from here on,
            // whether or not the put names the Merks. A record that
            // said nothing of them states them where the batch names
            // them and enters one, or where the entry is a record
            // whatever is said of them and a change set states the root
            // of one. A node whose hashes alone change stays an entry
            // among the hashes: every commit of a Merk states the
            // Merk's root, changed or not, so a host that stated them
            // at each would be a record at each. The root of its Merk
            // is then the one the pages have, or is found by its key.
            let carried = match old.record().map(|old| &old.hosts) {
                Some(Hosts::These(carried)) => {
                    record.hosts = Hosts::These(Arc::clone(carried));
                    true
                }
                Some(Hosts::Cell) | None => false,
            };
            let hashes_alone =
                matches!(old, Old::Page(page) if record.differs_in_hashes_alone(page));
            let states = match node.hosted {
                Hosted::Keep => carried.then_some(None),
                Hosted::Set(hosted) => {
                    let entered = |subtree: &Subtree| (told.entered)(*subtree).is_some();
                    let rooted = |subtree: &Subtree| (told.root_of)(*subtree).is_some();
                    let says = carried
                        || hosted.iter().any(entered)
                        || (!hashes_alone && hosted.iter().any(rooted));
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
            // it hosts finds it by the host's key.
            let noted = made || states.is_some() || !matches!(record.value, Value::Cell);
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
            let handle = match cell {
                Some(cell) => cell,
                None => {
                    let address = cell_of(*identity).ok_or(WriterError::NoIdentityLeft)?;
                    NodeHandle::of_no_cell(address)
                }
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
        node: &NodePut<'_>,
        old: &Old,
    ) -> Result<Laid, Stop> {
        let Shape {
            merk,
            generation,
            nodes,
            in_order,
            removed_in_order,
        } = *shape;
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
            match self.by_key(state, base, generation, subtree, put.key)? {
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
                    Counts::add(&counts.base_reads_at_writes);
                    let held = base.value(subtree, node.key, cell);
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
                (states(bytes, old), Some(true))
            }
        };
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
        };
        Ok(Laid {
            record,
            stated,
            taken,
        })
    }

    /// What the record of a host states of the Merks that its element
    /// hosts, by position: `hosted` where the batch names them, and
    /// those that `before` named where it does not. Of each it states
    /// what `before` said, with the root that a change set of the batch
    /// states for it. A Merk that the record did not name takes the
    /// generation the session has for its subtree and the tree type
    /// that the batch entered it with; its root is the pages', unless
    /// the batch states one or enters the subtree, which has no node
    /// then.
    fn state_hosts(
        &self,
        state: &State,
        base: &dyn Base,
        hosted: Option<&[Subtree]>,
        before: &Hosts,
        planned: &Planned<'_>,
        told: &Told<'_, '_>,
    ) -> Result<Hosts, WriterError> {
        let named: &[HostedMerk] = match before {
            Hosts::These(before) => before,
            Hosts::Cell => &[],
        };
        let own: Vec<Subtree>;
        let hosted = match hosted {
            Some(hosted) => hosted,
            None => {
                own = (named.iter().map(|merk| Subtree::new(merk.subtree))).collect();
                &own
            }
        };
        let mut stated = Vec::with_capacity(hosted.len());
        for subtree in hosted {
            let rooted = self.stated_root(state, base, *subtree, planned, told)?;
            let named = (named.iter()).find(|merk| merk.subtree == *subtree.as_bytes());
            stated.push(match named {
                Some(named) => HostedMerk {
                    root: rooted.unwrap_or_else(|| named.root.clone()),
                    ..named.clone()
                },
                None => {
                    let tree_type = (told.entered)(*subtree);
                    let unstated = match tree_type {
                        Some(_) => HostedRoot::Empty,
                        None => HostedRoot::Pages,
                    };
                    HostedMerk {
                        subtree: *subtree.as_bytes(),
                        generation: self.session.generation(*subtree)?,
                        tree_type,
                        root: rooted.unwrap_or(unstated),
                        unreached: false,
                    }
                }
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

    /// The root that a change set of the batch states for the Merk of
    /// `subtree`, as the Merk has it once the batch is applied: the node
    /// under the key it names, which the batch puts or leaves as it is.
    /// `None` where no change set states one, and where the key it
    /// names has no node then: nothing is said of the root.
    fn stated_root(
        &self,
        state: &State,
        base: &dyn Base,
        subtree: Subtree,
        planned: &Planned<'_>,
        told: &Told<'_, '_>,
    ) -> Result<Option<HostedRoot>, WriterError> {
        let key = match (told.root_of)(subtree) {
            None => return Ok(None),
            Some(None) => return Ok(Some(HostedRoot::Empty)),
            Some(Some(key)) => key,
        };
        let generation = self.session.generation(subtree)?;
        let of_merk = |merk: &Generation, named: &[u8]| *merk == generation && *named == *key;
        let put = (planned.put.iter()).find(|(merk, _, entry, _)| of_merk(merk, entry.key()));
        let found = match put {
            Some((_, identity, entry, _)) => {
                Some((*identity, entry.record().and_then(|record| record.cell)))
            }
            None if (planned.removed.iter()).any(|(merk, _, gone, _)| of_merk(merk, gone)) => None,
            None => (self.by_key(state, base, generation, subtree, &key)?)
                .map(|(identity, page)| (identity, page.and_then(|page| page.cell))),
        };
        Ok(found.map(|(identity, hint)| {
            HostedRoot::Node(Root {
                identity,
                hint,
                key,
            })
        }))
    }

    /// Commits the transaction: its writes become the newest view, as one
    /// group, unless a commit outside it wrote one of its keys after it
    /// first did (`transactions.md` CF2). The transaction is empty
    /// afterwards, however the commit ended.
    pub fn commit(&self) -> Result<Committed, WriterError> {
        let _one_at_a_time = (self.session.commit.lock()).unwrap_or_else(PoisonError::into_inner);
        let mut state = self.lock();
        if state.poisoned {
            return Err(WriterError::Poisoned);
        }
        if !state.undo_scopes.is_empty() {
            return Err(WriterError::UndoScopeOpen);
        }
        self.begin(&mut state);
        let count = state.count + 1;
        let State {
            view: before,
            own,
            flat,
            keys,
            met,
            ..
        } = std::mem::take(&mut *state);
        if met > 0 {
            *state = State::fresh(before, count);
            return Err(WriterError::Conflict);
        }
        if own.is_empty() && flat.is_empty() && keys.is_empty() {
            *state = State::fresh(before, count);
            return Ok(Committed::Empty);
        }
        // The record keys the transaction wrote are the key set of its
        // commit (CF1), as they are.
        let keys = Arc::new(keys);
        let view = self.session.publish(Arc::clone(&keys), |view| {
            view.nodes.lay(own);
            fail_where_planted(Fault::CommitFailsInItsLay);
            for ((unit, key), value) in flat {
                view.flat.insert(&flat_key(unit, &key), value);
            }
        });
        // The view the transaction read is let go of once the new one is
        // published: no commit and no reader waits for what that frees.
        drop(before);
        let version = view.version;
        *state = State::fresh(view, count);
        self.session.meet_others(&self.state, version, &keys);
        Ok(Committed::Published(version))
    }

    /// Takes every write of the transaction back, with its savepoints,
    /// its undo scopes and its poison (`transactions.md` WT9).
    pub fn rollback(&self) {
        let mut state = self.lock();
        let count = state.count + 1;
        *state = State::fresh(self.session.view(), count);
    }

    /// The count that every applied write and every rewind of the
    /// transaction raises, with the version of its last operation: what
    /// a batch that waits is held to where it is applied.
    pub fn stamp(&self) -> (u64, u64) {
        let mut state = self.lock();
        self.begin(&mut state);
        (state.count, state.view.version)
    }

    /// Sets a savepoint (`transactions.md` WT8). Inside an undo scope it
    /// sets none and poisons the transaction (WT8a).
    pub fn set_savepoint(&self) -> Result<(), SavepointError> {
        let mut state = self.lock();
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
        let mut state = self.lock();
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
        let mut state = self.lock();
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
        let mut state = self.lock();
        if state.poisoned {
            return Err(SavepointError::Poisoned);
        }
        let at = state.undo.len();
        state.undo_scopes.push(at);
        Ok(())
    }

    /// Ends the newest undo scope and undoes nothing.
    pub fn finish_undo_scope(&self) -> Result<(), SavepointError> {
        let mut state = self.lock();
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
        let mut state = self.lock();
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
