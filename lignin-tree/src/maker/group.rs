//! What the maker of one group is given: the changes that the commits of a
//! group made, in the new store's terms.
//!
//! The maker reads no layer and no log. Whoever has a group gives it as a
//! [`Group`]: the writer from its layer, a test from maps. Everything is
//! borrowed, so nothing is copied only to be handed over.
//!
//! # What a group holds
//!
//! - **G1. An entry for each node that the group changed, by the node's
//!   identity.** It says where the node's record lies in the epoch below,
//!   exactly, or that it has none there, and what became of the node: a
//!   whole record, other hashes, or that it is removed. Only a node that
//!   the group made has no record there.
//! - **G2. A link and a hosted root name their node by its identity,** and
//!   say of it what an entry says: its place in the epoch below, exactly,
//!   or that it has none. A node that has no record in the epoch below
//!   has an entry.
//! - **G3. Every entry but one that says "removed" is reached from a root
//!   that the group names,** through the links and the hosted roots of
//!   entries alone. An entry that only states hashes links what its
//!   record in the epoch below links. So every record on the way to an
//!   entry has an entry, also one that nothing changed in: an entry that
//!   states no hash says so. The record that named a removed node in
//!   the epoch below has an entry too: it names the node no more, or is
//!   removed itself.
//! - **G4. The entries come in the order of their identities,** so that
//!   the same group gives the same pages.
//! - **G5. An entry states the generation of its node's Merk,** which is
//!   the generation of the Merk it is reached in. The Merk of a removed
//!   node whose value lay outside its record is one that the group
//!   reaches or names as a root, also where no node of it is left: what
//!   shared a page with that value may have to be found.
//! - **G6. The flat rows that the group changed come in the order of
//!   their keys, each once.** A row says its value, or that it is
//!   removed.
//! - **G7. The row that names a root is the maker's to write.** A root
//!   of the group says the key of its row and what the row holds beside
//!   the root: the maker puts the row with the place the root's record
//!   has after the group, and with whether every value of the Merk lies
//!   in value pages of its own. Such a row is not among the rows of G6,
//!   and no row of G6 that has a value names a root: none is a drop
//!   record, and none an entry among the namespaces that says no element
//!   hosts its Merk. A root that has a node states its row, and the root
//!   Merk's states it always. A root with no node that states no row is
//!   of a Merk that ended: nothing names the Merk after the group, the
//!   maker writes no row for it, and where a row named it the group
//!   removes that row among the rows of G6.
//! - **G8. The root Merk is among the roots of every group, once,** also
//!   where the group changed nothing of it: the top of the spine is
//!   named from its root in every write-back.
//!
//! # What the maker holds a group to
//!
//! The maker refuses a group by the name of the rule it breaks
//! ([`GroupFault`](super::GroupFault)) wherever what it is given, and the
//! pages it reads to lay the group out, show the breach. It reads one
//! kind of page to look for one: the page of a place that a stated
//! record names of a node with no entry, where nothing that it read says
//! that the node lies there. It sees:
//!
//! - G4, G6 and G8 whole, and of G7 every key and every row that is
//!   stated.
//! - Of every entry that does not say "removed": that it is reached, and
//!   once, in a Merk of the generation it states, at the place that what
//!   names it says, and that the record at that place is its node's (G1,
//!   G2, G3, G5).
//! - Of a node that a stated record names and that has no entry: that no
//!   entry of another node lies at the place said of it, and, where
//!   the walk of the group reads a page that holds the place, that the
//!   record there is the node's (G2). Each name of a record is held by
//!   itself: its two links, and the root of each Merk that it hosts.
//!   The walk reads the page for another record of the group, or
//!   behind that for the place alone
//!   ([`MakeReport::places_read`](super::MakeReport::places_read)). It
//!   is not read for the place alone where a record that the group
//!   states anew or removes named that place in the epoch below by the
//!   same link, with the length of the key, the heights and the hash,
//!   or as the root of the same Merk: the pages have at that place the
//!   node that they linked so, and the node is taken there unread. One
//!   node is taken so for a place: the page is read for another node
//!   that is said there. A page that is read later, where the records
//!   are laid out anew, shows nothing of this.
//! - Of every record that is in memory before the records lie where
//!   they stay, one that the group states or one as its page has it:
//!   that no two records in memory name it. A record that no record
//!   names is not refused: a root of the group names its node, or
//!   nothing does.
//! - Of a removed node: its generation, wherever the record that named
//!   it in the epoch below has an entry (G5); and a record that stays
//!   and names it, where that record's page is read (G3).
//!
//! It does not see, and takes as it is given:
//!
//! - that a node stated with no record in the epoch below has none there
//!   (G1);
//! - the identity that is said of a node with no entry, where a record
//!   that the group states anew or removes named its place by the same
//!   link, or as the root of the same Merk, and the walk of the group
//!   reads no page that holds the place, for a record of the group or
//!   for another place: the pages name a node by its place, and the
//!   place is one that was named so. A group that says
//!   one node there, and another than the pages have, is not refused
//!   for the place, and the record that a layout of it makes links the
//!   node of the pages (G2);
//! - that no second record names a node, where the page of its record
//!   or of a record that names it is not read, or is first read for
//!   the values, when every record lies where it stays (G1);
//! - that no record names a node that a root of the group names, where
//!   the node has no entry or the walk from the roots does not pass
//!   that record. This is of the names of a node alone: a Merk that a
//!   root of the group names and that a record which the walk passes
//!   hosts is refused as a Merk that is named twice (G1);
//! - that the record which named a removed node has an entry, where that
//!   record's page is not read (G3);
//! - the generation of a removed node that was the root of a Merk no
//!   record hosted (G5);
//! - that the row of a Merk that ended is removed, and that a root
//!   stated with no node has none (G7).
//!
//! What the maker makes of a group that breaks a rule where it does not
//! see it need not be a store.

use lignin_format::{
    v2::{
        spine::{Heights, ValueKind},
        Columns, Counter, Generation, Hash, Identity, NodePlace,
    },
    CommitVersion,
};

/// A node that a link, a hosted root or a root of the group names (G2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Named {
    /// The node.
    pub identity: Identity,
    /// The place of its record in the epoch below, or `None` for a node
    /// that has none there.
    pub at: Option<NodePlace>,
}

/// A link of a record that an entry states.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkBy<'a> {
    /// The child.
    pub child: Named,
    /// The length of the child's key.
    pub key_len: u8,
    /// The heights under the child.
    pub heights: Heights,
    /// The child's hash.
    pub hash: &'a Hash,
    /// The aggregate of the subtree under the child, in Merk's own bytes.
    pub aggregate: &'a [u8],
}

/// A Merk that the element of a node hosts, as an entry states it.
///
/// Whether every value of the Merk lies in value pages of its own is not
/// stated: that is of the image, and the maker says it anew with each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MerkBy {
    /// The type of the tree, as the one byte its writer gives it.
    pub tree_type: u8,
    /// The generation of the subtree.
    pub generation: Generation,
    /// The Merk holds a record that no node links.
    pub unlinked: bool,
    /// The Merk's root, or `None` for a Merk with no node.
    pub root: Option<Named>,
}

/// What hangs under a node, as an entry states it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostingBy<'a> {
    /// What the node's record in the epoch below has, and nothing for a
    /// node with no record there.
    Kept,
    /// Nothing.
    Nothing,
    /// A subtree, though the node's element is no tree.
    Under,
    /// These Merks, by position: one to four.
    Merks(&'a [MerkBy]),
}

/// The value of a record that an entry states.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueBy<'a> {
    /// The value that the node's record in the epoch below has.
    Kept,
    /// These bytes, of an element of this kind.
    Stated(&'a [u8], ValueKind),
}

/// A whole record, as an entry states it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordBy<'a> {
    /// The node's key.
    pub key: &'a [u8],
    /// The link to the left child.
    pub left: Option<LinkBy<'a>>,
    /// The link to the right child.
    pub right: Option<LinkBy<'a>>,
    /// The node's feature with its aggregate, in Merk's own bytes.
    pub feature: &'a [u8],
    /// The hash of the value, or `None` where the record goes without
    /// it: its writer made it from the value alone.
    pub value_hash: Option<&'a Hash>,
    /// What hangs under the node.
    pub hosting: HostingBy<'a>,
    /// The value.
    pub value: ValueBy<'a>,
}

/// What became of a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change<'a> {
    /// This record.
    Record(RecordBy<'a>),
    /// The record of the epoch below with other hashes: each that is
    /// given takes the place of the one the record has.
    Hashes {
        /// The left child's hash.
        left: Option<&'a Hash>,
        /// The right child's hash.
        right: Option<&'a Hash>,
        /// The hash of the value.
        value_hash: Option<&'a Hash>,
    },
    /// The node is gone.
    Removed,
}

/// What a group holds of one node (G1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryBy<'a> {
    /// The node.
    pub identity: Identity,
    /// The generation of the node's Merk (G5).
    pub generation: Generation,
    /// The place of its record in the epoch below, or `None` for a node
    /// that has none there.
    pub at: Option<NodePlace>,
    /// What became of it.
    pub change: Change<'a>,
}

/// What names the root of a Merk that no record hosts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootKind {
    /// The root Merk: its entry among the namespaces.
    Base,
    /// A Merk that no element hosts: its entry among the namespaces.
    Unhosted,
    /// A subtree that was dropped: its drop record.
    Dropped,
}

/// The flat row that names a root, without the root (G7): an entry among
/// the namespaces, or a drop record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RootRow<'a> {
    /// The key of the row.
    pub key: &'a [u8],
    /// The type of the tree, as the one byte its writer gives it.
    pub tree_type: u8,
    /// The columns that hold records of the Merk's namespace.
    pub columns: Columns,
    /// The Merk holds a record that no node links.
    pub unlinked: bool,
}

/// A flat row that a group changed (G6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowBy<'a> {
    /// The key of the row.
    pub key: &'a [u8],
    /// Its value, or `None` for a row that is removed.
    pub value: Option<&'a [u8]>,
}

/// A root that the group names: the root of a Merk that no record hosts,
/// as the group's last commit has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RootBy<'a> {
    /// What names the root.
    pub kind: RootKind,
    /// The generation of the Merk.
    pub generation: Generation,
    /// Whether every value of the Merk lay in value pages of its own, as
    /// what names the root said in the epoch below: `false` where nothing
    /// said it. Of a Merk that the bulk builder laid out over a load,
    /// whose pages a commit adopted and which nothing named since, the
    /// builder said it when it placed the root
    /// ([`Placed::own_value_pages`](super::Placed)), and a group may
    /// state that here. The maker starts from what is stated and says
    /// anew what holds after the group (`v2-maker.md`, M55): where this
    /// is `false`, it is set anew only of a Merk that is read whole.
    pub own_value_pages: bool,
    /// The root, or `None` for a Merk with no node.
    pub root: Option<Named>,
    /// The row that names the root, or `None` for a Merk that ended:
    /// one with no node that nothing names after the group (G7).
    pub row: Option<RootRow<'a>>,
}

/// The changes of one group.
pub trait Group {
    /// The commit that the group ends with.
    fn covers(&self) -> CommitVersion;

    /// The identity counter after that commit.
    fn counter(&self) -> Counter;

    /// The entry of the node `identity`, if the group has one.
    fn entry(&self, identity: Identity) -> Option<EntryBy<'_>>;

    /// Every entry, in the order of the identities (G4).
    fn entries(&self) -> impl Iterator<Item = EntryBy<'_>> + '_;

    /// The roots that the group names, the root Merk's among them (G8),
    /// in an order that is the group's:
    /// the maker answers with the new place of each in that order, and
    /// with whether every value of its Merk lies in value pages of the
    /// Merk's own.
    fn roots(&self) -> impl Iterator<Item = RootBy<'_>> + '_;

    /// The flat rows that the group changed, in the order of their keys
    /// (G6).
    fn rows(&self) -> impl Iterator<Item = RowBy<'_>> + '_;
}
