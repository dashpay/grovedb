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
//! A Merk no element hosts has its entry among the namespaces, and until
//! that entry is kept a node written into such a Merk behind its first
//! hand-over makes the hand-over fail.

mod base;
mod error;
mod fault;
mod group;
mod lower;
mod mem;
mod namespaces;
mod over;
mod read;
mod session;
mod set;
mod stands;
#[cfg(all(test, not(loom)))]
mod tests;
mod txn;

pub use base::Base;
pub use error::WriterError;
pub use group::GroupNamed;
pub use lower::{Child, Hosted, Lower, LowerError, Made, Node};
pub use mem::MemPages;
pub use namespaces::Namespaces;
pub use over::{Epoch, Hosts, Over, TreeTypes};
pub use read::{Flat, Pages, Read};
pub use session::{Asker, Counts, Holds, Session, Under, View};
pub use stands::{Entered, Name, PagesEntry, PagesHosted, PagesMerk};
pub use txn::{Applied, Committed, Kept, RootSaid, Scope, Staged, Txn};
