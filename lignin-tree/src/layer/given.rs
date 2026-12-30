//! A group of the layer as the maker of one group is given it
//! ([`maker::group::Group`](crate::maker::group::Group)).
//!
//! The entries of a group are the layer's ([`Group`]). What the maker
//! needs beside them is said here as the commits of the group say it
//! ([`Stated`]): the Merk of each node, the root of each Merk whose root
//! a commit stated, the roots that hang from no record with the rows
//! that name them, and the flat rows. When pages are to be made of the
//! group, the two are sealed over the epoch below ([`Stated::seal`]),
//! and what comes of it ([`Given`]) is what the maker reads.
//!
//! # The places
//!
//! A place in the layer is a hint. The maker is told a place exactly, or
//! that a node has none, so each is made exact when the group is sealed:
//!
//! - A node that the hand-over which made the epoch below gave a place
//!   has that place ([`Below::moved`]): its first, or another than it
//!   had.
//! - Any other node has the place that the group has of it, which was
//!   exact in the epoch before that hand-over or in the epoch below, and
//!   is exact in the epoch below either way: the node was given no
//!   other.
//! - A node with neither has no record in the epoch below, and has an
//!   entry.
//!
//! This holds while the group has no place that is older than the epoch
//! before the last hand-over: whoever commits into a group checks its
//! places in the view that it publishes.
//!
//! A child that has an entry is said to lie where its entry says, so a
//! link and an entry never say two things of one node.
//!
//! # The hash of a value
//!
//! A record of a page goes without the hash of its value where a reader
//! makes that hash from the value alone and the value lies in the
//! record. The layer always has the hash. Which records go without it is
//! found when the group is sealed, on the thread that makes the pages
//! and not at a commit: for a value that the entry states, by making the
//! hash of the value once more ([`Below::follows`]); for a value that
//! the record below keeps, by whether that record goes without the hash
//! ([`Below::goes_without`]). A store that is opened from its log seals
//! the same way, so it makes the same pages.

use std::{collections::BTreeMap, fmt, ops::Bound, sync::Arc};

use lignin_format::{
    v2::{
        log::{Entry as Logged, Group as LogGroup, LogHosting, LogValue},
        rows::{NamespaceEntry, Prefix, Row},
        spine::{Heights, ValueKind, INLINE_VALUE_MAX, KIND_LEN},
        Columns,
    },
    CommitVersion,
};

use super::{
    Counter, Entry, Generation, Group, Hosts, Identity, Key, Link, Place, Record, Root, Value,
};
use crate::maker::group::{
    self, Change, EntryBy, HostingBy, LinkBy, MerkBy, Named, RecordBy, RootBy, RootKind, RootRow,
    RowBy, ValueBy,
};

/// The row that names a root, without the root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowStated {
    /// The key of the row.
    pub key: Box<[u8]>,
    /// The type of the tree, as the one byte its writer gives it.
    pub tree_type: u8,
    /// The columns that hold records of the Merk's namespace.
    pub columns: Columns,
    /// The Merk holds a record that no node links.
    pub unlinked: bool,
}

/// A root that hangs from no record, as the group's last commit has it.
/// The root itself is stated with the Merk's generation
/// ([`Stated::rooted`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootStated {
    /// What names the root.
    pub kind: RootKind,
    /// Whether every value of the Merk lay in value pages of its own, as
    /// what names the root said in the epoch below.
    pub own_value_pages: bool,
    /// The prefix that the Merk is entered under, where it is known:
    /// the epoch below is then asked what names the Merk there
    /// ([`Below::under`]), for whether its values lie in pages of their
    /// own and for the place of a root that is stated with none.
    pub prefix: Option<Prefix>,
    /// The row that names the root, or `None` for a Merk that ended.
    pub row: Option<RowStated>,
}

/// A Merk that a node hosts, as the commits say it beside the record of
/// the node ([`Stated::hosts`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MerkStated {
    /// The generation of the Merk.
    pub generation: Generation,
    /// The type of the tree, as the one byte its writer gives it.
    pub tree_type: u8,
    /// The Merk holds a record that no node links.
    pub unlinked: bool,
}

/// Why the group of a commit, as its log states it, is none that pages
/// are made of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadFault {
    /// An entry of a node stands before any Merk is named.
    NoMerk,
    /// The commit adopted a page that a load wrote.
    Adopted,
    /// A row is stated with a value that is kept, or with fewer bytes
    /// than its length.
    Value,
    /// A row of the group has no key or no value in the format's form.
    Row(String),
}

impl fmt::Display for ReadFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoMerk => f.write_str("an entry of a node before any Merk is named"),
            Self::Adopted => f.write_str("a commit that adopted a page of a load"),
            Self::Value => f.write_str("a row whose value is not stated whole"),
            Self::Row(fault) => write!(f, "a row of the group: {fault}"),
        }
    }
}

/// What the commits of one group say beside their entries.
#[derive(Debug, Clone, Default)]
pub struct Stated {
    covers: Option<CommitVersion>,
    counter: Option<Counter>,
    merks: BTreeMap<Identity, Generation>,
    rooted: BTreeMap<Generation, Option<Root>>,
    roots: Vec<(Generation, RootStated)>,
    unlinked: BTreeMap<Generation, bool>,
    rows: BTreeMap<Box<[u8]>, Option<Arc<[u8]>>>,
    /// The prefix of the root Merk, where it was said: the root Merk is
    /// among the roots of every group, and where no commit stated what
    /// names it, the epoch below says it.
    base: Option<Prefix>,
    /// The identities that the epoch below covers, where that was said:
    /// a node above them has no record there.
    covered: Option<Counter>,
    /// The Merks that a node hosts beside what its record says, each at
    /// its position, in the order of the positions.
    hosting: BTreeMap<Identity, Vec<(u8, MerkStated)>>,
}

impl Stated {
    /// Whether no commit said anything.
    pub fn is_empty(&self) -> bool {
        self.covers.is_none()
    }

    /// A commit ends: `covers` is its version, and `counter` the
    /// identity counter after it.
    pub fn commit(&mut self, covers: CommitVersion, counter: Counter) {
        self.covers = Some(covers);
        self.counter = Some(counter);
    }

    /// The node `identity`, of which the group holds an entry, is of
    /// the Merk `generation`.
    pub fn node(&mut self, identity: Identity, generation: Generation) {
        self.merks.insert(identity, generation);
    }

    /// The root of the Merk `generation` is `root`, or the Merk has no
    /// node.
    pub fn rooted(&mut self, generation: Generation, root: Option<Root>) {
        self.rooted.insert(generation, root);
    }

    /// The Merk `generation` hangs from no record, and `root` says what
    /// names its root. A Merk that was said before is said anew, at its
    /// place among the roots.
    pub fn root(&mut self, generation: Generation, root: RootStated) {
        match self
            .roots
            .iter_mut()
            .find(|(known, _)| *known == generation)
        {
            Some((_, known)) => *known = root,
            None => self.roots.push((generation, root)),
        }
    }

    /// The Merk `generation` may hold a record that no node links, or
    /// holds none any more. The record of a host in the layer names its
    /// Merks and no mark: the mark of a hosted Merk is said here, by
    /// its generation, and where no commit of the group said it, it is
    /// what the record of the host has in the epoch below.
    pub fn unlinked(&mut self, generation: Generation, unlinked: bool) {
        self.unlinked.insert(generation, unlinked);
    }

    /// The flat row under `key` has `value`, or is removed.
    pub fn row(&mut self, key: &[u8], value: Option<Arc<[u8]>>) {
        self.rows.insert(key.into(), value);
    }

    /// The keys of the flat rows that were said ([`Self::row`]).
    pub fn rows(&self) -> impl Iterator<Item = &[u8]> + '_ {
        self.rows.keys().map(|key| &**key)
    }

    /// The least key of a flat row that was said and that is not below
    /// `from`.
    pub fn row_from(&self, from: &[u8]) -> Option<&[u8]> {
        let range = (Bound::Included(from), Bound::Unbounded);
        (self.rows.range::<[u8], _>(range).next()).map(|(key, _)| &**key)
    }

    /// Takes back what was said of the flat row under `key`: the row is
    /// as the epoch below has it.
    pub fn unsay_row(&mut self, key: &[u8]) {
        self.rows.remove(key);
    }

    /// Whether a commit named the node `identity` ([`Self::node`]).
    pub fn states(&self, identity: Identity) -> bool {
        self.merks.contains_key(&identity)
    }

    /// Whether the root of the Merk `generation` was said
    /// ([`Self::rooted`]).
    pub fn says_root(&self, generation: Generation) -> bool {
        self.rooted.contains_key(&generation)
    }

    /// What was said of the root of the Merk `generation`
    /// ([`Self::rooted`]): `None` where nothing was said of it.
    pub fn said_root(&self, generation: Generation) -> Option<Option<&Root>> {
        self.rooted.get(&generation).map(Option::as_ref)
    }

    /// The Merks that the commits dropped, each with the prefix it was
    /// entered under where that was said.
    pub fn dropped(&self) -> impl Iterator<Item = (Generation, Option<Prefix>)> + '_ {
        let dropped = |(_, root): &&(Generation, RootStated)| root.kind == RootKind::Dropped;
        let roots = self.roots.iter().filter(dropped);
        roots.map(|(generation, root)| (*generation, root.prefix))
    }

    /// Takes back that a commit dropped the Merk `generation`, with
    /// what was said of its root: whoever is given the group is given
    /// no drop of it, and what the epoch below holds of the Merk stays
    /// as it is.
    pub fn undrop(&mut self, generation: Generation) {
        let dropped = |(known, root): &(Generation, RootStated)| {
            *known == generation && root.kind == RootKind::Dropped
        };
        if self.roots.iter().any(dropped) {
            self.roots.retain(|root| !dropped(root));
            self.rooted.remove(&generation);
            self.unlinked.remove(&generation);
        }
    }

    /// The nodes that the commits named ([`Self::node`]), each with the
    /// Merk it was named of.
    pub fn named(&self) -> impl Iterator<Item = (Identity, Generation)> + '_ {
        self.merks.iter().map(|(identity, of)| (*identity, *of))
    }

    /// Takes back that a commit named the node `identity`
    /// ([`Self::node`]): whoever is given the group is given no entry
    /// of it.
    pub fn unsay(&mut self, identity: Identity) {
        self.merks.remove(&identity);
    }

    /// How many nodes the commits named.
    pub fn nodes(&self) -> usize {
        self.merks.len()
    }

    /// The root Merk is entered under `prefix`.
    pub fn based(&mut self, prefix: Prefix) {
        self.base = Some(prefix);
    }

    /// The node `host` hosts the Merk `merk` at `position`, whatever
    /// its record says it hosts: a Merk that was entered under an
    /// element and has no node is named by nothing else. The node is
    /// given whole then, with what its record hosts, or with what the
    /// record below hosts where its record keeps that, and this Merk at
    /// its position. Its root is the one that was stated
    /// ([`Self::rooted`]), and none where none was.
    pub fn hosts(&mut self, host: Identity, position: u8, merk: MerkStated) {
        let hosted = self.hosting.entry(host).or_default();
        match hosted.binary_search_by_key(&position, |(at, _)| *at) {
            Ok(at) => hosted[at].1 = merk,
            Err(at) => hosted.insert(at, (position, merk)),
        }
    }

    /// The Merks that were said to hang under the node `host` beside
    /// what its record says ([`Self::hosts`]).
    pub fn hosted_beside(&self, host: Identity) -> impl Iterator<Item = Generation> + '_ {
        let said = self.hosting.get(&host).into_iter().flatten();
        said.map(|(_, merk)| merk.generation)
    }

    /// Whether a Merk was said to hang under the node `host` at
    /// `position` ([`Self::hosts`]).
    pub fn hosts_at(&self, host: Identity, position: u8) -> bool {
        let said = self.hosting.get(&host);
        said.is_some_and(|said| said.iter().any(|(at, _)| *at == position))
    }

    /// The epoch that the group is sealed over covers the identities up
    /// to `covered`: a node that is removed and is not above them has a
    /// record there, and is given with its place or not at all.
    pub fn over(&mut self, covered: Counter) {
        self.covered = Some(covered);
    }

    /// Takes what the group of one commit says, as the log states it:
    /// the group of the commit after the last that was taken. `base` is
    /// the prefix of the root Merk.
    ///
    /// A node entry names its node in the Merk that the group named
    /// last. The whole record of a host states the root and the mark of
    /// each Merk that it hosts. The entry of a namespace that no
    /// element hosts, and a drop record, are roots with their rows; any
    /// other row of the flat tree is a row.
    pub fn read(&mut self, group: &LogGroup<'_>, base: &Prefix) -> Result<(), ReadFault> {
        let row = |fault: lignin_format::v2::Fault| ReadFault::Row(fault.to_string());
        self.commit(group.version(), group.counter());
        self.based(*base);
        let mut merk: Option<Generation> = None;
        // The row whose value is still to come, with its length.
        let mut coming: Option<(Box<[u8]>, Vec<u8>, usize)> = None;
        let named = |root: Option<(Identity, Option<Place>)>| {
            root.map(|(identity, hint)| Root {
                identity,
                hint,
                key: Key::new(b""),
            })
        };
        for entry in group.entries() {
            if !matches!(entry, Logged::ValueBytes(_)) && coming.is_some() {
                return Err(ReadFault::Value);
            }
            match entry {
                Logged::Counter(_) => {}
                Logged::Merk(named) => merk = Some(named.generation()),
                Logged::Record(record) => {
                    self.node(record.identity, merk.ok_or(ReadFault::NoMerk)?);
                    if let LogHosting::Merks(merks) = record.hosting {
                        for hosted in merks.iter() {
                            self.rooted(hosted.generation, named(hosted.root));
                            self.unlinked(hosted.generation, hosted.unlinked);
                        }
                    }
                }
                Logged::Change(change) => {
                    self.node(change.identity, merk.ok_or(ReadFault::NoMerk)?);
                }
                Logged::Removed { identity, .. } => {
                    self.node(identity, merk.ok_or(ReadFault::NoMerk)?);
                }
                // The bytes of a node's value are the layer's. Those of
                // a row's are taken here.
                Logged::ValueBytes(bytes) => {
                    if let Some((key, mut so_far, len)) = coming.take() {
                        so_far.extend_from_slice(bytes);
                        match so_far.len().cmp(&len) {
                            std::cmp::Ordering::Less => coming = Some((key, so_far, len)),
                            std::cmp::Ordering::Equal => self.row(&key, Some(Arc::from(so_far))),
                            std::cmp::Ordering::Greater => return Err(ReadFault::Value),
                        }
                    }
                }
                Logged::FlatPut { key, value } => match value {
                    LogValue::Stated { len, here } if here.len() == len as usize => {
                        self.row(key, Some(Arc::from(here)));
                    }
                    LogValue::Stated { len, here } => {
                        coming = Some((key.into(), here.to_vec(), len as usize));
                    }
                    LogValue::Kept { .. } => return Err(ReadFault::Value),
                },
                Logged::FlatRemove(key) => self.row(key, None),
                Logged::Adopted(_) => return Err(ReadFault::Adopted),
                Logged::Namespace(entry) => {
                    let of = Row::Namespace {
                        prefix: entry.prefix,
                        generation: entry.generation,
                    };
                    let key = of.key().map_err(row)?;
                    match entry.unhosted {
                        Some(unhosted) => {
                            self.rooted(entry.generation, named(unhosted.root));
                            let kind = match entry.prefix == base {
                                true => RootKind::Base,
                                false => RootKind::Unhosted,
                            };
                            let stated = RootStated {
                                kind,
                                own_value_pages: false,
                                prefix: Some(*entry.prefix),
                                row: Some(RowStated {
                                    key: key.into(),
                                    tree_type: entry.tree_type,
                                    columns: entry.columns,
                                    unlinked: entry.unlinked,
                                }),
                            };
                            self.root(entry.generation, stated);
                        }
                        None => {
                            let said = NamespaceEntry {
                                tree_type: entry.tree_type,
                                columns: entry.columns,
                                unlinked: entry.unlinked,
                                unhosted: None,
                            };
                            let mut value = Vec::new();
                            said.write(&mut value).map_err(row)?;
                            self.row(&key, Some(Arc::from(value)));
                        }
                    }
                }
                Logged::Dropped(record) => {
                    let of = Row::Drop {
                        prefix: record.prefix,
                        generation: record.generation,
                    };
                    let key = of.key().map_err(row)?;
                    let root = record.unhosted.and_then(|unhosted| unhosted.root);
                    self.rooted(record.generation, named(root));
                    let stated = RootStated {
                        kind: RootKind::Dropped,
                        own_value_pages: false,
                        prefix: Some(*record.prefix),
                        row: Some(RowStated {
                            key: key.into(),
                            tree_type: record.tree_type,
                            columns: record.columns,
                            unlinked: record.unlinked,
                        }),
                    };
                    self.root(record.generation, stated);
                }
            }
        }
        match coming {
            Some(_) => Err(ReadFault::Value),
            None => Ok(()),
        }
    }
}

/// A Merk that a record of the epoch below hosts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostedBelow {
    /// The type of the tree, as the one byte its writer gave it.
    pub tree_type: u8,
    /// The generation of the subtree.
    pub generation: Generation,
    /// The Merk holds a record that no node links.
    pub unlinked: bool,
    /// The Merk's root, or `None` for a Merk with no node.
    pub root: Option<Named>,
}

/// What names the Merk under a prefix in an epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnderBelow {
    /// The generation of the Merk.
    pub generation: Generation,
    /// The type of the tree, as the one byte its writer gave it.
    pub tree_type: u8,
    /// The columns that hold records of the Merk's namespace, where an
    /// entry among the namespaces says them, and none otherwise.
    pub columns: Columns,
    /// The Merk holds a record that no node links.
    pub unlinked: bool,
    /// The Merk's root, or `None` for a Merk with no node.
    pub root: Option<Named>,
    /// Every value of the Merk lies in value pages of the Merk's own.
    pub own_value_pages: bool,
}

/// The epoch that a group is sealed over.
pub trait Below {
    /// What a read of that epoch fails with.
    type Error;

    /// The place that the hand-over which made the epoch gave the node
    /// `identity`, or `None` where it gave it none.
    fn moved(&self, identity: Identity) -> Option<Place>;

    /// The Merks that the record of the node `host`, which lies at
    /// `at`, hosts in the epoch, by position.
    fn hosted(&self, host: Identity, at: Place) -> Result<Vec<HostedBelow>, Self::Error>;

    /// Whether `value_hash` is the hash that a reader of a page makes of
    /// `value` alone.
    fn follows(&self, value: &[u8], value_hash: &super::Hash) -> bool;

    /// Whether the record of the node `identity`, which lies at `at`,
    /// goes without the hash of its value in the epoch.
    fn goes_without(&self, identity: Identity, at: Place) -> Result<bool, Self::Error>;

    /// What names the Merk under `prefix` in the epoch, or `None`
    /// where the epoch has no Merk there.
    fn under(&self, prefix: &Prefix) -> Result<Option<UnderBelow>, Self::Error>;
}

/// Why a group is not given to the maker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GivenError<E> {
    /// No commit ended in the group.
    NoCommit,
    /// A commit named the node, and the group holds no entry of it.
    NoEntry(Identity),
    /// A link of the node's record names its child by a key alone.
    Unnamed(Identity),
    /// The node is named by a link or as a root, has no entry and no
    /// place.
    NoPlace(Identity),
    /// A Merk that a record hosts is stated with no root, and the
    /// record below names a root of it that the group does not remove.
    RootLost(Generation),
    /// The root of the Merk was stated, and the record of the node
    /// that hosts it keeps what its page hosts.
    RootUnnamed(Identity, Generation),
    /// The entry keeps the value or the hosted Merks of a record in the
    /// epoch below, or states hashes over one, and the node has none
    /// there.
    NoRecordBelow(Identity),
    /// The record of the host names the Merk, and neither a commit of
    /// the group nor the host's record in the epoch below says its
    /// root.
    Unrooted(Identity, Generation),
    /// The node hosts more Merks than a record can state.
    Hosted(Identity),
    /// The node would host a Merk behind a place that holds none: one
    /// of its Merks goes and one behind it stays, or a Merk is stated
    /// at a place behind the next that is free.
    PlaceLeft(Identity),
    /// A root is named with no statement of its Merk's root.
    RootUnsaid(Generation),
    /// No commit stated what names the root Merk, and the epoch below
    /// has none, or the prefix of the root Merk was not said.
    NoBase,
    /// The epoch below was not read.
    Below(E),
}

impl<E: fmt::Display> fmt::Display for GivenError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoCommit => f.write_str("a group in which no commit ended"),
            Self::NoEntry(node) => write!(f, "the node {node} is named and has no entry"),
            Self::Unnamed(node) => {
                write!(
                    f,
                    "a link of the node {node} names its child by a key alone"
                )
            }
            Self::NoPlace(node) => write!(f, "the node {node} has no entry and no place"),
            Self::NoRecordBelow(node) => write!(
                f,
                "the entry of the node {node} keeps what a record below has, and the node has \
                 none"
            ),
            Self::Unrooted(host, merk) => write!(
                f,
                "nothing says the root of the Merk {merk} that the node {host} hosts"
            ),
            Self::Hosted(node) => write!(f, "the node {node} hosts more than four Merks"),
            Self::PlaceLeft(node) => write!(
                f,
                "the node {node} would host a Merk behind a place that holds none"
            ),
            Self::RootUnsaid(merk) => write!(f, "nothing says the root of the Merk {merk}"),
            Self::NoBase => f.write_str("nothing names the root Merk"),
            Self::RootUnnamed(node, merk) => write!(
                f,
                "the root of the Merk {merk:?} is stated, and the record of its host {node} keeps \
                 what its page hosts"
            ),
            Self::RootLost(merk) => write!(
                f,
                "the Merk {merk:?} is stated with no root, and its root below is not removed"
            ),
            Self::Below(error) => write!(f, "the epoch below: {error}"),
        }
    }
}

/// One entry, with what was made exact of it.
#[derive(Debug, Clone, Copy)]
struct Laid<'a> {
    identity: Identity,
    generation: Generation,
    at: Option<Place>,
    entry: &'a Entry,
    left: Option<Named>,
    right: Option<Named>,
    /// The Merks that its record states, in [`Given::hosted`].
    hosts: Option<(u32, u32)>,
    /// Whether the record goes without the hash of its value.
    without_hash: bool,
}

/// A group as the maker reads it: the entries of a [`Group`] with what
/// its commits [`Stated`], over one epoch.
#[derive(Debug)]
pub struct Given<'a> {
    covers: CommitVersion,
    counter: Counter,
    /// In the order of the identities.
    entries: Vec<Laid<'a>>,
    hosted: Vec<MerkBy>,
    roots: Vec<Rooted>,
    rows: &'a BTreeMap<Box<[u8]>, Option<Arc<[u8]>>>,
}

/// A root that the group names, with its row.
#[derive(Debug, Clone)]
struct Rooted {
    kind: RootKind,
    generation: Generation,
    own_value_pages: bool,
    root: Option<Named>,
    row: Option<RowStated>,
}

fn place_of(entry: &Entry) -> Option<Place> {
    match entry {
        Entry::Record(record) | Entry::Hashes(record) => record.cell,
        Entry::Removed(gone) => gone.1,
    }
}

impl Stated {
    /// The group `group`, whose commits said this, over the epoch
    /// `below`.
    pub fn seal<'a, B: Below + ?Sized>(
        &'a self,
        group: &'a Group,
        below: &B,
    ) -> Result<Given<'a>, GivenError<B::Error>> {
        let (Some(covers), Some(counter)) = (self.covers, self.counter) else {
            return Err(GivenError::NoCommit);
        };
        let exact = |identity: Identity, hint: Option<Place>| below.moved(identity).or(hint);
        // A node as a link, a hosted root or a root names it: where its
        // entry says, or by its hint where it has none.
        let named = |identity: Identity, hint: Option<Place>| {
            let held = || group.get(identity).and_then(place_of);
            let at = match self.merks.contains_key(&identity) {
                true => exact(identity, held()),
                // A node that no commit stated: where the layer holds an
                // entry of it all the same, that entry changed nothing
                // of the record of its page, and says where it lies.
                false => match exact(identity, hint.or_else(held)) {
                    Some(at) => Some(at),
                    None => return Err(GivenError::NoPlace(identity)),
                },
            };
            Ok(Named { identity, at })
        };
        let child = |of: Identity, link: &Option<Link>| match link {
            None => Ok(None),
            Some(link) => {
                let child = link.child.ok_or(GivenError::Unnamed(of))?;
                named(child, link.hint).map(Some)
            }
        };
        let mut entries = Vec::with_capacity(self.merks.len());
        let mut hosted: Vec<MerkBy> = Vec::new();
        // The Merks that the group drops: no node hosts one from here
        // on.
        let dropped = |generation: Generation| {
            let drops = |(named, root): &(Generation, RootStated)| {
                *named == generation && root.kind == RootKind::Dropped
            };
            self.roots.iter().any(drops)
        };
        let drops = self
            .roots
            .iter()
            .any(|(_, root)| root.kind == RootKind::Dropped);
        // A node of a Merk that the group drops may name a Merk that
        // stands on under another host: a subtree that was left behind
        // under its tree and is entered again under the tree that took
        // its place. Such a Merk is hosted where a node of a Merk that
        // stays names it, and the node of the dropped Merk names it no
        // more.
        let mut hosted_on: Vec<Generation> = Vec::new();
        if drops {
            for (host, named) in &self.hosting {
                if self.merks.get(host).is_some_and(|of| !dropped(*of)) {
                    hosted_on.extend(named.iter().map(|(_, merk)| merk.generation));
                }
            }
            for (identity, of) in &self.merks {
                if !dropped(*of)
                    && let Some(Entry::Record(record) | Entry::Hashes(record)) =
                        group.get(*identity)
                    && let Hosts::These(merks) = &record.hosts
                {
                    hosted_on.extend(merks.iter().map(|merk| merk.generation));
                }
            }
            hosted_on.sort_unstable();
            hosted_on.dedup();
        }
        let goes = |host: Generation, named: Generation| {
            dropped(named) || (dropped(host) && hosted_on.binary_search(&named).is_ok())
        };
        for (&identity, &generation) in &self.merks {
            let entry = group.get(identity).ok_or(GivenError::NoEntry(identity))?;
            let at = exact(identity, place_of(entry));
            let mut laid = Laid {
                identity,
                generation,
                at,
                entry,
                left: None,
                right: None,
                hosts: None,
                without_hash: false,
            };
            // A value that the record below keeps has the hash that the
            // record below has or goes without.
            let kept = |at: Option<Place>| match at {
                Some(at) => below.goes_without(identity, at).map_err(GivenError::Below),
                None => Ok(false),
            };
            match entry {
                // A node that the group made and removed was never a
                // node of the pages. One that the pages cover has its
                // record there, and that record goes by its place.
                Entry::Removed(_) if at.is_none() => {
                    let last = self.covered.and_then(|covered| covered.last());
                    if last.is_some_and(|last| identity <= last) {
                        return Err(GivenError::NoPlace(identity));
                    }
                    continue;
                }
                Entry::Removed(_) => {}
                Entry::Hashes(_) if at.is_none() => {
                    return Err(GivenError::NoRecordBelow(identity));
                }
                Entry::Hashes(_) => laid.without_hash = kept(at)?,
                Entry::Record(record) => {
                    if at.is_none() && matches!(record.value, Value::Cell) {
                        return Err(GivenError::NoRecordBelow(identity));
                    }
                    laid.without_hash = match &record.value {
                        Value::Cell => kept(at)?,
                        Value::Bytes(bytes) => {
                            bytes.len() <= INLINE_VALUE_MAX
                                && below.follows(bytes, &record.value_hash)
                        }
                    };
                    laid.left = child(identity, &record.left)?;
                    laid.right = child(identity, &record.right)?;
                    if let Hosts::These(merks) = &record.hosts
                        && !merks.is_empty()
                    {
                        if merks.len() > 4 {
                            return Err(GivenError::Hosted(identity));
                        }
                        // What the record below hosts is read once, and
                        // only where the group leaves something of a
                        // Merk unsaid.
                        let mut of_below: Option<Vec<HostedBelow>> = None;
                        let from = hosted.len();
                        let mut gone = false;
                        for merk in merks.iter() {
                            // A Merk that the group drops is hosted no
                            // more, and one after it would take its
                            // place.
                            if drops && goes(generation, merk.generation) {
                                gone = true;
                                continue;
                            }
                            if gone {
                                return Err(GivenError::PlaceLeft(identity));
                            }
                            let said = self.rooted.get(&merk.generation);
                            let kind = merk.tree_type.as_ref().and_then(|bytes| bytes.first());
                            let marked = self.unlinked.contains_key(&merk.generation);
                            // A root that is stated with no place, has
                            // no entry and was given no place by the
                            // last hand-over lies where the record of
                            // its host names it below.
                            let placed = match said {
                                Some(Some(root)) => {
                                    root.hint.is_some()
                                        || self.merks.contains_key(&root.identity)
                                        || below.moved(root.identity).is_some()
                                }
                                Some(None) => true,
                                None => false,
                            };
                            let known = match (said, kind, at) {
                                (Some(_), Some(_), _) if marked && placed => None,
                                (_, _, None) => None,
                                (_, _, Some(at)) => {
                                    if of_below.is_none() {
                                        let read = below.hosted(identity, at);
                                        of_below = Some(read.map_err(GivenError::Below)?);
                                    }
                                    let read = of_below.as_deref().unwrap_or_default();
                                    read.iter()
                                        .find(|known| known.generation == merk.generation)
                                }
                            };
                            let root = match (said, known) {
                                // A Merk that ends with no node had its
                                // root removed: one that is stated so
                                // while its root below has no such
                                // entry would be lost with every node.
                                (Some(None), Some(known)) => {
                                    let ended = |root: &Named| {
                                        matches!(group.get(root.identity), Some(Entry::Removed(_)))
                                    };
                                    if known.root.as_ref().is_some_and(|root| !ended(root)) {
                                        return Err(GivenError::RootLost(merk.generation));
                                    }
                                    None
                                }
                                (Some(None), None) => None,
                                (Some(Some(root)), known) => {
                                    let there = known.and_then(|known| known.root);
                                    let there = there.filter(|at| at.identity == root.identity);
                                    let hint = root.hint.or(there.and_then(|at| at.at));
                                    Some(named(root.identity, hint)?)
                                }
                                (None, Some(known)) => match known.root {
                                    Some(root) => Some(named(root.identity, root.at)?),
                                    None => None,
                                },
                                (None, None) => {
                                    return Err(GivenError::Unrooted(identity, merk.generation));
                                }
                            };
                            let marked = match self.unlinked.get(&merk.generation) {
                                Some(said) => *said,
                                None => known.is_some_and(|known| known.unlinked),
                            };
                            hosted.push(MerkBy {
                                tree_type: match (kind, known) {
                                    (Some(kind), _) => *kind,
                                    (None, Some(known)) => known.tree_type,
                                    (None, None) => 0,
                                },
                                generation: merk.generation,
                                unlinked: marked,
                                root,
                            });
                        }
                        laid.hosts = Some((from as u32, hosted.len() as u32));
                    }
                }
            }
            // What the commits say the node hosts beside its record.
            if let Some(extra) = self.hosting.get(&identity)
                && let Entry::Record(record) | Entry::Hashes(record) = entry
            {
                if matches!(entry, Entry::Hashes(_)) {
                    laid.left = child(identity, &record.left)?;
                    laid.right = child(identity, &record.right)?;
                }
                // The places of the Merks below that go: one that the
                // group drops, which a Merk said here takes the place
                // of, or which is the last of what the node hosts.
                let mut gone_at: Vec<usize> = Vec::new();
                let from = match laid.hosts {
                    Some((from, _)) => from as usize,
                    None => {
                        let from = hosted.len();
                        // A record that keeps what its page hosts has
                        // those Merks as the record below names them.
                        if let (Hosts::Cell, Some(at)) = (&record.hosts, at) {
                            let known = below.hosted(identity, at).map_err(GivenError::Below)?;
                            for known in known {
                                // A Merk whose root a commit stated is
                                // one of those that are said here, or
                                // nothing names its root. A root that
                                // is stated as the record below names
                                // it says nothing new: so the record
                                // of a host that a commit states as it
                                // is committed, for another of the
                                // Merks that the node hosts.
                                let said = |(_, merk): &(u8, MerkStated)| {
                                    merk.generation == known.generation
                                };
                                let below = known.root.as_ref().map(|root| root.identity);
                                let moved = |stated: &Option<Root>| {
                                    stated.as_ref().map(|root| root.identity) != below
                                };
                                if drops && goes(generation, known.generation) {
                                    gone_at.push(hosted.len() - from);
                                } else if self.rooted.get(&known.generation).is_some_and(moved)
                                    && !extra.iter().any(said)
                                {
                                    return Err(GivenError::RootUnnamed(
                                        identity,
                                        known.generation,
                                    ));
                                }
                                hosted.push(MerkBy {
                                    tree_type: known.tree_type,
                                    generation: known.generation,
                                    unlinked: known.unlinked,
                                    root: known.root,
                                });
                            }
                        }
                        from
                    }
                };
                for (position, merk) in extra {
                    let root = match self.rooted.get(&merk.generation) {
                        Some(Some(root)) => Some(named(root.identity, root.hint)?),
                        Some(None) | None => None,
                    };
                    let by = MerkBy {
                        tree_type: merk.tree_type,
                        generation: merk.generation,
                        unlinked: merk.unlinked,
                        root,
                    };
                    let place = from + usize::from(*position);
                    match place.cmp(&hosted.len()) {
                        std::cmp::Ordering::Less => hosted[place] = by,
                        std::cmp::Ordering::Equal => hosted.push(by),
                        std::cmp::Ordering::Greater => return Err(GivenError::PlaceLeft(identity)),
                    }
                }
                // A Merk that goes leaves no place between two that
                // stay.
                for place in gone_at.into_iter().rev() {
                    let taken = extra.iter().any(|(at, _)| usize::from(*at) == place);
                    match (taken, from + place + 1 == hosted.len()) {
                        (true, _) => {}
                        (false, true) => {
                            hosted.pop();
                        }
                        (false, false) => return Err(GivenError::PlaceLeft(identity)),
                    }
                }
                if hosted.len() - from > 4 {
                    return Err(GivenError::Hosted(identity));
                }
                laid.hosts = Some((from as u32, hosted.len() as u32));
            }
            // A record that keeps what its page hosts would keep a
            // Merk that the group drops: it is given with the others,
            // as the record below names them, and with none where it
            // hosted the dropped Merk alone. A Merk after one that goes
            // would take its place, and is refused.
            if drops
                && laid.hosts.is_none()
                && let Entry::Record(record) | Entry::Hashes(record) = entry
                && matches!(record.hosts, Hosts::Cell)
                && let Some(at) = at
            {
                let known = below.hosted(identity, at).map_err(GivenError::Below)?;
                if known.iter().any(|known| goes(generation, known.generation)) {
                    if matches!(entry, Entry::Hashes(_)) {
                        laid.left = child(identity, &record.left)?;
                        laid.right = child(identity, &record.right)?;
                    }
                    let from = hosted.len();
                    let mut gone = false;
                    for known in known {
                        if goes(generation, known.generation) {
                            gone = true;
                            continue;
                        }
                        if gone {
                            return Err(GivenError::PlaceLeft(identity));
                        }
                        hosted.push(MerkBy {
                            tree_type: known.tree_type,
                            generation: known.generation,
                            unlinked: known.unlinked,
                            root: known.root,
                        });
                    }
                    laid.hosts = Some((from as u32, hosted.len() as u32));
                }
            }
            entries.push(laid);
        }
        let mut roots = Vec::with_capacity(self.roots.len() + 1);
        // The root Merk is among the roots of every group. Where no
        // commit stated what names it, the epoch below says it, with
        // the root that a commit may have stated all the same.
        if !self
            .roots
            .iter()
            .any(|(_, root)| root.kind == RootKind::Base)
        {
            let prefix = self.base.ok_or(GivenError::NoBase)?;
            let there = below.under(&prefix).map_err(GivenError::Below)?;
            let there = there.ok_or(GivenError::NoBase)?;
            let of = Row::Namespace {
                prefix: &prefix,
                generation: there.generation,
            };
            let key = of.key().map_err(|_| GivenError::NoBase)?;
            let root = match self.rooted.get(&there.generation) {
                Some(Some(root)) => {
                    let known = there.root.filter(|at| at.identity == root.identity);
                    Some(named(
                        root.identity,
                        root.hint.or(known.and_then(|at| at.at)),
                    )?)
                }
                Some(None) => None,
                None => match there.root {
                    Some(root) => Some(named(root.identity, root.at)?),
                    None => None,
                },
            };
            roots.push(Rooted {
                kind: RootKind::Base,
                generation: there.generation,
                own_value_pages: there.own_value_pages,
                root,
                row: Some(RowStated {
                    key: key.into(),
                    tree_type: there.tree_type,
                    columns: there.columns,
                    unlinked: there.unlinked,
                }),
            });
        }
        for (generation, root) in &self.roots {
            let said = self.rooted.get(generation);
            let said = said.ok_or(GivenError::RootUnsaid(*generation))?;
            // What names the Merk below, where its prefix is known and
            // the Merk there is this one.
            let there = match &root.prefix {
                Some(prefix) => below.under(prefix).map_err(GivenError::Below)?,
                None => None,
            };
            let there = there.filter(|there| there.generation == *generation);
            roots.push(Rooted {
                kind: root.kind,
                generation: *generation,
                own_value_pages: match there {
                    Some(there) => there.own_value_pages,
                    None => root.own_value_pages,
                },
                root: match said {
                    Some(root) => {
                        let known = there.and_then(|there| there.root);
                        let known = known.filter(|at| at.identity == root.identity);
                        Some(named(
                            root.identity,
                            root.hint.or(known.and_then(|at| at.at)),
                        )?)
                    }
                    None => None,
                },
                row: root.row.clone(),
            });
        }
        Ok(Given {
            covers,
            counter,
            entries,
            hosted,
            roots,
            rows: &self.rows,
        })
    }
}

fn link_by(link: &Link, child: Named) -> LinkBy<'_> {
    LinkBy {
        child,
        key_len: link.key.len() as u8,
        heights: Heights {
            left: link.side.heights.0,
            right: link.side.heights.1,
        },
        hash: &link.side.hash,
        aggregate: &link.side.aggregate,
    }
}

impl<'a> Given<'a> {
    /// How many entries the maker is given.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the maker is given no entry.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn record_by<'s>(&'s self, laid: &Laid<'a>, record: &'a Record) -> RecordBy<'s> {
        let side = |link: &'a Option<Link>, child: Option<Named>| match (link, child) {
            (Some(link), Some(child)) => Some(link_by(link, child)),
            _ => None,
        };
        RecordBy {
            key: &record.key,
            left: side(&record.left, laid.left),
            right: side(&record.right, laid.right),
            feature: &record.feature,
            value_hash: (!laid.without_hash).then_some(&record.value_hash),
            hosting: match (&record.hosts, laid.hosts, laid.at) {
                // Every Merk that the record below hosted goes.
                (_, Some((from, to)), _) if from == to => HostingBy::Nothing,
                (_, Some((from, to)), _) => {
                    HostingBy::Merks(&self.hosted[from as usize..to as usize])
                }
                (Hosts::Cell, None, Some(_)) => HostingBy::Kept,
                (Hosts::Cell | Hosts::These(_), None, _) => HostingBy::Nothing,
            },
            value: match &record.value {
                Value::Cell => ValueBy::Kept,
                Value::Bytes(bytes) => {
                    let mut kind = [0; KIND_LEN];
                    for (to, from) in kind.iter_mut().zip(bytes.iter()) {
                        *to = *from;
                    }
                    ValueBy::Stated(bytes, ValueKind(kind))
                }
            },
        }
    }

    fn by<'s>(&'s self, laid: &Laid<'a>) -> EntryBy<'s> {
        let change = match laid.entry {
            Entry::Removed(_) => Change::Removed,
            // A node whose hashes alone changed, and that hosts a Merk
            // which its record does not name, is given whole.
            Entry::Hashes(record) if laid.hosts.is_some() => {
                Change::Record(self.record_by(laid, record))
            }
            Entry::Hashes(record) => Change::Hashes {
                left: record.left.as_ref().map(|link| &link.side.hash),
                right: record.right.as_ref().map(|link| &link.side.hash),
                value_hash: (!laid.without_hash).then_some(&record.value_hash),
            },
            Entry::Record(record) => Change::Record(self.record_by(laid, record)),
        };
        EntryBy {
            identity: laid.identity,
            generation: laid.generation,
            at: laid.at,
            change,
        }
    }
}

impl group::Group for Given<'_> {
    fn covers(&self) -> CommitVersion {
        self.covers
    }

    fn counter(&self) -> Counter {
        self.counter
    }

    fn entry(&self, identity: Identity) -> Option<EntryBy<'_>> {
        let at = self
            .entries
            .binary_search_by_key(&identity, |laid| laid.identity);
        at.ok().map(|at| self.by(&self.entries[at]))
    }

    fn entries(&self) -> impl Iterator<Item = EntryBy<'_>> + '_ {
        self.entries.iter().map(|laid| self.by(laid))
    }

    fn roots(&self) -> impl Iterator<Item = RootBy<'_>> + '_ {
        self.roots.iter().map(|root| RootBy {
            kind: root.kind,
            generation: root.generation,
            own_value_pages: root.own_value_pages,
            root: root.root,
            row: root.row.as_ref().map(|row| RootRow {
                key: &row.key,
                tree_type: row.tree_type,
                columns: row.columns,
                unlinked: row.unlinked,
            }),
        })
    }

    fn rows(&self) -> impl Iterator<Item = RowBy<'_>> + '_ {
        self.rows.iter().map(|(key, value)| RowBy {
            key,
            value: value.as_deref(),
        })
    }
}

#[cfg(test)]
mod tests;
