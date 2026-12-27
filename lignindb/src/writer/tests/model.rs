//! The writer held to a map by record key.
//!
//! A write transaction reads its own newest write of a record key and
//! otherwise the committed record under the key, and its commit fails
//! where a commit outside it wrote a key after it first did
//! (`transactions.md` RD3, RD5, CF2, CF2a). That is stated here over
//! maps: the committed records of each version, and for each open
//! transaction the list of its writes with their marks. The writer keeps
//! nodes by identity, and every answer it gives is held against the map.
//!
//! The world is small. `X` is a Merk with the keys 1 and 2 at the start,
//! and its node 2 hosts the Merk `Y`, which has the key 1. A Merk is a
//! chain in the order of its keys: its least key is its root, which a
//! flat record names, and each node links the next. A write of a node
//! writes every node from the root down to it, the nodes above with new
//! hashes and their values kept, and a write in `Y` writes `X` down to
//! the host too. Three transactions put and remove nodes and flat
//! records, each through a handle that reads the Merks first, as a
//! Merk's does. A batch can wait between its staging and its
//! application, while the other transactions, and its own, go on.

use std::{
    collections::{BTreeMap, BTreeSet},
    panic::{catch_unwind, AssertUnwindSafe},
    sync::Arc,
};

use lignin_format::CellAddress;
use lignin_tree::{
    hash::Stale,
    layer::{cell_of, of_cell, Brought, Hosts, Identity, Key, Link, Record, Side, Small, Value},
    node::NodeHandle,
};

use super::cell;
use crate::{
    savepoint::SavepointError,
    txn::{
        Batch, BatchError, Column, Hosted, LinkPut, MerkWrite, NodePut, RecordWrite, RootPut,
        Subtree, Unit, ValuePut,
    },
    writer::{
        fault::{plant, Fault},
        Base, Committed, Flat, Kept, Pages, PagesEntry, Read, Scope, Session, Staged, Txn,
        WriterError,
    },
};

type Hash = [u8; 32];

/// The two Merks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum M {
    X,
    Y,
}

/// The key of `X` whose node hosts `Y`.
const HOST: u8 = 2;
const KEYS: [u8; 3] = [1, 2, 3];
const ROOT: &[u8] = b"r";

impl M {
    const BOTH: [Self; 2] = [Self::X, Self::Y];

    fn subtree(self) -> Subtree {
        Subtree::new(match self {
            Self::X => [0xA1; 32],
            Self::Y => [0xB2; 32],
        })
    }

    fn of(subtree: Subtree) -> Self {
        match subtree == Self::X.subtree() {
            true => Self::X,
            false => Self::Y,
        }
    }

    /// The flat record that names the Merk's root.
    fn root(self) -> (Unit, Vec<u8>) {
        (Unit::new(Column::Roots, self.subtree()), ROOT.to_vec())
    }

    /// The element that hosts the Merk: the node `HOST` of `X` hosts
    /// `Y`, and nothing hosts `X`.
    fn host(self) -> Option<(Subtree, &'static [u8])> {
        match self {
            Self::X => None,
            Self::Y => Some((Self::X.subtree(), &[HOST])),
        }
    }
}

/// The flat records beside the roots: two keys in a column of each Merk.
fn flats() -> Vec<(Unit, Vec<u8>)> {
    let units = M::BOTH.map(|m| Unit::new(Column::Meta, m.subtree()));
    let keys = [b"0".to_vec(), b"1".to_vec()];
    (units.iter())
        .flat_map(|unit| keys.iter().map(|key| (*unit, key.clone())))
        .collect()
}

fn mix(parts: &[&[u8]]) -> Hash {
    let mut state = 0xcbf2_9ce4_8422_2325_u64;
    for part in parts {
        for byte in *part {
            state = (state ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
        }
        state = (state ^ 0xff).wrapping_mul(0x0100_0000_01b3);
    }
    let mut out = [0; 32];
    for chunk in out.chunks_mut(8) {
        state = state.wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(23) ^ 0x5bd1_e995;
        chunk.copy_from_slice(&state.to_le_bytes());
    }
    out
}

/// The record of a node, as the map holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Rec {
    value: Vec<u8>,
    value_hash: Hash,
    kv_hash: Hash,
    /// The next node: its key and its hash.
    right: Option<(u8, Hash)>,
}

impl Rec {
    /// A record of `value` under `key`, whose value hash takes in the
    /// root of the Merk it hosts, where it hosts one.
    fn new(key: u8, value: Vec<u8>, hosted: Option<Hash>, right: Option<(u8, Hash)>) -> Self {
        let value_hash = mix(&[b"v", &value, hosted.as_ref().map_or(&[][..], |hash| hash)]);
        Self {
            kv_hash: mix(&[b"k", &[key], &value_hash]),
            value,
            value_hash,
            right,
        }
    }

    /// The hash that a link to this node states.
    fn hash(&self) -> Hash {
        let right = self.right.map_or([0; 32], |(_, hash)| hash);
        mix(&[b"n", &self.kv_hash, &right])
    }
}

/// The records of one version.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Records {
    nodes: BTreeMap<(M, u8), Rec>,
    flat: BTreeMap<(Unit, Vec<u8>), Vec<u8>>,
}

/// The pages under the layer: the records of the first version, each
/// node in a cell.
struct World {
    records: Records,
    cells: BTreeMap<(M, u8), NodeHandle>,
}

impl World {
    fn new() -> Self {
        let y1 = Rec::new(1, b"y1".to_vec(), None, None);
        let x2 = Rec::new(2, b"x2".to_vec(), Some(y1.hash()), None);
        let x1 = Rec::new(1, b"x1".to_vec(), None, Some((2, x2.hash())));
        let mut records = Records::default();
        records.nodes.insert((M::X, 1), x1);
        records.nodes.insert((M::X, 2), x2);
        records.nodes.insert((M::Y, 1), y1);
        for m in M::BOTH {
            records.flat.insert(m.root(), vec![1]);
        }
        let cells = [
            ((M::X, 1), cell(1)),
            ((M::X, 2), cell(2)),
            ((M::Y, 1), cell(3)),
        ];
        Self {
            records,
            cells: cells.into_iter().collect(),
        }
    }

    /// The node whose cell has the address that `identity` is the
    /// identity of.
    fn page(&self, identity: Identity) -> Option<Record> {
        let address = cell_of(identity)?;
        let mut cells = self.cells.iter();
        let ((m, key), _) = cells.find(|(_, cell)| cell.address() == address)?;
        self.record(*m, *key)
    }

    /// The node of a cell as a record of the layer reads.
    fn record(&self, m: M, key: u8) -> Option<Record> {
        let rec = self.records.nodes.get(&(m, key))?;
        let right = rec.right.map(|(child, hash)| {
            let hint = self.cells.get(&(m, child)).copied();
            Link {
                child: hint.and_then(|hint| of_cell(hint.address())),
                hint,
                key: Key::new(&[child]),
                side: Side {
                    hash,
                    heights: (0, 0),
                    aggregate: Small::new(&[0]),
                },
            }
        });
        Some(Record {
            key: Key::new(&[key]),
            feature: Small::new(&[0]),
            value_hash: rec.value_hash,
            kv_hash: rec.kv_hash,
            left: None,
            right,
            value: Value::Cell,
            value_len: rec.value.len() as u32,
            cell: self.cells.get(&(m, key)).copied(),
            brought: Brought::default(),
            hosts: Hosts::Cell,
            changed: Default::default(),
            other_length: false,
        })
    }

    fn named(key: &[u8]) -> Option<u8> {
        match key {
            [key] => Some(*key),
            _ => None,
        }
    }
}

impl Base for World {
    fn find(&self, subtree: Subtree, key: &[u8]) -> Result<Option<Record>, String> {
        Ok(Self::named(key).and_then(|key| self.record(M::of(subtree), key)))
    }

    fn node(&self, subtree: Subtree, key: &[u8], at: NodeHandle) -> Result<Option<Record>, String> {
        let found = self.find(subtree, key)?;
        Ok(found.filter(|record| record.cell == Some(at)))
    }

    fn value(&self, subtree: Subtree, key: &[u8], _at: NodeHandle) -> Result<Vec<u8>, String> {
        let key = Self::named(key).ok_or("no such key")?;
        let rec = self.records.nodes.get(&(M::of(subtree), key));
        rec.map(|rec| rec.value.clone())
            .ok_or_else(|| "no cell".to_owned())
    }

    fn record(&self, unit: Unit, key: &[u8]) -> Result<Option<Vec<u8>>, String> {
        Ok(self.records.flat.get(&(unit, key.to_vec())).cloned())
    }

    fn flat_keys(
        &self,
        unit: Unit,
        start: &[u8],
        end: Option<&[u8]>,
    ) -> Result<Vec<Vec<u8>>, String> {
        let first = (unit, start.to_vec());
        let held = (self.records.flat.range(first..))
            .take_while(|((of, key), _)| *of == unit && end.is_none_or(|end| key.as_slice() < end));
        Ok(held.map(|((_, key), _)| key.clone()).collect())
    }

    fn entry(&self, subtree: Subtree) -> Result<Option<PagesEntry>, String> {
        Ok(Self::entered(subtree))
    }

    fn hosted(
        &self,
        subtree: Subtree,
        host: &crate::txn::HostName,
        _at: Option<NodeHandle>,
    ) -> Result<crate::writer::PagesHosted, String> {
        Ok(super::hosted_as_entered(Self::entered(subtree), host))
    }

    fn below(&self, subtree: Subtree) -> Result<Vec<(Subtree, PagesEntry)>, String> {
        let y = M::Y.subtree();
        let below = (subtree == M::X.subtree()).then(|| Self::entered(y));
        Ok(below
            .flatten()
            .map(|entry| (y, entry))
            .into_iter()
            .collect())
    }
}

impl World {
    /// What the pages hold of a subtree: both Merks are entered, `Y`
    /// below `X` under the node that hosts it.
    fn entered(subtree: Subtree) -> Option<PagesEntry> {
        let m = M::BOTH.into_iter().find(|m| m.subtree() == subtree)?;
        Some(PagesEntry {
            id: m as u64 + 1,
            above: match m {
                M::X => Vec::new(),
                M::Y => vec![M::X as u64 + 1],
            },
            tree_type: vec![0],
            host: m.host().map(|(subtree, key)| crate::txn::HostName {
                subtree,
                key: key.into(),
                position: 0,
            }),
            root_key: None,
        })
    }
}

impl Pages for World {
    type Node = Record;
    type Error = WriterError;

    fn node(
        &self,
        subtree: Subtree,
        key: &[u8],
        _hint: Option<NodeHandle>,
        with_value: bool,
    ) -> Result<Option<Record>, WriterError> {
        // A hint is followed only to the cell of the key, and the cell
        // of a key is the one the search finds.
        let Some(key) = Self::named(key) else {
            return Ok(None);
        };
        let m = M::of(subtree);
        let record = self.record(m, key);
        if let (true, Some(record)) = (with_value, &record) {
            let value = &self.records.nodes[&(m, key)].value;
            record.brought.keep(Arc::from(value.as_slice()));
        }
        Ok(record)
    }

    fn entry(&self, subtree: Subtree) -> Result<Option<PagesEntry>, WriterError> {
        Ok(Self::entered(subtree))
    }

    fn hosted(
        &self,
        subtree: Subtree,
        host: &crate::txn::HostName,
        _at: Option<NodeHandle>,
    ) -> Result<crate::writer::PagesHosted, WriterError> {
        Ok(super::hosted_as_entered(Self::entered(subtree), host))
    }

    fn beside(
        &self,
        subtree: Subtree,
        from: std::ops::Bound<&[u8]>,
        back: bool,
    ) -> Result<Option<Vec<u8>>, WriterError> {
        let m = M::of(subtree);
        let of = self.records.nodes.keys().filter(|(of, _)| *of == m);
        let keys: Vec<[u8; 1]> = of.map(|(_, key)| [*key]).collect();
        Ok(super::nearest(keys.iter().map(|key| &key[..]), from, back))
    }

    fn flat_beside(
        &self,
        unit: Unit,
        from: std::ops::Bound<&[u8]>,
        back: bool,
    ) -> Result<Option<Vec<u8>>, WriterError> {
        let of = self.records.flat.keys().filter(|(of, _)| *of == unit);
        Ok(super::nearest(
            of.map(|(_, key)| key.as_slice()),
            from,
            back,
        ))
    }

    fn neighbour(
        &self,
        column: Column,
        from: Subtree,
        back: bool,
    ) -> Result<Option<Subtree>, WriterError> {
        let nodes = self.records.nodes.keys().map(|(m, _)| m.subtree());
        let nodes = nodes.filter(|_| column == Column::Data);
        let flat = self
            .records
            .flat
            .keys()
            .filter(|(of, _)| of.column == column);
        let flat = flat.map(|(of, _)| of.subtree);
        Ok(super::neighbour(nodes.chain(flat), from, back))
    }

    fn root_at(&self, subtree: Subtree, key: &[u8]) -> Result<Option<CellAddress>, WriterError> {
        let m = M::of(subtree);
        let root = self.records.flat.get(&m.root());
        let cell = Self::named(key)
            .filter(|key| root.is_some_and(|root| *root == [*key]))
            .and_then(|key| self.cells.get(&(m, key)));
        Ok(cell.map(NodeHandle::address))
    }

    fn handle(&self, node: &Record) -> Option<NodeHandle> {
        node.cell
    }

    fn record(&self, _key: &[u8], node: &Record) -> Option<Record> {
        Some(node.clone())
    }
}

/// A node as a read through a transaction shows it.
#[derive(Debug, Clone)]
struct Shown {
    key: u8,
    rec: Rec,
    /// The handle that names the node.
    at: NodeHandle,
    /// The place the read states of the next node.
    next: Option<NodeHandle>,
    /// The node's identity, and the identity its link names.
    identity: Option<Identity>,
    child: Option<Identity>,
    /// The length of Merk's record of the node, as its record gives it.
    len: u64,
    /// The version the read was made at.
    version: u64,
}

fn no_cell(identity: Identity) -> Option<NodeHandle> {
    cell_of(identity).map(NodeHandle::of_no_cell)
}

/// Reads the node under `key` of `m` through `txn`, by `hint` where one
/// is given.
fn show(
    txn: &Txn<'_>,
    world: &World,
    m: M,
    key: u8,
    hint: Option<NodeHandle>,
) -> Result<Option<Shown>, String> {
    let read = txn.read(world, m.subtree(), m.host(), &[key], hint, true);
    let (version, read) = read.map_err(|error| format!("a read of {m:?}{key} failed: {error}"))?;
    shown_of(txn, world, m, key, read, version)
}

/// What the read `read` of the node under `key` of `m`, made at
/// `version`, shows.
fn shown_of(
    txn: &Txn<'_>,
    world: &World,
    m: M,
    key: u8,
    read: Read<Record>,
    version: u64,
) -> Result<Option<Shown>, String> {
    let (record, at, identity) = match read {
        Read::None => return Ok(None),
        Read::Page(record) => {
            let at = record.cell.ok_or("a page's node has no cell")?;
            (Arc::new(record), at, of_cell(at.address()))
        }
        Read::Entry(identity, record) => {
            let at = record.cell.or_else(|| no_cell(identity));
            (record, at.ok_or("an entry has no handle")?, Some(identity))
        }
    };
    if *record.key != [key] {
        return Err(format!(
            "the read of {m:?}{key} shows the key {:?}",
            &*record.key
        ));
    }
    if record.left.is_some() {
        return Err(format!("{m:?}{key} is shown with a left link"));
    }
    let value = txn.value_of(world, m.subtree(), &record);
    let value = value.map_err(|error| format!("the value of {m:?}{key}: {error}"))?;
    if value.len() != record.value_len as usize {
        return Err(format!(
            "{m:?}{key} states another length than its value has"
        ));
    }
    let right = match &record.right {
        Some(link) => match &*link.key {
            [child] => Some((*child, link.side.hash)),
            other => return Err(format!("{m:?}{key} links the key {other:?}")),
        },
        None => None,
    };
    let next = record
        .right
        .as_ref()
        .and_then(|link| link.hint.or_else(|| link.child.and_then(no_cell)));
    Ok(Some(Shown {
        key,
        rec: Rec {
            value: value.to_vec(),
            value_hash: record.value_hash,
            kv_hash: record.kv_hash,
            right,
        },
        at,
        next,
        identity,
        child: record.right.as_ref().and_then(|link| link.child),
        len: record.merk_record_len(),
        version,
    }))
}

/// The flat record under `key` of `unit` as `txn` reads it.
fn flat_of(txn: &Txn<'_>, world: &World, unit: Unit, key: &[u8]) -> Option<Vec<u8>> {
    match txn.flat(world, unit, key).expect("a flat record is read") {
        Flat::Held(held) => held.map(|value| value.to_vec()),
        Flat::Pages(prefix) => {
            let unit = Unit::new(unit.column, prefix);
            world.records.flat.get(&(unit, key.to_vec())).cloned()
        }
    }
}

/// A Merk as a handle of a transaction walks it: the root that the flat
/// record names, and the nodes from there along the links, as far as
/// they lead to a node with a greater key.
struct Walked {
    root: Option<u8>,
    chain: Vec<Shown>,
}

fn walk(txn: &Txn<'_>, world: &World, m: M) -> Result<Walked, String> {
    let (unit, name) = m.root();
    let root = flat_of(txn, world, unit, &name).and_then(|root| World::named(&root));
    let mut chain: Vec<Shown> = Vec::new();
    let mut next = root.map(|root| (root, None));
    while let Some((key, hint)) = next.take() {
        if chain.last().is_some_and(|last| last.key >= key) {
            break;
        }
        let Some(shown) = show(txn, world, m, key, hint)? else {
            break;
        };
        next = shown.rec.right.map(|(child, _)| (child, shown.next));
        chain.push(shown);
    }
    Ok(Walked { root, chain })
}

/// The keys that a cursor of `txn` over the nodes of `m`, which reads
/// the committed side from the view `at`, steps over: from the first
/// on, and from the last back.
fn stepped(
    txn: &Txn<'_>,
    world: &World,
    at: &Arc<crate::writer::View>,
    m: M,
) -> Result<[Vec<u8>; 2], String> {
    use std::ops::Bound;
    let mut ways = [Vec::new(), Vec::new()];
    for (way, back) in [false, true].into_iter().enumerate() {
        let mut from: Bound<Vec<u8>> = Bound::Unbounded;
        loop {
            let bound = match &from {
                Bound::Included(key) => Bound::Included(key.as_slice()),
                Bound::Excluded(key) => Bound::Excluded(key.as_slice()),
                Bound::Unbounded => Bound::Unbounded,
            };
            let next = txn.step(world, at, m.subtree(), bound, back);
            let next = next.map_err(|error| format!("a step of a cursor in {m:?}: {error}"))?;
            let Some(next) = next else {
                break;
            };
            let [key] = next[..] else {
                return Err(format!("a cursor of {m:?} comes to the key {next:?}"));
            };
            ways[way].push(key);
            from = Bound::Excluded(next);
        }
    }
    Ok(ways)
}

/// A written node of a staged batch.
#[derive(Debug, Clone)]
struct Put {
    key: [u8; 1],
    /// The record as it is staged: with the bytes the handle held where
    /// the value is kept.
    rec: Rec,
    child: Option<[u8; 1]>,
    keep: bool,
    at: Option<NodeHandle>,
    /// The version the handle read the node at.
    read: u64,
}

/// The change set of one Merk in a staged batch.
#[derive(Debug, Clone)]
struct Change {
    m: M,
    puts: Vec<Put>,
    removed: Vec<[u8; 1]>,
    /// The root that the Merk has after the change, where that is
    /// another than its handle read.
    root: Option<Option<[u8; 1]>>,
}

/// A batch between its staging and its application.
#[derive(Debug, Clone)]
struct Waiting {
    /// The stamp its handles were opened under.
    stamp: (u64, u64),
    /// Which life of its transaction it was staged in.
    life: u64,
    changes: Vec<Change>,
    flat: Vec<(Unit, Vec<u8>, Option<Vec<u8>>)>,
    /// How many operations staged into it.
    operations: u32,
    /// The keys it puts through a handle that read a node under them,
    /// each with how often commits had made the key's node anew by
    /// that read.
    moved: Vec<(M, u8, u32)>,
}

/// A handle that a transaction keeps of a node it read.
#[derive(Debug, Clone)]
struct HeldNode {
    m: M,
    key: u8,
    /// The stamp of the transaction before the read, and which life of
    /// the transaction the read was made in.
    stamp: (u64, u64),
    life: u64,
    at: NodeHandle,
    /// The version the read was made at, and the value it found.
    read: u64,
    value: Vec<u8>,
    /// How often commits had made the key's node anew by then.
    lives: u32,
}

/// The most batches of one transaction that wait at once: one that is
/// staged beside as many drops the oldest.
const WAITING: usize = 3;

impl Waiting {
    /// Takes `later` in as a further operation of this batch, whose
    /// handles read what the handles of this one read: the batch then
    /// holds one outcome for each key, by the rule of the batch above
    /// the writer (`transactions.md` GM0). The later operation's write
    /// of a key stands, and a put of it that keeps its value keeps the
    /// one that the batch states for the key.
    ///
    /// `false`, with nothing taken in, where the two were staged under
    /// different stamps, or the later operation keeps the value of a
    /// node that this one removes: such a batch has no value for it.
    fn take_in(&mut self, later: &Self) -> bool {
        if self.stamp != later.stamp || self.life != later.life {
            return false;
        }
        let mut merged = self.clone();
        for change in &later.changes {
            let held = merged.changes.iter().position(|held| held.m == change.m);
            let Some(held) = held.map(|at| &mut merged.changes[at]) else {
                merged.changes.push(change.clone());
                continue;
            };
            for gone in &change.removed {
                held.puts.retain(|put| put.key != *gone);
                if !held.removed.contains(gone) {
                    held.removed.push(*gone);
                }
            }
            for put in &change.puts {
                let mut put = put.clone();
                if let Some(at) = held.removed.iter().position(|gone| *gone == put.key) {
                    if put.keep {
                        return false;
                    }
                    held.removed.remove(at);
                }
                match held.puts.iter().position(|earlier| earlier.key == put.key) {
                    Some(at) => {
                        let earlier = &held.puts[at];
                        if put.keep && !earlier.keep {
                            put.keep = false;
                            put.rec.value = earlier.rec.value.clone();
                        }
                        held.puts[at] = put;
                    }
                    None => held.puts.push(put),
                }
            }
            held.puts.sort_by_key(|put| put.key);
            held.removed.sort_unstable();
            // The later operation's statement of the root stands.
            held.root = change.root.or(held.root);
        }
        for (unit, key, value) in &later.flat {
            let held = merged
                .flat
                .iter()
                .position(|(held, name, _)| held == unit && name == key);
            match held {
                Some(at) => merged.flat[at].2 = value.clone(),
                None => merged.flat.push((*unit, key.clone(), value.clone())),
            }
        }
        merged.operations += later.operations;
        merged.moved.extend(later.moved.iter().copied());
        *self = merged;
        true
    }
}

/// What a handle makes of a Merk it walked for a put of `new` under
/// `key`, or for the removal of `key`: the written nodes, the key that
/// goes, the root the Merk has afterwards if that is another, and the
/// hash of that root.
struct Made {
    change: Change,
    root: Option<Option<u8>>,
    root_hash: Hash,
}

fn make(
    m: M,
    walked: &Walked,
    key: u8,
    new: Option<Vec<u8>>,
    hosted: Option<Hash>,
) -> Option<Made> {
    let chain = &walked.chain;
    let below = chain.iter().take_while(|shown| shown.key < key).count();
    let held = chain.get(below).filter(|shown| shown.key == key);
    let first = chain.first().map(|first| (first.key, first.rec.hash()));
    // What the node before `key` links from here on.
    let (mut puts, mut removed) = (Vec::new(), Vec::new());
    let mut next;
    match (new, held) {
        (None, None) => return None,
        (None, Some(held)) => {
            next = held.rec.right;
            removed.push([key]);
        }
        (Some(value), held) => {
            let right = match (held, below.checked_sub(1)) {
                (Some(held), _) => held.rec.right,
                (None, Some(before)) => chain[before].rec.right,
                (None, None) => first,
            };
            let rec = Rec::new(key, value, hosted, right);
            next = Some((key, rec.hash()));
            puts.push(Put {
                key: [key],
                child: rec.right.map(|(child, _)| [child]),
                rec,
                keep: false,
                at: held.map(|held| held.at),
                read: held.map_or(0, |held| held.version),
            });
        }
    }
    for shown in chain[..below].iter().rev() {
        let rec = Rec {
            right: next,
            ..shown.rec.clone()
        };
        next = Some((shown.key, rec.hash()));
        puts.push(Put {
            key: [shown.key],
            child: rec.right.map(|(child, _)| [child]),
            rec,
            keep: true,
            at: Some(shown.at),
            read: shown.version,
        });
    }
    puts.reverse();
    let root = next.map(|(root, _)| root);
    Some(Made {
        change: Change {
            m,
            puts,
            removed,
            root: (root != walked.root).then_some(root.map(|root| [root])),
        },
        root: (root != walked.root).then_some(root),
        root_hash: next.map_or([0; 32], |(_, hash)| hash),
    })
}

/// What a handle of `txn` stages for a put of `new` under `key` of `m`,
/// or for the removal of `key`: `None` where a removal finds no node.
fn stage(
    txn: &Txn<'_>,
    world: &World,
    life: u64,
    m: M,
    key: u8,
    new: Option<Vec<u8>>,
) -> Result<Option<Waiting>, String> {
    // The stamp is the handle's from before its first read.
    let stamp = txn.stamp();
    let (x, y) = (walk(txn, world, M::X)?, walk(txn, world, M::Y)?);
    let mut waiting = Waiting {
        stamp,
        life,
        changes: Vec::new(),
        flat: Vec::new(),
        operations: 1,
        moved: Vec::new(),
    };
    let made = |m: M, made: Made, waiting: &mut Waiting| {
        if let Some(root) = made.root {
            let (unit, name) = m.root();
            waiting.flat.push((unit, name, root.map(|root| vec![root])));
        }
        waiting.changes.push(made.change);
    };
    let y_root = y.chain.first().map_or([0; 32], |first| first.rec.hash());
    match m {
        M::X => {
            let hosted = (key == HOST).then_some(y_root);
            let Some(change) = make(M::X, &x, key, new, hosted) else {
                return Ok(None);
            };
            made(M::X, change, &mut waiting);
        }
        M::Y => {
            let Some(change) = make(M::Y, &y, key, new, None) else {
                return Ok(None);
            };
            // The host takes the new root of the Merk into its value
            // hash, where the handle finds the host.
            let host = x.chain.iter().find(|shown| shown.key == HOST);
            let above = host.and_then(|host| {
                let rec = Rec::new(HOST, host.rec.value.clone(), Some(change.root_hash), None);
                let touched = Walked {
                    root: x.root,
                    chain: x.chain.clone(),
                };
                let mut made = make(M::X, &touched, HOST, Some(host.rec.value.clone()), None)?;
                // The host keeps its value: the put of it is one that
                // states no value, with the hashes that follow.
                let put = made.change.puts.last_mut()?;
                put.keep = true;
                put.rec.value_hash = rec.value_hash;
                put.rec.kv_hash = rec.kv_hash;
                let host = put.rec.clone();
                Some((made, host))
            });
            made(M::Y, change, &mut waiting);
            if let Some((mut above, host)) = above {
                // The links above the host state its new hash.
                let mut next = (HOST, host.hash());
                let count = above.change.puts.len();
                for put in above.change.puts[..count - 1].iter_mut().rev() {
                    put.rec.right = Some(next);
                    next = (put.key[0], put.rec.hash());
                }
                made(M::X, above, &mut waiting);
            }
        }
    }
    Ok(Some(waiting))
}

/// A record key.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum At {
    Node(M, u8),
    Flat(Unit, Vec<u8>),
}

/// A write of a record key.
#[derive(Debug, Clone)]
enum What {
    /// A node, and whether its value is one the transaction stated.
    Node(Rec, bool),
    Gone,
    Flat(Vec<u8>),
    NoFlat,
}

/// An entry of a write set (`transactions.md` WT2).
#[derive(Debug, Clone)]
struct Wrote {
    at: At,
    what: What,
    /// The version its operation read (WT5).
    first: u64,
    /// Whether a commit outside wrote the key after that (CF2), or the
    /// entry keeps a value that is taken to be met (CF2a).
    met: bool,
    /// The write scope it was made through, while that one is open.
    scope: Option<usize>,
}

/// The write scopes that a transaction of a case opens: while the first
/// is open its writes of nodes, with the roots, are made and read
/// through it, and while the second is open its writes of the other
/// flat records. The two never ask for one unit.
const SCOPES: usize = 2;

/// A transaction as the map has it.
#[derive(Default)]
struct Mine {
    writes: Vec<Wrote>,
    savepoints: Vec<usize>,
    undo_scopes: Vec<usize>,
    /// Which of its write scopes are open.
    open: [bool; SCOPES],
    poisoned: bool,
    /// How often it ended.
    life: u64,
    /// The batches that wait, in the order they were staged.
    waiting: Vec<Waiting>,
    /// The handle it keeps of a node it read.
    held: Option<HeldNode>,
    /// The cursor it holds since a check: the version it was opened
    /// at, and the view of that version.
    pin: Option<(usize, Arc<crate::writer::View>)>,
}

impl Mine {
    fn newest(&self, at: &At) -> Option<&Wrote> {
        self.writes.iter().rev().find(|wrote| wrote.at == *at)
    }

    fn met(&self) -> bool {
        self.writes.iter().any(|wrote| wrote.met)
    }

    fn end(&mut self) {
        let (life, waiting) = (self.life + 1, std::mem::take(&mut self.waiting));
        let held = self.held.take();
        *self = Self {
            life,
            waiting,
            held,
            ..Self::default()
        };
    }
}

/// How the application of a batch ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Applied {
    Taken,
    NoChild,
    NoValue,
    ValueTaken,
    Poisoned,
}

/// How a commit ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ended {
    Empty,
    Published,
    Conflict,
    Poisoned,
    UndoScopeOpen,
    ScopesOpen,
}

/// One step of a case.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    /// A put of a node, staged and applied at once.
    Put(usize, M, u8),
    /// The removal of a node, staged and applied at once.
    Del(usize, M, u8),
    /// A flat record put, or with `false` removed.
    Flat(usize, usize, bool),
    /// A put of a node, or with `false` its removal, staged to wait.
    Stage(usize, M, u8, bool),
    /// A flat record put or removed, staged to wait.
    StageFlat(usize, usize, bool),
    /// A put of a node, or with `false` its removal, staged as a
    /// further operation of the newest batch that waits, where that one
    /// is of the same stamp, and as a batch of its own otherwise.
    StageMore(usize, M, u8, bool),
    /// The oldest batch that waits is applied.
    Apply(usize),
    /// The newest batch that waits is applied, before those that were
    /// staged before it.
    ApplyNewest(usize),
    /// The oldest batch that waits is given up.
    DropStaged(usize),
    /// The transaction reads a node and keeps the handle of it.
    Hold(usize, M, u8),
    /// The transaction writes the node through the handle it keeps, as
    /// a batch of that handle: with `true` it states a value, with
    /// `false` it keeps the value the handle read, with new hashes.
    WriteHeld(usize, bool),
    /// The transaction removes a node, makes one under the key again
    /// and commits: the node of a key that another transaction keeps a
    /// handle of, where one does, and of the key named otherwise.
    Remake(usize, M, u8),
    Commit(usize),
    Rollback(usize),
    SpSet(usize),
    SpBack(usize),
    SpPop(usize),
    UndoOpen(usize),
    UndoFinish(usize),
    UndoBack(usize),
    /// A write scope of the transaction is opened: the first or the
    /// second ([`SCOPES`]).
    ScopeOpen(usize, usize),
    /// That scope merges, where it is open.
    ScopeMerge(usize, usize),
    /// That scope is rolled back, where it is open.
    ScopeBack(usize, usize),
}

/// What a case came to, counted.
#[derive(Debug, Clone, Copy, Default)]
struct Tally {
    applied: u32,
    changed_stamp: u32,
    unlinked: u32,
    no_child: u32,
    value_taken: u32,
    no_value: u32,
    conflict: u32,
    kept_value_met: u32,
    laid_to_no_node: u32,
    removal_of_nothing: u32,
    brought_back: u32,
    savepoint_before_scope: u32,
    poisoned: u32,
    rewinds: u32,
    published: u32,
    /// The batches that were applied while another batch of their
    /// transaction waited.
    beside_waiting: u32,
    /// The batches of more than one operation that were applied.
    of_operations: u32,
    /// The writes through a handle whose key's node a commit had made
    /// anew since the handle's read, and those where two commits had.
    moved: u32,
    moved_twice: u32,
    /// The reads of the root of `Y` that the record of its host
    /// answered.
    roots_by_host: u32,
    /// The write scopes that were rolled back with a write of theirs.
    scopes_back: u32,
    /// Those that merged with a write of theirs while a savepoint or an
    /// undo scope of their transaction was open.
    merged_under_a_mark: u32,
    /// The batches that were applied while both write scopes of their
    /// transaction were open.
    beside_a_scope: u32,
    /// The marks, commits and rollbacks that an open write scope
    /// refused.
    scopes_open: u32,
    /// The nodes that their handles made and that were taken as new
    /// with nothing looked up, while the other Merk may hold a record
    /// that its tree does not reach.
    made_beside_unreached: u32,
    /// The checks of a cursor that a transaction held from before a
    /// commit, where the Merk it steps over was committed otherwise at
    /// its open than it is now.
    cursors_behind: u32,
    /// The counts of what lies beside a subtree that held a record of
    /// a subtree which the pages have no record of in that column.
    beside_past_the_pages: u32,
    /// The reads by a handle that was given before a rewind of the
    /// transaction which reads by it, in the same life of it.
    handles_across_a_rewind: u32,
    /// The nodes under a cursor that keep the value of their page, have
    /// a record of another length than the page's, and are in the list.
    listed_for_its_length: u32,
}

impl Tally {
    fn add(&mut self, other: &Self) {
        let pairs = [
            (&mut self.applied, other.applied),
            (&mut self.changed_stamp, other.changed_stamp),
            (&mut self.unlinked, other.unlinked),
            (&mut self.no_child, other.no_child),
            (&mut self.value_taken, other.value_taken),
            (&mut self.no_value, other.no_value),
            (&mut self.conflict, other.conflict),
            (&mut self.kept_value_met, other.kept_value_met),
            (&mut self.laid_to_no_node, other.laid_to_no_node),
            (&mut self.removal_of_nothing, other.removal_of_nothing),
            (&mut self.brought_back, other.brought_back),
            (
                &mut self.savepoint_before_scope,
                other.savepoint_before_scope,
            ),
            (&mut self.poisoned, other.poisoned),
            (&mut self.rewinds, other.rewinds),
            (&mut self.published, other.published),
            (&mut self.beside_waiting, other.beside_waiting),
            (&mut self.of_operations, other.of_operations),
            (&mut self.moved, other.moved),
            (&mut self.moved_twice, other.moved_twice),
            (&mut self.roots_by_host, other.roots_by_host),
            (&mut self.scopes_back, other.scopes_back),
            (&mut self.merged_under_a_mark, other.merged_under_a_mark),
            (&mut self.beside_a_scope, other.beside_a_scope),
            (&mut self.scopes_open, other.scopes_open),
            (&mut self.made_beside_unreached, other.made_beside_unreached),
            (&mut self.cursors_behind, other.cursors_behind),
            (&mut self.beside_past_the_pages, other.beside_past_the_pages),
            (
                &mut self.handles_across_a_rewind,
                other.handles_across_a_rewind,
            ),
            (&mut self.listed_for_its_length, other.listed_for_its_length),
        ];
        for (mine, theirs) in pairs {
            *mine += theirs;
        }
    }
}

/// A case as it runs: the writer, and the map beside it.
struct Case<'s> {
    world: &'s World,
    session: &'s Session,
    txns: Vec<Txn<'s>>,
    /// The write scopes of each transaction that are open.
    scopes: Vec<[Option<Scope<'s>>; SCOPES]>,
    mine: Vec<Mine>,
    /// The committed records of each version, the first at 0, and the
    /// record keys that the commit of each version wrote.
    committed: Vec<(Records, BTreeSet<At>)>,
    /// Every handle that a read gave for a key.
    hints: BTreeMap<(M, u8), Vec<NodeHandle>>,
    /// How often a commit made the node of a key anew: under a key that
    /// had none, or after it removed the one the key had.
    lives: BTreeMap<(M, u8), u32>,
    tally: Tally,
    /// How each application of a waiting batch and each commit ended.
    log: Vec<(Step, Result<Applied, Ended>)>,
    values: u8,
    /// The handles that were known where a transaction rewound, each
    /// with the life of the transaction it rewound in: a read of that
    /// life by one of them is a read by a handle from before a rewind.
    rewound: Vec<Vec<(u64, NodeHandle)>>,
    /// The transaction that is checked: `TXNS` for a new one.
    checked: usize,
    /// How often every transaction was checked: the cursors of one of
    /// them are held at each check, by turns.
    checks: usize,
}

const TXNS: usize = 3;

impl<'s> Case<'s> {
    fn new(world: &'s World, session: &'s Session) -> Self {
        Self {
            world,
            session,
            txns: (0..TXNS).map(|_| session.begin()).collect(),
            scopes: (0..TXNS).map(|_| Default::default()).collect(),
            mine: (0..TXNS).map(|_| Mine::default()).collect(),
            committed: vec![(world.records.clone(), BTreeSet::new())],
            hints: BTreeMap::new(),
            lives: BTreeMap::new(),
            tally: Tally::default(),
            log: Vec::new(),
            values: 0,
            rewound: (0..TXNS).map(|_| Vec::new()).collect(),
            checked: TXNS,
            checks: 0,
        }
    }

    /// Takes in that the transaction `t` rewound: every handle that a
    /// read has given so far is one from before a rewind of it.
    fn note_rewind(&mut self, t: usize) {
        let life = self.mine[t].life;
        let known = self.hints.values().flatten().map(|hint| (life, *hint));
        self.rewound[t].extend(known);
    }

    /// The handle that the transaction `t` reads and writes through: its
    /// flat records with `flat`, and its nodes without. That is the
    /// write scope of it that takes them, while that one is open.
    fn through(&self, t: usize, flat: bool) -> &Txn<'s> {
        match &self.scopes[t][usize::from(flat)] {
            Some(scope) => scope.txn(),
            None => &self.txns[t],
        }
    }

    fn version(&self) -> u64 {
        self.committed.len() as u64 - 1
    }

    fn latest(&self) -> &Records {
        &self.committed[self.committed.len() - 1].0
    }

    /// The node under a key as the transaction `t` reads it by the map:
    /// its own newest write of the key, else the committed record
    /// (RD3).
    fn node(&self, t: usize, m: M, key: u8) -> Option<Rec> {
        match self.mine[t]
            .newest(&At::Node(m, key))
            .map(|wrote| &wrote.what)
        {
            Some(What::Node(rec, _)) => Some(rec.clone()),
            Some(_) => None,
            None => self.latest().nodes.get(&(m, key)).cloned(),
        }
    }

    /// The node under a key as a cursor of the transaction `t` reads
    /// it by the map, where the cursor was opened at the version
    /// `opened`: the transaction's own newest write of the key, else
    /// the record that was committed at that version (RD6).
    fn node_at(&self, t: usize, opened: usize, m: M, key: u8) -> Option<Rec> {
        match self.mine[t]
            .newest(&At::Node(m, key))
            .map(|wrote| &wrote.what)
        {
            Some(What::Node(rec, _)) => Some(rec.clone()),
            Some(_) => None,
            None => self.committed[opened].0.nodes.get(&(m, key)).cloned(),
        }
    }

    /// Holds two cursors of the transaction `t`, through `txn`, against
    /// the map: one that is opened now, and the one it has held since
    /// an earlier check, which reads the committed side as it was
    /// then. Each steps over both Merks from the first key on and from
    /// the last back, seeks each key both ways, and reads the node
    /// under each key.
    fn cursors(&mut self, t: usize, (txn, flats): (&Txn<'_>, &Txn<'_>)) -> Result<(), String> {
        use std::ops::Bound;
        let newest = self.committed.len() - 1;
        let now = (newest, txn.pin());
        let held = self.mine[t].pin.get_or_insert_with(|| now.clone()).clone();
        for (which, (opened, view)) in [("opened now", now), ("held", held)] {
            self.flat_cursors(t, (txn, flats), which, opened, &view)?;
            for m in M::BOTH {
                let who = format!(
                    "a cursor of the transaction {t} over {m:?}, {which}, of the version {opened}"
                );
                let wanted: Vec<u8> = (KEYS.into_iter())
                    .filter(|key| self.node_at(t, opened, m, *key).is_some())
                    .collect();
                let [forward, back] = stepped(txn, self.world, &view, m)?;
                let reversed: Vec<u8> = wanted.iter().rev().copied().collect();
                if forward != wanted || back != reversed {
                    return Err(format!(
                        "{who} steps over {forward:?} and back over {back:?}, where the map has \
                         {wanted:?}"
                    ));
                }
                for key in KEYS {
                    let sought = [key];
                    for back in [false, true] {
                        let from = Bound::Included(&sought[..]);
                        let came = txn.step(self.world, &view, m.subtree(), from, back);
                        let came = came.map_err(|error| format!("{who}: a seek: {error}"))?;
                        let owed = match back {
                            false => wanted.iter().find(|held| **held >= key),
                            true => wanted.iter().rev().find(|held| **held <= key),
                        };
                        if came != owed.map(|owed| vec![*owed]) {
                            return Err(format!(
                                "{who} seeks {key} (back: {back}) and comes to {came:?}, where \
                                 the map has {owed:?}"
                            ));
                        }
                    }
                    let read = txn.read_at(self.world, &view, m.subtree(), &[key], true);
                    let read = read.map_err(|error| format!("{who}: a read of {key}: {error}"))?;
                    let shown = shown_of(txn, self.world, m, key, read, 0)?;
                    let len = shown.as_ref().map(|shown| shown.len);
                    let (got, owed) = (
                        shown.map(|shown| shown.rec),
                        self.node_at(t, opened, m, key),
                    );
                    if got != owed {
                        return Err(format!(
                            "{who} reads {key} as {got:?}, where the map has {owed:?}"
                        ));
                    }
                    // A reader of rows has a node's key, its value and
                    // the length of Merk's record of it from the page,
                    // unless the Merk's list of changed nodes has the
                    // key: where it has not, the page has the node as
                    // the cursor reads it, or none where it reads none.
                    let listed = txn.listed(self.world, &view, m.subtree(), &sought);
                    let listed = listed.map_err(|error| format!("{who}: the list: {error}"))?;
                    let page = self.world.records.nodes.get(&(m, key));
                    let of_page = self.world.record(m, key).map(|page| page.merk_record_len());
                    let of_page = page.map(|page| &page.value).zip(of_page);
                    let read = got.as_ref().map(|got| &got.value).zip(len);
                    if !listed && of_page != read {
                        return Err(format!(
                            "{who} has {key} from its page, with the value and the length \
                             {of_page:?}, where it reads {read:?}"
                        ));
                    }
                    if let (true, Some((value, of_page)), Some((kept, len))) =
                        (listed, of_page, read)
                        && value == kept
                        && of_page != len
                    {
                        self.tally.listed_for_its_length += 1;
                    }
                }
                // What the cursor is worth: the committed Merk of its
                // open is another than the newest.
                let of = |version: usize| {
                    let nodes = &self.committed[version].0.nodes;
                    KEYS.map(|key| nodes.get(&(m, key)).cloned())
                };
                if opened < newest && of(opened) != of(newest) {
                    self.tally.cursors_behind += 1;
                }
            }
        }
        Ok(())
    }

    /// The flat record under a key as a cursor of the transaction `t`
    /// reads it by the map, where the cursor was opened at the version
    /// `opened`: the transaction's own newest write of the key, else
    /// the record that was committed at that version (RD6).
    fn flat_at(&self, t: usize, opened: usize, unit: Unit, key: &[u8]) -> Option<Vec<u8>> {
        let at = At::Flat(unit, key.to_vec());
        match self.mine[t].newest(&at).map(|wrote| &wrote.what) {
            Some(What::Flat(value)) => Some(value.clone()),
            Some(_) => None,
            None => (self.committed[opened].0.flat)
                .get(&(unit, key.to_vec()))
                .cloned(),
        }
    }

    /// Holds a cursor of the transaction `t` over the flat records of
    /// each unit against the map, and what it counts beside each
    /// subtree, in each column: the cursor was opened at the version
    /// `opened`, whose view is `view`. The roots are read through the
    /// handle that takes the nodes, and the other flat records through
    /// the one that takes them.
    fn flat_cursors(
        &mut self,
        t: usize,
        (txn, flats): (&Txn<'_>, &Txn<'_>),
        which: &str,
        opened: usize,
        view: &Arc<crate::writer::View>,
    ) -> Result<(), String> {
        use std::ops::Bound;
        let world = self.world;
        let mut columns: Vec<(&Txn<'_>, Column, Vec<Vec<u8>>)> = vec![
            (txn, Column::Roots, vec![ROOT.to_vec()]),
            (flats, Column::Meta, vec![b"0".to_vec(), b"1".to_vec()]),
        ];
        // The records that each Merk has for the cursor, by column: for
        // the data column the keys of its nodes.
        type Held<'a, 's> = (&'a Txn<'s>, Column, [Vec<Vec<u8>>; 2]);
        let mut held: Vec<Held<'_, '_>> = Vec::new();
        for (through, column, keys) in columns.drain(..) {
            let mut of = [Vec::new(), Vec::new()];
            for (m, of) in M::BOTH.into_iter().zip(&mut of) {
                let unit = Unit::new(column, m.subtree());
                let who = format!(
                    "a cursor of the transaction {t} over {unit}, {which}, of the version {opened}"
                );
                let wanted: Vec<Vec<u8>> = (keys.iter())
                    .filter(|key| self.flat_at(t, opened, unit, key).is_some())
                    .cloned()
                    .collect();
                for back in [false, true] {
                    let mut came = Vec::new();
                    let mut from: Bound<Vec<u8>> = Bound::Unbounded;
                    loop {
                        let bound = match &from {
                            Bound::Included(key) => Bound::Included(key.as_slice()),
                            Bound::Excluded(key) => Bound::Excluded(key.as_slice()),
                            Bound::Unbounded => Bound::Unbounded,
                        };
                        let next = through.flat_step(world, view, unit, bound, back);
                        let next = next.map_err(|error| format!("{who}: a step: {error}"))?;
                        let Some(next) = next else {
                            break;
                        };
                        came.push(next.clone());
                        from = Bound::Excluded(next);
                    }
                    let mut owed = wanted.clone();
                    if back {
                        owed.reverse();
                    }
                    if came != owed {
                        return Err(format!(
                            "{who} steps (back: {back}) over {came:?}, where the map has {owed:?}"
                        ));
                    }
                }
                for key in &keys {
                    let read = through.flat_at(world, view, unit, key);
                    let got = match read.map_err(|error| format!("{who}: a read: {error}"))? {
                        Flat::Held(held) => held.map(|value| value.to_vec()),
                        Flat::Pages(prefix) => {
                            let under = Unit::new(unit.column, prefix);
                            world.records.flat.get(&(under, key.clone())).cloned()
                        }
                    };
                    let owed = self.flat_at(t, opened, unit, key);
                    if got != owed {
                        return Err(format!(
                            "{who} reads {key:?} as {got:?}, where the map has {owed:?}"
                        ));
                    }
                }
                *of = wanted;
            }
            held.push((through, column, of));
        }
        let nodes = M::BOTH.map(|m| {
            let keys = KEYS.into_iter();
            let keys = keys.filter(|key| self.node_at(t, opened, m, *key).is_some());
            keys.map(|key| vec![key]).collect::<Vec<_>>()
        });
        held.push((txn, Column::Data, nodes));
        // What lies beside each subtree: the records of the other, on
        // the side its prefix is on.
        for (through, column, of) in &held {
            for (m, other) in [(M::X, 1), (M::Y, 0)] {
                let unit = Unit::new(*column, m.subtree());
                for back in [false, true] {
                    let that_way = match back {
                        false => M::BOTH[other].subtree() > m.subtree(),
                        true => M::BOTH[other].subtree() < m.subtree(),
                    };
                    let there = match that_way {
                        true => of[other].len(),
                        false => 0,
                    };
                    for limit in [1, 4] {
                        let counted = through.beside(world, view, unit, back, limit, None);
                        let counted = counted.map_err(|error| {
                            format!("the transaction {t}: a count beside {unit}: {error}")
                        })?;
                        if counted != there.min(limit) {
                            return Err(format!(
                                "a cursor of the transaction {t} over {unit}, {which}, of the \
                                 version {opened} counts {counted} beside it (back: {back}, up \
                                 to {limit}), where the map has {there}"
                            ));
                        }
                    }
                    let from = M::BOTH[other].subtree();
                    let pages_have = match *column {
                        Column::Data => {
                            (world.records.nodes.keys()).any(|(of, _)| of.subtree() == from)
                        }
                        column => (world.records.flat.keys())
                            .any(|(of, _)| *of == Unit::new(column, from)),
                    };
                    if there > 0 && !pages_have {
                        self.tally.beside_past_the_pages += 1;
                    }
                }
            }
        }
        Ok(())
    }

    fn flat(&self, t: usize, unit: Unit, key: &[u8]) -> Option<Vec<u8>> {
        let at = At::Flat(unit, key.to_vec());
        match self.mine[t].newest(&at).map(|wrote| &wrote.what) {
            Some(What::Flat(value)) => Some(value.clone()),
            Some(_) => None,
            None => self.latest().flat.get(&(unit, key.to_vec())).cloned(),
        }
    }

    /// Whether a commit after the version `after` wrote `at`.
    fn written_since(&self, at: &At, after: u64) -> bool {
        let since = self.committed.iter().skip(after as usize + 1);
        since.into_iter().any(|(_, keys)| keys.contains(at))
    }

    /// How the map takes the batch `waiting` of the transaction `t`, and
    /// with that the entries it adds to the write set: the records as
    /// they were staged, laid by record key over what the transaction
    /// reads now.
    fn expect(&mut self, t: usize, waiting: &Waiting) -> Applied {
        if self.mine[t].poisoned {
            return Applied::Poisoned;
        }
        let now = self.version();
        let datable = waiting.life == self.mine[t].life;
        let met = self.mine[t].met();
        let mut wrote = Vec::new();
        let (mut laid_to_no_node, mut brought_back, mut of_nothing) = (0, 0, 0);
        for change in &waiting.changes {
            let m = change.m;
            let mut no_value: Option<bool> = None;
            for put in &change.puts {
                let (key, at) = (put.key[0], At::Node(m, put.key[0]));
                let own = self.mine[t].newest(&at);
                let stated = matches!(own.map(|own| &own.what), Some(What::Node(_, true)));
                let there = self.node(t, m, key);
                let mut taken = false;
                if put.keep {
                    if there.is_none() {
                        // Nothing is there to keep. Commits outside are
                        // the cause where the read can be dated, one of
                        // them wrote the key since, and the transaction
                        // neither wrote the key nor was met.
                        let by_others =
                            own.is_none() && !met && datable && self.written_since(&at, put.read);
                        no_value = Some(no_value.unwrap_or(true) && by_others);
                        continue;
                    }
                    // A kept value of the committed state is dated at
                    // its read (CF2a).
                    taken = !stated && (!datable || self.written_since(&at, put.read));
                } else if there.is_none() && put.at.is_some() {
                    brought_back += 1;
                }
                if let Some([child]) = put.child {
                    let written = change.puts.iter().any(|put| put.key == [child]);
                    // A child that the same change set removes is no
                    // node, whatever is under its key until then.
                    let goes = change.removed.contains(&[child]);
                    if !written && (goes || self.node(t, m, child).is_none()) {
                        if !met {
                            return Applied::NoChild;
                        }
                        laid_to_no_node += 1;
                    }
                }
                wrote.push(Wrote {
                    at,
                    what: What::Node(put.rec.clone(), !put.keep || stated),
                    first: now,
                    met: taken,
                    scope: None,
                });
            }
            match no_value {
                None => {}
                Some(true) => return Applied::ValueTaken,
                Some(false) => return Applied::NoValue,
            }
            for [key] in &change.removed {
                of_nothing += u32::from(self.node(t, m, *key).is_none());
                wrote.push(Wrote {
                    at: At::Node(m, *key),
                    what: What::Gone,
                    first: now,
                    met: false,
                    scope: None,
                });
            }
        }
        for (unit, key, value) in &waiting.flat {
            wrote.push(Wrote {
                at: At::Flat(*unit, key.clone()),
                what: value.clone().map_or(What::NoFlat, What::Flat),
                first: now,
                met: false,
                scope: None,
            });
        }
        self.tally.kept_value_met += wrote.iter().filter(|wrote| wrote.met).count() as u32;
        self.tally.laid_to_no_node += laid_to_no_node;
        self.tally.removal_of_nothing += of_nothing;
        self.tally.brought_back += brought_back;
        // An entry is its scope's while the scope is open.
        let flat = waiting.changes.is_empty();
        let scope = Some(usize::from(flat)).filter(|which| self.mine[t].open[*which]);
        for wrote in &mut wrote {
            wrote.scope = scope;
        }
        let both = self.mine[t].open == [true; SCOPES];
        self.tally.beside_a_scope += u32::from(both && !wrote.is_empty());
        self.mine[t].writes.extend(wrote);
        Applied::Taken
    }

    /// Applies `waiting` to the transaction `t`, in the writer and in
    /// the map, and holds the two outcomes against each other.
    fn apply(&mut self, t: usize, waiting: &Waiting) -> Result<Applied, String> {
        let hosted = [M::Y.subtree()];
        let nodes: Vec<Vec<NodePut<'_>>> = (waiting.changes.iter())
            .map(|change| {
                let puts = change.puts.iter().map(|put| NodePut {
                    key: &put.key,
                    feature: &[0],
                    value_hash: &put.rec.value_hash,
                    kv_hash: &put.rec.kv_hash,
                    left: None,
                    right: put.child.as_ref().map(|child| LinkPut {
                        key: child,
                        hash: put.rec.right.as_ref().map_or(&[0; 32], |(_, hash)| hash),
                        heights: (0, 0),
                        aggregate: &[0],
                    }),
                    // The host of `Y` names it wherever it is put.
                    hosted: match (change.m, put.key) {
                        (M::X, [HOST]) => Hosted::Set(&hosted),
                        _ => Hosted::Keep,
                    },
                    value: match put.keep {
                        true => ValuePut::Keep,
                        false => ValuePut::Value(&put.rec.value),
                    },
                    stale: Stale::NONE,
                    at: put.at,
                });
                puts.collect()
            })
            .collect();
        let removed: Vec<Vec<&[u8]>> = (waiting.changes.iter())
            .map(|change| change.removed.iter().map(|key| &key[..]).collect())
            .collect();
        let merks: Vec<MerkWrite<'_>> = (waiting.changes.iter().zip(&nodes).zip(&removed))
            .map(|((change, nodes), removed)| MerkWrite {
                subtree: change.m.subtree(),
                nodes,
                removed,
                root: match &change.root {
                    None => RootPut::Keep,
                    Some(root) => RootPut::Set(root.as_ref().map(|root| &root[..])),
                },
                anchored: false,
                whole: false,
            })
            .collect();
        let records: Vec<RecordWrite<'_>> = (waiting.flat.iter())
            .map(|(unit, key, value)| match value {
                Some(value) => RecordWrite::put(unit.column, unit.subtree, key, value),
                None => RecordWrite::delete(unit.column, unit.subtree, key),
            })
            .collect();
        let batch = Batch {
            merks: &merks,
            records: &records,
            ..Batch::default()
        };
        let kept = |subtree: Subtree, key: &[u8]| {
            let change = waiting
                .changes
                .iter()
                .find(|change| change.m.subtree() == subtree)?;
            let put = change.puts.iter().find(|put| put.keep && put.key == *key)?;
            Some(Kept {
                bytes: &put.rec.value,
                read: (put.read != waiting.stamp.1).then_some(put.read),
                stamp: None,
            })
        };
        // A put through no handle states a value under a key that had
        // no node as the handle read its Merk.
        let made = |subtree: Subtree, key: &[u8]| {
            let mut changes = waiting.changes.iter();
            let change = changes.find(|change| change.m.subtree() == subtree);
            let put = change.and_then(|change| change.puts.iter().find(|put| put.key == *key));
            put.is_some_and(|put| put.at.is_none() && !put.keep)
        };
        let staged = Staged {
            stamp: Some(waiting.stamp),
            kept: &kept,
            made: &made,
            tight: waiting.operations == 1,
        };
        let through = self.through(t, waiting.changes.is_empty());
        let changed = through.stamp() != waiting.stamp;
        let got = match through.apply(&batch, &staged, self.world) {
            Ok(_) => Applied::Taken,
            Err(WriterError::Batch(BatchError::NoChild { .. })) => Applied::NoChild,
            Err(WriterError::Batch(BatchError::NoValue { .. })) => Applied::NoValue,
            Err(WriterError::Batch(BatchError::ValueTaken { .. })) => Applied::ValueTaken,
            Err(WriterError::Poisoned) => Applied::Poisoned,
            Err(error) => return Err(format!("an application failed: {error}")),
        };
        let wanted = self.expect(t, waiting);
        if got != wanted {
            return Err(format!(
                "an application ended as {got:?} where the map has {wanted:?}"
            ));
        }
        match got {
            Applied::Taken => {
                self.tally.applied += 1;
                self.tally.changed_stamp += u32::from(changed);
                for (m, key, then) in &waiting.moved {
                    let now = self.lives.get(&(*m, *key)).copied().unwrap_or(0);
                    self.tally.moved += u32::from(now > *then);
                    self.tally.moved_twice += u32::from(now >= *then + 2);
                }
                if changed && self.mine[t].met() {
                    self.tally.unlinked += u32::from(self.has_unlinked(t));
                }
            }
            Applied::NoChild => self.tally.no_child += 1,
            Applied::NoValue => self.tally.no_value += 1,
            Applied::ValueTaken => self.tally.value_taken += 1,
            Applied::Poisoned => {}
        }
        Ok(got)
    }

    /// Whether the transaction `t` reads a node under a key that the
    /// walk from the root of its Merk does not come to.
    fn has_unlinked(&self, t: usize) -> bool {
        M::BOTH.into_iter().any(|m| {
            let (unit, name) = m.root();
            let mut reached = BTreeSet::new();
            let mut next = self
                .flat(t, unit, &name)
                .and_then(|root| World::named(&root));
            while let Some(key) = next.take() {
                let Some(rec) = self.node(t, m, key).filter(|_| reached.insert(key)) else {
                    break;
                };
                next = rec.right.map(|(child, _)| child);
            }
            KEYS.iter()
                .any(|key| self.node(t, m, *key).is_some() && !reached.contains(key))
        })
    }

    fn value(&mut self) -> Vec<u8> {
        self.values = self.values.wrapping_add(1);
        vec![b'v', self.values]
    }

    /// A staged batch of the transaction `t` for a node, or `None`
    /// where a removal finds none.
    fn stage(&mut self, t: usize, m: M, key: u8, put: bool) -> Result<Option<Waiting>, String> {
        let new = put.then(|| self.value());
        let lives = self.lives.get(&(m, key)).copied().unwrap_or(0);
        let through = self.through(t, false);
        let staged = stage(through, self.world, self.mine[t].life, m, key, new)?;
        Ok(staged.map(|mut waiting| {
            let through_a_handle = |change: &Change| {
                let read = |put: &Put| put.key == [key] && put.at.is_some();
                change.m == m && change.puts.iter().any(read)
            };
            if put && waiting.changes.iter().any(through_a_handle) {
                waiting.moved.push((m, key, lives));
            }
            waiting
        }))
    }

    /// The transaction `t` reads the node `key` of `m` and keeps the
    /// handle, where the key has a node.
    fn hold(&mut self, t: usize, m: M, key: u8) -> Result<(), String> {
        let stamp = self.through(t, false).stamp();
        let walked = walk(self.through(t, false), self.world, m)?;
        let shown = walked.chain.into_iter().find(|shown| shown.key == key);
        let (life, lives) = (self.mine[t].life, self.lives.get(&(m, key)).copied());
        self.mine[t].held = shown.map(|shown| HeldNode {
            m,
            key,
            stamp,
            life,
            at: shown.at,
            read: shown.version,
            value: shown.rec.value,
            lives: lives.unwrap_or(0),
        });
        Ok(())
    }

    /// The transaction `t` writes the node it keeps a handle of, in a
    /// batch of that handle: staged under the stamp the handle was
    /// opened under, with the handle's place and the version of its
    /// read, and the nodes above as they are read now.
    fn write_held(&mut self, step: &Step, t: usize, stated: bool) -> Result<(), String> {
        let Some(held) = self.mine[t].held.clone() else {
            return Ok(());
        };
        let value = match stated {
            true => self.value(),
            false => held.value.clone(),
        };
        let life = self.mine[t].life;
        let staged = stage(
            self.through(t, false),
            self.world,
            life,
            held.m,
            held.key,
            Some(value),
        )?;
        let Some(mut waiting) = staged else {
            return Ok(());
        };
        (waiting.stamp, waiting.life) = (held.stamp, held.life);
        let own = (waiting.changes.iter_mut()).filter(|change| change.m == held.m);
        for put in own.flat_map(|change| change.puts.iter_mut()) {
            if put.key == [held.key] {
                (put.at, put.read, put.keep) = (Some(held.at), held.read, !stated);
            }
        }
        waiting.moved = vec![(held.m, held.key, held.lives)];
        let applied = self.apply(t, &waiting)?;
        self.log.push((step.clone(), Ok(applied)));
        Ok(())
    }

    fn stage_flat(&mut self, t: usize, which: usize, put: bool) -> Waiting {
        let all = flats();
        let (unit, key) = all[which % all.len()].clone();
        Waiting {
            stamp: self.through(t, true).stamp(),
            life: self.mine[t].life,
            changes: Vec::new(),
            flat: vec![(unit, key, put.then(|| self.value()))],
            operations: 1,
            moved: Vec::new(),
        }
    }

    fn marks(
        &self,
        t: usize,
        got: Result<(), SavepointError>,
        wanted: Result<(), SavepointError>,
    ) -> Result<(), String> {
        match got == wanted {
            true => Ok(()),
            false => Err(format!(
                "a mark of {t} ended as {got:?} where the map has {wanted:?}"
            )),
        }
    }

    fn rewind(&mut self, t: usize, to: usize) {
        self.mine[t].writes.truncate(to);
        self.tally.rewinds += 1;
        self.note_rewind(t);
    }

    /// A call on the marks of the transaction `t` while a write scope of
    /// it is open: refused, with nothing changed and nothing poisoned
    /// (`transactions.md` SC8).
    fn marks_beside_a_scope(&mut self, step: &Step, t: usize) -> Result<(), String> {
        let txn = &self.txns[t];
        let got = match step {
            Step::SpSet(_) => txn.set_savepoint(),
            Step::SpBack(_) => txn.rollback_to_savepoint(),
            Step::SpPop(_) => txn.pop_savepoint(),
            Step::UndoOpen(_) => txn.begin_undo_scope(),
            Step::UndoFinish(_) => txn.finish_undo_scope(),
            _ => txn.rollback_undo_scope(),
        };
        self.tally.scopes_open += 1;
        self.marks(t, got, Err(SavepointError::ScopesOpen))
    }

    /// Makes one step in the writer and in the map.
    fn step(&mut self, step: &Step) -> Result<(), String> {
        if let Step::SpSet(t)
        | Step::SpBack(t)
        | Step::SpPop(t)
        | Step::UndoOpen(t)
        | Step::UndoFinish(t)
        | Step::UndoBack(t) = *step
            && self.mine[t].open.contains(&true)
        {
            return self.marks_beside_a_scope(step, t);
        }
        match *step {
            Step::ScopeOpen(t, which) => {
                let which = which % SCOPES;
                if self.mine[t].open[which] {
                    return Ok(());
                }
                match (self.txns[t].scope(), self.mine[t].poisoned) {
                    (Ok(scope), false) => {
                        self.scopes[t][which] = Some(scope);
                        self.mine[t].open[which] = true;
                        Ok(())
                    }
                    (Err(WriterError::Poisoned), true) => Ok(()),
                    (got, poisoned) => Err(format!(
                        "a scope of {t} is opened as {:?}, and the map has it poisoned: \
                         {poisoned}",
                        got.map(drop)
                    )),
                }
            }
            Step::ScopeMerge(t, which) | Step::ScopeBack(t, which) => {
                let which = which % SCOPES;
                let Some(scope) = self.scopes[t][which].take() else {
                    return Ok(());
                };
                let mine = &mut self.mine[t];
                mine.open[which] = false;
                let wrote = mine.writes.iter().any(|wrote| wrote.scope == Some(which));
                match step {
                    // What it wrote is the transaction's, where it
                    // stands: behind every mark that is open.
                    Step::ScopeMerge(..) => {
                        scope.merge();
                        let marked = !mine.savepoints.is_empty() || !mine.undo_scopes.is_empty();
                        self.tally.merged_under_a_mark += u32::from(wrote && marked);
                        let its = |wrote: &&mut Wrote| wrote.scope == Some(which);
                        for wrote in mine.writes.iter_mut().filter(its) {
                            wrote.scope = None;
                        }
                    }
                    _ => {
                        scope.rollback();
                        mine.writes.retain(|wrote| wrote.scope != Some(which));
                        self.tally.scopes_back += u32::from(wrote);
                        self.tally.rewinds += 1;
                    }
                }
                if matches!(step, Step::ScopeBack(..)) {
                    self.note_rewind(t);
                }
                Ok(())
            }
            Step::Put(t, m, key)
            | Step::Stage(t, m, key, true)
            | Step::StageMore(t, m, key, true) => {
                let waiting = self.stage(t, m, key, true)?;
                self.staged(step, t, waiting)
            }
            Step::Del(t, m, key)
            | Step::Stage(t, m, key, false)
            | Step::StageMore(t, m, key, false) => {
                let waiting = self.stage(t, m, key, false)?;
                self.staged(step, t, waiting)
            }
            Step::Flat(t, which, put) | Step::StageFlat(t, which, put) => {
                let waiting = self.stage_flat(t, which, put);
                self.staged(step, t, Some(waiting))
            }
            Step::Hold(t, m, key) => self.hold(t, m, key),
            Step::WriteHeld(t, stated) => self.write_held(step, t, stated),
            Step::Remake(t, m, key) => {
                let others = (1..TXNS).map(|by| &self.mine[(t + by) % TXNS]);
                let held = others.filter_map(|other| other.held.as_ref()).next();
                let (m, key) = held.map_or((m, key), |held| (held.m, held.key));
                // The host of `Y` stays.
                if (m, key) == (M::X, HOST) {
                    return Ok(());
                }
                let steps = [Step::Del(t, m, key), Step::Put(t, m, key), Step::Commit(t)];
                steps.iter().try_for_each(|step| self.step(step))
            }
            Step::Apply(t) | Step::ApplyNewest(t) => {
                let waits = &mut self.mine[t].waiting;
                let waiting = match step {
                    Step::ApplyNewest(_) => waits.pop(),
                    _ => (!waits.is_empty()).then(|| waits.remove(0)),
                };
                let Some(waiting) = waiting else {
                    return Ok(());
                };
                let beside = !self.mine[t].waiting.is_empty();
                let applied = self.apply(t, &waiting)?;
                if applied == Applied::Taken {
                    self.tally.beside_waiting += u32::from(beside);
                    self.tally.of_operations += u32::from(waiting.operations > 1);
                }
                self.log.push((step.clone(), Ok(applied)));
                Ok(())
            }
            Step::DropStaged(t) => {
                let waits = &mut self.mine[t].waiting;
                if !waits.is_empty() {
                    waits.remove(0);
                }
                Ok(())
            }
            Step::Commit(t) => self.commit(step, t),
            Step::Rollback(t) => {
                let open = self.mine[t].open.contains(&true);
                match (self.txns[t].rollback(), open) {
                    (Ok(()), false) => self.mine[t].end(),
                    (Err(WriterError::ScopesOpen), true) => self.tally.scopes_open += 1,
                    (got, _) => {
                        return Err(format!(
                            "the rollback of {t} ended as {got:?}, with a scope open: {open}"
                        ));
                    }
                }
                Ok(())
            }
            Step::SpSet(t) => {
                let mine = &mut self.mine[t];
                let wanted = match (mine.poisoned, mine.undo_scopes.is_empty()) {
                    (true, _) => Err(SavepointError::Poisoned),
                    (false, false) => {
                        mine.poisoned = true;
                        self.tally.poisoned += 1;
                        Err(SavepointError::Poisoned)
                    }
                    (false, true) => {
                        mine.savepoints.push(mine.writes.len());
                        Ok(())
                    }
                };
                self.marks(t, self.txns[t].set_savepoint(), wanted)
            }
            Step::SpBack(t) | Step::SpPop(t) => {
                let back = matches!(step, Step::SpBack(_));
                let mine = &mut self.mine[t];
                let wanted = match (mine.poisoned, mine.undo_scopes.is_empty()) {
                    (true, _) => Err(SavepointError::Poisoned),
                    (false, false) => Err(SavepointError::UndoScopeOpen),
                    (false, true) => mine.savepoints.pop().ok_or(SavepointError::NoSavepoint),
                };
                if let (Ok(to), true) = (wanted, back) {
                    self.rewind(t, to);
                }
                let got = match back {
                    true => self.txns[t].rollback_to_savepoint(),
                    false => self.txns[t].pop_savepoint(),
                };
                self.marks(t, got, wanted.map(|_| ()))
            }
            Step::UndoOpen(t) => {
                let mine = &mut self.mine[t];
                let wanted = match mine.poisoned {
                    true => Err(SavepointError::Poisoned),
                    false => {
                        mine.undo_scopes.push(mine.writes.len());
                        self.tally.savepoint_before_scope += u32::from(!mine.savepoints.is_empty());
                        Ok(())
                    }
                };
                self.marks(t, self.txns[t].begin_undo_scope(), wanted)
            }
            Step::UndoFinish(t) | Step::UndoBack(t) => {
                let back = matches!(step, Step::UndoBack(_));
                let mine = &mut self.mine[t];
                let wanted = match mine.poisoned {
                    true => Err(SavepointError::Poisoned),
                    false => mine.undo_scopes.pop().ok_or(SavepointError::NoUndoScope),
                };
                if let (Ok(to), true) = (wanted, back) {
                    self.rewind(t, to);
                }
                let got = match back {
                    true => self.txns[t].rollback_undo_scope(),
                    false => self.txns[t].finish_undo_scope(),
                };
                self.marks(t, got, wanted.map(|_| ()))
            }
        }
    }

    /// Takes a staged batch: one that waits is kept, any other is
    /// applied at once.
    fn staged(&mut self, step: &Step, t: usize, waiting: Option<Waiting>) -> Result<(), String> {
        let Some(waiting) = waiting else {
            return Ok(());
        };
        let waits = &mut self.mine[t].waiting;
        let further = match step {
            Step::StageMore(..) => waits
                .last_mut()
                .is_some_and(|newest| newest.take_in(&waiting)),
            _ => false,
        };
        match step {
            Step::Stage(..) | Step::StageFlat(..) | Step::StageMore(..) => {
                if !further {
                    if waits.len() == WAITING {
                        waits.remove(0);
                    }
                    waits.push(waiting);
                }
                Ok(())
            }
            _ => self.apply(t, &waiting).map(|_| ()),
        }
    }

    fn commit(&mut self, step: &Step, t: usize) -> Result<(), String> {
        let mine = &self.mine[t];
        let wanted = match () {
            () if mine.open.contains(&true) => Ended::ScopesOpen,
            () if mine.poisoned => Ended::Poisoned,
            () if !mine.undo_scopes.is_empty() => Ended::UndoScopeOpen,
            () if mine.met() => Ended::Conflict,
            () if mine.writes.is_empty() => Ended::Empty,
            () => Ended::Published,
        };
        let before = self.session.view();
        let got = match self.txns[t].commit() {
            Ok(Committed::Empty) => Ended::Empty,
            Ok(Committed::Published(version)) => {
                if version != self.version() + 1 {
                    return Err(format!("a commit made the version {version}"));
                }
                // The group of the commit, applied to the view before
                // it, is the view it published.
                let after = self.session.view();
                let page = |identity| self.world.page(identity);
                super::group::holds(self.session, &before, &after, &page)
                    .map_err(|error| format!("the group of the version {version}: {error}"))?;
                Ended::Published
            }
            Err(WriterError::Conflict) => Ended::Conflict,
            Err(WriterError::Poisoned) => Ended::Poisoned,
            Err(WriterError::UndoScopeOpen) => Ended::UndoScopeOpen,
            Err(WriterError::ScopesOpen) => Ended::ScopesOpen,
            Err(error) => return Err(format!("a commit failed: {error}")),
        };
        if got != wanted {
            return Err(format!(
                "the commit of {t} ended as {got:?} where the map has {wanted:?}"
            ));
        }
        self.log.push((step.clone(), Err(got)));
        match got {
            Ended::Poisoned | Ended::UndoScopeOpen => {}
            Ended::ScopesOpen => self.tally.scopes_open += 1,
            Ended::Conflict | Ended::Empty => {
                self.tally.conflict += u32::from(got == Ended::Conflict);
                self.mine[t].end();
            }
            Ended::Published => {
                let mut records = self.latest().clone();
                let mut keys = BTreeSet::new();
                // The keys whose node the commit makes anew: a node put
                // where the key had none, before the commit or after a
                // removal of the same commit.
                let mut anew = BTreeSet::new();
                for wrote in &self.mine[t].writes {
                    keys.insert(wrote.at.clone());
                    match (&wrote.at, &wrote.what) {
                        (At::Node(m, key), What::Node(rec, _)) => {
                            if records.nodes.insert((*m, *key), rec.clone()).is_none() {
                                anew.insert((*m, *key));
                            }
                        }
                        (At::Node(m, key), _) => {
                            records.nodes.remove(&(*m, *key));
                            anew.remove(&(*m, *key));
                        }
                        (At::Flat(unit, key), What::Flat(value)) => {
                            records.flat.insert((*unit, key.clone()), value.clone());
                        }
                        (At::Flat(unit, key), _) => {
                            records.flat.remove(&(*unit, key.clone()));
                        }
                    }
                }
                self.mine[t].end();
                // The commit meets every entry of another transaction
                // that wrote one of its keys before it (CF2).
                let version = self.version() + 1;
                for other in self.mine.iter_mut() {
                    for wrote in other.writes.iter_mut() {
                        wrote.met |= keys.contains(&wrote.at) && wrote.first < version;
                    }
                }
                self.committed.push((records, keys));
                self.tally.published += 1;
                for made in anew {
                    *self.lives.entry(made).or_default() += 1;
                }
            }
        }
        Ok(())
    }

    /// Holds what `txn` reads of every node and root, and `flats` of
    /// every other flat record, against `nodes` and `flat`, which give
    /// what the map has: by the key alone, and by every handle that a
    /// read ever gave for the key. A key has one
    /// node, by whatever handle it is read. With `sound`, the view is
    /// one that no commit has met, and each link in it names the node
    /// that its key has.
    #[allow(clippy::type_complexity)]
    fn check(
        &mut self,
        who: &str,
        sound: bool,
        (txn, flats): (&Txn<'_>, &Txn<'_>),
        node: &dyn Fn(&Self, M, u8) -> Option<Rec>,
        flat: &dyn Fn(&Self, Unit, &[u8]) -> Option<Vec<u8>>,
    ) -> Result<(), String> {
        let mut nodes = BTreeMap::new();
        for m in M::BOTH {
            for key in KEYS {
                let wanted = node(self, m, key);
                let hints = self.hints.get(&(m, key)).cloned().unwrap_or_default();
                for hint in std::iter::once(None).chain(hints.into_iter().map(Some)) {
                    let shown = show(txn, self.world, m, key, hint)?;
                    if let Some(hint) = hint
                        && self.checked < TXNS
                    {
                        let before = (self.mine[self.checked].life, hint);
                        let across = self.rewound[self.checked].contains(&before);
                        self.tally.handles_across_a_rewind += u32::from(across);
                    }
                    let got = shown.as_ref().map(|shown| &shown.rec);
                    if got != wanted.as_ref() {
                        return Err(format!(
                            "{who} reads {m:?}{key} by {hint:?} as {got:?} where the map has \
                             {wanted:?}"
                        ));
                    }
                    if let Some(shown) = shown {
                        let known = self.hints.entry((m, key)).or_default();
                        if !known.contains(&shown.at) && known.len() < 6 {
                            known.push(shown.at);
                        }
                        let named = (shown.identity, shown.rec.right.map(|_| shown.child));
                        let first = *nodes.entry((m, key)).or_insert(named);
                        if first != named {
                            return Err(format!(
                                "{who} reads {m:?}{key} by {hint:?} as the node {named:?}, and \
                                 by its key as {first:?}"
                            ));
                        }
                    }
                }
            }
        }
        for ((m, key), (_, link)) in nodes.iter().filter(|_| sound) {
            let child = wanted_child(node(self, *m, *key));
            let under = child.and_then(|child| nodes.get(&(*m, child)));
            let (Some(named), Some((child, _))) = (link, under) else {
                continue;
            };
            if named != child {
                return Err(format!(
                    "{who}: the link of {m:?}{key} names the node {named:?}, and its key has \
                     {child:?}"
                ));
            }
        }
        let roots = M::BOTH.into_iter().map(|m| (txn, m.root()));
        let others = self::flats().into_iter().map(|at| (flats, at));
        for (through, (unit, key)) in roots.chain(others) {
            let got = flat_of(through, self.world, unit, &key);
            let wanted = flat(self, unit, &key);
            if got != wanted {
                return Err(format!(
                    "{who} reads the flat record {key:?} of {unit} as {got:?} where the map has \
                     {wanted:?}"
                ));
            }
            // The committed read (RD10): the newest committed record,
            // whatever the transaction wrote.
            let read = through.committed_flat_read(self.world, unit, &key);
            let got = match read.map_err(|error| format!("{who}: a committed read: {error}"))? {
                Flat::Held(held) => held.map(|value| value.to_vec()),
                Flat::Pages(prefix) => {
                    let under = Unit::new(unit.column, prefix);
                    (self.world.records.flat)
                        .get(&(under, key.clone()))
                        .cloned()
                }
            };
            let wanted = self.latest().flat.get(&(unit, key.clone())).cloned();
            if got != wanted {
                return Err(format!(
                    "{who} reads the committed flat record {key:?} of {unit} as {got:?} where \
                     the map has {wanted:?}"
                ));
            }
        }
        for m in M::BOTH {
            for key in KEYS {
                let read = txn.committed_read(self.world, m.subtree(), &[key], true);
                let read = read.map_err(|error| format!("{who}: a committed read: {error}"))?;
                let got = shown_of(txn, self.world, m, key, read, 0)?.map(|shown| shown.rec);
                let wanted = self.latest().nodes.get(&(m, key)).cloned();
                if got != wanted {
                    return Err(format!(
                        "{who} reads the committed node {m:?}{key} as {got:?} where the map \
                         has {wanted:?}"
                    ));
                }
            }
        }
        Ok(())
    }

    /// Holds every transaction, and the committed state as a new
    /// transaction reads it, against the map.
    fn check_all(&mut self) -> Result<(), String> {
        let session = self.session;
        self.checks += 1;
        for t in 0..TXNS {
            // Each kind of record through the handle that takes it.
            let txn = std::mem::replace(&mut self.txns[t], session.begin());
            let scopes = std::mem::take(&mut self.scopes[t]);
            let through = |which: usize| scopes[which].as_ref().map_or(&txn, Scope::txn);
            self.checked = t;
            let checked = self.check(
                &format!("the transaction {t}"),
                !self.mine[t].met(),
                (through(0), through(1)),
                &|case, m, key| case.node(t, m, key),
                &|case, unit, key| case.flat(t, unit, key),
            );
            let checked = checked.and_then(|()| match self.checks % TXNS == t {
                true => self.cursors(t, (through(0), through(1))),
                false => Ok(()),
            });
            self.scopes[t] = scopes;
            self.txns[t] = txn;
            checked?;
        }
        let new = session.begin();
        self.checked = TXNS;
        self.check(
            "a new transaction",
            true,
            (&new, &new),
            &|case, m, key| case.latest().nodes.get(&(m, key)).cloned(),
            &|case, unit, key| case.latest().flat.get(&(unit, key.to_vec())).cloned(),
        )
    }
}

/// The key that the link of a record names.
fn wanted_child(rec: Option<Rec>) -> Option<u8> {
    rec.and_then(|rec| rec.right).map(|(child, _)| child)
}

/// Runs `steps` with `fault` planted, and holds the writer against the
/// map after each: what it came to, or the first difference.
#[allow(clippy::type_complexity)]
fn run(
    steps: &[Step],
    fault: Option<Fault>,
) -> Result<(Tally, Vec<(Step, Result<Applied, Ended>)>), String> {
    let ran = catch_unwind(AssertUnwindSafe(|| {
        plant(fault);
        let world = World::new();
        // The map's writes of `Y` leave its host as it was.
        let session = Session::over(2).map_err(|error| error.to_string())?;
        let session = session.with_hosts_left_behind();
        let mut case = Case::new(&world, &session);
        case.check_all()?;
        for (at, step) in steps.iter().enumerate() {
            let made = case.step(step).and_then(|()| case.check_all());
            made.map_err(|error| format!("step {} of {}, {step:?}: {error}", at + 1, steps.len()))?;
        }
        let by_host = &session.counts().roots_by_host;
        case.tally.roots_by_host = by_host.load(std::sync::atomic::Ordering::Relaxed) as u32;
        let beside = &session.counts().made_beside_unreached;
        case.tally.made_beside_unreached = beside.load(std::sync::atomic::Ordering::Relaxed) as u32;
        Ok((case.tally, case.log))
    }));
    plant(None);
    ran.unwrap_or_else(|_| Err("the writer panicked".to_owned()))
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, count: u64) -> u64 {
        (self.next() >> 11) % count
    }
}

/// The steps of the case `seed`. Most are drawn one at a time. Some
/// shapes come about seldom that way, so now and then a short sequence
/// that leads to one is drawn whole:
///
/// - a waiting put of one of two nodes, while a commit of another
///   transaction removes the other: the node above, whose value the
///   batch keeps, or the node below, which the put links;
/// - a write through a handle whose node other transactions removed, or
///   removed and made again twice, since the handle read it;
/// - a waiting removal whose node a commit of another transaction
///   removes first, and another commit then makes again;
/// - the removal of a flat record that another transaction then puts
///   and commits;
/// - a waiting batch of two operations, of which the first removes a
///   node and the second puts the node above it, with the link to the
///   removed node as its handle read it;
/// - a waiting batch that keeps a value which its transaction wrote,
///   while a commit of another transaction removes that node;
/// - a waiting put of a key with no node, while the transaction makes
///   a node under that key by another batch;
/// - a waiting put of the first node of a Merk, while the transaction
///   removes that node, and a put of it again after the application;
/// - a waiting batch that keeps a value which its transaction put
///   behind a savepoint, and the rollback to that savepoint;
/// - a write of the host of `Y` by a transaction that writes nothing of
///   `Y`, between two commits that each make the root of `Y` again: the
///   record of the host that the transaction holds names a root that
///   is gone.
///
/// The transactions, the Merk and the keys of such a sequence are
/// drawn, and so is what the transactions hold when it begins.
fn steps_of(seed: u64, len: usize) -> Vec<Step> {
    let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    for _ in 0..4 {
        rng.next();
    }
    let mut steps = Vec::with_capacity(len);
    while steps.len() < len {
        let t = rng.below(TXNS as u64) as usize;
        let m = M::BOTH[rng.below(2) as usize];
        let key = KEYS[rng.below(3) as usize];
        // The host of `Y` stays.
        let goes = match (m, key) {
            (M::X, HOST) => 3,
            (_, key) => key,
        };
        let which = rng.below(4) as usize;
        let other = (t + 1 + rng.below(TXNS as u64 - 1) as usize) % TXNS;
        let third = (0..TXNS).find(|by| ![t, other].contains(by));
        let third = third.unwrap_or(other);
        let draw = rng.below(250);
        match draw {
            0 => {
                let (low, high) = match rng.below(3) {
                    0 => (2, 3),
                    1 => (1, 2),
                    _ => (1, 3),
                };
                // Which of the two the batch puts: the commit removes
                // the other. The host of `Y` stays.
                let (put, gone) = match (m, low, high, rng.below(3)) {
                    (M::X, _, HOST, _) => (high, low),
                    (M::X, HOST, ..) | (.., 0) => (low, high),
                    _ => (high, low),
                };
                steps.extend([
                    Step::Rollback(other),
                    Step::Put(other, m, low),
                    Step::Put(other, m, high),
                    Step::Commit(other),
                    Step::Rollback(t),
                    Step::Stage(t, m, put, true),
                    Step::Del(other, m, gone),
                    Step::Commit(other),
                    Step::ApplyNewest(t),
                ]);
                continue;
            }
            1 => {
                steps.extend([
                    Step::Rollback(other),
                    Step::Rollback(third),
                    Step::Put(other, m, goes),
                    Step::Commit(other),
                ]);
                if rng.below(2) > 0 {
                    steps.push(Step::Rollback(t));
                }
                steps.extend([Step::Hold(t, m, goes), Step::Del(other, m, goes)]);
                if rng.below(3) > 0 {
                    steps.extend([
                        Step::Put(other, m, goes),
                        Step::Commit(other),
                        Step::Del(third, m, goes),
                        Step::Put(third, m, goes),
                        Step::Commit(third),
                    ]);
                } else {
                    steps.push(Step::Commit(other));
                }
                steps.push(Step::WriteHeld(t, rng.below(2) > 0));
                continue;
            }
            2 => {
                steps.extend([
                    Step::Rollback(other),
                    Step::Stage(t, m, goes, false),
                    Step::Del(other, m, goes),
                    Step::Commit(other),
                    Step::ApplyNewest(t),
                    Step::Put(other, m, goes),
                    Step::Commit(other),
                ]);
                continue;
            }
            3 => {
                steps.extend([
                    Step::Rollback(other),
                    Step::Rollback(t),
                    Step::Flat(t, which, false),
                    Step::Flat(other, which, true),
                    Step::Commit(other),
                    Step::Commit(t),
                ]);
                continue;
            }
            4 => {
                // The host of `Y` stays.
                let (low, high) = match (m, rng.below(2)) {
                    (M::Y, 0) => (1, 2),
                    _ => (2, 3),
                };
                steps.extend([
                    Step::Rollback(other),
                    Step::Put(other, m, low),
                    Step::Put(other, m, high),
                    Step::Commit(other),
                ]);
                if rng.below(2) > 0 {
                    steps.push(Step::Rollback(t));
                }
                steps.extend([
                    Step::Stage(t, m, high, false),
                    Step::StageMore(t, m, low, true),
                    Step::ApplyNewest(t),
                ]);
                continue;
            }
            5 | 8 => {
                // The host of `Y` stays.
                let (low, high) = match (m, rng.below(3)) {
                    (M::Y, 0) => (2, 3),
                    (_, 1) => (1, 2),
                    _ => (1, 3),
                };
                if draw == 5 {
                    steps.extend([
                        Step::Rollback(other),
                        Step::Put(other, m, low),
                        Step::Commit(other),
                        Step::Put(t, m, high),
                        Step::Stage(t, m, high, true),
                        Step::Del(other, m, low),
                        Step::Commit(other),
                        Step::ApplyNewest(t),
                    ]);
                } else {
                    steps.extend([
                        Step::SpSet(t),
                        Step::Put(t, m, low),
                        Step::Stage(t, m, high, true),
                        Step::SpBack(t),
                        Step::ApplyNewest(t),
                    ]);
                }
                continue;
            }
            6 => {
                steps.extend([
                    Step::Rollback(other),
                    Step::Del(other, m, goes),
                    Step::Commit(other),
                    Step::Stage(t, m, goes, true),
                    Step::Put(t, m, goes),
                    Step::ApplyNewest(t),
                ]);
                continue;
            }
            7 => {
                steps.extend([
                    Step::Rollback(other),
                    Step::Put(other, m, 1),
                    Step::Commit(other),
                    Step::Stage(t, m, 1, true),
                    Step::Del(t, m, 1),
                    Step::ApplyNewest(t),
                    Step::Put(t, m, 1),
                ]);
                continue;
            }
            // A write scope of `t` with what is made beside it: a write
            // through it, a commit outside, a second scope with a write
            // of its own, what an open scope refuses. It ends by its
            // merge or its rollback, sometimes behind a mark that is
            // then rewound or let go.
            10..=17 => {
                let first = rng.below(2) as usize;
                let mark = rng.below(6);
                match mark {
                    0 | 1 => steps.push(Step::SpSet(t)),
                    2 => steps.push(Step::UndoOpen(t)),
                    _ => {}
                }
                steps.push(Step::ScopeOpen(t, first));
                let mut second = false;
                for _ in 0..1 + rng.below(4) {
                    let key = KEYS[rng.below(3) as usize];
                    let goes = match (m, key) {
                        (M::X, HOST) => 3,
                        (_, key) => key,
                    };
                    let step = match rng.below(20) {
                        0..6 => Step::Put(t, m, key),
                        6..8 => Step::Del(t, m, goes),
                        8..11 => Step::Flat(t, which, rng.below(3) > 0),
                        11 => Step::Stage(t, m, key, true),
                        12 => Step::Apply(t),
                        13 | 14 => {
                            steps.push(Step::Put(other, m, key));
                            Step::Commit(other)
                        }
                        15 | 16 => {
                            second = true;
                            Step::ScopeOpen(t, 1 - first)
                        }
                        17 => Step::Commit(t),
                        18 => Step::SpSet(t),
                        _ => Step::Rollback(t),
                    };
                    steps.push(step);
                }
                let ends = |rng: &mut Rng, which| match rng.below(5) {
                    0 | 1 => Step::ScopeBack(t, which),
                    _ => Step::ScopeMerge(t, which),
                };
                let (one, two) = (ends(&mut rng, first), ends(&mut rng, 1 - first));
                match (second, rng.below(2)) {
                    (false, _) => steps.push(one),
                    (true, 0) => steps.extend([one, two]),
                    (true, _) => steps.extend([two, one]),
                }
                match (mark, rng.below(3)) {
                    (0 | 1, 0) => steps.push(Step::SpPop(t)),
                    (0 | 1, _) => steps.push(Step::SpBack(t)),
                    (2, 0) => steps.push(Step::UndoFinish(t)),
                    (2, _) => steps.push(Step::UndoBack(t)),
                    _ => {}
                }
                continue;
            }
            // A node is written, written again behind a mark, the mark
            // is rewound, and the transaction commits: its group states
            // what the first write changed.
            19 | 20 => {
                let (mark, back) = match draw {
                    19 => (Step::SpSet(t), Step::SpBack(t)),
                    _ => (Step::UndoOpen(t), Step::UndoBack(t)),
                };
                steps.extend([
                    Step::Rollback(t),
                    Step::Put(t, m, goes),
                    mark,
                    Step::Put(t, m, goes),
                    back,
                    Step::Commit(t),
                ]);
                continue;
            }
            9 | 18 => {
                steps.extend([
                    Step::Rollback(other),
                    Step::Del(other, M::Y, 1),
                    Step::Put(other, M::Y, 1),
                    Step::Commit(other),
                ]);
                if rng.below(2) > 0 {
                    steps.push(Step::Rollback(t));
                }
                steps.extend([
                    Step::Put(t, M::X, 3),
                    Step::Del(other, M::Y, 1),
                    Step::Put(other, M::Y, 1),
                    Step::Commit(other),
                ]);
                continue;
            }
            _ => {}
        }
        steps.push(match rng.below(100) {
            0..18 => Step::Put(t, m, key),
            18..22 => Step::Remake(t, m, goes),
            22..31 => Step::Del(t, m, goes),
            31..36 => Step::Flat(t, which, rng.below(3) > 0),
            36..41 => Step::Stage(t, m, key, true),
            41..45 => Step::StageMore(t, m, key, true),
            45..48 => Step::Stage(t, m, goes, false),
            48..50 => Step::StageMore(t, m, goes, false),
            50..53 => Step::StageFlat(t, which, rng.below(2) > 0),
            53..61 => Step::Apply(t),
            61..65 => Step::ApplyNewest(t),
            65..67 => Step::DropStaged(t),
            67..69 => Step::Hold(t, m, key),
            69..72 => Step::WriteHeld(t, rng.below(3) > 0),
            72..83 => Step::Commit(t),
            83..86 => Step::Rollback(t),
            86..90 => Step::SpSet(t),
            90..93 => Step::SpBack(t),
            93..95 => Step::SpPop(t),
            95..97 => Step::UndoOpen(t),
            97..98 => Step::UndoFinish(t),
            _ => Step::UndoBack(t),
        });
    }
    steps.truncate(len);
    steps
}

/// The fewest of `steps` that still fail, found by leaving out one step
/// at a time, with what they fail with.
fn shrink(mut steps: Vec<Step>, fault: Option<Fault>) -> (Vec<Step>, String) {
    let mut error = run(&steps, fault).err().unwrap_or_default();
    loop {
        let before = steps.len();
        let mut at = 0;
        while at < steps.len() {
            let mut fewer = steps.clone();
            fewer.remove(at);
            match run(&fewer, fault) {
                Err(still) => (steps, error) = (fewer, still),
                Ok(_) => at += 1,
            }
        }
        if steps.len() == before {
            return (steps, error);
        }
    }
}

fn setting(name: &str, default: u64) -> u64 {
    let asked = std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok());
    asked.unwrap_or(default)
}

const STEPS: usize = 48;

#[test]
fn the_writer_reads_and_commits_as_a_map_by_record_key_does() {
    let cases = setting("LIGNIN_WRITER_MODEL_CASES", 600);
    let mut tally = Tally::default();
    for seed in 0..cases {
        let steps = steps_of(seed, STEPS);
        match run(&steps, None) {
            Ok((made, _)) => tally.add(&made),
            Err(_) => {
                let (steps, error) = shrink(steps, None);
                panic!(
                    "case {seed}, in {} steps:\n{steps:#?}\n{error}",
                    steps.len()
                );
            }
        }
    }
    println!("{cases} cases: {tally:?}");
    // The cases are worth what they make: each of these some twenty
    // times in the 600 cases, so that a small change of the steps does
    // not bring one to none.
    let floor = (cases / 30).max(1) as u32;
    let made = [
        ("an application under a changed stamp", tally.changed_stamp),
        ("a record that no link leads to", tally.unlinked),
        ("a refusal with NoChild", tally.no_child),
        ("a refusal with ValueTaken", tally.value_taken),
        ("a refusal with NoValue", tally.no_value),
        ("a conflict", tally.conflict),
        (
            "a kept value that a commit wrote since its read",
            tally.kept_value_met,
        ),
        ("a link laid to a key with no node", tally.laid_to_no_node),
        ("a removal of a key with no node", tally.removal_of_nothing),
        ("a node brought back", tally.brought_back),
        (
            "an undo scope beside a savepoint",
            tally.savepoint_before_scope,
        ),
        ("a poisoned transaction", tally.poisoned),
        ("a rewind", tally.rewinds),
        ("a commit", tally.published),
        (
            "a batch applied while another of its transaction waits",
            tally.beside_waiting,
        ),
        ("a batch of more than one operation", tally.of_operations),
        (
            "a write through a handle whose key's node a commit made anew",
            tally.moved,
        ),
        (
            "a write through a handle whose key's node two commits made anew",
            tally.moved_twice,
        ),
        (
            "a root read through the record of its host",
            tally.roots_by_host,
        ),
        (
            "a write scope rolled back with a write of its own",
            tally.scopes_back,
        ),
        (
            "a write scope merged behind a mark with a write of its own",
            tally.merged_under_a_mark,
        ),
        (
            "a batch applied while two write scopes are open",
            tally.beside_a_scope,
        ),
        ("a call that an open write scope refuses", tally.scopes_open),
        (
            "a made node taken as new beside a Merk with an unreached record",
            tally.made_beside_unreached,
        ),
        (
            "a cursor held over a Merk that a commit has written since its open",
            tally.cursors_behind,
        ),
        (
            "a count beside a subtree of records that the pages have none of",
            tally.beside_past_the_pages,
        ),
        (
            "a read by a handle from before a rewind of its transaction",
            tally.handles_across_a_rewind,
        ),
        (
            "a node that is listed for the length of its record alone",
            tally.listed_for_its_length,
        ),
    ];
    for (what, count) in made {
        assert!(
            count >= floor,
            "{count} cases made {what}, of {floor}: {tally:?}"
        );
    }
}

/// A write over a committed record whose length is not its page's is in
/// the list of its own transaction, whatever the write itself changes.
///
/// A cursor reads the committed side as it was at its open, and its
/// transaction's own writes first (`transactions.md` RD6). The
/// transaction 1 opens a cursor over `Y`. The transaction 0 then puts
/// the node 2 and commits: the node 1 of the pages links it from here
/// on, so Merk's record of the node 1 is longer than its page states,
/// and the commit notes the node. The transaction 1 puts the node 3
/// after that, which writes the node 1 with a new hash of its child and
/// nothing else. Its cursor reads the node 1 as that write left it, and
/// the view of its open has no note of the commit: a reader of rows has
/// the node from the layer only where the transaction's own list has
/// the key. The record that the commit left says of itself that its
/// length is not its page's, and the write over it is noted for that.
///
/// With the fault planted that notes a put for its length only where
/// the put itself changes the length, the list of the cursor's view
/// does not have the key, and the reader of rows takes the page's
/// length where the node's record has another.
#[test]
fn a_write_over_a_committed_record_of_another_length_is_in_the_list_of_a_cursor_opened_before() {
    let (y, key) = (M::Y, 1);
    // Whether the list has the node 1 of `Y` for the cursor that was
    // opened before the commit and for one that is opened afterwards,
    // and the length of Merk's record of the node as the first reads it.
    let through = |fault: Option<Fault>| -> Result<([bool; 2], u64), String> {
        plant(fault);
        let world = World::new();
        let session = Session::over(2).map_err(|error| error.to_string())?;
        let session = session.with_hosts_left_behind();
        let mut case = Case::new(&world, &session);
        let before = case.txns[1].pin();
        for step in [Step::Put(0, y, 2), Step::Commit(0), Step::Put(1, y, 3)] {
            case.step(&step)?;
        }
        let txn = &case.txns[1];
        let after = txn.pin();
        assert!(!Arc::ptr_eq(&before, &after), "the commit made a version");
        let mut listed = [false; 2];
        for (has, view) in listed.iter_mut().zip([&before, &after]) {
            let answer = txn.listed(&world, view, y.subtree(), &[key]);
            *has = answer.map_err(|error| error.to_string())?;
        }
        let read = txn.read_at(&world, &before, y.subtree(), &[key], true);
        let read = read.map_err(|error| error.to_string())?;
        let shown = shown_of(txn, &world, y, key, read, 0)?.ok_or("the node 1 is read")?;
        // The node keeps the value of its page and links the node 2.
        let page = &world.records.nodes[&(y, key)];
        assert_eq!(shown.rec.value, page.value);
        assert_eq!(shown.rec.right.map(|(child, _)| child), Some(2));
        plant(None);
        Ok((listed, shown.len))
    };
    let of_page = World::new()
        .record(y, key)
        .map(|page| page.merk_record_len());
    let of_page = of_page.expect("the pages have the node 1");
    let (listed, len) = through(None).expect("the case runs");
    assert_eq!(
        len,
        of_page + 35 + 1 + 1,
        "a link more: its key and no aggregate"
    );
    assert_eq!(listed, [true, true]);
    let (listed, planted_len) = through(Some(Fault::LengthOfThisWriteAlone)).expect("it runs");
    assert_eq!(planted_len, len);
    assert_eq!(
        listed,
        [false, true],
        "the transaction's own list has the key by the record's word alone"
    );
}

/// A handle that its transaction keeps across a rewind
/// (`transactions.md` PN8). Every check reads each key by its key and
/// by every handle that a read has given for it, and holds them to one
/// node: the one the map has. The writer names a node by an identity
/// that is given once, so a handle from before a rewind is followed
/// only to that node, and only while it is the node of the key it is
/// asked for: a node that the rewind took out is found by no handle,
/// one that it put back is read as it was, and a key that is made
/// again afterwards has another node. The engine ends every handle at
/// a rewind for what a page can do and an identity cannot: a slot that
/// was freed is given to another cell.
#[test]
fn a_handle_that_is_kept_across_a_rewind_names_its_node_or_none() {
    use Step::{Commit, Del, Put, SpBack, SpSet, UndoBack, UndoOpen};
    let (t, x) = (0, M::X);
    let steps = [
        // A node that is made before the mark.
        Put(t, x, 1),
        SpSet(t),
        // Behind the mark it is written again, removed, and made again
        // as another node; a second key gets its first node.
        Put(t, x, 1),
        Del(t, x, 1),
        Put(t, x, 1),
        Put(t, x, 2),
        // The rewind: the first node is back, and the handles of the
        // two others name nothing.
        SpBack(t),
        // The second key is made again: a third node.
        Put(t, x, 2),
        UndoOpen(t),
        Del(t, x, 1),
        Del(t, x, 2),
        UndoBack(t),
        Commit(t),
    ];
    let (tally, _) = run(&steps, None).expect("the writer and the map agree after every step");
    assert_eq!(tally.rewinds, 2);
    assert!(
        tally.handles_across_a_rewind >= 6,
        "the checks read by handles from before a rewind: {tally:?}"
    );
}

#[test]
fn each_rule_that_is_taken_out_fails_against_the_map() {
    let cases = setting("LIGNIN_WRITER_MODEL_FAULT_CASES", 600);
    let mut missed: Vec<Fault> = Vec::new();
    // A plant that few cases find is one change of the steps away from
    // being found by none. Asked for, every case is run with every
    // plant, and each plant has to be found by some ten of the 600, or
    // by the fixed case below.
    if setting("LIGNIN_WRITER_MODEL_FAULT_COUNTS", 0) > 0 {
        let floor = (cases / 60).max(1) as usize;
        let counts: Vec<(Fault, usize)> = std::thread::scope(|scope| {
            let counting: Vec<_> = Fault::ALL
                .into_iter()
                .map(|fault| {
                    scope.spawn(move || {
                        let fails = |seed: &u64| run(&steps_of(*seed, STEPS), Some(fault)).is_err();
                        (fault, (0..cases).filter(fails).count())
                    })
                })
                .collect();
            let counted = counting.into_iter().map(|counting| counting.join());
            counted
                .map(|counted| counted.expect("a count ends"))
                .collect()
        });
        for (fault, found) in counts {
            println!("{fault:?}: {found} of {cases} cases fail");
            if found < floor {
                missed.push(fault);
            }
        }
    } else {
        for fault in Fault::ALL {
            let found = (0..cases).find(|seed| run(&steps_of(*seed, STEPS), Some(fault)).is_err());
            match found {
                Some(seed) => println!("{fault:?}: the case {seed} fails"),
                None => missed.push(fault),
            }
        }
    }
    // A rewind changes what a kept value is: a put behind a savepoint,
    // a batch that keeps that value, the rollback, the application.
    let rewound = {
        use Step::{Apply, Put, SpBack, SpSet, Stage};
        let (t, y) = (0, M::Y);
        [
            SpSet(t),
            Put(t, y, 1),
            Stage(t, y, 2, true),
            SpBack(t),
            Apply(t),
        ]
    };
    assert!(run(&rewound, None).is_ok());
    for fault in std::mem::take(&mut missed) {
        match run(&rewound, Some(fault)) {
            Err(_) => println!("{fault:?}: the case of a rewind under a kept value fails"),
            Ok(_) => missed.push(fault),
        }
    }
    // A rewind puts back a node that was written before its mark and
    // again behind it, and the commit states what was changed of the
    // node before the mark.
    let written_again = {
        use Step::{Commit, Put, SpBack, SpSet};
        let (t, y) = (0, M::Y);
        [Put(t, y, 1), SpSet(t), Put(t, y, 1), SpBack(t), Commit(t)]
    };
    assert!(run(&written_again, None).is_ok());
    for fault in std::mem::take(&mut missed) {
        match run(&written_again, Some(fault)) {
            Err(_) => println!("{fault:?}: the case of a node written again behind a mark fails"),
            Ok(_) => missed.push(fault),
        }
    }
    assert!(
        missed.is_empty(),
        "too few cases of {cases}, and no fixed case, fail with {missed:?}"
    );
    // With nothing planted the first case passes again: a plant ends
    // with its run.
    assert!(run(&steps_of(0, STEPS), None).is_ok());
}

/// The staging sequences of the protocol's model, by its own titles:
/// the steps, how the application of the waiting batch ends, and how
/// the last commit of the transaction 0 ends. The model's `Seal` and
/// `HandOver` have no counterpart: nothing is written back here.
fn sequences() -> Vec<(&'static str, Vec<Step>, Option<Applied>, Ended)> {
    use Step::{Apply, Commit, Del, DropStaged, Put, SpBack, SpSet, Stage};
    use M::{X, Y};
    let (taken, published) = (Some(Applied::Taken), Ended::Published);
    vec![
        (
            "a put staged; another removes the key and makes it again and commits; the \
             application",
            vec![
                Stage(0, X, 1, true),
                Del(1, X, 1),
                Put(1, X, 1),
                Commit(1),
                Apply(0),
                Commit(0),
            ],
            taken,
            published,
        ),
        (
            "a new node staged; another batch of the transaction makes the key; the application \
             takes that node, and the link of the node before follows",
            vec![Stage(0, Y, 2, true), Put(0, Y, 2), Apply(0), Commit(0)],
            taken,
            published,
        ),
        (
            "the same (the links inside the change set)",
            vec![Stage(0, Y, 2, true), Put(0, Y, 2), Apply(0), Commit(0)],
            taken,
            published,
        ),
        (
            "a put staged; another batch of the transaction removes the key; the application \
             makes it again and the host's link follows",
            vec![Stage(0, Y, 1, true), Del(0, Y, 1), Apply(0), Commit(0)],
            taken,
            published,
        ),
        (
            "a put staged; another batch removes the key and a third makes it again; the \
             application",
            vec![
                Stage(0, Y, 1, true),
                Del(0, Y, 1),
                Put(0, Y, 1),
                Apply(0),
                Commit(0),
            ],
            taken,
            published,
        ),
        (
            "a put staged over a key that the transaction removed behind a savepoint; the \
             rollback; the application (a rewind and the stamp)",
            vec![
                SpSet(0),
                Del(0, Y, 1),
                Stage(0, Y, 1, true),
                SpBack(0),
                Apply(0),
                Commit(0),
            ],
            taken,
            published,
        ),
        (
            "a put staged; a foreign commit replaces the value of a node above; the \
             application; the commit is refused by the date of the read (CF2a)",
            vec![
                Stage(0, Y, 1, true),
                Put(1, X, 1),
                Commit(1),
                Apply(0),
                Commit(0),
            ],
            taken,
            Ended::Conflict,
        ),
        (
            "a put staged whose record links to a node that the transaction then removes and \
             makes again; the application",
            vec![
                Put(1, Y, 2),
                Commit(1),
                Stage(0, Y, 1, true),
                Del(0, Y, 2),
                Put(0, Y, 2),
                Apply(0),
                Commit(0),
            ],
            taken,
            published,
        ),
        (
            "a put staged whose record links to a node of the transaction that a rollback takes \
             away; the application; the commit",
            vec![
                Put(1, Y, 2),
                SpSet(0),
                Put(0, Y, 2),
                Commit(1),
                Stage(0, Y, 1, true),
                SpBack(0),
                Apply(0),
                Commit(0),
            ],
            taken,
            published,
        ),
        (
            "a put staged whose record links to a node that a foreign commit removes: in a \
             transaction that no commit has met the application is refused (NoChild), the batch \
             is gone and the transaction is as it was",
            vec![
                Put(1, Y, 2),
                Commit(1),
                Stage(0, Y, 1, true),
                Del(2, Y, 2),
                Commit(2),
                Apply(0),
                Put(0, Y, 1),
                Commit(0),
            ],
            Some(Applied::NoChild),
            published,
        ),
        (
            "the same where the transaction removes the node itself: refused as well",
            vec![
                Put(1, Y, 2),
                Commit(1),
                Stage(0, Y, 1, true),
                Del(0, Y, 2),
                Apply(0),
                Put(0, Y, 1),
                Commit(0),
            ],
            Some(Applied::NoChild),
            published,
        ),
        (
            "the same in a transaction that the foreign commit has met: the record is laid as \
             it is and the walk ends at the key with no node (WT7b); its commit fails (CF2)",
            vec![
                Put(1, Y, 2),
                Commit(1),
                Put(0, X, 1),
                Stage(0, Y, 1, true),
                Del(2, Y, 2),
                Commit(2),
                Apply(0),
                Put(0, Y, 1),
                Commit(0),
            ],
            taken,
            Ended::Conflict,
        ),
        (
            "a new node staged with the root's record; another batch of the transaction makes \
             the key; the application takes that node and writes the root's record again",
            vec![
                Del(1, X, 1),
                Commit(1),
                Stage(0, X, 1, true),
                Put(0, X, 1),
                Apply(0),
                Commit(0),
            ],
            taken,
            published,
        ),
        (
            "a put staged below a root that has no node above it; another batch of the \
             transaction makes that node; the application does not write it, and its hash stays",
            vec![
                Del(1, X, 1),
                Commit(1),
                Stage(0, Y, 1, true),
                Put(0, X, 1),
                Apply(0),
                Commit(0),
            ],
            taken,
            published,
        ),
        (
            "a put staged whose batch keeps the value of the node before it; a foreign commit \
             removes that node; the application is refused (CF2a, ValueTaken), and the \
             transaction goes on",
            vec![
                Stage(0, Y, 2, true),
                Del(1, Y, 1),
                Commit(1),
                Apply(0),
                Put(0, Y, 2),
                Commit(0),
            ],
            Some(Applied::ValueTaken),
            published,
        ),
        (
            "the same where the transaction removes the node itself (NoValue)",
            vec![
                Stage(0, Y, 2, true),
                Del(0, Y, 1),
                Apply(0),
                Put(0, Y, 2),
                Commit(0),
            ],
            Some(Applied::NoValue),
            published,
        ),
        (
            "a removal staged; another batch of the transaction removes the key; the \
             application is a write of the key that changes no node",
            vec![Stage(0, Y, 1, false), Del(0, Y, 1), Apply(0), Commit(0)],
            taken,
            published,
        ),
        (
            "a removal staged; a foreign commit removes the key; the application dates the key, \
             and a later foreign put of it makes the commit fail (CF2)",
            vec![
                Stage(0, X, 1, false),
                Del(1, X, 1),
                Commit(1),
                Apply(0),
                Put(2, X, 1),
                Commit(2),
                Commit(0),
            ],
            taken,
            Ended::Conflict,
        ),
        (
            "a batch staged and dropped; the transaction goes on",
            vec![Stage(0, Y, 2, true), DropStaged(0), Put(0, Y, 1), Commit(0)],
            None,
            published,
        ),
        (
            "a delete staged; another batch states the value of the node; the application \
             removes it",
            vec![Stage(0, Y, 1, false), Put(0, Y, 1), Apply(0), Commit(0)],
            taken,
            published,
        ),
    ]
}

#[test]
fn the_staging_sequences_of_the_protocol_s_model_end_as_the_model_has_them() {
    let mut tally = Tally::default();
    for (title, steps, applied, ended) in sequences() {
        let (made, log) = match run(&steps, None) {
            Ok(ran) => ran,
            Err(error) => panic!("{title}:\n{steps:#?}\n{error}"),
        };
        tally.add(&made);
        let application = log.iter().find(|(step, _)| *step == Step::Apply(0));
        let got = application.and_then(|(_, how)| how.ok());
        assert_eq!(got, applied, "the application of: {title}");
        let commit = log.iter().rev().find(|(step, _)| *step == Step::Commit(0));
        let got = commit.and_then(|(_, how)| how.err());
        assert_eq!(got, Some(ended), "the last commit of: {title}");
        // None of them applies its batch under the stamp it was staged
        // under.
        if applied == Some(Applied::Taken) {
            assert_eq!(made.changed_stamp, 1, "{title}");
        }
    }
    assert!(tally.removal_of_nothing >= 2, "{tally:?}");
    assert!(tally.laid_to_no_node >= 1, "{tally:?}");
    assert!(tally.kept_value_met >= 1, "{tally:?}");
}

/// The sequences of the protocol's model for savepoints, undo scopes and
/// three transactions, by its own titles, with how the last commit of
/// each transaction named ends. Its scopes of section 9 and its pending
/// marks have no counterpart here yet, and its `Seal` and `HandOver`
/// have none: nothing is written back. A handle that the model holds
/// across commits is one here too, and the write through it is a batch
/// of that handle. The first two are the shortest of two rules for
/// rewinds: an entry that comes back from behind a newer one of its
/// node reads as the transaction wrote it, and a transaction that a
/// commit met before a mark is met after the rollback to the mark.
#[allow(clippy::type_complexity)]
fn marks() -> Vec<(&'static str, Vec<Step>, Vec<(usize, Ended)>)> {
    use Ended::{Conflict, Published};
    use Step::{
        Commit, Del, Flat, Hold, Put, Rollback, ScopeBack, ScopeMerge, ScopeOpen, SpBack, SpSet,
        UndoBack, UndoFinish, UndoOpen, WriteHeld,
    };
    let (x, y) = (M::X, M::Y);
    let aux = Flat(0, 0, true);
    vec![
        (
            "a foreign commit between a write in a write scope and the scope's rollback: the \
             older entry of a node, behind the scope's, is hash-only when the commit writes \
             its key",
            vec![
                Put(0, y, 1),
                ScopeOpen(0, 0),
                Put(0, y, 1),
                Put(1, x, 1),
                Commit(1),
                ScopeBack(0, 0),
                Commit(0),
            ],
            vec![(1, Published), (0, Conflict)],
        ),
        (
            "a write scope merged after a savepoint, the rollback to the savepoint",
            vec![
                SpSet(0),
                ScopeOpen(0, 0),
                Put(0, y, 1),
                ScopeMerge(0, 0),
                SpBack(0),
                aux.clone(),
                Commit(0),
            ],
            vec![(0, Published)],
        ),
        (
            "a savepoint, an undo scope finished, a write scope merged: the rollback to the \
             savepoint takes all three",
            vec![
                SpSet(0),
                Put(0, x, 1),
                UndoOpen(0),
                Put(0, y, 1),
                UndoFinish(0),
                ScopeOpen(0, 0),
                Put(0, y, 2),
                ScopeMerge(0, 0),
                SpBack(0),
                Put(0, y, 1),
                Commit(0),
            ],
            vec![(0, Published)],
        ),
        (
            "an older entry of a node comes back from behind a newer one after a foreign commit \
             wrote its key",
            vec![
                Put(0, y, 1),
                Put(1, x, 1),
                SpSet(0),
                Put(0, x, 1),
                Commit(1),
                SpBack(0),
                Commit(0),
            ],
            vec![(1, Published), (0, Conflict)],
        ),
        (
            "a commit met a write from before a savepoint; the rollback to it leaves the \
             transaction met",
            vec![
                Put(0, x, 1),
                Del(1, x, 1),
                Put(1, x, 1),
                Commit(1),
                SpSet(0),
                SpBack(0),
                Commit(0),
            ],
            vec![(1, Published), (0, Conflict)],
        ),
        (
            "a savepoint, an undo scope opened and finished, the rollback to the savepoint",
            vec![
                Put(0, x, 1),
                SpSet(0),
                UndoOpen(0),
                Put(0, y, 1),
                UndoFinish(0),
                SpBack(0),
                Commit(0),
            ],
            vec![(0, Published)],
        ),
        (
            "a savepoint, an undo scope opened and rolled back, the rollback to the savepoint",
            vec![
                Put(0, x, 1),
                SpSet(0),
                aux.clone(),
                UndoOpen(0),
                Put(0, y, 1),
                UndoBack(0),
                SpBack(0),
                Commit(0),
            ],
            vec![(0, Published)],
        ),
        (
            "two savepoints with an undo scope between them, both rolled back to",
            vec![
                SpSet(0),
                Put(0, x, 1),
                UndoOpen(0),
                Put(0, y, 1),
                UndoFinish(0),
                SpSet(0),
                Put(0, y, 2),
                SpBack(0),
                SpBack(0),
                Put(0, y, 1),
                Commit(0),
            ],
            vec![(0, Published)],
        ),
        (
            "a foreign commit between the savepoint and the undo scope",
            vec![
                Put(0, x, 1),
                SpSet(0),
                Put(1, y, 1),
                Commit(1),
                UndoOpen(0),
                Put(0, y, 2),
                UndoBack(0),
                SpBack(0),
                Commit(0),
            ],
            vec![(0, Conflict)],
        ),
        (
            "case A4: a savepoint, a put, a foreign put of the key, the rollback, the commit",
            vec![
                SpSet(0),
                Put(0, x, 1),
                Put(1, x, 1),
                Commit(1),
                SpBack(0),
                aux.clone(),
                Commit(0),
            ],
            vec![(0, Published)],
        ),
        (
            "case A5: a put, a savepoint, a put again, a foreign put, the rollback: the commit \
             is refused by the first put",
            vec![
                Put(0, x, 1),
                SpSet(0),
                Put(0, x, 1),
                Put(1, x, 1),
                Commit(1),
                SpBack(0),
                Commit(0),
            ],
            vec![(0, Conflict)],
        ),
        (
            "case A5b: a savepoint, a put, a foreign put, the rollback, a put again, the commit",
            vec![
                SpSet(0),
                Put(0, x, 1),
                Put(1, x, 1),
                Commit(1),
                SpBack(0),
                Put(0, x, 1),
                Commit(0),
            ],
            vec![(0, Published)],
        ),
        (
            "a foreign commit between the undo scope's end and the rollback: the older entry \
             of a node, behind the scope's, is hash-only when the commit writes its key",
            vec![
                Put(0, y, 1),
                SpSet(0),
                UndoOpen(0),
                Put(0, y, 1),
                UndoFinish(0),
                Put(1, x, 1),
                Commit(1),
                SpBack(0),
                Commit(0),
            ],
            vec![(0, Conflict)],
        ),
        (
            "a rollback to a savepoint after a commit met a write from before it",
            vec![
                Put(0, x, 1),
                SpSet(0),
                aux.clone(),
                Del(1, x, 1),
                Put(1, x, 1),
                Commit(1),
                SpBack(0),
                Commit(0),
            ],
            vec![(0, Conflict)],
        ),
        (
            "aux written behind a savepoint",
            vec![SpSet(0), aux, SpBack(0), Put(0, x, 1), Commit(0)],
            vec![(0, Published)],
        ),
        (
            "staged costs behind a savepoint",
            vec![Put(0, x, 1), SpSet(0), Put(0, y, 1), SpBack(0), Commit(0)],
            vec![(0, Published)],
        ),
        (
            "a savepoint asked for inside an undo scope poisons; the rollback of the whole \
             clears it",
            vec![
                Put(0, x, 1),
                UndoOpen(0),
                SpSet(0),
                Rollback(0),
                Put(0, y, 1),
                Commit(0),
            ],
            vec![(0, Published)],
        ),
        (
            "a write of a poisoned transaction",
            vec![Put(0, x, 1), UndoOpen(0), SpSet(0), Put(0, y, 1), Commit(0)],
            vec![(0, Ended::Poisoned)],
        ),
        (
            "a handle read before a savepoint, a write of the node behind it, the rollback, \
             the write through the handle",
            vec![
                Hold(0, y, 1),
                SpSet(0),
                Put(0, y, 1),
                SpBack(0),
                WriteHeld(0, true),
                Commit(0),
            ],
            vec![(0, Published)],
        ),
        (
            "three: two commits in a row by two writers under an open transaction",
            vec![
                Put(0, y, 1),
                Put(1, x, 1),
                Commit(1),
                Put(2, x, 1),
                Commit(2),
                Commit(0),
            ],
            vec![(1, Published), (2, Published), (0, Conflict)],
        ),
        (
            "three: a value replaced by one and the node removed by another under an open \
             transaction",
            vec![
                Put(0, y, 1),
                Put(1, x, 1),
                Commit(1),
                Del(2, x, 1),
                Commit(2),
                Commit(0),
            ],
            vec![(1, Published), (2, Published), (0, Conflict)],
        ),
        (
            "three: a key removed by one, made again by another, written through a handle by \
             the third",
            vec![
                Hold(0, y, 1),
                Del(1, y, 1),
                Commit(1),
                Put(2, y, 1),
                Commit(2),
                WriteHeld(0, true),
                Commit(0),
            ],
            vec![(0, Published)],
        ),
        (
            "three: the identity a write takes when two commits have moved it",
            vec![
                Hold(0, y, 1),
                Del(1, y, 1),
                Put(1, y, 1),
                Commit(1),
                Del(2, y, 1),
                Put(2, y, 1),
                Commit(2),
                WriteHeld(0, true),
                Commit(0),
            ],
            vec![(0, Published)],
        ),
        (
            "three: the same with the value kept: the commit is refused",
            vec![
                Hold(0, y, 1),
                Del(1, y, 1),
                Put(1, y, 1),
                Commit(1),
                Del(2, y, 1),
                Put(2, y, 1),
                Commit(2),
                WriteHeld(0, false),
                Commit(0),
            ],
            vec![(0, Conflict)],
        ),
        (
            "three: a transaction that a commit met rolls back to its savepoint and commits; \
             its commit meets the third",
            vec![
                SpSet(0),
                Put(0, y, 1),
                Put(2, y, 2),
                Put(1, x, 1),
                Commit(1),
                SpBack(0),
                Put(0, x, 1),
                Commit(0),
                Commit(2),
            ],
            vec![(1, Published), (0, Published), (2, Conflict)],
        ),
    ]
}

#[test]
fn the_sequences_of_marks_and_rewinds_end_as_the_protocol_s_model_has_them() {
    let mut tally = Tally::default();
    for (title, steps, ended) in marks() {
        let (made, log) = match run(&steps, None) {
            Ok(ran) => ran,
            Err(error) => panic!("{title}:\n{steps:#?}\n{error}"),
        };
        tally.add(&made);
        for (t, wanted) in ended {
            let commit = log.iter().rev().find(|(step, _)| *step == Step::Commit(t));
            let got = commit.and_then(|(_, how)| how.err());
            assert_eq!(got, Some(wanted), "the last commit of {t} in: {title}");
        }
    }
    // The two writes through a handle whose key's node two commits made
    // anew, one that states its value and one that keeps it, and the
    // one whose node one commit made anew.
    assert_eq!((tally.moved, tally.moved_twice), (3, 2), "{tally:?}");
    assert!(tally.kept_value_met >= 1, "{tally:?}");
}
