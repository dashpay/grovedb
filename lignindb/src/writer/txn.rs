//! A transaction of the writer.

use std::{
    collections::{btree_map, BTreeMap, HashMap},
    sync::{atomic::Ordering, Arc, Mutex, MutexGuard, PoisonError},
};

use lignin_tree::{
    layer::{
        cell_of, of_cell, Brought, Entry, Generation, IdMap, Identity, Key, Link, Part, Record,
        Side, Small, Value,
    },
    node::NodeHandle,
};

use super::{
    base::Base,
    error::WriterError,
    session::{flat_key, Counts, FlatPart, Keys, Session, View},
};
use crate::savepoint::SavepointError;
use crate::txn::{
    Batch, LinkPut, MerkWrite, NodePut, RecordWrite, Subtree, SubtreeWrite, Unit, ValuePut,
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
    /// none was told.
    pub stamp: Option<(u64, u64)>,
    /// The value of the node under a key of a Merk as its handle held it
    /// when it staged a put that keeps the value.
    pub kept: &'a dyn Fn(Subtree, &[u8]) -> Option<&'a [u8]>,
}

impl std::fmt::Debug for Staged<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Staged")
            .field("stamp", &self.stamp)
            .finish_non_exhaustive()
    }
}

fn no_value(_: Subtree, _: &[u8]) -> Option<&'static [u8]> {
    None
}

impl Staged<'static> {
    /// A batch of which nothing is told: it is applied by key.
    pub const UNTOLD: Self = Self {
        stamp: None,
        kept: &no_value,
    };

    /// A batch whose handles all saw `stamp` and held no value.
    pub const fn at(stamp: (u64, u64)) -> Self {
        Self {
            stamp: Some(stamp),
            kept: &no_value,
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

/// What a transaction holds of a record key it wrote: when it first wrote
/// the key, whether a commit outside it wrote the key after that, and its
/// own newest write of the key.
#[derive(Debug, Clone, Copy)]
struct Dated {
    first: u64,
    met: bool,
    newest: Held,
}

/// The newest write of a record key by a transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Held {
    /// A node, which the transaction holds an entry of under this
    /// identity.
    Node(Identity),
    /// The removal of the node under the key.
    Removed,
    /// A flat record, put or removed.
    Flat,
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
    /// What it held of a flat record before.
    Flat((Unit, Box<[u8]>), Option<Option<Arc<[u8]>>>),
}

#[derive(Default)]
struct State {
    /// The view of the transaction's last operation.
    view: Arc<View>,
    own: Part,
    flat: FlatPart,
    /// The record keys the transaction wrote, with their dates: by unit,
    /// and in a unit in the order of the keys.
    keys: BTreeMap<Unit, BTreeMap<Key, Dated>>,
    /// The records that reads of this transaction found in the pages, by
    /// the identity of each node. The pages do not change while the
    /// session lives, so each stands for the page's until the transaction
    /// ends, and the application of a write asks it where it would read
    /// the page.
    seen: IdMap<Arc<Record>>,
    /// How many of them a commit outside the transaction met.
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
    fn date(&mut self, keys: &[(Unit, Key, Held)], version: u64) {
        let marked = self.marked();
        let mut at = 0;
        while at < keys.len() {
            let unit = keys[at].0;
            let same = |(other, ..): &&(Unit, Key, Held)| *other == unit;
            let run = keys[at..].iter().take_while(same).count();
            let dated = self.keys.entry(unit).or_default();
            for (_, key, newest) in &keys[at..at + run] {
                match dated.entry(key.clone()) {
                    btree_map::Entry::Vacant(vacant) => {
                        vacant.insert(Dated {
                            first: version,
                            met: false,
                            newest: *newest,
                        });
                        if marked {
                            self.undo.push(Undo::Date(unit, key.clone()));
                        }
                    }
                    // A key that was written before keeps its first
                    // date (`transactions.md` WT5).
                    btree_map::Entry::Occupied(mut held) => {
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
                Some(Undo::Node(identity, before)) => self.own.put_back(identity, before),
                Some(Undo::Note(merk, key, before)) => self.own.note_back(merk, &key, before),
                Some(Undo::Date(unit, key)) => {
                    let keys = self.keys.get_mut(&unit);
                    let dated = keys.and_then(|keys| keys.remove(key.as_slice()));
                    if dated.is_some_and(|dated| dated.met) {
                        self.met -= 1;
                    }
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
                Some(Undo::Flat(at, before)) => {
                    match before {
                        Some(before) => self.flat.insert(at, before),
                        None => self.flat.remove(&at),
                    };
                }
                None => break,
            }
        }
        self.count += 1;
        self.places.clear();
    }
}

/// What the application of one change set does, read before anything of
/// it is written.
#[derive(Default)]
struct Planned {
    /// The nodes that go: each with its key and its cell.
    removed: Vec<(Generation, Identity, Key, Option<NodeHandle>)>,
    /// The nodes that are put: each with whether it is noted.
    put: Vec<(Generation, Identity, Entry, bool)>,
    /// The record keys that are written, each with the write.
    dated: Vec<(Unit, Key, Held)>,
    /// The places that no longer hold.
    unplaced: Vec<(Subtree, Key)>,
}

/// What an application was told of its batch.
struct Told<'a> {
    /// Whether the transaction is as the handles of the batch read it.
    as_read: bool,
    kept: &'a dyn Fn(Subtree, &[u8]) -> Option<&'a [u8]>,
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
}

/// A transaction of a [`Session`]: it reads its own writes and otherwise
/// the newest view at each operation, and its commit publishes its writes
/// as one group.
pub struct Txn<'s> {
    session: &'s Session,
    state: Mutex<State>,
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
        let state = State {
            view: session.view(),
            ..State::default()
        };
        Self {
            session,
            state: Mutex::new(state),
        }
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
        let since = state.view.version;
        let held_from = published
            .commits
            .front()
            .map_or(u64::MAX, |(version, _)| *version);
        if held_from > since + 1 {
            // The keys of a commit since are no longer held: every write
            // is taken to be met.
            for dated in state.keys.values_mut().flat_map(BTreeMap::values_mut) {
                if !dated.met && dated.first < published.view.version {
                    dated.met = true;
                    state.met += 1;
                }
            }
        }
        for (version, theirs) in published
            .commits
            .iter()
            .filter(|(version, _)| *version > since)
        {
            meet(state, *version, theirs);
        }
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
    pub fn wrote(&self, subtree: Subtree, key: &[u8]) -> Option<Option<Identity>> {
        let mut state = self.lock();
        self.begin(&mut state);
        if state.met == 0 {
            return None;
        }
        match state.newest(Unit::data(subtree), key)? {
            Held::Node(identity) => Some(Some(identity)),
            Held::Removed => Some(None),
            Held::Flat => None,
        }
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
        let as_read = staged.stamp == Some((state.count, state.view.version));
        Counts::add(&self.session.counts().applications);
        if !as_read {
            Counts::add(&self.session.counts().by_key_applications);
        }
        let told = Told {
            as_read,
            kept: staged.kept,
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
        for record in batch.records {
            let (unit, key, value) = match *record {
                RecordWrite::Put { unit, key, value } => {
                    (unit, key, Some(Arc::<[u8]>::from(value)))
                }
                RecordWrite::Delete { unit, key } => (unit, key, None),
                RecordWrite::DeleteRange { .. } => unreachable!("refused above"),
            };
            state.put_flat(unit, key, value);
            state.date(&[(unit, Key::new(key), Held::Flat)], version);
        }
        state.count += 1;
        Ok(applied)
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
        match state.newest(Unit::data(subtree), key) {
            Some(Held::Node(identity)) => return Ok(Some((identity, None))),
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
        let identity = record.cell.and_then(|cell| of_cell(cell.address()));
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
    fn plan_merk(
        &self,
        state: &State,
        merk: &MerkWrite<'_>,
        base: &dyn Base,
        told: &Told<'_>,
        planned: &mut Planned,
        applied: &mut Applied,
    ) -> Result<(), WriterError> {
        let subtree = merk.subtree;
        let unit = Unit::data(subtree);
        let generation = self.session.generation(subtree)?;
        let counts = self.session.counts();
        // A change set has its nodes in the order of their keys, each
        // once. One that has not is searched node by node.
        let in_order = merk.nodes.windows(2).all(|pair| pair[0].key < pair[1].key);
        // The identity of each written node, as its key has it now, and
        // what the node replaces.
        let mut nodes: Vec<(Identity, Old)> = Vec::with_capacity(merk.nodes.len());
        for node in merk.nodes {
            // The handle's place of the node names it only while the
            // transaction is as the handle read it.
            let named = node.at.filter(|_| told.as_read);
            let hinted = match named.and_then(|at| of_cell(at.address())) {
                Some(identity) => {
                    let old = self.old(state, base, subtree, node.key, identity, node.at, None)?;
                    old.map(|old| (identity, old))
                }
                None => None,
            };
            let found = match hinted {
                Some(found) => found,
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
            let placed = match placed.and_then(|at| of_cell(at.address())) {
                Some(identity) => {
                    let old =
                        self.old(state, base, subtree, key, identity, placed.copied(), None)?;
                    old.map(|_| (identity, None))
                }
                None => None,
            };
            let found = match placed {
                Some(found) => Some(found),
                None => self.by_key(state, base, generation, subtree, key)?,
            };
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
            planned.dated.push((unit, Key::new(key), Held::Removed));
        }
        for (at, node) in merk.nodes.iter().enumerate() {
            let (identity, old) = &nodes[at];
            let shape = Shape {
                merk,
                generation,
                nodes: &nodes,
                in_order,
            };
            let record = self.record(state, base, told, &shape, node, old)?;
            let made = matches!(old, Old::None);
            let noted = made || !matches!(record.value, Value::Cell);
            let cell = record.cell;
            let entry = match old {
                Old::Page(page) if record.differs_in_hashes_alone(page) => {
                    Counts::add(&counts.hashes);
                    Entry::Hashes(Arc::new(record))
                }
                _ => {
                    Counts::add(if made { &counts.made } else { &counts.records });
                    Entry::Record(Arc::new(record))
                }
            };
            planned.put.push((generation, *identity, entry, noted));
            planned
                .dated
                .push((unit, Key::new(node.key), Held::Node(*identity)));
            let handle = match cell {
                Some(cell) => cell,
                None => {
                    let address = cell_of(*identity).ok_or(WriterError::NoIdentityLeft)?;
                    NodeHandle::of_no_cell(address)
                }
            };
            applied.nodes.push(handle);
        }
        Ok(())
    }

    /// The record that `node` is from here on.
    fn record(
        &self,
        state: &State,
        base: &dyn Base,
        told: &Told<'_>,
        shape: &Shape<'_, '_>,
        node: &NodePut<'_>,
        old: &Old,
    ) -> Result<Record, WriterError> {
        let Shape {
            merk,
            generation,
            nodes,
            in_order,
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
                None if state.met > 0 => Ok(Some(Link {
                    child: None,
                    hint: None,
                    key,
                    side,
                })),
                None => Err(WriterError::NoChild { subtree }),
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
        let (value, value_len, cell, brought) = match (node.value, old.record()) {
            (ValuePut::Keep, old) => {
                // Where the batch is applied by key, the value is the one
                // its handle held, whatever the key has now.
                let held = match told.as_read {
                    true => None,
                    false => (told.kept)(subtree, node.key),
                };
                match (held, old) {
                    (None, None) => return Err(WriterError::NoValue { subtree }),
                    (None, Some(old)) => keeps(old),
                    (Some(bytes), Some(old)) if holds(old, bytes)? => keeps(old),
                    (Some(bytes), old) => states(bytes, old),
                }
            }
            (ValuePut::Value(bytes), Some(old)) if holds(old, bytes)? => {
                Counts::add(&counts.same);
                keeps(old)
            }
            (ValuePut::Value(bytes), old) => {
                Counts::add(&counts.stated);
                states(bytes, old)
            }
        };
        Ok(Record {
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
        })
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
        let taken = std::mem::replace(
            &mut *state,
            State {
                count,
                ..State::default()
            },
        );
        let State {
            view: before,
            own,
            flat,
            keys,
            met,
            ..
        } = taken;
        if met > 0 {
            state.view = before;
            return Err(WriterError::Conflict);
        }
        if own.is_empty() && flat.is_empty() && keys.is_empty() {
            state.view = before;
            return Ok(Committed::Empty);
        }
        let keys: Keys = (keys.into_iter())
            .map(|(unit, keys)| (unit, keys.into_keys().collect()))
            .collect();
        // The transaction lets go of the view it read: where nothing
        // else holds that view, the commit changes it where it is.
        drop(before);
        let view = self.session.publish(keys, |view| {
            view.nodes.lay(&own);
            for ((unit, key), value) in &flat {
                view.flat.insert(&flat_key(*unit, key), value.clone());
            }
        });
        let version = view.version;
        state.view = view;
        Ok(Committed::Published(version))
    }

    /// Takes every write of the transaction back, with its savepoints,
    /// its undo scopes and its poison (`transactions.md` WT9).
    pub fn rollback(&self) {
        let mut state = self.lock();
        let count = state.count + 1;
        *state = State {
            view: self.session.view(),
            count,
            ..State::default()
        };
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

/// Compares the record keys of the commit `version` with what the
/// transaction wrote before it.
fn meet(state: &mut State, version: u64, theirs: &Keys) {
    for (unit, theirs) in theirs {
        let Some(mine) = state.keys.get_mut(unit) else {
            continue;
        };
        for key in theirs {
            if let Some(dated) = mine.get_mut(key.as_slice())
                && !dated.met
                && dated.first < version
            {
                dated.met = true;
                state.met += 1;
            }
        }
    }
}
