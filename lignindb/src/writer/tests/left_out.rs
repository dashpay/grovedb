//! A put that says what its node hosts and leaves out a Merk that hangs
//! under the node.
//!
//! An element is written as one that hosts nothing where the Merks
//! under its key are to be emptied: its node names no root. The Merks
//! stay entered under it. The record of the node names each of them at
//! its place all the same, where the element as it is written has that
//! place, and each is stated as a Merk with no root.
//! In these tests the node `h` of `X` hosts the Merk under `Z`, which
//! the pages have with no node.

use std::sync::atomic::Ordering;

use lignin_tree::{hash::Stale, layer::HostedRoot};

use super::{cell, looks::host, put, Pages, FEATURE, X, Y, Z};
use crate::{
    txn::{Batch, Hosted, MerkWrite, NodePut, RootPut, Subtree, SubtreeWrite, ValuePut},
    writer::{
        fault::{plant, Fault},
        Committed, Session, Staged, Txn,
    },
};

/// The node `q`, which is all of the Merk under `Z` in these tests.
const Q: &[NodePut<'static>] = &[NodePut {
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

/// A change set of `Z`: the nodes it puts, the keys it removes, and the
/// root it leaves.
type Below = (
    &'static [NodePut<'static>],
    &'static [&'static [u8]],
    Option<&'static [u8]>,
);

/// The change set that makes `q` the one node of `Z`, and the one that
/// removes it.
const FILLS: Below = (Q, &[], Some(b"q"));
const EMPTIES: Below = (&[], &[b"q"], None);

/// What a batch does to the node `h`: its hash, the value it states
/// where it states one, and the Merks it says the node hosts.
type Host = (&'static [u8; 32], Option<&'static [u8]>, &'static [Subtree]);

/// Applies one batch: the put of `h` where `host` gives one, and the
/// change set `below` of `Z` where one is given. A batch that is not
/// `tight` marks the Merk it writes as one that may hold a record which
/// its tree does not reach.
fn apply(txn: &Txn<'_>, pages: &Pages, host: Option<Host>, below: Option<Below>, tight: bool) {
    apply_with(txn, pages, &[], host, below.map(|below| (Z, below)), tight);
}

/// The same with the subtree writes `subtrees`, and with the change set
/// of the subtree that `below` names.
fn apply_with(
    txn: &Txn<'_>,
    pages: &Pages,
    subtrees: &[SubtreeWrite<'_>],
    host: Option<Host>,
    below: Option<(Subtree, Below)>,
    tight: bool,
) {
    let node = host.map(|(hash, value, names)| {
        let value = value.map_or(ValuePut::Keep, ValuePut::Value);
        let mut node = put(b"h", hash, value, Some(cell(1)));
        node.hosted = Hosted::Set(names);
        [node]
    });
    let merk = |subtree, nodes, removed, root| MerkWrite {
        subtree,
        nodes,
        removed,
        root,
        anchored: false,
        whole: false,
    };
    // The host stands before its Merk in the batch.
    let above = node
        .as_ref()
        .map(|node| merk(X, &node[..], &[][..], RootPut::Keep));
    let below = below
        .map(|(under, (nodes, removed, root))| merk(under, nodes, removed, RootPut::Set(root)));
    let merks: Vec<MerkWrite<'_>> = above.into_iter().chain(below).collect();
    let batch = Batch {
        merks: &merks,
        subtrees,
        ..Batch::default()
    };
    let staged = Staged {
        tight,
        ..Staged::at(txn.stamp())
    };
    txn.apply(&batch, &staged, pages)
        .expect("the batch is taken");
}

/// The root of `Z` as it is read through the record of `h`, and the
/// mark of the Merk, or `None` where the record does not name the
/// Merk.
fn named(txn: &Txn<'_>) -> Option<(HostedRoot, bool)> {
    named_of(txn, Z)
}

/// The same of the Merk under `subtree`.
fn named_of(txn: &Txn<'_>, subtree: Subtree) -> Option<(HostedRoot, bool)> {
    let root = txn.hosted_root(X, b"h", subtree);
    let mark = txn.hosted_mark(X, b"h", subtree);
    (root.expect("the record is read")).zip(mark.expect("the record is read"))
}

fn pages() -> Pages {
    let mut pages = Pages::default();
    pages.cell(1, b"h", b"tree", None);
    pages
}

/// The batch that writes the element as one that hosts nothing also
/// removes the last node of the Merk, which a batch before marked: the
/// record names the Merk, which keeps its mark and has no root, and
/// the commit is taken. With the rule taken out the record names
/// nothing.
#[test]
fn a_marked_merk_that_its_host_leaves_out_while_it_is_emptied_is_named_with_no_root() {
    let through = |fault: Option<Fault>| {
        let (session, pages) = (Session::over(2).unwrap(), pages());
        let txn = session.begin();
        apply(
            &txn,
            &pages,
            Some((&[2; 32], None, &[Z])),
            Some(FILLS),
            false,
        );
        let filled = named(&txn);
        plant(fault);
        let empty: Host = (&[3; 32], Some(b"empty"), &[]);
        apply(&txn, &pages, Some(empty), Some(EMPTIES), false);
        plant(None);
        let left = named(&txn);
        let committed = fault.is_none().then(|| txn.commit());
        (filled, left, committed)
    };
    let (filled, left, committed) = through(None);
    assert!(
        matches!(filled, Some((HostedRoot::Node(_), true))),
        "{filled:?}"
    );
    assert_eq!(left, Some((HostedRoot::Empty, true)));
    assert!(
        matches!(committed, Some(Ok(Committed::Published(_)))),
        "{committed:?}"
    );
    let (_, left, _) = through(Some(Fault::LeftOutUnnamed));
    assert_eq!(
        left, None,
        "with the rule taken out the record names nothing"
    );
}

/// The element is written as one that hosts nothing while the Merk
/// still has its node, and a later batch removes the node by its key.
/// The put of the element names the Merk, which has no root from then
/// on, and marks it:
/// its node is one that its tree, by the word of its host, does not
/// reach. The later batch finds it marked, and the commit is taken
/// with its group whole. With the rule taken out the record of the
/// host names no Merk, and the commit says that its group is in part.
#[test]
fn a_merk_that_is_emptied_after_the_batch_that_writes_its_empty_element_is_marked_by_that_put() {
    let through = |fault: Option<Fault>| {
        let (session, pages) = (Session::over(2).unwrap(), pages());
        let txn = session.begin();
        apply(
            &txn,
            &pages,
            Some((&[2; 32], None, &[Z])),
            Some(FILLS),
            true,
        );
        let filled = named(&txn);
        txn.set_savepoint().expect("a savepoint");
        plant(fault);
        let empty: Host = (&[3; 32], Some(b"empty"), &[]);
        apply(&txn, &pages, Some(empty), None, true);
        plant(None);
        let left = named(&txn);
        // A rollback takes the name with no root and the mark back.
        txn.rollback_to_savepoint().expect("a rollback");
        let back = named(&txn);
        plant(fault);
        apply(&txn, &pages, Some(empty), None, true);
        plant(None);
        apply(&txn, &pages, None, Some(EMPTIES), false);
        let committed = txn.commit();
        (
            filled,
            left,
            back,
            committed,
            session.group_leaves_rows_out(),
        )
    };
    let (filled, left, back, committed, in_part) = through(None);
    assert!(
        matches!(filled, Some((HostedRoot::Node(_), false))),
        "{filled:?}"
    );
    assert_eq!(left, Some((HostedRoot::Empty, true)));
    assert_eq!(back, filled, "after the rollback");
    assert!(
        matches!(committed, Ok(Committed::Published(_))),
        "{committed:?}"
    );
    assert!(!in_part);
    let (_, left, _, committed, in_part) = through(Some(Fault::LeftOutUnnamed));
    assert_eq!(left, None);
    assert!(
        matches!(committed, Ok(Committed::Published(_))),
        "{committed:?}"
    );
    assert!(in_part, "the group has no word of the Merk");
}

/// A commit passes over a Merk that it is the first to mark only where
/// the element of its host has not the place. Here the element has it:
/// the session is told the places, and the node `h` is a tree, which a
/// commit before left naming the Merk. A batch that is not tight
/// writes the node of the Merk again and puts no host: the commit
/// brings the host and states it whole, with the mark. With the
/// condition taken out the commit passes over the Merk, and its group
/// has no word of the mark.
#[test]
fn a_mark_under_an_element_that_has_the_place_is_not_passed_over() {
    let through = |fault: Option<Fault>| {
        let session = Session::over(2).unwrap().with_places(places);
        let pages = pages();
        let txn = session.begin();
        apply(
            &txn,
            &pages,
            Some((&[2; 32], None, &[Z])),
            Some(FILLS),
            true,
        );
        let committed = txn.commit();
        assert!(
            matches!(committed, Ok(Committed::Published(_))),
            "{committed:?}"
        );
        let txn = session.begin();
        // The first batch to mark the Merk, with no put of its host.
        apply(&txn, &pages, None, Some(FILLS), false);
        let before = session.view();
        plant(fault);
        let committed = txn.commit();
        plant(None);
        let after = session.view();
        let held = super::group::holds(&session, &before, &after, &|_| None);
        let brought = session.counts().hosts_brought.load(Ordering::Relaxed);
        (committed, brought, held.map(|_| ()))
    };
    let (committed, brought, held) = through(None);
    assert!(
        matches!(committed, Ok(Committed::Published(_))),
        "{committed:?}"
    );
    assert_eq!((brought, held), (1, Ok(())));
    let (committed, brought, held) = through(Some(Fault::PlaceUnasked));
    assert!(
        matches!(committed, Ok(Committed::Published(_))),
        "{committed:?}"
    );
    assert_eq!(brought, 0);
    let fault = held.expect_err("a group with no word of the mark");
    assert!(fault.contains("the published view has"), "{fault}");
}

/// A batch can state a Merk anew at another place than the record of
/// its host named it at: here `Y` hangs at the second place, the batch
/// drops `Z`, which had the first, states `Y` anew at the first, and
/// writes the element as one that hosts nothing. The record names `Y`
/// at the place it hangs at now, the first, and `Y` has no root; it
/// still has its node, so the put marks its generation, and the batch
/// that removes the node by its key afterwards is not the first to
/// mark it: the commit is taken.
#[test]
fn a_merk_that_a_batch_states_anew_at_another_place_is_named_at_that_place() {
    let (session, pages) = (Session::over(2).unwrap(), pages());
    let txn = session.begin();
    let enter = [SubtreeWrite::Enter {
        subtree: Y,
        tree_type: &[0],
        host: host(b"h", 1),
    }];
    let both: Host = (&[2; 32], None, &[Z, Y]);
    apply_with(&txn, &pages, &enter, Some(both), Some((Y, FILLS)), true);
    let filled = named_of(&txn, Y);
    assert!(
        matches!(filled, Some((HostedRoot::Node(_), false))),
        "{filled:?}"
    );
    let anew = [
        SubtreeWrite::Drop { subtree: Z },
        SubtreeWrite::Convert {
            subtree: Y,
            tree_type: &[0],
            position: Some(0),
        },
    ];
    let empty: Host = (&[3; 32], Some(b"empty"), &[]);
    apply_with(&txn, &pages, &anew, Some(empty), None, true);
    assert_eq!(named_of(&txn, Y), Some((HostedRoot::Empty, true)));
    assert_eq!(named_of(&txn, Z), None, "the Merk that was dropped");
    apply_with(&txn, &pages, &[], None, Some((Y, EMPTIES)), false);
    let committed = txn.commit();
    assert!(
        matches!(committed, Ok(Committed::Published(_))),
        "{committed:?}"
    );
}

/// A Merk that a batch makes again under a prefix whose Merk the record
/// named with a node is another Merk, with no node of its own. What the
/// one before held may lie under the prefix still, so the put that
/// writes the element as one that hosts nothing names the new Merk and
/// marks its generation, and a later batch that removes by key is not
/// the first to mark it.
#[test]
fn a_merk_that_is_made_again_where_another_held_nodes_is_named_with_its_mark() {
    let (session, pages) = (Session::over(2).unwrap(), pages());
    let txn = session.begin();
    apply(
        &txn,
        &pages,
        Some((&[2; 32], None, &[Z])),
        Some(FILLS),
        true,
    );
    let again = [
        SubtreeWrite::Drop { subtree: Z },
        SubtreeWrite::Enter {
            subtree: Z,
            tree_type: &[1],
            host: host(b"h", 0),
        },
    ];
    let empty: Host = (&[3; 32], Some(b"empty"), &[]);
    apply_with(&txn, &pages, &again, Some(empty), None, true);
    assert_eq!(named(&txn), Some((HostedRoot::Empty, true)));
    apply(&txn, &pages, None, Some(EMPTIES), false);
    let committed = txn.commit();
    assert!(
        matches!(committed, Ok(Committed::Published(_))),
        "{committed:?}"
    );
}

/// How many Merks an element of these tests hosts by its kind: an item
/// none, anything else one.
fn places(value: &[u8]) -> usize {
    usize::from(value != b"item")
}

/// A Merk under a node whose element is written as one that has no
/// place for it is named by no record: no element hosts it from here
/// on, and neither the commit nor a later batch that marks it asks its
/// host for a word. An element that has the place names it.
#[test]
fn a_merk_at_a_place_that_the_element_has_not_is_named_by_no_record() {
    let through = |value: &'static [u8], told: bool| {
        let session = Session::over(2).unwrap();
        let session = match told {
            true => session.with_places(places),
            false => session,
        };
        let pages = pages();
        let txn = session.begin();
        apply(
            &txn,
            &pages,
            Some((&[2; 32], None, &[Z])),
            Some(FILLS),
            true,
        );
        apply(&txn, &pages, Some((&[3; 32], Some(value), &[])), None, true);
        let left = named(&txn);
        // The first batch to mark the Merk, with no put of its host.
        apply(&txn, &pages, None, Some(EMPTIES), false);
        (left, txn.commit())
    };
    let (left, committed) = through(b"item", true);
    assert_eq!(left, None, "an item has no place for a Merk");
    assert!(
        matches!(committed, Ok(Committed::Published(_))),
        "{committed:?}"
    );
    for (value, told) in [(&b"tree of another type"[..], true), (&b"item"[..], false)] {
        let (left, committed) = through(value, told);
        assert_eq!(left, Some((HostedRoot::Empty, true)), "{told}");
        assert!(
            matches!(committed, Ok(Committed::Published(_))),
            "{committed:?}"
        );
    }
}
