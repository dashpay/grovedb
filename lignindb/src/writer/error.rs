//! What the writer refuses.

use std::fmt;

use crate::txn::{BatchError, Subtree, Unit};

/// Why a commit is none that a session takes while its commits go to
/// a log ([`WriterError::Unlogged`]). A store that is opened has its
/// log and its pages and nothing of the session that wrote them, so a
/// log takes a commit only where its group says all of it, in the form
/// that the pages of a store keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Unlogged {
    /// The commit moves or clears a subtree: its group does not state
    /// the rows of that.
    Rows,
    /// The commit states the root or the mark of a Merk that an
    /// element hosts, and no record of its group names the Merk: the
    /// log has the root of such a Merk in the whole record of its host
    /// and nowhere else.
    Host,
    /// The commit leaves a record in a Merk that no node links: it
    /// makes a node that nothing links, takes a link away and leaves
    /// the child, or states a root that does not link the root before.
    /// Such a record is kept as a flat row, which is made where the
    /// commits become pages, from what the session holds.
    Unlinked,
    /// The commit names a Merk under an element that is no tree.
    UnderNoTree,
    /// The commit states a node, a root or the drop of a Merk that no
    /// element hosts and that is not the base Merk. A namespace that no
    /// element hosts is entered and takes flat records: only its entry
    /// with no root is stated of it.
    Unhosted,
    /// The commit states a node that is not the root of its Merk, no
    /// record links it that the log holds since the pages under the
    /// session were made, and the commit found no way to bring: the
    /// tree of its Merk does not hold the node under its key. An open
    /// reaches a node from the root of its Merk through the records of
    /// the log, and through none that the pages alone hold, so a
    /// commit brings the records on the way to such a node
    /// ([`Txn::commit`](super::Txn::commit)).
    NoWay,
}

impl Unlogged {
    /// Every reason, in the order of the counts
    /// ([`Counts::unlogged`](super::Counts)).
    pub const ALL: [Self; 6] = [
        Self::Rows,
        Self::Host,
        Self::Unlinked,
        Self::UnderNoTree,
        Self::Unhosted,
        Self::NoWay,
    ];
}

impl fmt::Display for Unlogged {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Rows => "it moves or clears a subtree, and its group states no row of that",
            Self::Host => {
                "it states the root or the mark of a Merk that an element hosts, and no record \
                 of its group names the Merk"
            }
            Self::Unlinked => "it leaves a record in a Merk that no node links",
            Self::UnderNoTree => "it names a Merk under an element that is no tree",
            Self::Unhosted => {
                "it states a node, a root or the drop of a Merk that no element hosts"
            }
            Self::NoWay => {
                "it states a node that no record of the log leads to from the root of its Merk"
            }
        })
    }
}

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
    /// value of the committed state that names no read (`NoRead`), a
    /// write under a subtree that is not entered (`NotEntered`), an
    /// enter of one that is (`Entered`, `EnteredOtherwise`), a drop
    /// under another node than the subtree hangs under
    /// (`HungOtherwise`).
    ///
    /// A commit is refused with one too, and the transaction is then as
    /// it was: where a commit beside it entered a subtree that it had
    /// entered as new (`Entered`) or found not entered under a node
    /// (`EnteredSince`), and where the host of a subtree that it
    /// entered if absent has no node (`HostAbsent`).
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
    /// A commit was asked for while a pending mark stands
    /// (`transactions.md` CM1, SC9). The transaction is as it was.
    NotFinalized,
    /// The call needs a unit that another open write scope of the
    /// transaction holds, or one below a subtree that such a scope took
    /// out (`transactions.md` SC3). Nothing was read or written, and
    /// the scope that asked stays open.
    ScopeOverlap(Unit),
    /// The call needs every write scope of the transaction closed
    /// (SC8): its commit and its rollback. A write scope is answered
    /// so for what the transaction alone takes.
    ScopesOpen,
    /// A write through a transaction that reads one version
    /// (`Session::begin_reading`): it takes none.
    ReadOnly,
    /// The commit cannot be stated as a group of the log: the
    /// transaction is empty afterwards, and nothing was published.
    Group(String),
    /// The log that the commits of the session go to did not take the
    /// group of the commit ([`Session::logging_to`](super::Session)):
    /// the commit has not happened, the transaction is empty
    /// afterwards, and nothing was kept or published.
    Log(String),
    /// The commit is none that a session takes while its commits go to
    /// a log ([`Session::logging_to`](super::Session)). It was refused
    /// before anything was appended to the log, kept or published: the
    /// transaction is empty afterwards and takes the next writes, and
    /// the store is as it was. A session whose commits go to no log
    /// takes the same commit.
    Unlogged(Unlogged),
    /// A subtree is entered with a tree type that the pages under the
    /// layer cannot name: they keep one byte of it.
    ///
    /// A commit of a session whose commits go to a log is refused so
    /// too, where its transaction stated a Merk that has another tree
    /// type anew as a tree of the type whose byte is zero: a record of
    /// the log says nothing of a tree type by that byte, and the
    /// format of the log is fixed, so this limit stays. Nothing was
    /// appended, kept or published, and the transaction is as it was.
    TreeType(String),
    /// The commits since the last hand-over were not made into pages:
    /// they stay in the layer as they were, and the pages under it are
    /// the same.
    HandOver(String),
    /// The session takes no commit: a hand-over of its commits failed
    /// for their group, for the reason that is named, and the group is
    /// in the log of the store
    /// ([`Session::stopped`](super::Session::stopped)). A transaction
    /// that wrote something is answered so before a conflict is looked
    /// for. Nothing is appended, kept or published, and the
    /// transaction is empty afterwards.
    Stopped(String),
    /// The commits that the open of a store read from its log were not
    /// made into pages ([`Session::recover`](super::Session)): a group
    /// that does not read, a place that a group names and that holds
    /// another node's record or cannot be read, or a write-back that
    /// the store did not take. The groups are in the log still, the
    /// pages are as the open found them, and the session is to be
    /// dropped: the next open makes them pages.
    Recover(String),
    /// The subtree was asked for by its prefix alone, over pages that
    /// find a Merk through the element that hosts it, and was answered
    /// as not entered. A caller told the element since, and its record
    /// names a Merk there in the same pages: the answer was wrong. It
    /// is kept for the pages of that epoch, so every ask of the
    /// subtree over them is refused so from here on, with nothing read
    /// or written.
    PrefixAlone(Subtree),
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
            Self::NotFinalized => fmt::Display::fmt(&crate::txn::TxnError::NotFinalized, f),
            Self::ScopeOverlap(unit) => {
                write!(f, "another open scope of the transaction holds {unit}")
            }
            Self::ScopesOpen => fmt::Display::fmt(&crate::savepoint::SavepointError::ScopesOpen, f),
            Self::ReadOnly => f.write_str("the transaction reads one version and takes no write"),
            Self::Group(why) => write!(f, "the commit is no group of the log: {why}"),
            Self::Log(why) => write!(f, "the log did not take the group of the commit: {why}"),
            Self::Unlogged(why) => write!(
                f,
                "the commit is none that a store on a file takes yet: {why}"
            ),
            Self::TreeType(why) => write!(f, "the pages take no such tree type: {why}"),
            Self::HandOver(why) => write!(f, "the commits were not made into pages: {why}"),
            Self::Stopped(why) => write!(
                f,
                "the session takes no commit, since no pages are made of the commits in its \
                 log: {why}"
            ),
            Self::PrefixAlone(subtree) => write!(
                f,
                "the subtree under {subtree:?} was asked for by its prefix alone and answered as \
                 not entered, and the element that was told as its host since names a Merk there"
            ),
            Self::Recover(why) => write!(
                f,
                "the commits that the open read from the log were not made into pages, and are in \
                 the log still: {why}"
            ),
        }
    }
}

impl std::error::Error for WriterError {}

impl WriterError {
    /// Whether the error is a conflict to the caller: it rolls its
    /// transaction back and makes its reads and writes again.
    pub const fn is_conflict(&self) -> bool {
        matches!(self, Self::Conflict)
            || matches!(self, Self::Batch(refused) if refused.is_conflict())
    }
}
