//! Why the maker did not make a page.

use std::fmt;

use lignin_format::v2::{Error as FormatError, Fault, Generation, Identity, NodePlace, PageNumber};

use lignin_store::v2::Error as StoreError;

/// Why a stream of nodes is no Merk: what a node says of its children is
/// not what the stream holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShapeError {
    /// A node names a left child, and no subtree ends right before it.
    NoLeft,
    /// A subtree ends right before a node that names no left child, so
    /// nothing is its parent.
    NoParent,
    /// The left child a node names has other heights than the subtree that
    /// ends right before the node.
    LeftHeights {
        /// The heights the node's link states.
        stated: (u8, u8),
        /// The heights of the subtree's root.
        found: (u8, u8),
    },
    /// The left child a node names has a key of another length than the
    /// node's link states.
    LeftKey {
        /// The length the node's link states.
        stated: u8,
        /// The length of the key of the subtree's root.
        found: u8,
    },
    /// The right child a node names has a key of another length than the
    /// node's link states.
    RightKey {
        /// The length the node's link states.
        stated: u8,
        /// The length of the key of the subtree's root.
        found: u8,
    },
    /// The Merk ended while nodes waited for their right children.
    NoRight {
        /// How many nodes waited.
        waiting: usize,
    },
}

impl fmt::Display for ShapeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoLeft => f.write_str("a node names a left child and no subtree ends before it"),
            Self::NoParent => {
                f.write_str("a subtree ends before a node that names no left child")
            }
            Self::LeftHeights { stated, found } => write!(
                f,
                "a node states the heights {stated:?} of its left child, whose subtrees have {found:?}"
            ),
            Self::LeftKey { stated, found } => write!(
                f,
                "a node states a key of {stated} bytes of its left child, whose key has {found}"
            ),
            Self::RightKey { stated, found } => write!(
                f,
                "a node states a key of {stated} bytes of its right child, whose key has {found}"
            ),
            Self::NoRight { waiting } => {
                write!(f, "the Merk ended while {waiting} nodes waited for a right child")
            }
        }
    }
}

/// What a group is not that the maker of a group was given: the rule of
/// `maker::group` that it breaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupFault {
    /// The entries are not in the order of their identities (G4).
    Order,
    /// An entry that does not say "removed" is reached from no root of
    /// the group (G3).
    Unreached {
        /// The entry's node.
        identity: Identity,
    },
    /// A node is named twice. The walk from the roots reaches an entry
    /// a second time, through a link of a record that it passes. Or two
    /// records in memory name one record while a record may still
    /// move: each of the two is one that the group states or one that
    /// a page holds, and the record that they name is of a node with
    /// an entry or of one without.
    ReachedTwice {
        /// The node.
        identity: Identity,
    },
    /// A link or a root names a node that has no record in the epoch
    /// below, and the group has no entry of it (G2).
    NoEntry {
        /// The node.
        identity: Identity,
    },
    /// What names a node and the node's entry say two places (G1, G2).
    Place {
        /// The node.
        identity: Identity,
    },
    /// The epoch below has no record at the place that is said of a
    /// node, no spine page of that number, or the record of another node
    /// there (G1, G2).
    NoRecord {
        /// The node.
        identity: Identity,
        /// The place that was said of it.
        place: NodePlace,
    },
    /// A record or a root names a node that the group removed.
    Removed {
        /// The node.
        identity: Identity,
    },
    /// An entry keeps what its node's record in the epoch below has,
    /// and the node has no record there.
    NothingKept {
        /// The node.
        identity: Identity,
    },
    /// An entry states the hash of a child that its record does not
    /// link.
    NoLink {
        /// The node.
        identity: Identity,
    },
    /// An entry states another generation than the Merk it is reached in
    /// has, or a removed node's another than the Merk has in which the
    /// epoch below named the node (G5).
    Generation {
        /// The node.
        identity: Identity,
    },
    /// A removed node had its value outside its record, and the group
    /// neither reaches nor names a Merk of the generation its entry
    /// states (G5).
    NoMerk {
        /// The node.
        identity: Identity,
    },
    /// Two records, or a record and a root, name a Merk of one
    /// generation.
    MerkTwice {
        /// The generation.
        generation: Generation,
    },
    /// The rows are not in the order of their keys, a row is given
    /// twice, or a row is given under the key of the row of a root of
    /// the group (G6, G7).
    RowOrder,
    /// A root that has a node, or the root Merk's, states no row (G7).
    NoRow {
        /// The generation of the root's Merk.
        generation: Generation,
    },
    /// The key that a root states for its row is not the key of the row
    /// that names a root of its kind and its generation (G7).
    RowKey {
        /// The generation of the root's Merk.
        generation: Generation,
    },
    /// A row of the group names a root: that row is the maker's to
    /// write (G7).
    RootRow,
    /// The group names the root Merk not once (G8).
    Base {
        /// How often it names it.
        named: usize,
    },
}

impl fmt::Display for GroupFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Order => f.write_str("the entries are not in the order of their identities"),
            Self::Unreached { identity } => {
                write!(f, "the entry of node {identity} is reached from no root")
            }
            Self::ReachedTwice { identity } => write!(f, "node {identity} is named twice"),
            Self::NoEntry { identity } => {
                write!(f, "node {identity} is named with no place and has no entry")
            }
            Self::Place { identity } => write!(
                f,
                "node {identity} is named at another place than its entry says"
            ),
            Self::NoRecord { identity, place } => {
                write!(f, "node {identity} has no record at {place}")
            }
            Self::Removed { identity } => write!(f, "node {identity} is removed and named"),
            Self::NothingKept { identity } => write!(
                f,
                "the entry of node {identity} keeps what a record has, and the node has none"
            ),
            Self::NoLink { identity } => write!(
                f,
                "the entry of node {identity} states the hash of a child it does not link"
            ),
            Self::Generation { identity } => write!(
                f,
                "the entry of node {identity} states another generation than its Merk has"
            ),
            Self::RowOrder => f.write_str(
                "the rows are not in the order of their keys, each once and none of a root",
            ),
            Self::NoRow { generation } => write!(
                f,
                "the root of the Merk of generation {generation} states no row"
            ),
            Self::RowKey { generation } => write!(
                f,
                "the root of the Merk of generation {generation} states a key that is not \
                 its row's"
            ),
            Self::RootRow => f.write_str("a row of the group names a root"),
            Self::Base { named } => write!(f, "the group names the root Merk {named} times"),
            Self::MerkTwice { generation } => {
                write!(f, "the Merk of generation {generation} is named twice")
            }
            Self::NoMerk { identity } => write!(
                f,
                "node {identity} is removed with a value outside its record, and the group \
                 reaches no Merk of its generation"
            ),
        }
    }
}

/// Why the maker stopped.
#[derive(Debug)]
pub enum MakeError {
    /// The store answered a call with an error.
    Store(StoreError),
    /// A page or a record cannot be built from what was given.
    Format(FormatError),
    /// The nodes of a Merk do not form the tree they state.
    Shape(ShapeError),
    /// A Merk, or a Merk a host was given, is not one that this builder
    /// holds: it was ended, hosted or placed before.
    NoSuchMerk,
    /// A node hosts more Merks than a record holds.
    TooManyHosted {
        /// How many it was given.
        given: usize,
    },
    /// The builder was ended while it held a Merk that was not ended, or
    /// one that no host and no call took.
    Unfinished {
        /// The Merks that were not ended.
        open: usize,
        /// The ended Merks that nothing took.
        loose: usize,
    },
    /// The builder stopped at an earlier error and takes nothing more.
    Stopped,
    /// The nodes of a Merk were not given in the order of their keys.
    KeyOrder,
    /// The rows of a flat tree were not given in the order of their keys.
    RowOrder,
    /// A group breaks a rule of groups.
    Group(GroupFault),
    /// The links of a Merk lead from its root through more records than
    /// a Merk is deep. They lead in a round, or the pages hold what no
    /// builder made: the store is one that a walk refuses.
    TooDeep {
        /// The generation of the Merk.
        generation: Generation,
    },
    /// A page of the flat tree does not lie one level under the branch
    /// that names it. A branch that names a page above it leads in a
    /// round: the store is one that a walk refuses.
    FlatLevel {
        /// The page that the branch names.
        page: PageNumber,
    },
    /// The maker's own account of what it holds is not what it has to be:
    /// a fault of its code, or a group that breaks a rule of groups where
    /// the maker does not see it (`maker::group`).
    Broken(&'static str),
}

impl fmt::Display for MakeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(error) => write!(f, "the page store: {error}"),
            Self::Format(error) => write!(f, "no page of the format: {error}"),
            Self::Shape(error) => write!(f, "no Merk: {error}"),
            Self::NoSuchMerk => f.write_str("no Merk that this builder holds"),
            Self::TooManyHosted { given } => {
                write!(f, "a node hosts {given} Merks, more than a record holds")
            }
            Self::Unfinished { open, loose } => write!(
                f,
                "the builder holds {open} Merks that were not ended and {loose} that nothing took"
            ),
            Self::Stopped => f.write_str("the builder stopped at an earlier error"),
            Self::KeyOrder => {
                f.write_str("the nodes of a Merk were not given in the order of their keys")
            }
            Self::RowOrder => f.write_str("the rows were not given in the order of their keys"),
            Self::Group(fault) => write!(f, "no group: {fault}"),
            Self::TooDeep { generation } => write!(
                f,
                "the links of the Merk of generation {generation} lead deeper than a Merk is"
            ),
            Self::FlatLevel { page } => {
                write!(f, "the flat page {page} is not one level under its branch")
            }
            Self::Broken(what) => write!(f, "a fault of the maker: {what}"),
        }
    }
}

impl std::error::Error for MakeError {}

impl MakeError {
    /// A value of 4 GiB or more: a page counts the bytes of a value in
    /// four bytes.
    pub(super) fn value_length() -> Self {
        Self::Format(FormatError::Page(Fault::ValueLength))
    }
}

impl From<StoreError> for MakeError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

impl From<FormatError> for MakeError {
    fn from(error: FormatError) -> Self {
        Self::Format(error)
    }
}

impl From<GroupFault> for MakeError {
    fn from(fault: GroupFault) -> Self {
        Self::Group(fault)
    }
}

impl From<ShapeError> for MakeError {
    fn from(error: ShapeError) -> Self {
        Self::Shape(error)
    }
}
