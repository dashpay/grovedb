//! The record of a node as the layer holds it.

use std::sync::{Arc, OnceLock};

use lignin_format::v2::spine::Lengths;

use super::ids::{Generation, Identity};
use lignin_format::{
    v2::{PageNumber, Slot},
    CellAddress, PageId, SlotId,
};

use crate::{
    inline::InlineBytes,
    node::{Lease, NodeHandle},
};

/// Where the record of a node lies in the pages under the layer: a page
/// number and a slot. A place that is kept outside a page is a hint: the
/// pages are written again and a record moves, so whoever follows one
/// holds the record there to the identity it looks for.
pub type Place = lignin_format::v2::NodePlace;

/// What names a node outside a page: its identity, and where its record
/// was last seen. The identity is the name. The place is a hint, and a
/// node that has no record in a page yet has none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Handle {
    /// The node.
    pub identity: Identity,
    /// Where its record was last seen.
    pub place: Option<Place>,
}

impl Handle {
    /// The node `identity`, whose record was last seen at `place`.
    pub const fn at(identity: Identity, place: Place) -> Self {
        Self {
            identity,
            place: Some(place),
        }
    }

    /// The node `identity`, which has no record in a page.
    pub const fn of_no_cell(identity: Identity) -> Self {
        Self {
            identity,
            place: None,
        }
    }

    /// Whether the handle is of a node with no record in a page, as far
    /// as whoever made the handle knew.
    pub const fn has_no_cell(&self) -> bool {
        self.place.is_none()
    }

    /// The handle as the seams of a batch carry it: a [`NodeHandle`]
    /// under the lease that no reader of the pages of the store beside
    /// this one is given ([`Lease::NO_CELL`]), so nothing follows it as
    /// a place of that store. [`Self::of_carried`] reads it back.
    pub fn carried(self) -> NodeHandle {
        let (page, slot, placed) = match self.place {
            Some(place) => (place.page().get(), place.slot().index(), PLACED),
            None => (1, 0, 0),
        };
        let page = PageId::new(page).unwrap_or(PageId::MIN);
        let slot = SlotId::from_index(slot).unwrap_or(SlotId::MIN);
        let address = CellAddress::new(page, slot);
        NodeHandle::of(address, self.identity.get() | placed, Lease::NO_CELL)
    }

    /// The handle that `at` carries ([`Self::carried`]), or `None` for a
    /// handle of another kind: one of a cell of the store beside this
    /// one names no node here.
    pub fn of_carried(at: NodeHandle) -> Option<Self> {
        if !at.has_no_cell() {
            return None;
        }
        let identity = Identity::new(at.departures() & !PLACED)?;
        let place = match at.departures() & PLACED != 0 {
            true => {
                let page = PageNumber::new(at.page().get())?;
                Some(Place::new(page, Slot::new(at.slot().index())?))
            }
            false => None,
        };
        Some(Self { identity, place })
    }
}

/// The bit of a carried handle that says that it holds a place.
const PLACED: u64 = 1 << 63;

/// A hash of Merk: of a value, of a key with its value, or of a child.
pub type Hash = [u8; 32];

/// The key of a node: in place up to 38 bytes.
pub type Key = InlineBytes<38>;

/// The feature of a node or the aggregate of a link, as Merk gave the
/// bytes: in place up to 30 bytes.
pub type Small = InlineBytes<30>;

/// Room in a record that holds nothing: a place of the new store takes
/// fewer bytes than a handle of the store beside it did, and the size
/// that a record is allocated at is one that was measured ([`Record`]).
/// A field that a record gains takes its bytes from here.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Spare([u64; 6]);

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
    pub hint: Option<Place>,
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

/// The root of a Merk, as the statement of its generation names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Root {
    /// The identity of the root node.
    pub identity: Identity,
    /// Where its cell was last seen, as a hint.
    pub hint: Option<Place>,
    /// Its key.
    pub key: Key,
}

/// What is said of the root of a Merk that the element of a node hosts.
/// The record of the host does not say it: it names the Merk by its
/// generation, and the root is stated with that generation alone.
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
    /// The 32 bytes that named the Merk's subtree when the record was
    /// stated. A move of a subtree above takes the Merk to another
    /// prefix and writes no node of it, so no reader may find a Merk
    /// by these bytes: a Merk is found by its generation.
    pub subtree: [u8; 32],
    /// The Merk's generation.
    pub generation: Generation,
    /// Its tree type, as the bytes that the write which entered it gave,
    /// where an entry entered it: `None` for a Merk that the pages
    /// under the layer have.
    pub tree_type: Option<Small>,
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

/// What a transaction changed of a node since the record that its commit
/// is laid over: the fields that a change entry of the log can name
/// (`docs/lignindb/v2-log.md`, 4.4), or the whole record, and whether
/// the value. It is the union over every write of the transaction to
/// the node, and a note beside the record as [`Brought`] is: it is
/// equal to every other, and says nothing once the record is committed.
#[derive(Debug, Clone, Copy, Default)]
pub struct Changed(u16);

impl Changed {
    /// Nothing.
    pub const NOTHING: Self = Self(0);
    /// The hash of the left child.
    pub const LEFT_HASH: Self = Self(1);
    /// The hash of the right child.
    pub const RIGHT_HASH: Self = Self(1 << 1);
    /// The hash of the node's value.
    pub const VALUE_HASH: Self = Self(1 << 2);
    /// The heights of the left child's subtrees.
    pub const LEFT_HEIGHTS: Self = Self(1 << 3);
    /// The heights of the right child's subtrees.
    pub const RIGHT_HEIGHTS: Self = Self(1 << 4);
    /// The aggregate under the left child.
    pub const LEFT_AGGREGATE: Self = Self(1 << 5);
    /// The aggregate under the right child.
    pub const RIGHT_AGGREGATE: Self = Self(1 << 6);
    /// The node's feature.
    pub const FEATURE: Self = Self(1 << 7);
    /// More than a change entry names: the record is written whole.
    pub const WHOLE: Self = Self(1 << 8);
    /// The value, with which the record is written whole.
    pub const VALUE: Self = Self(1 << 8 | 1 << 9);

    /// Both.
    #[must_use]
    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Whether everything of `other` is of this.
    pub const fn has(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether nothing changed.
    pub const fn is_nothing(self) -> bool {
        self.0 == 0
    }

    /// Whether the record is written whole.
    pub const fn is_whole(self) -> bool {
        self.has(Self::WHOLE)
    }

    /// Whether the three hashes alone changed, or nothing.
    pub const fn is_hashes_alone(self) -> bool {
        self.0 & !(Self::LEFT_HASH.0 | Self::RIGHT_HASH.0 | Self::VALUE_HASH.0) == 0
    }

    /// Whether something changed that the length of Merk's record of the
    /// node is made from: the aggregate of a link, the feature, or more
    /// than a change entry names, which is where a child is gained, lost
    /// or another, and where the value is another.
    pub const fn bears_on_length(self) -> bool {
        let bearing =
            Self::LEFT_AGGREGATE.0 | Self::RIGHT_AGGREGATE.0 | Self::FEATURE.0 | Self::WHOLE.0;
        self.0 & bearing != 0
    }
}

impl PartialEq for Changed {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Changed {}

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
/// that (`tests::a_record_with_its_counts_is_allocated_at_520_bytes`).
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
    pub cell: Option<Place>,
    /// The bytes of the cell's value, where the value is the cell's and a
    /// reader brought them.
    pub brought: Brought,
    /// The Merks the node's element hosts.
    pub hosts: Hosts,
    /// What the transaction that holds the record changed of the node.
    pub changed: Changed,
    /// Whether Merk's record of the node may be of another length than
    /// its page states: a write since the page gave the node another
    /// child, another number of a link or of its feature, or a value of
    /// another length ([`Self::may_differ_in_length`]). Like a value
    /// that is not the cell's it stays with the records of the node
    /// until its page is written again, and a reader of rows has such a
    /// node from the layer.
    pub other_length: bool,
    /// Room that holds nothing ([`Spare`]).
    pub spare: Spare,
}

impl Record {
    /// The link on one side.
    pub const fn link(&self, left: bool) -> Option<&Link> {
        match left {
            true => self.left.as_ref(),
            false => self.right.as_ref(),
        }
    }

    /// What this record differs from `before` in, which is a record of
    /// the same node: the fields that a change entry names, or the whole
    /// record where it differs in more, and the value where it differs in
    /// that. The hash of the key with the value follows from the hash of
    /// the value and is not asked.
    pub fn changed_since(&self, before: &Self) -> Changed {
        /// What a link differs in, of the three bits that are given for
        /// its hash, its heights and its aggregate: `None` where it is a
        /// link to another child, or one of the two is none.
        #[inline]
        fn side(ours: Option<&Link>, theirs: Option<&Link>, bits: [Changed; 3]) -> Option<Changed> {
            match (ours, theirs) {
                (None, None) => Some(Changed::NOTHING),
                (Some(ours), Some(theirs))
                    if ours.child == theirs.child && ours.key == theirs.key =>
                {
                    let mut changed = Changed::NOTHING;
                    if ours.side.hash != theirs.side.hash {
                        changed = changed.with(bits[0]);
                    }
                    if ours.side.heights != theirs.side.heights {
                        changed = changed.with(bits[1]);
                    }
                    if ours.side.aggregate != theirs.side.aggregate {
                        changed = changed.with(bits[2]);
                    }
                    Some(changed)
                }
                _ => None,
            }
        }
        if self.value_len != before.value_len || self.value != before.value {
            return Changed::VALUE;
        }
        if self.key != before.key || self.hosts != before.hosts {
            return Changed::WHOLE;
        }
        const LEFT: [Changed; 3] = [
            Changed::LEFT_HASH,
            Changed::LEFT_HEIGHTS,
            Changed::LEFT_AGGREGATE,
        ];
        const RIGHT: [Changed; 3] = [
            Changed::RIGHT_HASH,
            Changed::RIGHT_HEIGHTS,
            Changed::RIGHT_AGGREGATE,
        ];
        let left = side(self.left.as_ref(), before.left.as_ref(), LEFT);
        let right = side(self.right.as_ref(), before.right.as_ref(), RIGHT);
        let (Some(left), Some(right)) = (left, right) else {
            return Changed::WHOLE;
        };
        let mut changed = left.with(right);
        if self.value_hash != before.value_hash {
            changed = changed.with(Changed::VALUE_HASH);
        }
        if self.feature != before.feature {
            changed = changed.with(Changed::FEATURE);
        }
        changed
    }

    /// Whether this record differs from `page` in its three hashes alone:
    /// the hash of its value and the hashes of its two children. Such a
    /// record is an entry among the hashes; any other change is an edit
    /// of the record.
    pub fn differs_in_hashes_alone(&self, page: &Self) -> bool {
        self.changed_since(page).is_hashes_alone()
    }

    /// The lengths that the length of Merk's own record of the node is
    /// made from (`docs/lignindb/v2-spine-page.md`, R9). A feature and
    /// an aggregate of no bytes count one byte, as one that a page does
    /// not write out does.
    pub fn lengths(&self) -> Lengths {
        let links = [self.left.as_ref(), self.right.as_ref()];
        let mut lengths = Lengths {
            links: 0,
            child_keys: 0,
            aggregates: 0,
            feature: self.feature.len().max(1),
            value: self.value_len as usize,
        };
        for link in links.into_iter().flatten() {
            lengths.links += 1;
            lengths.child_keys += link.key.len();
            lengths.aggregates += link.side.aggregate.len().max(1);
        }
        lengths
    }

    /// The length of Merk's own record of the node as the record's own
    /// lengths give it (R9), which is what a read of the node is charged.
    ///
    /// It is Merk's where the feature and the aggregates are Merk's own
    /// bytes, as the pages of the second version of the format hold
    /// them. A tree page holds them at their full width
    /// (`docs/lignindb/tree-page.md`, TP12): over tree pages the length
    /// is Merk's in a tree that counts and sums nothing, and the store's
    /// to measure in any other.
    pub fn merk_record_len(&self) -> u64 {
        self.lengths().merk_record_len()
    }

    /// Whether Merk's record of the node may be of another length than
    /// that of `before`, a record of the same node: a child gained or
    /// lost, a child's key of another length, other bytes of a link's
    /// aggregate or of the feature, or a value of another length.
    ///
    /// The bytes of an aggregate and of the feature are compared, and
    /// not their lengths: where they stand at their full width
    /// ([`Self::merk_record_len`]) a number that changed may be one
    /// that Merk writes with more bytes or fewer. So this says yes for
    /// every record whose length is another, and for some whose length
    /// is the same.
    pub fn may_differ_in_length(&self, before: &Self) -> bool {
        fn of(link: Option<&Link>) -> Option<(usize, &Small)> {
            link.map(|link| (link.key.len(), &link.side.aggregate))
        }
        self.value_len != before.value_len
            || self.feature != before.feature
            || of(self.left.as_ref()) != of(before.left.as_ref())
            || of(self.right.as_ref()) != of(before.right.as_ref())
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
    Removed(Arc<(Key, Option<Place>)>),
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

    /// A link to the child under `key`, with `aggregate`.
    fn link(key: &[u8], aggregate: &[u8]) -> Link {
        Link {
            child: None,
            hint: None,
            key: Key::new(key),
            side: Side {
                hash: [0; 32],
                heights: (1, 0),
                aggregate: Small::new(aggregate),
            },
        }
    }

    /// A record with a value of ten bytes that its cell has.
    fn record(left: Option<Link>, right: Option<Link>, feature: &[u8]) -> Record {
        Record {
            key: Key::new(b"node"),
            feature: Small::new(feature),
            value_hash: [1; 32],
            kv_hash: [2; 32],
            left,
            right,
            value: Value::Cell,
            value_len: 10,
            cell: None,
            brought: Brought::default(),
            hosts: Hosts::Cell,
            changed: Changed::NOTHING,
            other_length: false,
            spare: Default::default(),
        }
    }

    /// R9 of the spine page: two bytes, each link with 35 bytes, the
    /// child's key and the aggregate, the feature, two hashes and the
    /// value, where a feature and an aggregate of no bytes count one.
    #[test]
    fn the_length_of_merks_record_is_made_from_the_records_own_lengths() {
        let leaf = record(None, None, &[0]);
        assert_eq!(leaf.merk_record_len(), 2 + 1 + 64 + 10);
        let one = record(Some(link(b"abc", &[0])), None, &[0]);
        assert_eq!(one.merk_record_len(), 77 + 35 + 3 + 1);
        let both = record(
            Some(link(b"abc", &[0])),
            Some(link(b"right", &[4; 9])),
            &[0],
        );
        assert_eq!(both.merk_record_len(), 116 + 35 + 5 + 9);
        let summed = record(
            Some(link(b"abc", &[0])),
            Some(link(b"right", &[4; 9])),
            &[3; 9],
        );
        assert_eq!(summed.merk_record_len(), 165 + 8);
        let unwritten = record(Some(link(b"abc", &[])), None, &[]);
        assert_eq!(unwritten.merk_record_len(), one.merk_record_len());
        let lengths = both.lengths();
        assert_eq!((lengths.links, lengths.child_keys), (2, 8));
        assert_eq!((lengths.aggregates, lengths.feature), (10, 1));
        assert_eq!(lengths.value, 10);
        let mut long = leaf.clone();
        long.value_len = 70_000;
        assert_eq!(long.merk_record_len(), 67 + 70_000);
    }

    /// The length may be another where a child is gained, lost or of a
    /// key of another length, where an aggregate or the feature has
    /// other bytes and where the value is of another length; it is the
    /// same where hashes and heights change and where another child has
    /// a key of the same length. Each record whose length is another is
    /// one that the change bits say bears on the length.
    #[test]
    fn a_record_may_differ_in_length_where_a_child_a_number_or_the_value_does() {
        let before = record(Some(link(b"abc", &[0])), None, &[0]);
        let mut hashes = before.clone();
        hashes.value_hash = [9; 32];
        let left = hashes.left.as_mut().expect("a left link");
        left.side.hash = [8; 32];
        left.side.heights = (3, 2);
        let another = record(Some(link(b"abd", &[0])), None, &[0]);
        let mut again = before.clone();
        again.left.as_mut().expect("a left link").child = Identity::new(7);
        for same in [&before, &hashes, &another, &again] {
            assert!(!same.may_differ_in_length(&before));
            assert_eq!(same.merk_record_len(), before.merk_record_len());
        }
        assert!(!hashes.changed_since(&before).bears_on_length());

        let gained = record(Some(link(b"abc", &[0])), Some(link(b"x", &[0])), &[0]);
        let lost = record(None, None, &[0]);
        let longer = record(Some(link(b"abcd", &[0])), None, &[0]);
        let counted = record(Some(link(b"abc", &[1, 5])), None, &[0]);
        let featured = record(Some(link(b"abc", &[0])), None, &[1, 5]);
        for other in [&gained, &lost, &longer, &counted, &featured] {
            assert!(other.may_differ_in_length(&before));
            assert!(before.may_differ_in_length(other));
            assert_ne!(other.merk_record_len(), before.merk_record_len());
            assert!(other.changed_since(&before).bears_on_length());
        }
        // A number at its full width: the bytes are others, the lengths
        // are not, and Merk's own bytes may be of another length.
        let (few, many) = ([1u8, 5, 0, 0], [1u8, 5, 9, 0]);
        let small = record(Some(link(b"abc", &few)), None, &few);
        let large = record(Some(link(b"abc", &many)), None, &few);
        let other_feature = record(Some(link(b"abc", &few)), None, &many);
        for other in [&large, &other_feature] {
            assert!(other.may_differ_in_length(&small));
            assert_eq!(other.merk_record_len(), small.merk_record_len());
            assert!(other.changed_since(&small).bears_on_length());
        }
        let mut longer_value = before.clone();
        longer_value.value_len = 11;
        assert!(longer_value.may_differ_in_length(&before));
        assert!(longer_value.changed_since(&before).bears_on_length());
    }
}
