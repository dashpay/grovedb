//! The first ask of what the pages hold under a prefix, in a session
//! that was given the namespaces of its pages: among them, through the
//! element that a caller tells as the host, and in the directory of the
//! pages only for a prefix that comes alone.
//!
//! A session that holds nothing of the subtrees reads every prefix as
//! the pages have it and asks nothing. Each test here first commits the
//! enter of a subtree under a prefix of its own, and counts from there.

use std::sync::atomic::Ordering::Relaxed;

use super::{Asked, Pages, X, Y, Z};
use crate::{
    txn::{Batch, HostName, Subtree, SubtreeWrite},
    writer::{
        fault::{plant, Fault},
        Asker, Entered, Namespaces, Session, Staged,
    },
};

/// The node `h` of `X`.
fn h() -> HostName {
    HostName {
        subtree: X,
        key: b"h"[..].into(),
        position: 0,
    }
}

/// The namespaces of the pages of these tests: `X`, which no element
/// hosts, and `Z`, whose Merk has no node, so that the cell of its host
/// names no root for it.
fn namespaces(pages: &Pages) -> Namespaces {
    let entered = [X, Y, Z].into_iter();
    Namespaces::among(entered.filter_map(|of| Some((of, pages.entered(of)?))))
}

/// What `session` counted: asks of the directory of its pages as
/// entries, prefixes found among the namespaces, and prefixes found
/// through their hosts.
fn asks(session: &Session) -> (u64, u64, u64) {
    let counts = session.counts();
    (
        counts.directory_asks[Asker::Entry as usize].load(Relaxed),
        counts.among_namespaces.load(Relaxed),
        counts.through_hosts.load(Relaxed),
    )
}

/// Commits the enter of a subtree under a prefix of its own, which the
/// pages do not have, and gives what the session counted up to there.
fn stirred(session: &Session, pages: &Pages) -> (u64, u64, u64) {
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
    (txn.apply(&batch, &Staged::at(txn.stamp()), pages)).expect("the enter");
    txn.commit().expect("the commit of the enter");
    asks(session)
}

/// What a session counted since `before`.
fn since(session: &Session, before: (u64, u64, u64)) -> (u64, u64, u64) {
    let now = asks(session);
    (now.0 - before.0, now.1 - before.1, now.2 - before.2)
}

/// Asks what is entered under `Z` and under `Y`, each told as hanging
/// under the node `h` of `X`, with `fault` planted: the pages hold `Z`,
/// with no node, and nothing under `Y`, and their directory is asked
/// for neither.
fn asked_through_the_host(fault: Option<Fault>) -> Result<(), String> {
    let pages = Pages::default();
    let session = Session::over(2).map_err(|error| error.to_string())?;
    let session = session.with_namespaces(namespaces(&pages));
    let before = stirred(&session, &pages);
    plant(fault);
    let asked = {
        let txn = session.begin();
        let mut found = Vec::new();
        for of in [Z, Y] {
            txn.tell_host(of, || Some(h()));
            found.push(txn.entry(&Asked(&pages), of));
        }
        found
    };
    plant(None);
    let held = Entered::This {
        tree_type: vec![0],
        host: Some(h()),
        root_key: None,
    };
    if asked != [Ok(held), Ok(Entered::Nothing)] {
        return Err(format!("under Z and Y: {asked:?}"));
    }
    // Z and X among the namespaces, Y through the node of X.
    match since(&session, before) {
        (0, 2, 1) => Ok(()),
        counted => Err(format!(
            "asks of the directory, among, through: {counted:?}"
        )),
    }
}

#[test]
fn a_subtree_that_no_host_answers_for_is_found_among_the_namespaces() {
    assert_eq!(asked_through_the_host(None), Ok(()));
}

#[test]
fn each_rule_of_the_open_through_the_host_that_is_taken_out_fails() {
    for fault in Fault::OF_HOSTS {
        let failed = asked_through_the_host(Some(fault));
        assert!(failed.is_err(), "{fault:?} planted, and nothing failed");
    }
}

/// A caller can tell a subtree as the one that holds its own element,
/// and two subtrees as each other's hosts. The ask of a prefix asks the
/// prefix of the Merk that its host is in, and such a host would be
/// asked for without end: it is left, and the directory of the pages
/// says what they hold. Here the pages hold nothing under either
/// prefix.
#[test]
fn a_host_that_is_told_in_a_circle_is_left_and_the_directory_is_asked() {
    let pages = Pages::default();
    let session = Session::over(2).unwrap();
    let session = session.with_namespaces(namespaces(&pages));
    let before = stirred(&session, &pages);
    let node_of = |subtree: Subtree| HostName {
        subtree,
        key: b"k"[..].into(),
        position: 0,
    };
    // Its own host.
    let txn = session.begin();
    assert!(txn.tell_host(Y, || Some(node_of(Y))));
    assert_eq!(txn.entry(&Asked(&pages), Y), Ok(Entered::Nothing));
    assert_eq!(since(&session, before), (1, 0, 0));
    drop(txn);
    // Two, each told as hanging under a node of the other: the one that
    // is asked for inside the other's ask leaves its host, and the
    // other is answered through its own, in whose Merk the pages hold
    // nothing.
    let (one, other) = (Subtree::new([0xD1; 32]), Subtree::new([0xD2; 32]));
    let before = asks(&session);
    let txn = session.begin();
    assert!(txn.tell_host(one, || Some(node_of(other))));
    assert!(txn.tell_host(other, || Some(node_of(one))));
    assert_eq!(txn.entry(&Asked(&pages), one), Ok(Entered::Nothing));
    assert_eq!(txn.entry(&Asked(&pages), other), Ok(Entered::Nothing));
    assert_eq!(since(&session, before), (1, 0, 1));
}

#[test]
fn a_session_with_no_namespaces_asks_the_directory_whatever_it_is_told() {
    let pages = Pages::default();
    let session = Session::over(2).unwrap();
    let before = stirred(&session, &pages);
    let txn = session.begin();
    txn.tell_host(Z, || Some(h()));
    let held = Entered::This {
        tree_type: vec![0],
        host: Some(h()),
        root_key: None,
    };
    assert_eq!(txn.entry(&Asked(&pages), Z), Ok(held));
    // Z, and X, which its host is in.
    assert_eq!(since(&session, before), (2, 0, 0));
}

#[test]
fn the_host_that_is_told_first_is_the_one_that_is_asked() {
    let pages = Pages::default();
    let session = Session::over(2).unwrap();
    let session = session.with_namespaces(namespaces(&pages));
    let before = stirred(&session, &pages);
    let txn = session.begin();
    let other = Subtree::new([3; 32]);
    txn.tell_host(Y, || Some(h()));
    txn.tell_host(Y, || {
        Some(HostName {
            subtree: other,
            key: b"k"[..].into(),
            position: 0,
        })
    });
    assert_eq!(txn.entry(&Asked(&pages), Y), Ok(Entered::Nothing));
    // X among the namespaces, Y through its node: the prefix of the
    // host that was told second was never asked.
    assert_eq!(since(&session, before), (0, 1, 1));
}
