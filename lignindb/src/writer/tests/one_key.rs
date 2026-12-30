//! A key of the data column that held a node and then a flat record of
//! the same transaction: under a tree that keeps flat records, a key
//! that the tree writes a record of its own under can be the key of a
//! child, and the record takes the node (`transactions.md` ST1).
//!
//! The pages have the Merk of `X` with the nodes `g` and `h`, and the
//! subtree `Z` under the node `h`. Nothing is entered under `Y`.

use std::ops::Bound;

use super::{
    carried::commit_held,
    group::Held,
    keeps_flat,
    looks::{apply, entered, host, merk, pages},
    put,
    refused::{element, leaf, rooted, P, TO_P},
    Asked, Pages, X, Y,
};
use crate::{
    txn::{Column, RecordWrite, Subtree, SubtreeWrite, Unit, ValuePut},
    writer::{Committed, Session, Txn},
};

/// The keys that `txn` comes to under `subtree`, from the first on:
/// with `flat` those of the flat records of the data column, by a
/// cursor of them, else those of the nodes.
fn keys(txn: &Txn<'_>, pages: &Pages, subtree: Subtree, flat: bool) -> Vec<Vec<u8>> {
    let at = txn.pin();
    let mut keys: Vec<Vec<u8>> = Vec::new();
    loop {
        let from = match keys.last() {
            Some(key) => Bound::Excluded(key.as_slice()),
            None => Bound::Unbounded,
        };
        let next = match flat {
            true => txn.flat_step(&Asked(pages), &at, Unit::data(subtree), from, false),
            false => txn.step(&Asked(pages), &at, subtree, from, false),
        };
        let Some(next) = next.expect("a step") else {
            return keys;
        };
        keys.push(next);
    }
}

fn named(keys: &[&[u8]]) -> Vec<Vec<u8>> {
    keys.iter().map(|key| key.to_vec()).collect()
}

/// A flat record that took a node of its subtree leaves with the
/// subtree, as the record beside it does: after a drop of the subtree,
/// and after a clear of its Merk, the transaction reads no flat record
/// of the data column under the prefix, and neither does one that
/// begins after its commit.
#[test]
fn a_flat_record_that_took_a_node_leaves_with_its_subtree() {
    let left = |clear: bool| {
        let session = Session::over(3).unwrap();
        let pages = pages();
        let txn = session.begin();
        let enter = [SubtreeWrite::Enter {
            subtree: Y,
            tree_type: &[0],
            host: None,
        }];
        let child = [put(b"n", &[3; 32], ValuePut::Value(b"v"), None)];
        apply(&txn, &pages, &enter, &[merk(Y, &child, &[])], &[]).expect("entered and written");
        let own = [
            RecordWrite::put(Column::Data, Y, b"n", b"over the node"),
            RecordWrite::put(Column::Data, Y, b"o", b"beside it"),
        ];
        apply(&txn, &pages, &[], &[], &own).expect("the records are put");
        assert_eq!(keys(&txn, &pages, Y, true), named(&[b"n", b"o"]));
        assert_eq!(keys(&txn, &pages, Y, false), named(&[]));
        let taken = [match clear {
            true => SubtreeWrite::Clear { subtree: Y },
            false => SubtreeWrite::Drop { subtree: Y },
        }];
        apply(&txn, &pages, &taken, &[], &[]).expect("the subtree is taken out");
        let own = keys(&txn, &pages, Y, true);
        assert_eq!(txn.commit(), Ok(Committed::Published(1)));
        (own, keys(&session.begin(), &pages, Y, true))
    };
    assert_eq!(left(false), (named(&[]), named(&[])));
    assert_eq!(left(true), (named(&[]), named(&[])));
}

/// What a transaction leaves that makes a tree under the node `k` of
/// `X` with a node below it, and then writes a flat record under `k`:
/// how the group of its commit was held, whether a transaction that
/// begins afterwards has the tree entered, the keys of the nodes it
/// reads under the tree and under `X`, and the keys of the flat records
/// it reads under `X`.
type Left = (Held, bool, [Vec<Vec<u8>>; 3]);

/// What is left where the tree is entered if it is absent, or entered,
/// and the record is written as `writes` say, each by a batch of its
/// own: put, or removed.
fn left(if_absent: bool, writes: &[bool]) -> Left {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let enter = [match if_absent {
        true => SubtreeWrite::EnterIfAbsent {
            subtree: P,
            tree_type: &[1],
            host: host(b"k", 0),
        },
        false => SubtreeWrite::Enter {
            subtree: P,
            tree_type: &[1],
            host: host(b"k", 0),
        },
    }];
    let below = leaf();
    let child = [element(b"k", &TO_P)];
    let merks = [merk(X, &child, &[]), rooted(P, &below, b"n")];
    apply(&txn, &pages, &enter, &merks, &[]).expect("a tree with a node below it");
    for puts in writes {
        let record = [match puts {
            true => RecordWrite::put(Column::Data, X, b"k", b"a record of the tree"),
            false => RecordWrite::delete(Column::Data, X, b"k"),
        }];
        apply(&txn, &pages, &[], &[], &record).expect("the record is written");
    }
    let held = commit_held(&session, &pages, &txn, 1);
    let after = session.begin();
    let read = [(P, false), (X, false), (X, true)];
    let read = read.map(|(subtree, flat)| keys(&after, &pages, subtree, flat));
    (held, entered(&after, &pages, P), read)
}

/// A flat record of the transaction that takes the node which hosts a
/// Merk the transaction entered leaves the Merk entered: the commit is
/// taken, the Merk stands with what it holds under a key that has no
/// node, and the record is read as it was written. So where the Merk
/// was entered if it was absent, which holds it to its host at the
/// commit, as where it was entered; where the record is removed as
/// where it is put; and where the record is written again afterwards,
/// which finds no node under the key. No element hosts the Merk from
/// that commit on, and its group states the Merk by an entry of its
/// own.
#[test]
fn a_merk_whose_host_a_flat_record_of_its_transaction_took_is_committed() {
    let nodes = |records: &[&[u8]]| [named(&[b"n"]), named(&[b"g", b"h"]), named(records)];
    // The writes of the record in their order, put or removed, and
    // whether a record is under the key after them.
    let written: [(&[bool], bool); 6] = [
        (&[true], true),
        (&[false], false),
        (&[true, false], false),
        (&[true, true], true),
        (&[false, true], true),
        (&[true, false, true], true),
    ];
    for if_absent in [false, true] {
        for (writes, stands) in written {
            let records: &[&[u8]] = match stands {
                true => &[b"k"],
                false => &[],
            };
            assert_eq!(
                left(if_absent, writes),
                (Held::Whole, true, nodes(records)),
                "entered if absent: {if_absent}, the writes: {writes:?}"
            );
        }
    }
}

/// The date of a key does not say which write took the node under it,
/// nor which of the two came first. A transaction that entered a Merk
/// under a node, removed that node by a change set, and wrote a flat
/// record under its key, before the node was put or after it was
/// removed, is answered at its commit as one whose flat record took the
/// node: the commit is taken, and the Merk stands. So where the session
/// was told that the tree type keeps flat records, under which the node
/// takes a record that was put before it, and where it was told
/// nothing, and that record stays.
#[test]
fn a_host_that_a_change_set_removed_commits_as_well_with_a_flat_record_under_its_key() {
    let left = |told: bool, record_first: bool| {
        let session = Session::over(3).unwrap();
        let session = match told {
            true => session.with_flat_kinds(keeps_flat),
            false => session,
        };
        let pages = pages();
        let txn = session.begin();
        let record = [RecordWrite::put(
            Column::Data,
            X,
            b"k",
            b"a record of the tree",
        )];
        if record_first {
            apply(&txn, &pages, &[], &[], &record).expect("the record is put");
        }
        let enter = [SubtreeWrite::EnterIfAbsent {
            subtree: P,
            tree_type: &[1],
            host: host(b"k", 0),
        }];
        let below = leaf();
        let child = [element(b"k", &TO_P)];
        let merks = [merk(X, &child, &[]), rooted(P, &below, b"n")];
        apply(&txn, &pages, &enter, &merks, &[]).expect("a tree with a node below it");
        let gone: [&[u8]; 1] = [b"k"];
        apply(&txn, &pages, &[], &[merk(X, &[], &gone)], &[]).expect("the node is removed");
        if !record_first {
            apply(&txn, &pages, &[], &[], &record).expect("the record is put");
        }
        let held = commit_held(&session, &pages, &txn, 1);
        let after = session.begin();
        let records = keys(&after, &pages, X, true);
        (held, entered(&after, &pages, P), records)
    };
    // The record was put first: the node took it where the session was
    // told the tree type.
    assert_eq!(left(true, true), (Held::Whole, true, named(&[])));
    assert_eq!(left(false, true), (Held::Whole, true, named(&[b"k"])));
    // The record was put last: it stands.
    assert_eq!(left(true, false), (Held::Whole, true, named(&[b"k"])));
    assert_eq!(left(false, false), (Held::Whole, true, named(&[b"k"])));
}
