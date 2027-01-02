//! A change set whose nodes do not come in the order of their keys.

use super::{
    carried::commit_held,
    group::Held,
    link,
    looks::{apply, merk, pages},
    put, X,
};
use crate::{
    txn::{NodePut, ValuePut},
    writer::Session,
};

/// The nodes of a change set come in any order. A node that links to a
/// child which the same change set writes after it is taken as it is
/// where the child comes first: both are read, and the commit names
/// the same group.
#[test]
fn a_change_set_whose_nodes_are_not_in_the_order_of_their_keys_is_taken_the_same() {
    let named = |in_order: bool| {
        let session = Session::over(3).unwrap();
        let pages = pages();
        let txn = session.begin();
        let child = put(b"j", &[4; 32], ValuePut::Value(b"v"), None);
        let parent = NodePut {
            left: link(b"j", &[4; 32]),
            ..put(b"k", &[5; 32], ValuePut::Value(b"v"), None)
        };
        let nodes = match in_order {
            true => [child, parent],
            false => [parent, child],
        };
        apply(&txn, &pages, &[], &[merk(X, &nodes, &[])], &[]).expect("a parent and its child");
        let read = [&b"j"[..], b"k"].map(|key| matches!(txn.noted(X, key), Ok(Some(Some(_)))));
        assert_eq!(read, [true, true]);
        assert_eq!(commit_held(&session, &pages, &txn, 1), Held::Whole);
        session.group_named().expect("a group of the log")
    };
    assert_eq!(named(true), named(false));
}
