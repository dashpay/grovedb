//! What leaves a copy of the reference with an element.
//!
//! RocksDB keeps what was under a tree that is written over, and
//! LigninDB drops it (`docs/lignindb/engine.md`, "An element written
//! over a tree", "A subtree leaves with its element"). So the fuzzer
//! keeps a copy of the reference that loses, at each write, what leaves
//! with an element, and holds a candidate to that copy. This module is
//! the rule of what leaves: [`Rule::before`] reads the block of the copy
//! before a write, [`Rule::after`] takes from the block what the write
//! made leave, and [`Rule::drained`] follows a drain of the flat drops.
//!
//! # It reads nothing of LigninDB
//!
//! The rule is given a database of the reference's engine, the
//! transaction of its block and the operation, and it reads that block
//! alone: no database of a candidate, and nothing a candidate answered.
//! Each line is a sentence of the engine's documents, named with it, and
//! not what the engine's code does. A line that is changed because a run
//! stopped names the sentence of the documents that decides it.
//!
//! # The lines
//!
//! Before a write the rule reads the record under each key that the
//! write names with a key of its own, and the records under each key of
//! a subtree that the write clears. Where the element of a tree stands
//! there, it lists the subtrees at and below it ([`Before`]). After the
//! write it looks at each of those keys again, the ones nearer the root
//! first:
//!
//! 1. **The node is gone, or holds no tree.** Every record at and below
//!    the tree's path leaves, with the rows of the secondaries of the
//!    indexed trees among them: "What is entered under a removed node
//!    is dropped. … How the node was removed does not matter", "A drop
//!    takes every subtree below it" ("A subtree leaves with its
//!    element"), and the first row of the table of "An element written
//!    over a tree". The root-key record of a subtree is in another
//!    keyspace and stays ("The root-key record of the subtree is not
//!    among them").
//! 2. **A tree of Merks stands.** What the links of its element do not
//!    name leaves: the nodes of its Merk and the rows of its
//!    secondaries that no link leads to, and every subtree that stood
//!    under a node which no link leads to. That is the table's tree
//!    with no root key and its tree of a writer that began with no
//!    node, whose Merk names the nodes of that writer alone; under
//!    "any other tree", which stays, the links name every node, and
//!    nothing leaves. A subtree under a node that a link leads to is
//!    the write's to name: where the write names its key it is looked
//!    at by these lines in its turn, and where it does not it stands
//!    as it stood.
//! 3. **A tree that keeps flat records stands.** Over a tree of its own
//!    type nothing leaves: "A tree that keeps its data flat and is
//!    written over with a tree of its own type keeps its records. …
//!    nothing tells a new one from it". Over a tree of another type
//!    everything that stood leaves: it "is dropped if it was entered as
//!    a tree of another type".
//! 4. **A flat drop leaves a mark.** "What the drop leaves behind on
//!    RocksDB is marked", "A cursor counts a mark as one record beside
//!    its subtree", "The mark of a cursor's own prefix is none of
//!    them", and the drain removes the marks of a prefix ("Flat drops
//!    and their drain"). The copy has lost the records of the dropped
//!    tree, so one record stands for them beside each prefix of the
//!    tree that held one: under the next prefix, which is the prefix of
//!    no subtree, where the cursor of another subtree comes to it and
//!    no read by the tree's own path does. It stands there while
//!    nothing is stored under the prefix and the drop is pending; where
//!    a tree that is made again at the path holds a record, that record
//!    is what another cursor comes to, and the tree's own cursor finds
//!    no mark. [`Rule::drained`] takes it, in a commit of its own, once
//!    a drain has reclaimed the drop.
//! 5. **A move brings what it moves.** "A batch `Move` renames a key
//!    and keeps what is under it" ("Moving a subtree"), and GroveDB
//!    takes a move only to a key that is free or that a move of the
//!    same batch frees. So nothing leaves at a key that a move of the
//!    batch names.
//! 6. **A record under the key of a child tree takes nothing.** A tree
//!    that keeps flat records can write a record of its own under the
//!    key of a child tree. The rule reads no key for an append, and a
//!    key under which a record stands that reads as no element is left
//!    as it is: nothing of the subtree under it leaves, then or when
//!    the tree above it leaves. The rule says which subtrees stay so
//!    ([`Left::kept`]).
//!
//! # Where the rule cannot tell
//!
//! A tree that keeps flat records has no links, so nothing in the block
//! tells the records that stood under its prefix from those that the
//! same write put there. Where such a tree stands after a write over
//! records that have to leave, and the write also wrote into it, the
//! rule takes nothing and says so ([`Left::untold`]): one batch that
//! puts the tree over a tree and appends to it or puts a child under
//! it. So it is where the write names such a tree and the tree of Merks
//! above it, a tree of its own type stands, and the write names every
//! key that the tree above held: a tree above that was made anew took
//! with it what stood below, and one that was written on did not. A
//! node of the tree above that the write does not name tells the two
//! apart, by whether a link still leads to it, and there is none.
//!
//! No operation of GroveDB puts an aux or a meta record under the
//! prefix of a tree ("A drop takes the records of the subtree in every
//! keyspace"). A subtree that holds one where it leaves is an error of
//! the rule, which has no line for it.
//!
//! A delete that goes on up the tree while the trees it leaves are
//! empty removes a tree above its key only where no record is under
//! that tree's prefix, so nothing stands there to leave, and the rule
//! reads the key of the delete alone.

use std::collections::{BTreeMap, BTreeSet};

use grovedb::Element;
use grovedb_merk::element::{
    decode::ElementDecodeExtensions, tree_type::ElementTreeTypeExtensions,
};
use grovedb_path::SubtreePath;
use grovedb_storage::{flat::SubtreePrefix, FlatStore};
use grovedb_version::version::GroveVersion;

use super::state::{self, Keyspace, NodeKey, Place};
use crate::workload::{BatchOp, Db, Op, Path, StreamEngine, Tx, Write};

/// A line of the rule that a test has the rule get wrong, to hold that
/// a run against such a copy stops ([`Rule::with`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// Nothing leaves where a node is gone or holds no tree.
    KeepsUnderAGoneNode,
    /// The rows of the secondaries stay where their tree leaves.
    KeepsTheRows,
    /// What no link of a changed tree of Merks names stays.
    KeepsWhatNoLinkNames,
    /// Every node of a tree of Merks whose element changed leaves, the
    /// ones its links name among them.
    TakesWhatALinkNames,
    /// What stood under a tree of another type stays under a tree that
    /// keeps flat records.
    KeepsUnderAnotherType,
    /// What stood under a tree that keeps flat records leaves where a
    /// tree of its own type is written over it.
    TakesUnderItsOwnType,
    /// A flat drop leaves no mark.
    PutsNoMark,
    /// The mark stays beside a prefix under which a record is stored.
    KeepsTheMarkBesideARecord,
    /// The mark stays after the drain that reclaimed its drop.
    KeepsTheMarkAfterTheDrain,
    /// A tree that a move brought to a key is taken for one written
    /// over the tree that stood there.
    TakesWhatAMoveBrought,
    /// A tree whose element is the one that stood is passed over,
    /// also where the record that holds the element is another. The
    /// element names the root key of the tree and not the hash of what
    /// the tree holds, so a tree made anew with the root key it had is
    /// passed over with all that it should lose.
    PassesOverByTheElement,
}

/// A subtree as the block held it before a write.
#[derive(Clone, Debug)]
struct Level {
    path: Path,
    /// The keys under which its data keyspace held a record.
    keys: BTreeSet<Vec<u8>>,
    /// How many rows its secondaries held.
    rows: usize,
    /// The keys whose record read as the element of a tree, each with
    /// that element.
    trees: BTreeMap<Vec<u8>, Element>,
    /// Whether the tree at the path keeps flat records.
    flat: bool,
    /// The tags under which the rows of its secondaries are stored,
    /// where the tree is an indexed one.
    axes: Vec<u8>,
}

/// A tree under a key that an operation names, before the operation.
#[derive(Clone, Debug)]
struct Stood {
    element: Element,
    /// The bytes of the record that held the element. Beside the
    /// element they hold the hash of what the tree held.
    record: Vec<u8>,
    /// The subtrees at and below its path, the tree's own first and
    /// each before the ones below it.
    below: Vec<Level>,
}

impl Stood {
    /// Whether anything was stored at or below `path`.
    fn held_below(&self, path: &Path) -> bool {
        let at = |level: &&Level| level.path.starts_with(path);
        let held = |level: &Level| !level.keys.is_empty() || level.rows > 0;
        self.below.iter().filter(at).any(held)
    }

    /// The subtree at `path`, where one stood.
    fn level(&self, path: &Path) -> Option<&Level> {
        self.below.iter().find(|level| level.path == *path)
    }
}

/// What an operation names.
#[derive(Clone, Debug, Default)]
struct Named {
    /// The places that it names with a key of their own.
    keyed: BTreeSet<Path>,
    /// Those of them that a move of a batch names.
    moved: BTreeSet<Path>,
    /// Those of them that it drops flat.
    dropped_flat: BTreeSet<Path>,
    /// The subtrees that it clears.
    cleared: BTreeSet<Path>,
    /// The subtrees that it writes into with no key: by an append, a
    /// clear or a reconciliation.
    written: BTreeSet<Path>,
}

fn joined(path: &[Vec<u8>], key: &[u8]) -> Path {
    let mut joined = path.to_vec();
    joined.push(key.to_vec());
    joined
}

impl Named {
    fn key(&mut self, path: &Path, key: &[u8]) {
        self.keyed.insert(joined(path, key));
    }

    /// What `op` names. Every kind of write is listed, so that a new
    /// one does not compile here until it is placed.
    fn of(op: &Op) -> Self {
        let mut named = Named::default();
        match op {
            Op::Write(write) => named.write(write),
            Op::Batch(_)
            | Op::PartialBatch(_)
            | Op::FlagsBatch(_)
            | Op::FlagsPartialBatch(_)
            | Op::FlagsHandoverBatch(_) => {}
            Op::Read(_) | Op::Commit | Op::FlushPendingDrops | Op::Transaction(_) => {}
        }
        for batch_op in op.batch_ops() {
            match batch_op {
                BatchOp::InsertOrReplace { path, key, .. }
                | BatchOp::InsertOnly { path, key, .. }
                | BatchOp::InsertIfNotExists { path, key, .. }
                | BatchOp::Replace { path, key, .. }
                | BatchOp::Patch { path, key, .. }
                | BatchOp::RefreshReference { path, key, .. }
                | BatchOp::Delete { path, key, .. }
                | BatchOp::DeleteTree { path, key, .. } => named.key(path, key),
                BatchOp::DropFlat { path, key, .. } => {
                    named.key(path, key);
                    named.dropped_flat.insert(joined(path, key));
                }
                BatchOp::Move {
                    path, key, new_key, ..
                } => {
                    for key in [key, new_key] {
                        named.key(path, key);
                        named.moved.insert(joined(path, key));
                    }
                }
                BatchOp::Append { path, .. } => {
                    named.written.insert(path.clone());
                }
            }
        }
        named
    }

    fn write(&mut self, write: &Write) {
        match write {
            Write::Insert { path, key, .. }
            | Write::Delete { path, key }
            | Write::InsertIfNotExists { path, key, .. }
            | Write::InsertIfChanged { path, key, .. }
            | Write::DeleteIfEmptyTree { path, key }
            | Write::DeleteBuilt { path, key }
            | Write::IndexedInsert { path, key, .. }
            | Write::IndexedDelete { path, key, .. }
            | Write::SectionalDelete { path, key }
            | Write::DeleteUpTree { path, key, .. }
            | Write::SectionalDeleteUpTree { path, key, .. }
            | Write::ConvertToBigSumTree { path, key, .. } => self.key(path, key),
            Write::DropFlat { path, key } => {
                self.key(path, key);
                self.dropped_flat.insert(joined(path, key));
            }
            Write::LoadSubtree { path, key, to } => {
                self.key(path, key);
                self.key(path, to);
            }
            Write::ClearSubtree { path } => {
                self.cleared.insert(path.clone());
                self.written.insert(path.clone());
            }
            Write::Append { path, .. }
            | Write::CommitmentInsert { path, .. }
            | Write::ReconcileIndexed { path } => {
                self.written.insert(path.clone());
            }
            Write::PutAux { .. } | Write::DeleteAux { .. } => {}
        }
    }

    /// Whether the operation writes into the subtree at `path`, or into
    /// one below it.
    fn writes_into(&self, path: &Path) -> bool {
        let below = |place: &Path| place.len() > path.len() && place.starts_with(path);
        self.keyed.iter().any(below) || self.written.iter().any(|at| at.starts_with(path))
    }

    /// Whether the operation names a place at, above or below `path`.
    fn touches(&self, path: &Path) -> bool {
        let near = |place: &Path| place.starts_with(path) || path.starts_with(place);
        self.keyed.iter().any(near) || self.written.iter().any(near)
    }
}

/// What a block held, before an operation, under the keys that the
/// operation names.
#[derive(Clone, Debug)]
pub struct Before {
    named: Named,
    /// The trees under those keys, each by its path: a tree before the
    /// trees below it.
    stood: BTreeMap<Path, Stood>,
}

/// What a write made leave.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Left {
    /// How many records and rows left.
    pub records: u64,
    /// The trees at or below which they left.
    pub places: Vec<Path>,
    /// The trees that keep flat records of which the rule cannot tell
    /// what left: nothing was taken there.
    pub untold: Vec<Path>,
    /// The subtrees that stay stored where the tree above them left:
    /// each under a key of a tree that keeps flat records which holds
    /// a record that reads as no element (line 6).
    pub kept: Vec<Path>,
}

/// A mark of a flat drop: the place of the dropped tree, and the tag of
/// the secondary whose prefix it stands beside, or none for the prefix
/// of the tree's own path.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Mark {
    place: Path,
    secondary: Option<u8>,
}

impl Mark {
    fn marked(&self) -> Place {
        Place {
            path: self.place.clone(),
            secondary: self.secondary,
            data: Keyspace::Nodes,
        }
    }

    /// The prefix beside the marked one: the next, which is the prefix
    /// of no subtree.
    fn beside(&self) -> SubtreePrefix {
        let mut prefix = state::prefix(&self.marked());
        for byte in prefix.iter_mut().rev() {
            let (next, carried) = byte.overflowing_add(1);
            *byte = next;
            if !carried {
                break;
            }
        }
        prefix
    }
}

/// The key of the record that stands for a mark, and its bytes.
const MARK_KEY: [u8; 1] = [0];
const MARK: &[u8] = b"left behind";

/// The rule, with the marks of the flat drops that it follows.
#[derive(Clone, Debug, Default)]
pub struct Rule {
    marks: Vec<Mark>,
    fault: Option<Fault>,
}

/// What stands under a key.
enum Under {
    Nothing,
    /// A record that reads as no element.
    NoElement,
    /// An element, with the bytes of its record.
    Element(Element, Vec<u8>),
}

fn data(path: &Path) -> Place {
    Place {
        path: path.clone(),
        secondary: None,
        data: Keyspace::Nodes,
    }
}

/// The record under the last segment of `place` in the subtree above
/// it, by one read.
fn under<'db, E: StreamEngine>(
    db: &'db Db<E>,
    transaction: &Tx<'db, E>,
    place: &Path,
    grove_version: &GroveVersion,
) -> Result<Under, String> {
    let Some((key, path)) = place.split_last() else {
        return Ok(Under::Nothing);
    };
    let segments: Vec<&[u8]> = path.iter().map(Vec::as_slice).collect();
    let handle = db
        .engine()
        .subtree(SubtreePath::from(segments.as_slice()), None, transaction)
        .unwrap();
    let held = FlatStore::get(&handle, key)
        .unwrap()
        .map_err(|error| format!("reading the record under a key: {error}"))?;
    Ok(match held {
        None => Under::Nothing,
        Some(bytes) => match Element::raw_decode(&bytes, grove_version) {
            Ok(element) => Under::Element(element, bytes),
            Err(_) => Under::NoElement,
        },
    })
}

/// The records of the data keyspace of the subtree at `path`, each by
/// its key and its bytes, and the first aux or meta record there, if it
/// holds one.
type Records = (Vec<(Vec<u8>, Vec<u8>)>, Option<String>);

fn records<'db, E: StreamEngine>(
    db: &'db Db<E>,
    transaction: &Tx<'db, E>,
    path: &Path,
) -> Result<Records, String> {
    let mut listed = Vec::new();
    state::list(db.engine(), transaction, &data(path), true, &mut listed)?;
    let mut records = Vec::new();
    let mut other = None;
    for record in listed {
        match record.keyspace {
            Keyspace::Nodes => records.push((record.key, record.value)),
            _ => other = other.or_else(|| Some(record.text())),
        }
    }
    Ok((records, other))
}

/// The subtree at `path` as the block holds it, under the tree with
/// the element `tree`, or under one that is not asked for: of that one
/// no row of a secondary is counted.
fn level<'db, E: StreamEngine>(
    db: &'db Db<E>,
    transaction: &Tx<'db, E>,
    path: &Path,
    tree: Option<&Element>,
    grove_version: &GroveVersion,
) -> Result<Level, String> {
    let flat = tree.is_some_and(|tree| tree.uses_non_merk_data_storage());
    let axes = tree.map(state::secondary_tags).unwrap_or_default();
    let (records, _) = records(db, transaction, path)?;
    let rows = state::secondary_keys(db, transaction, path, &axes)?;
    let mut trees = BTreeMap::new();
    for (key, bytes) in &records {
        if let Ok(element) = Element::raw_decode(bytes, grove_version)
            && element.is_any_tree()
        {
            trees.insert(key.clone(), element);
        }
    }
    Ok(Level {
        path: path.clone(),
        keys: records.into_iter().map(|(key, _)| key).collect(),
        rows: rows.len(),
        trees,
        flat,
        axes,
    })
}

/// The subtrees at and below `place`, where the tree with the element
/// `tree` stands: the one at the place, the one under every key there
/// that holds the element of a tree, and so on down.
fn below<'db, E: StreamEngine>(
    db: &'db Db<E>,
    transaction: &Tx<'db, E>,
    (place, tree): (&Path, &Element),
    grove_version: &GroveVersion,
) -> Result<Vec<Level>, String> {
    let mut levels: Vec<Level> = Vec::new();
    let mut next = vec![(place.clone(), tree.clone())];
    while let Some((path, tree)) = next.pop() {
        let level = level(db, transaction, &path, Some(&tree), grove_version)?;
        let under = |(key, element): (&Vec<u8>, &Element)| (joined(&path, key), element.clone());
        next.extend(level.trees.iter().map(under));
        levels.push(level);
    }
    levels.sort_by(|one, other| one.path.cmp(&other.path));
    Ok(levels)
}

/// One pass of [`Rule::after`] over the trees that stood.
struct Pass<'a, 'db, E: StreamEngine> {
    db: &'db Db<E>,
    transaction: &'a Tx<'db, E>,
    grove_version: &'a GroveVersion,
    named: &'a Named,
    fault: Option<Fault>,
    left: Left,
    /// The subtrees that a tree above them has decided.
    settled: BTreeSet<Path>,
}

impl<'db, E: StreamEngine> Pass<'_, 'db, E> {
    fn took(&mut self, at: &Path, records: usize) {
        if records > 0 {
            self.left.records += records as u64;
            if !self.left.places.contains(at) {
                self.left.places.push(at.clone());
            }
        }
    }

    /// Takes the records `keys` of the subtree at `path`.
    fn take(&mut self, path: &Path, keys: Vec<Vec<u8>>) -> Result<(), String> {
        let keys: Vec<NodeKey> = keys.into_iter().map(|key| (path.clone(), key)).collect();
        let taken: Vec<&NodeKey> = keys.iter().collect();
        state::take_away(self.db, self.transaction, &taken)?;
        self.took(path, keys.len());
        Ok(())
    }

    /// Takes the rows `rows` of the secondaries under `path`.
    fn take_rows(&mut self, path: &Path, rows: Vec<(u8, Vec<u8>)>) -> Result<(), String> {
        if self.fault == Some(Fault::KeepsTheRows) {
            return Ok(());
        }
        state::take_away_rows(self.db, self.transaction, path, &rows)?;
        self.took(path, rows.len());
        Ok(())
    }

    /// Line 1: everything at and below `place` leaves, by the subtrees
    /// that stood there.
    fn leave_all(&mut self, stood: &Stood, place: &Path) -> Result<(), String> {
        for level in &stood.below {
            if !level.path.starts_with(place) {
                continue;
            }
            self.settled.insert(level.path.clone());
            let (held, other) = records(self.db, self.transaction, &level.path)?;
            if let Some(other) = other {
                return Err(format!("no line of the rule for what leaves here: {other}"));
            }
            // Line 6: under a key of a tree that keeps flat records
            // which holds a record of the tree, a subtree stays.
            for (key, bytes) in held.iter().filter(|_| level.flat) {
                if Element::raw_decode(bytes, self.grove_version).is_ok() {
                    continue;
                }
                let under = joined(&level.path, key);
                let (stays, _) = records(self.db, self.transaction, &under)?;
                if !stays.is_empty() && !self.left.kept.contains(&under) {
                    self.left.kept.push(under);
                }
            }
            let rows = state::secondary_keys(self.db, self.transaction, &level.path, &level.axes)?;
            self.take_rows(&level.path, rows)?;
            self.take(&level.path, held.into_iter().map(|(key, _)| key).collect())?;
        }
        Ok(())
    }

    /// A tree that keeps flat records stands at `place` where what
    /// stood has to leave: it leaves, unless the write wrote into the
    /// tree as well.
    fn leave_under_flat(
        &mut self,
        stood: &Stood,
        place: &Path,
        is: &Element,
    ) -> Result<(), String> {
        self.settle(stood, place);
        if !stood.held_below(place) {
            return Ok(());
        }
        let appended = is.non_merk_entry_count().unwrap_or(0) > 0;
        if appended || self.named.writes_into(place) {
            self.left.untold.push(place.clone());
            return Ok(());
        }
        self.leave_all(stood, place)
    }

    /// Marks every subtree that stood at and below `place` as decided.
    fn settle(&mut self, stood: &Stood, place: &Path) {
        let at = |level: &&Level| level.path.starts_with(place);
        let paths = stood
            .below
            .iter()
            .filter(at)
            .map(|level| level.path.clone());
        self.settled.extend(paths);
    }

    /// Line 2, for the tree of Merks with the element `is` that stands
    /// at `place`: the nodes and rows there that no link of the element
    /// names leave, and so does each subtree that stood under a node
    /// which no link leads to.
    fn leave_unlinked(&mut self, stood: &Stood, place: &Path, is: &Element) -> Result<(), String> {
        let (db, transaction, version) = (self.db, self.transaction, self.grove_version);
        let led = state::led_to_at(db, transaction, place, is, version)?;
        let takes_all = self.fault == Some(Fault::TakesWhatALinkNames);
        let named =
            |tag: Option<u8>, key: &Vec<u8>| !takes_all && led.contains(&(tag, key.clone()));
        let (records, _) = records(db, transaction, place)?;
        // The rows under the axes of the tree that stood, and of the
        // one that stands.
        let mut axes = state::secondary_tags(&stood.element);
        axes.extend(state::secondary_tags(is));
        axes.sort_unstable();
        axes.dedup();
        let rows = state::secondary_keys(db, transaction, place, &axes)?;
        let rows = rows
            .into_iter()
            .filter(|(tag, key)| !named(Some(*tag), key));
        self.take_rows(place, rows.collect())?;
        let unlinked = records.into_iter().map(|(key, _)| key);
        self.take(place, unlinked.filter(|key| !named(None, key)).collect())?;
        let Some(level) = stood.level(place) else {
            return Ok(());
        };
        // A node that stood and that the write does not name: a link
        // leads to it still where the tree was written on, and none
        // where it was made anew.
        let unnamed = |key: &&Vec<u8>| !self.named.keyed.contains(&joined(place, key));
        let made_anew = level.keys.iter().find(unnamed);
        let made_anew = made_anew.map(|key| !led.contains(&(None, key.clone())));
        for (key, was) in &level.trees {
            let child = joined(place, key);
            if self.settled.contains(&child) {
                continue;
            }
            if !led.contains(&(None, key.clone())) {
                self.leave_all(stood, &child)?;
                continue;
            }
            // Under a node that a link leads to, a subtree that the
            // write names has its own turn, and one that it does not
            // name stands as it stood. One thing its own turn cannot
            // see: a tree that keeps flat records of the type that
            // stood, under a tree that was made anew.
            if !self.named.keyed.contains(&child) {
                continue;
            }
            let Under::Element(is, _) = under(db, transaction, &child, version)? else {
                continue;
            };
            let of_its_type = is.is_any_tree()
                && is.uses_non_merk_data_storage()
                && is.tree_type() == was.tree_type();
            match (of_its_type, made_anew) {
                (false, _) | (true, Some(false)) => {}
                (true, Some(true)) => self.leave_under_flat(stood, &child, &is)?,
                (true, None) => {
                    self.settle(stood, &child);
                    if stood.held_below(&child) {
                        self.left.untold.push(child);
                    }
                }
            }
        }
        Ok(())
    }
}

impl Rule {
    /// The rule.
    pub fn new() -> Self {
        Self::default()
    }

    /// The rule with one of its lines wrong, for a test.
    #[must_use]
    pub fn with(fault: Fault) -> Self {
        Rule {
            marks: Vec::new(),
            fault: Some(fault),
        }
    }

    /// Read before `op`: the trees under the keys that it names, and
    /// under the keys of a subtree that it clears, each with the
    /// subtrees at and below it.
    pub fn before<'db, E: StreamEngine>(
        &self,
        db: &'db Db<E>,
        transaction: &Tx<'db, E>,
        op: &Op,
        grove_version: &GroveVersion,
    ) -> Result<Before, String> {
        let mut named = Named::of(op);
        if self.fault == Some(Fault::TakesWhatAMoveBrought) {
            named.moved.clear();
        }
        let mut places: BTreeSet<Path> = named.keyed.difference(&named.moved).cloned().collect();
        for path in &named.cleared {
            let level = level(db, transaction, path, None, grove_version)?;
            places.extend(level.trees.keys().map(|key| joined(path, key)));
        }
        let mut stood = BTreeMap::new();
        for place in places {
            if let Under::Element(element, record) = under(db, transaction, &place, grove_version)?
                && element.is_any_tree()
            {
                let below = below(db, transaction, (&place, &element), grove_version)?;
                let tree = Stood {
                    element,
                    record,
                    below,
                };
                stood.insert(place, tree);
            }
        }
        Ok(Before { named, stood })
    }

    /// Made after the operation that `before` was read for: takes from
    /// the block what left with it, and says what that was.
    pub fn after<'db, E: StreamEngine>(
        &mut self,
        db: &'db Db<E>,
        transaction: &Tx<'db, E>,
        before: &Before,
        grove_version: &GroveVersion,
    ) -> Result<Left, String> {
        let mut pass = Pass {
            db,
            transaction,
            grove_version,
            named: &before.named,
            fault: self.fault,
            left: Left::default(),
            settled: BTreeSet::new(),
        };
        let mut dropped: Vec<Mark> = Vec::new();
        for (place, stood) in &before.stood {
            if pass.settled.contains(place) {
                continue;
            }
            match under(db, transaction, place, grove_version)? {
                // Line 6.
                Under::NoElement => {}
                // The record is the one that stood. It holds the hash
                // of what the tree held, so the tree holds that still,
                // and nothing came to leave with it.
                Under::Element(_, record) if record == stood.record => {}
                Under::Element(is, _)
                    if pass.fault == Some(Fault::PassesOverByTheElement) && is == stood.element => {
                }
                Under::Element(is, _) if is.is_any_tree() => {
                    if !is.uses_non_merk_data_storage() {
                        // Line 2.
                        if pass.fault != Some(Fault::KeepsWhatNoLinkNames) {
                            pass.leave_unlinked(stood, place, &is)?;
                        }
                    } else if is.tree_type() == stood.element.tree_type() {
                        // Line 3, over its own type.
                        if pass.fault == Some(Fault::TakesUnderItsOwnType) {
                            pass.leave_all(stood, place)?;
                        }
                    } else if pass.fault != Some(Fault::KeepsUnderAnotherType) {
                        pass.leave_under_flat(stood, place, &is)?;
                    }
                }
                // Line 1.
                Under::Nothing | Under::Element(..) => {
                    if pass.fault == Some(Fault::KeepsUnderAGoneNode) {
                        continue;
                    }
                    let marks = match before.named.dropped_flat.contains(place) {
                        true => held_by_prefix(db, transaction, place, &stood.element)?,
                        false => Vec::new(),
                    };
                    pass.leave_all(stood, place)?;
                    dropped.extend(marks);
                }
            }
        }
        let left = pass.left;
        // Line 4: the marks of the drops of this write whose record is
        // pending now, and the marks that the write came near.
        if self.fault != Some(Fault::PutsNoMark) {
            for mark in dropped {
                if !self.marks.contains(&mark) {
                    self.marks.push(mark);
                }
            }
            self.stand(db, transaction, &before.named)?;
        }
        Ok(left)
    }

    /// Has each mark that `named` touches stand, or not: it stands
    /// while the record of its drop is pending as the block sees it and
    /// nothing is stored under its prefix.
    fn stand<'db, E: StreamEngine>(
        &self,
        db: &'db Db<E>,
        transaction: &Tx<'db, E>,
        named: &Named,
    ) -> Result<(), String> {
        let touched: Vec<&Mark> = self
            .marks
            .iter()
            .filter(|mark| named.touches(&mark.place))
            .collect();
        if touched.is_empty() {
            return Ok(());
        }
        let pending = state::pending_drop_paths(db, transaction)?;
        for mark in touched {
            if !pending.contains(&mark.place) {
                continue;
            }
            let beside_a_record = self.fault == Some(Fault::KeepsTheMarkBesideARecord);
            let wanted = beside_a_record || !holds_a_record(db, transaction, &mark.marked())?;
            let handle = db
                .engine()
                .immediate_subtree_by_prefix(mark.beside(), transaction)
                .unwrap();
            let stands = FlatStore::get(&handle, MARK_KEY)
                .unwrap()
                .map_err(|error| format!("reading a mark: {error}"))?
                .is_some();
            if wanted && !stands {
                FlatStore::put(&handle, MARK_KEY, MARK, None)
                    .unwrap()
                    .map_err(|error| format!("putting a mark: {error}"))?;
            }
            if !wanted && stands {
                FlatStore::delete(&handle, MARK_KEY, None)
                    .unwrap()
                    .map_err(|error| format!("taking a mark: {error}"))?;
            }
        }
        Ok(())
    }

    /// Made after a drain of the pending drops: takes the marks of the
    /// drops that it reclaimed, in a commit of its own, and says how
    /// many. A mark is taken where committed state holds it and holds
    /// no pending record of its drop. One whose drop no block sees as
    /// pending any more is followed no longer.
    pub fn drained<'db, E: StreamEngine>(
        &mut self,
        db: &'db Db<E>,
        block: &Tx<'db, E>,
    ) -> Result<u64, String> {
        if self.marks.is_empty() || self.fault == Some(Fault::KeepsTheMarkAfterTheDrain) {
            return Ok(0);
        }
        let transaction = db.start_transaction();
        let pending = state::pending_drop_paths(db, &transaction)?;
        let mut taken = 0;
        for mark in &self.marks {
            if pending.contains(&mark.place) {
                continue;
            }
            let handle = db
                .engine()
                .immediate_subtree_by_prefix(mark.beside(), &transaction)
                .unwrap();
            let held = FlatStore::get(&handle, MARK_KEY)
                .unwrap()
                .map_err(|error| format!("reading a mark: {error}"))?;
            if held.is_some() {
                FlatStore::delete(&handle, MARK_KEY, None)
                    .unwrap()
                    .map_err(|error| format!("taking a mark: {error}"))?;
                taken += 1;
            }
        }
        if taken > 0 {
            db.commit_transaction(transaction)
                .unwrap()
                .map_err(|error| format!("committing the marks taken: {error}"))?;
        }
        let in_the_block = state::pending_drop_paths(db, block)?;
        self.marks
            .retain(|mark| pending.contains(&mark.place) || in_the_block.contains(&mark.place));
        Ok(taken)
    }
}

/// Whether a record is stored in the data keyspace of `place`.
fn holds_a_record<'db, E: StreamEngine>(
    db: &'db Db<E>,
    transaction: &Tx<'db, E>,
    place: &Place,
) -> Result<bool, String> {
    let mut listed = Vec::new();
    state::list(db.engine(), transaction, place, true, &mut listed)?;
    Ok(listed
        .iter()
        .any(|record| record.keyspace == Keyspace::Nodes))
}

/// The marks of a flat drop of the tree with the element `tree` at
/// `place`: one for each prefix of the tree, its own and those of its
/// secondaries, under which the block holds a record.
fn held_by_prefix<'db, E: StreamEngine>(
    db: &'db Db<E>,
    transaction: &Tx<'db, E>,
    place: &Path,
    tree: &Element,
) -> Result<Vec<Mark>, String> {
    let mut marks = Vec::new();
    let own = Mark {
        place: place.clone(),
        secondary: None,
    };
    if holds_a_record(db, transaction, &own.marked())? {
        marks.push(own);
    }
    let rows = state::secondary_keys(db, transaction, place, &state::secondary_tags(tree))?;
    let tags: BTreeSet<u8> = rows.into_iter().map(|(tag, _)| tag).collect();
    marks.extend(tags.into_iter().map(|tag| Mark {
        place: place.clone(),
        secondary: Some(tag),
    }));
    Ok(marks)
}

#[cfg(test)]
mod tests {
    use grovedb::{GroveDb, RocksDbEngine};
    use grovedb_version::version::GROVE_VERSIONS;

    use super::*;
    use crate::{
        diff::pair::testing::scratch,
        golden::{run::Runner, step::Outcome},
        workload::{
            zoo::{record_keys, AppendKind},
            AppendEntry, IndexedTree, Query, QueryItem, Read,
        },
    };

    type Grove = GroveDb<RocksDbEngine>;

    fn path(segments: &[&[u8]]) -> Path {
        segments.iter().map(|segment| segment.to_vec()).collect()
    }

    fn insert(at: &[&[u8]], key: &[u8], element: Element) -> Op {
        Op::Write(Write::Insert {
            path: path(at),
            key: key.to_vec(),
            element,
        })
    }

    fn put(at: &[&[u8]], key: &[u8], element: Element) -> BatchOp {
        BatchOp::InsertOrReplace {
            path: path(at),
            key: key.to_vec(),
            element,
        }
    }

    fn item(byte: u8) -> Element {
        Element::new_item(vec![byte; 4])
    }

    fn open() -> (tempfile::TempDir, Grove) {
        let dir = scratch();
        let db = GroveDb::open_with_engine(dir.path()).expect("a database");
        (dir, db)
    }

    /// Applies `op`, which the grove has to take, with `rule` around it
    /// where one is given, and says what left.
    fn applied<'db>(
        rule: Option<&mut Rule>,
        db: &'db Grove,
        runner: &mut Runner<'db, RocksDbEngine>,
        op: &Op,
        version: &GroveVersion,
    ) -> Left {
        let read = |rule: &&mut Rule| {
            let block = runner.transactions().block();
            rule.before(db, block, op, version)
                .expect("the block is read")
        };
        let before = rule.as_ref().map(read);
        let observed = runner.step(op).expect("a step");
        assert!(!observed.step.failed(), "{op:?}: {:?}", observed.remarks);
        let (Some(rule), Some(before)) = (rule, before) else {
            return Left::default();
        };
        let block = runner.transactions().block();
        let left = rule
            .after(db, block, &before, version)
            .expect("what left is taken");
        if matches!(op, Op::FlushPendingDrops) {
            rule.drained(db, block).expect("the marks are taken");
        }
        left
    }

    /// The keys under which the block of `runner` holds a record in the
    /// subtree at `at`.
    fn held<'db>(
        db: &'db Grove,
        runner: &Runner<'db, RocksDbEngine>,
        at: &[&[u8]],
    ) -> Vec<Vec<u8>> {
        let block = runner.transactions().block();
        let (records, _) = records(db, block, &path(at)).expect("a listing");
        records.into_iter().map(|(key, _)| key).collect()
    }

    /// The tree `t` at the root with two items and the tree `c`, which
    /// holds an item.
    fn a_tree_with_a_tree() -> Vec<Op> {
        vec![
            insert(&[], b"t", Element::empty_tree()),
            insert(&[b"t"], b"a", item(1)),
            insert(&[b"t"], b"b", item(2)),
            insert(&[b"t"], b"c", Element::empty_tree()),
            insert(&[b"t", b"c"], b"x", item(3)),
            Op::Commit,
        ]
    }

    /// A grove that was given `ops` and then `last`, the rule `rule`
    /// around each where one is given: what `last` made leave, and what
    /// the block holds under each of `at`.
    fn after_the_last(
        rule: Option<Rule>,
        version: &'static GroveVersion,
        ops: &[Op],
        last: &Op,
        at: &[&[&[u8]]],
    ) -> (Left, Vec<Vec<Vec<u8>>>) {
        let (_dir, db) = open();
        let mut rule = rule;
        let mut runner = Runner::new(&db, version).expect("a runner");
        for op in ops {
            applied(rule.as_mut(), &db, &mut runner, op, version);
        }
        let left = applied(rule.as_mut(), &db, &mut runner, last, version);
        let held = at.iter().map(|at| held(&db, &runner, at)).collect();
        (left, held)
    }

    fn keys(keys: &[&[u8]]) -> Vec<Vec<u8>> {
        keys.iter().map(|key| key.to_vec()).collect()
    }

    /// Line 1. A batch's plain delete of a tree, and an item put over
    /// it, leave on RocksDB what the tree held and what the tree in it
    /// held. With the rule around the write all of it leaves, and the
    /// rule says so; with the line left out it stays.
    #[test]
    fn everything_under_a_node_that_is_gone_or_holds_no_tree_leaves() {
        let removals = [
            Op::Batch(vec![BatchOp::Delete {
                path: Vec::new(),
                key: b"t".to_vec(),
            }]),
            Op::Batch(vec![put(&[], b"t", item(9))]),
        ];
        let at: [&[&[u8]]; 2] = [&[b"t"], &[b"t", b"c"]];
        let kept = vec![keys(&[b"a", b"b", b"c"]), keys(&[b"x"])];
        for version in GROVE_VERSIONS.iter() {
            for removal in &removals {
                let number = version.protocol_version;
                let ops = a_tree_with_a_tree();
                let (left, held) = after_the_last(None, version, &ops, removal, &at);
                assert_eq!(left, Left::default());
                assert_eq!(held, kept, "RocksDB keeps them, {removal:?} on {number}");

                let rule = Some(Rule::new());
                let (left, held) = after_the_last(rule, version, &ops, removal, &at);
                assert_eq!(held, vec![keys(&[]), keys(&[])], "{removal:?} on {number}");
                let places = vec![path(&[b"t"]), path(&[b"t", b"c"])];
                let all = Left {
                    records: 4,
                    places,
                    ..Left::default()
                };
                assert_eq!(left, all, "{removal:?} on {number}");

                let rule = Some(Rule::with(Fault::KeepsUnderAGoneNode));
                let (left, held) = after_the_last(rule, version, &ops, removal, &at);
                assert_eq!((left, held), (Left::default(), kept.clone()));
            }
        }
    }

    /// Line 1, the rows. An indexed tree that is dropped flat keeps its
    /// rows on RocksDB until the drain. With the rule they leave with
    /// the tree, and with the line left out they stay.
    #[test]
    fn the_rows_of_an_indexed_tree_leave_with_it() {
        let version = GROVE_VERSIONS.last().expect("a grove version");
        let ops = [
            insert(&[], b"i", Element::empty_provable_count_indexed_tree()),
            Op::Write(Write::IndexedInsert {
                path: path(&[b"i"]),
                key: b"entry".to_vec(),
                element: Element::empty_count_tree(),
                tree: IndexedTree::Count,
            }),
            Op::Commit,
        ];
        let drop = Op::Write(Write::DropFlat {
            path: Vec::new(),
            key: b"i".to_vec(),
        });
        let rows = |rule: Option<Rule>| {
            let (_dir, db) = open();
            let mut rule = rule;
            let mut runner = Runner::new(&db, version).expect("a runner");
            for op in ops.iter().chain([&drop]) {
                applied(rule.as_mut(), &db, &mut runner, op, version);
            }
            let block = runner.transactions().block();
            let axes = state::secondary_tags(&Element::empty_provable_count_indexed_tree());
            let rows = state::secondary_keys(&db, block, &path(&[b"i"]), &axes).expect("the rows");
            (rows.len(), held(&db, &runner, &[b"i"]).len())
        };
        let (rows_kept, nodes_kept) = rows(None);
        assert!(rows_kept > 0 && nodes_kept > 0, "RocksDB keeps both");
        assert_eq!(rows(Some(Rule::new())), (0, 0));
        assert_eq!(rows(Some(Rule::with(Fault::KeepsTheRows))), (rows_kept, 0));
    }

    /// Line 2. A batch that makes a tree anew over a tree and writes
    /// into it leaves on RocksDB the nodes of the tree that stood, which
    /// no link of the new tree names, and what the tree in it held.
    /// With the rule they leave and the node that the batch put stays.
    /// A write that names the tree and does not make it anew takes
    /// nothing.
    #[test]
    fn what_no_link_of_a_tree_of_merks_names_leaves() {
        let anew = Op::Batch(vec![
            put(&[], b"t", Element::empty_tree()),
            put(&[b"t"], b"d", item(4)),
        ]);
        let at: [&[&[u8]]; 2] = [&[b"t"], &[b"t", b"c"]];
        for version in GROVE_VERSIONS.iter() {
            let number = version.protocol_version;
            let ops = a_tree_with_a_tree();
            let (_, held) = after_the_last(None, version, &ops, &anew, &at);
            let kept = vec![keys(&[b"a", b"b", b"c", b"d"]), keys(&[b"x"])];
            assert_eq!(held, kept, "RocksDB keeps them on {number}");

            let (left, held) = after_the_last(Some(Rule::new()), version, &ops, &anew, &at);
            assert_eq!(held, vec![keys(&[b"d"]), keys(&[])], "on {number}");
            assert_eq!(left.records, 4, "on {number}");
            assert!(left.untold.is_empty(), "on {number}");

            let rule = Some(Rule::with(Fault::KeepsWhatNoLinkNames));
            let (left, held) = after_the_last(rule, version, &ops, &anew, &at);
            assert_eq!((left, held), (Left::default(), kept));

            let rule = Some(Rule::with(Fault::TakesWhatALinkNames));
            let (_, held) = after_the_last(rule, version, &ops, &anew, &at);
            assert_eq!(held, vec![keys(&[]), keys(&[])], "on {number}");

            let again = Op::Write(Write::InsertIfNotExists {
                path: Vec::new(),
                key: b"t".to_vec(),
                element: Element::empty_tree(),
                return_existing: false,
            });
            let (left, held) = after_the_last(Some(Rule::new()), version, &ops, &again, &at);
            let stands = vec![keys(&[b"a", b"b", b"c"]), keys(&[b"x"])];
            assert_eq!((left, held), (Left::default(), stands), "on {number}");
        }
    }

    /// A tree that keeps flat records, `log`, with a record of its own.
    fn a_filled_log() -> Vec<Op> {
        vec![
            insert(&[], b"log", Element::empty_mmr_tree()),
            Op::Write(Write::Append {
                path: path(&[b"log"]),
                entry: AppendEntry::Mmr(vec![9; 40]),
            }),
            Op::Commit,
        ]
    }

    /// Line 3. A tree of its own type written over a tree that keeps
    /// flat records keeps the records, and one of another type loses
    /// them.
    #[test]
    fn what_stood_under_a_tree_of_flat_records_leaves_under_another_type_alone() {
        let version = GROVE_VERSIONS.last().expect("a grove version");
        let ops = a_filled_log();
        let at: [&[&[u8]]; 1] = [&[b"log"]];
        let records = after_the_last(None, version, &ops[..2], &ops[2], &at).1;
        assert!(!records[0].is_empty());

        let own = Op::Batch(vec![put(&[], b"log", Element::empty_mmr_tree())]);
        let (left, held) = after_the_last(Some(Rule::new()), version, &ops, &own, &at);
        assert_eq!((left, &held), (Left::default(), &records));
        let rule = Some(Rule::with(Fault::TakesUnderItsOwnType));
        let (_, held) = after_the_last(rule, version, &ops, &own, &at);
        assert_eq!(held, vec![keys(&[])]);

        let another = Op::Batch(vec![put(&[], b"log", Element::empty_dense_tree(4))]);
        let (_, held) = after_the_last(None, version, &ops, &another, &at);
        assert_eq!(held, records, "RocksDB keeps them");
        let (left, held) = after_the_last(Some(Rule::new()), version, &ops, &another, &at);
        assert_eq!(held, vec![keys(&[])]);
        assert_eq!(left.places, vec![path(&[b"log"])]);
        let rule = Some(Rule::with(Fault::KeepsUnderAnotherType));
        let (left, held) = after_the_last(rule, version, &ops, &another, &at);
        assert_eq!((left, &held), (Left::default(), &records));
    }

    /// A tree that keeps flat records, of the type that stood, under a
    /// tree of Merks that the same batch names. Where the tree above
    /// was made anew, which a node of it that the batch does not name
    /// shows by having no link lead to it, what stood under the tree
    /// below leaves with it. Where the batch names every node that the
    /// tree above held, the rule cannot tell: it takes nothing and says
    /// so. GroveDB makes the tree above anew in every batch that states
    /// it and writes below it, also where it states the tree only if
    /// none is there, so no operation of it shows a tree above that
    /// was written on.
    #[test]
    fn a_tree_of_its_own_type_under_a_named_tree_leaves_with_a_tree_made_anew() {
        let version = GROVE_VERSIONS.last().expect("a grove version");
        let filled = |beside: bool| {
            let mut ops = vec![insert(&[], b"t", Element::empty_tree())];
            if beside {
                ops.push(insert(&[b"t"], b"a", item(1)));
            }
            ops.extend([
                insert(&[b"t"], b"log", Element::empty_mmr_tree()),
                Op::Write(Write::Append {
                    path: path(&[b"t", b"log"]),
                    entry: AppendEntry::Mmr(vec![9; 40]),
                }),
                Op::Commit,
            ]);
            ops
        };
        let at: [&[&[u8]]; 2] = [&[b"t"], &[b"t", b"log"]];
        let below = put(&[b"t"], b"log", Element::empty_mmr_tree());
        let anew = Op::Batch(vec![put(&[], b"t", Element::empty_tree()), below.clone()]);
        let if_none = BatchOp::InsertIfNotExists {
            path: Vec::new(),
            key: b"t".to_vec(),
            element: Element::empty_tree(),
        };
        let anew_if_none = Op::Batch(vec![if_none, below]);

        let ops = filled(true);
        let (_, kept) = after_the_last(None, version, &ops, &anew, &at);
        assert_eq!(kept[0], keys(&[b"a", b"log"]), "RocksDB keeps them");
        let records = kept[1].clone();
        assert!(!records.is_empty());

        for batch in [&anew, &anew_if_none] {
            let (left, held) = after_the_last(Some(Rule::new()), version, &ops, batch, &at);
            assert_eq!(held, vec![keys(&[b"log"]), keys(&[])], "{batch:?}");
            assert_eq!(left.records, 1 + records.len() as u64, "{batch:?}");
            assert!(left.untold.is_empty(), "{batch:?}");
        }

        let ops = filled(false);
        let (left, held) = after_the_last(Some(Rule::new()), version, &ops, &anew, &at);
        let untold = Left {
            untold: vec![path(&[b"t", b"log"])],
            ..Left::default()
        };
        assert_eq!(left, untold);
        assert_eq!(held, vec![keys(&[b"log"]), records]);
    }

    /// Two keys at the root, the first with a prefix after the root
    /// tree's and the second with one after the first's: of the trees
    /// under them and the root tree, the second is the last on the line
    /// of the column, and nothing but its records follows the first's.
    fn two_keys_in_the_order_of_the_line() -> (Vec<u8>, Vec<u8>) {
        let prefix = |at: &[&[u8]]| state::prefix(&data(&path(at)));
        let root = prefix(&[]);
        let named: Vec<Vec<u8>> = (0u8..32).map(|number| vec![b'k', number]).collect();
        for first in &named {
            for second in &named {
                let (first_prefix, second_prefix) = (prefix(&[first]), prefix(&[second]));
                if root < first_prefix && first_prefix < second_prefix {
                    return (first.clone(), second.clone());
                }
            }
        }
        panic!("no two of the keys are in that order");
    }

    /// The rows that a read of the tree under `key` from right to left,
    /// which ends past its last key, answers.
    fn read_past_the_last_key<'db>(runner: &mut Runner<'db, RocksDbEngine>, key: &[u8]) -> Outcome {
        let read = Op::Read(Read::Query(Query {
            path: vec![key.to_vec()],
            items: vec![QueryItem::RangeTo(vec![9])],
            subquery_path: None,
            subquery_all: false,
            limit: None,
            left_to_right: false,
            raw: true,
        }));
        runner.step(&read).expect("a step").step.outcome
    }

    /// What the read of the tree beside a dropped tree, or of the tree
    /// made again at the dropped path, answers at each point of a
    /// history, with `rule` around its writes where one is given: after
    /// the flat drop; after a tree was made again at the path and holds
    /// a record, for the tree beside it and for the tree itself; after
    /// that tree was emptied and removed again; and after the drain.
    fn answers_around_a_flat_drop(rule: Option<Rule>) -> Vec<Outcome> {
        let version = GROVE_VERSIONS.last().expect("a grove version");
        let (beside, dropped) = two_keys_in_the_order_of_the_line();
        let (beside, dropped) = (beside.as_slice(), dropped.as_slice());
        let delete = |at: &[&[u8]], key: &[u8]| {
            Op::Write(Write::Delete {
                path: path(at),
                key: key.to_vec(),
            })
        };
        let mut filled = vec![insert(&[], beside, Element::empty_tree())];
        filled.extend((1..=3u8).map(|key| insert(&[beside], &[key], item(key))));
        filled.extend([
            insert(&[], dropped, Element::empty_mmr_tree()),
            Op::Write(Write::Append {
                path: path(&[dropped]),
                entry: AppendEntry::Mmr(vec![9; 40]),
            }),
            Op::Commit,
            Op::Write(Write::DropFlat {
                path: Vec::new(),
                key: dropped.to_vec(),
            }),
        ]);
        let made_again = vec![
            insert(&[], dropped, Element::empty_tree()),
            insert(&[dropped], &[1], item(1)),
        ];
        let removed = BatchOp::Delete {
            path: Vec::new(),
            key: dropped.to_vec(),
        };
        let emptied = vec![delete(&[dropped], &[1]), Op::Batch(vec![removed])];
        let drained = vec![Op::Commit, Op::FlushPendingDrops];
        let history = [
            (filled, beside),
            (made_again, beside),
            (Vec::new(), dropped),
            (emptied, beside),
            (drained, beside),
        ];
        let (_dir, db) = open();
        let mut rule = rule;
        let mut runner = Runner::new(&db, version).expect("a runner");
        let mut answers = Vec::new();
        for (ops, read) in history {
            for op in &ops {
                applied(rule.as_mut(), &db, &mut runner, op, version);
            }
            answers.push(read_past_the_last_key(&mut runner, read));
        }
        answers
    }

    /// Line 4. RocksDB keeps the records of a tree that was dropped
    /// flat until the drain, and the read of the tree before it on the
    /// line, from right to left past its last key, steps back from them
    /// onto its rows. The copy has lost them, and its mark stands for
    /// them: with the rule the read of the tree beside answers at every
    /// point what RocksDB answers, and after the drain nothing, as on
    /// RocksDB. The tree that is made again at the dropped path is the
    /// last on the line: its own read past its last key answers
    /// nothing, since no mark is counted by the cursor of its own
    /// prefix. Each fault of the line changes one of the answers.
    #[test]
    fn a_mark_stands_for_the_records_of_a_flat_drop_until_the_drain() {
        let rocksdb = answers_around_a_flat_drop(None);
        let copy = answers_around_a_flat_drop(Some(Rule::new()));
        let rows = &rocksdb[0];
        let nothing = &rocksdb[4];
        assert_ne!(rows, nothing);
        assert_eq!(rocksdb[1], *rows);
        assert_eq!(rocksdb[3], *rows);
        for point in [0, 1, 3, 4] {
            assert_eq!(copy[point], rocksdb[point], "at point {point}");
        }
        assert_eq!(copy[2], *nothing);

        let with = |fault: Fault| answers_around_a_flat_drop(Some(Rule::with(fault)));
        let no_mark = with(Fault::PutsNoMark);
        assert_eq!((&no_mark[0], &no_mark[3]), (nothing, nothing));
        let beside_a_record = with(Fault::KeepsTheMarkBesideARecord);
        assert_ne!(beside_a_record[2], *nothing);
        let after_the_drain = with(Fault::KeepsTheMarkAfterTheDrain);
        assert_eq!(after_the_drain[4], *rows);
    }

    /// Line 5. A batch of moves that takes a tree of Merks away and a
    /// tree that keeps flat records to its key: nothing leaves, and
    /// each tree holds under its new key what it held. A rule that
    /// takes the tree at the key for one written over the tree that
    /// stood there finds a tree that keeps flat records over another
    /// type with a record of its own, and cannot tell.
    #[test]
    fn nothing_leaves_at_a_key_that_a_move_brings_a_tree_to() {
        let version = GROVE_VERSIONS.last().expect("a grove version");
        let mut ops = a_filled_log();
        ops.pop();
        ops.extend([
            insert(&[], b"t", Element::empty_tree()),
            insert(&[b"t"], b"a", item(1)),
            Op::Commit,
        ]);
        let step = |key: &[u8], new_key: &[u8]| BatchOp::Move {
            path: Vec::new(),
            key: key.to_vec(),
            new_key: new_key.to_vec(),
        };
        let moves = Op::Batch(vec![step(b"t", b"u"), step(b"log", b"t")]);
        let at: [&[&[u8]]; 3] = [&[b"t"], &[b"u"], &[b"log"]];
        let log: [&[&[u8]]; 1] = [&[b"log"]];
        let records = after_the_last(None, version, &ops[..1], &ops[1], &log).1;
        let (left, held) = after_the_last(Some(Rule::new()), version, &ops, &moves, &at);
        assert_eq!(left, Left::default());
        assert_eq!(held, vec![records[0].clone(), keys(&[b"a"]), keys(&[])]);

        let rule = Some(Rule::with(Fault::TakesWhatAMoveBrought));
        let (left, _) = after_the_last(rule, version, &ops, &moves, &at);
        assert_eq!(left.untold, vec![path(&[b"t"])]);
    }

    /// Line 6. A tree that keeps flat records has a child tree under a
    /// key that it writes a record of its own under, and the child tree
    /// holds an item. The append that writes that record takes nothing,
    /// and a batch's plain delete of the tree afterwards takes the
    /// records of the tree and nothing of what the child tree held.
    #[test]
    fn a_record_under_the_key_of_a_child_tree_takes_nothing() {
        let version = GROVE_VERSIONS.first().expect("a grove version");
        let under = record_keys(AppendKind::Mmr).remove(0);
        let below: [&[u8]; 2] = [b"log", &under];
        let ops = [
            insert(&[], b"log", Element::empty_mmr_tree()),
            Op::Batch(vec![
                put(&[b"log"], &under, Element::empty_tree()),
                put(&below, b"x", item(1)),
            ]),
            Op::Commit,
        ];
        let append = Op::Write(Write::Append {
            path: path(&[b"log"]),
            entry: AppendEntry::Mmr(vec![9; 40]),
        });
        let at: [&[&[u8]]; 2] = [&[b"log"], &below];
        let (left, held) = after_the_last(Some(Rule::new()), version, &ops, &append, &at);
        assert_eq!(left, Left::default());
        assert!(held[0].contains(&under));
        assert_eq!(held[1], keys(&[b"x"]));

        let mut ops = ops.to_vec();
        ops.extend([append, Op::Commit]);
        let delete = Op::Batch(vec![BatchOp::Delete {
            path: Vec::new(),
            key: b"log".to_vec(),
        }]);
        let (left, held) = after_the_last(Some(Rule::new()), version, &ops, &delete, &at);
        assert_eq!(left.places, vec![path(&[b"log"])]);
        assert_eq!(left.kept, vec![path(&below)]);
        assert_eq!(held, vec![keys(&[]), keys(&[b"x"])]);
    }
}
