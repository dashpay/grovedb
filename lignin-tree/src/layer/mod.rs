//! The layer: what a store holds of its nodes outside its pages, by the
//! identity of each node.
//!
//! A node has an identity that it keeps for as long as it is a node. What
//! was written to a node since its page was made is an entry under that
//! identity: the node's whole record, or its hashes over the record of
//! its page, or that the node is gone. A transaction keeps its own writes
//! in a [`Part`], which it alone reads. The entries of the commits since
//! pages were last made are a [`Group`] as one version has it: nothing
//! changes it, and the commit of a transaction makes the next version of
//! it, which is the part laid over it and shares with it everything the
//! part does not write. A [`Layers`] is the groups that one version of
//! the store is read through, the newest first.
//!
//! Nothing here knows a rule of a transaction or of Merk: a hash is 32
//! bytes, and a feature and an aggregate are the bytes Merk gave.

mod given;
mod ids;
mod ordered;
mod part;
mod record;
mod shared;

pub use given::{
    Below, Given, GivenError, HostedBelow, MerkStated, ReadFault, RootStated, RowStated, Stated,
    UnderBelow,
};
pub use ids::{Counter, Generation, IdMap, Identity, Seeded, Source};
pub use ordered::{Ordered, Walk};
pub use part::{Bits, Group, Layers, Part};
pub use record::{
    Brought, Changed, Entry, Handle, Hash, HostedMerk, HostedRoot, Hosts, Key, Link, Place, Record,
    Root, Side, Small, Spare, Value,
};
pub use shared::Shared;
