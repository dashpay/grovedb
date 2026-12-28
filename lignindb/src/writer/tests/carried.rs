//! What goes with a Merk of the transaction's own to the committed
//! Merk under the same prefix where a move takes both as one: what a
//! rewind brings back of it, and what the commit states of it. And
//! what else a mark of the transaction takes back that no other test of
//! the suite takes back: an enter if absent that found a committed
//! subtree, a statement anew over an earlier one, and the statement
//! anew of a subtree that was moved.
//!
//! The trees are those of [`super::refused`].

use lignin_tree::layer::{cell_of, Entry, Record};

use super::{
    cell,
    group::{holds, Held},
    looks::{apply, merk, pages},
    put,
    refused::{element, enter, leaf, make, moving, rooted, P, T, TO_P, TO_T, W},
    Asked, Pages, X, Z,
};
use crate::{
    txn::{Batch, BatchError, Column, HostPut, RecordWrite, Subtree, SubtreeWrite, ValuePut},
    writer::{Committed, Entered, RootSaid, Session, Staged, Txn, WriterError},
};

/// The tree type that the transaction has for the subtree under
/// `subtree`, and the place of its host.
pub(super) fn kind(
    txn: &Txn<'_>,
    pages: &Pages,
    subtree: Subtree,
) -> Option<(Vec<u8>, Option<u8>)> {
    match txn.entry(&Asked(pages), subtree).unwrap() {
        Entered::Pages => {
            let entry = pages.entered(subtree)?;
            Some((entry.tree_type, entry.host.map(|host| host.position)))
        }
        Entered::Nothing => None,
        Entered::This {
            tree_type, host, ..
        } => Some((tree_type, host.map(|host| host.position))),
    }
}

/// Whether the handle reads a node under `key` of `subtree` outside
/// the pages: the key is noted, and the node that the note names is
/// held as a record.
fn has(txn: &Txn<'_>, subtree: Subtree, key: &[u8]) -> bool {
    let Ok(Some(Some(identity))) = txn.noted(subtree, key) else {
        return false;
    };
    matches!(
        txn.node(identity),
        Some(Entry::Record(_) | Entry::Hashes(_))
    )
}

/// Commits `txn` as the version `version`, and holds the group of the
/// commit to the views: decoded and applied to the view before the
/// commit, it gives the view that the commit published, node by node
/// and Merk by Merk. Says how it was held: in everything it states, or
/// in its nodes and flat records alone where the commit made a move or
/// a clear, whose rows a group leaves out.
pub(super) fn commit_held(session: &Session, pages: &Pages, txn: &Txn<'_>, version: u64) -> Held {
    let before = session.view();
    assert_eq!(txn.commit(), Ok(Committed::Published(version)));
    let after = session.view();
    // The record of a node of the pages, by the cell that its identity
    // is the identity of.
    let page = |identity| {
        let address = cell_of(identity)?;
        let of_cell = |(record, _): &&(Record, Vec<u8>)| {
            record.cell.is_some_and(|cell| cell.address() == address)
        };
        let found = pages.nodes.values().find(of_cell);
        found.map(|(record, _)| record.clone())
    };
    holds(session, &before, &after, &page).expect("the group gives the view")
}

/// Brings a transaction of `session` to where a move took two Merks as
/// one, and gives it back with what it said of the root before the
/// move.
///
/// The transaction enters the tree `P` if it is absent and writes into
/// it, and a commit beside it enters the same tree: both stand under
/// the prefix. A write of the transaction that is not tight marks its
/// own Merk. Then, after a mark is set, it moves the tree to `T`: the
/// committed Merk goes, and what the transaction kept under its own
/// goes with it, its nodes, the root it stated and the mark.
fn moved_as_one<'s>(session: &'s Session, pages: &Pages) -> (Txn<'s>, RootSaid) {
    let txn = session.begin();
    let leaf = leaf();
    let if_absent = [SubtreeWrite::EnterIfAbsent {
        subtree: P,
        tree_type: &[0],
        host: Some(HostPut {
            subtree: X,
            key: b"e",
            position: 0,
        }),
    }];
    apply(&txn, pages, &if_absent, &[rooted(P, &leaf, b"n")], &[]).expect("an enter if absent");

    let other = session.begin();
    let above = [element(b"e", &TO_P)];
    let theirs = [put(b"m", &[6; 32], ValuePut::Value(b"v"), None)];
    let merks = [merk(X, &above, &[]), rooted(P, &theirs, b"m")];
    apply(&other, pages, &[enter(P, X, b"e")], &merks, &[]).expect("an enter beside it");
    assert_eq!(other.commit(), Ok(Committed::Published(1)));

    // A write that is not tight: the Merk is marked.
    let again = [put(b"n", &[8; 32], ValuePut::Value(b"w"), None)];
    let loose = Batch {
        merks: &[merk(P, &again, &[])],
        ..Batch::default()
    };
    let staged = Staged {
        tight: false,
        ..Staged::at(txn.stamp())
    };
    txn.apply(&loose, &staged, pages)
        .expect("a write that is not tight");
    let before = said(&txn, P, b"e").expect("the tree stands");
    assert!(before.marked);
    assert_eq!(before.stated, Some(Some(b"n".to_vec())));

    txn.set_savepoint().expect("a mark");
    let host = [element(b"k", &TO_T)];
    let gone: [&[u8]; 1] = [b"e"];
    let moved = [moving(P, Some(cell(1)), &[])];
    apply(&txn, pages, &moved, &[merk(X, &host, &gone)], &[]).expect("a move");
    let after = said(&txn, T, b"k").expect("the tree stands under the new prefix");
    assert!(after.marked, "{after:?}");
    assert_eq!(after.stated, Some(Some(b"n".to_vec())));
    assert_ne!(after.generation, before.generation);
    assert!(has(&txn, T, b"n") && has(&txn, T, b"m"));
    assert_eq!(said(&txn, P, b"e"), None);
    (txn, before)
}

/// What the handle says of the root of the Merk under `subtree`, which
/// the node `key` of `X` hosts.
fn said(txn: &Txn<'_>, subtree: Subtree, key: &[u8]) -> Option<RootSaid> {
    txn.said_of_root(subtree, Some((X, key))).unwrap()
}

/// A rewind to a mark that was set before a move took two Merks as one
/// brings back under the transaction's own Merk what went with the
/// committed one: its nodes, the root it stated and its mark. The
/// commit then lays the transaction's writes into the committed Merk,
/// under the prefix that the tree never left.
#[test]
fn what_went_with_the_committed_merk_at_a_move_comes_back_at_a_rewind() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let (txn, before) = moved_as_one(&session, &pages);
    txn.rollback_to_savepoint().expect("the rewind");
    assert_eq!(said(&txn, P, b"e"), Some(before));
    assert_eq!(said(&txn, T, b"k"), None);
    assert!(has(&txn, P, b"n"));
    assert_eq!(commit_held(&session, &pages, &txn, 2), Held::Whole);
    let later = session.begin();
    assert!(has(&later, P, b"n") && has(&later, P, b"m"));
    assert_eq!(said(&later, T, b"k"), None);
}

/// The commit of a move that took two Merks as one states the
/// transaction's nodes under the committed Merk, which stands under the
/// new prefix from then on with the root and the mark that the
/// transaction had for its own.
#[test]
fn what_an_own_merk_held_is_committed_with_the_merk_that_was_moved() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let (txn, before) = moved_as_one(&session, &pages);
    txn.pop_savepoint().expect("the mark ends");
    // The group states each node behind the name of its Merk: a node
    // that stayed behind under the transaction's own Merk, which stands
    // no more, would be stated by no group and held by no view.
    assert_eq!(commit_held(&session, &pages, &txn, 2), Held::InPart);
    let group = session.group_named().expect("a group of the log");
    let later = session.begin();
    assert!(has(&later, T, b"n") && has(&later, T, b"m"));
    let stands = said(&later, T, b"k").expect("the tree stands under the new prefix");
    assert!(stands.marked && stands.named, "{stands:?}");
    assert_eq!(stands.stated, Some(Some(b"n".to_vec())));
    assert_ne!(stands.generation, before.generation);
    let marked = group.hosted.iter().filter(|(.., mark)| *mark);
    let marked: Vec<u64> = marked.map(|(generation, ..)| *generation).collect();
    assert_eq!(marked, [stands.generation], "{group:?}");
    assert_eq!(said(&later, P, b"e"), None);
}

/// An enter if absent that found a committed subtree is held at the
/// commit against what is committed under the prefix then. Here a
/// commit beside the transaction drops the tree above, and the subtree
/// goes with it. Where a rewind took the enter back, nothing of it is
/// held and the transaction commits. Where the enter stands, the
/// commit is refused by the name of the subtree.
#[test]
fn an_enter_if_absent_that_a_rewind_took_back_is_not_held_at_the_commit() {
    let ended = |taken_back: bool| {
        let session = Session::over(3).unwrap();
        let pages = pages();
        let first = session.begin();
        make(&first, &pages, 2, false);
        assert_eq!(first.commit(), Ok(Committed::Published(1)));
        let txn = session.begin();
        let record = [RecordWrite::put(Column::Aux, X, b"a", b"v")];
        apply(&txn, &pages, &[], &[], &record).expect("a flat record");
        txn.set_savepoint().expect("a mark");
        let found = [SubtreeWrite::EnterIfAbsent {
            subtree: W,
            tree_type: &[0],
            host: Some(HostPut {
                subtree: P,
                key: b"s",
                position: 0,
            }),
        }];
        apply(&txn, &pages, &found, &[], &[]).expect("an enter that finds the subtree");
        match taken_back {
            true => txn.rollback_to_savepoint().expect("the rewind"),
            false => txn.pop_savepoint().expect("the mark ends"),
        }
        let other = session.begin();
        let gone: [&[u8]; 1] = [b"e"];
        let drop = [SubtreeWrite::Drop { subtree: P }];
        apply(&other, &pages, &drop, &[merk(X, &[], &gone)], &[]).expect("a drop of the tree");
        assert_eq!(other.commit(), Ok(Committed::Published(2)));
        txn.commit()
    };
    assert_eq!(ended(true), Ok(Committed::Published(3)));
    let host_absent = BatchError::HostAbsent { subtree: W };
    assert_eq!(ended(false), Err(WriterError::Batch(host_absent)));
}

/// A subtree that is stated anew a second time has what the second
/// statement gives it, and after a rewind to a mark between the two
/// what the first gave it: for the transaction, and for everybody from
/// its commit on.
#[test]
fn a_statement_anew_that_is_taken_back_leaves_the_statement_before_it() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let anew = |tree_type, position| {
        [SubtreeWrite::Convert {
            subtree: Z,
            tree_type,
            position,
        }]
    };
    apply(&txn, &pages, &anew(&[7], None), &[], &[]).expect("stated anew");
    txn.set_savepoint().expect("a mark");
    apply(&txn, &pages, &anew(&[8], Some(3)), &[], &[]).expect("stated anew again");
    assert_eq!(kind(&txn, &pages, Z), Some((vec![8], Some(3))));
    txn.rollback_to_savepoint().expect("the rewind");
    assert_eq!(kind(&txn, &pages, Z), Some((vec![7], Some(0))));
    assert_eq!(commit_held(&session, &pages, &txn, 1), Held::Whole);
    let later = session.begin();
    assert_eq!(kind(&later, &pages, Z), Some((vec![7], Some(0))));
}

/// A tree that the transaction stated anew and then moves has under
/// its new prefix the tree type that the statement gave it, and nothing
/// is stated under the prefix it left. A rewind to a mark before the
/// move brings the tree back as it was stated.
#[test]
fn a_tree_that_was_stated_anew_keeps_its_statement_across_a_move_and_its_rewind() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    make(&txn, &pages, 1, false);
    let anew = [SubtreeWrite::Convert {
        subtree: P,
        tree_type: &[7],
        position: None,
    }];
    apply(&txn, &pages, &anew, &[], &[]).expect("stated anew");
    let stated = Some((vec![7], Some(0)));
    assert_eq!(kind(&txn, &pages, P), stated);

    let host = [element(b"k", &TO_T)];
    let gone: [&[u8]; 1] = [b"e"];
    let moved = [moving(P, None, &[])];
    txn.set_savepoint().expect("a mark");
    apply(&txn, &pages, &moved, &[merk(X, &host, &gone)], &[]).expect("a move");
    assert_eq!(kind(&txn, &pages, T), stated);
    assert_eq!(kind(&txn, &pages, P), None);
    txn.rollback_to_savepoint().expect("the rewind");
    assert_eq!(kind(&txn, &pages, P), stated);
    assert_eq!(kind(&txn, &pages, T), None);

    apply(&txn, &pages, &moved, &[merk(X, &host, &gone)], &[]).expect("the move again");
    assert_eq!(commit_held(&session, &pages, &txn, 1), Held::InPart);
    let later = session.begin();
    assert_eq!(kind(&later, &pages, T), stated);
    assert_eq!(kind(&later, &pages, P), None);
}
