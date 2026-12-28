//! A key of the data column that held a node and then a flat record of
//! the same transaction: under a tree that keeps flat records, a key
//! that the tree writes a record of its own under can be the key of a
//! child, and the record takes the node (`transactions.md` ST1).
//!
//! The pages have the Merk of `X` with the nodes `g` and `h`, and the
//! subtree `Z` under the node `h`. Nothing is entered under `Y`.

use std::ops::Bound;

use super::{
    looks::{apply, merk, pages},
    put, Asked, Pages, Y,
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
