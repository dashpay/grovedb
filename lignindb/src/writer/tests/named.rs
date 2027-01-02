//! What the group of a commit names: a Merk that nothing hosts, the
//! host of a Merk in one, and the root of a Merk of the pages under a
//! host whose record states its Merks.
//!
//! A Merk that nothing hosts is named as the base of the store or by
//! its prefix, with an entry of its own where the commit entered the
//! Merk or is the first to mark it, and with the root by the node that
//! an earlier commit wrote or that the pages have.
//!
//! The trees are those of [`super::refused`]. The Merk of `X` is one
//! that nothing hosts.

use lignin_format::{
    ids::CommitVersion,
    v2::{
        file::{FileHeader, FileKind},
        log::{scan, write_file_start, Entry as Stated, LogStart, MerkEntry},
    },
};

use super::{
    carried::{commit_held, kind},
    cell,
    group::Held,
    link,
    looks::{apply, merk, pages},
    put,
    refused::{element, make, moving, rooted, N, P, T, TO_T},
    X, Y, Z,
};
use crate::{
    txn::{Batch, HostPut, Hosted, NodePut, Subtree, SubtreeWrite, ValuePut},
    writer::{Committed, GroupNamed, Session, Staged, Txn},
};

/// The prefix of a tree that nothing hosts.
const U: Subtree = Subtree::new([45; 32]);

/// Whether each Merk that the group states by an entry of its own has
/// a root named.
fn roots(group: &GroupNamed) -> Vec<bool> {
    group.rooted.iter().map(|(_, root)| *root).collect()
}

/// How the group of a commit names a Merk that no element hosts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Named {
    /// Before the nodes that the group states of it, as the base of
    /// the store: by its generation.
    Base(u64),
    /// Before its nodes, as another Merk that nothing hosts: by its
    /// generation and its prefix.
    ByPrefix(u64, [u8; 32]),
    /// By an entry of its own: the generation and the prefix.
    Entry(u64, [u8; 32]),
}

/// How the group of the newest commit of `session`, which published
/// the version `version`, names the Merks that no element hosts, in
/// the order of the group. The drop record of a Merk that left its
/// prefix is no name of a Merk that stands, and is not among them.
fn named_in(session: &Session, version: u64) -> Vec<Named> {
    let header = FileHeader::new(FileKind::Log, 1).map_err(|error| error.to_string());
    let header = header.expect("a header of the log");
    let start = LogStart {
        base: 0,
        after: CommitVersion::new(version - 1).expect("a version"),
    };
    let mut file = Vec::new();
    let begun = write_file_start(&header, &start, &mut file).map_err(|error| error.to_string());
    begun.expect("the start of the log");
    file.extend_from_slice(&session.group());
    let scanned = scan(&file).map_err(|error| error.to_string());
    let (_, _, mut groups) = scanned.expect("a log");
    let (_, group) = groups.next().expect("the commit left a group");
    let named = group.entries().filter_map(|entry| match entry {
        Stated::Merk(MerkEntry::Base(merk)) => Some(Named::Base(merk.get())),
        Stated::Merk(MerkEntry::Unhosted(merk, prefix)) => {
            Some(Named::ByPrefix(merk.get(), *prefix))
        }
        Stated::Namespace(entry) => Some(Named::Entry(entry.generation.get(), *entry.prefix)),
        _ => None,
    });
    named.collect()
}

/// Applies a put of the node under `key` of `subtree` as a batch that
/// is not tight: the Merk may hold a record afterwards that its tree
/// does not reach, and the transaction marks it.
fn put_loosely(txn: &Txn<'_>, pages: &super::Pages, subtree: Subtree, key: &[u8]) {
    let node = [put(key, &[8; 32], ValuePut::Value(b"w"), None)];
    let batch = Batch {
        merks: &[merk(subtree, &node, &[])],
        ..Batch::default()
    };
    let staged = Staged {
        tight: false,
        ..Staged::at(txn.stamp())
    };
    txn.apply(&batch, &staged, pages)
        .expect("a write that is not tight");
}

/// A commit that states another root of a hosted Merk and holds no
/// entry of the node that hosts it brings the record of that node
/// whole, which names the Merk with its root. The Merk that the host is
/// in is named as what it is: the group is the same where that Merk is
/// the base of the store and where it is one that nothing hosts and its
/// prefix names it.
#[test]
fn a_host_in_a_merk_that_nothing_hosts_is_brought_with_the_root_of_its_merk() {
    let named = |base: bool| {
        let session = Session::over(3).unwrap();
        let session = match base {
            true => session.with_base(X),
            false => session,
        };
        let pages = pages();
        let first = session.begin();
        make(&first, &pages, 1, false);
        assert_eq!(first.commit(), Ok(Committed::Published(1)));
        let txn = session.begin();
        let above = [NodePut {
            left: link(b"n", &[4; 32]),
            ..put(b"o", &[6; 32], ValuePut::Value(b"v"), None)
        }];
        apply(&txn, &pages, &[], &[rooted(P, &above, b"o")], &[]).expect("another root");
        assert_eq!(commit_held(&session, &pages, &txn, 2), Held::Whole);
        let later = session.begin();
        let said = later.said_of_root(P, Some((X, b"e"))).unwrap();
        let said = said.expect("the tree stands");
        assert_eq!((said.stated, said.named), (Some(Some(b"o".to_vec())), true));
        let above = named_in(&session, 2);
        let of_x = session.generation(X).expect("a generation").get();
        let group = session.group_named().expect("a group of the log");
        (group, above, of_x)
    };
    let (by_prefix, above, of_x) = named(false);
    let (of_the_base, above_in_the_base, of_the_base_x) = named(true);
    let hosted = by_prefix
        .hosted
        .iter()
        .map(|(_, root, mark)| (*root, *mark));
    assert_eq!(hosted.collect::<Vec<_>>(), [(true, false)], "{by_prefix:?}");
    assert_eq!(by_prefix, of_the_base);
    // The Merk that the host is in: by its prefix where it is not the
    // base of the store, and as the base where it is.
    assert_eq!(above, [Named::ByPrefix(of_x, *X.as_bytes())]);
    assert_eq!(above_in_the_base, [Named::Base(of_the_base_x)]);
}

/// A transaction moves a tree and enters under the prefix that the
/// tree left a subtree that nothing hosts, into which it writes
/// nothing. Its commit names that Merk by its prefix and states it by
/// an entry of its own, with no root.
#[test]
fn a_merk_that_nothing_hosts_where_a_tree_was_moved_from_has_an_entry_of_its_own() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let first = session.begin();
    make(&first, &pages, 1, false);
    assert_eq!(first.commit(), Ok(Committed::Published(1)));
    let txn = session.begin();
    let host = [element(b"k", &TO_T)];
    let gone: [&[u8]; 1] = [b"e"];
    let moved = [moving(P, Some(cell(1)), &[])];
    apply(&txn, &pages, &moved, &[merk(X, &host, &gone)], &[]).expect("a move");
    let alone = [SubtreeWrite::Enter {
        subtree: P,
        tree_type: &[5],
        host: None,
    }];
    apply(&txn, &pages, &alone, &[], &[]).expect("an enter where the tree was");
    assert_eq!(commit_held(&session, &pages, &txn, 2), Held::InPart);
    let group = session.group_named().expect("a group of the log");
    assert_eq!(roots(&group), [false], "{group:?}");
    let later = session.begin();
    // The entry is of the Merk that was entered, under the prefix: the
    // group holds the drop record of the tree that left the prefix as
    // well, which is no entry.
    let entered = later.said_of_root(P, None).unwrap();
    let entered = entered.expect("the Merk stands").generation;
    let entries = named_in(&session, 2).into_iter();
    let entries: Vec<Named> = entries
        .filter(|named| matches!(named, Named::Entry(..)))
        .collect();
    assert_eq!(entries, [Named::Entry(entered, *P.as_bytes())]);
    assert_eq!(kind(&later, &pages, P), Some((vec![5], None)));
    assert_eq!(kind(&later, &pages, T), Some((vec![0], Some(0))));
}

/// The first commit to mark a Merk that nothing hosts states the Merk
/// by an entry of its own, which names the root that the Merk has. The
/// transaction did not write that node: the entry names the node that
/// an earlier commit wrote under the key.
#[test]
fn the_entry_of_a_marked_merk_names_the_root_that_an_earlier_commit_wrote() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let first = session.begin();
    let nodes = [
        put(b"j", &[4; 32], ValuePut::Value(b"v"), None),
        NodePut {
            left: link(b"j", &[4; 32]),
            ..put(b"k", &[5; 32], ValuePut::Value(b"v"), None)
        },
    ];
    let alone = [SubtreeWrite::Enter {
        subtree: U,
        tree_type: &[0],
        host: None,
    }];
    apply(&first, &pages, &alone, &[rooted(U, &nodes, b"k")], &[]).expect("a tree");
    assert_eq!(first.commit(), Ok(Committed::Published(1)));
    let entered = session.group_named().expect("a group of the log");
    assert_eq!(roots(&entered), [true], "{entered:?}");

    let txn = session.begin();
    put_loosely(&txn, &pages, U, b"j");
    assert_eq!(commit_held(&session, &pages, &txn, 2), Held::Whole);
    let marked = session.group_named().expect("a group of the log");
    assert_eq!(roots(&marked), [true], "{marked:?}");
    assert_eq!(marked.rooted[0].0, entered.rooted[0].0);
    let later = session.begin();
    let said = later
        .said_of_root(U, None)
        .unwrap()
        .expect("the tree stands");
    assert_eq!(
        (said.stated, said.marked),
        (Some(Some(b"k".to_vec())), true)
    );

    // The Merk is marked: a second write that is not tight states
    // nothing of it.
    put_loosely(&later, &pages, U, b"j");
    assert_eq!(commit_held(&session, &pages, &later, 3), Held::Whole);
    let again = session.group_named().expect("a group of the log");
    assert_eq!(roots(&again), [false; 0], "{again:?}");
}

/// The same of a Merk that the pages have and that no commit wrote a
/// root for: the entry names the root by the node that the pages have
/// under the key which the Merk was entered with.
#[test]
fn the_entry_of_a_marked_merk_of_the_pages_names_the_root_that_the_pages_have() {
    let session = Session::over(3).unwrap();
    let mut pages = pages();
    pages.root_of_x = Some(b"h".to_vec());
    let txn = session.begin();
    put_loosely(&txn, &pages, X, b"k");
    assert_eq!(commit_held(&session, &pages, &txn, 1), Held::Whole);
    let marked = session.group_named().expect("a group of the log");
    assert_eq!(roots(&marked), [true], "{marked:?}");
    let later = session.begin();
    let said = later
        .said_of_root(X, None)
        .unwrap()
        .expect("the tree stands");
    assert!(said.marked, "{said:?}");
}

/// What a history of [`a_host_that_states_its_merks_names_the_root_that_the_pages_have_of_one`]
/// writes into the Merk of the pages beside the statement of its host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Into {
    /// No change set of the Merk.
    Nothing,
    /// A node that is not the root, in a change set that tells the
    /// root as it was.
    AnotherNode,
    /// The node of the root, which keeps its value.
    TheRoot,
}

/// The record of a host states the Merks that its element hosts from
/// the batch on that changes one of them, and the commit names the
/// root of each by its node where it has one to name. Of a Merk of the
/// pages that no write stated another root for, the root is the node
/// which the pages have under the key that the Merk was entered with.
/// A change set that tells that root and does not write its node has
/// the node read, once, and the commit names it; a change set that
/// writes the node itself, keeping its value, has it named as the
/// transaction wrote it. Either way the node is kept: a later commit
/// that states the host again, and writes nothing into the Merk, names
/// the root as well. A transaction that wrote nothing into the Merk,
/// before any commit named its root, names none, and neither does a
/// commit of a Merk with no node.
#[test]
fn a_host_that_states_its_merks_names_the_root_that_the_pages_have_of_one() {
    // What the groups of two commits say of the Merk of the pages that
    // the host names: whether a root is named, and the mark.
    let named = |has_a_root: bool, into: Into| {
        let session = Session::over(4).unwrap();
        let mut pages = pages();
        if has_a_root {
            pages.cell_under(Z, 3, b"s", b"v", None);
            pages.root_of_z = Some(b"s".to_vec());
        }
        let of_the_pages = || {
            let group = session.group_named().expect("a group of the log");
            let of_z = session.generation(Z).expect("a generation").get();
            let found = group.hosted.iter().find(|(merk, ..)| *merk == of_z);
            found.map(|(_, root, mark)| (*root, *mark))
        };
        let under = |subtree, position| {
            [SubtreeWrite::Enter {
                subtree,
                tree_type: &[5],
                host: Some(HostPut {
                    subtree: X,
                    key: b"h",
                    position,
                }),
            }]
        };
        let host = |hosted| {
            [NodePut {
                hosted: Hosted::Set(hosted),
                ..put(b"h", &[5; 32], ValuePut::Keep, Some(cell(1)))
            }]
        };

        // The batch enters a second subtree under the host: its record
        // states both from here on.
        let txn = session.begin();
        let above = host(&[Z, Y]);
        let other = [put(b"t", &[6; 32], ValuePut::Value(b"v"), None)];
        let kept = [put(b"s", &[6; 32], ValuePut::Keep, Some(cell(3)))];
        let mut merks = vec![merk(X, &above, &[])];
        match into {
            Into::Nothing => {}
            Into::AnotherNode => merks.push(rooted(Z, &other, b"s")),
            Into::TheRoot => merks.push(rooted(Z, &kept, b"s")),
        }
        apply(&txn, &pages, &under(Y, 1), &merks, &[]).expect("a subtree beside the Merk");
        assert_eq!(commit_held(&session, &pages, &txn, 1), Held::Whole);
        let first = of_the_pages();

        // A third subtree under the host, and nothing into the Merk.
        let above = host(&[Z, Y, N]);
        apply(&txn, &pages, &under(N, 2), &[merk(X, &above, &[])], &[]).expect("a third subtree");
        assert_eq!(commit_held(&session, &pages, &txn, 2), Held::Whole);
        (first, of_the_pages())
    };
    let root = Some((true, false));
    let none = Some((false, false));
    assert_eq!(named(true, Into::AnotherNode), (root, root));
    assert_eq!(named(true, Into::TheRoot), (root, root));
    assert_eq!(named(true, Into::Nothing), (none, none));
    assert_eq!(named(false, Into::Nothing), (none, none));
}
