//! Why the maker did not make a page.

use std::fmt;

use lignin_format::v2::Error as FormatError;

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
            Self::NoRight { waiting } => {
                write!(f, "the Merk ended while {waiting} nodes waited for a right child")
            }
        }
    }
}

/// Why the maker stopped.
#[derive(Debug)]
pub enum MakeError {
    /// The store refused.
    Store(StoreError),
    /// A page or a record cannot be built from what was given.
    Format(FormatError),
    /// The nodes of a Merk do not form the tree they state.
    Shape(ShapeError),
    /// A Merk, or a Merk a host was given, is not one that this builder
    /// holds: it was ended, hosted or placed before, or is another
    /// builder's.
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
    /// The maker's own account of what it holds is not what it has to be:
    /// a fault of its code, which no input makes.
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
            Self::Broken(what) => write!(f, "a fault of the maker: {what}"),
        }
    }
}

impl std::error::Error for MakeError {}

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

impl From<ShapeError> for MakeError {
    fn from(error: ShapeError) -> Self {
        Self::Shape(error)
    }
}
