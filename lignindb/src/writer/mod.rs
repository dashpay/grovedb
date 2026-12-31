//! A writer that keeps what it writes by the identity of each node, in a
//! layer over pages that it only reads. It lays out no page itself.
//!
//! **Nothing that is written through it is kept.** Its commits are in
//! memory and are gone when its [`Session`] ends: no store is opened
//! from them. Where its caller hands them over
//! ([`Session::hand_over`]), a maker of pages makes them into pages of a
//! page store in memory ([`MemPages`]), which the session reads from
//! then on. It stands beside the write transaction of [`crate::txn`],
//! which is the engine's, and is reached by tests and by the bench
//! alone.
//!
//! A [`Session`] reads the pages of one epoch ([`Base`]), which do not
//! change while a view is read over them; a hand-over makes the next
//! epoch. A node is named by its identity (`lignin_tree::layer`), and
//! the place of its record is a hint. A [`Txn`] keeps its writes in a
//! part of the layer that it alone reads, and its commit publishes a
//! [`View`] that holds them as one group.
//!
//! A read that asks its view twice, as the read of a record of the data
//! column does, which is a flat record or else a node, answers the state
//! that its call began with: a commit between the two asks has it ask
//! again, and a hand-over between them moves no transaction off the
//! pages that it reads.
//!
//! # What it does not take yet
//!
//! **A Merk that no element hosts** and that is not the base Merk: a
//! flat record took the node of its host. It stands by its entry among
//! the namespaces, under the prefix that the pages have it under, and
//! no node names it. The writer reads such a Merk and drops it by its
//! prefix. Until the pages keep its entry:
//!
//! - A commit that no hand-over could state of it is refused at the
//!   commit by its name, as a [`WriterError::Group`]: nothing of the
//!   commit is published, the transaction is emptied as after a
//!   conflict, and the session counts it
//!   ([`Session::refused_with_no_host`]). There are three. A move that
//!   leaves the Merk under another prefix: one that carries it, and a
//!   flat record that takes its host where a move brought the Merk
//!   since the pages. A drop or a clear of a tree above the Merk while
//!   the pages name it under the node that hosted it, which is until
//!   the commit that let it go is handed over. A node written into the
//!   Merk behind its hand-over.
//!
//!   Each of the three depends on when a hand-over ran: of the same
//!   commits one is taken where a hand-over ran between them, and
//!   refused where none did. Two stores that are given the same
//!   commits and hand over at other moments answer differently there,
//!   which a store whose answers others repeat may not do. They are
//!   taken here because this writer is reached by tests and by the
//!   bench alone, and none of the three may stay where it is the
//!   engine's.
//! - Behind a commit that drops or clears a tree above it the views
//!   have the Merk standing no more, and the pages keep its entry.
//! - A group that states a node with nothing over it in the Merk, and
//!   in which the flat record takes its host, makes its hand-over fail.
//!
//! **A Merk whose host is removed with no drop**, or put with what it
//! hosts and without the Merk, leaves with that commit where it holds
//! nothing. One that holds a node or a flat record stands on by an
//! entry of its own, as a Merk that no element hosts, and is counted
//! ([`Session::unnamed_holding`]). Where the group of the removal states
//! a node with nothing over it in a Merk below it, its hand-over fails.

mod after;
mod base;
mod disk;
mod error;
mod fault;
mod fold;
mod group;
mod loose;
mod lower;
mod mem;
mod namespaces;
mod over;
mod read;
mod replay;
mod session;
mod set;
mod stands;
#[cfg(all(test, not(loom)))]
mod tests;
mod txn;

pub use base::Base;
pub use disk::{Begun, DiskPages};
pub use error::{Unlogged, WriterError};
pub use group::GroupNamed;
pub use lower::{Child, Hosted, Lower, LowerError, Made, Node};
pub use mem::MemPages;
pub use namespaces::Namespaces;
pub use over::{Epoch, Hosts, Over, TreeTypes};
pub use read::{Flat, Pages, Read};
pub use session::{Asker, Counts, Holds, LogSink, Recovered, Session, Under, View};
pub use stands::{Entered, Name, PagesEntry, PagesHosted, PagesMerk};
pub use txn::{Applied, Committed, Kept, RootSaid, Scope, Staged, Txn};
