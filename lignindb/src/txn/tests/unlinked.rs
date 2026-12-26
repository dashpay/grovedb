//! Unlinked records: a node of a batch that the tree of its Merk does not
//! reach is kept as a record of its key, read by key and under a cursor
//! as an engine with one record for a key reads it, and a Merk that holds
//! none is not charged for them.

use std::collections::{BTreeMap, BTreeSet};

use super::{
    model::{self, records, Committed, LinkRec, NodeRec, OwnedBatch, OwnedMerk, OwnedSubtree, Val},
    store::{Db, ENTERED},
    *,
};
use crate::txn::unlinked::probe::{lookups, reads};

const MERK: u8 = 1;

fn subtree() -> Subtree {
    model::subtree(MERK)
}

fn unit() -> Unit {
    Unit::data(subtree())
}

fn aux() -> Unit {
    model::unit(Column::Aux, 0)
}

fn key(n: u8) -> Vec<u8> {
    vec![b'k', b'a' + n]
}

/// The records of the Merk as `tx` reads them, by key: its nodes and its
/// unlinked records alike.
fn view(world: &World<'_>, tx: &Tx<'_>) -> BTreeMap<Vec<u8>, Val> {
    tx.model.borrow().view(&world.model.records, unit())
}

fn node_of(view: &BTreeMap<Vec<u8>, Val>, key: &[u8]) -> NodeRec {
    match view.get(key) {
        Some(Val::Node(node)) => node.clone(),
        other => panic!("{key:?} holds {other:?}"),
    }
}

/// The change set that takes the tree of the Merk, whose nodes are the
/// records of `tx`'s view but for `unlinked`, to the tree of the items
/// `edit` leaves, with its root stated.
fn change(
    world: &World<'_>,
    tx: &Tx<'_>,
    unlinked: &BTreeSet<Vec<u8>>,
    edit: impl FnOnce(&mut BTreeMap<Vec<u8>, Vec<u8>>),
) -> OwnedMerk {
    let mut tree = view(world, tx);
    tree.retain(|key, _| !unlinked.contains(key));
    let mut items = Committed::items(&tree);
    edit(&mut items);
    let mut merk = OwnedMerk::change(subtree(), &tree, &items);
    merk.root = Some(records(&items).0);
    merk
}

fn batch_of(merk: OwnedMerk) -> OwnedBatch {
    OwnedBatch {
        merks: vec![merk],
        ..OwnedBatch::default()
    }
}

/// Which of `keys` the transaction shows as an unlinked record, as a node
/// of the tree (`Some(false)`) or not at all.
fn shown(tx: &Tx<'_>, keys: &[&[u8]]) -> Vec<Option<bool>> {
    let read = |key: &&[u8]| {
        (tx.txn).node(subtree(), key, |view| {
            view.map(|view| {
                assert_eq!(view.handle().is_none(), view.is_unlinked());
                view.is_unlinked()
            })
        })
    };
    keys.iter()
        .map(|key| read(key).expect("the node is read"))
        .collect()
}

/// The keys of the flat records that the data column holds under the Merk
/// as a transaction with no write reads them.
fn records_beside_the_tree(world: &World<'_>) -> Vec<Vec<u8>> {
    let reader = world.begin();
    let mut cursor = reader.txn.cursor(unit());
    scan(&mut cursor, false)
        .into_iter()
        .map(|(key, _)| key)
        .collect()
}

/// Checks the committed state: every read against the model, and that
/// the tree pages hold the nodes of the model but for `unlinked`, with no
/// cell that nothing reaches.
fn check_committed(world: &World<'_>, unlinked: &BTreeSet<Vec<u8>>) {
    let reader = world.begin();
    world.check(&reader);
    let keys = world.db.check_trees(world.versions, world.latest());
    let mut tree: Vec<Vec<u8>> = (world.model.records.iter())
        .filter(|((at, key), value)| {
            *at == unit() && matches!(value, Val::Node(_)) && !unlinked.contains(key)
        })
        .map(|((_, key), _)| key.clone())
        .collect();
    tree.sort();
    assert_eq!(keys.get(&subtree()), Some(&tree), "the nodes of the tree");
    let beside: Vec<Vec<u8>> = unlinked.iter().cloned().collect();
    assert_eq!(records_beside_the_tree(world), beside);
}

/// A storage batch keeps a put of a node over a later delete of it inside
/// one operation. Such a batch reaches the transaction as a change set
/// that writes a node its root does not reach. The transaction keeps the
/// node as a record of its key: it is read by key and under a cursor in
/// every state of a transaction, survives a commit, has no value for a
/// write to keep, gives way to a node that is linked under its key, and
/// goes with a delete of its key and with a clear of its subtree.
#[test]
fn a_node_that_its_tree_does_not_reach_is_a_record_of_its_key() {
    let (db, versions) = Db::new(128);
    let mut world = World::new(&db, &versions);
    world.edit_outside(
        MERK,
        |items| {
            for n in 0..14 {
                items.insert(key(n), vec![n; 20 + usize::from(n) * 3]);
            }
        },
        &[],
    );
    world.check_committed();
    let (rewritten, kept, made) = (key(3), key(8), b"loose".to_vec());
    let stray: BTreeSet<Vec<u8>> = [&rewritten, &kept, &made].into_iter().cloned().collect();
    let names: Vec<&[u8]> = vec![&rewritten, &kept, &made, b"ka", b"absent"];

    // One operation whose first commit rewrote two nodes and wrote a new
    // one, and whose second removed all three: the puts stand, and the
    // root that is stated reaches none of them.
    let the_batch = |world: &World<'_>, tx: &Tx<'_>| {
        let before = view(world, tx);
        let mut merk = change(world, tx, &BTreeSet::new(), |items| {
            items.remove(&rewritten);
            items.remove(&kept);
            items.insert(b"kzz".to_vec(), b"new".to_vec());
        });
        assert_eq!(merk.removed, [rewritten.clone(), kept.clone()]);
        merk.removed.clear();
        let linked = merk.nodes.len();
        let stale = NodeRec {
            value: b"rewritten before it was removed".to_vec(),
            ..node_of(&before, &rewritten)
        };
        // A record names its children by key, and they need not be there.
        let loose = NodeRec {
            value: vec![9; 300],
            feature: vec![3, 1],
            value_hash: [1; 32],
            kv_hash: [2; 32],
            left: Some(LinkRec {
                key: b"nowhere".to_vec(),
                hash: [3; 32],
                heights: (1, 2),
                aggregate: vec![4, 5],
            }),
            right: None,
        };
        merk.nodes.push((rewritten.clone(), stale, true));
        merk.nodes
            .push((kept.clone(), node_of(&before, &kept), false));
        merk.nodes.push((made.clone(), loose, true));
        (batch_of(merk), linked)
    };

    let tx = world.begin();
    let mark = tx.txn.mark();
    let (batch, linked) = the_batch(&world, &tx);
    let applied = world.apply(&tx, &batch).expect("the batch is applied");
    // The nodes of the tree have their cells, and the three have none.
    assert_eq!(applied.nodes.len(), linked);
    assert_eq!(applied.unlinked, [linked, linked + 1, linked + 2]);
    let as_left = [Some(true), Some(true), Some(true), Some(false), None];
    assert_eq!(shown(&tx, &names), as_left);
    world.check(&tx);

    // A rollback to a mark takes them out, and the same batch brings them
    // back.
    assert!(tx.txn.rewind(mark));
    tx.forget();
    world.check(&tx);
    assert_eq!(
        shown(&tx, &names),
        [Some(false), Some(false), None, Some(false), None]
    );
    let (batch, _) = the_batch(&world, &tx);
    world.apply(&tx, &batch).expect("the batch is applied");
    world.check(&tx);

    // A commit of another transaction that meets none of its keys has the
    // frames made again over the new version (WT7a).
    let rebuilds = tx.txn.stats().rebuilds;
    world.edit_outside(
        2,
        |items| drop(items.insert(b"beside".to_vec(), b"v".to_vec())),
        &[&tx],
    );
    world.check(&tx);
    assert!(tx.txn.stats().rebuilds > rebuilds);
    assert_eq!(shown(&tx, &names), as_left);
    assert!(matches!(world.commit(tx, &[]), Outcome::Committed(_)));
    check_committed(&world, &stray);
    let reader = world.begin();
    assert_eq!(shown(&reader, &names), as_left);

    // One change set links nodes under the keys of two records and deletes
    // the third by its key. A record is no node: a node that is linked
    // under its key states its value, and one that keeps a value is
    // refused.
    let relink = |world: &World<'_>, tx: &Tx<'_>, keeps: bool| {
        let mut relink = change(world, tx, &stray, |items| {
            let value = node_of(&view(world, tx), &kept).value;
            items.insert(kept.clone(), value);
            items.insert(made.clone(), b"linked now".to_vec());
        });
        for node in &mut relink.nodes {
            node.2 &= !(keeps && node.0 == kept);
        }
        relink.removed.push(rewritten.clone());
        batch_of(relink)
    };
    let no_value = |applied: Result<Applied, TxnError>| {
        assert!(
            matches!(&applied, Err(TxnError::Batch(BatchError::NoValue { subtree: at })) if *at == subtree()),
            "{applied:?}"
        );
    };

    // A transaction that a commit has overlapped serves its records by
    // key (WT7b), and reads the committed records beside them as before.
    let overlapped = world.begin();
    world.write(&overlapped, vec![put(aux(), b"mine", b"1")]);
    let outside = OwnedBatch {
        records: vec![put(aux(), b"mine", b"2")],
        ..OwnedBatch::default()
    };
    world.write_outside(&outside, &[&overlapped]);
    world.check(&overlapped);
    assert!(overlapped.txn.stats().overlapped > 0);
    assert_eq!(shown(&overlapped, &names), as_left);
    no_value(world.apply(&overlapped, &relink(&world, &overlapped, true)));
    world.check(&overlapped);
    let taken = world.apply(&overlapped, &relink(&world, &overlapped, false));
    taken.expect("the batch is taken by key");
    world.check(&overlapped);
    assert!(matches!(world.commit(overlapped, &[]), Outcome::Conflict));
    check_committed(&world, &stray);

    let tx = world.begin();
    no_value(world.apply(&tx, &relink(&world, &tx, true)));
    world.check(&tx);
    assert_eq!(shown(&tx, &names), as_left);
    let applied = world.apply(&tx, &relink(&world, &tx, false));
    assert!(applied.expect("the batch is applied").unlinked.is_empty());
    world.check(&tx);
    let linked = [None, Some(false), Some(false), Some(false), None];
    assert_eq!(shown(&tx, &names), linked);
    assert!(matches!(world.commit(tx, &[]), Outcome::Committed(_)));
    check_committed(&world, &BTreeSet::new());

    // Under a root that is kept, a node with a cell stays in its tree, and
    // a new node that no node links is a record. A delete of its key takes
    // it, with no node of the tree touched.
    let tx = world.begin();
    let before = view(&world, &tx);
    let alone = NodeRec {
        value: b"alone".to_vec(),
        left: None,
        right: None,
        ..node_of(&before, b"ka")
    };
    let rewrite = OwnedMerk {
        nodes: vec![
            (b"ka".to_vec(), node_of(&before, b"ka"), false),
            (b"alone".to_vec(), alone, true),
        ],
        ..change(&world, &tx, &BTreeSet::new(), |_| ())
    };
    let rewrite = OwnedMerk {
        root: None,
        ..rewrite
    };
    let applied = (world.apply(&tx, &batch_of(rewrite))).expect("the batch is applied");
    assert_eq!((applied.nodes.len(), &applied.unlinked[..]), (1, &[1][..]));
    world.check(&tx);
    assert_eq!(shown(&tx, &[b"alone", b"ka"]), [Some(true), Some(false)]);
    let removal = OwnedMerk {
        nodes: Vec::new(),
        removed: vec![b"alone".to_vec()],
        ..change(&world, &tx, &BTreeSet::new(), |_| ())
    };
    let removal = OwnedMerk {
        root: None,
        ..removal
    };
    // While the Merk holds the record, a read that finds no node reads
    // the flat keyspace for one under its key.
    let read = reads();
    assert_eq!(shown(&tx, &[b"absent"]), [None]);
    assert!(reads() > read);
    (world.apply(&tx, &batch_of(removal))).expect("the batch is applied");
    // The Merk holds no record any more. It is asked once more whether it
    // does, and a read that finds no node reads the tree alone after that.
    let (asked, read) = (lookups(), reads());
    for _ in 0..3 {
        assert_eq!(shown(&tx, &[b"alone", b"absent"]), [None, None]);
    }
    assert_eq!((lookups(), reads()), (asked + 1, read));
    world.check(&tx);
    assert_eq!(shown(&tx, &[b"alone"]), [None]);

    // A record follows its subtree: a clear takes it with the nodes, and
    // the Merk is written again with neither.
    let alone = NodeRec {
        value: b"cleared with its subtree".to_vec(),
        left: None,
        right: None,
        ..node_of(&before, b"ka")
    };
    let again = OwnedMerk {
        nodes: vec![(b"alone".to_vec(), alone, true)],
        root: None,
        ..change(&world, &tx, &BTreeSet::new(), |_| ())
    };
    (world.apply(&tx, &batch_of(again))).expect("the batch is applied");
    assert!(matches!(world.commit(tx, &[]), Outcome::Committed(_)));
    let only: BTreeSet<Vec<u8>> = [b"alone".to_vec()].into();
    check_committed(&world, &only);
    let tx = world.begin();
    let clear = OwnedBatch {
        subtrees: vec![OwnedSubtree::Clear(subtree())],
        ..OwnedBatch::default()
    };
    world.apply(&tx, &clear).expect("the subtree is cleared");
    world.check(&tx);
    assert_eq!(shown(&tx, &[b"alone", b"ka"]), [None, None]);
    world.edit(&tx, MERK, |items| {
        drop(items.insert(b"alone".to_vec(), b"a node".to_vec()))
    });
    world.check(&tx);
    assert_eq!(shown(&tx, &[b"alone"]), [Some(false)]);
    assert!(matches!(world.commit(tx, &[]), Outcome::Committed(_)));
    check_committed(&world, &BTreeSet::new());
    assert_eq!(db.private_ids(), 0);
}

/// A node that the transaction left out of its tree is its own node
/// still: a later write of it that keeps its value keeps the value of the
/// record the transaction left, whether that write leaves the node out of
/// its tree again or links it. One of the two nodes took its value from
/// the cell it had, and the other had it stated. It holds where every
/// write is laid out as it is made, where the write that left the records
/// was kept in the write set beside another scope and laid out when it
/// merged, where the later write is, and in frames that were made again.
#[test]
fn a_node_the_transaction_left_unlinked_keeps_its_value() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Beside {
        Never,
        Leaving,
        Again,
    }
    let (db, versions) = Db::new(128);
    let mut world = World::new(&db, &versions);
    world.edit_outside(
        MERK,
        |items| {
            for n in 0..14 {
                items.insert(key(n), vec![n; 20 + usize::from(n) * 3]);
            }
        },
        &[],
    );
    let (from_cell, stated) = (key(3), key(8));
    let stray: BTreeSet<Vec<u8>> = [&from_cell, &stated].into_iter().cloned().collect();
    let names: Vec<&[u8]> = vec![&from_cell, &stated];
    // Applies `batch` while another scope of the transaction is open, so
    // that its writes are kept in the write set, or with none.
    fn apply<'s>(world: &World<'s>, tx: &Tx<'s>, beside: bool, batch: &OwnedBatch) -> Applied {
        let idle = beside.then(|| tx.txn.scope().expect("a scope"));
        let applied = world.apply(tx, batch);
        drop(idle);
        applied.expect("the batch is applied")
    }

    for (round, beside) in [Beside::Never, Beside::Leaving, Beside::Again]
        .into_iter()
        .enumerate()
    {
        let tx = world.begin();
        let before = view(&world, &tx);
        let mut leaving = change(&world, &tx, &BTreeSet::new(), |items| {
            items.remove(&from_cell);
            items.remove(&stated);
        });
        leaving.removed.clear();
        let linked = leaving.nodes.len();
        leaving
            .nodes
            .push((from_cell.clone(), node_of(&before, &from_cell), false));
        let other = NodeRec {
            value: format!("stated by the transaction in round {round}").into_bytes(),
            ..node_of(&before, &stated)
        };
        leaving.nodes.push((stated.clone(), other.clone(), true));
        let applied = apply(&world, &tx, beside == Beside::Leaving, &batch_of(leaving));
        match beside {
            Beside::Leaving => assert_eq!(applied, Applied::default()),
            _ => assert_eq!(applied.unlinked, [linked, linked + 1]),
        }
        world.check(&tx);
        assert_eq!(shown(&tx, &names), [Some(true), Some(true)]);

        // Both are written again, out of the tree and with other hashes,
        // and keep their values.
        let now = view(&world, &tx);
        let rehashed = |key: &Vec<u8>| {
            let node = NodeRec {
                kv_hash: [0x77; 32],
                ..node_of(&now, key)
            };
            (key.clone(), node, false)
        };
        let again = OwnedMerk {
            nodes: vec![rehashed(&from_cell), rehashed(&stated)],
            ..change(&world, &tx, &stray, |_| ())
        };
        apply(&world, &tx, beside == Beside::Again, &batch_of(again));
        world.check(&tx);
        assert_eq!(shown(&tx, &names), [Some(true), Some(true)]);
        let kept = view(&world, &tx);
        assert_eq!(
            node_of(&kept, &from_cell).value,
            node_of(&before, &from_cell).value
        );
        assert_eq!(node_of(&kept, &stated).value, other.value);
        assert_eq!(node_of(&kept, &stated).kv_hash, [0x77; 32]);

        // A commit of another transaction that meets none of its keys has
        // the frames made again (WT7a), with the same records.
        let rebuilds = tx.txn.stats().rebuilds;
        world.edit_outside(
            2,
            |items| drop(items.insert(vec![b'b', round as u8], b"v".to_vec())),
            &[&tx],
        );
        world.check(&tx);
        assert!(tx.txn.stats().rebuilds > rebuilds);

        // And both are linked again with their values kept.
        let mut relink = change(&world, &tx, &stray, |items| {
            for key in [&from_cell, &stated] {
                items.insert(key.clone(), node_of(&kept, key).value);
            }
        });
        for node in &mut relink.nodes {
            node.2 &= !stray.contains(&node.0);
        }
        assert!(relink.nodes.iter().filter(|node| !node.2).count() >= 2);
        let applied = apply(&world, &tx, false, &batch_of(relink));
        assert!(applied.unlinked.is_empty());
        world.check(&tx);
        assert_eq!(shown(&tx, &names), [Some(false), Some(false)]);
        assert!(matches!(world.commit(tx, &[]), Outcome::Committed(_)));
        check_committed(&world, &BTreeSet::new());
        let reader = world.begin();
        let committed = view(&world, &reader);
        assert_eq!(node_of(&committed, &stated).value, other.value);
    }
    assert_eq!(db.private_ids(), 0);
}

/// An enter of a subtree that is absent, where it finds the subtree
/// entered, leaves the subtree what it holds: the frames go on reading its
/// unlinked records, the committed one and the one the transaction left
/// itself, and a later write keeps the value of the transaction's own.
#[test]
fn an_enter_that_finds_its_subtree_entered_keeps_its_unlinked_records() {
    let (db, versions) = Db::new(96);
    let mut world = World::new(&db, &versions);
    world.edit_outside(
        MERK,
        |items| {
            for n in 0..6 {
                items.insert(key(n), vec![n; 24]);
            }
        },
        &[],
    );
    // A new node under `name` that no node links, under the root as it is.
    let alone = |world: &World<'_>, tx: &Tx<'_>, name: &[u8], stray: &BTreeSet<Vec<u8>>| {
        let node = NodeRec {
            value: name.to_vec(),
            left: None,
            right: None,
            ..node_of(&view(world, tx), b"ka")
        };
        batch_of(OwnedMerk {
            nodes: vec![(name.to_vec(), node, true)],
            root: None,
            ..change(world, tx, stray, |_| ())
        })
    };
    let mut stray = BTreeSet::new();
    let tx = world.begin();
    let leave = alone(&world, &tx, b"alone", &stray);
    world.apply(&tx, &leave).expect("the batch is applied");
    assert!(matches!(world.commit(tx, &[]), Outcome::Committed(_)));
    stray.insert(b"alone".to_vec());
    check_committed(&world, &stray);

    // The frames of a transaction know that the Merk holds a record, and
    // the transaction leaves one of its own.
    let tx = world.begin();
    let leave = alone(&world, &tx, b"mine", &stray);
    world.apply(&tx, &leave).expect("the batch is applied");
    stray.insert(b"mine".to_vec());
    let names: [&[u8]; 3] = [b"alone", b"mine", b"absent"];
    let held = [Some(true), Some(true), None];
    assert_eq!(shown(&tx, &names), held);
    let found = OwnedBatch {
        subtrees: vec![OwnedSubtree::EnterIfAbsent(subtree(), None)],
        records: vec![put(aux(), b"beside", b"1")],
        ..OwnedBatch::default()
    };
    world
        .apply(&tx, &found)
        .expect("the subtree is found entered");
    world.check(&tx);
    assert_eq!(shown(&tx, &names), held);
    // The record the transaction left has its value for a write to keep.
    let rehashed = NodeRec {
        kv_hash: [0x55; 32],
        ..node_of(&view(&world, &tx), b"mine")
    };
    let again = OwnedMerk {
        nodes: vec![(b"mine".to_vec(), rehashed, false)],
        root: None,
        ..change(&world, &tx, &stray, |_| ())
    };
    let applied = world.apply(&tx, &batch_of(again));
    assert_eq!(applied.expect("the value is kept").unlinked, [0]);
    world.check(&tx);
    assert_eq!(shown(&tx, &names), held);
    let kept = node_of(&view(&world, &tx), b"mine");
    assert_eq!((&kept.value[..], kept.kv_hash), (&b"mine"[..], [0x55; 32]));
    assert!(matches!(world.commit(tx, &[]), Outcome::Committed(_)));
    check_committed(&world, &stray);
    assert_eq!(db.private_ids(), 0);
}

/// One batch takes every node of a Merk out of its tree: it writes each
/// node with its value kept and states that the Merk has no root. The
/// tree is then empty, with no cell left in its pages, and every node is
/// a record of its key, read by key and in key order as before.
#[test]
fn a_batch_that_states_no_root_leaves_every_node_it_writes_a_record() {
    let (db, versions) = Db::new(128);
    let mut world = World::new(&db, &versions);
    let all: BTreeSet<Vec<u8>> = (0..14).map(key).collect();
    world.edit_outside(
        MERK,
        |items| {
            for n in 0..14 {
                items.insert(key(n), vec![n; 20 + usize::from(n) * 3]);
            }
        },
        &[],
    );
    let tx = world.begin();
    let before = view(&world, &tx);
    let kept = |key: &Vec<u8>| (key.clone(), node_of(&before, key), false);
    let whole = OwnedMerk {
        nodes: all.iter().map(kept).collect(),
        root: Some(None),
        ..change(&world, &tx, &BTreeSet::new(), |_| ())
    };
    let applied = (world.apply(&tx, &batch_of(whole))).expect("the batch is applied");
    assert!(applied.nodes.is_empty());
    assert_eq!(applied.unlinked, (0..all.len()).collect::<Vec<_>>());
    world.check(&tx);
    let names: Vec<&[u8]> = all.iter().map(Vec::as_slice).collect();
    assert_eq!(shown(&tx, &names), vec![Some(true); all.len()]);
    assert_eq!(view(&world, &tx), before);
    assert!(matches!(world.commit(tx, &[]), Outcome::Committed(_)));

    let reader = world.begin();
    world.check(&reader);
    assert_eq!(shown(&reader, &names), vec![Some(true); all.len()]);
    let keys = world.db.check_trees(world.versions, world.latest());
    assert_eq!(keys.get(&subtree()), None, "the tree has no node");
    let beside: Vec<Vec<u8>> = all.iter().cloned().collect();
    assert_eq!(records_beside_the_tree(&world), beside);
    assert_eq!(db.private_ids(), 0);
}

/// The record of the one node of a Merk that holds `value` under `key`.
fn lone(key: &[u8], value: &[u8]) -> NodeRec {
    let items = BTreeMap::from([(key.to_vec(), value.to_vec())]);
    let (_, mut nodes) = records(&items);
    nodes.remove(key).expect("the node")
}

/// The change set of a writer that holds the Merk as one with no node,
/// over a store that holds nodes of it: it puts the node `key` with no
/// child and states it as the root. It writes no other node and deletes
/// none.
fn over_no_node(world: &World<'_>, tx: &Tx<'_>, key: &[u8], value: &[u8]) -> OwnedMerk {
    OwnedMerk {
        nodes: vec![(key.to_vec(), lone(key, value), true)],
        removed: Vec::new(),
        root: Some(Some(key.to_vec())),
        ..change(world, tx, &BTreeSet::new(), |_| ())
    }
}

/// A writer that holds a Merk as one with no node, over a store that
/// holds nodes of it, commits a change set that puts one node and states
/// it as the root. It writes no other node and deletes none, so no link
/// leads to the nodes that were the tree. Each of them is kept as a
/// record of its key, the node as its cell held it: the transaction and
/// every reader after its commit read each key as an engine with one
/// record for a key does, by key and under a cursor, and the tree pages
/// hold the new root and no cell that nothing reaches. The next such
/// change set leaves the root of the one before. A node that is put
/// under the key of such a record takes its place, a delete of the key
/// takes the record, and a rollback leaves the nodes in their tree.
#[test]
fn a_node_that_a_change_set_leaves_with_no_link_is_a_record_of_its_key() {
    let (db, versions) = Db::new(128);
    let mut world = World::new(&db, &versions);
    world.edit_outside(
        MERK,
        |items| {
            for n in 0..14 {
                items.insert(key(n), vec![n; 20 + usize::from(n) * 3]);
            }
        },
        &[],
    );
    world.check_committed();
    let was: BTreeSet<Vec<u8>> = (0..14).map(key).collect();
    let names: Vec<&[u8]> = was.iter().map(Vec::as_slice).collect();
    let committed = |outcome: Outcome| matches!(outcome, Outcome::Committed(_));

    // In a transaction that is rolled back.
    let tx = world.begin();
    let first = over_no_node(&world, &tx, b"first", &[1; 30]);
    let applied = (world.apply(&tx, &batch_of(first))).expect("the change set is applied");
    assert_eq!((applied.nodes.len(), applied.unlinked.len()), (1, 0));
    world.check(&tx);
    assert_eq!(shown(&tx, &names), vec![Some(true); 14]);
    assert_eq!(shown(&tx, &[b"first"]), [Some(false)]);
    tx.txn.rollback().expect("no scope is open");
    tx.forget();
    world.check_committed();

    // In one that commits.
    let tx = world.begin();
    let first = over_no_node(&world, &tx, b"first", &[1; 30]);
    (world.apply(&tx, &batch_of(first))).expect("the change set is applied");
    world.check(&tx);
    assert!(committed(world.commit(tx, &[])));
    let mut left = was.clone();
    check_committed(&world, &left);
    let reader = world.begin();
    assert_eq!(shown(&reader, &names), vec![Some(true); 14]);
    drop(reader);

    // The next one leaves the root of the one before.
    let tx = world.begin();
    let second = over_no_node(&world, &tx, b"second", &[2; 40]);
    (world.apply(&tx, &batch_of(second))).expect("the change set is applied");
    world.check(&tx);
    assert_eq!(
        shown(&tx, &[b"first", b"second"]),
        [Some(true), Some(false)]
    );
    assert!(committed(world.commit(tx, &[])));
    left.insert(b"first".to_vec());
    check_committed(&world, &left);

    // A node under the key of a record takes its place.
    let again = key(3);
    let tx = world.begin();
    let third = over_no_node(&world, &tx, &again, b"another value");
    (world.apply(&tx, &batch_of(third))).expect("the change set is applied");
    world.check(&tx);
    assert_eq!(shown(&tx, &[&again, b"second"]), [Some(false), Some(true)]);
    assert!(committed(world.commit(tx, &[])));
    left.remove(&again);
    left.insert(b"second".to_vec());
    check_committed(&world, &left);

    // A delete of a key takes the record that it holds, and a delete of
    // the root leaves the Merk with no node and with its records.
    let gone = key(5);
    let tx = world.begin();
    let deletes = OwnedMerk {
        nodes: Vec::new(),
        removed: vec![gone.clone(), again.clone()],
        root: Some(None),
        ..change(&world, &tx, &BTreeSet::new(), |_| ())
    };
    (world.apply(&tx, &batch_of(deletes))).expect("the deletes are applied");
    world.check(&tx);
    assert_eq!(shown(&tx, &[&gone, &again]), [None, None]);
    assert!(committed(world.commit(tx, &[])));
    left.remove(&gone);
    let reader = world.begin();
    world.check(&reader);
    drop(reader);
    let keys = world.db.check_trees(world.versions, world.latest());
    assert_eq!(keys.get(&subtree()), None, "the tree has no node");
    let beside: Vec<Vec<u8>> = left.iter().cloned().collect();
    assert_eq!(records_beside_the_tree(&world), beside);
    assert_eq!(db.private_ids(), 0);
}

/// A rollback to a savepoint, and of an undo scope, takes back a write
/// that left nodes: the pages of the transaction are made again of the
/// writes that stand. A node that only the write taken back left is a
/// node of its tree again, and a node that a write which stands left is
/// the record it was. The transaction reads each stage as an engine with
/// one record for a key does, and so does every reader after its commit.
#[test]
fn a_rollback_takes_back_the_write_that_left_a_node_and_no_other() {
    fn leave<'s>(world: &World<'s>, tx: &Tx<'s>, key: &[u8], value: &[u8]) {
        let merk = over_no_node(world, tx, key, value);
        (world.apply(tx, &batch_of(merk))).expect("the change set is applied");
        world.check(tx);
    }
    let back = |tx: &Tx<'_>, writes: usize| tx.model.borrow_mut().writes.truncate(writes);

    let (db, versions) = Db::new(128);
    let mut world = World::new(&db, &versions);
    world.edit_outside(
        MERK,
        |items| {
            for n in 0..14 {
                items.insert(key(n), vec![n; 20 + usize::from(n) * 3]);
            }
        },
        &[],
    );
    world.check_committed();
    let was: BTreeSet<Vec<u8>> = (0..14).map(key).collect();
    let names: Vec<&[u8]> = was.iter().map(Vec::as_slice).collect();

    let tx = world.begin();
    // The only write is taken back: the nodes are in their tree again.
    tx.txn.set_savepoint().expect("no scope is open");
    leave(&world, &tx, b"first", &[1; 30]);
    assert_eq!(shown(&tx, &names), vec![Some(true); 14]);
    tx.txn.rollback_to_savepoint().expect("a savepoint is set");
    back(&tx, 0);
    world.check(&tx);
    assert_eq!(shown(&tx, &names), vec![Some(false); 14]);
    assert_eq!(shown(&tx, &[b"first"]), [None]);

    // A write that left the tree stands, and one that left its root is
    // taken back: by a savepoint, then by an undo scope.
    leave(&world, &tx, b"first", &[1; 30]);
    let stands = tx.model.borrow().writes.len();
    for by_scope in [false, true] {
        if by_scope {
            tx.txn.begin_undo_scope().expect("a scope is opened");
        } else {
            tx.txn.set_savepoint().expect("no scope is open");
        }
        leave(&world, &tx, b"second", &[2; 40]);
        assert_eq!(
            shown(&tx, &[b"first", b"second"]),
            [Some(true), Some(false)],
            "by a scope: {by_scope}"
        );
        if by_scope {
            tx.txn.rollback_undo_scope().expect("a scope is open");
        } else {
            tx.txn.rollback_to_savepoint().expect("a savepoint is set");
        }
        back(&tx, stands);
        world.check(&tx);
        assert_eq!(
            shown(&tx, &[b"first", b"second"]),
            [Some(false), None],
            "by a scope: {by_scope}"
        );
        assert_eq!(
            shown(&tx, &names),
            vec![Some(true); 14],
            "by a scope: {by_scope}"
        );
    }
    assert!(matches!(world.commit(tx, &[]), Outcome::Committed(_)));
    check_committed(&world, &was);
    assert_eq!(db.private_ids(), 0);
}

/// A transaction that a commit outside has met serves its records by
/// key, with no pages of its own, until it is rolled back: its commit is
/// a conflict (CF2). What its trees reach is found where its writes are
/// laid out, so it knows of no node that a write of it left. It reads
/// each such node as the committed tree has it, by key and under the
/// cursor of the Merk: a node of the tree, with the bytes that the
/// record had while the pages stood.
#[test]
fn a_transaction_that_a_commit_met_reads_the_nodes_its_write_left_as_the_committed_tree_has_them() {
    let (db, versions) = Db::new(128);
    let mut world = World::new(&db, &versions);
    world.edit_outside(
        MERK,
        |items| {
            for n in 0..14 {
                items.insert(key(n), vec![n; 20 + usize::from(n) * 3]);
            }
        },
        &[],
    );
    world.check_committed();
    let was: BTreeSet<Vec<u8>> = (0..14).map(key).collect();
    let names: Vec<&[u8]> = was.iter().map(Vec::as_slice).collect();

    let tx = world.begin();
    world.write(&tx, vec![put(aux(), b"met", b"1")]);
    let first = over_no_node(&world, &tx, b"first", &[1; 30]);
    (world.apply(&tx, &batch_of(first))).expect("the change set is applied");
    world.check(&tx);
    assert_eq!(shown(&tx, &names), vec![Some(true); 14]);
    assert_eq!(shown(&tx, &[b"first"]), [Some(false)]);
    // A commit outside meets the write: no frames from here on.
    let met = OwnedBatch {
        records: vec![put(aux(), b"met", b"other")],
        ..OwnedBatch::default()
    };
    world.write_outside(&met, &[&tx]);
    // Whether the node is an unlinked record, and whether it has a cell.
    let read = |key: &[u8]| {
        let read = (tx.txn).node(subtree(), key, |view| {
            view.map(|view| (view.is_unlinked(), view.handle().is_some()))
        });
        read.expect("the node is read")
    };
    for name in &names {
        assert_eq!(read(name), Some((false, true)), "{name:?}");
    }
    // Its own node is of its write set, and has no cell.
    assert_eq!(read(b"first"), Some((false, false)));
    let mut cursor = tx.txn.merk_cursor(subtree()).expect("a cursor");
    let mut walked = Vec::new();
    cursor.seek_to_first().expect("a seek");
    while let Some(key) = cursor.key().map(<[u8]>::to_vec) {
        let unlinked = cursor.node(|view| view.map(|view| view.is_unlinked()));
        walked.push((key, unlinked.expect("a read")));
        cursor.next().expect("a step");
    }
    drop(cursor);
    let mut all: Vec<(Vec<u8>, Option<bool>)> = vec![(b"first".to_vec(), Some(false))];
    all.extend(was.iter().map(|key| (key.clone(), Some(false))));
    assert_eq!(walked, all);
    // Every read is the model's: one record for a key.
    world.check(&tx);
    assert_eq!(tx.txn.stats().rebuilds, 0, "no pages were made again");
    assert_eq!(world.commit(tx, &[]), Outcome::Conflict);
    world.check_committed();
}

/// A batch that hands a Merk over whole lays that load out before the
/// change sets of its other Merks are resolved. A node that one of those
/// leaves and that hosts a Merk is then refused after the load made its
/// pages: the pages of the transaction are of no use and are made again
/// of its writes, without the batch (WT3). The transaction reads what it
/// read before, takes its next batch and commits, and nothing of the
/// refused batch is read after the commit.
#[test]
fn a_left_host_in_a_batch_with_a_load_is_refused_and_the_pages_are_made_again() {
    use super::{
        load::{items, whole},
        store::Rng,
        subtrees::{planted, OUTER},
    };
    const LOADED: u8 = 2;

    let committed = |outcome: Outcome| matches!(outcome, Outcome::Committed(_));
    let (db, versions) = Db::new(256);
    let mut world = World::new(&db, &versions);
    let tx = world.begin();
    planted(&world, &tx);
    assert!(committed(world.commit(tx, &[])));

    let tx = world.begin();
    world.write(&tx, vec![put(aux(), b"before", b"1")]);
    world.check(&tx);
    let mut rng = Rng::new(31);
    let loaded = items(&mut rng, b'w', 60, 3);
    let lone_root = OwnedMerk {
        nodes: vec![(b"new".to_vec(), lone(b"new", &[9; 30]), true)],
        removed: Vec::new(),
        root: Some(Some(b"new".to_vec())),
        ..world.merk(&tx, OUTER, |_| ())
    };
    let batch = super::load::batch_of(vec![whole(LOADED, &loaded), lone_root]);
    let rebuilds = tx.txn.stats().rebuilds;
    let scope = tx.txn.scope().expect("a scope");
    let refused = batch.loading(&[model::subtree(LOADED)], |batch| scope.apply(batch));
    scope.merge();
    let refused = refused.expect_err("a node that hosts a Merk is left");
    let host = model::subtree(OUTER);
    assert!(
        matches!(
            refused,
            TxnError::Batch(BatchError::HostUnlinked { subtree }) if subtree == host
        ),
        "{refused}"
    );
    // The pages held the load: they are made again, and every read is as
    // it was before the batch.
    world.check(&tx);
    assert_eq!(tx.txn.stats().rebuilds, rebuilds + 1);
    let one = loaded.keys().next().expect("an item of the load");
    let none = (tx.txn).node(model::subtree(LOADED), one, |view| view.is_some());
    assert!(!none.expect("a read"), "no node of the load is read");
    // The transaction goes on, and commits.
    world.write(&tx, vec![put(aux(), b"after", b"2")]);
    world.check(&tx);
    assert!(committed(world.commit(tx, &[])));
    world.check_committed();
    let reader = world.begin();
    let none = (reader.txn).node(model::subtree(LOADED), one, |view| view.is_some());
    assert!(!none.expect("a read"));
}

/// A node that hosts a Merk is not left with no link to it: a record
/// hosts nothing, so the change set is refused
/// ([`BatchError::HostUnlinked`]), as one that writes such a node where
/// its tree does not reach it. It is refused before anything of its
/// batch is written, and the transaction goes on: what it wrote before
/// stands, its next batch is taken, and it commits. So it is where the
/// host and the Merk it hosts are committed, and where the transaction
/// made them itself. A batch that also hands a Merk over whole is
/// refused after that load
/// (`a_left_host_in_a_batch_with_a_load_is_refused_and_the_pages_are_made_again`).
#[test]
fn a_change_set_that_leaves_a_node_which_hosts_a_merk_is_refused_and_writes_nothing() {
    use super::subtrees::{inner_batch, planted, OUTER};

    let committed = |outcome: Outcome| matches!(outcome, Outcome::Committed(_));
    for in_one in [false, true] {
        let (db, versions) = Db::new(128);
        let mut world = World::new(&db, &versions);
        let mut tx = world.begin();
        planted(&world, &tx);
        if !in_one {
            assert!(committed(world.commit(tx, &[])), "in one: {in_one}");
            tx = world.begin();
        }
        world.check(&tx);
        // A root of its own over the Merk of the host: its three nodes
        // are left, the host among them.
        let lone_root = OwnedMerk {
            nodes: vec![(b"new".to_vec(), lone(b"new", &[9; 30]), true)],
            removed: Vec::new(),
            root: Some(Some(b"new".to_vec())),
            ..world.merk(&tx, OUTER, |_| ())
        };
        let refused = world.apply(&tx, &batch_of(lone_root));
        let refused = refused.expect_err("a node that hosts a Merk is left");
        let host = model::subtree(OUTER);
        assert!(
            matches!(
                refused,
                TxnError::Batch(BatchError::HostUnlinked { subtree }) if subtree == host
            ),
            "in one: {in_one}: {refused}"
        );
        // Nothing of the batch is written: every read is as it was.
        world.check(&tx);
        let nodes: Vec<Option<bool>> = [&b"host"[..], b"left", b"right", b"new"]
            .iter()
            .map(|key| {
                let read = tx
                    .txn
                    .node(host, key, |view| view.map(|view| view.is_unlinked()));
                read.expect("a read")
            })
            .collect();
        assert_eq!(
            nodes,
            [Some(false), Some(false), Some(false), None],
            "in one: {in_one}"
        );
        // And the transaction goes on.
        let more = inner_batch(&world, &tx, |items| {
            items.insert(b"three".to_vec(), vec![5; 20]);
        });
        world.apply(&tx, &more).expect("a batch after the refusal");
        world.check(&tx);
        assert!(committed(world.commit(tx, &[])), "in one: {in_one}");
        world.check_committed();
        assert_eq!(db.private_ids(), 0);
    }
}

/// One batch leaves nodes of two Merks: the writer of each held its Merk
/// as one with no node. The nodes that are left are records of their keys
/// in their own Merk. A cursor over one of the Merks finds them among its
/// nodes at every seek, from either end, and none of the other Merk, also
/// where it is sent past the last key of its Merk or before the first. So
/// it is in the transaction, with a node of its own before the records of
/// one Merk and after those of the other, and for a reader after its
/// commit.
#[test]
fn a_batch_that_leaves_nodes_of_two_merks_shows_each_merk_its_own() {
    const OTHER: u8 = 2;

    fn lone_root<'s>(world: &World<'s>, tx: &Tx<'s>, name: u8, key: &[u8]) -> OwnedMerk {
        OwnedMerk {
            nodes: vec![(key.to_vec(), lone(key, &[name; 30]), true)],
            removed: Vec::new(),
            root: Some(Some(key.to_vec())),
            ..world.merk(tx, name, |_| ())
        }
    }

    /// Every seek of a cursor over the Merk `name` against `keys`, the
    /// keys it holds: at each key, behind each, before all and after all.
    fn seeks(tx: &Tx<'_>, name: u8, keys: &BTreeSet<Vec<u8>>) {
        let mut cursor = (tx.txn.merk_cursor(model::subtree(name))).expect("a cursor");
        let mut sought: Vec<Vec<u8>> = keys.iter().cloned().collect();
        for key in keys {
            let mut behind = key.clone();
            behind.push(0);
            sought.push(behind);
        }
        sought.extend([b"0".to_vec(), b"b".to_vec(), b"kg".to_vec(), vec![0xff; 4]]);
        for key in &sought {
            cursor.seek(key).expect("a seek");
            let at = keys.range::<Vec<u8>, _>(key..).next();
            assert_eq!(
                cursor.key(),
                at.map(Vec::as_slice),
                "from {key:?} in {name}"
            );
            cursor.seek_for_prev(key).expect("a seek");
            let at = keys.range::<Vec<u8>, _>(..=key).next_back();
            assert_eq!(
                cursor.key(),
                at.map(Vec::as_slice),
                "back from {key:?} in {name}"
            );
        }
        cursor.seek_to_first().expect("a seek");
        assert_eq!(
            cursor.key(),
            keys.first().map(Vec::as_slice),
            "the first of {name}"
        );
        cursor.seek_to_last().expect("a seek");
        assert_eq!(
            cursor.key(),
            keys.last().map(Vec::as_slice),
            "the last of {name}"
        );
    }

    let (db, versions) = Db::new(128);
    let mut world = World::new(&db, &versions);
    for name in [MERK, OTHER] {
        world.edit_outside(
            name,
            |items| {
                for n in 0..6 {
                    items.insert(key(n), vec![n; 30]);
                }
            },
            &[],
        );
    }
    let was: BTreeSet<Vec<u8>> = (0..6).map(key).collect();
    // The stored keys of the first Merk stand before those of the other:
    // the first gets its node behind its records, the other before them.
    let roots: [(u8, &[u8]); 2] = [(MERK, b"kzz"), (OTHER, b"a")];
    let keys_of = |root: &[u8]| {
        let mut keys = was.clone();
        keys.insert(root.to_vec());
        keys
    };

    let tx = world.begin();
    let merks = roots.map(|(name, root)| lone_root(&world, &tx, name, root));
    let batch = OwnedBatch {
        merks: merks.into(),
        ..OwnedBatch::default()
    };
    let applied = world.apply(&tx, &batch).expect("the batch is applied");
    assert_eq!((applied.nodes.len(), applied.unlinked.len()), (2, 0));
    world.check(&tx);
    for (name, root) in roots {
        seeks(&tx, name, &keys_of(root));
        for key in &was {
            let left = (tx.txn).node(model::subtree(name), key, |view| {
                view.map(|view| view.is_unlinked())
            });
            assert_eq!(left.expect("a read"), Some(true), "{key:?} of {name}");
        }
    }
    assert!(matches!(world.commit(tx, &[]), Outcome::Committed(_)));

    let reader = world.begin();
    world.check(&reader);
    let trees = world.db.check_trees(world.versions, world.latest());
    for (name, root) in roots {
        seeks(&reader, name, &keys_of(root));
        let tree = vec![root.to_vec()];
        assert_eq!(
            trees.get(&model::subtree(name)),
            Some(&tree),
            "the tree of {name}"
        );
    }
    drop(reader);
    assert_eq!(db.private_ids(), 0);
}

/// What a reader of a transaction shows of the Merk under some keys,
/// as text.
type Reader = fn(&Tx<'_>, &[Vec<u8>]) -> String;

/// The readers, each with its name: by key through the Merk, by key as
/// a flat record, under the cursor of flat records, and under the
/// Merk's cursor from its first key and from its last.
const READERS: [(&str, Reader); 5] = [
    ("by key through the Merk", |tx, keys| {
        let names: Vec<&[u8]> = keys.iter().map(Vec::as_slice).collect();
        format!("{:?}", shown(tx, &names))
    }),
    ("by key as a flat record", |tx, keys| {
        let read = |key: &Vec<u8>| {
            let mut out = Vec::new();
            let found = tx.txn.get(unit(), key, &mut out);
            found
                .map(|found| found.then_some(out))
                .map_err(|error| error.to_string())
        };
        format!("{:?}", keys.iter().map(read).collect::<Vec<_>>())
    }),
    ("under the cursor of flat records", |tx, _| {
        let mut cursor = tx.txn.cursor(unit());
        let mut records = Vec::new();
        cursor.seek_to_first().expect("a seek");
        while let Some(key) = cursor.key().map(<[u8]>::to_vec) {
            let mut value = Vec::new();
            let read = cursor.value(&mut value);
            let read = read
                .map(|found| found.then_some(value))
                .map_err(|error| error.to_string());
            records.push((key, read));
            cursor.next().expect("a step");
        }
        format!("{records:?}")
    }),
    ("under the Merk's cursor", |tx, _| merk_walk(tx, false)),
    ("under the Merk's cursor from its end", |tx, _| {
        merk_walk(tx, true)
    }),
];

/// The keys that a cursor of the Merk shows from one end to the other,
/// each with whether its node is an unlinked record, as text.
fn merk_walk(tx: &Tx<'_>, back: bool) -> String {
    let mut cursor = tx.txn.merk_cursor(subtree()).expect("a cursor");
    let mut nodes = Vec::new();
    match back {
        false => cursor.seek_to_first(),
        true => cursor.seek_to_last(),
    }
    .expect("a seek");
    while let Some(key) = cursor.key().map(<[u8]>::to_vec) {
        let unlinked = cursor.node(|view| view.map(|view| view.is_unlinked()));
        nodes.push((key, unlinked.expect("a read")));
        match back {
            false => cursor.next(),
            true => cursor.prev(),
        }
        .expect("a step");
    }
    format!("{nodes:?}")
}

/// What takes the pages of a transaction away leaves it to its next read
/// to make them again, whichever reader that is. A change set leaves the
/// nodes of a Merk as records of their keys, and the pages go: with a
/// rollback to a savepoint, with the rollback of an undo scope, and with
/// the rollback of a scope that wrote. A refusal that stopped a batch on
/// the pages makes them again itself, before it answers. Then each
/// reader is the first to read, in a run of its own: by key through the
/// Merk, by key as a flat record, under the cursor of flat records, and
/// under the Merk's cursor from either end. Where the pages went it
/// makes them again, and it shows what it showed before, as does every
/// reader after it.
#[test]
fn each_reader_is_the_first_after_the_pages_of_its_transaction_went() {
    use super::{
        load::{items, whole},
        store::Rng,
        subtrees::{planted, OUTER},
    };
    const LOADED: u8 = 2;

    #[derive(Clone, Copy, Debug)]
    enum Went {
        Savepoint,
        UndoScope,
        Scope,
        Refusal,
    }

    let committed = |outcome: Outcome| matches!(outcome, Outcome::Committed(_));
    let (db, versions) = Db::new(256);
    let mut world = World::new(&db, &versions);
    let tx = world.begin();
    planted(&world, &tx);
    assert!(committed(world.commit(tx, &[])));
    world.edit_outside(
        MERK,
        |items| {
            for n in 0..6 {
                items.insert(key(n), vec![n; 30]);
            }
        },
        &[],
    );
    let mut keys: Vec<Vec<u8>> = (0..6).map(key).collect();
    keys.push(b"new".to_vec());

    for went in [Went::Savepoint, Went::UndoScope, Went::Scope, Went::Refusal] {
        for (first, (first_name, _)) in READERS.iter().enumerate() {
            let tx = world.begin();
            let merk = over_no_node(&world, &tx, b"new", &[1; 30]);
            (world.apply(&tx, &batch_of(merk))).expect("the change set is applied");
            let with_pages: Vec<String> =
                (READERS.iter()).map(|(_, read)| read(&tx, &keys)).collect();
            let left = format!("{:?}", [vec![Some(true); 6], vec![Some(false)]].concat());
            assert_eq!(with_pages[0], left, "the nodes that were left are records");
            let rebuilds = tx.txn.stats().rebuilds;
            let stands = tx.model.borrow().writes.len();
            match went {
                Went::Savepoint => {
                    tx.txn.set_savepoint().expect("no scope is open");
                    world.write(&tx, vec![put(aux(), b"later", b"1")]);
                    tx.txn.rollback_to_savepoint().expect("a savepoint is set");
                    tx.model.borrow_mut().writes.truncate(stands);
                }
                Went::UndoScope => {
                    tx.txn.begin_undo_scope().expect("a scope is opened");
                    world.write(&tx, vec![put(aux(), b"later", b"1")]);
                    tx.txn.rollback_undo_scope().expect("a scope is open");
                    tx.model.borrow_mut().writes.truncate(stands);
                }
                Went::Scope => {
                    let scope = tx.txn.scope().expect("a scope");
                    let batch = OwnedBatch {
                        records: vec![put(aux(), b"later", b"1")],
                        ..OwnedBatch::default()
                    };
                    let applied = batch.through(&scope).with(|batch| scope.apply(batch));
                    applied.expect("the write of the scope");
                    scope.rollback();
                }
                Went::Refusal => {
                    let mut rng = Rng::new(31);
                    let loaded = items(&mut rng, b'w', 60, 3);
                    let lone_root = OwnedMerk {
                        nodes: vec![(b"new".to_vec(), lone(b"new", &[9; 30]), true)],
                        removed: Vec::new(),
                        root: Some(Some(b"new".to_vec())),
                        ..world.merk(&tx, OUTER, |_| ())
                    };
                    let batch = super::load::batch_of(vec![whole(LOADED, &loaded), lone_root]);
                    let scope = tx.txn.scope().expect("a scope");
                    let refused =
                        batch.loading(&[model::subtree(LOADED)], |batch| scope.apply(batch));
                    scope.merge();
                    let refused = refused.expect_err("a node that hosts a Merk is left");
                    assert!(
                        matches!(refused, TxnError::Batch(BatchError::HostUnlinked { .. })),
                        "{refused}"
                    );
                }
            }
            // The pages went, and nothing has made them again: but for
            // the refusal, which made them again before it answered.
            let made = u64::from(matches!(went, Went::Refusal));
            assert_eq!(tx.txn.stats().rebuilds, rebuilds + made, "after {went:?}");
            let order = std::iter::once(first).chain((0..READERS.len()).filter(|at| *at != first));
            for (nth, at) in order.enumerate() {
                let (name, read) = READERS[at];
                let after = format!("after {went:?}, with the reader {first_name} first");
                assert_eq!(read(&tx, &keys), with_pages[at], "{name}, {after}");
                assert_eq!(
                    tx.txn.stats().rebuilds,
                    rebuilds + 1,
                    "{name} as reader {nth}, {after}"
                );
            }
            world.check(&tx);
            tx.txn.rollback().expect("no scope is open");
            tx.forget();
        }
    }
}

/// A cursor over the nodes of a Merk that is pointed at another Merk
/// (`MerkCursor::retarget`) shows the unlinked records of the Merk it is
/// pointed at, among its nodes, and none of the Merk it was opened on.
/// Whether a Merk holds any is looked up once for the two cursors of a
/// transaction that reads one version, however often they are pointed at
/// it, and once for a cursor whose version the transaction has read
/// past.
#[test]
fn a_cursor_that_is_pointed_at_another_merk_shows_the_unlinked_records_of_that_merk() {
    fn shown(cursor: &mut MerkCursor<'_, '_>) -> Vec<(Vec<u8>, bool)> {
        let mut keys = Vec::new();
        cursor.seek_to_first().expect("a seek");
        while let Some(key) = cursor.key().map(<[u8]>::to_vec) {
            let loose = cursor.node(|view| view.expect("a node").is_unlinked());
            keys.push((key, loose.expect("the node is read")));
            cursor.next().expect("a step");
        }
        keys
    }
    let (db, versions) = Db::new(128);
    let mut world = World::new(&db, &versions);
    for name in [MERK, 2] {
        world.edit_outside(
            name,
            |items| {
                for n in 0..6 {
                    items.insert(key(n), vec![n; 30]);
                }
            },
            &[],
        );
    }
    let tx = world.begin();
    let loose = NodeRec {
        value: b"loose".to_vec(),
        left: None,
        right: None,
        ..node_of(&view(&world, &tx), &key(0))
    };
    let mut merk = change(&world, &tx, &BTreeSet::new(), |_| ());
    merk.nodes.push((b"kzz".to_vec(), loose, true));
    world
        .apply(&tx, &batch_of(merk))
        .expect("the batch is applied");
    assert!(matches!(world.commit(tx, &[]), Outcome::Committed(_)));

    let reader = world.begin();
    let tree: Vec<(Vec<u8>, bool)> = (0..6).map(|n| (key(n), false)).collect();
    let mut with_record = tree.clone();
    with_record.push((b"kzz".to_vec(), true));
    let asked = lookups();
    let mut cursor = (reader.txn.merk_cursor(model::subtree(2))).expect("a cursor");
    assert_eq!(shown(&mut cursor), tree);
    assert_eq!(lookups(), asked + 1);
    cursor.retarget(subtree()).expect("a retarget");
    assert_eq!(shown(&mut cursor), with_record);
    assert_eq!(lookups(), asked + 2, "the Merk it is pointed at is asked");
    cursor.retarget(model::subtree(2)).expect("a retarget");
    assert_eq!(shown(&mut cursor), tree);
    let mut cursor = reader.txn.merk_cursor(subtree()).expect("a cursor");
    assert_eq!(shown(&mut cursor), with_record);
    cursor.retarget(model::subtree(2)).expect("a retarget");
    assert_eq!(shown(&mut cursor), tree);
    cursor.retarget(subtree()).expect("a retarget");
    assert_eq!(shown(&mut cursor), with_record);
    // A Merk with no node is asked as any other, and a prefix that the
    // version has no subtree under is not asked.
    cursor.retarget(model::subtree(9)).expect("a retarget");
    assert!(shown(&mut cursor).is_empty());
    assert_eq!(lookups(), asked + 3);
    cursor
        .retarget(model::subtree(ENTERED))
        .expect("a retarget");
    assert!(shown(&mut cursor).is_empty());
    cursor.retarget(model::subtree(9)).expect("a retarget");
    assert_eq!(lookups(), asked + 3, "each Merk was asked once");

    // A commit is published, and the transaction reads the version after
    // it. The cursor keeps its version, and what it found of each Merk: a
    // Merk that it is pointed at for the first time is looked up once,
    // however often it is pointed there afterwards.
    world.edit_outside(
        3,
        |items| drop(items.insert(b"later".to_vec(), b"v".to_vec())),
        &[&reader],
    );
    let later = (reader.txn).node(model::subtree(3), b"later", |view| view.is_some());
    assert!(later.expect("a read of the version after"));
    let asked = lookups();
    for _ in 0..3 {
        cursor.retarget(model::subtree(4)).expect("a retarget");
        assert!(shown(&mut cursor).is_empty());
        cursor.retarget(subtree()).expect("a retarget");
        assert_eq!(shown(&mut cursor), with_record);
        cursor.retarget(model::subtree(3)).expect("a retarget");
        assert!(shown(&mut cursor).is_empty(), "the version it pinned");
    }
    assert_eq!(lookups(), asked + 2, "the cursor keeps what it found");
}

/// What a read by kind shows under `key`: the bytes of a flat record, or
/// whether a node is shown.
fn by_kind(tx: &Tx<'_>, name: u8, key: &[u8], flat: FlatKinds) -> Result<Option<Vec<u8>>, String> {
    let shown = (tx.txn).node_by_kind(model::subtree(name), key, None, flat, |view| {
        view.map(|view| view.flat_record().map(<[u8]>::to_vec))
    });
    match shown {
        Ok(Some(Some(bytes))) => Ok(Some(bytes)),
        Ok(Some(None)) => Err("a node".to_owned()),
        Ok(None) => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

/// The bytes of a flat record under a cursor, or why it shows none.
type FlatRead = Result<Vec<u8>, String>;

/// What a cursor that was opened by kind shows from its first key on:
/// each key with the bytes of a flat record, or the refusal of the read.
fn walked_by_kind(cursor: &mut MerkCursor<'_, '_>) -> Vec<(Vec<u8>, FlatRead)> {
    let mut shown = Vec::new();
    cursor.seek_to_first().expect("a seek");
    while let Some(key) = cursor.key().map(<[u8]>::to_vec) {
        let read = cursor.node(|view| view.and_then(|view| view.flat_record().map(<[u8]>::to_vec)));
        let read = match read {
            Ok(Some(bytes)) => Ok(bytes),
            Ok(None) => Err("no flat record".to_owned()),
            Err(error) => Err(error.to_string()),
        };
        shown.push((key, read));
        cursor.next().expect("a step");
    }
    shown
}

/// A read of a node that is told which tree types keep their data as
/// flat records (`FlatKinds`) shows a flat record of such a subtree as it
/// is stored, by key and under a cursor: a committed record, one the
/// transaction has put, and none where it has deleted the record. A read
/// that is told of no such tree type refuses a record that is no
/// unlinked record, as a read that is told nothing does. A node of a
/// Merk's tree is a node to each.
#[test]
fn a_read_by_kind_shows_a_flat_record_of_a_tree_that_keeps_flat_records() {
    const FLAT: u8 = 7;
    let every: FlatKinds = |_| true;
    let none: FlatKinds = |_| false;
    let (db, versions) = Db::new(128);
    let mut world = World::new(&db, &versions);
    let data = model::unit(Column::Data, FLAT);
    let tx = world.begin();
    let records = vec![put(data, b"a", b"first"), put(data, b"b", &[9; 600])];
    world.write(&tx, records);
    assert!(matches!(world.commit(tx, &[]), Outcome::Committed(_)));
    world.edit_outside(MERK, |items| drop(items.insert(key(0), vec![1; 30])), &[]);

    let tx = world.begin();
    assert_eq!(by_kind(&tx, FLAT, b"a", every), Ok(Some(b"first".to_vec())));
    assert_eq!(by_kind(&tx, FLAT, b"b", every), Ok(Some(vec![9; 600])));
    assert_eq!(by_kind(&tx, FLAT, b"c", every), Ok(None));
    let refused = by_kind(&tx, FLAT, b"a", none).expect_err("no unlinked record");
    assert!(refused.contains("no unlinked record"), "{refused}");
    let untold = (tx.txn).node(model::subtree(FLAT), b"a", |view| view.is_some());
    assert!(untold.is_err());
    assert_eq!(by_kind(&tx, MERK, &key(0), every), Err("a node".to_owned()));

    let both = vec![
        (b"a".to_vec(), Ok(b"first".to_vec())),
        (b"b".to_vec(), Ok(vec![9; 600])),
    ];
    let at = model::subtree(FLAT);
    let mut cursor = (tx.txn.merk_cursor_by_kind(at, every)).expect("a cursor");
    assert_eq!(walked_by_kind(&mut cursor), both);
    let mut untold = (tx.txn.merk_cursor_by_kind(at, none)).expect("a cursor");
    let refused = walked_by_kind(&mut untold);
    let keys: Vec<&[u8]> = refused.iter().map(|(key, _)| key.as_slice()).collect();
    assert_eq!(keys, [b"a", b"b"]);
    for (_, read) in &refused {
        let said = read.as_ref().expect_err("no unlinked record");
        assert!(said.contains("no unlinked record"), "{said}");
    }

    // The transaction's own writes.
    world.write(&tx, vec![put(data, b"b", b"own"), put(data, b"c", b"new")]);
    world.write(&tx, vec![delete(data, b"a")]);
    assert_eq!(by_kind(&tx, FLAT, b"a", every), Ok(None));
    assert_eq!(by_kind(&tx, FLAT, b"b", every), Ok(Some(b"own".to_vec())));
    assert_eq!(by_kind(&tx, FLAT, b"c", every), Ok(Some(b"new".to_vec())));
    assert!(by_kind(&tx, FLAT, b"b", none).is_err());
    let own = vec![
        (b"b".to_vec(), Ok(b"own".to_vec())),
        (b"c".to_vec(), Ok(b"new".to_vec())),
    ];
    assert_eq!(walked_by_kind(&mut cursor), own);
    // A node of a Merk's tree is a node under the cursor too.
    cursor.retarget(subtree()).expect("a retarget");
    let nodes = walked_by_kind(&mut cursor);
    assert_eq!(nodes, vec![(key(0), Err("no flat record".to_owned()))]);
}

/// A flat record that a scope has put and not laid out is read by kind as
/// it is read once it is laid out: with its bytes under a tree that keeps
/// flat records, and under any other as the unlinked record that its
/// bytes are, or refused where they are none.
#[test]
fn a_flat_record_of_a_scope_that_is_not_laid_out_is_read_by_kind_as_when_it_is() {
    const PLACE: u8 = 9;
    let (every, none): (FlatKinds, FlatKinds) = (|_| true, |_| false);
    let (db, versions) = Db::new(128);
    let world = World::new(&db, &versions);
    let data = model::unit(Column::Data, PLACE);
    let stated = NodePut {
        key: b"k",
        feature: &[0],
        value_hash: &[7; 32],
        kv_hash: &[8; 32],
        left: None,
        right: None,
        hosted: Hosted::Keep,
        value: ValuePut::Keep,
        stale: lignin_tree::hash::Stale::NONE,
        at: None,
    };
    let mut as_unlinked = Vec::new();
    crate::txn::unlinked::encode(&mut as_unlinked, &stated, b"a value").expect("a record");

    let tx = world.begin();
    let first = tx.txn.scope().expect("a scope");
    let second = tx.txn.scope().expect("a second scope");
    let records = OwnedBatch {
        records: vec![put(data, b"k", &as_unlinked), put(data, b"m", b"no node")],
        ..OwnedBatch::default()
    };
    (records.with(|batch| second.apply(batch))).expect("the records are put");
    let read = |key: &[u8], flat: FlatKinds| {
        let shown = second.node_by_kind(model::subtree(PLACE), key, None, flat, |view| {
            let view = view.expect("a record");
            let bytes = view.flat_record().map(<[u8]>::to_vec);
            (bytes, view.is_unlinked(), value_of(&view))
        });
        shown.map_err(|error| error.to_string())
    };
    let shown = || {
        let node = read(b"k", none).expect("an unlinked record");
        assert_eq!(node, (None, true, b"a value".to_vec()));
        let refused = read(b"m", none).expect_err("no unlinked record");
        assert!(refused.contains("no unlinked record"), "{refused}");
        let raw = read(b"k", every).expect("a flat record");
        assert_eq!(raw.0, Some(as_unlinked.clone()));
        let raw = read(b"m", every).expect("a flat record");
        assert_eq!(raw.0, Some(b"no node".to_vec()));
    };
    shown();
    second.lay_out().expect("its writes are laid out");
    shown();
    drop((second, first));
}

/// A cursor reads a flat record by the tree type that its own version has
/// the subtree entered with: a commit beside the cursor that drops the
/// subtree changes neither the record it shows nor how it is read.
#[test]
fn a_cursor_by_kind_reads_the_subtree_as_its_version_has_it() {
    const FLAT: u8 = 7;
    let every: FlatKinds = |_| true;
    let (db, versions) = Db::new(128);
    let mut world = World::new(&db, &versions);
    let data = model::unit(Column::Data, FLAT);
    let tx = world.begin();
    world.write(&tx, vec![put(data, b"a", b"first")]);
    assert!(matches!(world.commit(tx, &[]), Outcome::Committed(_)));

    let reader = world.begin();
    let mut cursor = (reader.txn)
        .merk_cursor_by_kind(model::subtree(FLAT), every)
        .expect("a cursor");
    cursor.seek_to_first().expect("a seek");
    assert_eq!(cursor.key(), Some(b"a".as_slice()));
    let dropped = OwnedBatch {
        subtrees: vec![OwnedSubtree::Drop(model::subtree(FLAT))],
        ..OwnedBatch::default()
    };
    let outcome = world.write_outside(&dropped, &[&reader]);
    assert!(matches!(outcome, Outcome::Committed(_)));
    let shown = cursor.node(|view| view.and_then(|view| view.flat_record().map(<[u8]>::to_vec)));
    assert_eq!(shown.expect("a read"), Some(b"first".to_vec()));
    // By key the transaction reads the latest committed state.
    assert_eq!(by_kind(&reader, FLAT, b"a", every), Ok(None));
}

/// A Merk that holds no unlinked record is asked once whether it holds
/// any, for the frames of a transaction and for each committed version it
/// reads beside them, and only by a read that finds no node, a cursor, or
/// a write that makes or deletes a node. Nothing else is read for them.
#[test]
fn a_merk_with_no_unlinked_record_is_asked_once_whether_it_has_one() {
    let (db, versions) = Db::new(96);
    let mut world = World::new(&db, &versions);
    for name in [MERK, 2] {
        world.edit_outside(
            name,
            |items| {
                for n in 0..12 {
                    items.insert(key(n), vec![n; 30]);
                }
            },
            &[],
        );
    }
    let read = |tx: &Tx<'_>, name: u8, key: &[u8]| {
        (tx.txn
            .node(model::subtree(name), key, |view| view.is_some()))
        .expect("a read")
    };
    let requests = || {
        let pool = db.pool.stats();
        pool.hits + pool.misses
    };

    // A transaction that has written nothing reads the committed pages.
    // A node that is there is all its read reads.
    let reader = world.begin();
    let asked = lookups();
    assert!(read(&reader, MERK, &key(4)));
    assert_eq!(lookups(), asked);
    // A key with no node asks, once for the version.
    let before = requests();
    assert!(!read(&reader, MERK, b"absent"));
    assert_eq!(lookups(), asked + 1);
    let first = requests() - before;
    let before = requests();
    assert!(!read(&reader, MERK, b"absent"));
    let again = requests() - before;
    let committed = (reader.txn).committed_node(subtree(), b"gone", |view| view.is_some());
    assert!(!committed.expect("a read") && !read(&reader, MERK, b"kzz"));
    assert_eq!(lookups(), asked + 1);
    // What the first of them read beyond the walk of the tree is the
    // lookup, and the later ones read the tree alone.
    assert!(first > again, "{first} requests, then {again}");
    let before = requests();
    assert!(!read(&reader, MERK, b"absent"));
    assert_eq!(requests() - before, again);
    // A cursor of that version takes what the transaction knows.
    let mut cursor = reader.txn.merk_cursor(subtree()).expect("a cursor");
    cursor.seek_to_first().expect("a seek");
    assert_eq!(cursor.key(), Some(&key(0)[..]));
    assert_eq!(lookups(), asked + 1);
    // Another Merk is asked for itself, by its first cursor.
    let mut cursor = (reader.txn.merk_cursor(model::subtree(2))).expect("a cursor");
    cursor.seek_to_last().expect("a seek");
    assert_eq!(lookups(), asked + 2);
    assert!(!read(&reader, 2, b"absent"));
    assert_eq!(lookups(), asked + 2);

    // A writer. A change that makes no node and deletes none asks nothing:
    // every node it writes has a cell that stays.
    let tx = world.begin();
    let asked = lookups();
    world.edit(&tx, MERK, |items| {
        drop(items.insert(key(5), b"another value".to_vec()))
    });
    assert_eq!(lookups(), asked);
    // The first change that makes a node asks, once for the frames.
    world.edit(&tx, MERK, |items| {
        drop(items.insert(b"new".to_vec(), b"v".to_vec()))
    });
    assert_eq!(lookups(), asked + 1);
    world.edit(&tx, MERK, |items| {
        items.remove(&key(2));
        items.insert(b"newer".to_vec(), b"v".to_vec());
    });
    assert!(!read(&tx, MERK, b"absent") && !read(&tx, MERK, &key(2)));
    assert_eq!(lookups(), asked + 1);
    world.check(&tx);
    // A commit outside has the frames made again, which ask again when
    // they first need to know.
    world.edit_outside(
        2,
        |items| drop(items.insert(b"beside".to_vec(), b"v".to_vec())),
        &[&tx],
    );
    let asked = lookups();
    assert!(read(&tx, MERK, b"newer"));
    assert_eq!(lookups(), asked + 1);
    assert!(!read(&tx, MERK, b"absent"));
    world.edit(&tx, MERK, |items| drop(items.remove(&key(7))));
    assert_eq!(lookups(), asked + 1);
    assert!(matches!(world.commit(tx, &[]), Outcome::Committed(_)));
    world.check_committed();
}

/// A load takes the unlinked records under the keys of its nodes, as any
/// node that is new to its tree does, and leaves the others beside the
/// tree (`transactions.md` LD1). The Merk has no root and a record under
/// every key, and is handed over whole, with nodes under half of those
/// keys and under keys of its own.
#[test]
fn a_load_takes_the_unlinked_records_under_the_keys_of_its_nodes() {
    let (db, versions) = Db::new(128);
    let mut world = World::new(&db, &versions);
    let all: BTreeSet<Vec<u8>> = (0..14).map(key).collect();
    world.edit_outside(
        MERK,
        |items| {
            for n in 0..14 {
                items.insert(key(n), vec![n; 20 + usize::from(n) * 3]);
            }
        },
        &[],
    );
    let tx = world.begin();
    let before = view(&world, &tx);
    let kept = |key: &Vec<u8>| (key.clone(), node_of(&before, key), false);
    let no_root = OwnedMerk {
        nodes: all.iter().map(kept).collect(),
        root: Some(None),
        ..change(&world, &tx, &BTreeSet::new(), |_| ())
    };
    (world.apply(&tx, &batch_of(no_root))).expect("the batch is applied");
    assert!(matches!(world.commit(tx, &[]), Outcome::Committed(_)));

    let mut items: BTreeMap<Vec<u8>, Vec<u8>> = (0..7)
        .map(|n| (key(n), vec![n + 100; 600 + usize::from(n) * 500]))
        .collect();
    items.extend((0..20).map(|n| (vec![b'm', n], vec![n; 30])));
    let tx = world.begin();
    let batch = batch_of(super::load::whole(MERK, &items));
    let scope = tx.txn.scope().expect("a scope");
    let first_write = world.latest().get();
    let applied = batch.loading(&[subtree()], |batch| scope.apply(batch));
    scope.merge();
    let applied = applied.expect("a load");
    world.note(&tx, &batch, first_write);
    assert!(applied.load.is_some());
    assert!(applied.unlinked.is_empty());
    assert_eq!(applied.nodes.len(), items.len());
    world.check(&tx);
    let names: Vec<&[u8]> = all.iter().map(Vec::as_slice).collect();
    let unlinked: Vec<Option<bool>> = (0..14).map(|n| Some(n >= 7)).collect();
    assert_eq!(shown(&tx, &names), unlinked);
    assert!(matches!(world.commit(tx, &[]), Outcome::Committed(_)));

    let left: BTreeSet<Vec<u8>> = (7..14).map(key).collect();
    check_committed(&world, &left);
    let reader = world.begin();
    assert_eq!(shown(&reader, &names), unlinked);
    assert_eq!(db.private_ids(), 0);
}
