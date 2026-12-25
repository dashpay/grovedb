//! What the writer refuses.

use std::fmt;

use crate::txn::BatchError;

/// A read or a write that the writer did not perform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriterError {
    /// The base under the layer could not be read.
    Base(String),
    /// A commit outside the transaction wrote a key that the transaction
    /// had written before (`transactions.md` CF2).
    Conflict,
    /// A batch is refused as the engine's transaction refuses it, with
    /// the same error: a link that names no node (`NoChild`), a kept
    /// value with no node to keep it of (`NoValue`, and `ValueTaken`
    /// where commits outside the transaction are the cause), a kept
    /// value of the committed state that names no read (`NoRead`).
    Batch(BatchError),
    /// The base has a page whose number leaves no room for the
    /// identities of new nodes.
    BaseTooLarge,
    /// No identity is left to give to a new node.
    NoIdentityLeft,
    /// A savepoint was asked for inside an undo scope: the transaction
    /// takes no write and no commit until it is rolled back
    /// (`transactions.md` WT8a).
    Poisoned,
    /// A commit was asked for while an undo scope is open.
    UndoScopeOpen,
    /// A write that this writer does not take yet.
    NotYet(&'static str),
}

impl fmt::Display for WriterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Base(error) => write!(f, "the pages under the layer could not be read: {error}"),
            Self::Conflict => f.write_str("a commit outside the transaction wrote one of its keys"),
            Self::Batch(error) => fmt::Display::fmt(error, f),
            Self::BaseTooLarge => f.write_str(
                "the pages under the layer leave no room for the identities of new nodes",
            ),
            Self::NoIdentityLeft => f.write_str("no identity is left for a new node"),
            Self::Poisoned => fmt::Display::fmt(&crate::savepoint::SavepointError::Poisoned, f),
            Self::UndoScopeOpen => {
                fmt::Display::fmt(&crate::savepoint::SavepointError::UndoScopeOpen, f)
            }
            Self::NotYet(what) => write!(f, "the writer that keeps nothing does not take {what}"),
        }
    }
}

impl std::error::Error for WriterError {}

impl WriterError {
    /// Whether the error is a conflict to the caller: it rolls its
    /// transaction back and makes its reads and writes again.
    pub const fn is_conflict(&self) -> bool {
        matches!(
            self,
            Self::Conflict | Self::Batch(BatchError::ValueTaken { .. })
        )
    }
}
