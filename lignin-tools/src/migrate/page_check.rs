//! What a store of pages that a migration made is held to, before it is
//! given the name of the target.
//!
//! The checks need nothing that the load knew: a store that an earlier
//! run made whole is held to its source as one that this run made.
//!
//! # From the source to the store ([`read_back`])
//!
//! The grove of the source is walked once more, and every node of it is
//! read back from the store **through the reader's lower half**
//! (`grovedb_merk::store::lignin::reader::Spine`), which is what a read
//! of the engine goes through: a Merk is found from the record of its
//! host, a node by its key.
//!
//! - **Every record, value and length is read back:** the value, the
//!   length of Merk's record, the feature, on each side the key, the hash
//!   and the aggregate of the child, the value hash and the key-value
//!   hash, each against Merk's record in the source. The rows of each
//!   Merk are walked in the order of the keys as well, and are the nodes
//!   of the source with their values and lengths, and no more. The
//!   reader walks no rows of a Merk that holds a record which no node
//!   links, and passes such a walk on to Merk: of such a Merk the nodes
//!   are read back by their keys alone.
//! - **Every hash is made again, by Merk's functions,** from what was
//!   read back: the key-value hash of the key and the value hash; the
//!   hash of each node of its key-value hash, the hashes of its children
//!   and, where its feature is a provable one, its aggregate, against
//!   the hash that the link of its parent holds; and the value hash by
//!   the element (`MerkHashRules::element_value_hash`), with the roots of
//!   the Merks it hosts.
//! - **The root hash** of the root Merk, as `Merk::root_hash` makes it
//!   through the reader, is the grove's.
//!
//! A value hash that the rules do not make is the one the source has,
//! which was held above, and is counted by its kind ([`Hashes`]): a
//! reference, a tree that keeps flat records, bytes that are no element.
//! Two hashes that differ from the rule's are right all the same, and are
//! counted: the hash that a tree has from its insert on grove versions 1
//! and 2, and the hash that the delete of a tree left for the tree it
//! was in on grove versions 1 to 3, which is named with its path.
//!
//! # From the store to the source ([`walked`])
//!
//! The maker's walk (`lignin_tree::maker::check::Walk`) goes over the
//! pages from their roots and holds them to what a reader relies on.
//! What it passes is held to the source:
//!
//! - **Every row of the flat tree** is a row of the format, and a row of
//!   a column of records is the record of the source under its prefix and
//!   key, to the byte. A root-key record lies where the engine keeps it
//!   and nowhere else: the root Merk's under the root Merk's prefix, and
//!   every other in the namespace of the pending-drop records, under the
//!   key that the engine's own function gives for the prefix of its
//!   subtree. That namespace has its entry whatever the source holds. A
//!   prefix has one generation. A prefix that has a row has an entry
//!   among the namespaces, which names the columns that hold its rows
//!   and no other. The rows of each column are as many as the survey
//!   counted records.
//! - **Every record of the spine** gives Merk's record of its node again
//!   ([`merk_record`]), which is the record of the source to the byte:
//!   the heights of the links, which the reader's lower half does not
//!   show, are held by this. The kind that a record states of a value
//!   which lies outside it is the first two bytes of that value. The
//!   records are as many as the survey counted nodes.
//! - **What is said of each subtree** is held where it is said, in the
//!   record of its host and in its entry among the namespaces: the type
//!   of its tree, which is the one its element has (a normal tree for
//!   the root Merk, no type for the namespace of the pending-drop
//!   records, and for a carried prefix that no element leads to the one
//!   that the features of its nodes name, or no type where it holds no
//!   data record); the generation of its rows;
//!   whether a record is among them that no node links, which is so
//!   where a Merk has rows of the data column; that no element hosts it,
//!   which is said of the root Merk, of that namespace and of a carried
//!   prefix, and of no other; and of a Merk with no node, that nothing
//!   is said of where its values lie. Where a Merk is said to have every
//!   value in pages of its own, the maker's walk holds that to each of
//!   its values; where that is not said, a range of the Merk is read its
//!   other way and nothing depends on it, so nothing is held.
//! - **The rows of the fringe** are those that a walk of the store's own
//!   pages makes for a fringe of the length that the run is told
//!   (`grovedb_merk::store::lignin::reader::walked::fringe`): from the
//!   entries among the namespaces and from the hosts' records, which are
//!   held above, and from nothing that the load knew. A mark or a drop
//!   record is a row that a migration does not make.
//! - **No page of the table is one that nothing names,** and no entry of
//!   a value page is one that no record names.

use std::{
    collections::{BTreeMap, HashMap},
    hash::{Hash as _, Hasher as _},
    rc::Rc,
};

use grovedb::{
    engine::lignin::{hosted_by_element, reader::hosts::GroveNames, NO_TREE_TYPE},
    Element,
};
use grovedb_merk::{
    element::tree_type::ElementTreeTypeExtensions,
    store::lignin::{
        hash::{HashRefusal, MerkHashRules, StatedByWriter},
        kept_root_key,
        reader::{
            root_hash, walked::fringe as fringe_of_a_walk, Answer, HashOf, Lower, Record as _,
            Span, Spine, SpineMerk, Stop,
        },
    },
    tree::{
        combine_hash, kv_digest_to_kv_hash, node_hash, node_hash_with_big_sum,
        node_hash_with_count, node_hash_with_count_and_big_sum, node_hash_with_count_and_sum,
        node_hash_with_sum, value_hash, AggregateData, TreeNode, NULL_HASH,
    },
    CryptoHash, TreeType,
};
use grovedb_path::SubtreePath;
use grovedb_storage::{flat::pending_prefix_drops_namespace, prefix::build_prefix};
use grovedb_version::version::GroveVersion;
use lignin_format::v2::{
    check_row,
    rows::{Column, Columns, NamespaceEntry, Row},
    spine::{Hosting, Value},
    Generation, PageNumber,
};
use lignin_store::v2::Pages;
use lignin_tree::maker::check::{Seen, Walk as PageWalk};

use super::{
    beside::Orphan,
    grove::decode,
    page_store::{carried_tree_type, COLUMNS},
    source::{Keyspace, Prefix, Source},
    survey::Survey,
    walk::{
        named, Chunk, Found, Frame, MerkHeld, Place as At, Side, Stream, Visit, Walk, ROOT,
        ROOT_KEY,
    },
};
use crate::{hex, ToolError};

/// How many differences a report names.
const NAMED: usize = 100;

/// The value hashes of the nodes, by how each was held.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Hashes {
    /// Those that Merk's rules make, and that are the ones made.
    pub(crate) made: u64,
    /// Trees with no root that have the hash of their insert as a plain
    /// value (grove versions 1 and 2).
    pub(crate) at_insert: u64,
    /// Trees with the hash that the delete of a tree left (grove
    /// versions 1 to 3).
    pub(crate) left: u64,
    /// References: their hash is their writer's to state.
    pub(crate) references: u64,
    /// Trees that keep flat records: the same.
    pub(crate) flat_trees: u64,
    /// Values that are the bytes of no element: the same.
    pub(crate) no_element: u64,
}

/// What a store was held to, and what was found.
#[derive(Debug, Clone, Default)]
pub(crate) struct Checked {
    /// The subtrees of the source that were read back.
    pub(crate) subtrees: u64,
    /// The nodes of the source that were read back.
    pub(crate) nodes: u64,
    /// The value hashes of those nodes.
    pub(crate) hashes: Hashes,
    /// The first paths of the trees whose hash a delete left.
    pub(crate) left_named: Vec<String>,
    /// The records of the spine that the maker's walk passed.
    pub(crate) records: u64,
    /// The rows of the flat tree by column: data, aux, roots, meta.
    pub(crate) rows: [u64; 4],
    /// The entries among the namespaces.
    pub(crate) namespaces: u64,
    /// The rows of the fringe.
    pub(crate) fringe_rows: u64,
    /// The pages that the walk reached.
    pub(crate) pages: u64,
    /// How many differences were found.
    pub(crate) differing: u64,
    /// The first of them, in words.
    pub(crate) differences: Vec<String>,
}

impl Checked {
    fn differ(&mut self, what: impl FnOnce() -> String) {
        self.differing += 1;
        if self.differences.len() < NAMED {
            self.differences.push(what());
        }
    }

    /// Whether the store is its source.
    pub(crate) fn is_same(&self) -> bool {
        self.differing == 0
    }
}

/// The hash of `node` as the link of its parent holds it: of its
/// key-value hash and the hashes of its children, with its aggregate
/// where its feature is a provable one, as a commit of Merk hashes a
/// child.
fn link_hash(node: &TreeNode) -> Result<CryptoHash, String> {
    use AggregateData::*;
    let (kv, left, right) = (
        node.kv_hash(),
        node.child_hash(true),
        node.child_hash(false),
    );
    let aggregate = node.aggregate_data().map_err(|error| error.to_string())?;
    let hash = match aggregate {
        ProvableCount(count) | ProvableCountAndSum(count, _) => {
            node_hash_with_count(kv, left, right, count)
        }
        ProvableSum(sum) => node_hash_with_sum(kv, left, right, sum),
        ProvableCountAndProvableSum(count, sum) => {
            node_hash_with_count_and_sum(kv, left, right, count, sum)
        }
        ProvableCountAndProvableBigSum(count, sum) => {
            node_hash_with_count_and_big_sum(kv, left, right, count, sum)
        }
        ProvableBigSum(sum) => node_hash_with_big_sum(kv, left, right, sum),
        NoAggregateData | Sum(_) | BigSum(_) | Count(_) | CountAndSum(..) | CountAndBigSum(..) => {
            node_hash(kv, left, right)
        }
    };
    Ok(hash.unwrap())
}

/// The root of a Merk that was read back: its hash as a link would hold
/// it, and its hash with no aggregate in it.
#[derive(Debug, Clone, Copy)]
struct RootOf {
    hash: CryptoHash,
    plain: CryptoHash,
}

/// A node whose parent was not read yet: its hash, and what the hash
/// with no aggregate is made of.
#[derive(Debug, Clone, Copy)]
struct Waiting {
    hash: CryptoHash,
    parts: (CryptoHash, CryptoHash, CryptoHash),
}

/// A subtree of the source that is entered and not left, with the Merk
/// of the store that it is read back from.
struct Reading {
    /// The Merk in the store, or `None` for a tree that keeps flat
    /// records and for a Merk that the store does not lead to.
    merk: Option<SpineMerk>,
    path: Vec<Vec<u8>>,
    /// The nodes whose parent was not read yet, by key.
    made: BTreeMap<Vec<u8>, Waiting>,
    /// The hash that a link states for a child which was not read yet,
    /// by the child's key.
    stated: BTreeMap<Vec<u8>, CryptoHash>,
    nodes: u64,
    /// The node records under its prefix that its tree does not link.
    unlinked: u64,
    /// A hash of the keys, the values and the lengths of the nodes, in
    /// their order.
    rows: std::collections::hash_map::DefaultHasher,
}

/// The visitor that reads the grove back from the store.
struct ReadBack<'a, 'v, P: Pages> {
    source: &'a Source,
    spine: Spine<'v, P>,
    rules: MerkHashRules<'static>,
    root_hash: CryptoHash,
    open: Vec<Reading>,
    /// The roots of the Merks that were left and whose host was not read
    /// yet, by prefix: `None` for a Merk with no node.
    left: BTreeMap<Prefix, Option<RootOf>>,
    checked: &'a mut Checked,
}

impl<'v, P: Pages> ReadBack<'_, 'v, P>
where
    P::Pin<'v>: Clone,
{
    fn at(place: &At, key: &[u8]) -> String {
        format!("{} key {}", place.named(), hex(key))
    }

    /// Reads the node under `key` back, which the source holds as
    /// `tree`, with Merk's record `record`.
    fn held(&mut self, place: &At, key: &[u8], record: &[u8], tree: &TreeNode) -> Result<(), Stop> {
        let Self {
            spine,
            open,
            checked,
            ..
        } = self;
        let reading = open
            .last_mut()
            .expect("a node is of a Merk that is entered");
        let Some(merk) = &reading.merk else {
            return Ok(());
        };
        let Some(read) = spine.find(merk, &reading.path, key)? else {
            checked.differ(|| format!("{}: the store holds no such node", Self::at(place, key)));
            return Ok(());
        };
        let mut differs = |what: &str| {
            checked.differ(|| format!("{}: {what} is not the source's", Self::at(place, key)));
        };
        if spine.value(merk, &read)? != tree.value_as_slice() {
            differs("the value");
        }
        if read.record_len()? != record.len() {
            differs("the length of Merk's record");
        }
        if read.feature()? != tree.feature_type() {
            differs("the feature");
        }
        for left in [true, false] {
            match (tree.link(left), read.child(left)) {
                (None, None) => {}
                (Some(link), Some(child)) => {
                    match spine.record(merk, &child)? {
                        Answer::Record(child) if child.key() == link.key() => {}
                        _ => differs("the key of a child"),
                    }
                    if read.child_aggregate(left)? != Some(link.aggregate_data()) {
                        differs("the aggregate of a child");
                    }
                    if spine.hash(merk, &read, HashOf::Child { left })? != *link.hash() {
                        differs("the hash of a child");
                    }
                }
                _ => differs("a child"),
            }
        }
        let value_hash = spine.hash(merk, &read, HashOf::Value)?;
        if value_hash != *tree.value_hash() {
            differs("the value hash");
        }
        let kv_hash = spine.hash(merk, &read, HashOf::KeyValue)?;
        if kv_hash != *tree.kv_hash() {
            differs("the key-value hash");
        }
        // Made again by Merk's function.
        if kv_digest_to_kv_hash(key, &value_hash).unwrap() != kv_hash {
            checked.differ(|| {
                format!(
                    "{}: the key-value hash is not the one Merk makes of the key and the \
                     value hash",
                    Self::at(place, key)
                )
            });
        }
        Ok(())
    }

    /// Holds the hashes of the node `tree` under `key` to the hashes
    /// that Merk makes: of the node against the links that name it, and
    /// of its value by the element.
    fn hashed(&mut self, place: &At, key: &[u8], tree: &TreeNode) -> Result<(), ToolError> {
        let at = || Self::at(place, key);
        let hash = match link_hash(tree) {
            Ok(hash) => hash,
            Err(error) => {
                self.checked
                    .differ(|| format!("{}: Merk makes no hash of the node: {error}", at()));
                return Ok(());
            }
        };
        let reading = self.open.last_mut().expect("a node is of a Merk");
        // The left child was read before this node, and the right one is
        // read after it.
        if let Some(link) = tree.link(true) {
            let made = reading.made.remove(link.key());
            if made.map(|made| made.hash) != Some(*link.hash()) {
                self.checked.differ(|| {
                    format!(
                        "{}: the hash of the left child is not the hash Merk makes of that \
                         child",
                        at()
                    )
                });
            }
        }
        if let Some(link) = tree.link(false) {
            reading.stated.insert(link.key().to_vec(), *link.hash());
        }
        match reading.stated.remove(key) {
            Some(stated) if stated == hash => {}
            Some(_) => self.checked.differ(|| {
                format!(
                    "{}: the hash that the link of its parent holds is not the hash Merk makes \
                     of the node",
                    at()
                )
            }),
            None => {
                let parts = (
                    *tree.kv_hash(),
                    *tree.child_hash(true),
                    *tree.child_hash(false),
                );
                reading.made.insert(key.to_vec(), Waiting { hash, parts });
            }
        }

        // The value hash, by the element.
        let value = tree.value_as_slice();
        let element = Element::deserialize(value, GroveVersion::latest()).ok();
        let mut roots: Vec<Option<RootOf>> = Vec::new();
        if (element.as_ref()).is_some_and(|element| element.tree_type().is_some()) {
            let mut path = place.path.clone();
            path.push(key.to_vec());
            let own = build_prefix(SubtreePath::from(path.as_slice())).value;
            let below = hosted_by_element(value, own).map_err(|error| {
                ToolError::Migrate(format!("the element under {}: {error}", at()))
            })?;
            for below in &below {
                roots.push(self.left.remove(&below.prefix).flatten());
            }
        }
        let hashes: Vec<Option<CryptoHash>> = roots
            .iter()
            .map(|root| root.map(|root| root.hash))
            .collect();
        let stored = *tree.value_hash();
        let counted = &mut self.checked.hashes;
        match self.rules.element_value_hash(value, &hashes) {
            Ok(made) if made == stored => counted.made += 1,
            Ok(_) => {
                let rootless = roots.iter().all(Option::is_none);
                let at_insert = self.rules.value_hash_at_insert(value);
                // The hash that a delete left is made of the root of the
                // one Merk with no aggregate in it.
                let left = match roots.as_slice() {
                    [Some(root)] => {
                        let own = value_hash(value).unwrap();
                        combine_hash(&own, &root.plain).unwrap() == stored
                    }
                    _ => false,
                };
                if rootless && at_insert == Some(stored) {
                    counted.at_insert += 1;
                } else if left {
                    counted.left += 1;
                    if self.checked.left_named.len() < NAMED {
                        self.checked.left_named.push(at());
                    }
                } else {
                    self.checked.differ(|| {
                        format!(
                            "{}: the value hash is not the one Merk's rules make of the \
                             element",
                            at()
                        )
                    });
                }
            }
            Err(HashRefusal::StatedByWriter(StatedByWriter::Reference)) => counted.references += 1,
            Err(HashRefusal::StatedByWriter(StatedByWriter::NonMerkTree)) => {
                counted.flat_trees += 1;
            }
            Err(HashRefusal::NotAnElement(_)) => counted.no_element += 1,
            Err(other) => self
                .checked
                .differ(|| format!("{}: Merk's rules make no value hash: {other}", at())),
        }
        Ok(())
    }

    /// The rows of the Merk of `reading`, walked in the order of the
    /// keys: how many, and the hash of their keys, values and lengths.
    fn rows(&mut self, reading: &Reading) -> Result<(u64, u64), Stop> {
        let Some(merk) = &reading.merk else {
            return Ok((0, 0));
        };
        let mut keys = self.spine.keys(Some(merk), &reading.path)?;
        let span = Span {
            from: None,
            to: None,
            ascending: true,
        };
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        let mut count = 0;
        self.spine.values(&mut keys, span, &mut |row| {
            count += 1;
            row.key.hash(&mut hasher);
            row.value.unwrap_or_default().hash(&mut hasher);
            row.record_len.hash(&mut hasher);
            Ok(true)
        })?;
        Ok((count, hasher.finish()))
    }
}

/// A read of the store that gave no answer, as a difference.
fn stopped(checked: &mut Checked, place: &At, stop: &Stop) {
    checked.differ(|| format!("{}: {stop}", place.named()));
}

impl<'v, P: Pages> Visit for ReadBack<'_, 'v, P>
where
    P::Pin<'v>: Clone,
{
    fn takes_records(&self) -> bool {
        false
    }

    fn enter(&mut self, place: &At, _: &[Frame]) -> Result<(), ToolError> {
        self.checked.subtrees += 1;
        let merk = match (&place.rooted, &place.host) {
            (None, _) => None,
            (Some(_), None) => match self.spine.base() {
                Ok(merk) => Some(merk),
                Err(stop) => {
                    stopped(self.checked, place, &stop);
                    None
                }
            },
            (Some(_), Some(host)) => {
                let above = self.open.last().expect("a hosted subtree has one above it");
                let found = match &above.merk {
                    None => Ok(None),
                    Some(merk) => {
                        (self.spine.find(merk, &above.path, &host.key)).and_then(|host_record| {
                            let Some(host_record) = host_record else {
                                return Ok(None);
                            };
                            let position = usize::from(host.position);
                            (self.spine.hosted(&host_record, position, &place.path)).map(Some)
                        })
                    }
                };
                match found {
                    Ok(Some(merk)) => Some(merk),
                    Ok(None) => {
                        self.checked.differ(|| {
                            format!("{}: the store does not lead to its host", place.named())
                        });
                        None
                    }
                    Err(stop) => {
                        stopped(self.checked, place, &stop);
                        None
                    }
                }
            }
        };
        self.open.push(Reading {
            merk,
            path: place.path.clone(),
            made: BTreeMap::new(),
            stated: BTreeMap::new(),
            nodes: 0,
            unlinked: 0,
            rows: std::collections::hash_map::DefaultHasher::new(),
        });
        Ok(())
    }

    fn found(&mut self, place: &At, found: &Found) -> Result<(), ToolError> {
        match found.faults.first() {
            None => Ok(()),
            Some(fault) => Err(ToolError::Migrate(format!(
                "the source {}: {} is not what the survey of this run read ({fault}): \
                 something wrote the source",
                self.source.dir().display(),
                place.named()
            ))),
        }
    }

    fn records(&mut self, _: &At, _: Keyspace, _: Chunk, _: &[Frame]) -> Result<(), ToolError> {
        Ok(())
    }

    fn merk(&mut self, _: &At, _: MerkHeld) -> Result<(), ToolError> {
        Ok(())
    }

    fn leave(&mut self, place: &At, _: &[Frame]) -> Result<(), ToolError> {
        let reading = self
            .open
            .pop()
            .expect("a subtree is left after it is entered");
        if place.rooted.is_none() {
            // A tree that keeps flat records hosts a Merk with no node.
            self.left.insert(place.prefix, None);
            return Ok(());
        }
        // Every link found its child, and one node is left that no link
        // names: the root.
        if !reading.stated.is_empty() {
            self.checked.differ(|| {
                format!(
                    "{}: a link names a child that is no node of it",
                    place.named()
                )
            });
        }
        let root = match (reading.made.len(), reading.made.iter().next()) {
            (0, _) if reading.nodes == 0 => None,
            (1, Some((key, waiting))) => {
                let (kv, left, right) = &waiting.parts;
                Some((
                    key.clone(),
                    RootOf {
                        hash: waiting.hash,
                        plain: node_hash(kv, left, right).unwrap(),
                    },
                ))
            }
            _ => {
                self.checked.differ(|| {
                    format!(
                        "{}: its nodes are not one tree under one root",
                        place.named()
                    )
                });
                None
            }
        };
        // The store has that root, and the rows of the Merk are its
        // nodes.
        if let Some(merk) = &reading.merk {
            let stored = match self.spine.root(merk) {
                Ok(Some(link)) => match self.spine.record(merk, &link) {
                    Ok(Answer::Record(record)) => Ok(Some(record)),
                    Ok(Answer::Removed) => Ok(None),
                    Err(stop) => Err(stop),
                },
                Ok(None) => Ok(None),
                Err(stop) => Err(stop),
            };
            match stored {
                Err(stop) => stopped(self.checked, place, &stop),
                Ok(stored) => {
                    let key = stored.as_ref().map(|record| record.key().to_vec());
                    if key != root.as_ref().map(|(key, _)| key.clone()) {
                        self.checked
                            .differ(|| format!("{}: the store has another root", place.named()));
                    }
                    // The root hash of the grove, as Merk makes one.
                    if place.host.is_none() {
                        // What the hash costs is not asked for.
                        let mut cost = Default::default();
                        let made = match &stored {
                            None => Ok(NULL_HASH),
                            Some(record) => root_hash(
                                &mut self.spine,
                                merk,
                                record,
                                TreeType::NormalTree,
                                &mut cost,
                            ),
                        };
                        match made {
                            Ok(made) if made == self.root_hash => {}
                            Ok(made) => self.checked.differ(|| {
                                format!(
                                    "the root hash that the store gives is {}, and the grove's \
                                     is {}",
                                    hex(&made),
                                    hex(&self.root_hash)
                                )
                            }),
                            Err(stop) => stopped(self.checked, place, &stop),
                        }
                    }
                }
            }
            match self.rows(&reading) {
                Ok((count, _)) if count != reading.nodes => self.checked.differ(|| {
                    format!(
                        "{}: a walk of its rows in the store shows {count} nodes, and the \
                         source has {}",
                        place.named(),
                        reading.nodes
                    )
                }),
                Ok((_, hash)) if hash != reading.rows.finish() => self.checked.differ(|| {
                    format!(
                        "{}: a walk of its rows in the store shows other keys, values or \
                         lengths than the source has",
                        place.named()
                    )
                }),
                Ok(_) => {}
                // The reader walks no range of a Merk that holds records
                // which no node links: such a walk shows those records
                // among the nodes, and is made through Merk. The walk of
                // the pages holds the rows of such a Merk.
                Err(Stop::Passed(_)) if reading.unlinked > 0 => {}
                Err(stop) => stopped(self.checked, place, &stop),
            }
        }
        if place.host.is_some() {
            self.left.insert(place.prefix, root.map(|(_, root)| root));
        }
        Ok(())
    }
}

impl<'v, P: Pages> Stream for ReadBack<'_, 'v, P>
where
    P::Pin<'v>: Clone,
{
    fn node(&mut self, place: &At, key: &[u8], record: &[u8]) -> Result<(), ToolError> {
        let tree = decode(key, record).map_err(|error| {
            ToolError::Migrate(format!(
                "the source {}: the record under {} is no node of a Merk ({error}): something \
                 wrote the source",
                self.source.dir().display(),
                Self::at(place, key)
            ))
        })?;
        self.checked.nodes += 1;
        {
            let reading = self.open.last_mut().expect("a node is of a Merk");
            reading.nodes += 1;
            key.hash(&mut reading.rows);
            tree.value_as_slice().hash(&mut reading.rows);
            record.len().hash(&mut reading.rows);
        }
        if let Err(stop) = self.held(place, key, record, &tree) {
            let at = Self::at(place, key);
            self.checked.differ(|| format!("{at}: {stop}"));
        }
        self.hashed(place, key, &tree)
    }

    fn unlinked(&mut self, _: &At, _: &[u8], _: &[u8]) -> Result<(), ToolError> {
        // A record that no node links is a row of the flat tree: the walk
        // of the pages holds it to the source.
        let reading = self.open.last_mut().expect("a record is of a Merk");
        reading.unlinked += 1;
        Ok(())
    }
}

/// Walks the grove of `source` once more and reads every node of it back
/// from `pages`, the pages of the store, whose flat tree has the root
/// `flat_root`.
pub(crate) fn read_back<'v, P: Pages>(
    source: &Source,
    side: &Side,
    survey: &Survey,
    pages: &'v P,
    flat_root: Option<PageNumber>,
    checked: &mut Checked,
) -> Result<(), ToolError>
where
    P::Pin<'v>: Clone,
{
    let visitor = ReadBack {
        source,
        spine: Spine::new(pages, flat_root),
        rules: MerkHashRules::new(GroveVersion::latest()),
        root_hash: survey.root_hash,
        open: Vec::new(),
        left: BTreeMap::new(),
        checked,
    };
    Walk::new(source, side, visitor, false).streamed()?;
    if checked.nodes != survey.nodes {
        let nodes = checked.nodes;
        checked.differ(|| {
            format!(
                "{nodes} nodes of the source were read back, and the survey counted {}",
                survey.nodes
            )
        });
    }
    Ok(())
}

/// Merk's record of the node that `seen` is the record of, made again
/// from the pages alone: the links with the children's keys, the
/// feature, the key-value hash, the value hash and the value.
fn merk_record(seen: &Seen<'_>) -> Vec<u8> {
    let node = &seen.node;
    let mut merk = Vec::with_capacity(256 + seen.value.len());
    for (side, link) in [node.left, node.right].into_iter().enumerate() {
        let Some(link) = link else {
            merk.push(0);
            continue;
        };
        merk.extend_from_slice(&[1, link.key_len]);
        merk.extend_from_slice(seen.child_keys[side]);
        merk.extend_from_slice(link.hash);
        merk.extend_from_slice(&[link.heights.left, link.heights.right]);
        merk.extend_from_slice(link.aggregate);
    }
    merk.extend_from_slice(node.feature);
    let value_hash = match node.value_hash {
        Some(kept) => *kept,
        None => value_hash(seen.value).unwrap(),
    };
    merk.extend_from_slice(&kv_digest_to_kv_hash(node.key, &value_hash).unwrap());
    merk.extend_from_slice(&value_hash);
    merk.extend_from_slice(seen.value);
    merk
}

/// What the rows of the flat tree say of one prefix.
#[derive(Debug, Clone)]
struct RowsOf {
    generation: Generation,
    /// The columns that hold a row of it.
    columns: Columns,
    entry: Option<NamespaceEntry>,
    /// Whether the record of a host named the prefix.
    hosted: bool,
}

/// The Merks that hosts named and the walk has not come to, each by its
/// host and its position there: the prefix of its records and the path
/// of the element that hosts it.
type Named = HashMap<(u64, usize), OfSource>;

/// A Merk of the source: the prefix of its records, and the path of the
/// element that hosts it.
#[derive(Debug, Clone)]
struct OfSource {
    prefix: Prefix,
    path: Rc<Vec<Vec<u8>>>,
}

/// The pages of a store, walked from their roots and held to `source`.
struct Walked<'a> {
    source: &'a Source,
    rows_of: BTreeMap<Prefix, RowsOf>,
    named: Named,
    /// The Merk the walk is in: its host, its prefix and its path.
    current: (Option<(u64, usize)>, OfSource),
    /// The rows of the fringe, as the walk passed them.
    fringe: Vec<(Vec<u8>, Vec<u8>)>,
    checked: &'a mut Checked,
    /// A read of the source that failed.
    failed: Option<ToolError>,
}

impl Walked<'_> {
    /// The record of `keyspace` under `key` of `prefix` in the source.
    fn of_source(&mut self, keyspace: Keyspace, prefix: &Prefix, key: &[u8]) -> Option<Vec<u8>> {
        match self.source.get(keyspace, prefix, key) {
            Ok(record) => record,
            Err(error) => {
                self.failed.get_or_insert(error);
                None
            }
        }
    }

    /// A row of the flat tree.
    fn row(&mut self, key: &[u8], value: &[u8]) {
        if self.failed.is_some() {
            return;
        }
        let row = match check_row(key, value) {
            Ok(row) => row,
            Err(fault) => {
                self.checked
                    .differ(|| format!("the row {} is none of the format: {fault:?}", hex(key)));
                return;
            }
        };
        match row {
            Row::Record {
                column,
                prefix,
                generation,
                key: own,
            } => {
                let Some(at) = COLUMNS.iter().position(|(of, _)| *of == column) else {
                    return;
                };
                let keyspace = COLUMNS[at].1;
                // Where the source holds the record: a root key that is
                // kept in the namespace is the record of another prefix.
                let namespace = pending_prefix_drops_namespace();
                let of_source = match (column, own.split_first_chunk::<32>()) {
                    (Column::Roots, _)
                        if own == ROOT_KEY && (*prefix == ROOT || prefix == namespace) =>
                    {
                        self.of_source(keyspace, prefix, own)
                    }
                    (Column::Roots, Some((of, _)))
                        if prefix == namespace
                            && *of != ROOT
                            && of != namespace
                            && kept_root_key(of) == own =>
                    {
                        self.of_source(keyspace, of, ROOT_KEY)
                    }
                    (Column::Roots, _) => {
                        self.checked.differ(|| {
                            format!(
                                "the roots row under the key {} of the prefix {} lies where the \
                                 engine keeps no root-key record",
                                hex(own),
                                hex(prefix)
                            )
                        });
                        None
                    }
                    _ => self.of_source(keyspace, prefix, own),
                };
                if of_source.as_deref() != Some(value) {
                    self.checked.differ(|| {
                        format!(
                            "the {} row under the key {} of the prefix {} is not the record of \
                             the source",
                            keyspace.name(),
                            hex(own),
                            hex(prefix)
                        )
                    });
                }
                self.checked.rows[at] += 1;
                let rows = self.rows_of.entry(*prefix).or_insert(RowsOf {
                    generation,
                    columns: Columns::NONE,
                    entry: None,
                    hosted: false,
                });
                rows.columns = rows.columns.with(column).unwrap_or(rows.columns);
                if rows.generation != generation {
                    self.checked.differ(|| {
                        format!("the prefix {} has rows of two generations", hex(prefix))
                    });
                }
            }
            Row::Namespace { prefix, generation } => {
                self.checked.namespaces += 1;
                let entry = NamespaceEntry::read(value).ok();
                let rows = self.rows_of.entry(*prefix).or_insert(RowsOf {
                    generation,
                    columns: Columns::NONE,
                    entry: None,
                    hosted: false,
                });
                let fits = entry.is_some_and(|entry| entry.columns == rows.columns)
                    && rows.generation == generation
                    && rows.entry.is_none();
                rows.entry = entry;
                if !fits {
                    self.checked.differ(|| {
                        format!(
                            "the entry of the namespace {} does not name the generation and \
                             the columns of its rows, or is its second",
                            hex(prefix)
                        )
                    });
                }
            }
            Row::Bound { .. } | Row::Fringe { .. } => {
                self.checked.fringe_rows += 1;
                self.fringe.push((key.to_vec(), value.to_vec()));
            }
            Row::Mark { .. } | Row::Drop { .. } => {
                self.checked.differ(|| {
                    format!("the row {} is one that a migration does not make", hex(key))
                });
            }
        }
    }

    /// A record of the spine.
    fn record(&mut self, seen: &Seen<'_>) {
        if self.failed.is_some() {
            return;
        }
        self.checked.records += 1;
        let key = seen.node.key;
        let host = seen.host.map(|(host, position)| (host.get(), position));
        if self.current.0 != host {
            match host.and_then(|host| self.named.remove(&host)) {
                Some(merk) => self.current = (host, merk),
                None => {
                    self.checked.differ(|| {
                        format!(
                            "the record under the key {} lies in a Merk that no host names",
                            hex(key)
                        )
                    });
                    return;
                }
            }
        }
        let OfSource { prefix, path } = self.current.1.clone();
        let at = || format!("{} key {}", named(&path, 0), hex(key));
        let made = merk_record(seen);
        if self.of_source(Keyspace::Data, &prefix, key).as_deref() != Some(made.as_slice()) {
            self.checked.differ(|| {
                format!(
                    "{}: Merk's record, made again from the pages, is not the record of the \
                     source",
                    at()
                )
            });
        }
        // The kind that a record states of a value which lies outside
        // it is the first two bytes of that value: what a write reads
        // of an element without its value.
        if let Value::Outside { kind, .. } = seen.node.value {
            let first = |at: usize| seen.value.get(at).copied().unwrap_or(0);
            if kind.0 != [first(0), first(1)] {
                self.checked.differ(|| {
                    format!(
                        "{}: the kind that the record states of its value is not the first \
                         two bytes of the value",
                        at()
                    )
                });
            }
        }
        let Hosting::Merks(merks) = &seen.node.hosting else {
            return;
        };
        let mut below = path.as_ref().clone();
        below.push(key.to_vec());
        let own = build_prefix(SubtreePath::from(below.as_slice())).value;
        let hosted = match hosted_by_element(seen.value, own) {
            Ok(hosted) => hosted,
            Err(error) => {
                self.checked
                    .differ(|| format!("{}: the element hosts nothing: {error}", at()));
                return;
            }
        };
        if hosted.len() != merks.len() {
            self.checked.differ(|| {
                format!(
                    "{}: the record hosts another count of subtrees than the element",
                    at()
                )
            });
            return;
        }
        let below = Rc::new(below);
        for (position, hosted) in hosted.into_iter().enumerate() {
            let Some(merk) = merks.get(position) else {
                continue;
            };
            let rows = self.rows_of.get_mut(&hosted.prefix);
            // A Merk holds records that no node links where the store has
            // data rows under its prefix; the data rows of a tree that
            // keeps flat records are its records. A Merk with no node
            // has no value, in a page of its own or elsewhere.
            let unlinked = !hosted.tree_type.uses_non_merk_data_storage()
                && (rows.as_ref()).is_some_and(|rows| rows.columns.has(Column::Data));
            let fits = merk.tree_type == hosted.tree_type.discriminant()
                && merk.unlinked == unlinked
                && (merk.root.is_some() || !merk.own_value_pages)
                && (rows.as_ref()).is_none_or(|rows| {
                    merk.generation == rows.generation
                        && rows.entry.is_none_or(|entry| {
                            entry.tree_type == merk.tree_type
                                && entry.unlinked == unlinked
                                && entry.unhosted.is_none()
                        })
                });
            if let Some(rows) = rows {
                if rows.hosted {
                    self.checked
                        .differ(|| format!("two hosts name the prefix {}", hex(&hosted.prefix)));
                }
                rows.hosted = true;
            }
            if !fits {
                self.checked.differ(|| {
                    format!(
                        "{}: what the record says of the subtree at its place {position} is \
                         not what the element and the rows of the subtree say, with their \
                         entry",
                        at()
                    )
                });
            }
            if merk.root.is_some() {
                let id = (seen.node.identity.get(), position);
                self.named.insert(
                    id,
                    OfSource {
                        prefix: hosted.prefix,
                        path: Rc::clone(&below),
                    },
                );
            }
        }
    }
}

/// Walks the pages of the store from their roots, and holds what the
/// walk passes to `source` and to what `survey` counted. `beside` are
/// the prefixes that no element leads to whose records the store
/// carries, and each end of its fringe keeps `fringe` prefixes.
pub(crate) fn walked<'v, P: Pages>(
    source: &Source,
    survey: &Survey,
    beside: &[Orphan],
    pages: &'v P,
    flat_root: Option<PageNumber>,
    fringe: usize,
    checked: &mut Checked,
) -> Result<(), ToolError>
where
    P::Pin<'v>: Clone,
{
    let failed = |error: lignin_tree::maker::check::CheckError| {
        ToolError::Migrate(format!(
            "the walk of the pages of the store found what a reader may not find: {error}"
        ))
    };
    let mut walk = PageWalk::new(pages);
    let mut walked = Walked {
        source,
        rows_of: BTreeMap::new(),
        named: HashMap::new(),
        current: (
            None,
            OfSource {
                prefix: ROOT,
                path: Rc::new(Vec::new()),
            },
        ),
        fringe: Vec::new(),
        checked,
        failed: None,
    };
    if let Some(flat_root) = flat_root {
        walk.flat(flat_root, &mut |key, value| walked.row(key, value))
            .map_err(failed)?;
    }
    // The root Merk is found by its entry among the namespaces.
    let base = walked.rows_of.get(&ROOT).and_then(|rows| rows.entry);
    let base = base.and_then(|entry| entry.unhosted);
    match base {
        None => walked.checked.differ(|| {
            "the namespaces have no entry of the root Merk that says where its root is".to_owned()
        }),
        Some(base) => {
            if let Some(root) = base.root {
                walk.merk(root, base.own_value_pages, &mut |seen| walked.record(seen))
                    .map_err(failed)?;
            }
        }
    }
    let Walked {
        rows_of,
        fringe: kept,
        checked,
        failed: source_failed,
        ..
    } = walked;
    if let Some(error) = source_failed {
        return Err(error);
    }
    for (prefix, rows) in &rows_of {
        let Some(entry) = rows.entry else {
            checked.differ(|| {
                format!(
                    "the prefix {} has rows and no entry among the namespaces",
                    hex(prefix)
                )
            });
            continue;
        };
        let carried = beside.iter().find(|orphan| orphan.prefix == *prefix);
        match entry.unhosted {
            // A subtree that an element hosts: the record of its host
            // named it.
            None if !rows.hosted => checked.differ(|| {
                format!(
                    "the namespace {} is one that an element hosts, and no record of the \
                     spine hosts it",
                    hex(prefix)
                )
            }),
            None => {}
            Some(_) if rows.hosted => checked.differ(|| {
                format!(
                    "the namespace {} is one that no element hosts, and a record of the spine \
                     hosts it",
                    hex(prefix)
                )
            }),
            // Beside the root Merk, a namespace that no element hosts
            // has no root. It is one whose records the store carries,
            // each data record as one that no node links, or it holds
            // the record of a root key and nothing else.
            Some(merk) if carried.is_some() => {
                let stated = merk.root.is_none()
                    && !merk.own_value_pages
                    && entry.unlinked == rows.columns.has(Column::Data)
                    && Some(entry.tree_type) == carried.map(carried_tree_type);
                if !stated {
                    checked.differ(|| {
                        format!(
                            "the namespace {}, which no element leads to, has a root, or \
                             does not state the type of its tree or whether it holds \
                             records that no node links",
                            hex(prefix)
                        )
                    });
                }
            }
            // The namespace of the pending-drop records keeps root-key
            // records and nothing else, as the engine enters it.
            Some(merk) if prefix == pending_prefix_drops_namespace() => {
                let roots = Columns::NONE.with(Column::Roots);
                let holds = rows.columns.is_empty() || Some(rows.columns) == roots;
                let entered = merk.root.is_none()
                    && !merk.own_value_pages
                    && !entry.unlinked
                    && entry.tree_type == NO_TREE_TYPE;
                if !holds || !entered {
                    checked.differ(|| {
                        "the namespace of the pending-drop records is not as the engine \
                         enters it, or holds more than records of root keys"
                            .to_owned()
                    });
                }
            }
            Some(_) if *prefix != ROOT => checked.differ(|| {
                format!(
                    "the namespace {} is one that no element hosts, and the engine enters \
                     none there",
                    hex(prefix)
                )
            }),
            // The root Merk: a tree whose nodes sum and count nothing. It
            // holds records that no node links where the store has data
            // rows under its prefix, and with no node it has no value.
            Some(merk) => {
                let stated = entry.tree_type == TreeType::NormalTree.discriminant()
                    && entry.unlinked == rows.columns.has(Column::Data)
                    && (merk.root.is_some() || !merk.own_value_pages);
                if !stated {
                    checked.differ(|| {
                        "the entry of the root Merk does not state the type of its tree or \
                         whether it holds records that no node links, or says of a Merk \
                         with no node where its values lie"
                            .to_owned()
                    });
                }
            }
        }
    }
    if !rows_of.contains_key(pending_prefix_drops_namespace()) {
        checked.differ(|| {
            "the namespace of the pending-drop records has no entry: the engine finds none \
             of the root-key records it keeps there"
                .to_owned()
        });
    }
    let carried = |keyspace| -> u64 {
        let counts = beside
            .iter()
            .map(|orphan| orphan.counts.of(keyspace).records);
        counts.sum()
    };
    let expected = [
        survey.flat.records + survey.unlinked.records + carried(Keyspace::Data),
        survey.counts.of(Keyspace::Aux).records + carried(Keyspace::Aux),
        survey.root_keys.count.records,
        survey.counts.of(Keyspace::Meta).records + carried(Keyspace::Meta),
    ];
    for ((column, keyspace), (rows, expected)) in
        COLUMNS.iter().zip(checked.rows.into_iter().zip(expected))
    {
        let _ = column;
        if rows != expected {
            checked.differ(|| {
                format!(
                    "the store has {rows} {} rows, and the survey counted {expected} records \
                     that are carried as such",
                    keyspace.name()
                )
            });
        }
    }
    if checked.records != survey.nodes {
        let records = checked.records;
        checked.differ(|| {
            format!(
                "the spine has {records} records, and the survey counted {} nodes",
                survey.nodes
            )
        });
    }
    checked.pages = walk.reached().len() as u64;
    let lost = walk.lost(pages.numbers());
    if !lost.is_empty() {
        checked.differ(|| {
            format!(
                "{} pages of the store are ones that nothing names, the first the page {}",
                lost.len(),
                lost[0].get()
            )
        });
    }
    let unnamed = walk.unnamed_values();
    if unnamed > 0 {
        checked
            .differ(|| format!("{unnamed} entries of value pages are ones that no record names"));
    }
    // The rows of the fringe, against those that a walk of these pages
    // makes.
    let mut spine = Spine::new(pages, flat_root);
    match fringe_of_a_walk(&mut spine, &mut GroveNames, fringe) {
        Ok(made) => {
            let made = made.rows();
            if kept != made {
                let first = (kept.iter().zip(&made)).position(|(kept, made)| kept != made);
                let first = first.unwrap_or(kept.len().min(made.len()));
                let key = |rows: &[(Vec<u8>, Vec<u8>)]| match rows.get(first) {
                    Some((key, _)) => hex(key),
                    None => "none".to_owned(),
                };
                checked.differ(|| {
                    format!(
                        "the store has {} rows of the fringe, and a walk of its pages makes {} \
                         for a fringe of {fringe} prefixes an end: the first that differ are \
                         the row {} of the store and the row {} of the walk",
                        kept.len(),
                        made.len(),
                        key(&kept),
                        key(&made)
                    )
                });
            }
        }
        Err(stop) => checked.differ(|| {
            format!("the walk that makes the fringe of the store's pages gave no answer: {stop}")
        }),
    }
    Ok(())
}
