//! The record of a node as the layer holds it.

use std::sync::{Arc, OnceLock};

use super::ids::{Generation, Identity};
use crate::{inline::InlineBytes, node::NodeHandle};

/// A hash of Merk: of a value, of a key with its value, or of a child.
pub type Hash = [u8; 32];

/// The key of a node: in place up to 38 bytes.
pub type Key = InlineBytes<38>;

/// The feature of a node or the aggregate of a link, as Merk gave the
/// bytes: in place up to 30 bytes.
pub type Small = InlineBytes<30>;

/// What a link states of the child it leads to, beside which node that
/// is: Merk's hash part of the link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Side {
    /// The child's hash.
    pub hash: Hash,
    /// The heights of the child's two subtrees.
    pub heights: (u8, u8),
    /// The child's aggregate.
    pub aggregate: Small,
}

/// A link of a record: the child by its identity and its key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    /// The child's identity, or `None` for a link that names its child
    /// by the key alone: no node was under that key when the record was
    /// written, and whoever follows the link looks for the key.
    pub child: Option<Identity>,
    /// Where the child's cell was last seen, as a hint: a reader follows
    /// it only while the cell there has this identity.
    pub hint: Option<NodeHandle>,
    /// The child's key.
    pub key: Key,
    /// What the link states of the child.
    pub side: Side,
}

/// The value of a record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    /// The value that the node's cell has: no entry of the layer states
    /// one.
    ///
    /// It is read from the page, so it says what the node's value is
    /// only while that page holds the cell as it was. Whoever writes
    /// pages again under entries has to make such a value bytes first,
    /// in every entry that keeps it: also in one that a transaction
    /// holds, and in one that an undo list holds behind a newer entry of
    /// the same node, which a rewind brings back.
    Cell,
    /// These bytes: an entry states them, this one or an older one of the
    /// same node, which shares them.
    Bytes(Arc<[u8]>),
}

/// The root of a Merk, as the record of its host names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Root {
    /// The identity of the root node.
    pub identity: Identity,
    /// Where its cell was last seen, as a hint.
    pub hint: Option<NodeHandle>,
    /// Its key.
    pub key: Key,
}

/// What the record of a host says of the root of a Merk it hosts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostedRoot {
    /// No entry states it: the root is the one that the pages under the
    /// layer have for the Merk, and for a Merk that they do not have it
    /// is found by its key.
    Pages,
    /// The Merk has no node.
    Empty,
    /// This node.
    Node(Root),
}

/// A Merk that the element of a node hosts, as the node's record states
/// it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedMerk {
    /// The 32 bytes that name the Merk's subtree.
    pub subtree: [u8; 32],
    /// The Merk's generation.
    pub generation: Generation,
    /// Its tree type, as the bytes that the write which entered it gave,
    /// where an entry entered it: `None` for a Merk that the pages
    /// under the layer have.
    pub tree_type: Option<Small>,
    /// Its root.
    pub root: HostedRoot,
    /// Whether the Merk may hold a record that its tree does not reach.
    pub unreached: bool,
}

/// The Merks that the element of a node hosts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hosts {
    /// Those that the node's cell has, and none for a node with no cell:
    /// no entry states them.
    ///
    /// It is read from the page, as [`Value::Cell`] is, and whoever
    /// writes pages again under entries has the same to do for it.
    Cell,
    /// These, by position. They are behind one pointer: a record is
    /// allocated for every written node, and few state any
    /// ([`Record`], on its size).
    These(Arc<Vec<HostedMerk>>),
}

impl Hosts {
    /// The Merks `hosted`, by position, as a record states them.
    pub fn these(hosted: Vec<HostedMerk>) -> Self {
        Self::These(Arc::new(hosted))
    }
}

/// The bytes of the value that a node's cell has, once a reader brought
/// them from the page: a note beside a record, and no part of what the
/// record states. It is equal to every other, so two records are compared
/// by what they state, and a record that is made from another to keep its
/// value takes the note with it.
#[derive(Debug, Clone, Default)]
pub struct Brought(OnceLock<Arc<[u8]>>);

impl Brought {
    /// The bytes, where a reader brought them.
    pub fn get(&self) -> Option<&Arc<[u8]>> {
        self.0.get()
    }

    /// Keeps `bytes` where none are kept yet.
    pub fn keep(&self, bytes: Arc<[u8]>) {
        let _ = self.0.set(bytes);
    }
}

impl PartialEq for Brought {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Brought {}

/// The whole record of a node.
///
/// A record is allocated for every node that a transaction writes, and
/// lives as long as the layer holds it. With the two counts of its
/// `Arc` it is 520 bytes: a size that the buffers of 512 bytes which a
/// writer frees all the time are allocated at, so a new record takes
/// the place one of them left. Sixteen bytes more put it into a size
/// that nothing frees, and each record was then cut from fresh memory:
/// 26 thousand instructions more for a document created on Linux with
/// glibc, measured. A field that grows the record is weighed against
/// that ([`tests::a_record_with_its_counts_is_allocated_at_520_bytes`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    /// The node's key.
    pub key: Key,
    /// The node's feature with its aggregate.
    pub feature: Small,
    /// The hash of the node's value.
    pub value_hash: Hash,
    /// The hash of the node's key with its value hash.
    pub kv_hash: Hash,
    /// The link to the left child.
    pub left: Option<Link>,
    /// The link to the right child.
    pub right: Option<Link>,
    /// The node's value.
    pub value: Value,
    /// The length of the node's value, wherever its bytes are.
    pub value_len: u32,
    /// The node's cell in the pages under the layer, if it has one.
    pub cell: Option<NodeHandle>,
    /// The bytes of the cell's value, where the value is the cell's and a
    /// reader brought them.
    pub brought: Brought,
    /// The Merks the node's element hosts.
    pub hosts: Hosts,
}

impl Record {
    /// The link on one side.
    pub const fn link(&self, left: bool) -> Option<&Link> {
        match left {
            true => self.left.as_ref(),
            false => self.right.as_ref(),
        }
    }

    /// Whether this record differs from `page` in its three hashes alone:
    /// the hash of its value and the hashes of its two children. The hash
    /// of the key with the value follows from the first and is not asked.
    /// Such a record is an entry among the hashes; any other change is an
    /// edit of the record.
    pub fn differs_in_hashes_alone(&self, page: &Self) -> bool {
        #[inline]
        fn same(ours: Option<&Link>, theirs: Option<&Link>) -> bool {
            match (ours, theirs) {
                (None, None) => true,
                (Some(ours), Some(theirs)) => {
                    ours.child == theirs.child
                        && ours.key == theirs.key
                        && ours.side.heights == theirs.side.heights
                        && ours.side.aggregate == theirs.side.aggregate
                }
                _ => false,
            }
        }
        self.key == page.key
            && self.feature == page.feature
            && self.value_len == page.value_len
            && self.value == page.value
            && self.hosts == page.hosts
            && same(self.left.as_ref(), page.left.as_ref())
            && same(self.right.as_ref(), page.right.as_ref())
    }
}

/// What a part or a group holds of one node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    /// The node's record, which differs from its page's in more than its
    /// hashes, or has no page.
    Record(Arc<Record>),
    /// The node's record, which differs from its page's in its hashes
    /// alone.
    Hashes(Arc<Record>),
    /// The node is gone. Its key, and its cell if it had one.
    Removed(Arc<(Key, Option<NodeHandle>)>),
}

impl Entry {
    /// The record, of a node that is not gone.
    pub const fn record(&self) -> Option<&Arc<Record>> {
        match self {
            Self::Record(record) | Self::Hashes(record) => Some(record),
            Self::Removed(_) => None,
        }
    }

    /// Whether the entry is among the hashes: a reader that asks for no
    /// hash has no use for it.
    pub const fn is_hashes(&self) -> bool {
        matches!(self, Self::Hashes(_))
    }

    /// The key of the node.
    pub fn key(&self) -> &[u8] {
        match self {
            Self::Record(record) | Self::Hashes(record) => &record.key,
            Self::Removed(gone) => &gone.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The size that the allocation of a record is measured at
    /// ([`Record`]).
    #[test]
    fn a_record_with_its_counts_is_allocated_at_520_bytes() {
        let counts = 2 * std::mem::size_of::<usize>();
        assert_eq!(std::mem::size_of::<Record>() + counts, 520);
        assert_eq!(std::mem::size_of::<Hosts>(), std::mem::size_of::<usize>());
    }
}
