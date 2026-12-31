//! The sequences of the protocol's model of generations: three prefixes,
//! of which two have a Merk of two keys in the pages and the third has
//! none; records with no path above them; every read of every
//! transaction held against a map by prefix and key after each step.
//!
//! The map is the subtrees and the records as they are committed, with
//! what the transaction did laid over them in the order it did it: a
//! record that it wrote is read wherever a subtree is entered under its
//! prefix then, a drop takes what is there then, and a move takes what
//! is under its prefix then to the other (`transactions.md` RD3, WT7,
//! WT7b).
//!
//! A take, which the model has as a drop that names a subtree above, is
//! the drop of the Merk that hosts the subtree: the committed one under
//! C is entered under a node of B there. The Merks of A and B hang under
//! nodes of a fourth Merk, H, which hosts every subtree that a move
//! brings anywhere.

use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Bound,
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{atomic::Ordering::Relaxed, Arc},
};

use lignin_tree::{
    hash::Stale,
    layer::{Brought, Handle, Hosts, Identity, Key, Record, Small, Value},
};

use super::{cell, named, named_at};
use crate::{
    txn::{
        Batch, BatchError, HostName, HostPut, Hosted, MerkWrite, NodePut, RootPut, Subtree,
        SubtreeWrite, ValuePut,
    },
    writer::{
        fault::{plant, Fault},
        Base, Committed, Kept, Namespaces, Pages, PagesEntry, PagesHosted, Read, Session, Staged,
        Txn, WriterError,
    },
};

const TXNS: usize = 3;
const KEYS: [u8; 2] = [0, 1];
/// The prefix of the Merk whose nodes host A, B and what a move brings
/// anywhere.
const H: usize = 3;

/// The subtree under the prefix `p`: A, B and C of the model, and H.
fn subtree(p: usize) -> Subtree {
    Subtree::new([[0xA0; 32], [0xB0; 32], [0xC0; 32], [0x70; 32]][p])
}

/// The key of the node of H that hosts the subtree under the prefix `p`.
fn host_key(p: usize) -> u8 {
    10 + p as u8
}

/// The pages: A0 = 1, A1 = 2, B0 = 3, B1 = 4, nothing under C, and in H
/// the nodes that host A and B, and the node that hosts what is entered
/// under C.
struct Under {
    nodes: BTreeMap<(Subtree, u8), (Record, u8)>,
}

impl Under {
    fn new() -> Self {
        let mut nodes = BTreeMap::new();
        let held = [
            (0, 0, 1),
            (0, 1, 2),
            (1, 0, 3),
            (1, 1, 4),
            (H, host_key(0), 100),
            (H, host_key(1), 101),
            (H, host_key(2), 102),
        ];
        for (slot, (p, key, value)) in held.into_iter().enumerate() {
            let record = Record {
                key: Key::new(&[key]),
                feature: Small::new(&[0]),
                value_hash: [value; 32],
                kv_hash: [value; 32],
                left: None,
                right: None,
                value: Value::Cell,
                value_len: 1,
                cell: cell(slot as u16 + 1).place,
                brought: Brought::default(),
                hosts: Hosts::Cell,
                changed: Default::default(),
                other_length: false,
                spare: Default::default(),
            };
            nodes.insert((subtree(p), key), (record, value));
        }
        Self { nodes }
    }

    fn found(&self, subtree: Subtree, key: &[u8]) -> Option<&(Record, u8)> {
        match key {
            [key] => self.nodes.get(&(subtree, *key)),
            _ => None,
        }
    }

    /// What the pages hold of a subtree: H alone, A and B each under
    /// its node of H, and nothing under C.
    fn entered(of: Subtree) -> Option<PagesEntry> {
        let p = (0..4).find(|p| subtree(*p) == of)?;
        match p {
            0 | 1 => Some(PagesEntry {
                id: p as u64 + 1,
                above: vec![9],
                tree_type: vec![0],
                host: Some(HostName {
                    subtree: subtree(H),
                    key: [host_key(p)][..].into(),
                    position: 0,
                }),
                root_key: Some(vec![0]),
                merk: None,
            }),
            H => Some(PagesEntry {
                id: 9,
                above: Vec::new(),
                tree_type: vec![0],
                host: None,
                root_key: Some(vec![host_key(0)]),
                merk: None,
            }),
            _ => None,
        }
    }
}

impl Under {
    /// The namespaces of the pages: H, which no element hosts.
    fn namespaces() -> Namespaces {
        let entered = (0..4).filter_map(|p| Some((subtree(p), Self::entered(subtree(p))?)));
        Namespaces::among(entered)
    }

    /// Whether the cell of the node that `host` names has the root of a
    /// Merk: the nodes of H under which A and B hang do.
    fn hosts(host: &HostName) -> bool {
        (0..3).any(|p| {
            let entry = Self::entered(subtree(p));
            entry.is_some_and(|entry| {
                let under = entry.host.as_ref();
                let here = |at: &HostName| at.subtree == host.subtree && at.key == host.key;
                under.is_some_and(here) && entry.root_key.is_some()
            })
        })
    }

    /// The node of H that hosts what is entered under the prefix `p`.
    fn hosting(p: usize) -> HostName {
        HostName {
            subtree: subtree(H),
            key: [host_key(p)][..].into(),
            position: 0,
        }
    }

    /// The node of the pages that `identity` is the identity of.
    fn page(&self, identity: Identity) -> Option<Record> {
        let of_cell = |(record, _): &&(Record, u8)| {
            record.cell.is_some_and(|cell| named_at(cell) == identity)
        };
        self.nodes
            .values()
            .find(of_cell)
            .map(|(record, _)| record.clone())
    }
}

impl Base for Under {
    fn find(&self, subtree: Subtree, key: &[u8]) -> Result<Option<(Identity, Record)>, String> {
        let found = self.found(subtree, key);
        Ok(found.map(|(record, _)| (named(record), record.clone())))
    }

    fn node(&self, subtree: Subtree, key: &[u8], at: Handle) -> Result<Option<Record>, String> {
        let found = self.found(subtree, key).map(|(record, _)| record.clone());
        Ok(found.filter(|record| record.cell == at.place))
    }

    fn value(&self, subtree: Subtree, key: &[u8], _at: Handle) -> Result<Vec<u8>, String> {
        let found = self.found(subtree, key).map(|(_, value)| vec![*value]);
        found.ok_or_else(|| "no cell".to_owned())
    }

    fn record(&self, _unit: crate::txn::Unit, _key: &[u8]) -> Result<Option<Vec<u8>>, String> {
        Ok(None)
    }

    fn flat_keys(
        &self,
        _unit: crate::txn::Unit,
        _start: &[u8],
        _end: Option<&[u8]>,
    ) -> Result<Vec<Vec<u8>>, String> {
        Ok(Vec::new())
    }

    fn entry(&self, subtree: Subtree) -> Result<Option<PagesEntry>, String> {
        Ok(Self::entered(subtree))
    }

    fn hosted(
        &self,
        subtree: Subtree,
        host: &HostName,
        _at: Option<Handle>,
    ) -> Result<PagesHosted, String> {
        Ok(super::hosted_as_entered(Self::entered(subtree), host))
    }

    fn hosts_any(&self, host: &HostName, _at: Option<Handle>) -> Result<bool, String> {
        // What a node of H hosts is its first: no cell names a root at
        // a later position.
        Ok(host.position == 0 && Self::hosts(host))
    }

    fn below(&self, of: Subtree) -> Result<Vec<(Subtree, PagesEntry)>, String> {
        let below = (0..2).filter(|_| of == subtree(H));
        let below = below.filter_map(|p| Some((subtree(p), Self::entered(subtree(p))?)));
        Ok(below.collect())
    }
}

impl Pages for Under {
    type Node = Record;
    type Error = WriterError;

    fn node(
        &self,
        subtree: Subtree,
        key: &[u8],
        _hint: Option<Handle>,
        with_value: bool,
    ) -> Result<Option<Record>, WriterError> {
        let found = self.found(subtree, key);
        Ok(found.map(|(record, value)| {
            let record = record.clone();
            if with_value {
                record.brought.keep(Arc::from(&[*value][..]));
            }
            record
        }))
    }

    fn root_at(&self, _subtree: Subtree, _key: &[u8]) -> Result<Option<Handle>, WriterError> {
        Ok(None)
    }

    fn entry(&self, subtree: Subtree) -> Result<Option<PagesEntry>, WriterError> {
        Ok(Self::entered(subtree))
    }

    fn hosted(
        &self,
        subtree: Subtree,
        host: &HostName,
        _at: Option<Handle>,
    ) -> Result<PagesHosted, WriterError> {
        Ok(super::hosted_as_entered(Self::entered(subtree), host))
    }

    fn hosts_any(&self, host: &HostName, at: Option<Handle>) -> Result<bool, WriterError> {
        Base::hosts_any(self, host, at).map_err(WriterError::Base)
    }

    fn beside(
        &self,
        subtree: Subtree,
        from: std::ops::Bound<&[u8]>,
        back: bool,
    ) -> Result<Option<Vec<u8>>, WriterError> {
        let of = self.nodes.iter().filter(|((of, _), _)| *of == subtree);
        Ok(super::nearest(
            of.map(|(_, (record, _))| &*record.key),
            from,
            back,
        ))
    }

    fn flat_beside(
        &self,
        _unit: crate::txn::Unit,
        _from: std::ops::Bound<&[u8]>,
        _back: bool,
    ) -> Result<Option<Vec<u8>>, WriterError> {
        Ok(None)
    }

    fn neighbour(
        &self,
        column: crate::txn::Column,
        from: Subtree,
        back: bool,
    ) -> Result<Option<Subtree>, WriterError> {
        let nodes = self.nodes.keys().map(|(of, _)| *of);
        let nodes = nodes.filter(|_| column == crate::txn::Column::Data);
        Ok(super::neighbour(nodes, from, back))
    }

    fn handle(&self, node: &Record) -> Option<Handle> {
        node.cell.map(|place| Handle::at(named(node), place))
    }

    fn record(&self, _key: &[u8], node: &Record) -> Option<Record> {
        Some(node.clone())
    }
}

/// A step of a sequence, as the model names it.
#[derive(Debug, Clone, Copy)]
enum Step {
    /// The transaction puts the key of the prefix.
    Put(usize, usize, u8),
    /// The transaction's commit is published, or has nothing to
    /// publish.
    Commit(usize),
    /// The transaction's commit ends in a conflict.
    Conflict(usize),
    Rollback(usize),
    /// The transaction enters the prefix if no subtree is entered there,
    /// as a Merk that stands alone.
    Enter(usize, usize),
    /// The same, under the node 0 of the Merk of another prefix.
    EnterUnder(usize, usize, usize),
    /// The transaction enters the prefix as a subtree that is new.
    Make(usize, usize),
    /// The transaction drops the subtree under the prefix.
    Drop(usize, usize),
    /// The transaction drops the subtree and makes it again, in one
    /// batch.
    Remake(usize, usize),
    /// The transaction clears the Merk of the subtree.
    Clear(usize, usize),
    /// The transaction moves the subtree under the first prefix to the
    /// second.
    Move(usize, usize, usize),
    /// The transaction 0 stages a put that waits in its batch.
    Stage(usize, u8),
    /// The transaction 0 applies what waits.
    Apply,
    /// The transaction 0 applies what waits, and is refused: no subtree
    /// is entered under the prefix.
    ApplyRefused,
    /// The transaction 0 sets a savepoint.
    SpSet,
    /// The transaction 0 rolls back to its savepoint.
    SpBack,
    /// The transaction takes a subtree out and puts the key of a prefix
    /// in one batch, through the handle that read the key before the
    /// batch: a put of a new value, or with `true` one that keeps the
    /// value the handle read. The batch ends as the last says.
    TakeAndPut(usize, Taking, usize, u8, bool, Took),
}

/// What a batch states of subtrees beside the put that it carries
/// ([`Case::take_and_put`]).
#[derive(Debug, Clone, Copy)]
enum Taking {
    /// The subtree under the prefix is dropped.
    Drop(usize),
    /// It is dropped and made again.
    Remake(usize),
    /// Its Merk is cleared.
    Clear(usize),
    /// The subtree under the second prefix is dropped, and the one
    /// under the first is moved there.
    MoveOnto(usize, usize),
    /// The subtree under the first prefix is dropped and made again,
    /// and one is entered under the second again, under the node 0 of
    /// the first, which the batch puts.
    RemakeAbove(usize, usize),
}

/// How a batch that takes a subtree out and puts a key ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Took {
    /// It is applied.
    Applied,
    /// It is refused: its put is under a prefix that its move names
    /// (`BatchError::Moved`, the rule of a batch's form).
    Moved,
    /// It is refused: nothing is entered under the prefix of its put
    /// once its subtrees are applied.
    NotEntered,
    /// It is refused: its put keeps a value, and no node is under its
    /// key once its subtrees are applied.
    NoValue,
}

/// A put that waits: the stamp its handle was opened under, the prefix,
/// the key, the value, and where the handle read a node under the key.
type Waiting = ((u64, u64), usize, u8, u8, Option<Handle>);

/// What a transaction did, as the map takes it.
#[derive(Debug, Clone, Copy)]
enum Did {
    Put(usize, u8, u8),
    Del(usize, u8),
    /// Entered the prefix if nothing was entered there, under a node of
    /// the Merk of another prefix or alone.
    Enter(usize, Option<usize>),
    /// Stated the same where a subtree was entered under the prefix,
    /// with the host that one had: nothing then, and an enter of the
    /// prefix where its writes are laid out again over a commit that
    /// took the subtree out.
    Found(usize, Option<usize>),
    /// Entered the prefix as a subtree that is new, under a node of
    /// the Merk of another prefix or alone.
    Make(usize, Option<usize>),
    Drop(usize),
    /// Cleared the Merk under the prefix.
    Clear(usize),
    /// Moved the subtree under the first prefix to the second, under a
    /// node of H.
    Move(usize, usize),
}

impl Did {
    /// Whether it states something of the subtree under `p` as a whole.
    fn states(&self, p: usize) -> bool {
        match *self {
            Self::Enter(of, _)
            | Self::Found(of, _)
            | Self::Make(of, _)
            | Self::Drop(of)
            | Self::Clear(of) => of == p,
            Self::Move(from, to) => from == p || to == p,
            Self::Put(..) | Self::Del(..) => false,
        }
    }
}

/// What a transaction wrote since it last ended, as the conflict rule
/// counts it: each key with the version that the operation of its first
/// write read, and each subtree it took out, cleared or named in a move
/// with the version of that operation (`transactions.md` WT5, CF5, MV6).
#[derive(Debug, Clone, Default)]
struct Entries {
    keys: BTreeMap<(usize, u8), u64>,
    taken: Vec<(usize, u64)>,
    /// The prefixes that its moves name.
    moved: BTreeSet<usize>,
}

/// What a commit wrote: its version, its keys, and the prefixes it took.
type Wrote = (u64, BTreeSet<(usize, u8)>, BTreeSet<usize>);

/// The subtrees and the records: as they are committed, or as a
/// transaction has them.
#[derive(Debug, Clone, Default)]
struct Map {
    records: BTreeMap<(usize, u8), u8>,
    entered: [bool; 3],
    /// The prefix of the Merk that hosts the subtree under each prefix.
    host: [Option<usize>; 3],
}

impl Map {
    /// Takes out the subtree under `p`, and every subtree that is
    /// entered under a node of its Merk.
    fn drop(&mut self, p: usize) {
        self.entered[p] = false;
        self.host[p] = None;
        self.records.retain(|(of, _), _| *of != p);
        self.below(p);
    }

    /// Takes out every subtree that is entered under a node of the Merk
    /// under `p`.
    fn below(&mut self, p: usize) {
        for below in 0..3 {
            if self.entered[below] && self.host[below] == Some(p) {
                self.drop(below);
            }
        }
    }

    fn take(&mut self, did: Did) {
        match did {
            Did::Put(p, key, value) => {
                self.records.insert((p, key), value);
            }
            Did::Del(p, key) => {
                self.records.remove(&(p, key));
            }
            Did::Enter(p, host) | Did::Found(p, host) => {
                if !self.entered[p] {
                    self.entered[p] = true;
                    self.host[p] = host;
                }
            }
            Did::Make(p, host) => {
                if !self.entered[p] {
                    self.entered[p] = true;
                    self.host[p] = host;
                }
            }
            Did::Drop(p) => self.drop(p),
            // The subtree stays, with no record, and what its Merk
            // hosted goes.
            Did::Clear(p) => {
                self.records.retain(|(of, _), _| *of != p);
                self.below(p);
            }
            // What is under the first prefix is under the second, and
            // what hung under its Merk, which the move does not name,
            // has left.
            Did::Move(p, q) => {
                if !self.entered[p] {
                    return;
                }
                let of_p = self.records.iter().filter(|((of, _), _)| *of == p);
                let moved: Vec<(u8, u8)> = of_p.map(|((_, key), value)| (*key, *value)).collect();
                self.records.retain(|(of, _), _| *of != p && *of != q);
                self.below(p);
                (self.entered[p], self.host[p]) = (false, None);
                (self.entered[q], self.host[q]) = (true, Some(H));
                for (key, value) in moved {
                    self.records.insert((q, key), value);
                }
            }
        }
    }
}

/// The writer and the map, side by side.
struct Case<'s> {
    under: &'s Under,
    session: &'s Session,
    txns: Vec<Txn<'s>>,
    committed: Map,
    /// What each transaction did, the newest last.
    did: Vec<Vec<Did>>,
    /// What each transaction wrote, for the conflict rule.
    entries: Vec<Entries>,
    /// What the commits wrote.
    commits: Vec<Wrote>,
    /// How many commits were published.
    version: u64,
    /// What the transaction 0 had done when it set its savepoint.
    saved: Option<usize>,
    /// How many records each transaction has put.
    puts: Vec<u8>,
    waiting: Option<Waiting>,
    /// The steps of a random history, as they were drawn.
    trace: Vec<String>,
    /// Whether the random steps enter every subtree under its node of
    /// H, and move subtrees.
    hosted: bool,
}

impl<'s> Case<'s> {
    fn new(under: &'s Under, session: &'s Session) -> Self {
        let records = [((0, 0), 1), ((0, 1), 2), ((1, 0), 3), ((1, 1), 4)];
        Self {
            under,
            session,
            txns: (0..TXNS).map(|_| session.begin()).collect(),
            committed: Map {
                records: records.into_iter().collect(),
                entered: [true, true, false],
                host: [Some(H), Some(H), None],
            },
            did: vec![Vec::new(); TXNS],
            entries: vec![Entries::default(); TXNS],
            commits: Vec::new(),
            version: 0,
            saved: None,
            puts: vec![0; TXNS],
            waiting: None,
            trace: Vec::new(),
            hosted: false,
        }
    }

    /// What `txn` reads under the key of the prefix: the value, and the
    /// handle a write through that read names.
    fn read(
        &self,
        txn: &Txn<'_>,
        p: usize,
        key: u8,
    ) -> Result<(Option<u8>, Option<Handle>), WriterError> {
        let read = txn.read(self.under, subtree(p), None, &[key], None, true)?;
        Ok(match read.1 {
            Read::None => (None, None),
            Read::Page(node) => {
                let value = node.brought.get().expect("the value was asked for")[0];
                let at = node.cell.map(|place| Handle::at(named(&node), place));
                (Some(value), at)
            }
            Read::Entry(identity, record) => {
                let value = txn.value_of(self.under, subtree(p), identity, &record)?;
                let place = record.cell;
                (Some(value[0]), Some(Handle { identity, place }))
            }
        })
    }

    /// The value that the next put of the transaction `t` writes.
    fn next(&mut self, t: usize) -> u8 {
        let value = (t as u8 + 1) * 16 + self.puts[t];
        self.puts[t] += 1;
        value
    }

    /// Applies a put of the transaction `t` under the stamp `stamp`.
    fn put(
        &mut self,
        t: usize,
        stamp: (u64, u64),
        p: usize,
        key: u8,
        value: u8,
        at: Option<Handle>,
    ) -> Result<(), WriterError> {
        let (key_bytes, value_bytes, hash) = ([key], [value], [value; 32]);
        let nodes = [NodePut {
            key: &key_bytes,
            feature: &[0],
            value_hash: &hash,
            kv_hash: &hash,
            left: None,
            right: None,
            hosted: Hosted::Keep,
            value: ValuePut::Value(&value_bytes),
            stale: Stale::NONE,
            at: at.map(Handle::carried),
        }];
        // The Merk has a node from here on: its change set says so, as
        // every change set of a Merk states its root.
        let merks = [MerkWrite {
            subtree: subtree(p),
            nodes: &nodes,
            removed: &[],
            root: RootPut::Set(Some(&key_bytes)),
            anchored: false,
            whole: false,
        }];
        let batch = Batch {
            merks: &merks,
            ..Batch::default()
        };
        // A put through no handle is of a key that had no node as its
        // handle read the Merk.
        let made = |_: Subtree, _: &[u8]| at.is_none();
        let staged = Staged {
            stamp: Some(stamp),
            oldest: None,
            kept: &|_, _| None,
            made: &made,
            tight: true,
        };
        self.txns[t].apply(&batch, &staged, self.under)?;
        self.did[t].push(Did::Put(p, key, value));
        (self.entries[t].keys.entry((p, key))).or_insert(self.version);
        Ok(())
    }

    /// Applies the removal of the key of the prefix by the transaction
    /// `t`.
    fn remove(&mut self, t: usize, p: usize, key: u8) -> Result<(), WriterError> {
        let key_bytes = [key];
        let removed = [&key_bytes[..]];
        let merks = [MerkWrite {
            subtree: subtree(p),
            nodes: &[],
            removed: &removed,
            root: RootPut::Keep,
            anchored: false,
            whole: false,
        }];
        let batch = Batch {
            merks: &merks,
            ..Batch::default()
        };
        let staged = Staged::at(self.txns[t].stamp());
        self.txns[t].apply(&batch, &staged, self.under)?;
        self.did[t].push(Did::Del(p, key));
        (self.entries[t].keys.entry((p, key))).or_insert(self.version);
        Ok(())
    }

    /// Applies what the transaction `t` does to subtrees as a whole.
    fn subtrees(
        &mut self,
        t: usize,
        writes: &[SubtreeWrite<'_>],
        did: &[Did],
    ) -> Result<(), WriterError> {
        let batch = Batch {
            subtrees: writes,
            ..Batch::default()
        };
        let staged = Staged::at(self.txns[t].stamp());
        self.txns[t].apply(&batch, &staged, self.under)?;
        for did in did {
            if let Did::Drop(p) | Did::Clear(p) = did {
                self.entries[t].taken.push((*p, self.version));
            }
        }
        self.did[t].extend_from_slice(did);
        Ok(())
    }

    /// Moves the subtree under `p` to `q` in the transaction `t`: the
    /// move, and the put of the node of H that hosts it from here on.
    fn moved(&mut self, t: usize, p: usize, q: usize) -> Result<(), WriterError> {
        let (key, value, hash) = ([host_key(q)], [q as u8], [200 + q as u8; 32]);
        let hosted = [subtree(q)];
        let (_, at) = self.read(&self.txns[t], H, key[0])?;
        // The read of the node that hosts the subtree before.
        let (_, read) = self.read(&self.txns[t], H, host_key(p))?;
        let nodes = [NodePut {
            key: &key,
            feature: &[0],
            value_hash: &hash,
            kv_hash: &hash,
            left: None,
            right: None,
            hosted: Hosted::Set(&hosted),
            value: ValuePut::Value(&value),
            stale: Stale::NONE,
            at: at.map(Handle::carried),
        }];
        let merks = [MerkWrite {
            subtree: subtree(H),
            nodes: &nodes,
            removed: &[],
            root: RootPut::Keep,
            anchored: false,
            whole: false,
        }];
        let moves = [SubtreeWrite::Move {
            from: subtree(p),
            to: subtree(q),
            host: HostPut {
                subtree: subtree(H),
                key: &key,
                position: 0,
            },
            read: read.map(Handle::carried),
            below: &[],
        }];
        let batch = Batch {
            merks: &merks,
            subtrees: &moves,
            ..Batch::default()
        };
        let made = |_: Subtree, _: &[u8]| at.is_none();
        let staged = Staged {
            stamp: Some(self.txns[t].stamp()),
            oldest: None,
            kept: &|_, _| None,
            made: &made,
            tight: true,
        };
        self.txns[t].apply(&batch, &staged, self.under)?;
        self.did[t].push(Did::Move(p, q));
        let entries = &mut self.entries[t];
        entries.keys.entry((H, key[0])).or_insert(self.version);
        entries.taken.extend([(p, self.version), (q, self.version)]);
        entries.moved.extend([p, q]);
        Ok(())
    }

    /// Applies one batch of the transaction `t` that states of subtrees
    /// what `taking` says and puts `key` under `w`, through the handle
    /// that read the key under `w` before the batch: a put of a new
    /// value, or with `keeps` one that keeps the value which the handle
    /// read, where it read one. `w` is a prefix of the map, or H with
    /// the key of a node that hosts a subtree.
    ///
    /// What the map owes is worked out first, and the writer is held to
    /// it: how the batch ends, and which node the put is of. A put
    /// under a key that has a node once the subtrees of the batch are
    /// applied is of that node, whatever its handle named: of the Merk
    /// that a move brought, the node it had under the prefix it came
    /// from. A put under a key that has none is of a new node. Gives
    /// back how the batch ended, and whether the Merk under `w` is
    /// another than the handle read.
    fn take_and_put(
        &mut self,
        t: usize,
        taking: Taking,
        (w, key, keeps): (usize, u8, bool),
    ) -> Result<(Took, bool), String> {
        let hosted = self.hosted;
        let new_host = hosted.then_some(H);
        let before = self.view(Some(t));
        let did: Vec<Did> = match taking {
            Taking::Drop(p) => vec![Did::Drop(p)],
            Taking::Remake(p) => vec![Did::Drop(p), Did::Make(p, new_host)],
            Taking::Clear(p) => vec![Did::Clear(p)],
            Taking::MoveOnto(p, q) => vec![Did::Drop(q), Did::Move(p, q)],
            Taking::RemakeAbove(a, p) => {
                vec![Did::Drop(a), Did::Make(a, new_host), Did::Enter(p, Some(a))]
            }
        };
        let mut after = before.clone();
        for did in &did {
            after.take(*did);
        }
        let read = |p: usize, key: u8| {
            let read = self.read(&self.txns[t], p, key);
            read.map_err(|error| format!("a read of {p}/{key}: {error}"))
        };
        let (held, at) = read(w, key)?;
        let keeps = keeps && held.is_some();
        // H is no prefix of the map: its Merk stands whatever the batch
        // takes, with the nodes that the pages have.
        let entered = w == H || after.entered[w];
        // The node that stands under the key once the subtrees of the
        // batch are applied: of the Merk that the move brought, the
        // node it had under its prefix before.
        let from = match taking {
            Taking::MoveOnto(p, q) if q == w => p,
            _ => w,
        };
        let stands = match w == H || (entered && after.records.contains_key(&(w, key))) {
            true => read(from, key)?.1,
            false => None,
        };
        let another = match taking {
            Taking::Drop(p) | Taking::Remake(p) | Taking::Clear(p) => {
                w == p || (w != H && before.host[w] == Some(p))
            }
            Taking::MoveOnto(p, q) => w == p || w == q,
            Taking::RemakeAbove(a, p) => w == a || w == p,
        };
        let named = matches!(taking, Taking::MoveOnto(p, q) if w == p || w == q);
        let owed = match () {
            () if named => Took::Moved,
            () if !entered => Took::NotEntered,
            () if keeps && stands.is_none() => Took::NoValue,
            () => Took::Applied,
        };
        // What the move states: the read of the node that hosts its
        // subtree before, and the put of the node of H that hosts it
        // from here on.
        let moving = match taking {
            Taking::MoveOnto(p, q) => {
                let (_, read_host) = read(H, host_key(p))?;
                let (_, at_host) = read(H, host_key(q))?;
                Some((p, q, read_host, at_host))
            }
            _ => None,
        };
        // The node 0 of the Merk that is made again hosts the subtree
        // that the batch enters below it: the batch puts it, through
        // the handle that read the key before.
        let above = match taking {
            Taking::RemakeAbove(a, p) => {
                assert!(w != a, "the put of the batch is under another prefix");
                let (_, at_above) = read(a, 0)?;
                Some((a, p, at_above))
            }
            _ => None,
        };
        let value = match (keeps, held) {
            (true, Some(held)) => held,
            _ => self.next(t),
        };
        let above_value = above.map(|_| self.next(t));
        let (key_bytes, value_bytes, hash) = ([key], [value], [value; 32]);
        let held_bytes = [held.unwrap_or_default()];
        let type_of = [0u8];
        let node_0 = [0u8];
        let host_keys = [[host_key(0)], [host_key(1)], [host_key(2)]];
        let under_h = |p: usize| HostPut {
            subtree: subtree(H),
            key: &host_keys[p],
            position: 0,
        };
        let drop = |p: usize| SubtreeWrite::Drop {
            subtree: subtree(p),
        };
        let make = |p: usize| SubtreeWrite::Enter {
            subtree: subtree(p),
            tree_type: &type_of,
            host: hosted.then(|| under_h(p)),
        };
        let writes: Vec<SubtreeWrite<'_>> = match taking {
            Taking::Drop(p) => vec![drop(p)],
            Taking::Remake(p) => vec![drop(p), make(p)],
            Taking::Clear(p) => vec![SubtreeWrite::Clear {
                subtree: subtree(p),
            }],
            Taking::MoveOnto(p, q) => vec![
                drop(q),
                SubtreeWrite::Move {
                    from: subtree(p),
                    to: subtree(q),
                    host: under_h(q),
                    read: (moving.and_then(|(_, _, read_host, _)| read_host)).map(Handle::carried),
                    below: &[],
                },
            ],
            Taking::RemakeAbove(a, p) => vec![
                drop(a),
                make(a),
                SubtreeWrite::EnterIfAbsent {
                    subtree: subtree(p),
                    tree_type: &type_of,
                    host: Some(HostPut {
                        subtree: subtree(a),
                        key: &node_0,
                        position: 0,
                    }),
                },
            ],
        };
        // A node of H that hosted the subtree which the batch dropped
        // hosts none from here on.
        let nodes = [NodePut {
            key: &key_bytes,
            feature: &[0],
            value_hash: &hash,
            kv_hash: &hash,
            left: None,
            right: None,
            hosted: match w == H {
                true => Hosted::Set(&[]),
                false => Hosted::Keep,
            },
            value: match keeps {
                true => ValuePut::Keep,
                false => ValuePut::Value(&value_bytes),
            },
            stale: Stale::NONE,
            at: at.map(Handle::carried),
        }];
        let moved_to = moving.map(|(_, q, ..)| q);
        let (host_value, host_hash, host_hosts) = match moved_to {
            Some(q) => ([q as u8], [200 + q as u8; 32], [subtree(q)]),
            None => ([0], [0; 32], [subtree(H)]),
        };
        let host_nodes = [NodePut {
            key: &host_keys[moved_to.unwrap_or(0)],
            feature: &[0],
            value_hash: &host_hash,
            kv_hash: &host_hash,
            left: None,
            right: None,
            hosted: Hosted::Set(&host_hosts),
            value: ValuePut::Value(&host_value),
            stale: Stale::NONE,
            at: (moving.and_then(|(.., at_host)| at_host)).map(Handle::carried),
        }];
        let above_hosts = [subtree(above.map_or(H, |(_, p, _)| p))];
        let above_bytes = [above_value.unwrap_or_default()];
        let above_hash = [above_bytes[0]; 32];
        let above_nodes = [NodePut {
            key: &node_0,
            feature: &[0],
            value_hash: &above_hash,
            kv_hash: &above_hash,
            left: None,
            right: None,
            hosted: Hosted::Set(&above_hosts),
            value: ValuePut::Value(&above_bytes),
            stale: Stale::NONE,
            at: (above.and_then(|(.., at_above)| at_above)).map(Handle::carried),
        }];
        let mut merks = Vec::new();
        if let Some((a, ..)) = above {
            merks.push(MerkWrite {
                subtree: subtree(a),
                nodes: &above_nodes,
                removed: &[],
                root: RootPut::Set(Some(&node_0)),
                anchored: false,
                whole: false,
            });
        }
        if moving.is_some() {
            merks.push(MerkWrite {
                subtree: subtree(H),
                nodes: &host_nodes,
                removed: &[],
                root: RootPut::Keep,
                anchored: false,
                whole: false,
            });
        }
        merks.push(MerkWrite {
            subtree: subtree(w),
            nodes: &nodes,
            removed: &[],
            root: match w == H {
                true => RootPut::Keep,
                false => RootPut::Set(Some(&key_bytes)),
            },
            anchored: false,
            whole: false,
        });
        let batch = Batch {
            merks: &merks,
            subtrees: &writes,
            ..Batch::default()
        };
        // What each handle of the batch read: no node under its key, or
        // the value that the put keeps.
        let at_host = moving.and_then(|(.., at_host)| at_host);
        let made = |of: Subtree, _: &[u8]| match (above, of == subtree(H) && w != H) {
            (Some((a, _, at_above)), _) if of == subtree(a) => at_above.is_none(),
            (_, true) => at_host.is_none(),
            (_, false) => at.is_none(),
        };
        let kept = |of: Subtree, _: &[u8]| {
            (keeps && of == subtree(w)).then_some(Kept {
                bytes: &held_bytes,
                read: None,
                stamp: None,
            })
        };
        let staged = Staged {
            stamp: Some(self.txns[t].stamp()),
            oldest: None,
            kept: &kept,
            made: &made,
            tight: true,
        };
        let ended = self.txns[t].apply(&batch, &staged, self.under);
        let refused = |refused: BatchError| Err(WriterError::Batch(refused));
        let subtree_of = subtree(w);
        let owed_of = match owed {
            Took::Applied => Ok(()),
            Took::Moved => refused(BatchError::Moved {
                subtree: subtree_of,
            }),
            Took::NotEntered => refused(BatchError::NotEntered {
                subtree: subtree_of,
            }),
            Took::NoValue => refused(BatchError::NoValue {
                subtree: subtree_of,
            }),
        };
        let ended = ended.map(|_| ());
        if ended != owed_of {
            return Err(format!(
                "{taking:?} with a put of {w}/{key} (keeps: {keeps}) by {t}: {ended:?}, owed \
                 {owed_of:?}"
            ));
        }
        if owed != Took::Applied {
            return Ok((owed, another));
        }
        let version = self.version;
        let entries = &mut self.entries[t];
        for did in &did {
            if let Did::Drop(p) | Did::Clear(p) = did {
                entries.taken.push((*p, version));
            }
        }
        if let Some((p, q, ..)) = moving {
            entries.keys.entry((H, host_key(q))).or_insert(version);
            entries.taken.extend([(p, version), (q, version)]);
            entries.moved.extend([p, q]);
        }
        entries.keys.entry((w, key)).or_insert(version);
        self.did[t].extend_from_slice(&did);
        if let (Some((a, ..)), Some(above_value)) = (above, above_value) {
            self.entries[t].keys.entry((a, 0)).or_insert(version);
            self.did[t].push(Did::Put(a, 0, above_value));
        }
        self.did[t].push(Did::Put(w, key, value));
        // The node that the put is of.
        let (got, now) = self
            .read(&self.txns[t], w, key)
            .map_err(|error| format!("a read of {w}/{key} after the batch: {error}"))?;
        if got != Some(value) {
            return Err(format!(
                "{taking:?} with a put of {w}/{key} by {t}: the key reads {got:?}, owed {value}"
            ));
        }
        let of_its_node = match stands {
            Some(stands) => now == Some(stands),
            None => now.is_some() && now != at,
        };
        if !of_its_node {
            return Err(format!(
                "{taking:?} with a put of {w}/{key} by {t}: the put is of the node {now:?}, where \
                 {stands:?} stood under the key and its handle had read {at:?}"
            ));
        }
        Ok((owed, another))
    }

    /// What the transaction `t` has done to the committed state once
    /// its commit is published.
    fn published(&mut self, t: usize) {
        self.version += 1;
        let entries = std::mem::take(&mut self.entries[t]);
        let keys = entries.keys.into_keys().collect();
        let taken = entries.taken.into_iter().map(|(p, _)| p).collect();
        self.commits.push((self.version, keys, taken));
        for did in std::mem::take(&mut self.did[t]) {
            self.committed.take(did);
        }
    }

    /// The transaction `t` has ended with nothing published.
    fn ended(&mut self, t: usize) {
        self.did[t].clear();
        self.entries[t] = Entries::default();
    }

    fn step(&mut self, step: Step) {
        let enter = |p: usize, host: Option<usize>| SubtreeWrite::EnterIfAbsent {
            subtree: subtree(p),
            tree_type: &[0],
            host: host.map(|host| HostPut {
                subtree: subtree(host),
                key: &[0],
                position: 0,
            }),
        };
        let make = |p: usize| SubtreeWrite::Enter {
            subtree: subtree(p),
            tree_type: &[0],
            host: None,
        };
        let drop = |p: usize| SubtreeWrite::Drop {
            subtree: subtree(p),
        };
        match step {
            Step::Put(t, p, key) => {
                let stamp = self.txns[t].stamp();
                let (_, at) = self.read(&self.txns[t], p, key).expect("a read");
                let value = self.next(t);
                (self.put(t, stamp, p, key, value, at)).expect("the put is applied");
            }
            Step::Stage(p, key) => {
                let stamp = self.txns[0].stamp();
                let (_, at) = self.read(&self.txns[0], p, key).expect("a read");
                let value = self.next(0);
                self.waiting = Some((stamp, p, key, value, at));
            }
            Step::Apply => {
                let (stamp, p, key, value, at) = self.waiting.take().expect("a put waits");
                (self.put(0, stamp, p, key, value, at)).expect("the put is applied");
            }
            Step::ApplyRefused => {
                let (stamp, p, key, value, at) = self.waiting.take().expect("a put waits");
                let refused = self.put(0, stamp, p, key, value, at);
                let subtree = subtree(p);
                // A commit outside that took the subtree is told as a
                // conflict, and a subtree that the transaction has not
                // as one that is not entered.
                let owed = [
                    WriterError::Batch(BatchError::NotEntered { subtree }),
                    WriterError::Batch(BatchError::ValueTaken { subtree }),
                ];
                let refused = refused.expect_err("nothing is entered under the prefix");
                assert!(owed.contains(&refused), "{refused:?}");
            }
            Step::Enter(t, p) => {
                let did = [self.entering(t, p, None)];
                (self.subtrees(t, &[enter(p, None)], &did)).expect("the enter is applied");
            }
            Step::EnterUnder(t, p, host) => {
                let did = [self.entering(t, p, Some(host))];
                (self.subtrees(t, &[enter(p, Some(host))], &did)).expect("the enter is applied");
            }
            Step::Make(t, p) => {
                (self.subtrees(t, &[make(p)], &[Did::Make(p, None)])).expect("the subtree is made");
            }
            Step::Drop(t, p) => {
                (self.subtrees(t, &[drop(p)], &[Did::Drop(p)])).expect("the drop is applied");
            }
            Step::Remake(t, p) => {
                let did = [Did::Drop(p), Did::Make(p, None)];
                (self.subtrees(t, &[drop(p), make(p)], &did)).expect("the subtree is made again");
            }
            Step::Clear(t, p) => {
                let clear = SubtreeWrite::Clear {
                    subtree: subtree(p),
                };
                (self.subtrees(t, &[clear], &[Did::Clear(p)])).expect("the Merk is cleared");
            }
            Step::Move(t, p, q) => self.moved(t, p, q).expect("the subtree is moved"),
            Step::Commit(t) => {
                let before = self.session.view();
                let ended = self.txns[t].commit();
                match self.nothing(t) {
                    false => {
                        assert_eq!(ended, Ok(Committed::Published(self.version + 1)));
                        self.group_held(&before).expect("the group of the commit");
                        self.published(t);
                    }
                    true => {
                        assert_eq!(ended, Ok(Committed::Empty));
                        self.ended(t);
                    }
                }
            }
            Step::Conflict(t) => {
                assert_eq!(self.txns[t].commit(), Err(WriterError::Conflict));
                self.ended(t);
            }
            Step::Rollback(t) => {
                self.txns[t].rollback().expect("no scope is open");
                self.ended(t);
            }
            Step::SpSet => {
                self.txns[0].set_savepoint().expect("a savepoint");
                self.saved = Some(self.did[0].len());
            }
            Step::SpBack => {
                (self.txns[0].rollback_to_savepoint()).expect("a rollback to the savepoint");
                let saved = self.saved.take().expect("a savepoint was set");
                self.did[0].truncate(saved);
            }
            Step::TakeAndPut(t, taking, w, key, keeps, owed) => {
                let ended = self.take_and_put(t, taking, (w, key, keeps));
                let (ended, _) = ended.expect("the batch ends as the map has it");
                assert_eq!(ended, owed, "{step:?}");
            }
        }
    }

    /// The subtrees and the records as the transaction `t` has them:
    /// what it did, in its order, over what is committed now. With no
    /// transaction, what is committed.
    fn view(&self, t: Option<usize>) -> Map {
        let mut map = self.committed.clone();
        for did in t.map_or(&[][..], |t| &self.did[t]) {
            map.take(*did);
        }
        map
    }

    /// What an enter if absent of the prefix by the transaction `t` is
    /// among what it did: what it found, where a subtree is entered
    /// there that is none of its own, and an enter otherwise.
    fn entering(&self, t: usize, p: usize, host: Option<usize>) -> Did {
        let view = self.view(Some(t));
        match view.entered[p] && !self.stated(t, p) {
            true => Did::Found(p, view.host[p]),
            false => Did::Enter(p, host),
        }
    }

    /// Whether the transaction `t` stated something itself of the
    /// subtree under the prefix as a whole: what stands there for it is
    /// what it made of it, and an enter if absent finds its own.
    fn stated(&self, t: usize, p: usize) -> bool {
        self.did[t].iter().any(|did| did.states(p))
    }

    /// Whether the transaction `t` has nothing to commit: it did
    /// nothing but find subtrees entered that are committed now.
    fn nothing(&self, t: usize) -> bool {
        let found = |did: &Did| matches!(did, Did::Found(p, _) if self.committed.entered[*p]);
        self.did[t].iter().all(found)
    }

    /// What the map has the transaction `t` read under the key of the
    /// prefix.
    fn owed(&self, t: Option<usize>, p: usize, key: u8) -> Option<u8> {
        let map = self.view(t);
        let record = map.records.get(&(p, key));
        record.filter(|_| map.entered[p]).copied()
    }

    /// Whether the first thing the transaction `t` did to the subtree
    /// under the prefix was to make it as new, or to move another
    /// there: its commit is refused while a subtree is committed there,
    /// which a commit beside it entered since.
    fn made_first(&self, t: usize, p: usize) -> bool {
        match self.did[t].iter().find(|did| did.states(p)) {
            Some(Did::Make(..)) => true,
            Some(Did::Move(from, to)) => *to == p && *from != p,
            _ => false,
        }
    }

    /// Whether a commit that was published after the transaction `t`
    /// first wrote something wrote the same: a key of both, a prefix
    /// that the commit took with a key of the transaction under it, or
    /// a prefix that the transaction took and the commit wrote under or
    /// took too (CF2, CF5, CF10).
    fn conflicts(&self, t: usize) -> bool {
        let mine = &self.entries[t];
        self.commits.iter().any(|(version, keys, taken)| {
            let key = |((p, key), first): (&(usize, u8), &u64)| {
                version > first && (keys.contains(&(*p, *key)) || taken.contains(p))
            };
            let took = |(p, first): &(usize, u64)| {
                let under = || keys.iter().any(|(of, _)| of == p);
                version > first && (taken.contains(p) || under())
            };
            mine.keys.iter().any(key) || mine.taken.iter().any(took)
        })
    }

    /// Whether a commit has met the transaction `t` and a move of it
    /// names the prefix: it answers for nothing under the prefix then
    /// (`transactions.md` MV7).
    fn decided(&self, t: usize, p: usize) -> bool {
        self.entries[t].moved.contains(&p) && self.conflicts(t)
    }

    /// Holds every read of every transaction, and of one that begins
    /// now, against the map.
    fn check(&self, after: &str) {
        let present = self.session.begin();
        let readers = (0..TXNS).map(|t| (Some(t), &self.txns[t]));
        for (t, txn) in readers.chain([(None, &present)]) {
            // A cursor that is opened now over the nodes under each
            // prefix comes to the keys that have a node there, both
            // ways: whatever was dropped, cleared, moved or entered.
            let at = txn.pin();
            for p in 0..3 {
                for key in KEYS {
                    let (got, _) = self.read(txn, p, key).expect("a read");
                    let owed = self.owed(t, p, key);
                    assert_eq!(got, owed, "{after}: {t:?} reads {p}/{key}");
                }
                for back in [false, true] {
                    let mut came = Vec::new();
                    let mut from: Bound<Vec<u8>> = Bound::Unbounded;
                    loop {
                        let bound = match &from {
                            Bound::Included(key) => Bound::Included(key.as_slice()),
                            Bound::Excluded(key) => Bound::Excluded(key.as_slice()),
                            Bound::Unbounded => Bound::Unbounded,
                        };
                        let next = txn.step(self.under, &at, subtree(p), bound, back);
                        let Some(next) = next.expect("a step") else {
                            break;
                        };
                        came.push(next[0]);
                        from = Bound::Excluded(next);
                    }
                    let has = |key: &u8| self.owed(t, p, *key).is_some();
                    let mut owed: Vec<u8> = KEYS.into_iter().filter(has).collect();
                    if back {
                        owed.reverse();
                    }
                    assert_eq!(
                        came, owed,
                        "{after}: a cursor of {t:?} over {p} (back: {back})"
                    );
                }
            }
        }
    }
}

/// The sequences, by the model's numbers and titles.
fn sequences() -> Vec<(&'static str, Vec<Step>)> {
    use Step::{
        Apply, ApplyRefused, Clear, Commit, Conflict, Drop, Enter, EnterUnder, Make, Move, Put,
        Remake, Rollback, SpBack, SpSet, Stage,
    };
    vec![
        (
            "1 to 3: two first writers of one Merk of the base; the first commits, the second \
             reads and commits",
            vec![Put(0, 0, 0), Put(1, 0, 1), Commit(0), Commit(1)],
        ),
        (
            "4: one transaction writes into two Merks of the base",
            vec![Put(0, 0, 0), Put(0, 1, 1), Commit(0)],
        ),
        (
            "5: a Merk written and committed, then dropped and made again",
            vec![Put(0, 0, 0), Commit(0), Remake(1, 0), Commit(1)],
        ),
        (
            "6: a transaction writes into a Merk, then drops it and makes it again",
            vec![Put(0, 0, 0), Remake(0, 0), Commit(0)],
        ),
        (
            "7: a Merk made again and committed; a later transaction writes into it",
            vec![
                Put(0, 0, 1),
                Commit(0),
                Remake(1, 0),
                Commit(1),
                Put(2, 0, 0),
                Commit(2),
            ],
        ),
        (
            "8: a transaction wrote into a Merk that a foreign commit makes again: it reads \
             its own record under the prefix, and its commit is refused",
            vec![Put(0, 0, 0), Remake(1, 0), Commit(1), Conflict(0)],
        ),
        (
            "9: a transaction wrote into a Merk that a foreign commit moves: the new prefix \
             shows the committed records alone",
            vec![Put(0, 0, 0), Move(1, 0, 2), Commit(1), Conflict(0)],
        ),
        (
            "10: a transaction wrote into a Merk that a foreign commit drops: it reads \
             nothing under the prefix",
            vec![Put(0, 0, 0), Drop(1, 0), Commit(1), Conflict(0)],
        ),
        (
            "11: a Merk written and committed, then moved: its records go with it",
            vec![Put(0, 0, 0), Commit(0), Move(1, 0, 2), Commit(1)],
        ),
        (
            "12: a Merk of the base moved before anything was written into it; a later \
             transaction writes into it under its new prefix",
            vec![Move(0, 0, 2), Commit(0), Put(1, 2, 0), Commit(1)],
        ),
        (
            "13: a write waits and is applied with its stamp unchanged",
            vec![Stage(0, 0), Apply, Commit(0)],
        ),
        (
            "14: a write waits; another batch of the transaction drops the Merk; the \
             application is refused",
            vec![Stage(0, 0), Drop(0, 0), ApplyRefused, Commit(0)],
        ),
        (
            "15: a write waits; a foreign commit drops the Merk; the application is refused",
            vec![Stage(0, 0), Drop(1, 0), Commit(1), ApplyRefused],
        ),
        (
            "16: a write waits; another batch of the transaction drops the Merk and makes it \
             again; the application goes into the new one",
            vec![Stage(0, 0), Remake(0, 0), Apply, Commit(0)],
        ),
        (
            "17: a write waits; a foreign commit drops the Merk and makes it again; the \
             application goes into the new one",
            vec![Stage(0, 0), Remake(1, 0), Commit(1), Apply, Commit(0)],
        ),
        (
            "18: a write waits; another batch of the transaction moves the Merk away; the \
             application is refused",
            vec![Stage(0, 0), Move(0, 0, 2), ApplyRefused, Commit(0)],
        ),
        (
            "19: a write waits; a foreign commit moves the Merk away; the application is \
             refused",
            vec![Stage(0, 0), Move(1, 0, 2), Commit(1), ApplyRefused],
        ),
        (
            "20: a write waits; the Merk is moved away and another is moved under its \
             prefix; the application goes into that one",
            vec![Stage(0, 0), Move(0, 0, 2), Move(0, 1, 0), Apply, Commit(0)],
        ),
        (
            "21 and 22: a write waits for a Merk that the transaction made; a rollback takes \
             the making back; the application is refused",
            vec![SpSet, Make(0, 2), Stage(2, 0), SpBack, ApplyRefused],
        ),
        (
            "23: a write waits for a prefix with no subtree; another batch of the \
             transaction makes one; the application goes into it",
            vec![Stage(2, 0), Make(0, 2), Apply, Commit(0)],
        ),
        (
            "24: a write waits for a prefix with no subtree; a foreign commit enters one; \
             the application goes into it",
            vec![Stage(2, 0), Enter(1, 2), Commit(1), Apply, Commit(0)],
        ),
        (
            "25: a write waits for a prefix with no subtree, and none is entered when it is \
             applied: refused",
            vec![Stage(2, 0), ApplyRefused, Put(0, 0, 0), Commit(0)],
        ),
        (
            "26 and 27: two transactions enter one prefix that the base does not have; the \
             first reads the other's committed record and its own",
            vec![
                Enter(0, 2),
                Put(0, 2, 0),
                Enter(1, 2),
                Put(1, 2, 1),
                Commit(1),
                Commit(0),
            ],
        ),
        (
            "28 and 29: not entered at the first write, entered by a commit beside, taken by \
             a later one with a subtree above; the commit after the take writes both \
             records under its own Merk",
            vec![
                Enter(0, 2),
                Put(0, 2, 0),
                EnterUnder(1, 2, 1),
                Commit(1),
                Put(0, 2, 1),
                Drop(2, 1),
                Commit(2),
                Commit(0),
            ],
        ),
        // Not of the model: a move of a prefix to itself is a move, and
        // two subtrees change places in two moves.
        (
            "a Merk moved to its own prefix keeps what it holds",
            vec![Put(0, 0, 0), Move(0, 0, 0), Put(0, 0, 1), Commit(0)],
        ),
        (
            "a Merk moved away and back by one transaction",
            vec![Move(0, 0, 2), Put(0, 2, 0), Move(0, 2, 0), Commit(0)],
        ),
        // Not of the model: a clear, which keeps the subtree entered.
        (
            "a Merk written and committed, then cleared and written again",
            vec![
                Put(0, 0, 0),
                Commit(0),
                Clear(1, 0),
                Put(1, 0, 1),
                Commit(1),
            ],
        ),
        (
            "a transaction writes into a Merk, then clears it: it reads nothing of it",
            vec![Put(0, 0, 0), Clear(0, 0), Commit(0)],
        ),
        (
            "a transaction wrote into a Merk that a foreign commit clears: it reads its own \
             record, and its commit is refused",
            vec![Put(0, 0, 0), Clear(1, 0), Commit(1), Conflict(0)],
        ),
        (
            "a transaction cleared a Merk that a foreign commit writes into: its commit is \
             refused",
            vec![Clear(0, 0), Put(1, 0, 1), Commit(1), Conflict(0)],
        ),
        (
            "a clear of a Merk that a subtree hangs under takes that subtree",
            vec![
                EnterUnder(0, 2, 1),
                Put(0, 2, 0),
                Commit(0),
                Clear(1, 1),
                Commit(1),
            ],
        ),
        // Not of the model: what a commit beside enters below a prefix
        // that the transaction dropped, under the subtree that the
        // commit made there again, is taken by the transaction's drop.
        (
            "a transaction dropped a subtree that a commit beside makes again with a \
             subtree below it: it reads nothing under either prefix, and its commit is \
             refused",
            vec![
                Drop(0, 1),
                Remake(1, 1),
                Put(1, 1, 0),
                EnterUnder(1, 2, 1),
                Put(1, 2, 0),
                Commit(1),
                Conflict(0),
            ],
        ),
        (
            "the same where a subtree was committed below the dropped one before, and the \
             commit beside enters one there again",
            vec![
                EnterUnder(2, 2, 1),
                Put(2, 2, 0),
                Commit(2),
                Drop(0, 1),
                Remake(1, 1),
                Put(1, 1, 0),
                EnterUnder(1, 2, 1),
                Put(1, 2, 1),
                Commit(1),
                Conflict(0),
            ],
        ),
        (
            "30: the transaction that asked first rolls back while another holds what it was \
             given",
            vec![
                Put(0, 0, 0),
                Put(1, 0, 1),
                Rollback(0),
                Put(2, 0, 0),
                Commit(1),
                Commit(2),
            ],
        ),
    ]
}

#[test]
fn the_sequences_of_generations_read_as_the_map_by_prefix_and_key_does() {
    for (title, steps) in sequences() {
        let under = Under::new();
        // A put under a prefix leaves the node of H that hosts it.
        let session = Session::over(2).unwrap();
        let mut case = Case::new(&under, &session);
        case.check(title);
        for (at, step) in steps.iter().enumerate() {
            case.step(*step);
            case.check(&format!(
                "{title}: after step {} of {}, {step:?}",
                at + 1,
                steps.len()
            ));
        }
    }
}

/// Runs `steps` with `fault` planted, every read held to the map after
/// each step. `hosted` says that every subtree hangs under its node of
/// H, as a move needs it.
fn taking_runs(hosted: bool, steps: &[Step], fault: Option<Fault>) -> Result<(), String> {
    plant(fault);
    let ran = catch_unwind(AssertUnwindSafe(|| {
        let under = Under::new();
        let session = Session::over(2).unwrap();
        let mut case = Case::new(&under, &session);
        case.hosted = hosted;
        for step in steps {
            case.step(*step);
            case.check(&format!("after {step:?}"));
        }
    }));
    plant(None);
    ran.map_err(|panic| {
        let told = panic.downcast_ref::<String>().cloned();
        told.or_else(|| panic.downcast_ref::<&str>().map(|told| (*told).to_owned()))
            .unwrap_or_else(|| "a panic".to_owned())
    })
}

/// The cases of a batch that takes a subtree out and writes a change
/// set beside it: whether every subtree hangs under H, the steps, and
/// the planted faults that each has to fail with.
fn taking_cases() -> Vec<(&'static str, bool, Vec<Step>, Vec<Fault>)> {
    use Step::{Commit, Enter, EnterUnder, Put, SpBack, SpSet, TakeAndPut};
    use Taking::{Clear, Drop, MoveOnto, Remake, RemakeAbove};
    let as_read = Fault::AsReadWhateverWasTaken;
    vec![
        (
            "a Merk that a move of the batch brings keeps its generation and has another \
             prefix: the batch carries no change set under a prefix that its move names, and \
             is refused whole; a Merk beside the move is written through its handle",
            true,
            vec![
                Enter(0, 2),
                Put(0, 2, 0),
                TakeAndPut(0, MoveOnto(0, 1), 1, 0, false, Took::Moved),
                TakeAndPut(0, MoveOnto(0, 1), 1, 1, true, Took::Moved),
                TakeAndPut(0, MoveOnto(0, 1), 0, 0, false, Took::Moved),
                TakeAndPut(0, MoveOnto(0, 1), 2, 0, true, Took::Applied),
                Commit(0),
            ],
            vec![],
        ),
        (
            "a prefix that is dropped and made again in one batch has a Merk with no node: a \
             put through the handle that read the Merk before is of a new node",
            false,
            vec![
                TakeAndPut(0, Remake(0), 0, 0, false, Took::Applied),
                Commit(0),
            ],
            vec![as_read],
        ),
        (
            "the same, with a put that keeps a value: no node is under its key, and the batch \
             is refused and leaves nothing",
            false,
            vec![
                TakeAndPut(0, Remake(0), 0, 1, true, Took::NoValue),
                Put(0, 0, 1),
                Commit(0),
            ],
            vec![as_read],
        ),
        (
            "a Merk that the batch clears has no node either",
            false,
            vec![
                TakeAndPut(0, Clear(1), 1, 0, true, Took::NoValue),
                TakeAndPut(0, Clear(1), 1, 0, false, Took::Applied),
                Commit(0),
            ],
            vec![as_read],
        ),
        (
            "a Merk that is hosted below one that the batch takes out goes with it: a change \
             set under its prefix finds nothing entered there",
            false,
            vec![
                EnterUnder(0, 2, 0),
                Put(0, 2, 0),
                Commit(0),
                TakeAndPut(1, Drop(0), 2, 0, false, Took::NotEntered),
                TakeAndPut(1, Drop(0), 2, 0, true, Took::NotEntered),
                Commit(1),
            ],
            vec![],
        ),
        (
            "and where the batch enters one there again, under the Merk that it made again, \
             that Merk has no node: a put through the handle that read the Merk before is of \
             a new node, and one that keeps a value is refused",
            false,
            vec![
                EnterUnder(0, 2, 0),
                Put(0, 2, 0),
                Commit(0),
                TakeAndPut(1, RemakeAbove(0, 2), 2, 0, true, Took::NoValue),
                TakeAndPut(1, RemakeAbove(0, 2), 2, 0, false, Took::Applied),
                Commit(1),
            ],
            vec![as_read],
        ),
        (
            "the record of a host that is written in the batch which drops its Merk is \
             written through its handle, and so is a Merk beside it",
            false,
            vec![
                TakeAndPut(0, Drop(1), H, host_key(1), false, Took::Applied),
                TakeAndPut(0, Drop(0), H, host_key(0), true, Took::Applied),
                Commit(0),
            ],
            vec![],
        ),
        (
            "a rewind over such batches leaves each Merk as it was: the same batches are \
             applied again afterwards, each put of the node it was of before",
            false,
            vec![
                Put(0, 0, 0),
                SpSet,
                TakeAndPut(0, Drop(1), 0, 0, false, Took::Applied),
                TakeAndPut(0, Remake(0), 0, 1, false, Took::Applied),
                TakeAndPut(0, Drop(0), H, host_key(0), false, Took::Applied),
                SpBack,
                TakeAndPut(0, Drop(1), 0, 0, true, Took::Applied),
                TakeAndPut(0, Remake(0), 0, 1, false, Took::Applied),
                Commit(0),
            ],
            vec![Fault::RewindKeepsNodes],
        ),
    ]
}

#[test]
fn a_batch_that_takes_a_subtree_out_is_applied_by_handle_into_the_merks_that_stand() {
    for (title, hosted, steps, faults) in taking_cases() {
        if let Err(error) = taking_runs(hosted, &steps, None) {
            panic!("{title}: {error}");
        }
        for fault in faults {
            let ran = taking_runs(hosted, &steps, Some(fault));
            assert!(ran.is_err(), "{title}: it holds with {fault:?} planted");
        }
    }
}

/// What the session counted over one batch that drops a subtree and
/// writes a host's record through its handle, and over a put of a node
/// that its handle made in the same Merk afterwards: the applications by
/// key of the first, and the reads of the pages at the write of the
/// second.
fn counted_beside_a_drop(fault: Option<Fault>) -> (u64, u64) {
    plant(fault);
    let under = Under::new();
    let session = Session::over(2).unwrap();
    let mut case = Case::new(&under, &session);
    let counts = session.counts();
    let by_key = counts.by_key_applications.load(Relaxed);
    let ended = case.take_and_put(0, Taking::Drop(1), (H, host_key(1), false));
    let by_key = counts.by_key_applications.load(Relaxed) - by_key;
    let reads = counts.base_reads_at_writes.load(Relaxed);
    // A key of H that no node is under.
    let stamp = case.txns[0].stamp();
    let made = case.put(0, stamp, H, 50, 9, None);
    let reads = counts.base_reads_at_writes.load(Relaxed) - reads;
    plant(None);
    assert_eq!(ended, Ok((Took::Applied, false)));
    assert_eq!(made, Ok(()));
    (by_key, reads)
}

#[test]
fn a_merk_that_is_written_by_handle_beside_a_drop_keeps_its_tight_state() {
    // No change set of the batch goes by key, and a node that a handle
    // makes in the Merk afterwards takes its identity with nothing
    // looked up: the Merk holds no record that its tree does not reach.
    assert_eq!(counted_beside_a_drop(None), (0, 0));
    // With the whole batch applied by key, the Merk may hold one from
    // then on, and the key of the made node is looked up.
    let (by_key, reads) = counted_beside_a_drop(Some(Fault::ByKeyBesideWhatWasTaken));
    assert_eq!(by_key, 1);
    assert!(reads > 0, "{reads} reads of the pages at the write");
}

/// A generator of numbers from a seed.
struct Rng(u64);

impl Rng {
    fn below(&mut self, count: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (mixed ^ (mixed >> 31)) % count
    }
}

/// How the steps of the random histories ended, counted.
#[derive(Debug, Default)]
struct Tally {
    published: usize,
    conflicts: usize,
    /// Commits that were refused because a commit outside entered the
    /// subtree that the transaction had entered as new.
    entered_since: usize,
    /// Writes into a prefix with nothing entered, drops of nothing,
    /// enters of what is entered and moves that cannot be made, each
    /// refused.
    refused: usize,
    drops: usize,
    remakes: usize,
    clears: usize,
    moves: usize,
    /// Reads and writes that a transaction which a commit had met was
    /// refused under a prefix that a move of it names.
    by_key: usize,
    /// Reads of a transaction's own record by one that a commit had met.
    own_once_met: usize,
    /// Commits whose group was held in everything it states, to the
    /// view before the commit and to the published one.
    groups_whole: usize,
    /// Commits with a move or a clear, whose group leaves the rows of
    /// it out and was held in its nodes and its flat records.
    groups_in_part: usize,
    /// Batches that took a subtree out and put a key into the Merk
    /// which their handle had read, applied.
    put_beside_what_was_taken: usize,
    /// Batches that took a subtree out and put a key under a prefix
    /// whose Merk they took out, made again, cleared or brought,
    /// applied.
    put_into_what_was_taken: usize,
    /// Of those of both kinds, the batches whose put kept a value.
    kept_with_a_taking: usize,
    /// Such batches that were refused: nothing was entered under the
    /// prefix of the put, or it kept a value and no node was under its
    /// key.
    taking_refused: usize,
}

impl Case<'_> {
    /// With one chance in two, and for a transaction that no commit has
    /// met, makes a step that takes a subtree out one batch with a put
    /// of a key through its handle ([`Self::take_and_put`]). Says
    /// whether it did.
    fn random_with_a_put(
        &mut self,
        rng: &mut Rng,
        t: usize,
        taking: Taking,
        tally: &mut Tally,
    ) -> Result<bool, String> {
        if self.conflicts(t) || rng.below(2) == 0 {
            return Ok(false);
        }
        let w = rng.below(3) as usize;
        let key = rng.below(2) as u8;
        let keeps = rng.below(2) == 0;
        self.trace
            .push(format!("{taking:?} with a put {w}/{key} (keeps: {keeps})"));
        let (ended, another) = self.take_and_put(t, taking, (w, key, keeps))?;
        match (ended, another) {
            (Took::Applied, false) => tally.put_beside_what_was_taken += 1,
            (Took::Applied, true) => tally.put_into_what_was_taken += 1,
            (Took::Moved | Took::NotEntered | Took::NoValue, _) => tally.taking_refused += 1,
        }
        tally.kept_with_a_taking += usize::from(keeps && ended == Took::Applied);
        Ok(true)
    }

    /// One step of a random history: what the map and the conflict rule
    /// owe is worked out first, and the writer is held to it.
    fn random(&mut self, rng: &mut Rng, tally: &mut Tally) -> Result<(), String> {
        let t = rng.below(TXNS as u64) as usize;
        let drawn = rng.below(100);
        let mut p = rng.below(3) as usize;
        let key = rng.below(2) as u8;
        let q = rng.below(3) as usize;
        let view = self.view(Some(t));
        // Three writes of four go under a prefix where the transaction
        // has a subtree, where it has one.
        let with_a_subtree: Vec<usize> = (0..3).filter(|p| view.entered[*p]).collect();
        if drawn >= 62 && !with_a_subtree.is_empty() && rng.below(4) != 0 {
            p = with_a_subtree[rng.below(with_a_subtree.len() as u64) as usize];
        }
        let entered = view.entered[p];
        let subtree_of = subtree(p);
        let refusal = |refused: BatchError| Err(WriterError::Batch(refused));
        let not_entered = || {
            refusal(BatchError::NotEntered {
                subtree: subtree_of,
            })
        };
        let by_key = || {
            refusal(BatchError::MovedByKey {
                subtree: subtree_of,
            })
        };
        // A transaction that a commit has met takes no move, no drop
        // and no clear beside a move, and nothing under a prefix that a
        // move of it names.
        let met = self.conflicts(t);
        let decided = self.decided(t, p);
        let holds_a_move = !self.entries[t].moved.is_empty();
        let held =
            |what: &str, got: Result<(), WriterError>, owed: Result<(), WriterError>| match got
                == owed
            {
                true => Ok(()),
                false => Err(format!("{what} of {t} at {p}: {got:?}, owed {owed:?}")),
            };
        // In a history whose subtrees hang under H, every enter states
        // the node of H that hosts its prefix, so that a subtree has one
        // host whoever entered it. In the others an enter if absent
        // states the host that the subtree has where it is entered, and
        // none where it is not, and an enter as new states none.
        let host_of = [host_key(p)];
        let under = |host: usize| HostPut {
            subtree: subtree(host),
            key: &host_of,
            position: 0,
        };
        let hosted = self.hosted;
        let new_host = hosted.then_some(H);
        let enter = SubtreeWrite::EnterIfAbsent {
            subtree: subtree_of,
            tree_type: &[0],
            host: match hosted {
                true => Some(under(H)),
                false => view.host[p].filter(|_| entered).map(under),
            },
        };
        let make = SubtreeWrite::Enter {
            subtree: subtree_of,
            tree_type: &[0],
            host: new_host.map(under),
        };
        let drop = SubtreeWrite::Drop {
            subtree: subtree_of,
        };
        let clear = SubtreeWrite::Clear {
            subtree: subtree_of,
        };
        let step = match drawn {
            0..=13 => "commit",
            14..=16 => "rollback",
            17..=23 => "enter",
            24..=30 => "make",
            31..=36 if entered => "drop",
            37..=45 if entered => "remake",
            46..=49 if entered => "clear",
            50..=52 if !entered => "drop of nothing",
            53..=61 if hosted => "move",
            62..=69 => "removal",
            _ => "put",
        };
        self.trace.push(format!("{t} {step} {p}/{key} (to {q})"));
        let leaves = met && holds_a_move;
        match drawn {
            0..=13 => return self.random_commit(t, tally),
            14..=16 => {
                self.txns[t].rollback().expect("no scope is open");
                self.ended(t);
            }
            17..=23 => {
                // Entered where it is absent, and left as it is where it
                // is entered. It is one of what the transaction did
                // either way: where a commit beside it takes the
                // subtree it found, the enter is laid out again and
                // enters it.
                let entering = [match entered {
                    true => Did::Found(p, view.host[p]),
                    false => Did::Enter(p, new_host),
                }];
                // What it finds of its own is nothing.
                let did: &[Did] = match decided || (entered && self.stated(t, p)) {
                    true => &[],
                    false => &entering,
                };
                let owed = match decided {
                    true => by_key(),
                    false => Ok(()),
                };
                tally.by_key += usize::from(decided);
                held("an enter", self.subtrees(t, &[enter], did), owed)?;
            }
            24..=30 => {
                let owed = match (decided, entered) {
                    (true, _) => by_key(),
                    (false, true) => refusal(BatchError::Entered {
                        subtree: subtree_of,
                    }),
                    (false, false) => Ok(()),
                };
                tally.refused += usize::from(owed.is_err());
                let did = [Did::Make(p, new_host)];
                held("a make", self.subtrees(t, &[make], &did), owed)?;
            }
            31..=36 if entered => {
                if !leaves && self.random_with_a_put(rng, t, Taking::Drop(p), tally)? {
                    tally.drops += 1;
                    return Ok(());
                }
                tally.drops += usize::from(!leaves);
                let owed = if leaves { by_key() } else { Ok(()) };
                held("a drop", self.subtrees(t, &[drop], &[Did::Drop(p)]), owed)?;
            }
            37..=45 if entered => {
                if !leaves && self.random_with_a_put(rng, t, Taking::Remake(p), tally)? {
                    tally.remakes += 1;
                    return Ok(());
                }
                tally.remakes += usize::from(!leaves);
                let owed = if leaves { by_key() } else { Ok(()) };
                let did = [Did::Drop(p), Did::Make(p, new_host)];
                held("a remake", self.subtrees(t, &[drop, make], &did), owed)?;
            }
            46..=49 if entered => {
                if !leaves && self.random_with_a_put(rng, t, Taking::Clear(p), tally)? {
                    tally.clears += 1;
                    return Ok(());
                }
                tally.clears += usize::from(!leaves);
                let owed = if leaves { by_key() } else { Ok(()) };
                held(
                    "a clear",
                    self.subtrees(t, &[clear], &[Did::Clear(p)]),
                    owed,
                )?;
            }
            50..=52 if !entered => {
                tally.refused += 1;
                let owed = if leaves { by_key() } else { not_entered() };
                held("a drop of nothing", self.subtrees(t, &[drop], &[]), owed)?;
            }
            53..=61 if hosted => {
                // Onto a prefix that has a subtree, the move is one
                // batch with the drop of that subtree and a put.
                // A subtree that its transaction made as new is not
                // moved where a commit has entered one under its prefix
                // since: the two are not one subtree. What the
                // transaction took out under the prefix itself is not
                // there for it, whatever was committed since.
                let took = |did: &Did| match did {
                    Did::Drop(of) | Did::Clear(of) => *of == p,
                    Did::Move(from, to) => *from == p || *to == p,
                    _ => false,
                };
                let made = |did: &Did| matches!(did, Did::Make(of, _) if *of == p);
                let mine = &self.did[t];
                let entered_since =
                    mine.iter().any(made) && !mine.iter().any(took) && self.committed.entered[p];
                let onto = !met
                    && entered
                    && !entered_since
                    && view.host[p] == Some(H)
                    && q != p
                    && view.entered[q];
                if onto && self.random_with_a_put(rng, t, Taking::MoveOnto(p, q), tally)? {
                    tally.moves += 1;
                    return Ok(());
                }
                // A subtree goes to a prefix with no subtree, under a
                // node of H: one that hangs under a node of H itself.
                let owed = match () {
                    () if met => by_key(),
                    () if !entered => not_entered(),
                    () if view.host[p] != Some(H) => refusal(BatchError::MoveHost {
                        subtree: subtree_of,
                    }),
                    () if entered_since => refusal(BatchError::Entered {
                        subtree: subtree_of,
                    }),
                    () if q != p && view.entered[q] => refusal(BatchError::Entered {
                        subtree: subtree(q),
                    }),
                    () => Ok(()),
                };
                tally.moves += usize::from(owed.is_ok());
                tally.refused += usize::from(owed.is_err());
                held("a move", self.moved(t, p, q), owed)?;
            }
            62..=69 => {
                let owed = match (decided, entered) {
                    (true, _) => by_key(),
                    (false, true) => Ok(()),
                    (false, false) => not_entered(),
                };
                tally.by_key += usize::from(decided);
                tally.refused += usize::from(!decided && !entered);
                held("a removal", self.remove(t, p, key), owed)?;
            }
            _ => {
                let owed = match (decided, entered) {
                    (true, _) => by_key(),
                    (false, true) => Ok(()),
                    (false, false) => not_entered(),
                };
                tally.by_key += usize::from(decided);
                tally.refused += usize::from(!decided && !entered);
                let stamp = self.txns[t].stamp();
                let at = match decided {
                    true => None,
                    false => {
                        let read = self.read(&self.txns[t], p, key);
                        read.map_err(|error| format!("a read: {error}"))?.1
                    }
                };
                let value = self.next(t);
                held("a put", self.put(t, stamp, p, key, value, at), owed)?;
            }
        }
        Ok(())
    }

    /// Holds the group of the commit that was just published to the
    /// view `before` it and to the published one (`super::group`).
    fn group_held(&self, before: &crate::writer::View) -> Result<super::group::Held, String> {
        let after = self.session.view();
        let page = |identity| self.under.page(identity);
        super::group::holds(self.session, before, &after, &page)
            .map_err(|error| format!("the group of the version {}: {error}", after.version()))
    }

    /// A commit of the transaction `t` in a random history.
    fn random_commit(&mut self, t: usize, tally: &mut Tally) -> Result<(), String> {
        let before = self.session.view();
        let ended = self.txns[t].commit();
        // A subtree that the transaction first made as new, where a
        // commit has entered one since.
        let entered_since = (0..3).find(|p| self.made_first(t, *p) && self.committed.entered[*p]);
        let nothing = self.nothing(t);
        let owed = match (self.conflicts(t), entered_since) {
            (true, _) => Err(WriterError::Conflict),
            (false, Some(p)) => Err(WriterError::Batch(BatchError::Entered {
                subtree: subtree(p),
            })),
            (false, None) if nothing => Ok(Committed::Empty),
            (false, None) => Ok(Committed::Published(self.version + 1)),
        };
        if ended != owed {
            return Err(format!("the commit of {t}: {ended:?}, owed {owed:?}"));
        }
        match ended {
            Ok(Committed::Published(_)) => {
                tally.published += 1;
                match self.group_held(&before)? {
                    super::group::Held::Whole => tally.groups_whole += 1,
                    super::group::Held::InPart => tally.groups_in_part += 1,
                }
                self.published(t);
            }
            // What it found is forgotten with it.
            Ok(Committed::Empty) => self.ended(t),
            Err(WriterError::Conflict) => {
                tally.conflicts += 1;
                self.ended(t);
            }
            // The transaction is as it was: it is rolled back.
            Err(_) => {
                tally.entered_since += 1;
                self.txns[t].rollback().expect("no scope is open");
                self.ended(t);
            }
        }
        Ok(())
    }

    /// Holds every read of every transaction, and of one that begins
    /// now, against the map.
    fn held(&self, tally: &mut Tally) -> Result<(), String> {
        let present = self.session.begin();
        let readers = (0..TXNS).map(|t| (Some(t), &self.txns[t]));
        for (t, txn) in readers.chain([(None, &present)]) {
            let met = t.is_some_and(|t| self.conflicts(t));
            for p in 0..3 {
                let decided = t.is_some_and(|t| self.decided(t, p));
                for key in KEYS {
                    let got = match (self.read(txn, p, key), decided) {
                        // A read that a move decides is refused once a
                        // commit has met the transaction.
                        (Err(WriterError::Batch(BatchError::MovedByKey { .. })), true) => {
                            tally.by_key += 1;
                            continue;
                        }
                        (read, _) => read.map_err(|error| format!("a read: {error}"))?.0,
                    };
                    if decided {
                        return Err(format!("{t:?} reads {p}/{key}, which a move decides"));
                    }
                    let owed = self.owed(t, p, key);
                    if got != owed {
                        return Err(format!("{t:?} reads {p}/{key}: {got:?}, owed {owed:?}"));
                    }
                    // Its own record, read by a transaction that a
                    // commit has met.
                    let own = t.is_some_and(|t| {
                        let wrote = |did: &Did| {
                            matches!(did, Did::Put(of, at, _) if (*of, *at) == (p, key))
                        };
                        self.did[t].iter().any(wrote)
                    });
                    tally.own_once_met += usize::from(met && own && got.is_some());
                }
                // A cursor that is opened now over the nodes under the
                // prefix: refused where the read by a key is, and else
                // it comes to the keys that have a node, both ways.
                let at = txn.pin();
                for back in [false, true] {
                    let mut came = Vec::new();
                    let mut from: Bound<Vec<u8>> = Bound::Unbounded;
                    loop {
                        let bound = match &from {
                            Bound::Included(key) => Bound::Included(key.as_slice()),
                            Bound::Excluded(key) => Bound::Excluded(key.as_slice()),
                            Bound::Unbounded => Bound::Unbounded,
                        };
                        let next = match txn.step(self.under, &at, subtree(p), bound, back) {
                            Err(WriterError::Batch(BatchError::MovedByKey { .. })) if decided => {
                                break;
                            }
                            next => next.map_err(|error| format!("a step: {error}"))?,
                        };
                        if decided {
                            return Err(format!(
                                "a cursor of {t:?} steps over {p}, which a move decides"
                            ));
                        }
                        let Some(next) = next else {
                            break;
                        };
                        came.push(next[0]);
                        from = Bound::Excluded(next);
                    }
                    let has = |key: &u8| self.owed(t, p, *key).is_some();
                    let mut owed: Vec<u8> = KEYS.into_iter().filter(has).collect();
                    if back {
                        owed.reverse();
                    }
                    if !decided && came != owed {
                        return Err(format!(
                            "a cursor of {t:?} over {p} (back: {back}) comes to {came:?}, owed \
                             {owed:?}"
                        ));
                    }
                }
                // What the transaction keeps of what stands under the
                // prefix is what it works out afresh.
                if !txn.keeps_what_stands(subtree(p)) {
                    return Err(format!(
                        "{t:?} keeps of what stands under {p} another than it works out afresh"
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Runs the random history of `seed`, with `fault` planted.
fn history(seed: u64, steps: usize, fault: Option<Fault>, tally: &mut Tally) -> Result<(), String> {
    plant(fault);
    let ran = (|| {
        let under = Under::new();
        let session = Session::over(2).map_err(|error| error.to_string())?;
        // Every other history is of a session that was given the
        // namespaces of its pages and is told the nodes of H under
        // which A, B and C hang: what the pages hold under a prefix is
        // then found with no ask of their directory, and is the same.
        let through_hosts = seed % 2 == 1;
        let session = match through_hosts {
            true => session.with_namespaces(Under::namespaces()),
            false => session,
        };
        let mut case = Case::new(&under, &session);
        if through_hosts {
            for p in 0..3 {
                case.txns[0].tell_host(subtree(p), || Some(Under::hosting(p)));
            }
        }
        let mut rng = Rng(seed);
        // One history in eight begins with a subtree that a transaction
        // makes as new, and that a commit beside it enters: its commit
        // is refused for as long as it holds the subtree so. Those two
        // enters state no host, and no subtree is moved in such a
        // history: a move brings a subtree under a node of H, and an
        // enter if absent of a transaction would find the subtree
        // entered otherwise than it stated.
        case.hosted = seed % 8 != 0;
        if seed % 8 == 0 {
            for step in [Step::Make(0, 2), Step::Enter(1, 2)] {
                case.trace.push(format!("{step:?}"));
                case.step(step);
            }
            // The commit is held as every commit of the history is: a
            // planted fault that it finds fails the history.
            case.trace.push(format!("{:?}", Step::Commit(1)));
            case.random_commit(1, tally)
                .and_then(|()| case.held(tally))
                .map_err(|error| format!("in its first steps: {error}: {:?}", case.trace))?;
        }
        for at in 0..steps {
            case.random(&mut rng, tally)
                .and_then(|()| case.held(tally))
                .map_err(|error| format!("after step {}: {error}: {:?}", at + 1, case.trace))?;
        }
        Ok(())
    })();
    plant(None);
    ran
}

/// Commits the enter of a subtree under a prefix of its own, which the
/// pages do not have: from then on the session holds something of the
/// subtrees, so that what stands under a prefix is worked out and the
/// pages are asked. Gives what the session counted up to there: asks of
/// the directory, prefixes found among the namespaces, and through
/// hosts.
fn stirred(session: &Session, under: &Under) -> (u64, u64, u64) {
    let txn = session.begin();
    let enter = [SubtreeWrite::Enter {
        subtree: Subtree::new([0xEE; 32]),
        tree_type: &[0],
        host: None,
    }];
    let batch = Batch {
        subtrees: &enter,
        ..Batch::default()
    };
    (txn.apply(&batch, &Staged::at(txn.stamp()), under)).expect("the enter");
    txn.commit().expect("the commit of the enter");
    asks(session)
}

/// What `session` counted: asks of the directory of its pages, prefixes
/// found among the namespaces, and prefixes found through their hosts.
fn asks(session: &Session) -> (u64, u64, u64) {
    let counts = session.counts();
    let directory = counts.directory_asks.iter();
    (
        directory.map(|asked| asked.load(Relaxed)).sum(),
        counts.among_namespaces.load(Relaxed),
        counts.through_hosts.load(Relaxed),
    )
}

#[test]
fn a_merk_of_the_pages_is_read_through_its_host_with_no_ask_of_their_directory() {
    let under = Under::new();
    let session = Session::over(2).unwrap();
    let session = session.with_namespaces(Under::namespaces());
    let before = stirred(&session, &under);
    let txn = session.begin();
    for p in 0..3 {
        txn.tell_host(subtree(p), || Some(Under::hosting(p)));
    }
    // A and B are read as the pages have them, and C has no node: the
    // node of H that would host it names no root.
    for (p, key, value) in [(0, 0, 1), (0, 1, 2), (1, 0, 3), (1, 1, 4)] {
        let (_, read) = (txn.read(&under, subtree(p), None, &[key], None, true)).unwrap();
        let held = match read {
            Read::None => None,
            Read::Page(node) => node.brought.get().map(|held| held[0]),
            Read::Entry(identity, record) => {
                let held = (txn.value_of(&under, subtree(p), identity, &record)).unwrap();
                Some(held[0])
            }
        };
        assert_eq!(held, Some(value), "the node {key} of {p}");
    }
    for key in KEYS {
        let (_, read) = (txn.read(&under, subtree(2), None, &[key], None, true)).unwrap();
        assert!(matches!(read, Read::None), "{read:?}");
    }
    // A, B and C through their hosts, and H, which they hang in, among
    // the namespaces: each once, and the directory for none.
    let after = asks(&session);
    assert_eq!(
        (after.0 - before.0, after.1 - before.1, after.2 - before.2),
        (0, 1, 3)
    );
}

#[test]
fn a_prefix_that_comes_with_no_host_asks_the_directory_of_the_pages() {
    let under = Under::new();
    let session = Session::over(2).unwrap();
    let session = session.with_namespaces(Under::namespaces());
    let before = stirred(&session, &under);
    let asked = |who: crate::writer::Asker| {
        let counts = session.counts();
        counts.directory_asks[who as usize].load(Relaxed)
    };
    let read_before = asked(crate::writer::Asker::Read);
    let txn = session.begin();
    txn.tell_host(subtree(0), || Some(Under::hosting(0)));
    for p in 0..2 {
        let (_, read) = (txn.read(&under, subtree(p), None, &[0], None, true)).unwrap();
        assert!(!matches!(read, Read::None), "{read:?}");
    }
    // B came alone, as a read: the directory once. A through its host,
    // and H among the namespaces.
    let after = asks(&session);
    assert_eq!(
        (after.0 - before.0, after.1 - before.1, after.2 - before.2),
        (1, 1, 1)
    );
    assert_eq!(asked(crate::writer::Asker::Read) - read_before, 1);
}

#[test]
fn a_statement_that_names_a_node_and_no_position_asks_the_cell_of_that_node() {
    let under = Under::new();
    let session = Session::over(2).unwrap();
    let session = session.with_namespaces(Under::namespaces());
    let before = stirred(&session, &under);
    let unsaid = || session.counts().unsaid_hosts.load(Relaxed);
    let drop_if_entered = |p: usize| {
        let txn = session.begin();
        let statement = [SubtreeWrite::DropIfEntered {
            subtree: subtree(p),
            host: crate::txn::HostNode {
                subtree: subtree(H),
                key: &[host_key(p)],
            },
        }];
        let batch = Batch {
            subtrees: &statement,
            ..Batch::default()
        };
        (txn.apply(&batch, &Staged::at(txn.stamp()), &under)).expect("the statement");
        txn
    };
    // Nothing hangs under the node of H that would host C: its cell
    // names no root, and the directory is not asked.
    let txn = drop_if_entered(2);
    let after = asks(&session);
    assert_eq!(
        (after.0 - before.0, after.1 - before.1, after.2 - before.2),
        (0, 1, 1)
    );
    assert_eq!(unsaid(), 0);
    drop(txn);
    // The cell of the node that hosts A names a root: which subtree
    // hangs there is the directory's to say, and A is dropped.
    let txn = drop_if_entered(0);
    let now = asks(&session);
    assert_eq!((now.0 - after.0, now.2 - after.2), (1, 0));
    assert_eq!(unsaid(), 1);
    let (_, read) = (txn.read(&under, subtree(0), None, &[0], None, true)).unwrap();
    assert!(matches!(read, Read::None), "{read:?}");
}

/// A subtree beside the first of its element is told the element with
/// the first position it can have. The cell of the node that hosts A
/// names a root at the first position and none after it: asked from
/// the second on, nothing hangs there, and the directory is not asked.
/// Asked from the first on, the cell does not say which subtree its
/// root is of, and the directory is.
#[test]
fn a_subtree_beside_the_first_of_its_element_asks_the_cell_from_its_position_on() {
    let under = Under::new();
    let session = Session::over(2).unwrap();
    let session = session.with_namespaces(Under::namespaces());
    let before = stirred(&session, &under);
    let unsaid = || session.counts().unsaid_hosts.load(Relaxed);
    let from = |position: u8| HostName {
        position,
        ..Under::hosting(0)
    };
    let txn = session.begin();
    // C is no subtree of the pages: told as one beside A, it is not
    // looked for in their directory.
    assert!(txn.tell_host_from(subtree(2), None, || Some(from(1))));
    let (_, read) = (txn.read(&under, subtree(2), None, &[0], None, true)).unwrap();
    assert!(matches!(read, Read::None), "{read:?}");
    let after = asks(&session);
    assert_eq!(
        (after.0 - before.0, after.1 - before.1, after.2 - before.2),
        (0, 1, 1)
    );
    assert_eq!(unsaid(), 0);
    // B is one, under a node of its own: told as hanging under the
    // node of A at the first position or a later one, the cell names a
    // root there, and the directory says what B is.
    assert!(txn.tell_host_from(subtree(1), None, || Some(from(0))));
    let (_, read) = (txn.read(&under, subtree(1), None, &[0], None, true)).unwrap();
    assert!(matches!(read, Read::Page(_)), "{read:?}");
    let now = asks(&session);
    assert_eq!((now.0 - after.0, now.2 - after.2), (1, 0));
    assert_eq!(unsaid(), 1);
}

#[test]
fn a_read_in_a_session_that_holds_nothing_of_the_subtrees_asks_through_the_host_too() {
    let under = Under::new();
    let session = Session::over(2).unwrap();
    let session = session.with_namespaces(Under::namespaces());
    let txn = session.begin();
    for p in 0..3 {
        txn.tell_host(subtree(p), || Some(Under::hosting(p)));
    }
    let (_, read) = (txn.read(&under, subtree(0), None, &[0], None, true)).unwrap();
    assert!(matches!(read, Read::Page(_)), "{read:?}");
    // The pages hold nothing under C, and are not read there.
    let (_, read) = (txn.read(&under, subtree(2), None, &[0], None, true)).unwrap();
    assert!(matches!(read, Read::None), "{read:?}");
    // A and C through their hosts, H among the namespaces, and the
    // directory for none of them.
    assert_eq!(asks(&session), (0, 1, 2));
}

fn setting(name: &str, default: u64) -> u64 {
    let set = std::env::var(name).ok();
    set.and_then(|set| set.parse().ok()).unwrap_or(default)
}

/// Random histories of three transactions that write, enter, make, drop,
/// make again, clear and move under three prefixes: after every step
/// every read of every transaction is the map's, and every commit ends
/// as the conflict rule by prefix has it. With a rule of what stands
/// under a prefix taken out, enough of them fail.
#[test]
fn random_histories_of_subtrees_read_as_the_map_and_end_as_the_conflict_rule_has_them() {
    let cases = setting("LIGNIN_WRITER_GENS_CASES", 600);
    const STEPS: usize = 40;
    let mut tally = Tally::default();
    for seed in 0..cases {
        if let Err(error) = history(seed, STEPS, None, &mut tally) {
            panic!("the history {seed}: {error}");
        }
    }
    println!("{cases} histories of {STEPS} steps: {tally:?}");
    // Every counted outcome comes often enough to mean something.
    let floor = (cases / 30) as usize;
    let counted = [
        tally.published,
        tally.conflicts,
        tally.entered_since,
        tally.refused,
        tally.drops,
        tally.remakes,
        tally.clears,
        tally.moves,
        tally.by_key,
        tally.own_once_met,
        tally.groups_whole,
        tally.groups_in_part,
        tally.put_beside_what_was_taken,
        tally.put_into_what_was_taken,
        tally.kept_with_a_taking,
        tally.taking_refused,
    ];
    assert!(counted.iter().all(|count| *count >= floor), "{tally:?}");
    for fault in Fault::OF_SUBTREES {
        let mut unused = Tally::default();
        let fails = |seed: &u64| history(*seed, STEPS, Some(fault), &mut unused).is_err();
        let failing = (0..cases).filter(fails).count();
        println!("{fault:?}: {failing} of {cases} histories fail");
        assert!(
            failing as u64 >= (cases / 60).max(1),
            "{failing} of {cases} histories fail with {fault:?}"
        );
    }
}
