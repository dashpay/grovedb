//! A grove of the RocksDB engine, given to the builders of the new
//! store's pages.
//!
//! The walk starts at the root Merk and goes, for each node of a Merk's
//! tree whose element is a tree, into the subtrees that element hosts
//! (`grovedb::engine::lignin::hosted_by_element`): the Merk of its own
//! path and, for an indexed tree, the secondary of each axis. A Merk is
//! given in the order of its keys, by its links from its root, and a Merk
//! that a node hosts before that node.
//!
//! # What a node is given with
//!
//! - **An identity,** from a counter that starts at one. A subtree's
//!   generation is taken from the same counter.
//! - **Its hashes as the source has them.** The builder makes none.
//! - **Whether its record may go without its value hash.** Only where the
//!   element is an item, a sum item or an item with a sum item, bare or
//!   wrapped, and the hash the source keeps is the one Merk makes of the
//!   value alone. A record of one of those kinds whose hash is another
//!   keeps it, and is counted and named ([`FeedCounts::kept_of_the_kinds`]).
//!
//! # What is carried beside the nodes
//!
//! As rows of the flat tree, under the prefix and the generation of their
//! subtree: the data records of a tree that keeps flat records, the aux
//! records, the record of a Merk's root key, and the node records under a
//! Merk's prefix that its tree does not link. A subtree with such a row
//! has an entry among the namespaces, and so has the root Merk, whose
//! entry names its root.
//!
//! The rows are kept in memory, in the order of their keys, until the
//! last Merk is given, and go to the builder of the flat tree then.
//!
//! # What is not carried
//!
//! The feeder is for measurements of a store at rest. It is no migrator
//! (`lignin migrate` is, for today's store).
//!
//! - **The meta records,** which the storage context of the RocksDB
//!   engine has no cursor for.
//! - **What no element leads to:** the walk goes by the elements, so a
//!   record under a prefix that no element of the grove leads to is not
//!   met, whatever left it there.
//! - **The pending-drop records** and what they mark.
//!
//! The migrator's survey (`lignin migrate SOURCE --survey`) counts each of
//! these in a source.

use std::{
    collections::BTreeMap,
    fmt,
    time::{Duration, Instant},
};

use grovedb::{engine::lignin::hosted_by_element, Element, GroveDb, RocksDbEngine, Transaction};
use grovedb_merk::{
    ed::Encode,
    tree::{hash::value_hash, kv::ValueDefinedCostType, TreeNode},
    TreeType,
};
use grovedb_path::SubtreePath;
use grovedb_storage::{prefix::build_prefix, RawIterator, Storage, StorageContext};
use grovedb_version::version::GroveVersion;
use lignin_format::v2::{
    flat,
    rows::{Column, Columns, NamespaceEntry, Unhosted},
    spine::{Heights, INLINE_VALUE_MAX},
    Counter, Generation, Identity, PageNumber,
};
use lignin_store::v2::Load;
use lignin_tree::maker::{
    mem::MemStore, Bulk, BulkParams, BulkReport, FlatBulk, FlatCounts, HostedIn, HostingIn, LinkIn,
    MakeError, MerkIn, NodeIn, Placed,
};

/// The prefix of the root Merk: the one of the empty path.
pub const ROOT: [u8; 32] = [0; 32];

/// The key of the record of a Merk's root key in the roots keyspace of
/// its subtree.
const ROOT_KEY: &[u8] = b"r";

/// How many trees deep a grove can be for the walk to follow it.
const DEEPEST: usize = 256;

/// How many records that keep a value hash though they are of the three
/// kinds are named.
const NAMED: usize = 8;

type NoCost = fn(&[u8], &GroveVersion) -> Option<ValueDefinedCostType>;

/// Why a grove was not fed.
#[derive(Debug)]
pub enum FeedError {
    /// A builder refused.
    Make(MakeError),
    /// The source is not a grove that the walk can follow.
    Source(String),
}

impl fmt::Display for FeedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Make(error) => write!(f, "the builder: {error}"),
            Self::Source(what) => write!(f, "the source: {what}"),
        }
    }
}

impl std::error::Error for FeedError {}

impl From<MakeError> for FeedError {
    fn from(error: MakeError) -> Self {
        Self::Make(error)
    }
}

fn source(what: impl fmt::Display) -> FeedError {
    FeedError::Source(what.to_string())
}

/// What the walk counted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FeedCounts {
    /// The Merks that have a node.
    pub merks: u64,
    /// The Merks an element hosts that have none.
    pub empty_merks: u64,
    /// The subtrees of trees that keep flat records.
    pub flat_trees: u64,
    /// The nodes.
    pub nodes: u64,
    /// The bytes of their keys and of their values.
    pub key_bytes: u64,
    /// The bytes of their values.
    pub value_bytes: u64,
    /// The nodes whose value lies outside its record.
    pub outside: u64,
    /// The nodes whose element hosts a subtree.
    pub hosts: u64,
    /// The records that go without their value hash.
    pub hash_left_out: u64,
    /// The records of an item, a sum item or an item with a sum item
    /// whose kept hash is not the one made of the value: they keep it.
    pub kept_of_the_kinds: u64,
    /// The first few of those, each by its path and its key.
    pub kept_named: Vec<String>,
    /// The node records that no tree links.
    pub unlinked: u64,
    /// The rows of the flat tree by column: data, aux, roots.
    pub rows: [u64; 3],
    /// The bytes of the keys and values of those rows, without the names
    /// of their subtrees.
    pub row_bytes: u64,
    /// The entries among the namespaces.
    pub namespaces: u64,
    /// The Merks whose record of a root key does not name their root:
    /// the root is then the one node that no node links.
    pub stale_roots: u64,
    /// The elements that host more than one subtree.
    pub hosts_of_several: u64,
    /// The Merks after the first of their host that have a node, the
    /// nodes of those, and the Merks after the first that have none.
    pub later: [u64; 3],
    /// Of the Merks after the first that have a node, those that are
    /// opened by their record of a root key, and the nodes of those.
    pub later_by_record: [u64; 2],
    /// The Merks with a node at the second, the third and the fourth place
    /// of their host: a host with a Merk at its third place hosts the
    /// secondaries of several axes.
    pub later_places: [u64; 3],
    /// The first few Merks after the first of their host, each by its
    /// path, its prefix and its nodes.
    pub later_named: Vec<String>,
}

/// What a feed made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fed {
    /// Where the root of the root Merk went.
    pub root: Placed,
    /// The root of the flat tree.
    pub flat_root: Option<PageNumber>,
    /// The identity counter: the last identity or generation given.
    pub counter: Counter,
    /// What the bulk builder did.
    pub report: BulkReport,
    /// What the builder of the flat tree did.
    pub flat: FlatCounts,
    /// What the walk counted.
    pub counts: FeedCounts,
    /// The time of the calls of the two builders, their writes to the
    /// store with it: the feed's time without the reading of the source.
    pub in_the_builders: Duration,
}

/// Where the root of a Merk is read.
enum Rooted {
    /// In the element that hosts the Merk, which names this key or none.
    ByElement(Option<Vec<u8>>),
    /// In the Merk's record of a root key.
    ByRecord,
}

/// A link of Merk's record, in the bytes Merk writes each part with.
struct LinkParts {
    key: Vec<u8>,
    hash: [u8; 32],
    heights: Heights,
    aggregate: Vec<u8>,
}

/// One decoded node that waits on the walk's way down a Merk.
struct Waiting {
    key: Vec<u8>,
    tree: TreeNode,
}

/// What the walk of a subtree gives its host.
struct Walked {
    hosted: HostedIn,
    /// The columns that hold rows of the subtree.
    columns: Columns,
}

struct Feeder<'a, L: Load> {
    db: &'a GroveDb<RocksDbEngine>,
    transaction: &'a Transaction<'a, RocksDbEngine>,
    grove_version: &'a GroveVersion,
    load: &'a mut L,
    bulk: Bulk,
    /// The last identity or generation given.
    given: u64,
    rows: BTreeMap<Vec<u8>, Vec<u8>>,
    counts: FeedCounts,
    /// The time of the builder's calls.
    spent: Duration,
    /// No node and no row is given to a builder.
    walk_only: bool,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn link_parts(tree: &TreeNode, left: bool) -> Result<Option<LinkParts>, FeedError> {
    let Some(link) = tree.link(left) else {
        return Ok(None);
    };
    // A link is the child's key behind its length, the child's hash, two
    // heights and the aggregate.
    let bytes = link.encode().map_err(source)?;
    let key_len = usize::from(*bytes.first().ok_or_else(|| source("a link of no byte"))?);
    let cut = || source("a link that ends before its fields");
    let key = bytes.get(1..1 + key_len).ok_or_else(cut)?.to_vec();
    let hash = bytes.get(1 + key_len..33 + key_len).ok_or_else(cut)?;
    let heights = bytes.get(33 + key_len..35 + key_len).ok_or_else(cut)?;
    Ok(Some(LinkParts {
        key,
        hash: hash.try_into().map_err(source)?,
        heights: Heights {
            left: heights[0],
            right: heights[1],
        },
        aggregate: bytes[35 + key_len..].to_vec(),
    }))
}

impl<L: Load> Feeder<'_, L> {
    fn take(&mut self) -> Result<u64, FeedError> {
        self.given += 1;
        Identity::new(self.given).ok_or_else(|| source("no identity is left"))?;
        Ok(self.given)
    }

    fn generation(&mut self) -> Result<Generation, FeedError> {
        let raw = self.take()?;
        Generation::new(raw).ok_or_else(|| source("no generation is left"))
    }

    fn row(
        &mut self,
        column: Column,
        prefix: &[u8; 32],
        generation: Generation,
        key: &[u8],
        value: &[u8],
    ) {
        let mut name = flat::name_head(column.code(), prefix, generation).to_vec();
        name.extend_from_slice(key);
        self.rows.insert(name, value.to_vec());
        let position = match column {
            Column::Data => 0,
            Column::Aux => 1,
            _ => 2,
        };
        self.counts.rows[position] += 1;
        self.counts.row_bytes += (key.len() + value.len()) as u64;
    }

    /// The entry among the namespaces of a subtree that holds rows of
    /// `columns`, or that no element hosts.
    fn namespace(
        &mut self,
        prefix: &[u8; 32],
        generation: Generation,
        tree_type: u8,
        columns: Columns,
        unlinked: bool,
        unhosted: Option<Unhosted>,
    ) -> Result<(), FeedError> {
        if columns.is_empty() && unhosted.is_none() {
            return Ok(());
        }
        let entry = NamespaceEntry {
            tree_type,
            columns,
            unlinked,
            unhosted,
        };
        let mut value = Vec::new();
        entry
            .write(&mut value)
            .map_err(|fault| source(format!("a namespace's entry: {fault:?}")))?;
        let name = flat::name_head(Column::Namespaces.code(), prefix, generation).to_vec();
        self.rows.insert(name, value);
        self.counts.namespaces += 1;
        Ok(())
    }

    /// The aux records and the record of the root key under `prefix`, as
    /// rows, and the columns they are rows of.
    fn side_rows(
        &mut self,
        prefix: &[u8; 32],
        generation: Generation,
    ) -> Result<Columns, FeedError> {
        let storage = self.db.raw_storage();
        let context = storage
            .get_transactional_storage_context_by_subtree_prefix(*prefix, None, self.transaction)
            .unwrap();
        let mut columns = Columns::NONE;
        let mut aux = context.raw_iter_aux();
        aux.seek_to_first().unwrap();
        while aux.valid().unwrap() {
            let (Some(key), Some(value)) = (aux.key().unwrap(), aux.value().unwrap()) else {
                return Err(source("a cursor at a record gave no key or value"));
            };
            let (key, value) = (key.to_vec(), value.to_vec());
            self.row(Column::Aux, prefix, generation, &key, &value);
            columns = columns.with(Column::Aux).unwrap_or(columns);
            aux.next().unwrap();
        }
        aux.status().map_err(source)?;
        if let Some(root_key) = context.get_root(ROOT_KEY).unwrap().map_err(source)? {
            self.row(Column::Roots, prefix, generation, ROOT_KEY, &root_key);
            columns = columns.with(Column::Roots).unwrap_or(columns);
        }
        Ok(columns)
    }

    /// The subtree of a tree that keeps flat records: its data records as
    /// rows.
    fn flat_tree(&mut self, prefix: &[u8; 32], tree_type: TreeType) -> Result<Walked, FeedError> {
        let generation = self.generation()?;
        let mut columns = self.side_rows(prefix, generation)?;
        let storage = self.db.raw_storage();
        let context = storage
            .get_transactional_storage_context_by_subtree_prefix(*prefix, None, self.transaction)
            .unwrap();
        let mut data = context.raw_iter();
        data.seek_to_first().unwrap();
        while data.valid().unwrap() {
            let (Some(key), Some(value)) = (data.key().unwrap(), data.value().unwrap()) else {
                return Err(source("a cursor at a record gave no key or value"));
            };
            let (key, value) = (key.to_vec(), value.to_vec());
            self.row(Column::Data, prefix, generation, &key, &value);
            columns = columns.with(Column::Data).unwrap_or(columns);
            data.next().unwrap();
        }
        data.status().map_err(source)?;
        let tree_type = tree_type.discriminant();
        self.namespace(prefix, generation, tree_type, columns, false, None)?;
        self.counts.flat_trees += 1;
        Ok(Walked {
            hosted: HostedIn {
                tree_type,
                generation,
                unlinked: false,
                merk: MerkIn::Empty,
            },
            columns,
        })
    }

    /// Gives the Merk under `prefix`, whose root is the node under
    /// `named` or, where that is `None`, the one its record of a root key
    /// names. `path` is the path of the element that hosts it. `base`
    /// says that no element hosts it, and `position` which of its host's
    /// subtrees it is, from 0.
    fn merk(
        &mut self,
        prefix: &[u8; 32],
        path: &mut Vec<Vec<u8>>,
        rooted: Rooted,
        tree_type: TreeType,
        (base, position): (bool, usize),
    ) -> Result<Walked, FeedError> {
        if path.len() > DEEPEST {
            return Err(source(format!(
                "the grove is more than {DEEPEST} trees deep"
            )));
        }
        let generation = self.generation()?;
        let mut columns = self.side_rows(prefix, generation)?;
        let storage = self.db.raw_storage();
        let context = storage
            .get_transactional_storage_context_by_subtree_prefix(*prefix, None, self.transaction)
            .unwrap();
        let whence = format!(
            "the Merk at /{} (prefix {}, tree type {}, root named by {})",
            (path.iter().map(|segment| hex(segment)).collect::<Vec<_>>()).join("/"),
            hex(prefix),
            tree_type.discriminant(),
            match rooted {
                Rooted::ByElement(_) => "its element",
                Rooted::ByRecord => "its record of a root key",
            },
        );
        let by_record = matches!(rooted, Rooted::ByRecord);
        let root_key = match rooted {
            Rooted::ByElement(named) => named,
            Rooted::ByRecord => {
                let named = context.get_root(ROOT_KEY).unwrap().map_err(source)?;
                let mut every = context.raw_iter();
                let (root, stale) = root_by_record(&mut every, named, self.grove_version)
                    .map_err(|error| source(format!("{whence}: {error}")))?;
                self.counts.stale_roots += u64::from(stale);
                root
            }
        };
        let fetch = |key: &[u8]| -> Result<Waiting, FeedError> {
            let record = (context.get(key).unwrap().map_err(source)?).ok_or_else(|| {
                source(format!(
                    "{whence}: no node under the key {}, which its root or a link names",
                    hex(key)
                ))
            })?;
            let tree =
                TreeNode::decode_raw(&record, key.to_vec(), None::<NoCost>, self.grove_version)
                    .map_err(source)?;
            Ok(Waiting {
                key: key.to_vec(),
                tree,
            })
        };
        // Every record under the prefix, beside the walk down the links:
        // one that the walk does not come to is linked by no tree.
        let mut every = context.raw_iter();
        every.seek_to_first().unwrap();
        let mut unlinked: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        let id = self.bulk.begin();
        let mut nodes = 0u64;
        let mut stack: Vec<Waiting> = Vec::new();
        let mut down = root_key;
        loop {
            while let Some(key) = down.take() {
                let waiting = fetch(&key)?;
                down = waiting.tree.link(true).map(|link| link.key().to_vec());
                stack.push(waiting);
                if stack.len() > 512 {
                    return Err(source("the links of a Merk lead deeper than a Merk is"));
                }
            }
            let Some(Waiting { key, tree }) = stack.pop() else {
                break;
            };
            pass(&mut every, Some(&key), &mut unlinked)?;
            let (left, right) = (link_parts(&tree, true)?, link_parts(&tree, false)?);
            let value = tree.value_as_slice();
            // What the element hosts, each subtree before the node.
            path.push(key.clone());
            let own = build_prefix(SubtreePath::from(path.as_slice())).value;
            let hosts = hosted_by_element(value, own).map_err(source)?;
            self.counts.hosts_of_several += u64::from(hosts.len() > 1);
            let mut hosted = Vec::with_capacity(hosts.len());
            for (position, below) in hosts.iter().enumerate() {
                let walked = match below.tree_type.uses_non_merk_data_storage() {
                    true => self.flat_tree(&below.prefix, below.tree_type)?,
                    false => {
                        // The secondary of an axis whose root the element
                        // does not name is opened by its record of a root
                        // key; every other Merk by what its element names.
                        let rooted = match (position, &below.root_key) {
                            (1.., None) => Rooted::ByRecord,
                            (_, named) => Rooted::ByElement(named.clone()),
                        };
                        let tree_type = below.tree_type;
                        self.merk(&below.prefix, path, rooted, tree_type, (false, position))?
                    }
                };
                hosted.push(walked.hosted);
            }
            path.pop();
            let element = Element::deserialize(value, self.grove_version).ok();
            let of_the_kinds = element.as_ref().is_some_and(|element| {
                matches!(
                    element.underlying(),
                    Element::Item(..) | Element::SumItem(..) | Element::ItemWithSumItem(..)
                )
            });
            let made = value_hash(value).unwrap() == *tree.value_hash();
            let in_record = value.len() <= INLINE_VALUE_MAX;
            if of_the_kinds && !made {
                self.counts.kept_of_the_kinds += 1;
                if self.counts.kept_named.len() < NAMED {
                    let path: Vec<String> = path.iter().map(|segment| hex(segment)).collect();
                    (self.counts.kept_named).push(format!("/{} key {}", path.join("/"), hex(&key)));
                }
            }
            self.counts.hash_left_out += u64::from(of_the_kinds && made && in_record);
            self.counts.outside += u64::from(!in_record);
            self.counts.hosts += u64::from(!hosted.is_empty());
            self.counts.key_bytes += key.len() as u64;
            self.counts.value_bytes += value.len() as u64;
            let feature = tree.feature_type().encode().map_err(source)?;
            let identity = self.take()?;
            if !self.walk_only {
                let began = Instant::now();
                self.bulk.push(
                    self.load,
                    id,
                    &NodeIn {
                        identity: Identity::new(identity)
                            .ok_or_else(|| source("no identity is left"))?,
                        key: &key,
                        feature: &feature,
                        value,
                        kind: [
                            value.first().copied().unwrap_or(0),
                            value.get(1).copied().unwrap_or(0),
                        ],
                        value_hash: tree.value_hash(),
                        value_hash_made: of_the_kinds && made,
                        left: link_in(&left),
                        right: link_in(&right),
                        hosting: match hosted.is_empty() {
                            true => HostingIn::Nothing,
                            false => HostingIn::Merks(&hosted),
                        },
                    },
                )?;
                self.spent += began.elapsed();
            }
            nodes += 1;
            down = right.map(|right| right.key);
        }
        pass(&mut every, None, &mut unlinked)?;
        drop(every);
        let began = Instant::now();
        let built = self.bulk.end(self.load, id)?;
        self.spent += began.elapsed();
        self.counts.nodes += nodes;
        match nodes {
            0 => self.counts.empty_merks += u64::from(!base),
            _ => self.counts.merks += 1,
        }
        if position > 0 {
            match nodes {
                0 => self.counts.later[2] += 1,
                _ => {
                    self.counts.later[0] += 1;
                    self.counts.later[1] += nodes;
                    if let Some(place) = self.counts.later_places.get_mut(position - 1) {
                        *place += 1;
                    }
                    if by_record {
                        self.counts.later_by_record[0] += 1;
                        self.counts.later_by_record[1] += nodes;
                    }
                }
            }
            if self.counts.later_named.len() < NAMED {
                (self.counts.later_named).push(format!(
                    "{whence}: place {position} of its host, {nodes} nodes"
                ));
            }
        }
        let has_unlinked = !unlinked.is_empty();
        for (key, record) in unlinked {
            self.row(Column::Data, prefix, generation, &key, &record);
            columns = columns.with(Column::Data).unwrap_or(columns);
            self.counts.unlinked += 1;
        }
        let tree_type = tree_type.discriminant();
        if !base {
            self.namespace(prefix, generation, tree_type, columns, has_unlinked, None)?;
        }
        // A Merk with no node is placed nowhere, and in a walk alone the
        // builder has no node of any Merk. The root Merk is placed by the
        // caller, which states its entry.
        let merk = match (nodes == 0 || self.walk_only, base) {
            (true, false) => {
                let began = Instant::now();
                self.bulk.place(self.load, built)?;
                self.spent += began.elapsed();
                MerkIn::Empty
            }
            _ => MerkIn::Built(built),
        };
        Ok(Walked {
            hosted: HostedIn {
                tree_type,
                generation,
                unlinked: has_unlinked,
                merk,
            },
            columns,
        })
    }
}

/// The key of the root of a Merk that is opened by its record of a root
/// key, which names `named`, and whether that record is behind. `every`
/// is a cursor over the Merk's records.
///
/// The root is the node the record names where no node links it. Where
/// the record names no node, or one that another node links, it is not
/// what the Merk's last commit left: the root is then the one node that
/// no node links, if every node hangs under it.
fn root_by_record<I: RawIterator>(
    every: &mut I,
    named: Option<Vec<u8>>,
    grove_version: &GroveVersion,
) -> Result<(Option<Vec<u8>>, bool), FeedError> {
    type Keys = (Vec<u8>, Option<Vec<u8>>, Option<Vec<u8>>);
    let mut records: Vec<Keys> = Vec::new();
    every.seek_to_first().unwrap();
    while every.valid().unwrap() {
        let (Some(key), Some(value)) = (every.key().unwrap(), every.value().unwrap()) else {
            return Err(source("a cursor at a record gave no key or value"));
        };
        let tree = TreeNode::decode_raw(value, key.to_vec(), None::<NoCost>, grove_version)
            .map_err(source)?;
        let child = |left| tree.link(left).map(|link| link.key().to_vec());
        records.push((key.to_vec(), child(true), child(false)));
        every.next().unwrap();
    }
    every.status().map_err(source)?;
    if records.is_empty() {
        return Ok((None, false));
    }
    let place = |key: &[u8]| {
        records
            .binary_search_by(|record| record.0.as_slice().cmp(key))
            .ok()
    };
    let mut linked = vec![false; records.len()];
    for record in &records {
        for child in [&record.1, &record.2].into_iter().flatten() {
            if let Some(below) = place(child) {
                linked[below] = true;
            }
        }
    }
    if let Some(root) = named
        .as_deref()
        .and_then(place)
        .filter(|root| !linked[*root])
    {
        return Ok((Some(records[root].0.clone()), false));
    }
    let mut tops = (0..records.len()).filter(|at| !linked[*at]);
    let (top, more) = (tops.next(), tops.count());
    let no_root = || {
        source("its record of a root key names no node that could be its root, and its records are not one tree")
    };
    let top = top.filter(|_| more == 0).ok_or_else(no_root)?;
    // Every node hangs under it.
    let (mut reached, mut stack) = (0, vec![top]);
    while let Some(at) = stack.pop() {
        reached += 1;
        for child in [&records[at].1, &records[at].2].into_iter().flatten() {
            stack.push(place(child).ok_or_else(no_root)?);
        }
        if reached > records.len() {
            return Err(no_root());
        }
    }
    if reached != records.len() {
        return Err(no_root());
    }
    Ok((Some(records[top].0.clone()), true))
}

/// A link as the builder is given it.
fn link_in(parts: &Option<LinkParts>) -> Option<LinkIn<'_>> {
    parts.as_ref().map(|parts| LinkIn {
        heights: parts.heights,
        hash: &parts.hash,
        aggregate: &parts.aggregate,
    })
}

/// Goes on with the cursor `every` over the records under a prefix, up to
/// the record under `upto` and past it, or to the end: each record it
/// passes before that is one that no tree links.
fn pass<I: RawIterator>(
    every: &mut I,
    upto: Option<&[u8]>,
    unlinked: &mut Vec<(Vec<u8>, Vec<u8>)>,
) -> Result<(), FeedError> {
    while every.valid().unwrap() {
        let (Some(key), Some(value)) = (every.key().unwrap(), every.value().unwrap()) else {
            return Err(source("a cursor at a record gave no key or value"));
        };
        match upto {
            Some(upto) if key == upto => {
                every.next().unwrap();
                return Ok(());
            }
            Some(upto) if key > upto => {
                return Err(source(format!(
                    "a link names the key {} and no cursor comes to it",
                    hex(upto)
                )));
            }
            _ => unlinked.push((key.to_vec(), value.to_vec())),
        }
        every.next().unwrap();
    }
    match upto {
        Some(upto) => Err(source(format!(
            "a link names the key {} behind the last record",
            hex(upto)
        ))),
        None => every.status().map_err(source),
    }
}

/// Walks the grove `db` and gives every Merk of it to a bulk builder with
/// `params`, and its flat records to a builder of the flat tree whose
/// pages are `flat_fill` percent full. The pages go to `load`.
pub fn feed<L: Load>(
    db: &GroveDb<RocksDbEngine>,
    grove_version: &GroveVersion,
    load: &mut L,
    params: BulkParams,
    flat_fill: u8,
) -> Result<Fed, FeedError> {
    walk(db, grove_version, load, params, flat_fill, false)
}

/// Walks the grove `db` as [`feed`] does: reads, checks and counts what
/// a feed reads, checks and counts, and gives no node and no row to a
/// builder. Each Merk is begun and ended with the bulk builder as one
/// with no node, and no page is made.
///
/// A feed's cost less this walk's is the cost of what the builders do
/// with the nodes and the rows, their writes to the store with it, and
/// of putting together what a node is given with. The calls that begin,
/// end and place a Merk and that finish a builder are in both.
pub fn walk_only(
    db: &GroveDb<RocksDbEngine>,
    grove_version: &GroveVersion,
) -> Result<FeedCounts, FeedError> {
    let mut store = MemStore::new();
    let fed = walk(
        db,
        grove_version,
        &mut store,
        BulkParams::DEFAULT,
        100,
        true,
    )?;
    if !store.is_empty() {
        return Err(source("a walk alone made a page"));
    }
    Ok(fed.counts)
}

fn walk<L: Load>(
    db: &GroveDb<RocksDbEngine>,
    grove_version: &GroveVersion,
    load: &mut L,
    params: BulkParams,
    flat_fill: u8,
    walk_only: bool,
) -> Result<Fed, FeedError> {
    let transaction = db.start_transaction();
    let mut feeder = Feeder {
        db,
        transaction: &transaction,
        grove_version,
        load,
        bulk: Bulk::new(params),
        given: 0,
        rows: BTreeMap::new(),
        counts: FeedCounts::default(),
        spent: Duration::ZERO,
        walk_only,
    };
    let mut path = Vec::new();
    let walked = feeder.merk(
        &ROOT,
        &mut path,
        Rooted::ByRecord,
        TreeType::NormalTree,
        (true, 0),
    )?;
    let Feeder {
        load,
        mut bulk,
        mut rows,
        mut counts,
        given,
        mut spent,
        ..
    } = feeder;
    let MerkIn::Built(built) = walked.hosted.merk else {
        return Err(source("the walk of the root Merk gave no Merk"));
    };
    let began = Instant::now();
    let root = bulk.place(load, built)?;
    let report = bulk.finish(load)?;
    spent += began.elapsed();
    // The root Merk's entry among the namespaces names its root.
    let entry = NamespaceEntry {
        tree_type: walked.hosted.tree_type,
        columns: walked.columns,
        unlinked: walked.hosted.unlinked,
        unhosted: Some(Unhosted {
            root: root.root,
            own_value_pages: root.own_value_pages,
        }),
    };
    let mut value = Vec::new();
    entry
        .write(&mut value)
        .map_err(|fault| source(format!("the root Merk's entry: {fault:?}")))?;
    let name = flat::name_head(Column::Namespaces.code(), &ROOT, walked.hosted.generation);
    rows.insert(name.to_vec(), value);
    counts.namespaces += 1;
    let began = Instant::now();
    let mut flat_bulk = FlatBulk::new(flat_fill);
    if !walk_only {
        for (key, value) in &rows {
            flat_bulk.push(load, key, value)?;
        }
    }
    let (flat_root, flat) = flat_bulk.finish(load)?;
    spent += began.elapsed();
    Ok(Fed {
        root,
        flat_root,
        counter: Identity::new(given).map_or(Counter::NONE, Counter::at),
        report,
        flat,
        counts,
        in_the_builders: spent,
    })
}
