//! The writer held to small Merks whose pages are a map.

mod carried;
mod cursors;
mod gens;
mod group;
mod hosts;
mod left_out;
mod looks;
mod model;
mod moves;
mod named;
mod one_key;
mod outside;
mod pending;
mod refused;
mod scoped;
mod scopes;
mod unordered;

use std::{
    collections::BTreeMap,
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{Arc, Mutex, OnceLock},
};

use lignin_format::{CellAddress, PageId, SlotId};
use lignin_tree::{
    hash::Stale,
    layer::{
        of_cell, Brought, Entry, HostedMerk, HostedRoot, Hosts, Key, Link, Record, Root, Side,
        Small, Value,
    },
    node::{Lease, NodeHandle},
};

use super::{
    fault::{plant, Fault},
    Base, Committed, Flat, PagesEntry, PagesHosted, Session, Staged, Txn, WriterError,
};
use crate::txn::{
    Batch, BatchError, Column, HostName, HostPut, Hosted, LinkPut, MerkWrite, NodePut, RecordWrite,
    RootPut, Subtree, SubtreeWrite, Unit, ValuePut,
};

const X: Subtree = Subtree::new([7; 32]);
/// A subtree that the node `h` of `X` hosts, once it is entered.
const Y: Subtree = Subtree::new([8; 32]);
/// A subtree that the node `h` of `X` hosts in the pages.
const Z: Subtree = Subtree::new([9; 32]);

/// Pages that are a map: each node at a cell of page 1, with its value.
#[derive(Default)]
struct Pages {
    nodes: BTreeMap<(Subtree, Vec<u8>), (Record, Vec<u8>)>,
    flat: BTreeMap<(Unit, Vec<u8>), Vec<u8>>,
    reads: Mutex<usize>,
    /// The key of the root that the entry of `X` names, where a test
    /// states one: a Merk of the pages with a node has a root.
    root_of_x: Option<Vec<u8>>,
    /// The same of `Z`.
    root_of_z: Option<Vec<u8>>,
}

fn cell(slot: u16) -> NodeHandle {
    static LEASE: OnceLock<Lease> = OnceLock::new();
    let address = CellAddress::new(PageId::new(1).unwrap(), SlotId::new(slot).unwrap());
    NodeHandle::of(address, 0, *LEASE.get_or_init(Lease::take))
}

fn side(hash: u8) -> Side {
    Side {
        hash: [hash; 32],
        heights: (0, 0),
        aggregate: Small::new(&[0]),
    }
}

impl Pages {
    /// A node of `X` in the cell `slot`, with a left child in the cell
    /// `left`, where it has one.
    fn cell(&mut self, slot: u16, key: &[u8], value: &[u8], left: Option<(u16, &[u8])>) {
        self.cell_under(X, slot, key, value, left);
    }

    /// The same of a node of `subtree`.
    fn cell_under(
        &mut self,
        subtree: Subtree,
        slot: u16,
        key: &[u8],
        value: &[u8],
        left: Option<(u16, &[u8])>,
    ) {
        let at = cell(slot);
        let left = left.map(|(slot, key)| Link {
            child: of_cell(cell(slot).address()),
            hint: Some(cell(slot)),
            key: Key::new(key),
            side: side(1),
        });
        let record = Record {
            key: Key::new(key),
            feature: Small::new(&[0]),
            value_hash: [1; 32],
            kv_hash: [1; 32],
            left,
            right: None,
            value: Value::Cell,
            value_len: value.len() as u32,
            cell: Some(at),
            brought: Brought::default(),
            hosts: Hosts::Cell,
            changed: Default::default(),
            other_length: false,
        };
        self.nodes
            .insert((subtree, key.to_vec()), (record, value.to_vec()));
    }

    fn read(&self) {
        *self.reads.lock().unwrap() += 1;
    }
}

impl Base for Pages {
    fn find(&self, subtree: Subtree, key: &[u8]) -> Result<Option<Record>, String> {
        self.read();
        let found = self.nodes.get(&(subtree, key.to_vec()));
        Ok(found.map(|(record, _)| record.clone()))
    }

    fn node(&self, subtree: Subtree, key: &[u8], at: NodeHandle) -> Result<Option<Record>, String> {
        self.read();
        let found = self.nodes.get(&(subtree, key.to_vec()));
        Ok(found
            .map(|(record, _)| record.clone())
            .filter(|record| record.cell == Some(at)))
    }

    fn value(&self, subtree: Subtree, key: &[u8], _at: NodeHandle) -> Result<Vec<u8>, String> {
        self.read();
        let found = self.nodes.get(&(subtree, key.to_vec()));
        found
            .map(|(_, value)| value.clone())
            .ok_or_else(|| "no cell".to_owned())
    }

    fn record(&self, unit: Unit, key: &[u8]) -> Result<Option<Vec<u8>>, String> {
        self.read();
        Ok(self.flat.get(&(unit, key.to_vec())).cloned())
    }

    fn flat_keys(
        &self,
        unit: Unit,
        start: &[u8],
        end: Option<&[u8]>,
    ) -> Result<Vec<Vec<u8>>, String> {
        let first = (unit, start.to_vec());
        let held = (self.flat.range(first..))
            .take_while(|((of, key), _)| *of == unit && end.is_none_or(|end| key.as_slice() < end));
        Ok(held.map(|((_, key), _)| key.clone()).collect())
    }

    fn entry(&self, subtree: Subtree) -> Result<Option<PagesEntry>, String> {
        Ok(self.entered(subtree))
    }

    fn hosted(
        &self,
        subtree: Subtree,
        host: &HostName,
        _at: Option<NodeHandle>,
    ) -> Result<PagesHosted, String> {
        Ok(hosted_as_entered(self.entered(subtree), host))
    }

    fn below(&self, subtree: Subtree) -> Result<Vec<(Subtree, PagesEntry)>, String> {
        // `Z` is below `X`, and nothing else is below anything.
        let below = (subtree == X).then(|| self.entered(Z)).flatten();
        Ok(below.map(|entry| (Z, entry)).into_iter().collect())
    }
}

impl Pages {
    /// What the pages hold of a subtree: `X` is entered, with nothing
    /// above it, and `Z` under the node `h` of `X`. Nothing else is.
    fn entered(&self, subtree: Subtree) -> Option<PagesEntry> {
        let below = (subtree == Z).then(|| PagesEntry {
            id: 9,
            above: vec![7],
            tree_type: vec![0],
            host: Some(HostName {
                subtree: X,
                key: b"h"[..].into(),
                position: 0,
            }),
            root_key: self.root_of_z.clone(),
        });
        below.or_else(|| {
            (subtree == X).then(|| PagesEntry {
                id: 7,
                above: Vec::new(),
                tree_type: vec![0],
                host: None,
                root_key: self.root_of_x.clone(),
            })
        })
    }

    /// The flat record under `key` of `unit` as `txn` reads it outside
    /// these pages: `None` where it is what the pages have.
    fn flat_in(&self, txn: &Txn<'_>, unit: Unit, key: &[u8]) -> Option<Option<Arc<[u8]>>> {
        match txn.flat(&Asked(self), unit, key).unwrap() {
            Flat::Held(held) => Some(held),
            Flat::Pages(_) => None,
        }
    }
}

/// The nearest of `keys`, which come in their order, from `from` on, or
/// with `back` from `from` back: how the pages of a test answer a
/// cursor.
fn nearest<'a>(
    keys: impl DoubleEndedIterator<Item = &'a [u8]> + 'a,
    from: std::ops::Bound<&[u8]>,
    back: bool,
) -> Option<Vec<u8>> {
    use std::ops::Bound;
    let within = |key: &&[u8]| match (from, back) {
        (Bound::Unbounded, _) => true,
        (Bound::Included(from), false) => *key >= from,
        (Bound::Excluded(from), false) => *key > from,
        (Bound::Included(from), true) => *key <= from,
        (Bound::Excluded(from), true) => *key < from,
    };
    let mut keys: Box<dyn Iterator<Item = &'a [u8]> + 'a> = match back {
        true => Box::new(keys.rev()),
        false => Box::new(keys),
    };
    keys.find(within).map(<[u8]>::to_vec)
}

/// The nearest of `subtrees` after `from` in the order of the prefixes,
/// or with `back` before it: how the pages of a test answer a step of a
/// cursor from no key.
fn neighbour(
    subtrees: impl Iterator<Item = Subtree>,
    from: Subtree,
    back: bool,
) -> Option<Subtree> {
    match back {
        false => subtrees.filter(|of| *of > from).min(),
        true => subtrees.filter(|of| *of < from).max(),
    }
}

/// What the record of `host` says of a subtree of which the pages hold
/// `entry`, in pages that are a map: the cell of a host names the root
/// of a Merk that hangs under it and has a node, and of no other.
fn hosted_as_entered(entry: Option<PagesEntry>, host: &HostName) -> PagesHosted {
    match entry.filter(|entry| entry.host.as_ref() == Some(host)) {
        Some(PagesEntry {
            root_key: Some(root_key),
            tree_type,
            ..
        }) => PagesHosted::Merk {
            root_key,
            tree_type,
        },
        _ => PagesHosted::Nothing,
    }
}

/// The pages as a read asks them what they hold of a subtree: no test
/// here reads a node through them.
struct Asked<'a>(&'a Pages);

impl super::Pages for Asked<'_> {
    type Node = Record;
    type Error = WriterError;

    fn node(
        &self,
        _subtree: Subtree,
        _key: &[u8],
        _hint: Option<NodeHandle>,
        _with_value: bool,
    ) -> Result<Option<Record>, WriterError> {
        Err(WriterError::Base("no node is read here".to_owned()))
    }

    fn root_at(&self, _subtree: Subtree, _key: &[u8]) -> Result<Option<CellAddress>, WriterError> {
        Ok(None)
    }

    fn entry(&self, subtree: Subtree) -> Result<Option<PagesEntry>, WriterError> {
        Ok(self.0.entered(subtree))
    }

    fn hosted(
        &self,
        subtree: Subtree,
        host: &HostName,
        _at: Option<NodeHandle>,
    ) -> Result<PagesHosted, WriterError> {
        Ok(hosted_as_entered(self.0.entered(subtree), host))
    }

    fn beside(
        &self,
        subtree: Subtree,
        from: std::ops::Bound<&[u8]>,
        back: bool,
    ) -> Result<Option<Vec<u8>>, WriterError> {
        // The pages keep the flat records of the data column among
        // the nodes, and their cursor of the nodes comes to both.
        let nodes = self.0.nodes.keys().filter(|(of, _)| *of == subtree);
        let flat = self.0.flat.keys();
        let flat = flat.filter(|(of, _)| *of == Unit::data(subtree));
        let mut keys: Vec<&[u8]> = (nodes.map(|(_, key)| key.as_slice()))
            .chain(flat.map(|(_, key)| key.as_slice()))
            .collect();
        keys.sort_unstable();
        keys.dedup();
        Ok(nearest(keys.into_iter(), from, back))
    }

    fn flat_beside(
        &self,
        unit: Unit,
        from: std::ops::Bound<&[u8]>,
        back: bool,
    ) -> Result<Option<Vec<u8>>, WriterError> {
        let of = self.0.flat.keys().filter(|(of, _)| *of == unit);
        Ok(nearest(of.map(|(_, key)| key.as_slice()), from, back))
    }

    fn neighbour(
        &self,
        column: Column,
        from: Subtree,
        back: bool,
    ) -> Result<Option<Subtree>, WriterError> {
        let nodes = self.0.nodes.keys().map(|(of, _)| *of);
        let nodes = nodes.filter(|_| column == Column::Data);
        let flat = self.0.flat.keys().filter(|(of, _)| of.column == column);
        Ok(neighbour(
            nodes.chain(flat.map(|(of, _)| of.subtree)),
            from,
            back,
        ))
    }

    fn handle(&self, node: &Record) -> Option<NodeHandle> {
        node.cell
    }

    fn record(&self, _key: &[u8], node: &Record) -> Option<Record> {
        Some(node.clone())
    }
}

const FEATURE: &[u8] = &[0];
const AGGREGATE: &[u8] = &[0];

fn put<'a>(
    key: &'a [u8],
    hash: &'a [u8; 32],
    value: ValuePut<'a>,
    at: Option<NodeHandle>,
) -> NodePut<'a> {
    NodePut {
        key,
        feature: FEATURE,
        value_hash: hash,
        kv_hash: hash,
        left: None,
        right: None,
        hosted: Hosted::Keep,
        value,
        stale: Stale::NONE,
        at,
    }
}

fn link<'a>(key: &'a [u8], hash: &'a [u8; 32]) -> Option<LinkPut<'a>> {
    Some(LinkPut {
        key,
        hash,
        heights: (0, 0),
        aggregate: AGGREGATE,
    })
}

fn apply(
    txn: &Txn<'_>,
    pages: &Pages,
    nodes: &[NodePut<'_>],
    removed: &[&[u8]],
) -> Result<Vec<NodeHandle>, WriterError> {
    let merk = MerkWrite {
        subtree: X,
        nodes,
        removed,
        root: RootPut::Keep,
        anchored: false,
        whole: false,
    };
    let batch = Batch {
        merks: &[merk],
        ..Batch::default()
    };
    let staged = Staged::at(txn.stamp());
    txn.apply(&batch, &staged, pages)
        .map(|applied| applied.nodes)
}

fn record_of(txn: &Txn<'_>, at: NodeHandle) -> Option<Entry> {
    txn.node(of_cell(at.address()).unwrap())
}

#[test]
fn a_node_that_is_made_is_read_by_its_handle_and_by_its_key_and_committed() {
    let session = Session::over(2).unwrap();
    let pages = Pages::default();
    let txn = session.begin();
    let made = apply(
        &txn,
        &pages,
        &[put(b"a", &[3; 32], ValuePut::Value(b"one"), None)],
        &[],
    )
    .unwrap();
    assert!(made[0].has_no_cell());
    let Some(Entry::Record(record)) = record_of(&txn, made[0]) else {
        panic!("a made node has a record");
    };
    assert_eq!(
        (&*record.key, &record.value),
        (&b"a"[..], &Value::Bytes(b"one"[..].into()))
    );
    assert_eq!(
        txn.noted(X, b"a").unwrap(),
        Some(of_cell(made[0].address()))
    );
    // Nobody else reads it before the commit.
    let other = session.begin();
    assert_eq!(other.noted(X, b"a").unwrap(), None);
    assert_eq!(txn.commit(), Ok(Committed::Published(1)));
    assert_eq!(
        other.noted(X, b"a").unwrap(),
        Some(of_cell(made[0].address()))
    );
    assert!(record_of(&other, made[0]).is_some());
    assert!(txn.is_empty());
    assert_eq!(txn.commit(), Ok(Committed::Empty));
}

#[test]
fn a_write_of_a_page_s_node_is_among_the_hashes_until_more_than_a_hash_changes() {
    let session = Session::over(2).unwrap();
    let mut pages = Pages::default();
    pages.cell(1, b"a", b"one", None);
    pages.cell(2, b"b", b"two", Some((1, b"a")));
    let txn = session.begin();
    // The hashes of both nodes, with their values kept.
    let mut b = put(b"b", &[5; 32], ValuePut::Keep, Some(cell(2)));
    b.left = link(b"a", &[1; 32]);
    let written = apply(
        &txn,
        &pages,
        &[put(b"a", &[5; 32], ValuePut::Keep, Some(cell(1))), b],
        &[],
    )
    .unwrap();
    assert_eq!(written, [cell(1), cell(2)]);
    for at in [cell(1), cell(2)] {
        let entry = record_of(&txn, at).unwrap();
        assert!(entry.is_hashes(), "{entry:?}");
        assert_eq!(entry.record().unwrap().value, Value::Cell);
    }
    assert_eq!(
        txn.noted(X, b"a").unwrap(),
        None,
        "a node whose value is its page's is not noted"
    );
    // The same bytes stated again are kept; other bytes are a record.
    let same = put(b"a", &[6; 32], ValuePut::Value(b"one"), Some(cell(1)));
    apply(&txn, &pages, &[same], &[]).unwrap();
    assert!(record_of(&txn, cell(1)).unwrap().is_hashes());
    let other = put(b"a", &[7; 32], ValuePut::Value(b"eins"), Some(cell(1)));
    apply(&txn, &pages, &[other], &[]).unwrap();
    let Some(Entry::Record(record)) = record_of(&txn, cell(1)) else {
        panic!("a stated value is a record");
    };
    assert_eq!(record.value, Value::Bytes(b"eins"[..].into()));
    assert_eq!(record.cell, Some(cell(1)));
    assert_eq!(
        txn.noted(X, b"a").unwrap(),
        Some(of_cell(cell(1).address()))
    );
    // A node that has a record keeps having one, whatever is written.
    apply(
        &txn,
        &pages,
        &[put(b"a", &[8; 32], ValuePut::Keep, Some(cell(1)))],
        &[],
    )
    .unwrap();
    let Some(Entry::Record(record)) = record_of(&txn, cell(1)) else {
        panic!("a node with a record is not among the hashes again");
    };
    assert_eq!(
        (record.value_hash, &record.value),
        ([8; 32], &Value::Bytes(b"eins"[..].into()))
    );
}

#[test]
fn a_removed_node_is_gone_by_its_key_and_a_node_made_under_the_key_is_another() {
    let session = Session::over(2).unwrap();
    let mut pages = Pages::default();
    pages.cell(1, b"a", b"one", None);
    let txn = session.begin();
    apply(&txn, &pages, &[], &[b"a"]).unwrap();
    assert!(matches!(record_of(&txn, cell(1)), Some(Entry::Removed(_))));
    assert_eq!(txn.noted(X, b"a").unwrap(), Some(None));
    // A write through the handle of the node that is gone goes to the
    // node that its key has now: a new one.
    let made = apply(
        &txn,
        &pages,
        &[put(b"a", &[4; 32], ValuePut::Value(b"neu"), Some(cell(1)))],
        &[],
    );
    let made = made.unwrap();
    assert!(made[0].has_no_cell());
    assert_eq!(
        txn.noted(X, b"a").unwrap(),
        Some(of_cell(made[0].address()))
    );
    assert!(matches!(record_of(&txn, cell(1)), Some(Entry::Removed(_))));
    // A keep with nothing to keep is refused.
    apply(&txn, &pages, &[], &[b"a"]).unwrap();
    let kept = apply(
        &txn,
        &pages,
        &[put(b"a", &[4; 32], ValuePut::Keep, None)],
        &[],
    );
    assert_eq!(
        kept,
        Err(WriterError::Batch(BatchError::NoValue { subtree: X }))
    );
}

#[test]
fn a_commit_that_wrote_a_key_after_the_transaction_first_did_is_a_conflict() {
    let session = Session::over(2).unwrap();
    let mut pages = Pages::default();
    pages.cell(1, b"a", b"one", None);
    pages.cell(3, b"c", b"three", None);
    let write = |txn: &Txn<'_>, key: &'static [u8], slot| {
        apply(
            txn,
            &pages,
            &[put(key, &[9; 32], ValuePut::Keep, Some(cell(slot)))],
            &[],
        )
        .unwrap();
    };
    let (first, second, third) = (session.begin(), session.begin(), session.begin());
    write(&first, b"a", 1);
    write(&second, b"a", 1);
    write(&third, b"c", 3);
    assert_eq!(first.commit(), Ok(Committed::Published(1)));
    // Another key: no conflict, and the transaction reads the commit.
    assert_eq!(third.commit(), Ok(Committed::Published(2)));
    assert_eq!(second.commit(), Err(WriterError::Conflict));
    // A write that is first made after the commit builds on it (CF2).
    write(&second, b"a", 1);
    assert_eq!(second.commit(), Ok(Committed::Published(3)));
    // A flat record is a key as a node's is.
    let unit = Unit::new(Column::Aux, X);
    let record = [RecordWrite::put(Column::Aux, X, b"k", b"v")];
    let batch = Batch {
        records: &record,
        ..Batch::default()
    };
    first
        .apply(&batch, &Staged::at(first.stamp()), &pages)
        .unwrap();
    second
        .apply(&batch, &Staged::at(second.stamp()), &pages)
        .unwrap();
    assert_eq!(
        pages.flat_in(&first, unit, b"k"),
        Some(Some(b"v"[..].into()))
    );
    assert_eq!(pages.flat_in(&third, unit, b"k"), None);
    assert_eq!(first.commit(), Ok(Committed::Published(4)));
    assert_eq!(
        pages.flat_in(&third, unit, b"k"),
        Some(Some(b"v"[..].into()))
    );
    assert_eq!(second.commit(), Err(WriterError::Conflict));
}

#[test]
fn a_rewind_puts_back_nodes_notes_dates_and_flat_records_and_raises_the_stamp() {
    use crate::savepoint::SavepointError;
    let session = Session::over(2).unwrap();
    let mut pages = Pages::default();
    pages.cell(1, b"a", b"one", None);
    let txn = session.begin();
    let unit = Unit::new(Column::Meta, X);
    let flat = |value: &'static [u8]| {
        let record = [RecordWrite::put(Column::Meta, X, b"k", value)];
        txn.apply(
            &Batch {
                records: &record,
                ..Batch::default()
            },
            &Staged::at(txn.stamp()),
            &pages,
        )
        .unwrap();
    };
    assert_eq!(
        txn.rollback_to_savepoint(),
        Err(SavepointError::NoSavepoint)
    );
    assert_eq!(txn.rollback_undo_scope(), Err(SavepointError::NoUndoScope));
    // Written before the savepoint: kept by every rewind.
    apply(
        &txn,
        &pages,
        &[put(b"a", &[2; 32], ValuePut::Keep, Some(cell(1)))],
        &[],
    )
    .unwrap();
    flat(b"before");
    let (count, _) = txn.stamp();
    txn.set_savepoint().unwrap();
    assert_eq!(txn.stamp().0, count, "a mark is no write");
    // After it: a value over the node, a node that is made, a removal.
    apply(
        &txn,
        &pages,
        &[put(b"a", &[3; 32], ValuePut::Value(b"eins"), Some(cell(1)))],
        &[],
    )
    .unwrap();
    let made = apply(
        &txn,
        &pages,
        &[put(b"b", &[3; 32], ValuePut::Value(b"zwei"), None)],
        &[],
    )
    .unwrap();
    apply(&txn, &pages, &[], &[b"a"]).unwrap();
    flat(b"after");
    assert_eq!(txn.noted(X, b"a").unwrap(), Some(None));
    assert!(txn.stamp().0 > count);
    let before_rewind = txn.stamp().0;
    txn.rollback_to_savepoint().unwrap();
    assert!(txn.stamp().0 > before_rewind, "a rewind raises the stamp");
    let entry = record_of(&txn, cell(1)).unwrap();
    assert!(entry.is_hashes());
    assert_eq!(entry.record().unwrap().value_hash, [2; 32]);
    assert_eq!(record_of(&txn, made[0]), None);
    assert_eq!(txn.noted(X, b"a").unwrap(), None);
    assert_eq!(txn.noted(X, b"b").unwrap(), None);
    assert_eq!(
        pages.flat_in(&txn, unit, b"k"),
        Some(Some(b"before"[..].into()))
    );
    assert_eq!(
        txn.rollback_to_savepoint(),
        Err(SavepointError::NoSavepoint)
    );
    // A key that was first written after the mark is no longer written:
    // a commit of it beside the transaction is no conflict (WT8, CF4).
    let other = session.begin();
    apply(
        &other,
        &pages,
        &[put(b"b", &[9; 32], ValuePut::Value(b"drei"), None)],
        &[],
    )
    .unwrap();
    assert_eq!(other.commit(), Ok(Committed::Published(1)));
    assert_eq!(txn.commit(), Ok(Committed::Published(2)));
}

#[test]
fn undo_scopes_are_a_second_stack_and_a_savepoint_inside_one_poisons() {
    use crate::savepoint::SavepointError;
    let session = Session::over(2).unwrap();
    let pages = Pages::default();
    let txn = session.begin();
    let make = |key: &'static [u8]| {
        apply(
            &txn,
            &pages,
            &[put(key, &[3; 32], ValuePut::Value(b"v"), None)],
            &[],
        )
        .unwrap()[0]
    };
    txn.set_savepoint().unwrap();
    let outer = make(b"a");
    txn.begin_undo_scope().unwrap();
    let kept = make(b"b");
    txn.begin_undo_scope().unwrap();
    let undone = make(b"c");
    assert_eq!(txn.undo_scope_depth(), 2);
    assert_eq!(
        txn.rollback_to_savepoint(),
        Err(SavepointError::UndoScopeOpen)
    );
    assert_eq!(txn.pop_savepoint(), Err(SavepointError::UndoScopeOpen));
    assert_eq!(txn.commit(), Err(WriterError::UndoScopeOpen));
    txn.rollback_undo_scope().unwrap();
    assert_eq!(record_of(&txn, undone), None);
    txn.finish_undo_scope().unwrap();
    assert!(record_of(&txn, kept).is_some());
    assert_eq!(txn.finish_undo_scope(), Err(SavepointError::NoUndoScope));
    // The savepoint is older than both scopes, and takes all three back.
    txn.rollback_to_savepoint().unwrap();
    assert_eq!(
        (record_of(&txn, outer), record_of(&txn, kept)),
        (None, None)
    );
    assert!(txn.is_empty());
    // A savepoint that is asked for inside an undo scope sets none and
    // poisons: no write, no mark and no commit until the rollback.
    txn.begin_undo_scope().unwrap();
    assert_eq!(txn.set_savepoint(), Err(SavepointError::Poisoned));
    assert!(txn.is_poisoned());
    let refused = apply(
        &txn,
        &pages,
        &[put(b"a", &[3; 32], ValuePut::Value(b"v"), None)],
        &[],
    );
    assert_eq!(refused, Err(WriterError::Poisoned));
    assert_eq!(txn.finish_undo_scope(), Err(SavepointError::Poisoned));
    assert_eq!(txn.begin_undo_scope(), Err(SavepointError::Poisoned));
    assert_eq!(txn.rollback_undo_scope(), Err(SavepointError::Poisoned));
    assert_eq!(txn.pop_savepoint(), Err(SavepointError::Poisoned));
    assert_eq!(txn.rollback_to_savepoint(), Err(SavepointError::Poisoned));
    assert_eq!(txn.commit(), Err(WriterError::Poisoned));
    let before = txn.stamp().0;
    txn.rollback().expect("no scope is open");
    assert!(!txn.is_poisoned() && txn.undo_scope_depth() == 0);
    assert!(
        txn.stamp().0 > before,
        "the whole rollback raises the stamp"
    );
    make(b"a");
    assert_eq!(txn.commit(), Ok(Committed::Published(1)));
}

#[test]
fn a_cell_of_a_page_that_the_session_was_not_made_over_is_refused() {
    // The session lies over no page, so the cell of page 1 has an
    // identity that the session gives to a node it makes.
    let session = Session::over(1).unwrap();
    let mut pages = Pages::default();
    pages.cell(1, b"a", b"one", None);
    let txn = session.begin();
    let stated = || put(b"a", &[2; 32], ValuePut::Value(b"eins"), None);
    let by_key = apply(&txn, &pages, &[stated()], &[]);
    assert!(matches!(by_key, Err(WriterError::Base(_))), "{by_key:?}");
    let mut hinted = stated();
    hinted.at = Some(cell(1));
    let by_handle = apply(&txn, &pages, &[hinted], &[]);
    assert!(
        matches!(by_handle, Err(WriterError::Base(_))),
        "{by_handle:?}"
    );
    assert!(txn.is_empty());
    // Over the page, both are taken.
    let session = Session::over(2).unwrap();
    let txn = session.begin();
    assert!(apply(&txn, &pages, &[stated()], &[]).is_ok());
}

/// A put of a node that its handle made takes its identity with no read
/// of the pages where the transaction is as the handle read it, and is
/// looked for by its key where it is not.
#[test]
fn a_node_that_its_handle_made_is_looked_for_only_under_a_changed_stamp() {
    let session = Session::over(2).unwrap();
    let pages = Pages::default();
    let txn = session.begin();
    let reads = || *pages.reads.lock().unwrap();
    let made = |stamp: (u64, u64), key: &'static [u8]| {
        let nodes = [put(key, &[3; 32], ValuePut::Value(b"new"), None)];
        let merk = MerkWrite {
            subtree: X,
            nodes: &nodes,
            removed: &[],
            root: RootPut::Keep,
            anchored: false,
            whole: false,
        };
        let batch = Batch {
            merks: &[merk],
            ..Batch::default()
        };
        let staged = Staged {
            made: &|_, _| true,
            ..Staged::at(stamp)
        };
        let applied = txn.apply(&batch, &staged, &pages).unwrap();
        assert!(applied.nodes[0].has_no_cell());
        of_cell(applied.nodes[0].address())
    };
    let before = txn.stamp();
    let first = made(before, b"a");
    assert_eq!(reads(), 0, "nothing is looked up for a node that is made");
    assert_eq!(txn.noted(X, b"a").unwrap(), Some(first));
    // The stamp of before the first application is no longer the
    // transaction's: the node is looked for by its key.
    let second = made(before, b"b");
    assert!(
        reads() > 0,
        "a made node under a changed stamp is looked for"
    );
    assert_ne!(first, second);
    // And where the key has a node by then, the put is of that node.
    assert_eq!(made(before, b"a"), first);
}

#[test]
fn an_application_that_is_refused_adds_nothing() {
    let session = Session::over(2).unwrap();
    let mut pages = Pages::default();
    pages.cell(1, b"a", b"one", None);
    let txn = session.begin();
    // The second node keeps the value of no node: nothing of the batch
    // is taken, the first node and the removal neither.
    let nodes = [
        put(b"a", &[2; 32], ValuePut::Value(b"eins"), Some(cell(1))),
        put(b"z", &[2; 32], ValuePut::Keep, None),
    ];
    assert_eq!(
        apply(&txn, &pages, &nodes, &[b"a"]),
        Err(WriterError::Batch(BatchError::NoValue { subtree: X }))
    );
    assert!(txn.is_empty());
    assert_eq!(record_of(&txn, cell(1)), None);
    assert_eq!(txn.noted(X, b"a").unwrap(), None);
    // A link to a child that nobody holds.
    let mut parent = put(b"a", &[2; 32], ValuePut::Keep, Some(cell(1)));
    parent.left = link(b"nobody", &[1; 32]);
    assert_eq!(
        apply(&txn, &pages, &[parent], &[]),
        Err(WriterError::Batch(BatchError::NoChild { subtree: X }))
    );
    assert!(txn.is_empty());
    assert_eq!(txn.commit(), Ok(Committed::Empty));
}

/// The record of a host states the Merks its element hosts from the
/// batch on that changes one of them: one that enters the subtree, or
/// whose change set of the Merk states another root than the Merk had.
/// Until then the record says what the node's cell says, and is one
/// among the hashes where its hashes alone change. From then on it is a
/// record, and every put of the host carries what was stated: the Merk
/// by its generation. The root is no part of it: a batch that states
/// another root leaves what the record names as it is, and the root
/// that is read through the record is the new one.
#[test]
fn a_host_states_the_merks_it_hosts_from_the_batch_on_that_changes_one() {
    let session = Session::over(2).unwrap();
    let mut pages = Pages::default();
    pages.cell(1, b"h", b"tree", None);
    let txn = session.begin();
    // What the host hosts in the pages, and once `Y` is entered.
    const BEFORE: Option<&[Subtree]> = Some(&[Z]);
    const AFTER: Option<&[Subtree]> = Some(&[Z, Y]);
    let host = |hash: &'static [u8; 32], names: Option<&'static [Subtree]>| {
        let mut host = put(b"h", hash, ValuePut::Keep, Some(cell(1)));
        if let Some(hosted) = names {
            host.hosted = Hosted::Set(hosted);
        }
        host
    };
    type Removed = &'static [&'static [u8]];
    let merk = |subtree, nodes: &'static [NodePut<'static>], removed: Removed, root| MerkWrite {
        subtree,
        nodes,
        removed,
        root,
        anchored: false,
        whole: false,
    };
    let apply = |hash, names, below: Option<MerkWrite<'_>>, enters: &[SubtreeWrite<'_>]| {
        let host = [host(hash, names)];
        let above = MerkWrite {
            subtree: X,
            nodes: &host,
            removed: &[],
            root: RootPut::Keep,
            anchored: false,
            whole: false,
        };
        // The host stands before its Merk in the batch.
        let merks: Vec<MerkWrite<'_>> = [above].into_iter().chain(below).collect();
        let batch = Batch {
            merks: &merks,
            subtrees: enters,
            ..Batch::default()
        };
        txn.apply(&batch, &Staged::at(txn.stamp()), &pages).unwrap()
    };
    let hosts = || match record_of(&txn, cell(1)) {
        Some(Entry::Record(record)) => (true, record.hosts.clone()),
        Some(Entry::Hashes(record)) => (false, record.hosts.clone()),
        other => panic!("the host has a record: {other:?}"),
    };

    // The host names the Merk, and the batch changes nothing of it.
    apply(&[2; 32], BEFORE, None, &[]);
    assert_eq!(hosts(), (false, Hosts::Cell));
    assert_eq!(txn.hosted_root(X, b"h", Z).unwrap(), None);

    // A change set of the Merk states another root than the Merk had,
    // and the hashes of the host alone change: the record of the host
    // names the Merk all the same, by its generation, and is a record
    // from here on. The root is said by the statement of that
    // generation, which is what a read through the host is answered
    // from.
    const ALREADY: &[NodePut<'static>] = &[NodePut {
        key: b"q",
        feature: FEATURE,
        value_hash: &[9; 32],
        kv_hash: &[9; 32],
        left: None,
        right: None,
        hosted: Hosted::Keep,
        value: ValuePut::Value(b"zero"),
        stale: Stale::NONE,
        at: None,
    }];
    let below = merk(Z, ALREADY, &[], RootPut::Set(Some(b"q")));
    apply(&[7; 32], BEFORE, Some(below), &[]);
    let (true, Hosts::These(stated)) = hosts() else {
        panic!("the host states the Merk whose root moved");
    };
    let of_z = session.generation(Z).unwrap();
    assert!(
        matches!(&stated[..], [HostedMerk { generation, .. }] if *generation == of_z),
        "{stated:?}"
    );
    let named = txn.hosted_root(X, b"h", Z).unwrap();
    assert!(
        matches!(&named, Some(HostedRoot::Node(root)) if *root.key == *b"q"),
        "{named:?}"
    );
    let below = merk(Z, &[], &[b"q"], RootPut::Set(None));
    apply(&[8; 32], BEFORE, Some(below), &[]);
    let (true, Hosts::These(stated)) = hosts() else {
        panic!("the host states the Merk that was left with no node");
    };
    assert!(
        matches!(&stated[..], [HostedMerk { generation, .. }] if *generation == of_z),
        "{stated:?}"
    );
    assert_eq!(
        txn.hosted_root(X, b"h", Z).unwrap(),
        Some(HostedRoot::Empty)
    );

    // A change set of a subtree that is not entered is refused.
    let below = merk(Y, ALREADY, &[], RootPut::Set(Some(b"q")));
    let batch = Batch {
        merks: &[below],
        ..Batch::default()
    };
    assert_eq!(
        txn.apply(&batch, &Staged::at(txn.stamp()), &pages),
        Err(WriterError::Batch(BatchError::NotEntered { subtree: Y }))
    );

    // The batch enters the subtree: it has a tree type and no node.
    let enter = SubtreeWrite::Enter {
        subtree: Y,
        tree_type: &[5],
        host: Some(HostPut {
            subtree: X,
            key: b"h",
            position: 1,
        }),
    };
    apply(&[3; 32], AFTER, None, &[enter]);
    // The Merk of the pages is stated with the generation the session
    // has for it. The Merk that the batch entered has a generation of
    // its own, which the enter gave it.
    let of_pages = HostedMerk {
        subtree: *Z.as_bytes(),
        generation: session.generation(Z).unwrap(),
        tree_type: None,
    };
    let (true, Hosts::These(stated)) = hosts() else {
        panic!("the host states what it hosts");
    };
    let entered = HostedMerk {
        subtree: *Y.as_bytes(),
        generation: stated[1].generation,
        tree_type: Some(Small::new(&[5])),
    };
    assert_ne!(entered.generation, session.generation(Y).unwrap());
    let these = |of_y: &HostedMerk| Hosts::these(vec![of_pages.clone(), of_y.clone()]);
    assert_eq!(hosts(), (true, these(&entered)));
    assert_eq!(
        txn.hosted_root(X, b"h", Y).unwrap(),
        Some(HostedRoot::Empty)
    );

    // The Merk's first node is its root.
    const FIRST: &[NodePut<'static>] = &[NodePut {
        key: b"r",
        feature: FEATURE,
        value_hash: &[4; 32],
        kv_hash: &[4; 32],
        left: None,
        right: None,
        hosted: Hosted::Keep,
        value: ValuePut::Value(b"one"),
        stale: Stale::NONE,
        at: None,
    }];
    let below = merk(Y, FIRST, &[], RootPut::Set(Some(b"r")));
    let applied = apply(&[4; 32], AFTER, Some(below), &[]);
    let root = Root {
        identity: of_cell(applied.nodes[1].address()).unwrap(),
        hint: None,
        key: Key::new(b"r"),
    };
    // The record of the host names the Merk as it did: a root is no
    // part of it.
    assert_eq!(hosts(), (true, these(&entered)));
    assert_eq!(
        txn.hosted_root(X, b"h", Y).unwrap(),
        Some(HostedRoot::Node(root.clone()))
    );

    // A put of the host that names nothing carries what was stated.
    apply(&[5; 32], None, None, &[]);
    assert_eq!(hosts(), (true, these(&entered)));
    assert_eq!(
        txn.hosted_root(X, b"h", Y).unwrap(),
        Some(HostedRoot::Node(root))
    );

    // A root that a change set of the batch states is said by the
    // statement at once, and the record names its Merks as before.
    const SECOND: &[NodePut<'static>] = &[NodePut {
        key: b"s",
        feature: FEATURE,
        value_hash: &[5; 32],
        kv_hash: &[5; 32],
        left: None,
        right: None,
        hosted: Hosted::Keep,
        value: ValuePut::Value(b"two"),
        stale: Stale::NONE,
        at: None,
    }];
    let below = merk(Y, SECOND, &[], RootPut::Set(Some(b"s")));
    let applied = apply(&[5; 32], None, Some(below), &[]);
    let moved = Root {
        identity: of_cell(applied.nodes[1].address()).unwrap(),
        hint: None,
        key: Key::new(b"s"),
    };
    assert_eq!(hosts(), (true, these(&entered)));
    assert_eq!(
        txn.hosted_root(X, b"h", Y).unwrap(),
        Some(HostedRoot::Node(moved))
    );

    // The Merk loses its node: it has no root.
    let below = merk(Y, &[], &[b"r"], RootPut::Set(None));
    apply(&[6; 32], AFTER, Some(below), &[]);
    assert_eq!(hosts(), (true, these(&entered)));
    assert_eq!(
        txn.hosted_root(X, b"h", Y).unwrap(),
        Some(HostedRoot::Empty)
    );

    // What the record states is committed with it, and a transaction
    // that begins afterwards finds it by the host's key.
    assert_eq!(txn.commit(), Ok(Committed::Published(1)));
    let later = session.begin();
    assert_eq!(
        later.hosted_root(X, b"h", Y).unwrap(),
        Some(HostedRoot::Empty)
    );
}

/// A change set that removes a node and puts another with a link to it
/// names a child that is no node once it is applied, whatever the pages
/// have under the key: it is refused, and nothing of it is taken.
#[test]
fn a_link_to_a_node_that_its_change_set_removes_is_refused() {
    let session = Session::over(2).unwrap();
    let mut pages = Pages::default();
    pages.cell(2, b"a", b"one", None);
    pages.cell(1, b"b", b"two", Some((2, b"a")));
    let txn = session.begin();
    // The parent keeps its value and the link it had; the child goes.
    let mut parent = put(b"b", &[2; 32], ValuePut::Keep, Some(cell(1)));
    parent.left = link(b"a", &[1; 32]);
    for removed in [
        &[&b"a"[..]][..],
        &[&b"0"[..], &b"a"[..]][..],
        &[&b"z"[..], &b"a"[..]][..],
    ] {
        assert_eq!(
            apply(&txn, &pages, std::slice::from_ref(&parent), removed),
            Err(WriterError::Batch(BatchError::NoChild { subtree: X }))
        );
        assert!(txn.is_empty());
        assert_eq!(record_of(&txn, cell(1)), None);
        assert_eq!(record_of(&txn, cell(2)), None);
    }
    // With the child left where it is, the same put is taken.
    apply(&txn, &pages, &[parent], &[]).unwrap();
    assert!(!txn.is_empty());
}

#[test]
fn a_view_that_is_held_reads_what_it_read_whatever_is_committed_after_it() {
    let session = Session::over(2).unwrap();
    let pages = Pages::default();
    let unit = Unit::new(Column::Meta, X);
    let commit = |hash: u8, value: &'static [u8], also: Option<&'static [u8]>| {
        let txn = session.begin();
        let hashes = [hash; 32];
        let mut nodes = vec![put(b"a", &hashes, ValuePut::Value(value), None)];
        nodes.extend(also.map(|key| put(key, &hashes, ValuePut::Value(value), None)));
        let made = apply(&txn, &pages, &nodes, &[]).unwrap();
        let record = [RecordWrite::put(Column::Meta, X, b"k", value)];
        let flat = Batch {
            records: &record,
            ..Batch::default()
        };
        txn.apply(&flat, &Staged::at(txn.stamp()), &pages).unwrap();
        assert!(matches!(txn.commit(), Ok(Committed::Published(_))));
        of_cell(made[0].address()).unwrap()
    };
    let hash_of = |view: &super::View, node| {
        let entry = view.nodes().get(node).expect("the view holds the node");
        entry.record().unwrap().value_hash[0]
    };
    let merk = session.generation(X).unwrap();
    let flat_of = |view: &super::View| {
        let held = view.flat(unit.column, merk, b"k").flatten();
        held.map(|value| value.to_vec())
    };
    let node = commit(1, b"one", None);
    // The view after the second commit reads the second.
    assert_eq!(commit(2, b"two", None), node, "a key keeps its node");
    let held = session.view();
    assert_eq!((held.version(), hash_of(&held, node)), (2, 2));
    // The second view is held: the third commit leaves it as it was.
    assert_eq!(commit(3, b"three", Some(b"b")), node);
    let newest = session.view();
    assert_eq!((newest.version(), hash_of(&newest, node)), (3, 3));
    assert_eq!(flat_of(&newest), Some(b"three".to_vec()));
    assert_eq!((held.version(), hash_of(&held, node)), (2, 2));
    assert_eq!(flat_of(&held), Some(b"two".to_vec()));
    let generation = session.generation(X).unwrap();
    assert_eq!(held.nodes().noted(generation, b"b"), None);
    assert!(newest.nodes().noted(generation, b"b").is_some());
}

/// A commit that ends in the middle of its lay, after its nodes and
/// before its flat records, leaves the published view and its version as
/// they were: a view that is taken afterwards is the one from before, a
/// transaction reads nothing of the failed commit, and the next commit
/// takes the next version.
#[test]
fn a_commit_that_fails_in_its_lay_leaves_the_published_view_as_it_was() {
    let session = Session::over(2).unwrap();
    let pages = Pages::default();
    let unit = Unit::new(Column::Meta, X);
    let stage = |txn: &Txn<'_>, key: &'static [u8], value: &'static [u8]| {
        let nodes = [put(key, &[7; 32], ValuePut::Value(value), None)];
        let made = apply(txn, &pages, &nodes, &[]).unwrap();
        let record = [RecordWrite::put(Column::Meta, X, b"k", value)];
        let flat = Batch {
            records: &record,
            ..Batch::default()
        };
        txn.apply(&flat, &Staged::at(txn.stamp()), &pages).unwrap();
        of_cell(made[0].address()).unwrap()
    };
    let first = session.begin();
    stage(&first, b"a", b"one");
    assert_eq!(first.commit(), Ok(Committed::Published(1)));
    let before = session.view();
    let failing = session.begin();
    let lost = stage(&failing, b"b", b"two");
    plant(Some(Fault::CommitFailsInItsLay));
    let ended = catch_unwind(AssertUnwindSafe(|| failing.commit()));
    plant(None);
    assert!(ended.is_err(), "the commit ended in its lay");
    // The published view is the very view from before.
    let after = session.view();
    assert!(Arc::ptr_eq(&before, &after));
    assert_eq!(after.version(), 1);
    assert!(after.nodes().get(lost).is_none());
    let merk = session.generation(X).unwrap();
    let flat = after.flat(unit.column, merk, b"k").flatten();
    let flat = flat.map(|value| value.to_vec());
    assert_eq!(flat, Some(b"one".to_vec()));
    // Another transaction reads nothing of it, and commits the version
    // after the one that stands.
    let other = session.begin();
    assert_eq!(other.noted(X, b"b").unwrap(), None);
    stage(&other, b"c", b"three");
    assert_eq!(other.commit(), Ok(Committed::Published(2)));
    assert!(session.view().nodes().get(lost).is_none());
}

/// A transaction removes a record that is not there, a commit outside it
/// writes the record's key after that, and the transaction commits: how
/// that commit ends. With `flat` the record is a flat one, and else the
/// one node of a Merk, which another commit took away between the
/// staging of the removal and its application.
fn a_removal_of_nothing_and_a_foreign_put(flat: bool) -> Result<Committed, WriterError> {
    let session = Session::over(2).unwrap();
    let mut pages = Pages::default();
    if !flat {
        pages.cell(1, b"a", b"one", None);
    }
    let pages = pages;
    let record = |txn: &Txn<'_>, value: Option<&[u8]>| {
        let write = match value {
            Some(value) => RecordWrite::put(Column::Meta, X, b"k", value),
            None => RecordWrite::delete(Column::Meta, X, b"k"),
        };
        let batch = Batch {
            records: &[write],
            ..Batch::default()
        };
        txn.apply(&batch, &Staged::at(txn.stamp()), &pages).unwrap();
    };
    let txn = session.begin();
    match flat {
        true => {
            record(&txn, None);
            let other = session.begin();
            record(&other, Some(b"v"));
            assert_eq!(other.commit(), Ok(Committed::Published(1)));
        }
        false => {
            // The removal is staged while the node is there.
            let staged = Staged::at(txn.stamp());
            let taker = session.begin();
            apply(&taker, &pages, &[], &[b"a"]).unwrap();
            assert_eq!(taker.commit(), Ok(Committed::Published(1)));
            let merk = MerkWrite {
                subtree: X,
                nodes: &[],
                removed: &[b"a"],
                root: RootPut::Keep,
                anchored: false,
                whole: false,
            };
            let batch = Batch {
                merks: &[merk],
                ..Batch::default()
            };
            txn.apply(&batch, &staged, &pages).unwrap();
            assert_eq!(txn.noted(X, b"a").unwrap(), Some(None), "the node is gone");
            let maker = session.begin();
            let made = [put(b"a", &[9; 32], ValuePut::Value(b"again"), None)];
            apply(&maker, &pages, &made, &[]).unwrap();
            assert_eq!(maker.commit(), Ok(Committed::Published(2)));
        }
    }
    txn.commit()
}

#[test]
fn a_removal_that_finds_nothing_is_a_write_of_its_key_with_its_own_date() {
    use super::fault::{plant, Fault};
    for flat in [true, false] {
        // The removal changes no record, and nothing else of its batch
        // is written: its date alone meets the commit that wrote the key
        // after it (`transactions.md` ST5, CF2).
        let ended = a_removal_of_nothing_and_a_foreign_put(flat);
        assert_eq!(ended, Err(WriterError::Conflict), "flat: {flat}");
        // With the removal left undated the commit passes: it is this
        // test that holds the date.
        plant(Some(Fault::RemovalOfNothingUndated));
        let ended = a_removal_of_nothing_and_a_foreign_put(flat);
        plant(None);
        assert_ne!(ended, Err(WriterError::Conflict), "flat: {flat}");
    }
}

/// A batch whose handles told no stamp in common is applied by key. A
/// value that it keeps is dated by the stamp of the handle that held it;
/// where that handle told none, the keep names no read and the batch is
/// refused where it is applied, not at the commit.
#[test]
fn a_keep_is_dated_by_its_handle_s_stamp_and_refused_by_name_with_none() {
    use super::Kept;
    let ended = |own: bool, written_since: bool| {
        let session = Session::over(2).unwrap();
        let mut pages = Pages::default();
        pages.cell(1, b"a", b"one", None);
        let txn = session.begin();
        let stamp = txn.stamp();
        if written_since {
            let other = session.begin();
            let node = [put(
                b"a",
                &[8; 32],
                ValuePut::Value(b"other"),
                Some(cell(1)),
            )];
            apply(&other, &pages, &node, &[]).unwrap();
            assert_eq!(other.commit(), Ok(Committed::Published(1)));
        }
        let kept = |_: Subtree, _: &[u8]| {
            Some(Kept {
                bytes: b"one",
                read: None,
                stamp: own.then_some(stamp),
            })
        };
        // The batch tells no stamp for all its handles.
        let staged = Staged {
            stamp: None,
            oldest: None,
            kept: &kept,
            made: &|_, _| false,
            tight: true,
        };
        let node = [put(b"a", &[5; 32], ValuePut::Keep, Some(cell(1)))];
        let merk = MerkWrite {
            subtree: X,
            nodes: &node,
            removed: &[],
            root: RootPut::Keep,
            anchored: false,
            whole: false,
        };
        let batch = Batch {
            merks: &[merk],
            ..Batch::default()
        };
        let applied = txn.apply(&batch, &staged, &pages).map(|_| ());
        (applied, txn.is_empty(), txn.commit())
    };
    // The handle told its stamp: the keep is taken, and the commit ends
    // by what was written since the handle's read.
    assert_eq!(
        ended(true, false),
        (Ok(()), false, Ok(Committed::Published(1)))
    );
    assert_eq!(
        ended(true, true),
        (Ok(()), false, Err(WriterError::Conflict))
    );
    // It told none: the batch is refused by name and nothing is taken,
    // whatever was written since.
    let no_read = Err(WriterError::Batch(BatchError::NoRead { subtree: X }));
    for written_since in [false, true] {
        let (applied, empty, committed) = ended(false, written_since);
        assert_eq!((applied, empty), (no_read.clone(), true));
        assert_eq!(committed, Ok(Committed::Empty));
    }
}

#[test]
fn a_kept_value_is_dated_at_its_read_as_far_back_as_64_commits() {
    use super::Kept;
    // A handle reads a node, commits outside write other keys, and the
    // handle's batch keeps the node's value: how the commit ends.
    let ended = |commits: u64, writes_the_node: bool| {
        let session = Session::over(2).unwrap();
        let mut pages = Pages::default();
        pages.cell(1, b"a", b"one", None);
        let txn = session.begin();
        let stamp = txn.stamp();
        for at in 0..commits {
            let other = session.begin();
            let key = at.to_be_bytes();
            let record = [RecordWrite::put(Column::Meta, X, &key, b"v")];
            let batch = Batch {
                records: &record,
                ..Batch::default()
            };
            (other.apply(&batch, &Staged::at(other.stamp()), &pages)).unwrap();
            if writes_the_node && at == 0 {
                let node = [put(
                    b"a",
                    &[8; 32],
                    ValuePut::Value(b"other"),
                    Some(cell(1)),
                )];
                apply(&other, &pages, &node, &[]).unwrap();
            }
            assert_eq!(other.commit(), Ok(Committed::Published(at + 1)));
        }
        let kept = |_: Subtree, _: &[u8]| {
            Some(Kept {
                bytes: b"one",
                read: None,
                stamp: None,
            })
        };
        let staged = Staged {
            stamp: Some(stamp),
            oldest: None,
            kept: &kept,
            made: &|_, _| false,
            tight: true,
        };
        let node = [put(b"a", &[5; 32], ValuePut::Keep, Some(cell(1)))];
        let merk = MerkWrite {
            subtree: X,
            nodes: &node,
            removed: &[],
            root: RootPut::Keep,
            anchored: false,
            whole: false,
        };
        let batch = Batch {
            merks: &[merk],
            ..Batch::default()
        };
        txn.apply(&batch, &staged, &pages).unwrap();
        txn.commit()
    };
    // No commit since the read wrote the node: the keep stands.
    assert_eq!(ended(1, false), Ok(Committed::Published(2)));
    assert_eq!(ended(64, false), Ok(Committed::Published(65)));
    // One did: the commit is refused (`transactions.md` CF2a).
    assert_eq!(ended(1, true), Err(WriterError::Conflict));
    assert_eq!(ended(64, true), Err(WriterError::Conflict));
    // The key sets of 64 commits are kept. A read from further back
    // cannot be dated, and is taken to be met (CF3).
    assert_eq!(ended(65, false), Err(WriterError::Conflict));
}

/// The tree type that the pages of these tests have for `X`, taken as
/// one that keeps flat records.
fn keeps_flat(tree_type: &[u8]) -> bool {
    tree_type == [0]
}

/// Whether `txn` reads a flat record under `key` of the data column of
/// `X`, over `pages`.
fn has_data_record(pages: &Pages, txn: &Txn<'_>, key: &[u8]) -> bool {
    let unit = Unit::data(X);
    match txn.flat(&Asked(pages), unit, key).unwrap() {
        Flat::Held(held) => held.is_some(),
        Flat::Pages(under) => {
            let of_pages = Unit::new(unit.column, under);
            pages.flat.contains_key(&(of_pages, key.to_vec()))
        }
    }
}

/// Under a subtree whose tree type keeps flat records a key holds one
/// record (`transactions.md` ST1): a node that a batch puts takes the
/// flat record of the data column under its key, whether a commit wrote
/// the record, the pages hold it, or the transaction wrote it. The
/// transaction reads none of the three afterwards, and neither does one
/// that begins after its commit. A session that was told no such tree
/// type leaves the records, and so does the planted fault.
#[test]
fn a_node_put_under_a_tree_that_keeps_flat_records_takes_the_flat_record_under_its_key() {
    const KEYS: [&[u8]; 3] = [b"c", b"p", b"t"];
    let unit = Unit::data(X);
    let node = |key: &'static [u8]| put(key, &[3; 32], ValuePut::Value(b"a node"), None);
    let record = |txn: &Txn<'_>, pages: &Pages, key: &'static [u8]| {
        let record = [RecordWrite::put(Column::Data, X, key, b"a flat record")];
        let batch = Batch {
            records: &record,
            ..Batch::default()
        };
        (txn.apply(&batch, &Staged::at(txn.stamp()), pages)).expect("the record is put");
    };
    // The records that are read once the three nodes are put: by the
    // transaction that put them, and by one that begins after it.
    let left = |told: bool, fault: Option<Fault>| {
        let session = Session::over(2).unwrap();
        let session = match told {
            true => session.with_flat_kinds(keeps_flat),
            false => session,
        };
        let mut pages = Pages::default();
        let of_pages = (unit, b"p".to_vec());
        pages.flat.insert(of_pages, b"a flat record".to_vec());
        let first = session.begin();
        record(&first, &pages, b"c");
        assert_eq!(first.commit(), Ok(Committed::Published(1)));
        let txn = session.begin();
        record(&txn, &pages, b"t");
        assert_eq!(
            KEYS.map(|key| has_data_record(&pages, &txn, key)),
            [true; 3]
        );
        plant(fault);
        let applied = apply(&txn, &pages, &KEYS.map(node), &[]);
        plant(None);
        applied.expect("the nodes are put");
        let own = KEYS.map(|key| has_data_record(&pages, &txn, key));
        assert_eq!(txn.commit(), Ok(Committed::Published(2)));
        let after = session.begin();
        (own, KEYS.map(|key| has_data_record(&pages, &after, key)))
    };
    assert_eq!(left(true, None), ([false; 3], [false; 3]));
    assert_eq!(left(false, None), ([true; 3], [true; 3]));
    let planted = left(true, Some(Fault::NodeLeavesFlatRecord));
    assert_eq!(planted, ([true; 3], [true; 3]));
}

/// The same of a key that a change set removes: under a subtree whose
/// tree type keeps flat records the removal takes the flat record of
/// the data column under the key, whether a commit wrote the record,
/// the pages hold it, or the transaction wrote it, as the removal of a
/// key takes whatever record an engine with one record for a key has
/// there. The transaction reads none of the three afterwards, and
/// neither does one that begins after its commit. A session that was
/// told no such tree type leaves the records, and so does the planted
/// fault.
#[test]
fn a_key_removed_under_a_tree_that_keeps_flat_records_takes_the_flat_record_under_it() {
    const KEYS: [&[u8]; 3] = [b"c", b"p", b"t"];
    let unit = Unit::data(X);
    let record = |txn: &Txn<'_>, pages: &Pages, key: &'static [u8]| {
        let record = [RecordWrite::put(Column::Data, X, key, b"a flat record")];
        let batch = Batch {
            records: &record,
            ..Batch::default()
        };
        (txn.apply(&batch, &Staged::at(txn.stamp()), pages)).expect("the record is put");
    };
    let left = |told: bool, fault: Option<Fault>| {
        let session = Session::over(2).unwrap();
        let session = match told {
            true => session.with_flat_kinds(keeps_flat),
            false => session,
        };
        let mut pages = Pages::default();
        let of_pages = (unit, b"p".to_vec());
        pages.flat.insert(of_pages, b"a flat record".to_vec());
        let first = session.begin();
        record(&first, &pages, b"c");
        assert_eq!(first.commit(), Ok(Committed::Published(1)));
        let txn = session.begin();
        record(&txn, &pages, b"t");
        assert_eq!(
            KEYS.map(|key| has_data_record(&pages, &txn, key)),
            [true; 3]
        );
        plant(fault);
        let applied = apply(&txn, &pages, &[], &KEYS);
        plant(None);
        applied.expect("the keys are removed");
        let own = KEYS.map(|key| has_data_record(&pages, &txn, key));
        assert_eq!(txn.commit(), Ok(Committed::Published(2)));
        let after = session.begin();
        (own, KEYS.map(|key| has_data_record(&pages, &after, key)))
    };
    assert_eq!(left(true, None), ([false; 3], [false; 3]));
    assert_eq!(left(false, None), ([true; 3], [true; 3]));
    let planted = left(true, Some(Fault::RemovalLeavesFlatRecord));
    assert_eq!(planted, ([true; 3], [true; 3]));
}

/// A key of the data column holds one record, whichever way it was
/// written: a flat record that is put under the key of a node takes the
/// node, and so does the removal of a flat record under that key,
/// whether a commit wrote the node, the pages hold it, or the
/// transaction wrote it. No node is read under the key afterwards, by
/// the transaction and by one that begins after its commit, no cursor
/// of the nodes comes to the key, and the flat record is read as it
/// was written. With the planted fault the three nodes stay.
#[test]
fn a_flat_record_written_under_the_key_of_a_node_takes_the_node() {
    const KEYS: [&[u8]; 3] = [b"c", b"p", b"t"];
    let node = |key: &'static [u8]| put(key, &[3; 32], ValuePut::Value(b"a node"), None);
    // Whether a node is read under each key, by what the layer notes
    // there and else by the pages, and the first key that a cursor of
    // the nodes comes to.
    let noted = |pages: &Pages, txn: &Txn<'_>| {
        let has_node = KEYS.map(|key| match txn.noted(X, key).unwrap() {
            Some(noted) => noted.is_some(),
            None => pages.nodes.contains_key(&(X, key.to_vec())),
        });
        let from = std::ops::Bound::Unbounded;
        let first = txn.step(&Asked(pages), &txn.pin(), X, from, false);
        (has_node, first.unwrap())
    };
    let left = |puts: bool, fault: Option<Fault>| {
        let session = Session::over(2).unwrap();
        let mut pages = Pages::default();
        pages.cell(4, b"p", b"a value of the pages", None);
        pages.root_of_x = Some(b"p".to_vec());
        let first = session.begin();
        apply(&first, &pages, &[node(b"c")], &[]).expect("the node is put");
        assert_eq!(first.commit(), Ok(Committed::Published(1)));
        let txn = session.begin();
        apply(&txn, &pages, &[node(b"t")], &[]).expect("the node is put");
        let before = noted(&pages, &txn);
        assert_eq!(before.0, [true; 3]);
        assert_eq!(before.1.as_deref(), Some(&b"c"[..]));
        let records = KEYS.map(|key| match puts {
            true => RecordWrite::put(Column::Data, X, key, b"a flat record"),
            false => RecordWrite::delete(Column::Data, X, key),
        });
        let batch = Batch {
            records: &records,
            ..Batch::default()
        };
        plant(fault);
        let applied = txn.apply(&batch, &Staged::at(txn.stamp()), &pages);
        plant(None);
        applied.expect("the records are written");
        let own = (
            noted(&pages, &txn),
            KEYS.map(|key| has_data_record(&pages, &txn, key)),
        );
        assert_eq!(txn.commit(), Ok(Committed::Published(2)));
        let after = session.begin();
        let committed = (
            noted(&pages, &after),
            KEYS.map(|key| has_data_record(&pages, &after, key)),
        );
        assert_eq!(own, committed, "the commit keeps what the transaction read");
        own
    };
    // No node is read under a key, and no cursor of the nodes comes to
    // one.
    let gone = ([false; 3], None);
    assert_eq!(left(true, None), (gone.clone(), [true; 3]));
    assert_eq!(left(false, None), (gone, [false; 3]));
    // Planted: the nodes stay as they were, beside the flat records.
    let stay = ([true; 3], Some(b"c".to_vec()));
    let planted = left(true, Some(Fault::FlatRecordLeavesNode));
    assert_eq!(planted, (stay, [true; 3]));
}

/// A batch that puts a node and writes a flat record under one key of
/// one subtree: its records are applied after its change sets, so the
/// flat record takes the node that the batch itself put. Under the key
/// of a node that the batch replaces, and under a key that had none;
/// with the record put and with it removed. With the planted fault the
/// node of the batch stays.
#[test]
fn a_flat_record_takes_the_node_that_its_own_batch_puts() {
    const KEYS: [&[u8]; 2] = [b"m", b"n"];
    let node = |key: &'static [u8]| put(key, &[3; 32], ValuePut::Value(b"a node"), None);
    let left = |puts: bool, fault: Option<Fault>| {
        let session = Session::over(2).unwrap();
        let pages = Pages::default();
        let txn = session.begin();
        // A node under the first key before the batch, and none under
        // the second.
        apply(&txn, &pages, &[node(b"m")], &[]).expect("the node is put");
        let nodes = KEYS.map(node);
        let merk = MerkWrite {
            subtree: X,
            nodes: &nodes,
            removed: &[],
            root: RootPut::Keep,
            anchored: false,
            whole: false,
        };
        let records = KEYS.map(|key| match puts {
            true => RecordWrite::put(Column::Data, X, key, b"a flat record"),
            false => RecordWrite::delete(Column::Data, X, key),
        });
        let batch = Batch {
            merks: &[merk],
            records: &records,
            ..Batch::default()
        };
        plant(fault);
        let applied = txn.apply(&batch, &Staged::at(txn.stamp()), &pages);
        plant(None);
        applied.expect("the batch is applied");
        let read = |txn: &Txn<'_>| {
            let has_node = KEYS.map(|key| txn.noted(X, key).unwrap().flatten().is_some());
            let from = std::ops::Bound::Unbounded;
            let first = txn
                .step(&Asked(&pages), &txn.pin(), X, from, false)
                .unwrap();
            let records = KEYS.map(|key| has_data_record(&pages, txn, key));
            (has_node, first, records)
        };
        let own = read(&txn);
        assert_eq!(txn.commit(), Ok(Committed::Published(1)));
        assert_eq!(
            read(&session.begin()),
            own,
            "the commit keeps what was read"
        );
        own
    };
    assert_eq!(left(true, None), ([false; 2], None, [true; 2]));
    assert_eq!(left(false, None), ([false; 2], None, [false; 2]));
    let planted = left(true, Some(Fault::FlatRecordLeavesNode));
    assert_eq!(planted, ([true; 2], Some(b"m".to_vec()), [true; 2]));
}

/// A flat record that takes the node under the key of its Merk's root
/// leaves the Merk with no root: the statement of the Merk says so
/// from that write on, for the transaction and after its commit. A
/// flat record that takes another node says nothing of the root. With
/// the planted fault nothing is said where the root's node is taken.
#[test]
fn a_flat_record_that_takes_the_node_of_the_root_leaves_its_merk_with_no_root() {
    let stated = |key: &'static [u8], puts: bool, fault: Option<Fault>| {
        let session = Session::over(2).unwrap();
        let mut pages = Pages::default();
        pages.cell(4, b"p", b"a value of the pages", None);
        pages.root_of_x = Some(b"p".to_vec());
        let first = session.begin();
        let node = put(b"c", &[3; 32], ValuePut::Value(b"a node"), None);
        apply(&first, &pages, &[node], &[]).expect("the node is put");
        assert_eq!(first.commit(), Ok(Committed::Published(1)));
        let txn = session.begin();
        let records = [match puts {
            true => RecordWrite::put(Column::Data, X, key, b"a flat record"),
            false => RecordWrite::delete(Column::Data, X, key),
        }];
        let batch = Batch {
            records: &records,
            ..Batch::default()
        };
        plant(fault);
        let applied = txn.apply(&batch, &Staged::at(txn.stamp()), &pages);
        plant(None);
        applied.expect("the record is written");
        let own = txn.root_stated(X);
        assert_eq!(txn.commit(), Ok(Committed::Published(2)));
        assert_eq!(session.begin().root_stated(X), own, "after the commit");
        own
    };
    for puts in [true, false] {
        assert_eq!(stated(b"p", puts, None), Some(None), "puts {puts}");
        assert_eq!(stated(b"c", puts, None), None, "puts {puts}");
        let planted = stated(b"p", puts, Some(Fault::RecordOverTheRootSaysNothing));
        assert_eq!(planted, None, "puts {puts}");
    }
}

/// A flat record takes a node that the pages alone hold: neither the
/// transaction nor a commit has written a node of the Merk, and what
/// says that its data column may hold one is the root that the entry of
/// the pages names. The record is put or removed, the node is removed
/// for the transaction and after its commit, and the flat record is
/// read as it was written.
#[test]
fn a_flat_record_takes_a_node_that_the_pages_alone_hold() {
    for puts in [true, false] {
        let session = Session::over(2).unwrap();
        let mut pages = Pages::default();
        pages.cell(4, b"p", b"a value of the pages", None);
        pages.root_of_x = Some(b"p".to_vec());
        let txn = session.begin();
        assert!(txn.holds_nodes(&Asked(&pages), X).unwrap());
        assert_eq!(txn.noted(X, b"p").unwrap(), None, "the node is the pages'");
        let record = [match puts {
            true => RecordWrite::put(Column::Data, X, b"p", b"a flat record"),
            false => RecordWrite::delete(Column::Data, X, b"p"),
        }];
        let batch = Batch {
            records: &record,
            ..Batch::default()
        };
        (txn.apply(&batch, &Staged::at(txn.stamp()), &pages)).expect("the record is written");
        assert_eq!(txn.noted(X, b"p").unwrap(), Some(None), "puts {puts}");
        assert_eq!(has_data_record(&pages, &txn, b"p"), puts);
        assert_eq!(txn.commit(), Ok(Committed::Published(1)));
        let after = session.begin();
        assert!(after.holds_nodes(&Asked(&pages), X).unwrap());
        assert_eq!(after.noted(X, b"p").unwrap(), Some(None), "puts {puts}");
        assert_eq!(has_data_record(&pages, &after, b"p"), puts);
    }
}

/// Whether the data column of a subtree may hold a node is asked of
/// what the transaction and its view note of the Merk, and of the root
/// that the pages have for it: none while the subtree holds flat
/// records alone, whoever wrote them, and from the write of a node on,
/// for the transaction that wrote it and, after its commit, for every
/// other. A rollback takes the answer back with the node. The planted
/// fault answers that there is none.
#[test]
fn the_data_column_may_hold_a_node_from_the_first_write_of_one_on() {
    let session = Session::over(2).unwrap();
    let mut pages = Pages::default();
    (pages.flat).insert((Unit::data(X), b"p".to_vec()), b"a flat record".to_vec());
    let holds = |txn: &Txn<'_>| txn.holds_nodes(&Asked(&pages), X).unwrap();
    let record = [RecordWrite::put(Column::Data, X, b"c", b"a flat record")];
    let batch = Batch {
        records: &record,
        ..Batch::default()
    };
    let node = put(b"t", &[3; 32], ValuePut::Value(b"a node"), None);
    let txn = session.begin();
    let beside = session.begin();
    assert!(!holds(&txn));
    (txn.apply(&batch, &Staged::at(txn.stamp()), &pages)).expect("the record is put");
    assert!(!holds(&txn), "flat records alone");
    txn.set_savepoint().expect("a savepoint");
    apply(&txn, &pages, &[node], &[]).expect("the node is put");
    assert!(holds(&txn));
    assert!(!holds(&beside), "nothing of it is committed");
    plant(Some(Fault::NoNodeBesideFlatRecords));
    let planted = holds(&txn);
    plant(None);
    assert!(!planted);
    txn.rollback_to_savepoint().expect("the savepoint stands");
    assert!(!holds(&txn), "the rollback took the node");
    let node = put(b"t", &[3; 32], ValuePut::Value(b"a node"), None);
    apply(&txn, &pages, &[node], &[]).expect("the node is put");
    // A cursor that a transaction opened before the commit reads the
    // view of its open, which holds no node.
    let view_before = beside.pin();
    assert_eq!(txn.commit(), Ok(Committed::Published(1)));
    assert!(holds(&session.begin()));
    let at_its_view = beside.holds_nodes_at(&Asked(&pages), &view_before, X);
    assert!(!at_its_view.unwrap(), "the view of the cursor's open");
    assert!(holds(&beside), "its next operation reads the commit");
}

/// A transaction that reads one version reads the view it was made at,
/// whatever is committed after: a node by its key and a flat record.
/// A transaction that was open beside it reads the newest. It takes no
/// write, its commit publishes nothing, and neither its commit nor its
/// rollback moves it.
#[test]
fn a_transaction_that_reads_one_version_reads_it_whatever_is_committed_after() {
    let session = Session::over(2).unwrap();
    let pages = Pages::default();
    let meta = Unit::new(Column::Meta, X);
    let write = |value: &'static [u8]| {
        let txn = session.begin();
        let node = put(b"a", &[3; 32], ValuePut::Value(value), None);
        apply(&txn, &pages, &[node], &[]).expect("the node is put");
        let record = [RecordWrite::put(Column::Meta, X, b"k", value)];
        let batch = Batch {
            records: &record,
            ..Batch::default()
        };
        (txn.apply(&batch, &Staged::at(txn.stamp()), &pages)).expect("the record is put");
        txn.commit()
    };
    let read = |txn: &Txn<'_>| {
        let noted = txn.noted(X, b"a").unwrap();
        let value = match noted.flatten().and_then(|identity| txn.node(identity)) {
            Some(Entry::Record(record)) => Some(record.value.clone()),
            _ => None,
        };
        (value, pages.flat_in(txn, meta, b"k"))
    };
    assert_eq!(write(b"one"), Ok(Committed::Published(1)));
    let reading = session.begin_reading();
    let beside = session.begin();
    let first = read(&reading);
    assert_eq!(first.0, Some(Value::Bytes(b"one"[..].into())));
    assert_eq!(first.1, Some(Some(Arc::from(&b"one"[..]))));
    assert_eq!(write(b"two"), Ok(Committed::Published(2)));
    assert_eq!(read(&reading), first);
    assert_eq!(reading.version(), 1);
    assert_eq!(read(&beside).0, Some(Value::Bytes(b"two"[..].into())));
    assert_eq!(beside.version(), 2);
    // It takes no write, and neither its commit nor its rollback moves
    // it to another version.
    let node = put(b"b", &[4; 32], ValuePut::Value(b"x"), None);
    let refused = apply(&reading, &pages, &[node], &[]);
    assert!(matches!(refused, Err(WriterError::ReadOnly)), "{refused:?}");
    assert_eq!(reading.commit(), Ok(Committed::Empty));
    assert_eq!(read(&reading), first);
    assert_eq!(reading.rollback(), Ok(()));
    assert_eq!(read(&reading), first);
    assert_eq!(session.begin().version(), 2);
}

/// The Merk under a tree that keeps flat records is that of the keyed
/// children of the tree. Its handle is opened with no root, whatever
/// the Merk holds, puts one node and states it as the root: the node
/// that was the root is left where the tree does not reach it, and a
/// second put of a key would make a second node under the key. A
/// change set into such a Merk is not taken as tight, whatever its
/// batch is told: its node is found by its key, so a key keeps one
/// node, and a read by key that had a place of the key reads the node
/// that was put last, also once a rewind took a put back. With the rule
/// planted out the second put of a key makes a second node, and the
/// read by key follows its place to the first: a build with debug
/// assertions holds the handle's word to what the transaction wrote,
/// and fails that put by name.
#[test]
fn a_change_set_under_a_tree_that_keeps_flat_records_is_not_taken_as_tight() {
    // One node that its handle made and states as the root, in a batch
    // that is told tight.
    fn alone(txn: &Txn<'_>, pages: &Pages, key: &'static [u8], value: &'static [u8]) {
        let nodes = [put(key, &[3; 32], ValuePut::Value(value), None)];
        let merk = MerkWrite {
            subtree: X,
            nodes: &nodes,
            removed: &[],
            root: RootPut::Set(Some(key)),
            anchored: false,
            whole: false,
        };
        let batch = Batch {
            merks: &[merk],
            ..Batch::default()
        };
        let staged = Staged {
            made: &|_, _| true,
            ..Staged::at(txn.stamp())
        };
        txn.apply(&batch, &staged, pages).expect("the node is put");
    }
    // The value that a read by key finds, with no place and no host
    // given.
    fn by_key(txn: &Txn<'_>, pages: &Pages, key: &[u8]) -> Option<Vec<u8>> {
        match txn.read(&Asked(pages), X, None, key, None, false) {
            Ok((_, super::Read::Entry(_, record))) => match &record.value {
                Value::Bytes(bytes) => Some(bytes.to_vec()),
                _ => panic!("a made node states its value"),
            },
            Ok((_, super::Read::None)) => None,
            other => panic!("a read by key: {}", other.is_ok()),
        }
    }
    // What the reads by key find: of `a` after its second put, and of
    // `ac` after a rewind and its second put.
    let history = |fault: Option<Fault>| {
        let session = Session::over(2).unwrap().with_flat_kinds(keeps_flat);
        let pages = Pages::default();
        let txn = session.begin();
        plant(fault);
        alone(&txn, &pages, b"a", b"one");
        alone(&txn, &pages, b"ac", b"two");
        assert_eq!(by_key(&txn, &pages, b"a"), Some(b"one".to_vec()));
        assert_eq!(by_key(&txn, &pages, b"ac"), Some(b"two".to_vec()));
        txn.set_savepoint().unwrap();
        alone(&txn, &pages, b"b", b"three");
        alone(&txn, &pages, b"a", b"four");
        let a = by_key(&txn, &pages, b"a");
        txn.rollback_to_savepoint().unwrap();
        assert_eq!(by_key(&txn, &pages, b"a"), Some(b"one".to_vec()));
        assert_eq!(by_key(&txn, &pages, b"ac"), Some(b"two".to_vec()));
        alone(&txn, &pages, b"c", b"five");
        alone(&txn, &pages, b"ac", b"six");
        let ac = by_key(&txn, &pages, b"ac");
        plant(None);
        (a, ac)
    };
    let (four, six) = (Some(b"four".to_vec()), Some(b"six".to_vec()));
    assert_eq!(history(None), (four, six));
    let planted = catch_unwind(AssertUnwindSafe(|| {
        history(Some(Fault::TightUnderFlatRecords))
    }));
    plant(None);
    // A build with debug assertions holds the handle's word to what the
    // transaction wrote, and fails the second put of the key by name.
    #[cfg(debug_assertions)]
    {
        let panic = planted.expect_err("the put is held to its key");
        let said = panic.downcast_ref::<String>().cloned().unwrap_or_default();
        assert!(said.contains("under a key that has a node"), "{said}");
    }
    #[cfg(not(debug_assertions))]
    {
        let (one, two) = (Some(b"one".to_vec()), Some(b"two".to_vec()));
        assert_eq!(planted.ok(), Some((one, two)));
    }
}
