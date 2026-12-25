//! The layer: what a store holds of its nodes outside its pages, by the
//! identity of each node.
//!
//! A node has an identity that it keeps for as long as it is a node. What
//! was written to a node since its page was made is an entry under that
//! identity: the node's whole record, or its hashes over the record of
//! its page, or that the node is gone. The entries of one commit, or of
//! several, are a [`Group`], which nothing changes once it is made, and a
//! [`Layers`] is the groups that one version of the store is read
//! through, the newest first. A transaction keeps its own writes in a
//! [`Part`], which it alone reads, and which becomes a group where it is
//! committed.
//!
//! Nothing here knows a rule of a transaction or of Merk: a hash is 32
//! bytes, and a feature and an aggregate are the bytes Merk gave.

mod ids;
mod part;
mod record;

pub use ids::{cell_of, of_cell, page_of, Counter, Generation, IdMap, Identity, Seeded, Source};
pub use part::{Bits, Group, Layers, Part};
pub use record::{Brought, Entry, Hash, Key, Link, Record, Side, Small, Value};
