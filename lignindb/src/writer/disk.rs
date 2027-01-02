//! A page store on disk under a session: the group of each commit of
//! the session is appended to the store's log before anything of the
//! commit is kept or published, the commits are made into pages of the
//! store by a write-back, and the session reads those pages from then
//! on.
//!
//! The store is the page store of the new design
//! (`lignin_store::v2`). One write-back is made at a time, by the
//! thread that hands over, which holds the lock that a commit holds
//! ([`Session::hand_over`]): no commit runs beside it.
//!
//! **What is durable.** An append makes nothing durable, and neither
//! does a commit of the session: [`DiskPages::sync`] makes every commit
//! durable that has happened. A write-back is durable when the store
//! has handed it over, and the log is cut behind it, up to what its
//! record covers.
//!
//! **What a call that fails leaves.** A group that the log does not
//! take leaves the store as it was, and its commit has not happened. A
//! write-back that fails before the store hands it over leaves the
//! pages and the session as they were: the commits stay to be handed
//! over. A cut of the log that fails behind a hand-over leaves the
//! pages handed over and the log longer than it has to be: it is said
//! by [`DiskPages::uncut`], and the next hand-over cuts.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, PoisonError,
    },
};

use lignin_io::Vfs;
use lignin_store::v2::{CommitVersion, Counter, Error as StoreError, First, Options, Store, View};
use lignin_tree::{
    layer::{
        Below, Entry, Generation, Given, Handle, HostedBelow, Hosts as Hosting, Identity, Link,
        Place, Value,
    },
    maker::{
        group::{Change, EntryBy, Group, HostingBy, LinkBy, MerkBy, RootKind, ValueBy},
        lay_out, MakeError,
    },
};

use super::{
    base::Base,
    fault::{planted, Fault},
    lower::Made,
    over::{Epoch, Hosts, Over, TreeTypes},
    session::NotMade,
    Recovered, Session, WriterError,
};
use crate::txn::Subtree;

/// What the maker stopped at, as a hand-over is answered: an answer of
/// the store says nothing of the group, and every other is of it.
fn not_made(error: &MakeError) -> NotMade {
    match error {
        MakeError::Store(_) => NotMade::Store(error.to_string()),
        _ => NotMade::Group(error.to_string()),
    }
}

/// How many times a call of the store is made again while the store
/// answers that it is not ready and that nothing was taken.
const TRIES: usize = 4_096;

/// A Merk that a node hosts, as the maker is given it or as a page
/// has it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HostedAs {
    generation: Generation,
    /// The tree type, as the one byte of it.
    tree_type: u8,
    /// Whether the Merk holds a record that no node links.
    unlinked: bool,
    root: Option<Named>,
}

impl HostedAs {
    fn by(merk: &MerkBy) -> Self {
        Self {
            generation: merk.generation,
            tree_type: merk.tree_type,
            unlinked: merk.unlinked,
            root: merk.root.map(|root| (root.identity, root.at)),
        }
    }

    fn below(merk: &HostedBelow) -> Self {
        Self {
            generation: merk.generation,
            tree_type: merk.tree_type,
            unlinked: merk.unlinked,
            root: merk.root.map(|root| (root.identity, root.at)),
        }
    }
}

/// The Merks that a node hosts, by position.
type HostedBy = Vec<HostedAs>;

/// A link of a record, as the maker is given it or as a page has it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LinkAs {
    child: Named,
    key_len: u8,
    heights: (u8, u8),
    hash: [u8; 32],
    aggregate: Vec<u8>,
}

impl LinkAs {
    fn by(link: LinkBy<'_>) -> Self {
        Self {
            child: (link.child.identity, link.child.at),
            key_len: link.key_len,
            heights: (link.heights.left, link.heights.right),
            hash: *link.hash,
            aggregate: link.aggregate.to_vec(),
        }
    }
}

/// The record of a node, whole: everything that the maker is given of
/// a node, and everything that a page holds of one.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordAs {
    key: Vec<u8>,
    left: Option<LinkAs>,
    right: Option<LinkAs>,
    feature: Vec<u8>,
    value_hash: [u8; 32],
    value: Vec<u8>,
    hosts: HostedBy,
}

impl RecordAs {
    /// The first thing that `other` has otherwise, by its name, with
    /// both: `None` for the same record.
    fn differs(&self, other: &Self) -> Option<String> {
        let said = |what: &str, ours: &dyn std::fmt::Debug, theirs: &dyn std::fmt::Debug| {
            Some(format!(
                "{what} {ours:?} by the hand-over and {theirs:?} by the open"
            ))
        };
        if self.hosts != other.hosts {
            return said("hosts", &self.hosts, &other.hosts);
        }
        if self.key != other.key {
            return said("has the key", &self.key, &other.key);
        }
        if self.left != other.left {
            return said("has the left link", &self.left, &other.left);
        }
        if self.right != other.right {
            return said("has the right link", &self.right, &other.right);
        }
        if self.feature != other.feature {
            return said("has the feature", &self.feature, &other.feature);
        }
        if self.value_hash != other.value_hash {
            return said(
                "has the hash of its value",
                &self.value_hash,
                &other.value_hash,
            );
        }
        if self.value != other.value {
            return said("has the value", &self.value, &other.value);
        }
        None
    }
}

/// What an entry of a group states of its node, as the maker is given
/// it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum StatedAs {
    /// The node is gone.
    Removed,
    /// The record of the pages with other hashes: of the left child,
    /// of the right child and of the value, each where it is given.
    Hashes([Option<[u8; 32]>; 3]),
    /// This record.
    Record {
        key: Vec<u8>,
        left: Option<LinkAs>,
        right: Option<LinkAs>,
        feature: Vec<u8>,
        /// `None` for a record that goes without the hash of its
        /// value.
        value_hash: Option<[u8; 32]>,
        /// `None` for the value that the record of the pages has.
        value: Option<Vec<u8>>,
        /// `None` for what the record of the pages hosts.
        hosts: Option<HostedBy>,
    },
}

/// An entry of a group: the Merk of its node, the place of the node's
/// record in the pages, and what it states.
type EntryAs = (Generation, Option<Place>, StatedAs);

/// The record of a node that the pages hold at a place: none for a
/// node that has no record there.
type Page<'a> = dyn Fn(Identity, Option<Place>) -> Result<Option<RecordAs>, String> + 'a;

/// The hash that the writer of a record makes of a value alone.
type Hashed<'a> = dyn Fn(&[u8]) -> [u8; 32] + 'a;

/// What names a root beside the Merk, the kind and the node of the
/// root: whether the values of the Merk lay in pages of their own, the
/// place of the root's record in the pages, and the row, with its key,
/// the tree type, the columns and the mark of a record that no node
/// links.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RootAs {
    own_value_pages: bool,
    at: Option<Place>,
    row: Option<(Vec<u8>, u8, lignin_format::v2::rows::Columns, bool)>,
}

/// A node as a link, a hosted root or a root names it: with the place
/// of its record in the pages, where it has one.
type Named = (Identity, Option<Place>);

/// What the pages hold under a node: the children that its record
/// links, and the Merks that the node hosts with their roots.
#[derive(Debug, Default)]
struct Under {
    children: Vec<Named>,
    merks: Vec<(Generation, Option<Named>)>,
}

/// [`Under`] of a node whose record lies at the place: nothing for a
/// node that has no record there.
type AskedUnder<'a> = dyn Fn(Identity, Option<Place>) -> Result<Under, String> + 'a;

/// The code of a drop record among the roots of [`Makes`].
const DROPPED: u8 = 2;

/// What a group gives to the maker, whole: what the dry run of an
/// open holds that open to, against the hand-over of the same commits
/// ([`DiskPages::would_recover`]).
#[derive(Debug, Default)]
struct Makes {
    /// The version that the group covers, and the identity counter
    /// behind it.
    ends: Option<(CommitVersion, Counter)>,
    /// Each flat row that the group states, with its value, and with
    /// none where the group removes it.
    rows: BTreeMap<Vec<u8>, Option<Vec<u8>>>,
    /// The roots that the group names by a row: of the root Merk, of a
    /// Merk that no element hosts and of one that is dropped, in the
    /// order of the generations.
    roots: Vec<(Generation, u8, Option<Identity>)>,
    /// What else names each of those roots, by the Merk and the kind.
    named: BTreeMap<(Generation, u8), RootAs>,
    /// Every entry of the group, by its node.
    nodes: BTreeMap<Identity, EntryAs>,
    /// The nodes that a drop record of the group takes
    /// ([`Self::take`]).
    taken: BTreeSet<Identity>,
    /// The Merks that a drop record of the group takes: each that one
    /// drops, and each that a node of [`Self::taken`] hosts.
    taken_merks: BTreeSet<Generation>,
}

impl Makes {
    fn of(given: &Given<'_>, under: &AskedUnder<'_>) -> Result<Self, String> {
        let mut makes = Self {
            ends: Some((Group::covers(given), Group::counter(given))),
            ..Self::default()
        };
        for row in Group::rows(given) {
            let value = row.value.map(<[u8]>::to_vec);
            makes.rows.insert(row.key.to_vec(), value);
        }
        for root in Group::roots(given) {
            let kind = match root.kind {
                RootKind::Base => 0,
                RootKind::Unhosted => 1,
                RootKind::Dropped => DROPPED,
            };
            let named = root.root.map(|root| root.identity);
            makes.roots.push((root.generation, kind, named));
            let row = root
                .row
                .map(|row| (row.key.to_vec(), row.tree_type, row.columns, row.unlinked));
            let whole = RootAs {
                own_value_pages: root.own_value_pages,
                at: root.root.and_then(|root| root.at),
                row,
            };
            makes.named.insert((root.generation, kind), whole);
        }
        makes.roots.sort_unstable();
        for entry in Group::entries(given) {
            let stated = match entry.change {
                Change::Removed => StatedAs::Removed,
                Change::Hashes {
                    left,
                    right,
                    value_hash,
                } => StatedAs::Hashes([left.copied(), right.copied(), value_hash.copied()]),
                Change::Record(record) => StatedAs::Record {
                    key: record.key.to_vec(),
                    left: record.left.map(LinkAs::by),
                    right: record.right.map(LinkAs::by),
                    feature: record.feature.to_vec(),
                    value_hash: record.value_hash.copied(),
                    value: match record.value {
                        ValueBy::Kept => None,
                        ValueBy::Stated(bytes, _) => Some(bytes.to_vec()),
                    },
                    hosts: match record.hosting {
                        HostingBy::Kept => None,
                        HostingBy::Nothing => Some(Vec::new()),
                        HostingBy::Merks(merks) => Some(merks.iter().map(HostedAs::by).collect()),
                        // No commit of this writer states it, and the
                        // replay of a log refuses a record that does.
                        HostingBy::Under => {
                            return Err(format!(
                                "the node {} is stated with a subtree under an element that is \
                                 no tree",
                                entry.identity
                            ));
                        }
                    },
                },
            };
            makes
                .nodes
                .insert(entry.identity, (entry.generation, entry.at, stated));
        }
        makes.take(given, under)?;
        Ok(makes)
    }

    /// Says what the drop records of the group take. The walk from the
    /// root of each goes through the entries of the group, by their
    /// links and by the roots of the Merks that they host, and from a
    /// node on that the group does not state as the pages have it. An
    /// entry that says its node is gone ends the walk there.
    fn take(&mut self, given: &Given<'_>, under: &AskedUnder<'_>) -> Result<(), String> {
        let mut ahead: Vec<Named> = Vec::new();
        for root in Group::roots(given) {
            if root.kind == RootKind::Dropped {
                self.taken_merks.insert(root.generation);
                ahead.extend(root.root.map(|root| (root.identity, root.at)));
            }
        }
        while let Some((node, at)) = ahead.pop() {
            if !self.taken.insert(node) {
                continue;
            }
            let (place, record) = match Group::entry(given, node) {
                Some(EntryBy {
                    change: Change::Removed,
                    ..
                }) => continue,
                Some(EntryBy {
                    at,
                    change: Change::Record(record),
                    ..
                }) => (at, Some(record)),
                Some(EntryBy {
                    at,
                    change: Change::Hashes { .. },
                    ..
                }) => (at, None),
                None => (at, None),
            };
            let below = match record {
                Some(record) => {
                    let links = [record.left, record.right].into_iter().flatten();
                    let children = links.map(|link| (link.child.identity, link.child.at));
                    let merks = match record.hosting {
                        HostingBy::Merks(merks) => {
                            let root = |merk: &lignin_tree::maker::group::MerkBy| {
                                let root = merk.root.map(|root| (root.identity, root.at));
                                (merk.generation, root)
                            };
                            merks.iter().map(root).collect()
                        }
                        HostingBy::Kept => under(node, place)?.merks,
                        HostingBy::Nothing | HostingBy::Under => Vec::new(),
                    };
                    Under {
                        children: children.collect(),
                        merks,
                    }
                }
                None => under(node, place)?,
            };
            ahead.extend(below.children);
            for (generation, root) in below.merks {
                self.taken_merks.insert(generation);
                ahead.extend(root);
            }
        }
        Ok(())
    }

    /// What the pages hold under `node`, where its record lies at
    /// `at`: nothing for a node that has no record there.
    fn under(below: &dyn Epoch, node: Identity, at: Option<Place>) -> Result<Under, String> {
        let Some(place) = at else {
            return Ok(Under::default());
        };
        let Some(record) = Base::at(below, Handle::at(node, place))? else {
            return Ok(Under::default());
        };
        let links = [&record.left, &record.right].into_iter().flatten();
        let children = links.filter_map(|link| Some((link.child?, link.hint)));
        let hosted = Below::hosted(below, node, place)?;
        let root = |merk: &lignin_tree::layer::HostedBelow| {
            let root = merk.root.map(|root| (root.identity, root.at));
            (merk.generation, root)
        };
        Ok(Under {
            children: children.collect(),
            merks: hosted.iter().map(root).collect(),
        })
    }

    /// The record of `node` that the pages hold at `at`, whole: none
    /// for a node that has no record there.
    fn page(
        below: &dyn Epoch,
        node: Identity,
        at: Option<Place>,
    ) -> Result<Option<RecordAs>, String> {
        let Some(place) = at else {
            return Ok(None);
        };
        let Some(record) = Base::at(below, Handle::at(node, place))? else {
            return Ok(None);
        };
        // The value is read at the place of the record: the prefix is
        // asked for nothing.
        let nowhere = Subtree::new([0; 32]);
        let value = Base::value(below, nowhere, &record.key, Handle::at(node, place))?;
        let link = |link: &Link| -> Result<LinkAs, String> {
            let Some(child) = link.child else {
                return Err(format!(
                    "a link of the node {node} names its child by a key alone in the pages"
                ));
            };
            Ok(LinkAs {
                child: (child, link.hint),
                key_len: link.key.len() as u8,
                heights: link.side.heights,
                hash: link.side.hash,
                aggregate: link.side.aggregate.to_vec(),
            })
        };
        let hosted = Below::hosted(below, node, place)?;
        Ok(Some(RecordAs {
            key: record.key.to_vec(),
            left: record.left.as_ref().map(link).transpose()?,
            right: record.right.as_ref().map(link).transpose()?,
            feature: record.feature.to_vec(),
            value_hash: record.value_hash,
            value,
            hosts: hosted.iter().map(HostedAs::below).collect(),
        }))
    }

    /// The first node of which the views of a session hold an entry,
    /// `laid`, that no group of the log states, `stated`, and that is
    /// not as its page has it: both makes are of the nodes that the
    /// log states, so a node that a commit changed and left out of its
    /// group is named here. A node that is gone for the views has no
    /// record in the pages, or a drop record of the log takes it,
    /// `taken`. A node that stands and has a record in the pages has
    /// that record in its key, its links, its feature, the hash of its
    /// value, its value and the Merks that it names.
    fn unstated(
        laid: &[(Identity, Entry)],
        stated: &BTreeMap<Identity, EntryAs>,
        taken: &BTreeSet<Identity>,
        page: &Page<'_>,
    ) -> Result<Option<String>, String> {
        for (node, entry) in laid {
            if stated.contains_key(node) || taken.contains(node) {
                continue;
            }
            let record = match entry {
                Entry::Removed(gone) => match page(*node, gone.1)? {
                    None => continue,
                    Some(_) => {
                        return Ok(Some(format!(
                            "the node {node} is gone for the views of the session, and no group \
                             of the log states it"
                        )));
                    }
                },
                Entry::Record(record) | Entry::Hashes(record) => record,
            };
            // A node that a commit made has no record in the pages.
            // Where it stands, a record of the log links it or names
            // it as a root, and an open refuses by name a group that
            // names a node with no entry and no place. Where its Merk
            // stands no more, its commit stated nothing of it, and
            // nobody reads it.
            let Some(below) = page(*node, record.cell)? else {
                continue;
            };
            let side = |link: &Option<Link>| {
                let link = link.as_ref()?;
                let heights = link.side.heights;
                Some((link.child, link.key.len(), heights, link.side.hash))
            };
            let below_side = |link: &Option<LinkAs>| {
                let link = link.as_ref()?;
                let key_len = usize::from(link.key_len);
                Some((Some(link.child.0), key_len, link.heights, link.hash))
            };
            let aggregate =
                |link: &Option<Link>| link.as_ref().map(|link| link.side.aggregate.to_vec());
            let below_aggregate =
                |link: &Option<LinkAs>| link.as_ref().map(|link| link.aggregate.clone());
            let names = match &record.hosts {
                Hosting::Cell => None,
                Hosting::These(merks) => Some(merks.iter().map(|merk| merk.generation).collect()),
            };
            let below_names: Vec<Generation> =
                below.hosts.iter().map(|merk| merk.generation).collect();
            let same = record.key[..] == below.key[..]
                && side(&record.left) == below_side(&below.left)
                && side(&record.right) == below_side(&below.right)
                && aggregate(&record.left) == below_aggregate(&below.left)
                && aggregate(&record.right) == below_aggregate(&below.right)
                && record.feature[..] == below.feature[..]
                && record.value_hash == below.value_hash
                && match &record.value {
                    Value::Cell => true,
                    Value::Bytes(bytes) => bytes[..] == below.value[..],
                }
                && names.is_none_or(|names: Vec<Generation>| names == below_names);
            if !same {
                return Ok(Some(format!(
                    "the views of the session hold an entry of the node {node} that is not as \
                     its page has it, and no group of the log states it"
                )));
            }
        }
        Ok(None)
    }

    /// The record that the entry `entry` leaves of `node`, whole, or
    /// `None` where it leaves none: what the entry keeps of the record
    /// in the pages is read there, and a record that goes without the
    /// hash of its value has the one that `hashed` makes of the value.
    fn left_by(
        node: Identity,
        (_, at, stated): &EntryAs,
        page: &Page<'_>,
        hashed: &Hashed<'_>,
    ) -> Result<Option<RecordAs>, String> {
        let no_record = || {
            format!(
                "the entry of the node {node} keeps what the record of its page has, and the \
                 node has none"
            )
        };
        match stated {
            StatedAs::Removed => Ok(None),
            StatedAs::Hashes([left, right, value_hash]) => {
                let mut record = page(node, *at)?.ok_or_else(no_record)?;
                for (hash, link) in [(left, &mut record.left), (right, &mut record.right)] {
                    match (hash, link) {
                        (Some(hash), Some(link)) => link.hash = *hash,
                        (Some(_), None) => {
                            return Err(format!(
                                "the entry of the node {node} states the hash of a child that \
                                 the record of its page has not"
                            ));
                        }
                        (None, _) => {}
                    }
                }
                if let Some(hash) = value_hash {
                    record.value_hash = *hash;
                }
                Ok(Some(record))
            }
            StatedAs::Record {
                key,
                left,
                right,
                feature,
                value_hash,
                value,
                hosts,
            } => {
                let kept = match value.is_none() || hosts.is_none() {
                    true => page(node, *at)?,
                    false => None,
                };
                let value = match (value, &kept) {
                    (Some(value), _) => value.clone(),
                    (None, Some(kept)) => kept.value.clone(),
                    (None, None) => return Err(no_record()),
                };
                // A node with no record in the pages hosts nothing
                // there.
                let hosts = match (hosts, kept) {
                    (Some(hosts), _) => hosts.clone(),
                    (None, Some(kept)) => kept.hosts,
                    (None, None) => Vec::new(),
                };
                Ok(Some(RecordAs {
                    key: key.clone(),
                    left: left.clone(),
                    right: right.clone(),
                    feature: feature.clone(),
                    value_hash: value_hash.unwrap_or_else(|| hashed(&value)),
                    value,
                    hosts,
                }))
            }
        }
    }

    /// In what an open that makes `opened` of the log makes other
    /// pages than the hand-over that makes `self` of the same commits,
    /// and how many differences were left out as lying under a drop.
    ///
    /// **What lies under a drop is not held to the hand-over.** A node
    /// that a drop record of the group takes for both of them, each by
    /// its own walk ([`Self::take`]), is compared in nothing: the
    /// hand-over lets go of what the commits stated of a Merk below a
    /// dropped one where its walk does not come to it, and leaves the
    /// pages there as they were, and an open writes what the log
    /// states of it. No reader comes below a drop, and the drop takes
    /// either. A node that only one of them has under a drop is held as
    /// any other, but for one that the other has nothing of, neither an
    /// entry nor a record in the pages, where a drop record of that
    /// other takes the Merk of the node too: a commit made that node
    /// below the tree that is dropped, the hand-over let go of it, and
    /// an open writes its record where its drop takes it. Both have
    /// the drop. Where the one that has nothing has no drop record
    /// that takes the Merk, the node is named.
    ///
    /// So of a tree that a commit deleted below a tree which a later
    /// commit deletes: the hand-over lets the removal of its element
    /// leave and withholds its drop record, and an open keeps both. A
    /// node that one of them states as gone lies under a drop for that
    /// one where a drop takes its Merk. A drop record that only one of
    /// them states is left out where the other comes to its Merk from
    /// a drop record of its own, and named everywhere else.
    ///
    /// **Everything else that the maker is given is held to the
    /// hand-over.** The version that the group covers and its counter;
    /// every flat row; every root that a row names, with its Merk, its
    /// kind, its node and the place of that node's record, whether the
    /// values of the Merk lay in pages of their own, and the row with
    /// its key, its tree type, its columns and its mark; and of every
    /// node that either of them states, its Merk, the place of its
    /// record and the record that the entry leaves, whole: the key,
    /// each link with the child, the child's place, the length of its
    /// key, its heights, its hash and its aggregate, the feature, the
    /// hash of the value, the value, and each Merk that the node hosts
    /// with its generation, its tree type, its mark and its root. An
    /// entry that states hashes alone, or that keeps the value or the
    /// hosts of its page, is read with its page ([`Self::left_by`]);
    /// a node that one of the two does not state is as its page has
    /// it, at the place that the entry of the other says. The Merk
    /// and the place of an entry are held by the lay-out that each of
    /// the two goes through before: it takes no entry that states
    /// another Merk than the one it is reached in, and none at another
    /// place than the record says that names its node.
    ///
    /// `None` is answered where the two give the maker the same.
    fn differs(
        &self,
        opened: &Self,
        page: &Page<'_>,
        hashed: &Hashed<'_>,
    ) -> Result<(Option<String>, u64), String> {
        let mut spared = 0;
        if self.ends != opened.ends {
            let why = format!(
                "the version that the group covers and its counter are {:?} by the hand-over \
                 and {:?} by the open",
                self.ends, opened.ends
            );
            return Ok((Some(why), spared));
        }
        if self.rows != opened.rows {
            let alone = |one: &Self, other: &Self| {
                let missed = |(key, value): &(&Vec<u8>, &Option<Vec<u8>>)| {
                    other.rows.get(*key) != Some(*value)
                };
                one.rows.iter().find(missed).map(|(key, _)| key.clone())
            };
            let why = format!(
                "the flat rows are others: the hand-over alone states {:?}, and the open alone \
                 {:?}",
                alone(self, opened),
                alone(opened, self)
            );
            return Ok((Some(why), spared));
        }
        if self.roots != opened.roots {
            // A drop record that one of them alone states, of a Merk
            // that the other comes to from a drop record of its own.
            let withheld = |one: &Self, other: &Self| {
                let alone = one.roots.iter().filter(|root| !other.roots.contains(root));
                let (mut left_out, mut named) = (0, false);
                for (generation, kind, _) in alone {
                    let stated = other.roots.iter().any(|(known, ..)| known == generation);
                    match *kind == DROPPED && !stated && other.taken_merks.contains(generation) {
                        true => left_out += 1,
                        false => named = true,
                    }
                }
                (left_out, named)
            };
            let (by_hand_over, by_open) = (withheld(self, opened), withheld(opened, self));
            if by_hand_over.1 || by_open.1 {
                let why = format!(
                    "the roots that a row names are {:?} by the hand-over and {:?} by the open",
                    self.roots, opened.roots
                );
                return Ok((Some(why), spared));
            }
            spared += by_hand_over.0 + by_open.0;
        }
        for (named, ours) in &self.named {
            let Some(theirs) = opened.named.get(named) else {
                continue;
            };
            if ours != theirs {
                let why = format!(
                    "the roots that a row names: the Merk {} is named with {ours:?} by the \
                     hand-over and with {theirs:?} by the open",
                    named.0
                );
                return Ok((Some(why), spared));
            }
        }
        let nodes: BTreeSet<Identity> =
            (self.nodes.keys().chain(opened.nodes.keys()).copied()).collect();
        for node in &nodes {
            let (ours, theirs) = (self.nodes.get(node), opened.nodes.get(node));
            // What both state alike leaves the same.
            if ours.is_some() && ours == theirs {
                continue;
            }
            let left = |one: Option<&EntryAs>, other: Option<&EntryAs>| match one {
                Some(entry) => Self::left_by(*node, entry, page, hashed),
                None => page(*node, other.and_then(|(_, at, _)| *at)),
            };
            let (by_hand_over, by_open) = (left(ours, theirs)?, left(theirs, ours)?);
            let why = match (&by_hand_over, &by_open) {
                (Some(handed), Some(opened)) => handed.differs(opened),
                (None, None) => None,
                (Some(handed), None) => Some(format!(
                    "hosts {:?} by the hand-over and is gone by the open",
                    handed.hosts
                )),
                (None, Some(opened)) => Some(format!(
                    "is gone by the hand-over and hosts {:?} by the open",
                    opened.hosts
                )),
            };
            // The same record: what both state of its Merk and of the
            // place of its record.
            let why = why.or_else(|| match (ours, theirs) {
                (Some((merk, ..)), Some((other, ..))) if merk != other => Some(format!(
                    "is of the Merk {merk} by the hand-over and of the Merk {other} by the open"
                )),
                (Some((_, at, _)), Some((_, other, _))) if at != other => Some(format!(
                    "has its record at {at:?} by the hand-over and at {other:?} by the open"
                )),
                _ => None,
            });
            let Some(why) = why else {
                continue;
            };
            let under_a_drop = |one: &Self| {
                let gone = match one.nodes.get(node) {
                    Some((merk, _, StatedAs::Removed)) => Some(merk),
                    _ => None,
                };
                one.taken.contains(node) || gone.is_some_and(|merk| one.taken_merks.contains(merk))
            };
            // A node that one of them has nothing of, no entry and no
            // record in the pages, and whose Merk, as the other states
            // the node, a drop record of that one takes too: both have
            // the drop, and the node goes with it for either.
            let nothing = |one: &Self, left: &Option<RecordAs>, other: &Self| {
                let merk = other.nodes.get(node).map(|(merk, ..)| merk);
                !one.nodes.contains_key(node)
                    && left.is_none()
                    && merk.is_some_and(|merk| one.taken_merks.contains(merk))
            };
            let left_out = match (under_a_drop(self), under_a_drop(opened)) {
                (true, true) => true,
                (false, true) => nothing(self, &by_hand_over, opened),
                (true, false) => nothing(opened, &by_open, self),
                (false, false) => false,
            };
            if left_out {
                spared += 1;
                continue;
            }
            return Ok((Some(format!("the node {node} {why}")), spared));
        }
        Ok((None, spared))
    }
}

/// A page store on disk, with the hashes that `M` makes and the hosts
/// that the callers of its session tell.
pub struct DiskPages<M> {
    store: Store,
    made: Arc<M>,
    /// The hosts that the newest epoch was told.
    hosts: Mutex<Arc<Hosts>>,
    no_tree_type: Option<u8>,
    types: Option<Arc<dyn TreeTypes>>,
    /// Why the log was not cut behind the last hand-over, where it was
    /// not.
    uncut: Mutex<Option<String>>,
    /// How often the dry run of an open left out what lies under a
    /// drop ([`Self::spared_under_a_drop`]).
    spared: [AtomicU64; 2],
    /// How many dry runs of an open were asked for
    /// ([`Self::dry_runs`]).
    dry_runs: AtomicU64,
    /// The places of nodes that no commit stated, as the write-backs
    /// held them ([`Self::places_held`]).
    places: [AtomicU64; 2],
}

impl<M> std::fmt::Debug for DiskPages<M> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiskPages").finish_non_exhaustive()
    }
}

/// What the pages of a store that was made or opened begin with.
#[derive(Debug, Clone)]
pub struct Begun {
    /// The identity counter of the last commit.
    pub counter: Counter,
    /// The identity counter that the pages cover: that of the last
    /// commit that they hold.
    pub covers: Counter,
    /// The version of the last commit.
    pub version: u64,
    /// The version of the last commit that the pages hold: every commit
    /// above it is a group of [`Self::outstanding`].
    pub covered: u64,
    /// The groups of the commits that no write-back covers, one behind
    /// the other in the order of the commits, as the open read them
    /// from the log: none for a store that was made.
    pub outstanding: Vec<u8>,
}

/// Makes `call` again while the store answers that it is not ready and
/// that nothing was taken, [`TRIES`] times at most.
fn ready<T>(mut call: impl FnMut() -> Result<T, StoreError>) -> Result<T, StoreError> {
    let mut answer = call();
    for _ in 0..TRIES {
        if !matches!(answer, Err(StoreError::NotReady { .. })) {
            break;
        }
        std::thread::yield_now();
        answer = call();
    }
    answer
}

impl<M: Made + Send + Sync + 'static> DiskPages<M> {
    /// Makes a store in `dir`, which holds nothing, and its pages: they
    /// begin with none.
    pub fn make(vfs: Arc<dyn Vfs>, dir: &Path, made: M) -> Result<(Self, Begun), StoreError> {
        Self::make_as(vfs, dir, made, Options::default())
    }

    /// [`Self::make`], with a store of `options`: for a test that sets
    /// the size at which a file of the log is full, or how many writes
    /// of a write-back are in flight.
    pub fn make_as(
        vfs: Arc<dyn Vfs>,
        dir: &Path,
        made: M,
        options: Options,
    ) -> Result<(Self, Begun), StoreError> {
        let making = Store::make(vfs, dir, options)?;
        let first = First {
            covers: CommitVersion::EMPTY,
            counter: Counter::NONE,
            flat_root: None,
        };
        Self::begun(making.finish(first)?, made)
    }

    /// Opens the store in `dir` and its pages. The open is the store's
    /// recovery: what it read of the log above its pages is given back
    /// as [`Begun::outstanding`].
    pub fn open(vfs: Arc<dyn Vfs>, dir: &Path, made: M) -> Result<(Self, Begun), StoreError> {
        Self::open_as(vfs, dir, made, Options::default())
    }

    /// [`Self::open`], with a store of `options` ([`Self::make_as`]).
    pub fn open_as(
        vfs: Arc<dyn Vfs>,
        dir: &Path,
        made: M,
        options: Options,
    ) -> Result<(Self, Begun), StoreError> {
        Self::begun(Store::open(vfs, dir, options)?, made)
    }

    fn begun(store: Store, made: M) -> Result<(Self, Begun), StoreError> {
        let head = store.view().table().head();
        let begun = Begun {
            counter: store.counter(),
            covers: head.counter,
            version: store.versions().0.get(),
            covered: head.covers.get(),
            outstanding: store.take_replayed().unwrap_or_default(),
        };
        Ok((Self::new(store, made), begun))
    }

    /// The pages of `store`.
    pub fn new(store: Store, made: M) -> Self {
        Self {
            store,
            made: Arc::new(made),
            hosts: Mutex::default(),
            no_tree_type: None,
            types: None,
            uncut: Mutex::default(),
            spared: [AtomicU64::new(0), AtomicU64::new(0)],
            dry_runs: AtomicU64::new(0),
            places: [AtomicU64::new(0), AtomicU64::new(0)],
        }
    }

    /// The store, told what the caller of its session knows of the tree
    /// types ([`Session::with_tree_types`]).
    #[must_use]
    pub fn with_tree_types(mut self, types: Arc<dyn TreeTypes>) -> Self {
        self.types = Some(types);
        self
    }

    /// The store, told the byte that stands for no tree type
    /// ([`Session::with_no_tree_type`]).
    #[must_use]
    pub const fn naming_no_tree_type(mut self, byte: u8) -> Self {
        self.no_tree_type = Some(byte);
        self
    }

    /// The store underneath.
    pub const fn store(&self) -> &Store {
        &self.store
    }

    /// The epoch that `view` is. With `next` it is one that a hand-over
    /// made: it begins with what the epoch before was told of the
    /// hosts, and is told from there on by itself.
    fn of(&self, view: View, next: bool) -> Arc<dyn Epoch> {
        let hosts = {
            let mut newest = self.hosts.lock().unwrap_or_else(PoisonError::into_inner);
            if next {
                *newest = Arc::new(newest.for_the_next_epoch());
            }
            Arc::clone(&newest)
        };
        let flat_root = view.table().head().flat_root;
        let over = Over::new(view, flat_root, Arc::clone(&self.made), hosts);
        let over = over.naming_no_tree_type(self.no_tree_type);
        Arc::new(over.with_tree_types(self.types.clone()))
    }

    /// The pages as they are now: what a session is made over
    /// ([`Session::over_pages`]).
    pub fn epoch(&self) -> Arc<dyn Epoch> {
        self.of(self.store.view(), false)
    }

    /// How many pages the store holds.
    pub fn len(&self) -> usize {
        self.store.view().table().len()
    }

    /// Whether the store holds no page.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Appends the group of one commit to the store's log
    /// ([`Session::logging_to`]). Nothing is made durable by it. Where
    /// the log has no file that takes a group, the log is cut, which
    /// makes one, and the group is appended then.
    pub fn append(&self, group: &[u8]) -> Result<(), StoreError> {
        match ready(|| self.store.commit(group, None)) {
            Err(StoreError::NoFileReady) => {
                ready(|| self.store.cut_log())?;
                ready(|| self.store.commit(group, None)).map(|_| ())
            }
            appended => appended.map(|_| ()),
        }
    }

    /// Makes every commit durable that has happened, and answers the
    /// version of the last.
    pub fn sync(&self) -> Result<u64, StoreError> {
        self.store.sync_log().map(CommitVersion::get)
    }

    /// Why the log was not cut behind the last hand-over, where it was
    /// not: the pages were handed over all the same.
    pub fn uncut(&self) -> Option<String> {
        self.uncut
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Makes the commits of `session` since its last hand-over into
    /// pages of this store by one write-back, cuts the log behind it,
    /// and says whether there was one to make. The pages are made as
    /// an open of this store would make them of the log
    /// ([`Session::hand_over_as_opened`]): of the groups and the pages
    /// alone.
    ///
    /// A write-back that the store was not ready to carry out took
    /// nothing, and is made anew. One that fails before the store hands
    /// it over leaves the pages and the session as they were. Where it
    /// fails for the group, and not for an answer of the store, a
    /// session whose commits go to a log takes no commit from then on
    /// ([`Session::stopped`]).
    pub fn hand_over(&self, session: &Session) -> Result<bool, WriterError> {
        let make = &mut |given: &Given<'_>| self.write_back(given);
        session.hand_over_as_opened(&|| self.epoch(), make)
    }

    /// Whether the commits of `session` since its last hand-over can be
    /// laid out as pages of this store: the group is made as the
    /// hand-over makes it ([`Self::hand_over`]) and laid out, nothing
    /// is written, and the session is answered as by a hand-over that
    /// was refused, so it holds its commits as before. Asked after
    /// every commit, this names the commit that left a group which no
    /// hand-over takes.
    pub fn would_hand_over(&self, session: &Session) -> Result<(), WriterError> {
        const TRIED: &str = "the group was laid out over the pages, and nothing was written";
        let make = &mut |given: &Given<'_>| {
            let view = self.store.view();
            let flat_root = view.table().head().flat_root;
            lay_out(&view, flat_root, given).map_err(|error| not_made(&error))?;
            Err(NotMade::Store(TRIED.to_owned()))
        };
        let tried = session.would_hand_over_as_opened(&|| self.epoch(), make);
        match tried {
            Ok(_) => Ok(()),
            Err(WriterError::HandOver(why)) if why == TRIED => Ok(()),
            Err(refused) => Err(refused),
        }
    }

    /// Whether an open of this store would make the commits of
    /// `session` since its last hand-over into pages, were the store
    /// closed or cut off now with their groups in its log
    /// ([`Session::would_recover`]): the groups are laid over the pages
    /// as an open lays them, sealed and laid out, and nothing is
    /// written. Asked after every commit, this names the commit that
    /// left a log which no open takes.
    ///
    /// The open is held to the views of the session as well, which are
    /// tried first ([`Session::would_hand_over`]) and answer as there:
    /// what the open would give the maker of the log has to be what
    /// the views give it of the same commits, in everything that a
    /// group gives: the version and the counter, the flat rows, the
    /// roots that a row names with all that names them, and the whole
    /// record that each entry leaves of its node, with the Merk of the
    /// node and the place of its record.
    ///
    /// The try of the views takes its entries from the views. Which
    /// nodes are stated and the Merk of each, the counter, the root
    /// and the mark of each hosted Merk, the flat rows and the rows
    /// that name a root it reads from the groups themselves, as the
    /// open does: in those the two read the same bytes. So three
    /// things are held to the views directly. An entry that the views
    /// hold and that no group states, of a node that the pages have,
    /// is as its page has it. A Merk
    /// that the views mark as one that may hold a record which no node
    /// links is marked where a record of the log names it. And the
    /// counter of the log is none that the session has not given, with
    /// no node of the log behind it. The tree type and the mark of a
    /// drop record are read from the log by both, and held to nothing:
    /// the views say nothing of a Merk that stands no more.
    /// A commit that leaves a record which no node links, and one that
    /// moves a root under a host which its group states by a change
    /// alone, leave a group that an open takes for a whole one: it is
    /// here that they are named.
    ///
    /// What a drop record of the group takes for both is held to
    /// nothing, and so is a node that a drop record takes for one of
    /// them and that the other has nothing of, where a drop record of
    /// the other takes the node's Merk: under a drop the views let go
    /// of what their walk does not come to, and an open lays every
    /// record of the log ([`Self::spared_under_a_drop`]).
    ///
    /// No commit and no hand-over of the session runs beside the dry
    /// run, which holds the lock that both hold: the views, the groups
    /// and the pages that it asks are of one state.
    pub fn would_recover(&self, session: &Session) -> Result<(), WriterError> {
        const TRIED: &str = "the groups were laid out over the pages, and nothing was written";
        self.dry_runs.fetch_add(1, Ordering::Relaxed);
        let held = session.held();
        let below = self.epoch();
        let page = |node: Identity, at: Option<Place>| Makes::page(&*below, node, at);
        let hashed = |value: &[u8]| self.made.value_hash(value);
        let under = |node: Identity, at: Option<Place>| Makes::under(&*below, node, at);
        let lay = |given: &Given<'_>| -> Result<Makes, String> {
            let view = self.store.view();
            let flat_root = view.table().head().flat_root;
            lay_out(&view, flat_root, given).map_err(|error| error.to_string())?;
            Makes::of(given, &under)
        };
        let mut handed = None;
        let tried = held.would_hand_over(&mut |given: &Given<'_>| {
            handed = Some(lay(given).map_err(NotMade::Group)?);
            Err(NotMade::Store(TRIED.to_owned()))
        });
        match tried {
            Ok(_) => {}
            Err(WriterError::HandOver(why)) if why == TRIED => {}
            Err(refused) => return Err(refused),
        }
        let mut opened = None;
        let tried = held.would_recover(self.epoch(), &mut |given: &Given<'_>| {
            opened = Some(lay(given).map_err(NotMade::Group)?);
            Err(NotMade::Store(TRIED.to_owned()))
        });
        match tried {
            Ok(_) => {}
            Err(WriterError::Recover(why)) if why == TRIED => {}
            Err(refused) => return Err(refused),
        }
        // Both makes are of the nodes that the groups state. What the
        // views hold beside them is as its page has it.
        if let Some(opened) = &opened {
            let view = session.view();
            let mut laid = Vec::new();
            for group in view.nodes.groups() {
                group.each(&mut |node| {
                    laid.extend(group.get(node).map(|entry| (node, entry.clone())));
                });
            }
            let unstated = Makes::unstated(&laid, &opened.nodes, &opened.taken, &page);
            if let Some(why) = unstated.map_err(WriterError::Recover)? {
                return Err(WriterError::Recover(format!(
                    "an open would not make of the log what the hand-over makes: {why}"
                )));
            }
        }
        // A Merk that the views mark as one that may hold a record
        // which no node links is marked where a record of the log
        // names it: both makes read the mark from the log. The mark
        // says "may", so one that the log alone has is no fault.
        if let Some(opened) = &opened {
            let view = session.view();
            for (node, (_, _, stated)) in &opened.nodes {
                let StatedAs::Record {
                    hosts: Some(hosts), ..
                } = stated
                else {
                    continue;
                };
                if opened.taken.contains(node) {
                    continue;
                }
                let marks = &view.subtrees.unreached;
                let unmarked = hosts.iter().find(|merk| {
                    !merk.unlinked && marks.get(&merk.generation.get().to_be_bytes()).is_some()
                });
                if let Some(merk) = unmarked {
                    return Err(WriterError::Recover(format!(
                        "an open would not make of the log what the hand-over makes: the views \
                         of the session mark the Merk {} as one that may hold a record which no \
                         node links, and the node {node} names it in the log with no mark",
                        merk.generation
                    )));
                }
            }
        }
        // The identity counter that the log states is one that the
        // session gave, and no node of the log has an identity behind
        // it: an open gives the identities behind the counter again.
        if let Some(Makes {
            ends: Some((_, counter)),
            nodes,
            ..
        }) = &opened
        {
            let given = session.source.given();
            let last = nodes.keys().next_back().copied();
            let why = match (counter.last(), given.last()) {
                (stated, given) if stated > given => Some(format!(
                    "the log states the identity counter {stated:?}, and the session gave no \
                     identity behind {given:?}"
                )),
                (stated, _) if last > stated => Some(format!(
                    "the log states the node {last:?} behind its identity counter {stated:?}"
                )),
                _ => None,
            };
            if let Some(why) = why {
                return Err(WriterError::Recover(format!(
                    "an open would not make of the log what the hand-over makes: {why}"
                )));
            }
        }
        if let Some(handed) = &mut handed
            && planted(Fault::UnderADropForTheOpenAlone)
        {
            handed.taken.clear();
            handed.taken_merks.clear();
        }
        if let Some(handed) = &mut handed
            && planted(Fault::NoMerkUnderADropForTheViews)
        {
            handed.taken_merks.clear();
        }
        if let Some(opened) = &mut opened
            && planted(Fault::DropLeftOutOfTheOpen)
        {
            opened.roots.retain(|(_, kind, _)| *kind != DROPPED);
            opened.named.retain(|(_, kind), _| *kind != DROPPED);
            opened.taken.clear();
            opened.taken_merks.clear();
        }
        let (differs, spared) = match (&handed, &opened) {
            (Some(handed), Some(opened)) => handed
                .differs(opened, &page, &hashed)
                .map_err(WriterError::Recover)?,
            (None, None) => (None, 0),
            (Some(_), None) => {
                let why = "the hand-over makes pages, and the open none";
                (Some(why.to_owned()), 0)
            }
            (None, Some(_)) => {
                let why = "the open makes pages, and the hand-over none";
                (Some(why.to_owned()), 0)
            }
        };
        match differs {
            Some(why) => Err(WriterError::Recover(format!(
                "an open would not make of the log what the hand-over makes: {why}"
            ))),
            None => {
                if spared > 0 {
                    self.spared[0].fetch_add(1, Ordering::Relaxed);
                    self.spared[1].fetch_add(spared, Ordering::Relaxed);
                }
                Ok(())
            }
        }
    }

    /// How often [`Self::would_recover`] left out what lies under a
    /// drop: the dry runs that passed with a difference left out, and
    /// the differences that they left out, each a node that hosts
    /// otherwise or a drop record that one of the two alone states.
    pub fn spared_under_a_drop(&self) -> [u64; 2] {
        [&self.spared[0], &self.spared[1]].map(|count| count.load(Ordering::Relaxed))
    }

    /// How many times [`Self::would_recover`] was asked.
    pub fn dry_runs(&self) -> u64 {
        self.dry_runs.load(Ordering::Relaxed)
    }

    /// The nodes that a record of a group named and that the group did
    /// not state, over the write-backs of this store: those for whose
    /// place the maker read no page, and those whose page it read for
    /// the node alone. No page is read for a place where one that was
    /// read for the group holds the node's record there, or, for one
    /// node at a place, where a record that the group states again or
    /// removes named the place before by the same link or as the root
    /// of the same Merk.
    pub fn places_held(&self) -> [u64; 2] {
        [&self.places[0], &self.places[1]].map(|count| count.load(Ordering::Relaxed))
    }

    /// Makes the commits that the open of this store read from its log
    /// into pages, before `session` is read or written
    /// ([`Session::recover`]): `begun` is what the open gave. The log
    /// is cut behind the write-back, as behind any.
    pub fn recover(&self, session: &Session, begun: &Begun) -> Result<Recovered, WriterError> {
        let make = &mut |given: &Given<'_>| self.write_back(given);
        session.recover(begun.covered, &begun.outstanding, make)
    }

    /// One write-back of the group `given`, and the epoch of the pages
    /// that it made.
    fn write_back(&self, given: &Given<'_>) -> Result<Arc<dyn Epoch>, NotMade> {
        let said = |error: StoreError| NotMade::Store(error.to_string());
        let mut tries = 0;
        let (view, counted) = loop {
            let view = self.store.view();
            let flat_root = view.table().head().flat_root;
            let mut back = ready(|| self.store.write_back()).map_err(said)?;
            let layout = lay_out(&view, flat_root, given);
            let written = layout.and_then(|layout| layout.write(&mut back));
            let made = written.and_then(|written| written.name_top(&view));
            let made = made.map_err(|error| not_made(&error))?;
            match back.carry_out(made.back()) {
                Err(StoreError::NotReady { .. }) if tries < TRIES => {
                    tries += 1;
                    std::thread::yield_now();
                }
                carried => {
                    let view = carried.map_err(said)?.hand_over().map_err(said)?;
                    break (view, made.report());
                }
            }
        };
        self.places[0].fetch_add(counted.places_known, Ordering::Relaxed);
        self.places[1].fetch_add(counted.places_read, Ordering::Relaxed);
        // The pages are the store's from here on, whatever the cut
        // answers.
        let cut = ready(|| self.store.cut_log()).err();
        let cut = cut.map(|error| error.to_string());
        *self.uncut.lock().unwrap_or_else(PoisonError::into_inner) = cut;
        Ok(self.of(view, true))
    }
}

#[cfg(test)]
mod makes {
    use lignin_format::v2::{rows::Columns, PageNumber, Slot};
    use lignin_store::v2::{CommitVersion, Counter};
    use lignin_tree::layer::{Generation, Identity, Place};

    use super::{EntryAs, HostedAs, LinkAs, Makes, RecordAs, RootAs, StatedAs};

    fn generation(number: u64) -> Generation {
        Generation::new(number).expect("a generation")
    }

    fn node(number: u64) -> Identity {
        Identity::new(number).expect("an identity")
    }

    fn place() -> Place {
        Place::new(PageNumber::new(9).expect("a page"), Slot::MIN)
    }

    /// The hash that stands for the one a writer makes of a value
    /// alone.
    fn hashed(value: &[u8]) -> [u8; 32] {
        [value.len() as u8; 32]
    }

    /// The Merk 3 as a tree of the type `kind`, with the root `root`.
    fn merk(kind: u8, root: u64) -> HostedAs {
        HostedAs {
            generation: generation(3),
            tree_type: kind,
            unlinked: false,
            root: Some((node(root), None)),
        }
    }

    /// The record of the node 7 in the pages: it links the node 6 on
    /// its left, and hosts the Merk 3 with the root 8.
    fn record() -> RecordAs {
        RecordAs {
            key: b"k".to_vec(),
            left: Some(LinkAs {
                child: (node(6), None),
                key_len: 1,
                heights: (1, 0),
                hash: [1; 32],
                aggregate: vec![2],
            }),
            right: None,
            feature: vec![3],
            value_hash: hashed(b"value"),
            value: b"value".to_vec(),
            hosts: vec![merk(0, 8)],
        }
    }

    /// The pages hold the record of the node 7 at its place, and no
    /// other.
    fn page(of: Identity, at: Option<Place>) -> Result<Option<RecordAs>, String> {
        Ok((of == node(7) && at.is_some()).then(record))
    }

    /// What states `record` whole.
    fn whole(record: &RecordAs) -> StatedAs {
        StatedAs::Record {
            key: record.key.clone(),
            left: record.left.clone(),
            right: record.right.clone(),
            feature: record.feature.clone(),
            value_hash: Some(record.value_hash),
            value: Some(record.value.clone()),
            hosts: Some(record.hosts.clone()),
        }
    }

    /// The entry of the node 7, of the Merk 1, with its record at the
    /// place.
    fn entry(stated: StatedAs) -> EntryAs {
        (generation(1), Some(place()), stated)
    }

    fn differs(handed: &Makes, opened: &Makes) -> (Option<String>, u64) {
        handed
            .differs(opened, &page, &hashed)
            .expect("no read fails")
    }

    /// What the hand-over gives: a flat row, the root of the Merk 1
    /// with its row, and the record of the node 7 stated whole.
    fn handed() -> Makes {
        let mut makes = Makes {
            ends: Some((
                CommitVersion::new(3).expect("a version"),
                Counter::at(node(9)),
            )),
            ..Makes::default()
        };
        makes.rows.insert(b"row".to_vec(), Some(b"value".to_vec()));
        makes.roots.push((generation(1), 0, Some(node(2))));
        let named = RootAs {
            own_value_pages: false,
            at: None,
            row: Some((b"r".to_vec(), 0, Columns::NONE, false)),
        };
        makes.named.insert((generation(1), 0), named);
        makes.nodes.insert(node(7), entry(whole(&record())));
        makes
    }

    /// A node that one of the two alone states is held to the page at
    /// the place that its entry says: where that place holds no record
    /// of the node, the other has nothing of it, and the node is
    /// named.
    #[test]
    fn an_entry_of_one_alone_is_read_against_the_page_at_its_own_place() {
        let page = |of: Identity, at: Option<Place>| -> Result<Option<RecordAs>, String> {
            Ok((of == node(7) && at == Some(place())).then(record))
        };
        let mut unstated = handed();
        unstated.nodes.clear();
        let elsewhere = Place::new(PageNumber::new(10).expect("a page"), Slot::MIN);
        let mut misplaced = handed();
        let stated = (generation(1), Some(elsewhere), whole(&record()));
        misplaced.nodes.insert(node(7), stated);
        let cases = [
            (&unstated, &misplaced, "is gone by the hand-over and hosts"),
            (
                &misplaced,
                &unstated,
                "by the hand-over and is gone by the open",
            ),
        ];
        for (handed, opened, named) in cases {
            let differs = handed.differs(opened, &page, &hashed);
            let (why, spared) = differs.expect("no read fails");
            let why = why.expect("the node is named");
            assert!(why.contains(named), "{why}");
            assert_eq!(spared, 0);
        }
        // At its own place the page has what the entry states.
        let differs = unstated.differs(&handed(), &page, &hashed);
        assert_eq!(differs.expect("no read fails"), (None, 0));
    }

    /// An open that states the node otherwise and leaves the same
    /// record gives the same: it does not state the node, whose page
    /// has the record; it states the hashes alone, as the page has
    /// them or none; it keeps the value and the hosts of the page; it
    /// goes without the hash of the value, which is made of the value.
    #[test]
    fn an_entry_that_leaves_the_same_record_is_the_same_however_it_states_it() {
        let mut unstated = handed();
        unstated.nodes.clear();
        assert_eq!(differs(&handed(), &unstated), (None, 0));
        assert_eq!(differs(&unstated, &handed()), (None, 0));
        let StatedAs::Record {
            key,
            left,
            right,
            feature,
            ..
        } = whole(&record())
        else {
            unreachable!("a whole record");
        };
        let keeps = |value_hash: Option<[u8; 32]>, value: bool, hosts: bool| StatedAs::Record {
            key: key.clone(),
            left: left.clone(),
            right: right.clone(),
            feature: feature.clone(),
            value_hash,
            value: value.then(|| record().value),
            hosts: hosts.then(|| record().hosts),
        };
        let same = [
            StatedAs::Hashes([None; 3]),
            StatedAs::Hashes([Some([1; 32]), None, Some(hashed(b"value"))]),
            keeps(Some(hashed(b"value")), false, false),
            keeps(Some(hashed(b"value")), true, false),
            keeps(None, true, true),
            keeps(None, false, true),
        ];
        for stated in same {
            let mut opened = handed();
            opened.nodes.insert(node(7), entry(stated.clone()));
            assert_eq!(differs(&handed(), &opened), (None, 0), "{stated:?}");
            assert_eq!(differs(&opened, &handed()), (None, 0), "{stated:?}");
        }
    }

    /// What an open gives the maker is held to what the hand-over
    /// gives it in every part: each thing that the open has otherwise
    /// is named by what it is, whether the hand-over states the node
    /// or leaves it as its page has it.
    #[test]
    fn what_an_open_gives_is_held_to_the_hand_over_in_every_part() {
        type Other = (&'static str, &'static str, fn(&mut Makes));
        fn of_node(makes: &mut Makes, change: impl FnOnce(&mut RecordAs)) {
            let mut other = record();
            change(&mut other);
            makes.nodes.insert(node(7), entry(whole(&other)));
        }
        let others: [Other; 24] = [
            (
                "the version",
                "the version that the group covers",
                |makes| {
                    let counter = Counter::at(node(9));
                    makes.ends = Some((CommitVersion::new(4).expect("a version"), counter));
                },
            ),
            (
                "the counter",
                "the version that the group covers",
                |makes| {
                    let version = CommitVersion::new(3).expect("a version");
                    makes.ends = Some((version, Counter::at(node(10))));
                },
            ),
            ("a row", "the flat rows are others", |makes| {
                makes.rows.clear();
            }),
            ("the value of a row", "the flat rows are others", |makes| {
                makes.rows.insert(b"row".to_vec(), Some(b"other".to_vec()));
            }),
            (
                "the node of a root",
                "the roots that a row names",
                |makes| {
                    makes.roots[0].2 = Some(node(9));
                },
            ),
            (
                "the place of a root",
                "the roots that a row names",
                |makes| {
                    let named = makes.named.get_mut(&(generation(1), 0));
                    named.expect("the root").at = Some(place());
                },
            ),
            (
                "the value pages of a root",
                "the roots that a row names",
                |makes| {
                    let named = makes.named.get_mut(&(generation(1), 0));
                    named.expect("the root").own_value_pages = true;
                },
            ),
            (
                "the key of a root's row",
                "the roots that a row names",
                |makes| {
                    let named = makes.named.get_mut(&(generation(1), 0)).expect("the root");
                    named.row.as_mut().expect("a row").0 = b"s".to_vec();
                },
            ),
            (
                "the tree type of a root's row",
                "the roots that a row names",
                |makes| {
                    let named = makes.named.get_mut(&(generation(1), 0)).expect("the root");
                    named.row.as_mut().expect("a row").1 = 4;
                },
            ),
            (
                "the columns of a root's row",
                "the roots that a row names",
                |makes| {
                    let named = makes.named.get_mut(&(generation(1), 0)).expect("the root");
                    let columns = Columns::NONE.with(lignin_format::v2::rows::Column::Data);
                    named.row.as_mut().expect("a row").2 = columns.expect("a column");
                },
            ),
            (
                "the mark of a root's row",
                "the roots that a row names",
                |makes| {
                    let named = makes.named.get_mut(&(generation(1), 0)).expect("the root");
                    named.row.as_mut().expect("a row").3 = true;
                },
            ),
            ("no row of a root", "the roots that a row names", |makes| {
                let named = makes.named.get_mut(&(generation(1), 0)).expect("the root");
                named.row = None;
            }),
            ("the key", "has the key", |makes| {
                of_node(makes, |record| record.key = b"l".to_vec());
            }),
            ("a link more", "has the right link", |makes| {
                of_node(makes, |record| record.right = record.left.clone());
            }),
            ("the child of a link", "has the left link", |makes| {
                of_node(makes, |record| {
                    record.left.as_mut().expect("a link").child.0 = node(5);
                });
            }),
            ("the place of a child", "has the left link", |makes| {
                of_node(makes, |record| {
                    record.left.as_mut().expect("a link").child.1 = Some(place());
                });
            }),
            (
                "the length of a child's key",
                "has the left link",
                |makes| {
                    of_node(makes, |record| {
                        record.left.as_mut().expect("a link").key_len = 2
                    });
                },
            ),
            ("the heights of a child", "has the left link", |makes| {
                of_node(makes, |record| {
                    record.left.as_mut().expect("a link").heights = (1, 1);
                });
            }),
            ("the hash of a child", "has the left link", |makes| {
                of_node(makes, |record| {
                    record.left.as_mut().expect("a link").hash = [9; 32]
                });
            }),
            ("the aggregate of a child", "has the left link", |makes| {
                of_node(makes, |record| {
                    record.left.as_mut().expect("a link").aggregate = vec![9];
                });
            }),
            ("the feature", "has the feature", |makes| {
                of_node(makes, |record| record.feature = vec![9]);
            }),
            (
                "the hash of the value",
                "has the hash of its value",
                |makes| {
                    of_node(makes, |record| record.value_hash = [9; 32]);
                },
            ),
            ("the value", "has the value", |makes| {
                of_node(makes, |record| record.value = b"other".to_vec());
            }),
            ("the removal", "is gone by the open", |makes| {
                makes.nodes.insert(node(7), entry(StatedAs::Removed));
            }),
        ];
        let mut unstated = handed();
        unstated.nodes.clear();
        for (named, said, other) in others {
            let mut opened = handed();
            other(&mut opened);
            let (why, spared) = differs(&handed(), &opened);
            let why = why.unwrap_or_else(|| panic!("{named} of the open alone is not named"));
            assert!(why.contains(said), "{named}: {why}");
            assert_eq!(spared, 0, "{named}");
            // The hand-over leaves the node as its page has it.
            if said.starts_with("has ") || said.starts_with("is ") {
                let (why, _) = differs(&unstated, &opened);
                let why = why.unwrap_or_else(|| panic!("{named} against the page is not named"));
                assert!(why.contains(said), "{named} against the page: {why}");
            }
        }
        // What the node hosts: another root, another tree type, a mark,
        // the place of the root, another Merk, none.
        type OtherHost = (&'static str, fn(&mut HostedAs));
        let hosts: [OtherHost; 5] = [
            ("the root", |merk| merk.root = Some((node(9), None))),
            ("the tree type", |merk| merk.tree_type = 4),
            ("the mark", |merk| merk.unlinked = true),
            ("the place of the root", |merk| {
                merk.root = Some((node(8), Some(place())));
            }),
            ("the Merk", |merk| merk.generation = generation(4)),
        ];
        for (named, other) in hosts {
            let mut opened = handed();
            of_node(&mut opened, |record| other(&mut record.hosts[0]));
            for handed in [handed(), {
                let mut unstated = handed();
                unstated.nodes.clear();
                unstated
            }] {
                let (why, _) = differs(&handed, &opened);
                assert!(why.is_some_and(|why| why.contains("hosts")), "{named}");
                let (why, _) = differs(&opened, &handed);
                assert!(why.is_some_and(|why| why.contains("hosts")), "{named}");
            }
        }
        // The same record, of another Merk, and with its record at
        // another place.
        let mut of_another = handed();
        let stated = whole(&record());
        of_another
            .nodes
            .insert(node(7), (generation(2), Some(place()), stated.clone()));
        let (why, _) = differs(&handed(), &of_another);
        assert!(why.is_some_and(|why| why.contains("is of the Merk")));
        let elsewhere = Place::new(PageNumber::new(10).expect("a page"), Slot::MIN);
        let mut at_another = handed();
        at_another
            .nodes
            .insert(node(7), (generation(1), Some(elsewhere), stated));
        let (why, _) = differs(&handed(), &at_another);
        assert!(why.is_some_and(|why| why.contains("has its record at")));
    }

    /// What a drop record takes for the hand-over and for the open is
    /// compared in nothing, and counted where it differs. A node that
    /// only one of them has under a drop is held as any other.
    #[test]
    fn a_node_is_left_out_only_where_a_drop_takes_it_for_both() {
        // The hand-over does not state the host, whose page names the
        // root 8; the open states it with the root 9.
        let handed = |taken: bool| {
            let mut makes = Makes::default();
            makes
                .roots
                .push((generation(1), super::DROPPED, Some(node(2))));
            makes.taken.extend(taken.then(|| node(7)));
            makes
        };
        let opened = |taken: bool| {
            let mut makes = handed(taken);
            let mut other = record();
            other.hosts = vec![merk(0, 9)];
            makes.nodes.insert(node(7), entry(whole(&other)));
            makes
        };
        let differs = |handed: &Makes, opened: &Makes| {
            let (differs, spared) = differs(handed, opened);
            (differs.is_some_and(|why| why.contains("hosts")), spared)
        };
        assert_eq!(differs(&handed(true), &opened(true)), (false, 1));
        assert_eq!(differs(&handed(false), &opened(true)), (true, 0));
        assert_eq!(differs(&handed(true), &opened(false)), (true, 0));
        assert_eq!(differs(&handed(false), &opened(false)), (true, 0));
        // The open states the host as gone: it lies under a drop for
        // the open where a drop takes its Merk, and nowhere else.
        let gone = |merk: u64, taken: bool| {
            let mut makes = handed(false);
            let removed = (generation(merk), Some(place()), StatedAs::Removed);
            makes.nodes.insert(node(7), removed);
            makes.taken_merks.extend(taken.then(|| generation(5)));
            makes
        };
        assert_eq!(differs(&handed(true), &gone(5, true)), (false, 1));
        assert_eq!(differs(&handed(true), &gone(5, false)), (true, 0));
        assert_eq!(differs(&handed(true), &gone(6, true)), (true, 0));
        assert_eq!(differs(&handed(false), &gone(5, true)), (true, 0));
        // The open states a node that the hand-over has nothing of,
        // neither an entry nor a record in the pages: it is left out
        // where a drop takes it for the open, and named where none
        // does.
        // It is of the Merk 1. Where a drop record of the hand-over
        // takes that Merk, both have the drop: the node is left out
        // where a drop takes it for the open, and named where none
        // does. Where no drop record of the hand-over takes the Merk,
        // the node is named.
        let made = |taken: bool| {
            let mut makes = handed(false);
            let mut stated = entry(whole(&record()));
            stated.1 = None;
            makes.nodes.insert(node(30), stated);
            makes.taken.extend(taken.then(|| node(30)));
            makes
        };
        let dropping = |merk: u64| {
            let mut makes = handed(false);
            makes.taken_merks.insert(generation(merk));
            makes
        };
        let named = |handed: &Makes, opened: &Makes| {
            let (differs, spared) = self::differs(handed, opened);
            (differs.is_some(), spared)
        };
        assert_eq!(named(&dropping(1), &made(true)), (false, 1));
        assert_eq!(named(&made(true), &dropping(1)), (false, 1));
        assert_eq!(named(&dropping(1), &made(false)), (true, 0));
        assert_eq!(named(&handed(false), &made(true)), (true, 0));
        assert_eq!(named(&made(true), &handed(false)), (true, 0));
        assert_eq!(named(&dropping(2), &made(true)), (true, 0));
        // A node that the hand-over leaves as its page has it is held
        // as any other, whatever takes it for the open.
        let mut under = handed(false);
        under.nodes.insert(node(7), entry(StatedAs::Removed));
        under.taken.insert(node(7));
        assert_eq!(named(&handed(false), &under), (true, 0));
    }

    /// A drop record that only one of them states is left out where
    /// the other comes to its Merk from a drop record of its own, and
    /// named where it does not, where it states another root of the
    /// Merk, and where the record is no drop.
    #[test]
    fn a_drop_record_of_one_alone_is_left_out_only_under_a_drop_of_the_other() {
        let outer = (generation(1), super::DROPPED, Some(node(2)));
        let inner = (generation(4), super::DROPPED, Some(node(5)));
        // The hand-over withholds the inner drop record: its walk from
        // the outer one comes to that Merk or does not.
        let handed = |comes: bool| {
            let mut makes = Makes::default();
            makes.roots.push(outer);
            makes.taken_merks.insert(generation(1));
            makes.taken_merks.extend(comes.then(|| generation(4)));
            makes
        };
        let mut opened = Makes::default();
        opened.roots.extend([outer, inner]);
        opened.taken_merks.extend([generation(1), generation(4)]);
        let differs = |handed: &Makes, opened: &Makes| {
            let (differs, spared) = differs(handed, opened);
            (differs.is_some_and(|why| why.contains("the roots")), spared)
        };
        assert_eq!(differs(&handed(true), &opened), (false, 1));
        assert_eq!(differs(&opened, &handed(true)), (false, 1));
        assert_eq!(differs(&handed(false), &opened), (true, 0));
        // A drop record that the other has none of at all, and no drop
        // to come to its Merk from.
        assert_eq!(differs(&handed(true), &Makes::default()), (true, 0));
        // Another root of the same dropped Merk.
        let mut other = handed(true);
        other
            .roots
            .push((generation(4), super::DROPPED, Some(node(6))));
        assert_eq!(differs(&other, &opened), (true, 0));
        // A root that is no drop.
        let mut live = handed(true);
        live.roots.push((generation(4), 1, Some(node(5))));
        let mut unhosted = handed(true);
        unhosted.taken_merks.insert(generation(4));
        assert_eq!(differs(&live, &unhosted), (true, 0));
    }
}
