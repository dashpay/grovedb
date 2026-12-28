//! A writer that keeps what it writes by the identity of each node, in a
//! layer over pages that it only reads, and lays out no page.
//!
//! **Nothing that is written through it is kept.** Its commits are in
//! memory and are gone when its [`Session`] ends: no page takes them and
//! no store is opened from them. It stands beside the write transaction
//! of [`crate::txn`], which is the engine's, and is reached by tests and
//! by the bench alone.
//!
//! A [`Session`] is over a [`Base`]: the pages of one committed version,
//! which do not change while the session lives. A node of the base is
//! named by where its cell is, and a node that the session makes by an
//! identity of its own (`lignin_tree::layer`). A [`Txn`] keeps its writes
//! in a part of the layer that it alone reads, and its commit publishes a
//! [`View`] that holds them as one group.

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
