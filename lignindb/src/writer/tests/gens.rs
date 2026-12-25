//! The sequences of the protocol's model of generations, as far as the
//! writer has what they need: three prefixes, of which two have a Merk
//! of two keys in the pages and the third has none; records with no
//! path above them; every read of every transaction held against a map
//! by prefix and key after each step.
//!
//! The sequences that drop, make again, move or take a subtree, and
//! those that end in the refusal of a write into a subtree that is not
//! entered, are not here yet.

use std::{collections::BTreeMap, sync::Arc};

use lignin_format::CellAddress;
use lignin_tree::{
    hash::Stale,
    layer::{cell_of, Brought, Hosts, Key, Record, Small, Value},
    node::NodeHandle,
};

use super::cell;
use crate::{
    txn::{Batch, Hosted, MerkWrite, NodePut, RootPut, Subtree, SubtreeWrite, ValuePut},
    writer::{Base, Committed, Pages, Read, Session, Staged, Txn, WriterError},
};

const TXNS: usize = 3;
const KEYS: [u8; 2] = [0, 1];

/// The subtree under the prefix `p`: A, B and C of the model.
fn subtree(p: usize) -> Subtree {
    Subtree::new([[0xA0; 32], [0xB0; 32], [0xC0; 32]][p])
}

/// The pages: A0 = 1, A1 = 2, B0 = 3, B1 = 4, and nothing under C.
struct Under {
    nodes: BTreeMap<(Subtree, u8), (Record, u8)>,
}

impl Under {
    fn new() -> Self {
        let mut nodes = BTreeMap::new();
        for (slot, (p, key, value)) in [(0, 0, 1), (0, 1, 2), (1, 0, 3), (1, 1, 4)]
            .into_iter()
            .enumerate()
        {
            let record = Record {
                key: Key::new(&[key]),
                feature: Small::new(&[0]),
                value_hash: [value; 32],
                kv_hash: [value; 32],
                left: None,
                right: None,
                value: Value::Cell,
                value_len: 1,
                cell: Some(cell(slot as u16 + 1)),
                brought: Brought::default(),
                hosts: Hosts::Cell,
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
}

impl Base for Under {
    fn find(&self, subtree: Subtree, key: &[u8]) -> Result<Option<Record>, String> {
        Ok(self.found(subtree, key).map(|(record, _)| record.clone()))
    }

    fn node(&self, subtree: Subtree, key: &[u8], at: NodeHandle) -> Result<Option<Record>, String> {
        let found = self.found(subtree, key).map(|(record, _)| record.clone());
        Ok(found.filter(|record| record.cell == Some(at)))
    }

    fn value(&self, subtree: Subtree, key: &[u8], _at: NodeHandle) -> Result<Vec<u8>, String> {
        let found = self.found(subtree, key).map(|(_, value)| vec![*value]);
        found.ok_or_else(|| "no cell".to_owned())
    }

    fn record(&self, _unit: crate::txn::Unit, _key: &[u8]) -> Result<Option<Vec<u8>>, String> {
        Ok(None)
    }
}

impl Pages for Under {
    type Node = Record;
    type Error = WriterError;

    fn node(
        &self,
        subtree: Subtree,
        key: &[u8],
        _hint: Option<NodeHandle>,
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

    fn root_at(&self, _subtree: Subtree, _key: &[u8]) -> Result<Option<CellAddress>, WriterError> {
        Ok(None)
    }

    fn handle(&self, node: &Record) -> Option<NodeHandle> {
        node.cell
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
    Commit(usize),
    Rollback(usize),
    /// The transaction enters the prefix if no subtree is entered there.
    Enter(usize, usize),
    /// The transaction 0 stages a put that waits in its batch.
    Stage(usize, u8),
    /// The transaction 0 applies what waits.
    Apply,
}

/// A put that waits: the stamp its handle was opened under, the prefix,
/// the key, the value, and where the handle read a node under the key.
type Waiting = ((u64, u64), usize, u8, u8, Option<NodeHandle>);

/// The writer and the map, side by side.
struct Case<'s> {
    under: &'s Under,
    session: &'s Session,
    txns: Vec<Txn<'s>>,
    /// The committed records, by prefix and key.
    committed: BTreeMap<(usize, u8), u8>,
    /// Which prefixes have a subtree entered, as committed.
    entered: [bool; 3],
    /// What each transaction wrote, by prefix and key, the newest last,
    /// and the prefixes it entered.
    wrote: Vec<Vec<((usize, u8), u8)>>,
    enters: Vec<Vec<usize>>,
    /// How many records each transaction has put.
    puts: Vec<u8>,
    waiting: Option<Waiting>,
}

impl<'s> Case<'s> {
    fn new(under: &'s Under, session: &'s Session) -> Self {
        let committed = [((0, 0), 1), ((0, 1), 2), ((1, 0), 3), ((1, 1), 4)];
        Self {
            under,
            session,
            txns: (0..TXNS).map(|_| session.begin()).collect(),
            committed: committed.into_iter().collect(),
            entered: [true, true, false],
            wrote: vec![Vec::new(); TXNS],
            enters: vec![Vec::new(); TXNS],
            puts: vec![0; TXNS],
            waiting: None,
        }
    }

    /// What `txn` reads under the key of the prefix: the value, and the
    /// handle a write through that read names.
    fn read(&self, txn: &Txn<'_>, p: usize, key: u8) -> (Option<u8>, Option<NodeHandle>) {
        let read = txn.read(self.under, subtree(p), None, &[key], None, true);
        match read.expect("a read").1 {
            Read::None => (None, None),
            Read::Page(node) => {
                let value = node.brought.get().expect("the value was asked for")[0];
                (Some(value), node.cell)
            }
            Read::Entry(identity, record) => {
                let value = txn.value_of(self.under, subtree(p), &record);
                let no_cell = cell_of(identity).map(NodeHandle::of_no_cell);
                (Some(value.expect("a value")[0]), record.cell.or(no_cell))
            }
        }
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
        at: Option<NodeHandle>,
    ) {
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
            at,
        }];
        let merks = [MerkWrite {
            subtree: subtree(p),
            nodes: &nodes,
            removed: &[],
            root: RootPut::Keep,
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
            kept: &|_, _| None,
            made: &made,
            tight: true,
        };
        (self.txns[t].apply(&batch, &staged, self.under)).expect("the put is applied");
        self.wrote[t].push(((p, key), value));
    }

    fn step(&mut self, step: Step) {
        match step {
            Step::Put(t, p, key) => {
                let stamp = self.txns[t].stamp();
                let (_, at) = self.read(&self.txns[t], p, key);
                let value = self.next(t);
                self.put(t, stamp, p, key, value, at);
            }
            Step::Stage(p, key) => {
                let stamp = self.txns[0].stamp();
                let (_, at) = self.read(&self.txns[0], p, key);
                let value = self.next(0);
                self.waiting = Some((stamp, p, key, value, at));
            }
            Step::Apply => {
                let (stamp, p, key, value, at) = self.waiting.take().expect("a put waits");
                self.put(0, stamp, p, key, value, at);
            }
            Step::Enter(t, p) => {
                let enter = [SubtreeWrite::EnterIfAbsent {
                    subtree: subtree(p),
                    tree_type: &[0],
                    host: None,
                }];
                let batch = Batch {
                    subtrees: &enter,
                    ..Batch::default()
                };
                let staged = Staged::at(self.txns[t].stamp());
                (self.txns[t].apply(&batch, &staged, self.under)).expect("the enter is applied");
                self.enters[t].push(p);
            }
            Step::Commit(t) => {
                // No sequence here writes a key that a commit beside it
                // wrote: every commit that wrote is published.
                let wrote = !self.wrote[t].is_empty();
                let ended = self.txns[t].commit();
                match wrote {
                    true => assert!(matches!(ended, Ok(Committed::Published(_))), "{ended:?}"),
                    false => assert_eq!(ended, Ok(Committed::Empty)),
                }
                for (at, value) in std::mem::take(&mut self.wrote[t]) {
                    self.committed.insert(at, value);
                }
                for p in std::mem::take(&mut self.enters[t]) {
                    self.entered[p] |= wrote;
                }
            }
            Step::Rollback(t) => {
                self.txns[t].rollback();
                self.wrote[t].clear();
                self.enters[t].clear();
            }
        }
    }

    /// What the map has the transaction `t` read under the key of the
    /// prefix: its own newest record over what is committed now,
    /// wherever a subtree is entered under the prefix.
    fn owed(&self, t: Option<usize>, p: usize, key: u8) -> Option<u8> {
        let own = t.map(|t| (&self.wrote[t], &self.enters[t]));
        let entered = self.entered[p] || own.is_some_and(|(_, enters)| enters.contains(&p));
        let newest = own.and_then(|(wrote, _)| wrote.iter().rev().find(|(at, _)| *at == (p, key)));
        match (entered, newest) {
            (false, _) => None,
            (true, Some((_, value))) => Some(*value),
            (true, None) => self.committed.get(&(p, key)).copied(),
        }
    }

    /// Holds every read of every transaction, and of one that begins
    /// now, against the map.
    fn check(&self, after: &str) {
        let present = self.session.begin();
        let readers = (0..TXNS).map(|t| (Some(t), &self.txns[t]));
        for (t, txn) in readers.chain([(None, &present)]) {
            for p in 0..3 {
                for key in KEYS {
                    let (got, _) = self.read(txn, p, key);
                    let owed = self.owed(t, p, key);
                    assert_eq!(got, owed, "{after}: {t:?} reads {p}/{key}");
                }
            }
        }
    }
}

/// The sequences, by the model's numbers and titles.
fn sequences() -> Vec<(&'static str, Vec<Step>)> {
    use Step::{Apply, Commit, Enter, Put, Rollback, Stage};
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
            "13: a write waits and is applied with its stamp unchanged",
            vec![Stage(0, 0), Apply, Commit(0)],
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
