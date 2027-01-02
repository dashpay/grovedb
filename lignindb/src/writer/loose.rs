//! Whether what a commit states of a Merk leaves a record there that no
//! node links.
//!
//! The tree of a Merk reaches every record of it while each change set
//! removes the node that leaves the tree. A change set that is not held
//! to that can leave one: it puts a node which nothing links, takes a
//! link away and leaves the child, or states a root that does not link
//! the root before. A transaction marks the Merk where a batch may have
//! done so, and the hand-over finds what the root does not reach by a
//! walk and states it as flat rows (`Session::hand_over`): it has the
//! views, and with them the prefix that such a row is kept under. A
//! store that is opened has the log and the pages, and a group states
//! neither that row nor the prefix of a Merk that an element hosts. So
//! a commit that leaves such a record is none that a log takes
//! ([`Unlogged::Unlinked`](super::Unlogged)), and this says whether a
//! commit does, of what it states alone and by the keys of the nodes.
//!
//! Where no commit before left one, a commit leaves a record that no
//! node links only in one of three ways, and each is looked for:
//!
//! - it makes a node, and no record that it states links the key of
//!   that node, which is not the root either;
//! - it states the record of a node, or removes the node, and a key
//!   that the record linked before is linked by no record that it
//!   states, is not the root, and is not removed;
//! - it states another root, and the key of the root before is linked
//!   by no record that it states and is not removed.
//!
//! A node that hangs lower follows from one of these: the top of what
//! is cut off is a node that was made, or one whose link was taken, or
//! the root before. A record is known by its key: a Merk has one record
//! under a key.
//!
//! A link names its child by the identity of the node, and a node that
//! is made has an identity that no record named before. So a record
//! that the commit does not state links no node that the commit makes,
//! under whatever key: where a node is removed and another is made
//! under its key, the record over it links the node that is gone until
//! it is stated again, and the node that is made is left. A change set
//! of a Merk states that record, with the hash of the new child.
//!
//! What is asked is this alone, of change sets as a Merk stages them:
//! each a tree, in which the record over a node that goes lets go of
//! it. Whether a commit is that is not asked here. A link that it
//! states to a node which it removes, or a removal under a record that
//! it does not state, is none that pages are made of: the maker of the
//! pages refuses the group by name, at the hand-over and at an open.

use std::collections::HashSet;

use lignin_tree::layer::{Entry, Handle, Identity, Place, Record};

/// What a record linked before the commit that states it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Before {
    /// The commit made the node.
    Made,
    /// The commit states hashes of the node alone: it links what it
    /// linked.
    Same,
    /// The keys of the children that its record linked.
    Linked([Option<Vec<u8>>; 2]),
    /// The record that the node had could not be found at the place
    /// that the commit names for it.
    Unknown,
}

/// What a commit states of one node of a Merk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Node {
    pub(super) key: Vec<u8>,
    /// The keys of the children that its record links now, or `None`
    /// where the commit removes the node.
    pub(super) now: Option<[Option<Vec<u8>>; 2]>,
    pub(super) before: Before,
}

fn links(record: &Record) -> [Option<Vec<u8>>; 2] {
    [&record.left, &record.right].map(|link| link.as_ref().map(|link| link.key.to_vec()))
}

/// The nodes of one Merk that a commit states, from its `entries` of
/// them: what each linked before is the entry that `older` has of the
/// node, where a commit before stated it, and its record in the pages
/// otherwise, which `in_pages` reads at the place that the entry
/// names.
pub(super) fn nodes<'a>(
    entries: impl Iterator<Item = (Identity, &'a Entry)>,
    older: &dyn Fn(Identity) -> Option<Entry>,
    in_pages: &dyn Fn(Handle) -> Result<Option<Record>, String>,
) -> Result<Vec<Node>, String> {
    let before = |identity: Identity, cell: Option<Place>| -> Result<Before, String> {
        match (older(identity), cell) {
            (Some(Entry::Record(record) | Entry::Hashes(record)), _) => {
                Ok(Before::Linked(links(&record)))
            }
            (Some(Entry::Removed(_)), _) | (None, None) => Ok(Before::Made),
            (None, Some(place)) => {
                let at = Handle {
                    identity,
                    place: Some(place),
                };
                Ok(match in_pages(at)? {
                    Some(record) => Before::Linked(links(&record)),
                    None => Before::Unknown,
                })
            }
        }
    };
    entries
        .map(|(identity, entry)| {
            Ok(match entry {
                Entry::Removed(gone) => Node {
                    key: gone.0.to_vec(),
                    now: None,
                    before: before(identity, gone.1)?,
                },
                Entry::Hashes(record) => Node {
                    key: record.key.to_vec(),
                    now: Some(links(record)),
                    before: Before::Same,
                },
                Entry::Record(record) => Node {
                    key: record.key.to_vec(),
                    now: Some(links(record)),
                    before: before(identity, record.cell)?,
                },
            })
        })
        .collect()
}

/// The key of a record that the commit leaves with no node over it, in
/// the Merk whose `nodes` it states, where it leaves one: `root` is the
/// key of the root as the commit leaves it and `root_before` as it
/// found it, each `None` for a Merk with no node.
pub(super) fn first<'a>(
    nodes: &'a [Node],
    root: Option<&'a [u8]>,
    root_before: Option<&'a [u8]>,
) -> Option<&'a [u8]> {
    let mut held: HashSet<&[u8]> = root.into_iter().collect();
    let mut gone: HashSet<&[u8]> = HashSet::new();
    for node in nodes {
        match &node.now {
            Some(links) => held.extend(links.iter().flatten().map(Vec::as_slice)),
            None => {
                gone.insert(&node.key);
            }
        }
    }
    // A key that a node is removed under and another is made under
    // has a record.
    for node in nodes.iter().filter(|node| node.now.is_some()) {
        gone.remove(node.key.as_slice());
    }
    let left = |key: &[u8]| !held.contains(key) && !gone.contains(key);
    for node in nodes {
        match &node.before {
            Before::Made if node.now.is_some() && !held.contains(node.key.as_slice()) => {
                return Some(&node.key);
            }
            Before::Unknown => return Some(&node.key),
            Before::Linked(before) => {
                if let Some(key) = before.iter().flatten().find(|key| left(key)) {
                    return Some(key);
                }
            }
            Before::Made | Before::Same => {}
        }
    }
    root_before.filter(|before| Some(*before) != root && left(before))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(key: &[u8], now: Option<[Option<&[u8]>; 2]>, before: Before) -> Node {
        Node {
            key: key.to_vec(),
            now: now.map(|links| links.map(|key| key.map(<[u8]>::to_vec))),
            before,
        }
    }

    fn linked(left: Option<&[u8]>, right: Option<&[u8]>) -> Before {
        Before::Linked([left.map(<[u8]>::to_vec), right.map(<[u8]>::to_vec)])
    }

    #[test]
    fn each_way_in_which_a_commit_leaves_a_record_that_no_node_links_is_found() {
        let none = [None, None];
        // A node that is made under the root, and the root that links
        // it: nothing is left.
        let made = [
            node(b"m", Some([Some(b"c"), None]), linked(None, None)),
            node(b"c", Some(none), Before::Made),
        ];
        assert_eq!(first(&made, Some(b"m"), Some(b"m")), None);
        // The same node with no link to it.
        let alone = [
            node(b"m", Some(none), Before::Same),
            node(b"c", Some(none), Before::Made),
        ];
        assert_eq!(first(&alone, Some(b"m"), Some(b"m")), Some(&b"c"[..]));
        // A made node that is the root is held.
        let first_node = [node(b"m", Some(none), Before::Made)];
        assert_eq!(first(&first_node, Some(b"m"), None), None);
        // A node that is made and removed again is no record.
        let never = [node(b"x", None, Before::Made)];
        assert_eq!(first(&never, Some(b"m"), Some(b"m")), None);
        // A link that is taken: the child is removed, or hangs under
        // another node that is stated, or is the root now, or is left.
        let taken = |rest: &[Node], root: &'static [u8]| {
            let mut nodes = vec![node(b"m", Some(none), linked(Some(b"c"), None))];
            nodes.extend_from_slice(rest);
            first(&nodes, Some(root), Some(b"m")).map(<[u8]>::to_vec)
        };
        assert_eq!(taken(&[], b"m"), Some(b"c".to_vec()));
        assert_eq!(taken(&[node(b"c", None, linked(None, None))], b"m"), None);
        let under = node(b"p", Some([Some(b"c"), None]), Before::Made);
        assert_eq!(
            taken(std::slice::from_ref(&under), b"m"),
            Some(b"p".to_vec())
        );
        let over = node(b"m", Some([None, Some(b"p")]), linked(Some(b"c"), None));
        assert_eq!(first(&[over, under], Some(b"m"), Some(b"m")), None);
        assert_eq!(
            first(
                &[node(b"m", None, linked(Some(b"c"), None))],
                Some(b"c"),
                Some(b"m")
            ),
            None
        );
        // A node that is removed with a child that stays where it is.
        let removed = [node(b"m", None, linked(Some(b"c"), Some(b"d")))];
        assert_eq!(first(&removed, Some(b"c"), Some(b"m")), Some(&b"d"[..]));
        // Another root: the root before is linked by the new one, or is
        // removed, or is left.
        let over = [node(b"n", Some([Some(b"m"), None]), Before::Made)];
        assert_eq!(first(&over, Some(b"n"), Some(b"m")), None);
        let beside = [node(b"n", Some(none), Before::Made)];
        assert_eq!(first(&beside, Some(b"n"), Some(b"m")), Some(&b"m"[..]));
        let instead = [
            node(b"n", Some(none), Before::Made),
            node(b"m", None, linked(None, None)),
        ];
        assert_eq!(first(&instead, Some(b"n"), Some(b"m")), None);
        // A Merk that is left with no node.
        assert_eq!(
            first(&[node(b"m", None, linked(None, None))], None, Some(b"m")),
            None
        );
        assert_eq!(first(&[], None, Some(b"m")), Some(&b"m"[..]));
        // A key under which one node goes and another is made, linked.
        let again = [
            node(b"m", Some([Some(b"c"), None]), linked(Some(b"c"), None)),
            node(b"c", None, linked(None, None)),
            node(b"c", Some(none), Before::Made),
        ];
        assert_eq!(first(&again, Some(b"m"), Some(b"m")), None);
        // The same with the record over the key not stated: that
        // record links the node that is gone, and the node that is
        // made hangs under nothing.
        let apart = [
            node(b"c", None, linked(None, None)),
            node(b"c", Some(none), Before::Made),
        ];
        assert_eq!(first(&apart, Some(b"m"), Some(b"m")), Some(&b"c"[..]));
        // A record that was not found where the commit names it.
        let lost = [node(b"m", Some(none), Before::Unknown)];
        assert_eq!(first(&lost, Some(b"m"), Some(b"m")), Some(&b"m"[..]));
    }
}
