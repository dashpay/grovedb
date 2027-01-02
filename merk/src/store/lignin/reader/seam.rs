//! The seam between the two halves of the reader.
//!
//! The upper half knows what a read of GroveDB answers and what it is
//! charged: frames, budgets, limits, references and proofs. The lower half
//! ([`Lower`]) knows where a node is kept. The upper half asks it for four
//! things, in a view and a transaction that the lower half was made with:
//!
//! 1. the record of a node, by the name a record gave the node
//!    ([`Lower::record`]) or by its key ([`Lower::find`]);
//! 2. a hash of a node ([`Lower::hash`]);
//! 3. the value of a record ([`Lower::value`]);
//! 4. the values of a Merk from key to key ([`Lower::values`]), in a walk
//!    of the Merk's keys that is begun once ([`Lower::keys`]), and how
//!    many records lie beside those keys, which a cursor that was moved
//!    off them is stepped by ([`Lower::beside`]).
//!
//! It also asks where to begin: for the Merk that no element hosts
//! ([`Lower::base`]), for the Merk that an element hosts
//! ([`Lower::hosted`]) and for the root of a Merk ([`Lower::root`]). A
//! lower half that names a Merk by its path alone says so
//! ([`Lower::at`]), and the upper half then reads no element above the
//! one that hosts the Merk, as Merk's path reads none.
//!
//! # What crosses
//!
//! The names of a Merk and of a node are types of the lower half
//! ([`Lower::Merk`], [`Lower::Link`]). The upper half hands them back and
//! does nothing else with them: it can copy one, and it can neither look
//! into one, compare two, nor hash one. A name is good for the operation
//! the lower half was made for and for no longer.
//!
//! A record ([`Record`]) shows the key, the lengths that a charge is made
//! from, the feature, and for each child a name and the aggregate that
//! the link to it holds. It shows no hash and no value: each is asked for
//! by itself, at the moment the upper half puts it out, and a lower half
//! may make a hash at that moment.
//!
//! A walk of values shows rows ([`Row`]) and no record: of each node its
//! key, its value and the length of Merk's record of it, which is what a
//! range takes of a node. A lower half that keeps the three beside a
//! value reads no record for a row.
//!
//! # A read that is passed on
//!
//! A lower half that cannot answer as Merk's path does says so
//! ([`Stop::Passed`]) and names the rule. The read is then made through
//! Merk, whose answer is the only one the caller sees.

use crate::{tree::AggregateData, CryptoHash, Error, TreeFeatureType};

/// A rule by which the reader leaves a read to Merk's own path: what the
/// read is of, in a few words that are counted and reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Rule(pub &'static str);

impl std::fmt::Display for Rule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

/// Why the reader gave no answer.
#[derive(Debug)]
pub enum Stop {
    /// The read is one the reader does not make. It is made through Merk.
    Passed(Rule),
    /// The read failed.
    Failed(Error),
}

impl From<Error> for Stop {
    fn from(error: Error) -> Self {
        Self::Failed(error)
    }
}

impl std::fmt::Display for Stop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Passed(rule) => write!(f, "the reader passes on {rule}"),
            Self::Failed(error) => write!(f, "a read of the reader failed: {error}"),
        }
    }
}

/// What a lower half answers when it is asked for the record of a node by
/// the node's name.
#[derive(Debug)]
pub enum Answer<R> {
    /// The node's record.
    Record(R),
    /// The view holds no node under the name.
    Removed,
}

/// Which hash of a node is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HashOf {
    /// The hash of the node's value.
    Value,
    /// The hash of the node's key and value hash.
    KeyValue,
    /// The hash of the child on the left, or on the right.
    Child {
        /// Whether the child is the left one.
        left: bool,
    },
}

/// The keys of a Merk that [`Lower::values`] goes through, in the order it
/// goes through them.
#[derive(Debug, Clone, Copy)]
pub struct Span<'k> {
    /// The key the walk begins at, or at the first key of the Merk in its
    /// order with none. Ascending, the walk begins at the first key that
    /// is not below it, and descending at the last key that is not above.
    pub from: Option<&'k [u8]>,
    /// The key the walk ends at, itself included, or with none the last
    /// key of the Merk in the walk's order.
    pub to: Option<&'k [u8]>,
    /// Whether the keys are gone through in ascending order.
    pub ascending: bool,
}

impl Span<'_> {
    /// Whether `key` is past the end of the span, in its order.
    pub fn is_past(&self, key: &[u8]) -> bool {
        match (self.to, self.ascending) {
            (None, _) => false,
            (Some(to), true) => key > to,
            (Some(to), false) => key < to,
        }
    }
}

/// The record of a node as the upper half sees it.
pub trait Record: Clone {
    /// The name of a node ([`Lower::Link`]).
    type Link: Clone;

    /// The node's key.
    fn key(&self) -> &[u8];

    /// The length of the node's value.
    fn value_len(&self) -> u32;

    /// The length of Merk's own record of the node, which a read of the
    /// node is charged by (`cost-model.md` N1).
    fn record_len(&self) -> Result<usize, Error>;

    /// The node's feature, with what it holds of an aggregate.
    fn feature(&self) -> Result<TreeFeatureType, Error>;

    /// Whether the node's feature is that of a tree with no aggregate. It
    /// is what [`Self::feature`] says, at less cost.
    fn is_plain(&self) -> bool;

    /// The name of the child on the left, or on the right, where the node
    /// has one.
    fn child(&self, left: bool) -> Option<Self::Link>;

    /// Whether the node has a child on that side.
    fn has_child(&self, left: bool) -> bool;

    /// The aggregate of the child on that side, as the node's link holds
    /// it, where the node has such a child.
    fn child_aggregate(&self, left: bool) -> Result<Option<AggregateData>, Error>;
}

/// A row of a walk of [`Lower::values`]: what a range takes of a node, and
/// no more.
#[derive(Debug, Clone, Copy)]
pub struct Row<'r> {
    /// The node's key.
    pub key: &'r [u8],
    /// The node's value, where the key is within the span.
    pub value: Option<&'r [u8]>,
    /// The length of Merk's own record of the node, which a row with a
    /// value is charged by (`cost-model.md` N1). A row with no value is
    /// charged by no length, and states zero.
    pub record_len: usize,
}

/// What a visit of [`Lower::values`] is shown: a row. It answers whether
/// the walk goes on.
pub type Visit<'v> = dyn FnMut(Row<'_>) -> Result<bool, Stop> + 'v;

/// The lower half of the reader: the records of one view, with what a
/// transaction holds over them.
///
/// A method reads what the view of the lower half shows when it is
/// called. A path that a method takes is the path of the Merk it is asked
/// of, from the root of the grove: a lower half that finds a Merk's
/// records by more than the Merk's name derives it from that.
pub trait Lower {
    /// The name of a Merk.
    type Merk: Clone;
    /// The name of a node of a Merk.
    type Link: Clone;
    /// The record of a node.
    type Record: Record<Link = Self::Link>;
    /// A walk of the keys of one Merk ([`Self::keys`]).
    type Keys;

    /// Whether every read of this lower half is of one state of the
    /// store, so that what one read showed holds for the next: a snapshot
    /// reads so. A view that takes in the commits of other writers
    /// between two reads does not, and the upper half then makes each
    /// read that Merk's path makes, at its turn.
    fn reads_one_state(&self) -> bool {
        false
    }

    /// The Merk that no element hosts.
    fn base(&mut self) -> Result<Self::Merk, Stop>;

    /// The key that the root-key record of the Merk that no element hosts
    /// holds, or `None` where there is no such record. Merk opens that
    /// tree from the node under this key.
    fn base_root_key(&mut self) -> Result<Option<Vec<u8>>, Stop>;

    /// The Merk at `path`, where the lower half names a Merk by its path
    /// alone and reads no record for it, and `None` where it names a Merk
    /// only from the record of its host ([`Self::hosted`]). It is asked
    /// for a path with a last segment.
    fn at<S: AsRef<[u8]>>(&mut self, _path: &[S]) -> Result<Option<Self::Merk>, Stop> {
        Ok(None)
    }

    /// Told that the upper half came to no Merk at `path` on its way down
    /// from the base: an element on the way is absent or is no tree. A
    /// lower half whose view could hold records under that path all the
    /// same, where a read by the path's own name would find them, passes
    /// the read on here.
    fn none_at<S: AsRef<[u8]>>(&mut self, _path: &[S]) -> Result<(), Stop> {
        Ok(())
    }

    /// The Merk that the element in `host` hosts at `position`, whose path
    /// is `path`. The caller knows the element to be a tree that keeps its
    /// data in a Merk.
    fn hosted<S: AsRef<[u8]>>(
        &mut self,
        host: &Self::Record,
        position: usize,
        path: &[S],
    ) -> Result<Self::Merk, Stop>;

    /// The name of the node that the store has as the root of `merk`, or
    /// `None` for a Merk with no node.
    fn root(&mut self, merk: &Self::Merk) -> Result<Option<Self::Link>, Stop>;

    /// The record of the node of `merk` that `link` names.
    fn record(
        &mut self,
        merk: &Self::Merk,
        link: &Self::Link,
    ) -> Result<Answer<Self::Record>, Stop>;

    /// The record of the node under `key` of `merk`, the Merk at `path`,
    /// or `None` where the Merk holds none: what a read by key through a
    /// handle of the Merk finds.
    fn find<S: AsRef<[u8]>>(
        &mut self,
        merk: &Self::Merk,
        path: &[S],
        key: &[u8],
    ) -> Result<Option<Self::Record>, Stop>;

    /// A hash of the node of `record`. A hash of a child is asked for only
    /// where the record has that child.
    fn hash(
        &mut self,
        merk: &Self::Merk,
        record: &Self::Record,
        of: HashOf,
    ) -> Result<CryptoHash, Stop>;

    /// The value of `record`.
    fn value<'r>(
        &'r mut self,
        merk: &Self::Merk,
        record: &'r Self::Record,
    ) -> Result<&'r [u8], Stop>;

    /// Begins a walk of the keys of the Merk at `path`: of `merk`, or with
    /// `None` of a path that no element hosts a Merk at, which has no key.
    ///
    /// The walk shows what a cursor of the Merk's subtree shows that is
    /// opened at this call. A lower half whose reads are not of one state
    /// ([`Self::reads_one_state`]) keeps for the walk the committed state
    /// of this moment, as that cursor does.
    fn keys<S: AsRef<[u8]>>(
        &mut self,
        merk: Option<&Self::Merk>,
        path: &[S],
    ) -> Result<Self::Keys, Stop>;

    /// Shows `visit` a row of each node of the Merk of `keys` whose key
    /// is within `span`, in the span's order, with its value and the
    /// length of Merk's record of it, and after them a row of the first
    /// node past the end of the span, with no value. It ends when `visit`
    /// says so, after the row past the end, or where the Merk has no
    /// further node in the span's order. Only then does it answer `true`.
    fn values(
        &mut self,
        keys: &mut Self::Keys,
        span: Span<'_>,
        visit: &mut Visit<'_>,
    ) -> Result<bool, Stop>;

    /// How many records the store holds beside the keys of `keys`, counted
    /// up to `limit`: in the subtrees after the Merk's own in the order a
    /// cursor of the store meets them, or with `back` in those before it,
    /// from the nearest on, with what a transaction of the view has
    /// written. The answer is `limit` where at least that many lie there
    /// and the exact smaller count otherwise: a caller asks for the count
    /// it needs, and no lower half is asked for a total. A cursor that was
    /// moved off the keys of its Merk is stepped by this, and by nothing
    /// else ([`Place`](super::Place)).
    ///
    /// The order of the subtrees is that of their prefixes, and a prefix
    /// is the hash of a path. A lower half that names a Merk without one
    /// is handed what it needs to make them, and makes none where it is
    /// not asked: `own` makes the prefix of the subtree of `keys`, and
    /// `names` the prefixes of what an element hosts.
    fn beside(
        &mut self,
        keys: &mut Self::Keys,
        back: bool,
        limit: usize,
        own: &mut dyn FnMut() -> Result<[u8; 32], Stop>,
        names: &mut dyn Names,
    ) -> Result<usize, Stop>;
}

/// A Merk that hangs from a record or that an entry among the namespaces
/// names, as the lower half names it.
#[derive(Debug, Clone)]
pub struct Hung<M> {
    /// The Merk's name.
    pub merk: M,
    /// The generation of its subtree.
    pub generation: u64,
    /// Its tree type, as the one byte its writer gave it.
    pub tree_type: u8,
    /// Whether it has a node.
    pub has_node: bool,
    /// Whether it holds a record that no node links.
    pub unlinked: bool,
}

/// What hangs from a record.
#[derive(Debug, Clone)]
pub enum Hangs<M> {
    /// Nothing.
    Nothing,
    /// A subtree, though the record's element is no tree. It has an entry
    /// among the namespaces, under the prefix of its path
    /// ([`Hosts::entry`]).
    Under,
    /// The Merks that the record's element hosts, by their positions.
    Merks(Vec<Hung<M>>),
}

/// Where a search for the next host of a Merk ended.
#[derive(Debug, Clone)]
pub enum Scan<R> {
    /// At a record from which something hangs.
    Host(R),
    /// At the end of the Merk.
    End,
    /// Behind the record with this key, having read as many records as
    /// it was given: the search goes on from there.
    Paused(Vec<u8>),
}

/// What the entry of a namespace among the namespaces says.
#[derive(Debug, Clone)]
pub struct Named<M> {
    /// The prefix of the namespace.
    pub prefix: [u8; 32],
    /// Its generation.
    pub generation: u64,
    /// Which columns hold records of it that are no nodes of a Merk: the
    /// data column, aux, roots and meta, in this order.
    pub lines: [bool; 4],
    /// Its Merk holds a record that no node links.
    pub unlinked: bool,
    /// Its Merk, where no element hosts it.
    pub unhosted: Option<Hung<M>>,
}

/// What a walk over the namespaces of a view asks of a lower half
/// beside [`Lower`]: the records that something hangs from, in the order
/// of their keys, and the entries among the namespaces, in the order of
/// their prefixes.
///
/// A record hosts the Merks of its element, each with its generation. No
/// record holds a prefix: whoever walks makes it of the path. So a walk
/// goes down from a Merk whose path it knows, host by host, and takes
/// from the entries what no host leads to: a Merk that no element hosts,
/// and the flat records of a namespace.
pub trait Hosts: Lower {
    /// What hangs from the record `host`.
    fn hangs(&mut self, host: &Self::Record) -> Result<Hangs<Self::Merk>, Stop>;

    /// The first record of `merk` behind the key `behind`, in the order
    /// of the keys, from which something hangs; from the first key of
    /// the Merk with no `behind`. It reads at most `most` records, and one
    /// where `most` is none, and answers with how many it read. Having
    /// read that many with no host among them it ends behind the last,
    /// whether or not the Merk has a record behind that one.
    fn next_host(
        &mut self,
        merk: &Self::Merk,
        behind: Option<&[u8]>,
        most: usize,
    ) -> Result<(Scan<Self::Record>, usize), Stop>;

    /// The entry of the namespace under `prefix`, where it has one.
    fn entry(&mut self, prefix: &[u8; 32]) -> Result<Option<Named<Self::Merk>>, Stop>;

    /// Shows `visit` the entries among the namespaces in the order of
    /// their prefixes, those behind the prefix `behind` where one is
    /// given. Having shown `most` of them, and at least one, it ends
    /// before the next prefix, and it ends behind an entry at which
    /// `visit` says so. It then answers the last prefix that it showed:
    /// a pass goes on behind it. At the end of the entries it answers
    /// `None`.
    fn entries(
        &mut self,
        behind: Option<&[u8; 32]>,
        most: usize,
        visit: &mut dyn FnMut(Named<Self::Merk>) -> Result<bool, Stop>,
    ) -> Result<Option<[u8; 32]>, Stop>;
}

/// The names that an upper half alone can make, for whoever walks the
/// hosts of a view ([`hosts`](super::hosts)).
pub trait Names {
    /// The prefixes of the subtrees that the element with the bytes
    /// `value` hosts, by position, where `own` is the prefix of the
    /// element's own path.
    fn hosted(&mut self, value: &[u8], own: [u8; 32]) -> Result<Vec<[u8; 32]>, Stop>;
}
