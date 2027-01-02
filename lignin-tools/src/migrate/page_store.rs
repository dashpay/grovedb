//! The load of a migration into a store of pages
//! (`lignin migrate --trial-page-store`): the grove of the source given
//! to the builders of the new store's pages, and the store made of them.
//!
//! **No engine opens this store yet.** It is made so that the making, the
//! format and the checks can be held to whole states before the engine
//! reads them.
//!
//! # What is given to the builders
//!
//! The walk of the source streams ([`Walk::streamed`]): the nodes of a
//! Merk in the order of their keys, and a Merk that a node hosts before
//! that node, so that the bulk builder lays a hosted Merk out with its
//! host and holds no more than its budget (`v2-maker.md`, M3, M23).
//!
//! - **A node** is given with an identity from a counter that starts at
//!   one, and a subtree's generation is taken from the same counter. Its
//!   links, its feature and its hashes are those of Merk's record of it.
//! - **Its value hash** stays in its record unless the element is an item,
//!   a sum item or an item with a sum, bare or wrapped, and the hash the
//!   source holds is the one Merk makes of the value alone: then the
//!   record goes without it where it holds the value (the spine page's
//!   S10). A record of one of those three kinds whose hash is another is
//!   damage, and refuses the source by its path. Every other kind keeps
//!   the hash it has, and the run counts them by kind ([`Kept`]).
//!
//!   **Only those three kinds are held to the hash of their value,**
//!   because only their hash is made of their value alone, which is why
//!   only theirs is left out and made again by whoever reads the record.
//!   The hash of every other kind is made of more than its record holds:
//!   a tree's of its value and of the roots of the Merks it hosts, a
//!   reference's of the value hash of the element it ends at, which is in
//!   another record, and the hash of a tree that keeps flat records of
//!   the state of that structure. A load that is given one node at a
//!   time has nothing to hold such a hash to, so the record keeps the
//!   one the source has. The comparison behind the making makes a
//!   tree's hash again from the roots it read back, and takes a
//!   reference's, a flat tree's and that of bytes that are no element as
//!   their writer stated them, counted by kind (`page_check`).
//! - **What a node hosts** is what `hosted_by_element` says of its
//!   element, each subtree at its position: a Merk that the walk entered
//!   by what the builder ended for it, and a tree that keeps flat records,
//!   a Merk with no node and a subtree that holds no record as a Merk with
//!   no node. Each has a generation.
//!
//! # The rows of the flat tree
//!
//! They are given once the last Merk is, in the order of their keys:
//! column by column, and in a column prefix by prefix, read from the
//! source again. No record is held for them. What is held until then
//! ([`Named`]) is the prefix of each subtree that has a row, and of the
//! root Merk whether it has one or not, with its generation and what its
//! entry states, and of a Merk the keys of its records that no node
//! links, by which each is read again. The namespace of the pending-drop
//! records and the carried prefixes that no element leads to join them
//! when the last Merk was given.
//!
//! | The record of the source | Its row |
//! | --- | --- |
//! | a flat record of a tree that keeps those | data, under its key |
//! | a node record under the prefix of a Merk that its tree does not link | data, under its key, with Merk's record as the source holds it |
//! | an aux or a meta record of a subtree that the walk entered | aux or meta, under its key |
//! | the record of the root Merk's root key | roots, of the root Merk's own namespace, under its key |
//! | the record of any other root key, whatever lies under its prefix | roots, of the namespace of the pending-drop records, under the prefix of its subtree and then its key |
//! | a data, aux or meta record under a prefix that no element leads to, where the run carries those | data, aux or meta, under its key |
//!
//! **A root-key record lies where the engine keeps it**
//! (`engine.md`, "The root-key record of a subtree"): the root Merk's
//! in the root Merk's own subtree, and every other one outside its
//! subtree, in the roots keyspace of the namespace of the pending-drop
//! records, under the key that the engine gives it there
//! (`grovedb_merk::store::lignin::kept_root_key`). So it stays where its
//! tree is dropped or moved away, as on RocksDB, and it is carried
//! whatever stands under its prefix and whatever the run is told of the
//! records that no element leads to. That namespace stands in every
//! store, also where the source has no such record: the engine enters
//! it where it opens a database that has it not, with no host and no
//! tree type, for which a store of pages states a byte of its own
//! (`grovedb::engine::lignin::NO_TREE_TYPE`): zero is the type of a
//! normal tree.
//!
//! A subtree that has a row has an entry among the namespaces, and so
//! have the root Merk, whose entry names its root, and the namespace of
//! the pending-drop records. A prefix that no element leads to and
//! whose records the run carries has an entry of a namespace that no
//! element hosts, with no root. A data record of such a prefix is
//! carried as a node record that no node links, as today's store
//! carries it, and the entry says that its namespace holds such
//! records.
//!
//! # The fringe
//!
//! The rows of the fringe (`v2-flat-page.md`, 8.3) lie behind the
//! entries. They are made by the function that makes them for every
//! maker of a store (`lignin_tree::fringe::Fringe`), which is told each
//! subtree once, with the generations of the subtrees above it, from
//! the top down, and the lines that hold a record of it: a Merk with no
//! row of its own where the walk leaves it, on the data line where it
//! has a node, and every other subtree with its rows, on the lines of
//! the columns that hold one. A prefix that no element leads to has no
//! subtree above it. Each end keeps as many prefixes as the run is told
//! ([`feed`]).
//!
//! The store holds no mark and no drop record: a source with a pending
//! drop is refused before anything is written.
//!
//! # The look
//!
//! Before anything is written the same load is made into nothing
//! ([`Dry`]): every refusal of the builders and of the load itself is
//! met there, and the run knows how many pages the store takes.

use std::collections::BTreeMap;

use grovedb::{
    engine::lignin::{hosted_by_element, HostedSubtree, NO_TREE_TYPE},
    Element,
};
use grovedb_merk::{
    ed::Encode,
    element::tree_type::ElementTreeTypeExtensions,
    store::lignin::kept_root_key,
    tree::{value_hash, TreeNode},
};
use grovedb_path::SubtreePath;
use grovedb_storage::{flat::pending_prefix_drops_namespace, prefix::build_prefix};
use grovedb_version::version::GroveVersion;
use lignin_format::v2::{
    flat,
    rows::{Column, Columns, NamespaceEntry, Unhosted},
    spine::Heights,
    Counter, Generation, Identity, Image, PageNumber, Place,
};
use lignin_store::v2::{Error as StoreError, Load, Places};
use lignin_tree::{
    fringe::{Fringe, OnLines},
    maker::{
        Built, Bulk, BulkParams, BulkReport, FlatBulk, FlatCounts, HostedIn, HostingIn, LinkIn,
        MakeError, MerkId, MerkIn, NodeIn, Placed,
    },
};

use super::{
    beside::{Held, Orphan},
    grove::decode,
    source::{Keyspace, Prefix, Source},
    walk::{
        short_key, Chunk, Found, Frame, MerkHeld, Place as At, Side, Stream, Visit, Walk, ROOT,
        ROOT_KEY,
    },
};
use crate::{hex, ToolError};

/// How full the pages of the flat tree are made, in percent.
const FLAT_FILL: u8 = 90;

/// How many faults of a source a look names.
const NAMED: usize = 100;

/// The one byte that the entry of a carried prefix which no element
/// leads to states for the type of its tree: the type that the features
/// of its nodes name, and no tree type where it holds no data record,
/// since nothing in the source says what tree stood there.
pub(crate) fn carried_tree_type(orphan: &Orphan) -> u8 {
    match orphan.held {
        Held::Nodes(tree_type) => tree_type.discriminant(),
        _ => NO_TREE_TYPE,
    }
}

fn refused(what: impl Into<String>) -> ToolError {
    ToolError::Migrate(what.into())
}

/// The error of a builder, as the tool's: one of the store keeps its
/// cause, so that a full device is known as that.
fn made(error: MakeError) -> ToolError {
    match error {
        MakeError::Store(error) => ToolError::PageStore(error),
        other => refused(format!(
            "the builder of the pages refused what the source holds: {other}"
        )),
    }
}

/// The columns of records with the keyspace of the source that each
/// holds, in the order of their codes.
pub(crate) const COLUMNS: [(Column, Keyspace); 4] = [
    (Column::Data, Keyspace::Data),
    (Column::Aux, Keyspace::Aux),
    (Column::Roots, Keyspace::Roots),
    (Column::Meta, Keyspace::Meta),
];

/// A load into nothing: it gives numbers and places as a making does, and
/// keeps no image.
#[derive(Debug, Default)]
pub(crate) struct Dry {
    numbers: u32,
    file: u8,
    index: u32,
    /// The pages that were written.
    pub(crate) pages: u64,
}

impl Places for Dry {
    fn number(&mut self) -> Result<PageNumber, StoreError> {
        self.numbers = self.numbers.checked_add(1).ok_or(StoreError::NoNumber)?;
        PageNumber::new(self.numbers).ok_or(StoreError::NoNumber)
    }

    fn place(&mut self) -> Result<Place, StoreError> {
        if self.file == 0 {
            self.file = 1;
        }
        loop {
            self.index = self.index.checked_add(1).ok_or(StoreError::NoPlace)?;
            if let Some(place) = Place::new(self.file, self.index) {
                return Ok(place);
            }
            // The file is full: the next one begins.
            self.file = self.file.checked_add(1).ok_or(StoreError::NoPlace)?;
            self.index = 0;
        }
    }
}

impl Load for Dry {
    fn write(&mut self, _: PageNumber, _: Place, _: &Image) -> Result<(), StoreError> {
        self.pages += 1;
        Ok(())
    }
}

/// The nodes that keep their value hash in their record, by what their
/// value is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Kept {
    /// Trees whose data is a Merk: the hash is made of the value and of
    /// the roots of the Merks the tree hosts.
    pub(crate) trees: u64,
    /// Trees that keep flat records: the hash is made of the state of
    /// that structure.
    pub(crate) flat_trees: u64,
    /// References: the hash is made of the element the reference ends
    /// at.
    pub(crate) references: u64,
    /// Every other element that is no item, sum item or item with a sum.
    pub(crate) other_elements: u64,
    /// Values that are the bytes of no element.
    pub(crate) no_element: u64,
    /// Items, sum items and items with a sum whose value lies outside
    /// its record: a record goes without the hash only where it holds
    /// the value.
    pub(crate) outside: u64,
}

impl Kept {
    /// All of them.
    pub(crate) fn all(&self) -> u64 {
        self.trees
            + self.flat_trees
            + self.references
            + self.other_elements
            + self.no_element
            + self.outside
    }
}

/// What a load gave the builders.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Loaded {
    /// The subtrees the walk entered.
    pub(crate) subtrees: u64,
    /// The Merks among them that have a node.
    pub(crate) merks: u64,
    /// The nodes.
    pub(crate) nodes: u64,
    /// The bytes of the keys and of the values of the nodes.
    pub(crate) node_bytes: u64,
    /// The records that go without their value hash.
    pub(crate) hash_left_out: u64,
    /// The records that keep it.
    pub(crate) kept: Kept,
    /// The node records that no tree links.
    pub(crate) unlinked: u64,
    /// The rows of the flat tree, by column: data, aux, roots, meta.
    pub(crate) rows: [u64; 4],
    /// The bytes of the keys and values of those rows, without the names
    /// of their subtrees.
    pub(crate) row_bytes: u64,
    /// The entries among the namespaces.
    pub(crate) namespaces: u64,
    /// The rows of the fringe: the bound of each end of each line, and
    /// the prefixes that the ends keep.
    pub(crate) fringe_rows: u64,
    /// The records of root keys that are kept in the namespace of the
    /// pending-drop records: every one but the root Merk's.
    pub(crate) kept_root_keys: u64,
    /// The prefixes that no element leads to whose records are carried.
    pub(crate) beside: u64,
    /// What the bulk builder did.
    pub(crate) bulk: BulkReport,
    /// What the builder of the flat tree did.
    pub(crate) flat: FlatCounts,
}

/// What a load made: what the store's first base is given, and what was
/// counted.
#[derive(Debug, Clone)]
pub(crate) struct Fed {
    /// The identity counter: the last identity or generation given.
    pub(crate) counter: Counter,
    /// The root of the flat tree.
    pub(crate) flat_root: Option<PageNumber>,
    /// What was given.
    pub(crate) loaded: Loaded,
    /// What refuses the source: each in words. A load into a store ends
    /// at the first; a look names up to [`NAMED`].
    pub(crate) faults: Vec<String>,
}

/// What is kept of a subtree for its rows of the flat tree and its entry.
#[derive(Debug, Clone)]
struct Named {
    generation: Generation,
    /// The type of its tree, as the one byte its writer gives it.
    tree_type: u8,
    /// Whether an element hosts it.
    hosted: bool,
    /// What is carried of its data keyspace.
    data: Data,
    /// Where the root of its Merk went, for the root Merk.
    root: Option<Placed>,
    /// The generations of the subtrees above it, from the top down.
    above: Vec<Generation>,
    /// Whether its Merk has a node.
    has_node: bool,
}

/// What is carried of the data keyspace of a prefix, beside the nodes of
/// its Merk.
#[derive(Debug, Clone)]
enum Data {
    /// The node records that the tree of its Merk does not link: these
    /// keys, in their order.
    Unlinked(Vec<Vec<u8>>),
    /// Every record: the flat records of a tree that keeps those.
    Flat,
    /// Every record, as node records that no node links, with the aux
    /// and the meta records: a prefix that no element leads to, which
    /// the run carries.
    Beside,
    /// None, and no aux or meta record: the namespace of the
    /// pending-drop records, whose roots keyspace keeps the root-key
    /// records of the grove's subtrees.
    Kept,
}

/// A subtree that is entered and not left.
#[derive(Debug)]
struct Open {
    generation: Generation,
    tree_type: u8,
    /// The Merk in the builder, or `None` for a tree that keeps flat
    /// records.
    merk: Option<MerkId>,
    nodes: u64,
    unlinked: Vec<Vec<u8>>,
    /// Whether the data keyspace holds a flat record.
    flat_records: bool,
}

/// A link of Merk's record, in the bytes Merk writes each part with.
struct LinkParts {
    key_len: u8,
    hash: [u8; 32],
    heights: Heights,
    aggregate: Vec<u8>,
}

/// The parts of the link of `tree` on one side: a link is the child's
/// key behind its length, the child's hash, two heights and the
/// aggregate.
fn link_parts(tree: &TreeNode, left: bool) -> Result<Option<LinkParts>, String> {
    let Some(link) = tree.link(left) else {
        return Ok(None);
    };
    let bytes = link.encode().map_err(|error| error.to_string())?;
    let cut = || "a link that ends before its fields".to_owned();
    let key_len = *bytes.first().ok_or_else(cut)?;
    let rest = bytes.get(1 + usize::from(key_len)..).ok_or_else(cut)?;
    let (hash, rest) = rest.split_first_chunk::<32>().ok_or_else(cut)?;
    let (heights, aggregate) = rest.split_first_chunk::<2>().ok_or_else(cut)?;
    Ok(Some(LinkParts {
        key_len,
        hash: *hash,
        heights: Heights {
            left: heights[0],
            right: heights[1],
        },
        aggregate: aggregate.to_vec(),
    }))
}

fn link_in(parts: &Option<LinkParts>) -> Option<LinkIn<'_>> {
    parts.as_ref().map(|parts| LinkIn {
        key_len: parts.key_len,
        heights: parts.heights,
        hash: &parts.hash,
        aggregate: &parts.aggregate,
    })
}

/// The visitor of a load: it gives each node to the bulk builder, and
/// keeps which subtrees have rows.
struct PageLoad<'a, L: Load> {
    source: &'a Source,
    side: &'a Side,
    load: &'a mut L,
    bulk: Bulk,
    /// Whether the load goes on past a fault of the source, to name the
    /// next: a look does.
    looks: bool,
    /// The last identity or generation given.
    given: u64,
    /// The subtrees that are entered and not left, the innermost last.
    open: Vec<Open>,
    /// The subtrees that were left and whose host was not given yet.
    left: BTreeMap<Prefix, HostedIn>,
    /// The root Merk, ended.
    base: Option<Built>,
    named: BTreeMap<Prefix, Named>,
    /// The fringe of the store. A subtree that has no row of its own is
    /// said to it where the walk leaves it, and every other with its
    /// rows.
    fringe: Fringe,
    loaded: Loaded,
    faults: Vec<String>,
}

impl<L: Load> PageLoad<'_, L> {
    fn take(&mut self) -> Result<u64, ToolError> {
        self.given += 1;
        match Identity::new(self.given) {
            Some(_) => Ok(self.given),
            None => Err(refused(
                "the source holds more nodes and subtrees than a store of pages has identities",
            )),
        }
    }

    fn generation(&mut self) -> Result<Generation, ToolError> {
        let raw = self.take()?;
        Generation::new(raw).ok_or_else(|| {
            refused(
                "the source holds more nodes and subtrees than a store of pages has generations",
            )
        })
    }

    /// A fault of the source: a load into a store ends with it, and a
    /// look names it and goes on.
    fn fault(&mut self, what: String) -> Result<(), ToolError> {
        if !self.looks {
            return Err(refused(format!(
                "the source {}: {what}",
                self.source.dir().display()
            )));
        }
        if self.faults.len() < NAMED {
            self.faults.push(what);
        }
        Ok(())
    }

    /// The refusal of a source that is not what the survey read.
    fn changed(&self, place: &At, what: impl std::fmt::Display) -> ToolError {
        refused(format!(
            "the source {}: {} is not what the survey of this run read ({what}): something \
             wrote the source",
            self.source.dir().display(),
            place.named()
        ))
    }

    /// What a host is given of a subtree that the walk did not enter: it
    /// holds no record of its own.
    fn not_entered(&mut self, below: &HostedSubtree) -> Result<HostedIn, ToolError> {
        let generation = self.generation()?;
        let tree_type = below.tree_type.discriminant();
        Ok(HostedIn {
            tree_type,
            generation,
            unlinked: false,
            merk: MerkIn::Empty,
        })
    }

    /// Counts a node that keeps its value hash, by what its value is.
    fn keeps(&mut self, element: Option<&Element>) {
        let kept = &mut self.loaded.kept;
        let counted = match element {
            None => &mut kept.no_element,
            Some(element) => match element.tree_type() {
                Some(tree) if tree.uses_non_merk_data_storage() => &mut kept.flat_trees,
                Some(_) => &mut kept.trees,
                None if element.is_reference() => &mut kept.references,
                None => &mut kept.other_elements,
            },
        };
        *counted += 1;
    }
}

impl<L: Load> Visit for PageLoad<'_, L> {
    fn takes_records(&self) -> bool {
        false
    }

    fn enter(&mut self, place: &At, _: &[Frame]) -> Result<(), ToolError> {
        let generation = self.generation()?;
        let merk = place.rooted.as_ref().map(|_| self.bulk.begin());
        self.open.push(Open {
            generation,
            tree_type: place.tree_type.discriminant(),
            merk,
            nodes: 0,
            unlinked: Vec::new(),
            flat_records: false,
        });
        self.loaded.subtrees += 1;
        Ok(())
    }

    fn found(&mut self, place: &At, found: &Found) -> Result<(), ToolError> {
        if let Some(fault) = found.faults.first() {
            return Err(self.changed(place, fault));
        }
        let open = self
            .open
            .last_mut()
            .expect("a subtree is found after it is entered");
        open.flat_records = found.flat.records > 0;
        Ok(())
    }

    fn records(&mut self, _: &At, _: Keyspace, _: Chunk, _: &[Frame]) -> Result<(), ToolError> {
        Ok(())
    }

    fn merk(&mut self, _: &At, _: MerkHeld) -> Result<(), ToolError> {
        Ok(())
    }

    fn leave(&mut self, place: &At, _: &[Frame]) -> Result<(), ToolError> {
        let open = self
            .open
            .pop()
            .expect("a subtree is left after it is entered");
        let has_unlinked = !open.unlinked.is_empty();
        let merk = match open.merk {
            None => MerkIn::Empty,
            Some(id) => {
                let built = self.bulk.end(self.load, id).map_err(made)?;
                self.loaded.merks += u64::from(open.nodes > 0);
                match (&place.host, open.nodes) {
                    (None, _) => {
                        self.base = Some(built);
                        MerkIn::Empty
                    }
                    // A Merk with no node is placed nowhere.
                    (Some(_), 0) => {
                        self.bulk.place(self.load, built).map_err(made)?;
                        MerkIn::Empty
                    }
                    (Some(_), _) => MerkIn::Built(built),
                }
            }
        };
        let hosted = place.host.is_some();
        let has_rows = open.flat_records || has_unlinked || self.side.holds(&place.prefix);
        // The subtrees that are still entered are those above this one.
        let above: Vec<Generation> = self.open.iter().map(|open| open.generation).collect();
        let has_node = open.nodes > 0;
        if has_rows || !hosted {
            let before = self.named.insert(
                place.prefix,
                Named {
                    generation: open.generation,
                    tree_type: open.tree_type,
                    hosted,
                    data: match open.merk {
                        None => Data::Flat,
                        Some(_) => Data::Unlinked(open.unlinked),
                    },
                    root: None,
                    above,
                    has_node,
                },
            );
            if before.is_some() {
                self.fault(format!(
                    "two elements lead to the prefix {} ({})",
                    hex(&place.prefix),
                    place.named()
                ))?;
            }
        } else {
            // No row says which lines this subtree is on: its nodes are
            // all that it has.
            let on = OnLines::of(Columns::NONE, has_node);
            self.fringe.see(&place.prefix, &above, on);
        }
        if hosted {
            let walked = HostedIn {
                tree_type: open.tree_type,
                generation: open.generation,
                unlinked: has_unlinked,
                merk,
            };
            if self.left.insert(place.prefix, walked).is_some() {
                self.fault(format!(
                    "two elements lead to the prefix {} ({})",
                    hex(&place.prefix),
                    place.named()
                ))?;
            }
        }
        Ok(())
    }
}

impl<L: Load> Stream for PageLoad<'_, L> {
    fn node(&mut self, place: &At, key: &[u8], record: &[u8]) -> Result<(), ToolError> {
        let tree = decode(key, record).map_err(|error| self.changed(place, error))?;
        let value = tree.value_as_slice();
        let element = Element::deserialize(value, GroveVersion::latest()).ok();
        // What the element hosts: each subtree was left before this node.
        let mut hosted = Vec::new();
        let is_tree = (element.as_ref()).is_some_and(|element| element.tree_type().is_some());
        if is_tree {
            let mut path = place.path.clone();
            path.push(key.to_vec());
            let own = build_prefix(SubtreePath::from(path.as_slice())).value;
            let below = hosted_by_element(value, own).map_err(|error| {
                refused(format!(
                    "the element under the key {} of {}: {error}",
                    hex(key),
                    place.named()
                ))
            })?;
            for below in &below {
                let walked = match self.left.remove(&below.prefix) {
                    Some(walked) => walked,
                    None => self.not_entered(below)?,
                };
                hosted.push(walked);
            }
        }
        let of_the_kinds = element.as_ref().is_some_and(|element| {
            matches!(
                element.underlying(),
                Element::Item(..) | Element::SumItem(..) | Element::ItemWithSumItem(..)
            )
        });
        let hash_made = of_the_kinds && value_hash(value).unwrap() == *tree.value_hash();
        let in_record = value.len() <= lignin_format::v2::spine::INLINE_VALUE_MAX;
        if of_the_kinds && !hash_made {
            self.fault(format!(
                "{} key {}: the element is an item, a sum item or an item with a sum, and the \
                 value hash its record holds is not the hash of its value: the record is \
                 damaged",
                place.named(),
                hex(key)
            ))?;
        }
        match (of_the_kinds, hash_made && in_record) {
            (true, true) => self.loaded.hash_left_out += 1,
            (true, false) => self.loaded.kept.outside += u64::from(hash_made),
            (false, _) => self.keeps(element.as_ref()),
        }
        let (left, right) = (
            link_parts(&tree, true).map_err(|error| self.changed(place, error))?,
            link_parts(&tree, false).map_err(|error| self.changed(place, error))?,
        );
        let feature = (tree.feature_type().encode()).map_err(|error| self.changed(place, error))?;
        let identity = self.take()?;
        let identity = Identity::new(identity).expect("the counter gives identities");
        let open = self
            .open
            .last_mut()
            .expect("a node is of a Merk that is entered");
        let merk = open.merk.expect("a node is of a Merk");
        open.nodes += 1;
        self.loaded.nodes += 1;
        self.loaded.node_bytes += (key.len() + value.len()) as u64;
        let node = NodeIn {
            identity,
            key,
            feature: &feature,
            value,
            kind: [
                value.first().copied().unwrap_or(0),
                value.get(1).copied().unwrap_or(0),
            ],
            value_hash: tree.value_hash(),
            value_hash_made: hash_made,
            left: link_in(&left),
            right: link_in(&right),
            hosting: match hosted.is_empty() {
                true => HostingIn::Nothing,
                false => HostingIn::Merks(&hosted),
            },
        };
        self.bulk.push(self.load, merk, &node).map_err(made)
    }

    fn unlinked(&mut self, _: &At, key: &[u8], _: &[u8]) -> Result<(), ToolError> {
        let open = self
            .open
            .last_mut()
            .expect("a record is of a Merk that is entered");
        open.unlinked.push(key.to_vec());
        self.loaded.unlinked += 1;
        Ok(())
    }
}

/// Gives the rows of `named` to the builder of the flat tree, in the
/// order of their keys, and says where its root went. Each of `named` is
/// said to `fringe` with the columns that hold a row of it, and the rows
/// of the fringe are given last.
fn rows<L: Load>(
    source: &Source,
    named: &BTreeMap<Prefix, Named>,
    fringe: &mut Fringe,
    load: &mut L,
    loaded: &mut Loaded,
) -> Result<Option<PageNumber>, ToolError> {
    let mut flat_bulk = FlatBulk::new(FLAT_FILL);
    // The columns of each prefix that hold a row.
    let mut columns: BTreeMap<Prefix, Columns> = BTreeMap::new();
    let mut name = Vec::new();
    for (at, (column, keyspace)) in COLUMNS.into_iter().enumerate() {
        for (prefix, subtree) in named {
            let head = flat::name_head(column.code(), prefix, subtree.generation);
            let mut given = 0u64;
            let mut row = |key: &[u8], value: &[u8]| -> Result<(), ToolError> {
                name.clear();
                name.extend_from_slice(&head);
                name.extend_from_slice(key);
                if name.len() > flat::MAX_KEY {
                    return Err(refused(format!(
                        "the source {}: the {} record under the key {} of the prefix {} has a \
                         key of {} bytes, and a row of a store of pages holds one of {} at most",
                        source.dir().display(),
                        keyspace.name(),
                        hex(key),
                        hex(prefix),
                        key.len(),
                        flat::MAX_KEY - flat::NAME_HEAD
                    )));
                }
                flat_bulk.push(load, &name, value).map_err(made)?;
                given += 1;
                loaded.row_bytes += (key.len() + value.len()) as u64;
                Ok(())
            };
            match (keyspace, &subtree.data) {
                // Every root-key record but the root Merk's, in the
                // order of the keys that the engine keeps them under.
                // The namespace's own is under its key alone.
                (Keyspace::Roots, Data::Kept) => {
                    let mut own = source.get(Keyspace::Roots, prefix, ROOT_KEY)?;
                    let mut records = source.records(Keyspace::Roots);
                    while let Some((stored, value)) = records.current()? {
                        let Some((of, key)) = stored.split_first_chunk::<32>() else {
                            return Err(short_key(source, Keyspace::Roots, stored));
                        };
                        if key == ROOT_KEY && *of != ROOT && of != prefix {
                            let kept = kept_root_key(of);
                            if let Some(own) = own.take_if(|_| ROOT_KEY < kept.as_slice()) {
                                row(ROOT_KEY, &own)?;
                            }
                            row(&kept, value)?;
                        }
                        records.next();
                    }
                    if let Some(own) = own {
                        row(ROOT_KEY, &own)?;
                    }
                }
                (Keyspace::Roots, _) if *prefix == ROOT => {
                    if let Some(root_key) = source.get(Keyspace::Roots, prefix, ROOT_KEY)? {
                        row(ROOT_KEY, &root_key)?;
                    }
                }
                // No other namespace keeps a root-key record, and the
                // namespace of the pending-drop records is carried
                // nothing else of: a source that holds a record there
                // is refused.
                (Keyspace::Roots, _) | (_, Data::Kept) => {}
                // Of a Merk's data keyspace the records that its tree
                // does not link.
                (Keyspace::Data, Data::Unlinked(unlinked)) => {
                    for key in unlinked {
                        let record = source.get(Keyspace::Data, prefix, key)?.ok_or_else(|| {
                            refused(format!(
                                "the source {}: the record under the key {} of the prefix {} is \
                                 gone since this run read it: something wrote the source",
                                source.dir().display(),
                                hex(key),
                                hex(prefix)
                            ))
                        })?;
                        row(key, &record)?;
                    }
                }
                _ => source.subtree(keyspace, prefix, &mut row)?,
            }
            if given > 0 {
                let has = columns.entry(*prefix).or_insert(Columns::NONE);
                *has = has.with(column).unwrap_or(*has);
                loaded.rows[at] += given;
            }
        }
    }
    // The entries of the namespaces.
    let mut value = Vec::new();
    for (prefix, subtree) in named {
        let columns = columns.get(prefix).copied().unwrap_or(Columns::NONE);
        fringe.see(
            prefix,
            &subtree.above,
            OnLines::of(columns, subtree.has_node),
        );
        let unhosted = (!subtree.hosted).then(|| {
            let placed = subtree.root.unwrap_or(Placed {
                root: None,
                own_value_pages: false,
            });
            Unhosted {
                root: placed.root,
                own_value_pages: placed.own_value_pages,
            }
        });
        // A subtree that an element hosts and that has no row has no
        // entry.
        if columns.is_empty() && unhosted.is_none() {
            continue;
        }
        let entry = NamespaceEntry {
            tree_type: subtree.tree_type,
            columns,
            unlinked: match &subtree.data {
                Data::Unlinked(unlinked) => !unlinked.is_empty(),
                Data::Beside => columns.has(Column::Data),
                Data::Flat | Data::Kept => false,
            },
            unhosted,
        };
        value.clear();
        entry.write(&mut value).map_err(|fault| {
            refused(format!(
                "the entry of the namespace {} is none of a store of pages: {fault:?}",
                hex(prefix)
            ))
        })?;
        let name = flat::name_head(Column::Namespaces.code(), prefix, subtree.generation);
        flat_bulk.push(load, &name, &value).map_err(made)?;
        loaded.namespaces += 1;
    }
    // The rows of the fringe lie behind the entries.
    for (key, value) in fringe.rows() {
        flat_bulk.push(load, &key, &value).map_err(made)?;
        loaded.fringe_rows += 1;
    }
    let (flat_root, counts) = flat_bulk.finish(load).map_err(made)?;
    loaded.flat = counts;
    Ok(flat_root)
}

/// Gives the grove of `source` to the builders, whose pages go to `load`.
/// `beside` are the prefixes that no element leads to whose records are
/// carried, each with the type of the tree its entry states. `looks`
/// says that a fault of the source does not end the load: it is named,
/// and the load goes on to name the next. Each end of the store's fringe
/// keeps `fringe_length` prefixes.
pub(crate) fn feed<L: Load>(
    source: &Source,
    side: &Side,
    beside: &[(Prefix, u8)],
    load: &mut L,
    params: BulkParams,
    looks: bool,
    fringe_length: usize,
) -> Result<Fed, ToolError> {
    let visitor = PageLoad {
        source,
        side,
        load,
        bulk: Bulk::new(params),
        looks,
        given: 0,
        open: Vec::new(),
        left: BTreeMap::new(),
        base: None,
        named: BTreeMap::new(),
        fringe: Fringe::new(fringe_length),
        loaded: Loaded::default(),
        faults: Vec::new(),
    };
    let visitor = Walk::new(source, side, visitor, false).streamed()?;
    let PageLoad {
        load,
        mut bulk,
        mut given,
        base,
        mut named,
        mut fringe,
        mut loaded,
        mut faults,
        ..
    } = visitor;
    let base = base.ok_or_else(|| refused("the walk of the source gave no root Merk"))?;
    let root = bulk.place(load, base).map_err(made)?;
    loaded.bulk = bulk.finish(load).map_err(made)?;
    match named.get_mut(&ROOT) {
        Some(base) => base.root = Some(root),
        None => return Err(refused("the walk of the source left no root Merk")),
    }
    // The namespace of the pending-drop records, which every grove
    // has, and what lies under a prefix that no element leads to, where
    // the run carries it.
    let namespace = (*pending_prefix_drops_namespace(), NO_TREE_TYPE, Data::Kept);
    let carried = beside
        .iter()
        .map(|(prefix, tree_type)| (*prefix, *tree_type, Data::Beside));
    for (prefix, tree_type, data) in carried.chain([namespace]) {
        if named.contains_key(&prefix) {
            // The walk came to the prefix: it is none that nothing leads
            // to.
            let what = format!(
                "the survey found that no element leads to the prefix {}, and the walk came to \
                 it: something wrote the source",
                hex(&prefix)
            );
            match looks {
                true => faults.push(what),
                false => return Err(refused(what)),
            }
            continue;
        }
        loaded.beside += u64::from(matches!(data, Data::Beside));
        given += 1;
        let generation = Identity::new(given).and_then(|_| Generation::new(given));
        let generation = generation.ok_or_else(|| {
            refused(
                "the source holds more nodes and subtrees than a store of pages has generations",
            )
        })?;
        named.insert(
            prefix,
            Named {
                generation,
                tree_type,
                hosted: false,
                data,
                root: None,
                above: Vec::new(),
                has_node: false,
            },
        );
    }
    let flat_root = rows(source, &named, &mut fringe, load, &mut loaded)?;
    // The root Merk's record is the one root key that is not kept in
    // the namespace.
    let own = source.get(Keyspace::Roots, &ROOT, ROOT_KEY)?;
    loaded.kept_root_keys = loaded.rows[2] - u64::from(own.is_some());
    Ok(Fed {
        counter: Identity::new(given).map_or(Counter::NONE, Counter::at),
        flat_root,
        loaded,
        faults,
    })
}
