//! The change set of a Merk on LigninDB, and the batch of one operation.

use std::{
    collections::{btree_map::Entry, BTreeMap, BTreeSet, HashMap, HashSet},
    fmt,
    sync::{Mutex, MutexGuard, PoisonError},
};

use grovedb_costs::{
    storage_cost::key_value_cost::KeyValueStorageCost, ChildrenSizesWithIsSumTree, CostResult,
    CostsExt, OperationCost,
};
use grovedb_storage::Error as StorageError;
use lignin_format::tree_page::{HashField, Side};
use lignin_tree::node::NodeHandle;
use lignindb::{
    batch::{Resolved, StagedBatch, Written as Staged},
    txn::{
        Batch, Column, HostNode, HostPut, Hosted, MerkWrite, NodePut, RecordWrite, RootPut,
        Subtree, SubtreeWrite, TxnError, Unit, ValuePut,
    },
};

use super::{
    access::{
        column, fault, kept_key, link_of, own_key, Access, BatchPart, HeldBeside, KeptValue,
        LigninEntryRefused, LinkWrite, Location, MerkChange, NodeKey, NodeWrite, Prefix,
        RecordChange, RootWrite, SubtreeChange, ValueWrite, Write, Written,
    },
    feature::{encode_aggregate, encode_feature},
    hash::{held_link, stale_hashes, HeldLink},
    record_len, refused, LigninHost, LigninSubtree, LigninView, Loose, RootLeftBehind, MODEL,
};
use crate::{
    cost_model::{self, BatchCharge, ImmediateBatchCharge, Keyspace, StagedPut},
    merk::defaults::ROOT_KEY_KEY,
    store::{NodeChange, NodeChangeSet, NodeWriteCost},
    tree::{TreeNode, NULL_HASH},
    Error, Link,
};

/// What the store keeps of a node between `prepare_node` and `put_node`:
/// its feature, its hashes and its links as they are written, which of the
/// hashes are left to the engine, the value only where it was written, a
/// copy of its key that `put_node` replaces with the key of the record,
/// and the record length its put is charged by (`cost-model.md` N1). Of a
/// node that cannot be written, what is kept is why: it has no record
/// length, or its aggregates do not add up.
#[derive(Debug)]
pub struct PreparedNode(Result<(NodeWrite, usize), Error>);

/// A link as it is written, with what Merk holds of it. A hash that Merk
/// does not hold is left to the engine: the bytes written for it are no
/// hash (`store::lignin::hash`).
fn link_write(link: &Link) -> Result<(LinkWrite, HeldLink), Error> {
    let held = held_link(link)?;
    let write = LinkWrite {
        key: NodeKey::new(link.key()),
        hash: held.hash.unwrap_or(NULL_HASH),
        heights: held.heights,
        aggregate: encode_aggregate(&held.aggregate),
    };
    Ok((write, held))
}

fn prepare(node: &TreeNode, change: NodeChange, holds: bool) -> Result<(NodeWrite, usize), Error> {
    use ed::Encode;

    let stale = stale_hashes(node);
    // A node with no modified link is measured first, so one that has no
    // record length is not taken apart.
    let encoded_len = match stale.is_empty() {
        true => Some(cost_model::node_record_len(MODEL, node)?),
        false => None,
    };
    let left = node.link(true).map(link_write).transpose()?;
    let right = node.link(false).map(link_write).transpose()?;
    let record_len = match encoded_len {
        Some(record_len) => record_len,
        // Merk has no record of a node with a modified link. Its length is
        // that of the record it has once the hash of the link is made,
        // which is made of its parts (`cost-model.md` N1).
        None => {
            let link_len = |link: &Option<(LinkWrite, HeldLink)>| {
                let len = (link.as_ref()).map(|(link, held)| held.record_len(link.key.len()));
                len.transpose()
            };
            let feature = node.feature_type().encoding_length();
            MODEL.node_record_len(
                node.value_as_slice().len(),
                feature.map_err(Error::EdError)?,
                link_len(&left)?,
                link_len(&right)?,
            )
        }
    };
    Ok((
        NodeWrite {
            key: NodeKey::new(node.key()),
            feature: encode_feature(&node.feature_type()),
            value_hash: *node.value_hash(),
            kv_hash: *node.kv_hash(),
            left: left.map(|(link, _)| link),
            right: right.map(|(link, _)| link),
            value: match change {
                NodeChange::ValueWritten => ValueWrite::Stated(node.value_as_slice().to_vec()),
                NodeChange::StructureChanged | NodeChange::HashOnly => ValueWrite::Kept,
            },
            stale,
            hint: None,
            read: None,
            hosted: None,
            // A node that Merk holds without its value has none to keep
            // here.
            held: match change {
                NodeChange::StructureChanged | NodeChange::HashOnly
                    if holds && !node.value_absent() =>
                {
                    Some(node.value_as_slice().into())
                }
                _ => None,
            },
            read_at: None,
            made: false,
        },
        record_len,
    ))
}

/// The sizes the cost rules take with a put of a node that is charged when
/// its batch is applied.
struct PutSizes {
    record_len: usize,
    children: ChildrenSizesWithIsSumTree,
    cost: Option<KeyValueStorageCost>,
}

/// A write of a record that is no node, with the writer's cost.
#[derive(Debug)]
struct RecordOp {
    change: RecordChange,
    cost: Option<KeyValueStorageCost>,
}

/// The changes of one commit to one Merk on LigninDB.
///
/// It holds each written node as the parts a cell has, and the value of a
/// node only where Merk wrote it (`NodeChange::ValueWritten`). Nothing is
/// placed and nothing is charged for a staged write before the change set
/// is applied: on an immediate handle when it is committed, and otherwise
/// with the batch of its operation ([`LigninBatch`]).
pub struct LigninChangeSet {
    subtree: LigninSubtree,
    nodes: Vec<(NodeWrite, PutSizes)>,
    removed: Vec<(Vec<u8>, Option<KeyValueStorageCost>)>,
    root: RootWrite,
    /// Whether the change set is the whole Merk
    /// ([`NodeChangeSet::state_whole_merk`]).
    whole: bool,
    records: Vec<RecordOp>,
    /// The charge of an immediate handle's change set, to which each change
    /// is added as it is made.
    immediate: Option<ImmediateBatchCharge>,
    /// The keys of the written nodes that take the place of the element
    /// of a tree ([`Self::note_trees`]).
    over_trees: Vec<Vec<u8>>,
    /// The keys the handle of the change set knows to hold an unlinked
    /// record, where a handle made it to take the nodes of a commit.
    loose: Option<Loose>,
    /// Where the handle first read each node that the change set puts or
    /// removes and that it had loaded with the element of a tree as its
    /// value ([`Self::note_trees`]).
    tree_reads: Vec<(Vec<u8>, Location)>,
    /// The subtree that the handle of the change set keeps its root-key
    /// record under, where it keeps it outside its own.
    root_keys: Option<Prefix>,
    /// Whether the change set holds the value of each node that keeps
    /// its value ([`Self::holding_values`]).
    holds: bool,
}

impl fmt::Debug for LigninChangeSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LigninChangeSet")
            .field("subtree", &self.subtree)
            .field("nodes", &self.nodes.len())
            .field("removed", &self.removed.len())
            .field("root", &self.root)
            .field("whole", &self.whole)
            .field("records", &self.records)
            .finish_non_exhaustive()
    }
}

/// The nodes a change set is given room for with its first.
const FIRST_NODES: usize = 48;

fn stored_key_len(key: &[u8]) -> usize {
    MODEL.stored_key_len(key.len())
}

impl LigninChangeSet {
    pub(super) fn new(subtree: LigninSubtree, immediate: bool) -> Self {
        Self {
            subtree,
            nodes: Vec::new(),
            removed: Vec::new(),
            root: RootWrite::Keep,
            whole: false,
            records: Vec::new(),
            immediate: immediate.then(|| MODEL.immediate_batch()),
            over_trees: Vec::new(),
            loose: None,
            tree_reads: Vec::new(),
            root_keys: None,
            holds: false,
        }
    }

    /// The change set, whose root-key record is kept under the subtree
    /// `home`, if its handle keeps it outside its own.
    pub(super) fn keeping_root_keys_in(mut self, home: Option<Prefix>) -> Self {
        self.root_keys = home;
        self
    }

    /// The change set, which with `holds` keeps the value of each node
    /// that Merk writes with its value kept, as Merk holds it: for a
    /// transaction that holds a waiting batch to a stamp
    /// ([`Access::stamp`]).
    pub(super) const fn holding_values(mut self, holds: bool) -> Self {
        self.holds = holds;
        self
    }

    /// A change set of one record that is no node, written or removed
    /// with no cost of the writer's, through a handle that keeps its
    /// root-key record under `home`, if it keeps it outside its subtree.
    pub(super) fn of_record_of(
        subtree: LigninSubtree,
        home: Option<Prefix>,
        keyspace: Keyspace,
        key: &[u8],
        value: Option<&[u8]>,
    ) -> Self {
        let mut change_set = Self::new(subtree, false).keeping_root_keys_in(home);
        change_set.record(keyspace, key, value, None);
        change_set
    }

    /// The change set, which prepares its nodes by what its handle knows
    /// of their keys: a node under a key in `loose` has its value stated
    /// whatever change is named, as no cell keeps a value for it. So has
    /// a node that was decoded from a flat record
    /// ([`TreeNode::from_flat_record`]), with or without a handle.
    pub(super) fn of_handle(mut self, loose: Loose) -> Self {
        self.loose = Some(loose);
        self
    }

    /// A change set of one node, written outside a commit of its Merk. The
    /// root of the Merk is the node it was.
    pub(super) fn of_node(
        subtree: LigninSubtree,
        node: &TreeNode,
        change: NodeChange,
    ) -> Result<Self, Error> {
        let mut change_set = Self::new(subtree, false);
        let (node, record_len) = prepare(node, change, false)?;
        change_set.nodes.push((
            node,
            PutSizes {
                record_len,
                children: None,
                cost: None,
            },
        ));
        Ok(change_set)
    }

    /// A change set of one record that is no node, written or removed
    /// with the writer's cost, if it gave one.
    pub(super) fn of_record(
        subtree: LigninSubtree,
        keyspace: Keyspace,
        key: &[u8],
        value: Option<&[u8]>,
        cost: Option<KeyValueStorageCost>,
    ) -> Self {
        let mut change_set = Self::new(subtree, false);
        change_set.record(keyspace, key, value, cost);
        change_set
    }

    /// Takes the hint of each written node from `hints`, the handle its
    /// value was read with from `reads`, and the version of that read
    /// from `read_at` where the handle noted one.
    pub(super) fn hint(
        &mut self,
        hints: &HashMap<NodeKey, Location>,
        reads: &HashMap<NodeKey, Option<Location>>,
        read_at: &HashMap<NodeKey, u64>,
    ) {
        for (node, _) in &mut self.nodes {
            node.hint = hints.get(node.key.as_slice()).copied();
            node.read = reads.get(node.key.as_slice()).copied().flatten();
            if !read_at.is_empty() {
                node.read_at = read_at.get(node.key.as_slice()).copied();
            }
        }
    }

    /// Whether the change set begins a Merk: it puts nodes, removes none,
    /// and every node it puts is new to the Merk as its writer has it.
    /// Merk says that with the cost of each put
    /// (`KeyValueStorageCost::new_node`): a node that it did not read
    /// from the store and did not write before, whose key is charged as
    /// a key that is added. The first change set of a Merk that was
    /// opened with a root puts that root or removes it, which is no new
    /// node, so that one begins none. A later change set of the same
    /// writer can hold of itself what this asks, where an earlier one
    /// removed every node: which change set of a handle is asked is the
    /// handle's to decide (`LigninNodeStore::began_empty`). A put that
    /// came with no cost says nothing, and begins none.
    pub(super) fn begins_a_merk(&self) -> bool {
        let new = |(_, sizes): &(NodeWrite, PutSizes)| {
            sizes.cost.as_ref().is_some_and(|cost| cost.new_node)
        };
        self.removed.is_empty() && !self.nodes.is_empty() && self.nodes.iter().all(new)
    }

    /// The keys of the nodes that the change set puts with a stated
    /// value.
    pub(super) fn stated_keys(&self) -> impl Iterator<Item = &[u8]> {
        let stated = |node: &&NodeWrite| matches!(node.value, ValueWrite::Stated(_));
        let nodes = self.nodes.iter().map(|(node, _)| node);
        nodes.filter(stated).map(|node| node.key.as_slice())
    }

    /// Notes which of the written nodes take the place of the element of a
    /// tree: those whose value the change set states, of the keys in
    /// `trees`, which are the nodes that the handle loaded with such an
    /// element as their value. What such a node hosted until now is the
    /// engine's to look at ([`LigninSettled::over_trees`]).
    ///
    /// It also notes where the handle first read each such node that the
    /// change set puts or removes (`reads`): a subtree that such an
    /// element hosts may be moved with the batch, and the move is dated
    /// at that read ([`LigninSettled::move_as`]).
    pub(super) fn note_trees(
        &mut self,
        trees: &HashSet<NodeKey>,
        reads: &HashMap<NodeKey, Option<Location>>,
    ) {
        let stated = |node: &NodeWrite| matches!(node.value, ValueWrite::Stated(_));
        let over = self.nodes.iter().map(|(node, _)| node);
        let over = over.filter(|node| stated(node) && trees.contains(node.key.as_slice()));
        self.over_trees = over.map(|node| node.key.to_vec()).collect();
        let put = self.nodes.iter().map(|(node, _)| node.key.as_slice());
        let written = put.chain(self.removed.iter().map(|(key, _)| key.as_slice()));
        let read = |key: &[u8]| Some((key.to_vec(), (*reads.get(key)?)?));
        let read = written.filter(|key| trees.contains(*key)).filter_map(read);
        self.tree_reads = read.collect();
    }

    /// Refuses a change set that leaves the hash of a child to the engine
    /// and does not write the child: the engine makes that hash from the
    /// child's cell, which would be the child as it was before.
    pub(super) fn check_stale(&self) -> Result<(), Error> {
        let mut written: Option<HashSet<&[u8]>> = None;
        for (node, _) in self.nodes.iter().filter(|(node, _)| !node.stale.is_empty()) {
            let written = written.get_or_insert_with(|| {
                let keys = self.nodes.iter().map(|(node, _)| node.key.as_slice());
                keys.collect()
            });
            for (side, link) in [(Side::Left, &node.left), (Side::Right, &node.right)] {
                let stale = node.stale.has(HashField::Child(side));
                let child = link.as_ref().filter(|_| stale);
                if child.is_some_and(|child| !written.contains(child.key.as_slice())) {
                    return Err(refused(
                        "the hash of a child is left to the engine, and the child is not \
                         written with its parent",
                    ));
                }
            }
        }
        Ok(())
    }

    fn record(
        &mut self,
        keyspace: Keyspace,
        key: &[u8],
        value: Option<&[u8]>,
        cost: Option<KeyValueStorageCost>,
    ) {
        let change = RecordChange {
            keyspace,
            subtree: self.subtree.prefix,
            key: key.to_vec(),
            value: value.map(<[u8]>::to_vec),
            home: match keyspace {
                Keyspace::Roots => self.root_keys,
                Keyspace::Data | Keyspace::Aux | Keyspace::Meta => None,
            },
        };
        self.records.push(RecordOp { change, cost });
    }

    fn put_record(
        &mut self,
        keyspace: Keyspace,
        key: &[u8],
        value: &[u8],
        cost: Option<KeyValueStorageCost>,
    ) -> Result<(), Error> {
        if let Some(charge) = &mut self.immediate {
            charge
                .put(
                    keyspace,
                    stored_key_len(key),
                    value.len(),
                    None,
                    cost.clone(),
                )
                .map_err(Error::CostsError)?;
        }
        self.record(keyspace, key, Some(value), cost);
        Ok(())
    }

    fn delete_record(&mut self, keyspace: Keyspace, key: &[u8], cost: Option<KeyValueStorageCost>) {
        if let Some(charge) = &mut self.immediate {
            charge.delete(cost.clone());
        }
        self.record(keyspace, key, None, cost);
    }

    /// What the change set of an immediate handle is charged, and the
    /// change set as a write of its own: its Merk has no host in it, so a
    /// Merk that has a host is anchored.
    pub(super) fn into_write(mut self) -> (OperationCost, Write) {
        let cost = self.immediate.take().map(ImmediateBatchCharge::finish);
        // An immediate handle's writes are made in the order they were
        // given: of two writes of one record the later stands.
        let mut records: Vec<RecordChange> = Vec::with_capacity(self.records.len());
        for RecordOp { change, .. } in std::mem::take(&mut self.records) {
            records.retain(|at| (at.keyspace, &at.key) != (change.keyspace, &change.key));
            records.push(change);
        }
        let anchored = self.subtree.host.is_some();
        let write = Write {
            subtrees: Vec::new(),
            merks: match self.writes_nodes() {
                true => vec![self.into_merk(anchored)],
                false => Vec::new(),
            },
            records,
        };
        (cost.unwrap_or_default(), write)
    }

    /// Whether the change set writes or removes a node. The root of a Merk
    /// changes only with a node, so a root that is stated with none says
    /// nothing new: a commit that leaves an empty Merk empty.
    pub(super) fn writes_nodes(&self) -> bool {
        !self.nodes.is_empty() || !self.removed.is_empty()
    }

    /// Whether the change set is of the subtree under `prefix`.
    pub(super) fn is_of(&self, prefix: &Prefix) -> bool {
        self.subtree.prefix == *prefix
    }

    /// The keys of the nodes the change set removes.
    pub(super) fn removed_keys(&self) -> impl Iterator<Item = &[u8]> {
        self.removed.iter().map(|(key, _)| &key[..])
    }

    fn into_merk(self, anchored: bool) -> MerkChange {
        MerkChange {
            subtree: self.subtree.prefix,
            nodes: self.nodes.into_iter().map(|(node, _)| node).collect(),
            removed: self.removed.into_iter().map(|(key, _)| key).collect(),
            root: self.root,
            anchored,
            whole: self.whole,
        }
    }
}

impl NodeChangeSet for LigninChangeSet {
    type Prepared = PreparedNode;

    fn prepare_node(&mut self, node: &TreeNode, change: NodeChange) -> PreparedNode {
        let loose = (self.loose.as_ref()).is_some_and(|loose| loose.holds(node.key()));
        let loose = loose || node.from_flat_record();
        PreparedNode(prepare(
            node,
            match loose {
                true => NodeChange::ValueWritten,
                false => change,
            },
            self.holds,
        ))
    }

    fn put_node(
        &mut self,
        key: &[u8],
        prepared: PreparedNode,
        cost: Option<NodeWriteCost>,
    ) -> Result<(), Error> {
        let (mut node, record_len) = prepared.0?;
        // The record key of the write is the key Merk puts the node under.
        if node.key.as_slice() != key {
            node.key = NodeKey::new(key);
        }
        let (children, cost) = match cost {
            Some(cost) => (
                Some((cost.feature, cost.left_child, cost.right_child)),
                Some(cost.storage_cost),
            ),
            None => (None, None),
        };
        let cost = MODEL.complete_new_key_cost(cost, stored_key_len(key));
        node.made = cost.as_ref().is_some_and(|cost| cost.new_node);
        let sizes = match &mut self.immediate {
            Some(charge) => {
                charge
                    .put(
                        Keyspace::Data,
                        stored_key_len(key),
                        record_len,
                        children,
                        cost,
                    )
                    .map_err(Error::CostsError)?;
                PutSizes {
                    record_len,
                    children: None,
                    cost: None,
                }
            }
            None => PutSizes {
                record_len,
                children,
                cost,
            },
        };
        if self.nodes.capacity() == 0 {
            self.nodes.reserve(FIRST_NODES);
        }
        self.nodes.push((node, sizes));
        Ok(())
    }

    fn delete_node(&mut self, key: &[u8], cost: Option<KeyValueStorageCost>) {
        if let Some(charge) = &mut self.immediate {
            charge.delete(cost.clone());
        }
        self.removed.push((key.to_vec(), cost));
    }

    fn state_root(&mut self, root_key: Option<&[u8]>) {
        self.root = RootWrite::Set(root_key.map(<[u8]>::to_vec));
    }

    fn state_whole_merk(&mut self) {
        self.whole = true;
    }

    fn put_root_key(
        &mut self,
        root_key: &[u8],
        cost: Option<KeyValueStorageCost>,
    ) -> Result<(), Error> {
        self.put_record(Keyspace::Roots, ROOT_KEY_KEY, root_key, cost)
    }

    fn delete_root_key(&mut self, cost: Option<KeyValueStorageCost>) {
        self.delete_record(Keyspace::Roots, ROOT_KEY_KEY, cost);
    }

    fn put_aux_record(
        &mut self,
        key: &[u8],
        value: &[u8],
        cost: Option<KeyValueStorageCost>,
    ) -> Result<(), Error> {
        self.put_record(Keyspace::Aux, key, value, cost)
    }

    fn delete_aux_record(&mut self, key: &[u8], cost: Option<KeyValueStorageCost>) {
        self.delete_record(Keyspace::Aux, key, cost);
    }
}

/// What a staged write is charged when its batch is settled, kept with
/// the call that stands for its key (`cost-model.md` B1, and section 17
/// for the order).
///
/// The charge of a put rests on nothing but its own sizes and its
/// writer's cost, and is worked out where the put is staged: its seeks,
/// the storage cost of its key and of its value, or the refusal of a cost
/// that does not match the record. The settle adds it in the place the
/// put has in the order of the batch. A put that another call takes the
/// place of is never charged, and never refused. A delete keeps the
/// writer's cost it came with: one that came with none is charged from
/// the record the committed state holds when the settle comes to it.
enum Charge {
    Put(StagedPut),
    Delete(Option<KeyValueStorageCost>),
}

impl Charge {
    /// The charge of a put of `record_len` bytes under `key` in
    /// `keyspace`, with what its writer gave.
    fn put(
        keyspace: Keyspace,
        key: &[u8],
        record_len: usize,
        children: ChildrenSizesWithIsSumTree,
        cost: Option<KeyValueStorageCost>,
    ) -> Self {
        let stored_key_len = stored_key_len(key);
        Self::Put(MODEL.staged_put(keyspace, stored_key_len, record_len, children, cost))
    }
}

/// What the application of a [`LigninBatch`] reports.
#[derive(Debug, Default)]
pub struct LigninApplied {
    /// Each batch that was applied, with where its written nodes are, for
    /// each of its Merks in the order of the batch. A node that is kept as
    /// an unlinked record has no cell, and none is named for it.
    parts: Vec<(Resolved<Charge>, Vec<Laid>, Vec<Vec<Option<Location>>>)>,
    /// How many node values the batch stated that the transaction did not
    /// hold: the values that were written.
    pub values_written: usize,
    /// How many node values the batch stated that the transaction held
    /// already, byte for byte. They were left where they are.
    pub values_kept: usize,
}

impl LigninApplied {
    fn take_in(&mut self, part: Resolved<Charge>, laid: Vec<Laid>, written: Written) {
        self.values_written += written.values_written;
        self.values_kept += written.values_kept;
        self.parts.push((part, laid, written.locations));
    }

    /// Shows `seen` where each batch that was applied left each node of
    /// `subtree` that it put, by the key it was written under and in the
    /// order of the batches: what a handle that stays open takes in
    /// ([`LigninNodeStore::take_locations`](super::LigninNodeStore::take_locations))
    /// so that it follows no link to such a node by key (`tree-layout.md`
    /// P5). A node that its batch left as an unlinked record is shown
    /// with no place. A removal is not shown, so a key that a later batch
    /// removed is shown as the earlier one left it. Of a batch that the
    /// transaction kept in its write set by key when it was applied, it
    /// reported no place, and none is shown.
    pub(super) fn locations(
        &self,
        subtree: &Prefix,
        mut seen: impl FnMut(&[u8], Option<Location>),
    ) {
        let subtree = Subtree::new(*subtree);
        for (part, laid, locations) in &self.parts {
            // The Merks that were kept beside the resolved batch are
            // the first of the batch that was handed over.
            let mut locations = locations.iter();
            for (laid, locations) in laid.iter().zip(locations.by_ref()) {
                if laid.prefix != *subtree.as_bytes() {
                    continue;
                }
                for ((node, _), location) in laid.nodes.iter().zip(locations) {
                    seen(node.key.as_slice(), *location);
                }
            }
            part.with_batch(|batch| {
                let merks = batch.merks.iter().zip(locations);
                for (merk, locations) in merks.filter(|(merk, _)| merk.subtree == subtree) {
                    for (node, location) in merk.nodes.iter().zip(locations) {
                        seen(node.key, *location);
                    }
                }
            });
        }
    }
}

/// What enters `subtree` in the subtree directory as a tree of
/// `tree_type`: its place among the subtrees of its host is the place of
/// its prefix in [`LigninHost::hosted`](super::LigninHost::hosted). With
/// `if_absent` it is entered only where the transaction does not have it
/// entered when the write is applied.
pub(super) fn entering(
    subtree: &LigninSubtree,
    tree_type: &[u8],
    if_absent: bool,
) -> Result<SubtreeChange, Error> {
    let host = match &subtree.host {
        None => None,
        Some(host) => Some((host.subtree, host.key.clone(), position(subtree, host)?)),
    };
    Ok(SubtreeChange::Enter {
        subtree: subtree.prefix,
        tree_type: tree_type.to_vec(),
        host,
        if_absent,
    })
}

/// The place of `subtree` among the subtrees `host` hosts.
fn position(subtree: &LigninSubtree, host: &LigninHost) -> Result<u8, Error> {
    (host.hosted.iter())
        .position(|hosted| *hosted == subtree.prefix)
        .and_then(|position| u8::try_from(position).ok())
        .ok_or_else(|| refused("a subtree is not among those its host hosts"))
}

/// What states `subtree` anew in the subtree directory as a tree of
/// `tree_type`, at the place its prefix has in [`LigninHost::hosted`].
pub(super) fn converting(
    subtree: &LigninSubtree,
    tree_type: &[u8],
) -> Result<SubtreeChange, Error> {
    let host = subtree.host.as_ref();
    Ok(SubtreeChange::Convert {
        subtree: subtree.prefix,
        tree_type: tree_type.to_vec(),
        position: host.map(|host| position(subtree, host)).transpose()?,
    })
}

const fn keyspace(column: Column) -> Keyspace {
    match column {
        Column::Data => Keyspace::Data,
        Column::Aux => Keyspace::Aux,
        Column::Roots => Keyspace::Roots,
        Column::Meta => Keyspace::Meta,
    }
}

pub(super) fn node_put(node: &NodeWrite) -> NodePut<'_> {
    NodePut {
        key: &node.key,
        feature: node.feature.as_slice(),
        value_hash: &node.value_hash,
        kv_hash: &node.kv_hash,
        left: link_of(&node.left),
        right: link_of(&node.right),
        // What an element hosts is said of the element
        // ([`StagedBatch::host`]), with every Merk it hosts.
        hosted: Hosted::Keep,
        value: match &node.value {
            ValueWrite::Stated(stated) => ValuePut::Value(stated),
            ValueWrite::Kept => ValuePut::Keep,
        },
        // A node that keeps its value names the read the value is kept
        // from, and one that states it where the node is.
        at: match &node.value {
            ValueWrite::Kept => node.read.map(Location::handle),
            ValueWrite::Stated(_) => node.hint.map(Location::handle),
        },
        stale: node.stale,
    }
}

/// The writes of one or more operations on LigninDB: the change sets
/// their deferred handles committed and the records they wrote, staged
/// until the batch is applied.
///
/// It is a [`StagedBatch`] of the engine (`lignindb::batch`), which holds
/// one outcome for each key by the rule of a storage batch
/// (`transactions.md` GM0): inside one operation a put stands against a
/// delete of its key, and across the boundary that
/// [`Self::next_operation`] marks the later operation stands. So a Merk
/// that is written by two operations of one batch has, for each of its
/// nodes, the write that a storage batch would hold, and is charged for
/// that write alone.
///
/// The change sets of all its Merks are applied together, as one write of
/// the tree layer: a node is placed then, a host names the root of the Merk
/// it hosts as the whole batch leaves it, and where each written node is
/// comes back from there (`tree-layout.md` P5). A handle says which
/// element hosts its Merk ([`LigninSubtree::host`]), and the batch says it
/// of that element to the engine's batch, which names each hosted Merk in
/// the node of its host where it holds both, and anchors a Merk whose host
/// it does not put.
#[derive(Default)]
pub struct LigninBatch {
    staged: StagedBatch<Charge>,
    marks: Mutex<Marks>,
}

/// The nodes of one change set as its handle staged them, kept beside
/// the engine's batch ([`Marks::laid`]): the change set of a handle that
/// told a stamp ([`Access::stamp`]), of a Merk that the batch was told
/// nothing else of. Its nodes are in the order of their keys, each key
/// once, and so are the keys it removes, which are none of the nodes'.
struct Laid {
    prefix: Prefix,
    /// The element that the handle named as the host of the Merk.
    host: Option<LigninHost>,
    /// The operation of the engine's batch that the change set was staged
    /// in ([`StagedBatch::operation`]).
    at: u64,
    /// The stamp its handle was opened under.
    stamp: Option<(u64, u64)>,
    nodes: Vec<(NodeWrite, PutSizes)>,
    /// What the put of each node is charged, worked out where it was
    /// staged, in the order of the nodes.
    charges: Vec<Charge>,
    removed: Vec<(Vec<u8>, Option<KeyValueStorageCost>)>,
    root: RootWrite,
}

impl fmt::Debug for Laid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Laid")
            .field("prefix", &self.prefix)
            .field("nodes", &self.nodes.len())
            .field("removed", &self.removed.len())
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

impl Laid {
    /// The node that the change set puts under `key`.
    fn node(&self, key: &[u8]) -> Option<&NodeWrite> {
        let found = (self.nodes).binary_search_by(|(node, _)| node.key.as_slice().cmp(key));
        found.ok().map(|at| &self.nodes[at].0)
    }

    /// Whether the change set removes the node under `key`.
    fn removes(&self, key: &[u8]) -> bool {
        let found = (self.removed).binary_search_by(|(removed, _)| removed.as_slice().cmp(key));
        found.is_ok()
    }

    /// What the change set holds for each key, in the order of the keys.
    fn outcomes(&self) -> impl Iterator<Item = (&[u8], LigninOutcome<'_>)> {
        let mut nodes = self.nodes.iter().map(|(node, _)| node).peekable();
        let mut removed = self
            .removed
            .iter()
            .map(|(key, _)| key.as_slice())
            .peekable();
        std::iter::from_fn(move || {
            let first = match (nodes.peek(), removed.peek()) {
                (Some(node), Some(removed)) => node.key.as_slice() < *removed,
                (Some(_), None) => true,
                (None, _) => false,
            };
            match first {
                true => nodes.next().map(|node| {
                    let stated = match &node.value {
                        ValueWrite::Stated(value) => Some(value.as_slice()),
                        ValueWrite::Kept => None,
                    };
                    (node.key.as_slice(), LigninOutcome::Put(stated))
                }),
                false => removed.next().map(|key| (key, LigninOutcome::Removed)),
            }
        })
    }

    /// Makes the calls of the change set on the engine's batch, as the
    /// operation it was staged in, and keeps the values its handle held
    /// in `held`.
    fn stage(self, staged: &StagedBatch<Charge>, held: &mut HeldBeside) {
        let subtree = Subtree::new(self.prefix);
        staged.as_operation(self.at, |earlier| {
            if let Some(host) = &self.host {
                let hosted: Vec<Subtree> = host.hosted.iter().copied().map(Subtree::new).collect();
                earlier.host(Subtree::new(host.subtree), &host.key, &hosted);
            }
            for ((mut node, _), charge) in self.nodes.into_iter().zip(self.charges) {
                if let Some(value) = node.held.take() {
                    held.keep(
                        self.prefix,
                        node.key.clone(),
                        value,
                        node.read_at,
                        self.stamp,
                    );
                }
                earlier.put_node(subtree, &node_put(&node), charge);
            }
            for (key, cost) in self.removed {
                earlier.delete_node(subtree, &key, Charge::Delete(cost));
            }
            if let RootWrite::Set(root) = &self.root {
                earlier.set_root(subtree, root.as_deref());
            }
        });
    }
}

/// The place of the change set of the Merk `prefix` among `laid`, which is
/// in the order of the prefixes.
fn laid_of<'a>(laid: &'a [Laid], prefix: &Prefix) -> Option<&'a Laid> {
    let found = laid.binary_search_by(|laid| laid.prefix.cmp(prefix));
    found.ok().map(|at| &laid[at])
}

/// What a batch keeps beside the outcomes: the subtrees that a staged
/// write is in, in any column, each as its handle named it, what it was
/// told of subtrees that are moved, and the subtrees that the batch states
/// anew, each as it was last stated.
#[derive(Default)]
struct Marks {
    written: BTreeMap<Prefix, LigninSubtree>,
    /// The subtrees that two handles named different hosts for.
    two_hosts: BTreeSet<Prefix>,
    /// The operation the batch is in, counted from its first.
    generation: u64,
    /// What the records of moved subtrees are charged, by the subtree and
    /// the key of the data record each charge is for, with the operation
    /// that staged it ([`LigninBatch::charge_landed`]).
    moved: BTreeMap<(Prefix, Vec<u8>), (u64, Charge)>,
    /// The subtrees that are moved, each with the prefix it goes to, in
    /// the order they were said ([`LigninBatch::move_subtree`]).
    moves: Vec<(Prefix, Prefix)>,
    /// The subtrees that the walk of a move found none of, each with the
    /// prefix it was to go to ([`LigninBatch::move_of_none`]).
    absent: Vec<(Prefix, Prefix)>,
    /// The nodes that a handle put, with a stated value, in the place of
    /// the element of a tree ([`LigninChangeSet::note_trees`]).
    over_trees: BTreeSet<(Prefix, Vec<u8>)>,
    /// Where a handle first read a node that it put or removed and had
    /// loaded with the element of a tree as its value.
    tree_reads: BTreeMap<(Prefix, Vec<u8>), Location>,
    /// The Merks that a handle staged nodes of, each with whether one of
    /// their change sets was of a writer that began with no node
    /// ([`LigninSettled::began_empty`]).
    merks: BTreeMap<Prefix, bool>,
    /// The path that a handle which staged a write into its subtree was
    /// opened by, for the subtrees whose handle was told one
    /// ([`LigninNodeStore::at_path`](super::LigninNodeStore::at_path)).
    paths: BTreeMap<Prefix, Vec<Vec<u8>>>,
    converted: BTreeMap<Prefix, SubtreeChange>,
    /// The records that a handle staged a write of and keeps outside its
    /// subtree: by the subtree each is kept under, the key it has there
    /// ([`kept_key`]).
    kept: BTreeMap<Prefix, BTreeSet<Vec<u8>>>,
    /// The Merks of which a handle read a root-key record that does not
    /// name their root, each as the latest such read found it
    /// ([`LigninBatch::note_root_left_behind`]).
    roots_left_behind: BTreeMap<Prefix, RootLeftBehind>,
    /// What the handles that staged into the batch held beside it.
    held: HeldBeside,
    /// The change sets that are kept beside the engine's batch, in the
    /// order they were staged, each of another Merk ([`Laid`]).
    laid: Vec<Laid>,
    /// Whether the batch keeps no change set beside the engine's batch
    /// any more: it was told something that a change set kept so could
    /// meet ([`LigninBatch::unlay`]).
    unlaid: bool,
    /// Whether the batch holds the elements of its Merks where it is
    /// applied ([`LigninBatch::hold_hosts`]).
    holds_hosts: bool,
}

impl Marks {
    /// Takes in that a write was staged in the subtree `named`. Of two
    /// handles of one subtree, the one that names its host is kept: a
    /// handle by prefix names none where the directory has none yet.
    fn write(&mut self, named: LigninSubtree) {
        match self.written.get_mut(&named.prefix) {
            Some(known) if known.host.is_some() && named.host.is_none() => {}
            Some(known) => {
                // An element is its Merk and its key, and it is named
                // with the first subtree it hosts.
                let element = |named: &LigninSubtree| {
                    let host = named.host.as_ref()?;
                    Some((host.subtree, host.key.clone(), host.hosted.first().copied()))
                };
                if known.host.is_some() && element(known) != element(&named) {
                    self.two_hosts.insert(named.prefix);
                }
                *known = named;
            }
            None => {
                self.written.insert(named.prefix, named);
            }
        }
    }

    /// Takes in what `other` holds as a later operation, with whatever
    /// follows later still.
    fn take_in(&mut self, other: Self) {
        self.two_hosts.extend(other.two_hosts);
        for named in other.written.into_values() {
            self.write(named);
        }
        self.generation += 1;
        for (record, (_, charge)) in other.moved {
            self.moved.insert(record, (self.generation, charge));
        }
        self.generation += 1;
        self.moves.extend(other.moves);
        self.absent.extend(other.absent);
        self.over_trees.extend(other.over_trees);
        self.roots_left_behind.extend(other.roots_left_behind);
        for (node, read) in other.tree_reads {
            self.tree_reads.entry(node).or_insert(read);
        }
        for (prefix, anew) in other.merks {
            *self.merks.entry(prefix).or_default() |= anew;
        }
        self.paths.extend(other.paths);
        self.converted.extend(other.converted);
        for (home, keys) in other.kept {
            self.kept.entry(home).or_default().extend(keys);
        }
        self.held.take_in(other.held);
        self.unlaid = true;
        self.holds_hosts |= other.holds_hosts;
    }
}

impl fmt::Debug for LigninBatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let marks = self.marks();
        f.debug_struct("LigninBatch")
            .field("staged", &self.staged)
            .field("written", &marks.written.len())
            .field("converted", &marks.converted.len())
            .finish()
    }
}

impl LigninBatch {
    /// A batch with nothing staged.
    pub fn new() -> Self {
        Self::default()
    }

    /// Has the batch hold the element of each Merk that it hands over
    /// anchored, where it is applied ([`LigninSettled::hold_hosts`]).
    ///
    /// A handle says it at a clear of a tree that keeps flat records and
    /// has keyed children, where it removes every node of the Merk of
    /// those children. The clear leaves that Merk with no root, and on
    /// some grove versions it leaves the element of the tree as it is.
    /// The node of the element is then put again as the transaction
    /// holds it and names the Merk with the same write: a pointer that
    /// stayed behind in its cell would name a node that the write
    /// removes.
    pub(super) fn hold_hosts(&self) {
        self.marks().holds_hosts = true;
    }

    fn marks(&self) -> MutexGuard<'_, Marks> {
        self.marks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether nothing is staged.
    pub fn is_empty(&self) -> bool {
        let marks = self.marks();
        marks.moved.is_empty()
            && marks.moves.is_empty()
            && marks.laid.is_empty()
            && self.staged.is_empty()
            && marks.converted.is_empty()
    }

    /// Makes the calls of every change set that the batch keeps beside
    /// the engine's batch on that batch, each as the operation it was
    /// staged in, and keeps none beside it from here on: whoever calls
    /// this is about to tell the batch something that such a change set
    /// could meet. A key of such a change set was staged once and nothing
    /// was said of its Merk or of a subtree since, so its calls come to
    /// what they would have come to at their time
    /// ([`StagedBatch::as_operation`]).
    fn unlay(&self, marks: &mut Marks) {
        marks.unlaid = true;
        for laid in std::mem::take(&mut marks.laid) {
            laid.stage(&self.staged, &mut marks.held);
        }
    }

    /// Marks the boundary between two operations that share the batch:
    /// what is staged so far is the outcome of earlier operations, and a
    /// delete that follows takes the place of a put among them.
    pub fn next_operation(&self) {
        let mut marks = self.marks();
        marks.generation += 1;
        self.staged.next_operation();
    }

    /// Says that the subtree `from` goes to the prefix `to` with this
    /// batch, with everything it holds: the move of a subtree that keeps
    /// its nodes where they are (`tree-layout.md` D5). It is said of a
    /// subtree that is entered, by the batch that writes the element which
    /// hosts it afterwards, and of each subtree below it that goes with
    /// it.
    ///
    /// The batch keeps the pair, and is settled and charged with it. The
    /// move is made where the batch is applied, as whoever applies it
    /// states it from the subtree directory ([`LigninSettled::move_as`]):
    /// a batch with a pair that nobody stated is refused there.
    pub fn move_subtree(&self, from: &Prefix, to: &Prefix) {
        let mut marks = self.marks();
        self.unlay(&mut marks);
        marks.moves.push((*from, *to));
    }

    /// Says that the walk of a move was asked for the subtree `from`, to
    /// go to the prefix `to`, and found none: nothing is entered under
    /// `from`, and nothing goes anywhere. It states no write. Whoever
    /// applies the batch reads the pair from it
    /// ([`LigninSettled::moves_of_none`]), and can hold the element that
    /// the batch puts over `to` against it.
    pub fn move_of_none(&self, from: &Prefix, to: &Prefix) {
        let mut marks = self.marks();
        self.unlay(&mut marks);
        marks.absent.push((*from, *to));
    }

    /// Stages what a record of a moved subtree is charged where it lands:
    /// a put of `record_len` bytes under `key` in the data keyspace of
    /// `to`, with the writer's cost.
    ///
    /// It is a charge and no write: the record goes with its subtree
    /// ([`Self::move_subtree`]), and on existing GroveVersions a move is
    /// charged as the copy that it is on RocksDB (`cost-model.md`, section
    /// 7.1). The charges of moved records are resolved by key as the
    /// writes of a storage batch are: inside one operation this one stands
    /// against a [`Self::charge_cleared`] of its key, and across a
    /// boundary the later operation stands.
    pub fn charge_landed(
        &self,
        to: &Prefix,
        key: &[u8],
        record_len: usize,
        cost: KeyValueStorageCost,
    ) {
        let cost = MODEL.complete_new_key_cost(Some(cost), stored_key_len(key));
        let charge = Charge::put(Keyspace::Data, key, record_len, None, cost);
        let mut marks = self.marks();
        self.unlay(&mut marks);
        let at = marks.generation;
        marks.moved.insert((*to, key.to_vec()), (at, charge));
    }

    /// Stages what a record of a moved subtree is charged where it leaves:
    /// a delete of `key` in the data keyspace of `from`, with the writer's
    /// cost. It is a charge and no write, as [`Self::charge_landed`] is,
    /// and stands unless the same operation staged a charge for the key.
    pub fn charge_cleared(&self, from: &Prefix, key: &[u8], cost: KeyValueStorageCost) {
        let mut marks = self.marks();
        self.unlay(&mut marks);
        let at = marks.generation;
        let charge = (at, Charge::Delete(Some(cost)));
        match marks.moved.entry((*from, key.to_vec())) {
            Entry::Vacant(free) => {
                free.insert(charge);
            }
            Entry::Occupied(mut held) if held.get().0 < at => {
                held.insert(charge);
            }
            Entry::Occupied(_) => {}
        }
    }

    /// Moves everything staged into a new batch and leaves this one empty,
    /// still open for the handles that stage into it. What those handles
    /// read of root-key records that did not name their root is kept in
    /// both ([`Self::note_root_left_behind`]).
    pub fn take_pending(&self) -> Self {
        // The marks are taken with what they are of: a call that stages
        // holds them from its first write to its mark.
        let mut marks = self.marks();
        let roots_left_behind = marks.roots_left_behind.clone();
        let taken = std::mem::take(&mut *marks);
        marks.roots_left_behind = roots_left_behind;
        Self {
            staged: self.staged.take_pending(),
            marks: Mutex::new(taken),
        }
    }

    /// Merges `other` as a later operation: each of its outcomes takes the
    /// place of what this batch holds for the key.
    pub fn merge_overwriting(&self, other: Self) {
        // A change set that either batch keeps beside the engine's batch
        // is put into that one first: the merge is of the engine's
        // batches.
        other.unlay(&mut other.marks());
        let marks = other.marks.into_inner();
        let mut own = self.marks();
        self.unlay(&mut own);
        own.take_in(marks.unwrap_or_else(PoisonError::into_inner));
        self.staged.merge_overwriting(other.staged);
    }

    /// Says to the engine's batch which Merks the element that hosts
    /// `subtree` hosts once the batch is applied.
    fn host(&self, subtree: &LigninSubtree) {
        if let Some(host) = &subtree.host {
            let hosted: Vec<Subtree> = host.hosted.iter().copied().map(Subtree::new).collect();
            (self.staged).host(Subtree::new(host.subtree), &host.key, &hosted);
        }
    }

    /// Enters `subtree` in the subtree directory, with no node, as a tree
    /// of `tree_type`: bytes the directory keeps and gives back.
    ///
    /// A subtree is entered before a change set names it, by the batch that
    /// writes the element which hosts it, and every subtree an element
    /// hosts is entered: a Merk with no node, and a tree that keeps its
    /// data in a flat keyspace. Its place among the subtrees of its host
    /// is the place of its prefix in
    /// [`LigninHost::hosted`](super::LigninHost::hosted).
    pub fn enter(&self, subtree: &LigninSubtree, tree_type: &[u8]) -> Result<(), Error> {
        entering(subtree, tree_type, false)?;
        // What the element hosts and the enter are staged as one: no
        // batch is taken between the two.
        let mut held = self.marks();
        self.unlay(&mut held);
        self.host(subtree);
        (self.staged).enter(Subtree::new(subtree.prefix), tree_type);
        Ok(())
    }

    /// States `subtree` anew in the subtree directory, as a conversion in
    /// place leaves it: a tree of `tree_type`, at the place its prefix has
    /// in [`LigninHost::hosted`](super::LigninHost::hosted) among the
    /// subtrees of its host.
    ///
    /// The subtree is entered before the batch, which as it stands when
    /// it is applied neither enters nor drops it: the transaction refuses
    /// a batch that does. Of two statements of one subtree the later
    /// stands. An element that hosts several subtrees and names
    /// them in another order from here on states each one that changes
    /// its place, in the batch that writes the element: the node of the
    /// element then names its subtrees in that order.
    pub fn convert(&self, subtree: &LigninSubtree, tree_type: &[u8]) -> Result<(), Error> {
        let convert = converting(subtree, tree_type)?;
        let mut marks = self.marks();
        self.unlay(&mut marks);
        self.host(subtree);
        marks.converted.insert(subtree.prefix, convert);
        Ok(())
    }

    /// Drops `subtree` with every subtree below it. The outermost subtree
    /// is named, and none below it.
    ///
    /// The batch that drops a hosted subtree deletes the element that
    /// hosted it, or writes it without the subtree: [`LigninSubtree::host`]
    /// is that element with the subtrees it hosts afterwards, and the batch
    /// names them in its node if it writes one.
    pub fn drop_subtree(&self, subtree: &LigninSubtree) {
        let mut held = self.marks();
        self.unlay(&mut held);
        self.host(subtree);
        self.staged.drop_subtree(Subtree::new(subtree.prefix));
    }

    /// Takes in that a handle which stages into the batch read the
    /// root-key record of the Merk of `subtree`, and that the record does
    /// not name the root of that Merk ([`RootLeftBehind`]). From there on
    /// the batch is refused where it is settled if it holds a put or a
    /// removal of a node of that Merk: whichever handle staged the node,
    /// whenever, and whatever a later read of the record finds. A Merk
    /// that was opened from the record can be written for as long as it
    /// is there, and can hand the key of its root to another handle.
    /// The batch that [`Self::take_pending`] takes out of this one has
    /// the read as well, and so has a batch that this one is merged into
    /// ([`Self::merge_overwriting`]). So a batch in which a record was
    /// read so is not used again for nodes of that Merk: its caller makes
    /// a new one. The refusal names what the latest such read of the
    /// batch found, or after a merge what the batch that was merged in
    /// had kept for that Merk.
    pub(super) fn note_root_left_behind(&self, subtree: Prefix, found: RootLeftBehind) {
        self.marks().roots_left_behind.insert(subtree, found);
    }

    /// Stages `change_set`. `began_empty` says that it is of a writer
    /// that began with no node ([`LigninSettled::began_empty`]), `path`
    /// is the path that the handle which hands it over was opened by, if
    /// it was told one, and `stamp` the stamp that handle was opened
    /// under ([`Access::stamp`]).
    pub(super) fn stage(
        &self,
        change_set: LigninChangeSet,
        began_empty: bool,
        path: Option<&[Vec<u8>]>,
        stamp: Option<(u64, u64)>,
    ) -> Result<(), Error> {
        // A batch keeps one outcome for each key and not the change set, so
        // nothing would tell the transaction that the Merk is whole.
        if change_set.whole {
            return Err(refused(
                "a change set that is said to be the whole Merk, through a handle that stages its \
                 writes",
            ));
        }
        let writes_nodes = change_set.writes_nodes();
        if !writes_nodes && change_set.records.is_empty() {
            return Ok(());
        }
        let LigninChangeSet {
            subtree: named,
            nodes,
            removed,
            root,
            records,
            over_trees,
            tree_reads,
            ..
        } = change_set;
        let subtree = Subtree::new(named.prefix);
        // Whether the change set writes into the handle's subtree. A
        // record that the handle keeps outside it is a write into no
        // subtree, so a change set that holds nothing else leaves no
        // mark of the handle's subtree: neither how the handle named it
        // nor the path the handle was opened by.
        let kept_outside = |record: &RecordOp| record.change.home.is_some();
        let into_the_subtree = writes_nodes || !records.iter().all(kept_outside);
        let mut marks = self.marks();
        // The nodes of a handle that told a stamp are kept as they are,
        // beside the engine's batch, while the batch is told nothing
        // that they could meet: a Merk comes once, its keys in their
        // order, a removed key is none that is put, and no flat record
        // of the data column is charged among them. Anything else puts
        // what is kept so into the engine's batch first.
        let data_records = (records.iter()).any(|record| record.change.keyspace == Keyspace::Data);
        let in_order = || {
            let keys = |at: usize| nodes[at].0.key.as_slice();
            let nodes_in_order = (1..nodes.len()).all(|at| keys(at - 1) < keys(at));
            let removed_in_order = removed.windows(2).all(|pair| pair[0].0 < pair[1].0);
            let put = |key: &[u8]| {
                (nodes.binary_search_by(|(node, _)| node.key.as_slice().cmp(key))).is_ok()
            };
            nodes_in_order && removed_in_order && !removed.iter().any(|(key, _)| put(key))
        };
        let lays = writes_nodes
            && stamp.is_some()
            && !marks.unlaid
            && !data_records
            && !marks.laid.iter().any(|laid| laid.prefix == named.prefix)
            && in_order();
        if (writes_nodes || data_records) && !lays {
            self.unlay(&mut marks);
        }
        marks.held.stage(stamp);
        if writes_nodes {
            if !lays {
                self.host(&named);
            }
            *marks.merks.entry(named.prefix).or_default() |= began_empty;
            let over = over_trees.into_iter().map(|key| (named.prefix, key));
            marks.over_trees.extend(over);
            for (key, read) in tree_reads {
                (marks.tree_reads.entry((named.prefix, key))).or_insert(read);
            }
        }
        if let (true, Some(path)) = (into_the_subtree, path) {
            (marks.paths.entry(named.prefix)).or_insert_with(|| path.to_vec());
        }
        if lays {
            let mut nodes = nodes;
            let charges = (nodes.iter_mut())
                .map(|(node, sizes)| {
                    let (children, cost) = (sizes.children.take(), sizes.cost.take());
                    let key = node.key.as_slice();
                    Charge::put(Keyspace::Data, key, sizes.record_len, children, cost)
                })
                .collect();
            marks.laid.push(Laid {
                prefix: named.prefix,
                host: named.host.clone(),
                at: self.staged.operation(),
                stamp,
                nodes,
                charges,
                removed,
                root,
            });
        } else {
            for (mut node, sizes) in nodes {
                let (record_len, children) = (sizes.record_len, sizes.children);
                if let Some(held) = node.held.take() {
                    let key = node.key.clone();
                    (marks.held).keep(named.prefix, key, held, node.read_at, stamp);
                }
                let key = node.key.as_slice();
                let charge = Charge::put(Keyspace::Data, key, record_len, children, sizes.cost);
                self.staged.put_node(subtree, &node_put(&node), charge);
            }
            for (key, cost) in removed {
                (self.staged).delete_node(subtree, &key, Charge::Delete(cost));
            }
            // The root of a Merk changes only with a node.
            if let (true, RootWrite::Set(root)) = (writes_nodes, &root) {
                self.staged.set_root(subtree, root.as_deref());
            }
        }
        for RecordOp { change, cost } in records {
            // A record that its handle keeps outside its subtree is
            // staged where it is kept, so that nothing which the batch
            // does to the subtree takes it: a drop cuts what earlier
            // operations staged in the subtree it drops and in those
            // below it. It is charged by its own key, in the place of
            // that key among the records of the batch (`charge_outcomes`).
            let charge = match &change.value {
                Some(value) => Charge::put(change.keyspace, &change.key, value.len(), None, cost),
                None => Charge::Delete(cost),
            };
            let (unit, key) = match change.home {
                Some(home) => {
                    let key = kept_key(&change.subtree, &change.key);
                    (marks.kept.entry(home).or_default()).insert(key.clone());
                    (Unit::new(column(change.keyspace), Subtree::new(home)), key)
                }
                None => (Unit::new(column(change.keyspace), subtree), change.key),
            };
            match &change.value {
                Some(value) => self.staged.put(unit, &key, value, charge),
                None => self.staged.delete(unit, &key, charge),
            }
        }
        if into_the_subtree {
            marks.write(named);
        }
        Ok(())
    }

    /// Takes everything staged out of the batch and works out what it is
    /// charged: the batch as it stands, with one outcome for each key
    /// ([`LigninSettled`]). Nothing is applied. The batch is empty
    /// afterwards, and a handle that was opened with it stages its next
    /// writes in it.
    ///
    /// The cost returned is what a storage batch is charged at once
    /// (`cost-model.md`, B1): each write in the order of the keyspaces and
    /// by stored key, a delete with no cost from the record that the
    /// committed state holds, which is read through `committed`. The
    /// storage cost is held back ([`LigninSettled::pending_cost`]) and
    /// owed only once the transaction took the writes.
    pub fn settle<'v>(
        &self,
        committed: impl Into<LigninView<'v>>,
    ) -> CostResult<LigninSettled, Error> {
        let LigninBatch { staged, marks } = self.take_pending();
        let mut marks = marks.into_inner().unwrap_or_else(PoisonError::into_inner);
        let moved = std::mem::take(&mut marks.moved);
        let mut laid = std::mem::take(&mut marks.laid);
        laid.sort_by_key(|one| one.prefix);
        let mut charge = MODEL.batch();
        let left_behind = (marks.roots_left_behind.iter())
            .find(|(subtree, _)| marks.merks.contains_key(*subtree));
        if let Some((subtree, found)) = left_behind {
            return Err(found.refusal(subtree)).wrap_with_cost(charge.finish(false));
        }
        let kept = &marks.kept;
        let settled = (staged.resolve())
            .map_err(|error| fault(TxnError::Batch(error)))
            .and_then(|resolved| {
                let committed = committed.into().0;
                charge_outcomes(&resolved, moved, kept, committed, &mut charge)?;
                // The nodes that are kept beside the engine's batch are
                // of the data keyspace, the last, and that batch holds
                // none of it.
                charge_laid(&laid, committed, &mut charge)?;
                Ok(resolved)
            });
        match settled {
            Ok(resolved) => {
                let (at_once, pending) = charge.into_parts();
                Ok(LigninSettled::new(resolved, marks, laid, pending)).wrap_with_cost(at_once)
            }
            Err(error) => Err(error).wrap_with_cost(charge.finish(false)),
        }
    }

    /// Applies everything staged to the transaction that `view` writes, as
    /// one operation: all of it or nothing. The batch is empty afterwards,
    /// whether or not the transaction took the writes, and a handle that was
    /// opened with it stages its next writes in it.
    ///
    /// The cost is that of a storage batch which is applied
    /// (`cost-model.md`, B1): each write is charged in the order of the
    /// keyspaces and by stored key, a delete with no cost from the
    /// committed record, and the storage cost only if the transaction took
    /// the writes.
    pub fn apply<'v>(&self, view: impl Into<LigninView<'v>>) -> CostResult<LigninApplied, Error> {
        let view = view.into();
        let mut cost = OperationCost::default();
        match self.settle(view).unwrap_add_cost(&mut cost) {
            Ok(settled) => LigninSettled::apply(vec![settled], view, &[]).add_cost(cost),
            Err(error) => Err(error).wrap_with_cost(cost),
        }
    }
}

/// A batch whose cost is worked out and which waits to be applied
/// ([`LigninBatch::settle`]): one outcome for each key it writes.
#[derive(Debug)]
pub struct LigninSettled {
    resolved: Resolved<Charge>,
    /// The change sets that the batch kept beside the engine's batch
    /// ([`Laid`]), in the order of their prefixes: the resolved batch
    /// holds no node then, and nothing of the data keyspace.
    laid: Vec<Laid>,
    /// Why the resolved batch refused the change sets that were kept
    /// beside it, where they were put into it ([`Self::unlay`]).
    refused: Option<lignindb::txn::BatchError>,
    /// Whether the nodes of the batch went through the engine's batch,
    /// which keeps one outcome a key of what may be several change sets
    /// of a Merk.
    unlaid: bool,
    written: BTreeMap<Prefix, LigninSubtree>,
    moves: Vec<(Prefix, Prefix)>,
    absent: Vec<(Prefix, Prefix)>,
    /// The subtrees the batch states anew.
    converted: Vec<SubtreeChange>,
    pending: OperationCost,
    /// Whether two handles named different hosts for a subtree the batch
    /// holds a write for.
    two_hosts: bool,
    /// What whoever applies the batch said of an element after the batch
    /// was settled ([`Self::host`]): the element's subtree and key, and
    /// the Merks it hosts.
    hosts: Hosts,
    /// The Merks that the batch stops at ([`Self::stop_at`]).
    stops: BTreeSet<Subtree>,
    /// Whether the batch holds the elements of its Merks
    /// ([`Self::hold_hosts`]).
    holds: bool,
    /// The nodes that handles put in the place of the element of a tree.
    over_trees: BTreeSet<(Prefix, Vec<u8>)>,
    /// Where handles first read the elements of trees that they put or
    /// removed.
    tree_reads: BTreeMap<(Prefix, Vec<u8>), Location>,
    /// The moves as whoever applies the batch stated them
    /// ([`Self::move_as`]).
    moved: Vec<StatedMove>,
    /// The Merks that handles staged nodes of, each with whether a writer
    /// of it began with no node.
    merks: BTreeMap<Prefix, bool>,
    /// The paths the handles of written subtrees were opened by.
    paths: BTreeMap<Prefix, Vec<Vec<u8>>>,
    /// What the handles that staged into the batch held beside it.
    held: HeldBeside,
    /// The subtrees that whoever applies the batch dropped with it
    /// ([`Self::drop_subtree`], [`Self::drop_under`],
    /// [`Self::drop_if_entered`]).
    drops: Once<Subtree, StatedDrop>,
    /// The subtrees whose writes the batch does not hand the transaction
    /// ([`Self::leave_out`]).
    left_out: BTreeSet<Subtree>,
    /// The records of the batch that a handle keeps outside its subtree:
    /// by the subtree each is kept under, the key it has there.
    kept: BTreeMap<Prefix, BTreeSet<Vec<u8>>>,
    /// The marks that the batch is applied with
    /// ([`Self::leave_behind`]): each by the subtree that keeps it, and
    /// its key there.
    left_behind: Once<(Subtree, Vec<u8>), (Subtree, Vec<u8>)>,
    /// The subtrees that whoever applies the batch states anew with it
    /// ([`Self::state_anew`]).
    restated: Vec<SubtreeChange>,
    /// The subtrees under which the batch removes if they are entered
    /// ([`Self::remove_if_entered`]).
    removing: BTreeSet<Subtree>,
    /// The subtrees that whoever applies the batch says are not entered
    /// under a node ([`Self::not_under`]): each with the subtree of that
    /// node's Merk and its key.
    not_under: Once<NotUnder, NotUnder>,
}

/// Statements of whoever applies a batch, in the order they were made,
/// each found by what it is of: of two statements of one thing the first
/// stands.
#[derive(Debug)]
pub(super) struct Once<K, T> {
    stated: Vec<T>,
    of: HashSet<K>,
}

impl<K, T> Default for Once<K, T> {
    fn default() -> Self {
        Self {
            stated: Vec::new(),
            of: HashSet::new(),
        }
    }
}

impl<K: Eq + std::hash::Hash, T> Once<K, T> {
    /// Keeps `stated`, unless a statement of `of` is kept.
    pub(super) fn state(&mut self, of: K, stated: T) {
        if self.of.insert(of) {
            self.stated.push(stated);
        }
    }

    pub(super) fn clear(&mut self) {
        self.stated.clear();
        self.of.clear();
    }

    pub(super) fn is_empty(&self) -> bool {
        self.stated.is_empty()
    }

    /// The statements that are kept, in the order they were made.
    pub(super) fn iter(&self) -> std::slice::Iter<'_, T> {
        self.stated.iter()
    }
}

/// What whoever applies a batch said of elements since the batch was
/// settled ([`LigninSettled::host`]): of each element the Merks it hosts.
/// Of two statements of one element the later stands, in the place it has
/// among the statements.
#[derive(Debug, Default)]
pub(super) struct Hosts {
    /// The statements in their order: the subtree and the key of an
    /// element, and the Merks it hosts. One that a later statement of its
    /// element took the place of is `None`.
    said: Vec<Option<(Subtree, Vec<u8>, Vec<Subtree>)>>,
    /// Where the statement of each element stands, by the element's
    /// subtree and its key.
    of: HashMap<Subtree, HashMap<Vec<u8>, usize>>,
    /// For each Merk, where the statements stand that name it among the
    /// Merks an element hosts.
    hosting: HashMap<Subtree, BTreeSet<usize>>,
}

impl Hosts {
    /// Says that the element under `key` of `subtree` hosts `hosted`.
    pub(super) fn say(&mut self, subtree: Subtree, key: &[u8], hosted: Vec<Subtree>) {
        let at = self.said.len();
        let elements = self.of.entry(subtree).or_default();
        if let Some(before) = elements.insert(key.to_vec(), at) {
            let taken = self.said[before].take();
            for merk in taken.iter().flat_map(|(.., hosted)| hosted) {
                if let Some(naming) = self.hosting.get_mut(merk) {
                    naming.remove(&before);
                }
            }
        }
        for merk in &hosted {
            self.hosting.entry(*merk).or_default().insert(at);
        }
        self.said.push(Some((subtree, key.to_vec(), hosted)));
    }

    pub(super) fn clear(&mut self) {
        self.said.clear();
        self.of.clear();
        self.hosting.clear();
    }

    /// Whether nothing was said.
    pub(super) fn is_empty(&self) -> bool {
        self.of.is_empty()
    }

    /// What the element under `key` of `subtree` was said to host.
    pub(super) fn hosted(&self, subtree: Subtree, key: &[u8]) -> Option<&[Subtree]> {
        let at = *self.of.get(&subtree)?.get(key)?;
        let said = self.said[at].as_ref();
        said.map(|(.., hosted)| hosted.as_slice())
    }

    /// The first of the statements that stand, in their order, which
    /// names `merk` among the Merks its element hosts.
    pub(super) fn of_merk(&self, merk: &Subtree) -> Option<&(Subtree, Vec<u8>, Vec<Subtree>)> {
        let at = *self.hosting.get(merk)?.first()?;
        self.said[at].as_ref()
    }
}

/// Whether the outcome under `key` in `unit` is a record that its handle
/// keeps outside its subtree (`kept`: by the subtree a record is kept
/// under, the key it has there).
fn kept_record(kept: &BTreeMap<Prefix, BTreeSet<Vec<u8>>>, unit: Unit, key: &[u8]) -> bool {
    keyspace(unit.column) == Keyspace::Roots
        && (kept.get(unit.subtree.as_bytes())).is_some_and(|keys| keys.contains(key))
}

/// The subtree that `change` is of.
fn changed(change: &SubtreeChange) -> &Prefix {
    match change {
        SubtreeChange::Enter { subtree, .. } | SubtreeChange::Convert { subtree, .. } => subtree,
    }
}

/// A subtree that is said not to be entered under a node: the subtree, the
/// subtree of the node's Merk, and the node's key.
type NotUnder = (Subtree, Subtree, Vec<u8>);

/// A drop as whoever applies a batch states it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct StatedDrop {
    subtree: Subtree,
    /// The node that the subtree was found under: the subtree of its Merk
    /// and its key. A drop that names none takes whatever is entered.
    under: Option<(Subtree, Vec<u8>)>,
    /// The read the drop is dated at, if it is dated.
    read: Option<NodeHandle>,
    /// Whether the drop does nothing where the subtree is not entered
    /// under that node.
    if_entered: bool,
}

impl StatedDrop {
    fn write(&self) -> SubtreeWrite<'_> {
        let subtree = self.subtree;
        let Some((above, key)) = &self.under else {
            return SubtreeWrite::Drop { subtree };
        };
        let host = HostNode {
            subtree: *above,
            key,
        };
        match self.if_entered {
            true => SubtreeWrite::DropIfEntered { subtree, host },
            false => SubtreeWrite::DropUnder {
                subtree,
                host,
                read: self.read,
            },
        }
    }
}

/// The move of a subtree as whoever applies a batch states it
/// ([`LigninSettled::move_as`]), from what the subtree directory holds of
/// the subtree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LigninMove {
    /// The prefix the subtree is entered under.
    pub from: [u8; 32],
    /// The prefix it goes to.
    pub to: [u8; 32],
    /// The subtree of the Merk that holds the element which hosts it,
    /// before the move and after it.
    pub above: [u8; 32],
    /// The key of the element that hosts it before the move.
    pub old_key: Vec<u8>,
    /// The key of the element that hosts it afterwards: a node the batch
    /// puts.
    pub new_key: Vec<u8>,
    /// Its position among the subtrees that its element hosts.
    pub position: u8,
    /// The subtrees below it that go with it, each by the prefix it has
    /// and the one it goes to.
    pub below: Vec<([u8; 32], [u8; 32])>,
}

/// A stated move, as the transaction is handed it.
#[derive(Debug)]
struct StatedMove {
    from: Subtree,
    to: Subtree,
    above: Subtree,
    key: Vec<u8>,
    position: u8,
    read: Option<NodeHandle>,
    below: Vec<(Subtree, Subtree)>,
}

/// A settled batch is handed to the transaction as it was resolved, with
/// what was said of an element since ([`LigninSettled::host`]) in the
/// place of what its handles said.
impl BatchPart for LigninSettled {
    fn held(&self) -> Option<&HeldBeside> {
        Some(&self.held)
    }

    fn kept(&self, subtree: &Prefix, key: &[u8]) -> Option<KeptValue<'_>> {
        match laid_of(&self.laid, subtree) {
            Some(laid) => {
                let node = laid.node(key)?;
                Some((node.held.as_deref()?, node.read_at, laid.stamp))
            }
            None => self.held.value(subtree, key),
        }
    }

    fn made(&self, subtree: &Prefix, key: &[u8]) -> bool {
        let node = laid_of(&self.laid, subtree).and_then(|laid| laid.node(key));
        node.is_some_and(|node| node.made)
    }

    fn tight(&self) -> bool {
        !self.unlaid
    }

    fn with_batch(
        &self,
        run: &mut dyn FnMut(&Batch<'_>) -> Result<Written, Error>,
    ) -> Result<Written, Error> {
        if let Some(refused) = &self.refused {
            return Err(fault(TxnError::Batch(refused.clone())));
        }
        let told = self.drops.is_empty()
            && self.left_out.is_empty()
            && self.removing.is_empty()
            && self.not_under.is_empty()
            && self.moved.is_empty()
            && self.left_behind.is_empty();
        if self.hosts.is_empty() && told && self.laid.is_empty() {
            return self.resolved.with_batch(run);
        }
        // The change sets that are kept beside the resolved batch are
        // handed over as they were staged, before the Merks of that
        // batch, of which it has none: every statement that changes what
        // is handed over puts them into it first ([`Self::unlay`]).
        if !self.laid.is_empty() {
            // A put names no Merk here: what a record states of the
            // Merks its element hosts is kept, and a root that one of
            // these change sets states is taken into it where it is
            // applied.
            let nodes: Vec<Vec<NodePut<'_>>> = (self.laid.iter())
                .map(|laid| laid.nodes.iter().map(|(node, _)| node_put(node)).collect())
                .collect();
            let removed: Vec<Vec<&[u8]>> = (self.laid.iter())
                .map(|laid| laid.removed.iter().map(|(key, _)| key.as_slice()).collect())
                .collect();
            return self.resolved.with_batch(|batch| {
                let laid = self.laid.iter().zip(&nodes).zip(&removed);
                let merks: Vec<MerkWrite<'_>> = laid
                    .map(|((laid, nodes), removed)| MerkWrite {
                        subtree: Subtree::new(laid.prefix),
                        nodes,
                        removed,
                        root: match &laid.root {
                            RootWrite::Keep => RootPut::Keep,
                            RootWrite::Set(root) => RootPut::Set(root.as_deref()),
                        },
                        anchored: false,
                        whole: false,
                    })
                    .chain(batch.merks.iter().copied())
                    .collect();
                run(&Batch {
                    records: batch.records,
                    merks: &merks,
                    subtrees: batch.subtrees,
                })
            });
        }
        self.resolved.with_batch(|batch| {
            // The Merks whose writes stay with the batch: a written node
            // is reported by the place of its Merk among those that are
            // handed over.
            let stays: Vec<bool> = (batch.merks.iter())
                .map(|merk| !self.left_out.contains(&merk.subtree))
                .collect();
            let hosted = |subtree: Subtree, key: &[u8]| self.hosts.hosted(subtree, key);
            // The nodes of the batch's Merks are the nodes that the
            // resolved batch puts.
            let puts = |subtree: Subtree, key: &[u8]| {
                matches!(self.resolved.held(subtree, key), Some(Staged::Node(_)))
            };
            let nodes: Vec<Vec<NodePut<'_>>> = (batch.merks.iter())
                .map(|merk| {
                    let puts = merk.nodes.iter().map(|node| NodePut {
                        hosted: match hosted(merk.subtree, node.key) {
                            Some(hosted) => Hosted::Set(hosted),
                            None => node.hosted,
                        },
                        ..*node
                    });
                    puts.collect()
                })
                .collect();
            let merks: Vec<MerkWrite<'_>> = (batch.merks.iter().zip(&nodes).zip(&stays))
                .filter(|(_, stays)| **stays)
                .map(|((merk, nodes), _)| MerkWrite {
                    nodes,
                    // A Merk is anchored where the batch does not put the
                    // node of the element that hosts it.
                    anchored: match self.hosts.of_merk(&merk.subtree) {
                        Some((subtree, key, _)) => !puts(*subtree, key),
                        None => merk.anchored,
                    },
                    ..*merk
                })
                .collect();
            // A record that its handle keeps outside its subtree is a
            // write into no subtree, and is left out with none.
            // A mark is a write of whoever applies the batch, and is
            // handed over whatever the batch leaves out.
            let marks = (self.left_behind.iter())
                .map(|(home, key)| RecordWrite::put(Column::Aux, *home, key, &[]));
            let records: Vec<_> = (batch.records.iter().copied())
                .filter(|record| match record {
                    RecordWrite::Put { unit, key, .. } | RecordWrite::Delete { unit, key } => {
                        kept_record(&self.kept, *unit, key)
                            || !self.left_out.contains(&unit.subtree)
                    }
                    RecordWrite::DeleteRange { unit, .. } => !self.left_out.contains(&unit.subtree),
                })
                .chain(marks)
                .collect();
            // What is dropped with the batch leaves before anything is
            // moved, entered or written, wherever it stands among the
            // subtrees, and what is moved goes before anything is entered.
            let drops = self.drops.iter().map(StatedDrop::write);
            // What is removed under a subtree if it is entered is said of
            // each such subtree that the batch hands a write for.
            let handed: HashSet<Subtree> = match self.removing.is_empty() {
                true => HashSet::new(),
                false => (merks.iter().map(|merk| merk.subtree))
                    .chain(records.iter().map(|record| record.unit().subtree))
                    .collect(),
            };
            let removing = (self.removing.iter())
                .filter(|subtree| handed.contains(subtree))
                .map(|subtree| SubtreeWrite::RemoveIfEntered { subtree: *subtree });
            let moves = self.moved.iter().map(|moved| SubtreeWrite::Move {
                from: moved.from,
                to: moved.to,
                host: HostPut {
                    subtree: moved.above,
                    key: &moved.key,
                    position: moved.position,
                },
                read: moved.read,
                below: &moved.below,
            });
            // What the batch is said to find not under a node is held
            // before anything of it is laid out.
            let elsewhere = (self.not_under.iter()).map(|(subtree, above, key)| {
                let (subtree, above) = (*subtree, *above);
                let host = HostNode {
                    subtree: above,
                    key,
                };
                SubtreeWrite::NotUnder { subtree, host }
            });
            let subtrees: Vec<SubtreeWrite<'_>> = elsewhere
                .chain(drops)
                .chain(moves)
                .chain(removing)
                .chain(batch.subtrees.iter().copied())
                .collect();
            let mut written = run(&Batch {
                records: &records,
                merks: &merks,
                subtrees: &subtrees,
            })?;
            // A Merk that was left out wrote no node, and has its place
            // among the Merks of the batch all the same.
            if written.locations.len() == merks.len() && merks.len() < stays.len() {
                let mut handed = std::mem::take(&mut written.locations).into_iter();
                written.locations = (stays.iter())
                    .map(|stays| match stays {
                        true => handed.next().unwrap_or_default(),
                        false => Vec::new(),
                    })
                    .collect();
            }
            Ok(written)
        })
    }

    /// The element that was said to host the Merk since the batch was
    /// settled ([`LigninSettled::host`]), and with none said, the one
    /// that the handle of the Merk named ([`LigninSubtree::host`]), if
    /// nothing was said of that element since.
    fn host_of(&self, merk: Subtree) -> Option<LigninHost> {
        if self.stops.contains(&merk) && !self.holds {
            return None;
        }
        if let Some((subtree, key, hosted)) = self.hosts.of_merk(&merk) {
            return Some(LigninHost {
                subtree: *subtree.as_bytes(),
                key: key.clone(),
                hosted: hosted.iter().map(|hosted| *hosted.as_bytes()).collect(),
            });
        }
        let named = self.written.get(merk.as_bytes())?.host.clone()?;
        let since = self.hosts.hosted(Subtree::new(named.subtree), &named.key);
        since.is_none().then_some(named)
    }

    fn holds(&self) -> bool {
        self.holds
    }
}

/// What a settled batch holds for the node under a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LigninOutcome<'a> {
    /// It puts the node, with this value where the put states one.
    Put(Option<&'a [u8]>),
    /// It removes the node.
    Removed,
}

impl LigninSettled {
    fn new(
        resolved: Resolved<Charge>,
        marks: Marks,
        laid: Vec<Laid>,
        pending: OperationCost,
    ) -> Self {
        // A subtree whose every write a later operation of the batch took
        // back is written into no more. A record that its handle keeps
        // outside its subtree is a write into no subtree for this:
        // neither into the handle's, nor into the one it is kept under.
        let kept = marks.kept;
        let live: BTreeSet<Prefix> = match kept.is_empty() {
            // No record is kept outside its subtree: a subtree is written
            // into where the batch holds an outcome under it.
            true => (resolved.units())
                .map(|unit| *unit.subtree.as_bytes())
                .collect(),
            false => (resolved.outcomes())
                .filter(|outcome| !kept_record(&kept, outcome.unit, outcome.key))
                .map(|outcome| *outcome.unit.subtree.as_bytes())
                .collect(),
        };
        let mut live = live;
        live.extend(laid.iter().map(|laid| laid.prefix));
        let mut written = marks.written;
        written.retain(|prefix, _| live.contains(prefix));
        let (mut merks, mut paths) = (marks.merks, marks.paths);
        merks.retain(|prefix, _| live.contains(prefix));
        paths.retain(|prefix, _| live.contains(prefix));
        Self {
            resolved,
            laid,
            refused: None,
            unlaid: marks.unlaid,
            written,
            moves: marks.moves,
            absent: marks.absent,
            converted: marks.converted.into_values().collect(),
            pending,
            two_hosts: marks.two_hosts.iter().any(|prefix| live.contains(prefix)),
            hosts: Hosts::default(),
            stops: BTreeSet::new(),
            holds: marks.holds_hosts,
            over_trees: marks.over_trees,
            tree_reads: marks.tree_reads,
            moved: Vec::new(),
            merks,
            paths,
            held: marks.held,
            drops: Once::default(),
            left_out: BTreeSet::new(),
            kept,
            left_behind: Once::default(),
            restated: Vec::new(),
            removing: BTreeSet::new(),
            not_under: Once::default(),
        }
    }

    /// The nodes that the batch puts with a stated value, of those that a
    /// handle staged a put of, with a stated value, after it had loaded the
    /// node with the element of a tree as its value, or after it had read
    /// such an element under the node's key where it staged the put
    /// (`LigninNodeStore::note_trees_under`): each by its subtree and its
    /// key. That read is made for a writer that began with no node, in a
    /// subtree that is entered as that of a tree which keeps flat records
    /// and has a node, of the keys that the handle has not loaded, in what
    /// its transaction shows at the staging. What such an element hosted
    /// is not the new element's, unless that is the same tree written
    /// again, and the store does not know which: whoever applies the batch
    /// looks at what the node hosts and drops what the new element does
    /// not host ([`Self::drop_subtree`]).
    pub fn over_trees(&self) -> impl Iterator<Item = (&[u8; 32], &[u8])> {
        let stated = |(subtree, key): &(&[u8; 32], &[u8])| {
            matches!(self.node(subtree, key), Some(LigninOutcome::Put(Some(_))))
        };
        let nodes = self.over_trees.iter();
        nodes
            .map(|(subtree, key)| (subtree, key.as_slice()))
            .filter(stated)
    }

    /// Whether a change set of the Merk `prefix` in the batch is of a
    /// writer that began with no node, as the writer of a tree that the
    /// same batch makes does. The first change set of nodes that a
    /// handle stages decides it, for that one and every later one of the
    /// handle: it puts nodes, removes none, and every node it puts is new
    /// to the Merk as its writer has it, which Merk says with the cost of
    /// each put (`KeyValueStorageCost::new_node`). A change set that a
    /// handle stages after it took in an application of the Merk
    /// ([`LigninNodeStore::take_locations`](super::LigninNodeStore::take_locations))
    /// is of no such writer: it writes on what that application left.
    ///
    /// The first change set of a Merk that was opened with a root puts
    /// that root or removes it, and a root that was read is no new node.
    /// What the writer of a Merk with no node asked the store for by a
    /// key, where the transaction holds a node under the prefix, does not
    /// count: that node is not one of its Merk.
    ///
    /// It says what a writer stated and nothing else: where the first
    /// change set of nodes that a handle stages removes none and puts
    /// only nodes that came with the cost of a new node, through a handle
    /// of a prefix under which the transaction holds a Merk, the answer
    /// is that of a writer that began with no node, whoever made it. What
    /// to make of the answer is up to whoever applies the batch.
    pub fn began_empty(&self, prefix: &[u8; 32]) -> bool {
        self.merks.get(prefix).copied().unwrap_or(false)
    }

    /// Whether a handle staged nodes of the Merk `prefix` into the batch,
    /// to put or to remove, where the batch still holds a write for the
    /// subtree.
    pub fn writes_merk(&self, prefix: &[u8; 32]) -> bool {
        self.merks.contains_key(prefix)
    }

    /// Whether the root that the batch states for the Merk `prefix` is
    /// none: a handle staged nodes of the Merk into the batch, and the
    /// last operation that did left it with no node. It is of what the
    /// batch holds, whatever whoever applies it leaves out of it
    /// ([`Self::leave_out`]).
    pub fn empties(&self, prefix: &[u8; 32]) -> bool {
        if let Some(laid) = laid_of(&self.laid, prefix) {
            return laid.root == RootWrite::Set(None);
        }
        let subtree = Subtree::new(*prefix);
        self.resolved.with_batch(|batch| {
            let mut merks = batch.merks.iter().filter(|merk| merk.subtree == subtree);
            merks.any(|merk| matches!(merk.root, RootPut::Set(None)))
        })
    }

    /// Whether a handle that staged into the batch dropped or cleared
    /// the subtree `prefix`, where the batch still holds that statement.
    pub fn leaves(&self, prefix: &[u8; 32]) -> bool {
        if !self.resolved.leaves() {
            return false;
        }
        let subtree = Subtree::new(*prefix);
        self.resolved.with_batch(|batch| {
            let mut leaving = batch.subtrees.iter().filter(|write| write.leaves());
            leaving.any(|write| write.subtree() == subtree)
        })
    }

    /// The nodes that the batch removes, each by its subtree and its key.
    /// What the element of a tree hosted leaves with its node, and the
    /// store does not know which nodes hold such an element: whoever
    /// applies the batch looks at what the directory has under each and
    /// drops it ([`Self::drop_subtree`]).
    pub fn removed_nodes(&self) -> impl Iterator<Item = ([u8; 32], &[u8])> {
        let laid = self.laid.iter().flat_map(|laid| {
            let removed = laid.removed.iter();
            removed.map(move |(key, _)| (laid.prefix, key.as_slice()))
        });
        let resolved = self.resolved.outcomes().filter_map(|outcome| {
            let node = matches!(outcome.write, Staged::NodeRemoved);
            node.then(|| (*outcome.unit.subtree.as_bytes(), outcome.key))
        });
        resolved.chain(laid)
    }

    /// The subtree of each node and each record that the batch puts, in
    /// any column: a subtree once for each put. A root-key record that
    /// its handle keeps outside its subtree is a put into none.
    pub fn put_into(&self) -> impl Iterator<Item = [u8; 32]> + '_ {
        let puts = (self.resolved.outcomes()).filter(|outcome| {
            outcome.is_put() && !kept_record(&self.kept, outcome.unit, outcome.key)
        });
        let laid = (self.laid.iter()).flat_map(|laid| laid.nodes.iter().map(move |_| laid.prefix));
        puts.map(|outcome| *outcome.unit.subtree.as_bytes())
            .chain(laid)
    }

    /// The path that the handle which wrote into the subtree `prefix` was
    /// opened by, if it was told one
    /// ([`LigninNodeStore::at_path`](super::LigninNodeStore::at_path)).
    pub fn path(&self, prefix: &[u8; 32]) -> Option<&[Vec<u8>]> {
        self.paths.get(prefix).map(Vec::as_slice)
    }

    /// Drops the subtree `prefix` with every subtree below it, with this
    /// batch and before its other writes, as
    /// [`LigninBatch::drop_subtree`] does for a batch that is not settled
    /// yet. The batch removes the element that hosted the subtree, or
    /// writes it without the subtree, which is said of that element
    /// ([`Self::host`]); a subtree that the batch also writes is entered
    /// again with it ([`Self::apply`]). The nodes of a dropped subtree are charged
    /// nothing by the drop: what their removal is charged is what the
    /// batch was settled with, the removals that a clear of the subtree
    /// staged among it ([`Self::leave_out`]).
    pub fn drop_subtree(&mut self, prefix: &[u8; 32]) {
        self.state_drop(StatedDrop {
            subtree: Subtree::new(*prefix),
            under: None,
            read: None,
            if_entered: false,
        });
    }

    /// Drops the subtree `prefix` as [`Self::drop_subtree`] does, as the
    /// subtree that whoever applies the batch found entered under the
    /// node `key` of the subtree `above`
    /// (`lignindb::txn::SubtreeWrite::DropUnder`): the transaction
    /// refuses the batch where the subtree is entered under another node
    /// or under none when the batch is laid out, as it does where the
    /// subtree is not entered.
    ///
    /// With `dated`, the drop is dated at the read of that node, as the
    /// handle that put or removed it first read it ([`Self::move_as`]):
    /// a commit beside the transaction that wrote the node since refuses
    /// the batch as a conflict. A node that no handle of the batch read
    /// as the element of a tree gives the drop no date.
    pub fn drop_under(&mut self, prefix: &[u8; 32], above: &[u8; 32], key: &[u8], dated: bool) {
        let read = self.tree_reads.get(&(*above, key.to_vec()));
        self.state_drop(StatedDrop {
            subtree: Subtree::new(*prefix),
            under: Some((Subtree::new(*above), key.to_vec())),
            read: read.filter(|_| dated).map(|read| read.handle()),
            if_entered: false,
        });
    }

    /// Drops the subtree `prefix` with every subtree below it, with this
    /// batch and before its other writes, if it is entered under the
    /// node `key` of the subtree `above` when the batch is laid out
    /// (`lignindb::txn::SubtreeWrite::DropIfEntered`). Where it is not,
    /// nothing is dropped and nothing refused. The transaction refuses a
    /// batch that also hands it a write for the subtree: whoever states
    /// this leaves those out ([`Self::leave_out`]).
    pub fn drop_if_entered(&mut self, prefix: &[u8; 32], above: &[u8; 32], key: &[u8]) {
        self.state_drop(StatedDrop {
            subtree: Subtree::new(*prefix),
            under: Some((Subtree::new(*above), key.to_vec())),
            read: None,
            if_entered: true,
        });
    }

    fn state_drop(&mut self, drop: StatedDrop) {
        self.unlay();
        self.drops.state(drop.subtree, drop);
    }

    /// How many change sets the batch keeps beside its resolved batch.
    #[cfg(test)]
    pub(super) fn kept_beside(&self) -> usize {
        self.laid.len()
    }

    /// Puts the change sets that the batch keeps beside its resolved
    /// batch into that one, each as the operation it was staged in
    /// ([`Laid::stage`]): whoever applies the batch states something
    /// that changes what the batch hands over, and that is made of the
    /// resolved batch. Where that batch refuses them, the batch is
    /// refused with that where it is applied.
    fn unlay(&mut self) {
        if self.laid.is_empty() {
            return;
        }
        self.unlaid = true;
        let laid = std::mem::take(&mut self.laid);
        let held = &mut self.held;
        let staged = self.resolved.stage_more(|batch| {
            for laid in laid {
                laid.stage(batch, held);
            }
        });
        if let Err(refused) = staged {
            self.refused.get_or_insert(refused);
        }
    }

    /// Says that what the batch removes under the subtree `prefix` is
    /// removed if the subtree is entered when the batch is laid out
    /// (`lignindb::txn::SubtreeWrite::RemoveIfEntered`), and is no write
    /// of a page, and no refusal, where it is not. The removals are keys
    /// of the transaction's conflict rule either way. It is said of a
    /// subtree for which the batch removes alone
    /// ([`Self::removes_alone`]).
    pub fn remove_if_entered(&mut self, prefix: &[u8; 32]) {
        self.unlay();
        self.removing.insert(Subtree::new(*prefix));
    }

    /// Whether the writes that the batch holds for the subtree `prefix`
    /// are removals alone: it puts no node and no record under it, and
    /// states no root key for its Merk.
    pub fn removes_alone(&self, prefix: &[u8; 32]) -> bool {
        let puts =
            |laid: &Laid| !laid.nodes.is_empty() || matches!(laid.root, RootWrite::Set(Some(_)));
        if laid_of(&self.laid, prefix).is_some_and(puts) {
            return false;
        }
        let subtree = Subtree::new(*prefix);
        let mut puts = self.resolved.outcomes().filter(|outcome| outcome.is_put());
        if puts.any(|outcome| outcome.unit.subtree == subtree) {
            return false;
        }
        self.resolved.with_batch(|batch| {
            let roots = |merk: &MerkWrite<'_>| {
                merk.subtree == subtree && matches!(merk.root, RootPut::Set(Some(_)))
            };
            !batch.merks.iter().any(roots)
        })
    }

    /// Says that the batch hands the transaction none of the writes it
    /// holds for the subtree `prefix`, in any column: whoever applies
    /// the batch found nothing for them to be applied to. They are
    /// charged all the same, as the batch was settled with them, which is
    /// what the removal of a tree's records one by one is charged
    /// (`cost-model.md`, section 15.4).
    ///
    /// A root-key record that a handle keeps outside its subtree
    /// ([`LigninNodeStore::root_key_kept_in`](super::LigninNodeStore::root_key_kept_in))
    /// is none of them, neither for the handle's subtree nor for the one
    /// it is kept under: the batch hands it over.
    pub fn leave_out(&mut self, prefix: &[u8; 32]) {
        self.unlay();
        self.left_out.insert(Subtree::new(*prefix));
    }

    /// Takes back every statement of [`Self::drop_subtree`],
    /// [`Self::drop_under`], [`Self::drop_if_entered`],
    /// [`Self::leave_out`], [`Self::remove_if_entered`],
    /// [`Self::not_under`] and
    /// [`Self::leave_behind`]: the batch drops what its handles staged a
    /// drop of, hands over every write it holds as it is, and is applied
    /// with no mark.
    pub fn forget_drops(&mut self) {
        self.drops.clear();
        self.left_out.clear();
        self.left_behind.clear();
        self.removing.clear();
        self.not_under.clear();
    }

    /// Says that the subtree `prefix` is not entered under the node `key`
    /// of the subtree `above` when the batch is laid out
    /// (`lignindb::txn::SubtreeWrite::NotUnder`): where it is, the
    /// transaction refuses the batch as a conflict
    /// (`lignindb::txn::BatchError::EnteredSince`). Whoever says it found
    /// the subtree under another node, under none or not entered, and
    /// hands a write over for it as it found it. It is no write, and can
    /// be said in a batch that holds none for the subtree. Said of one
    /// subtree with two nodes, both are handed to the transaction, which
    /// refuses a batch that names a subtree so twice.
    pub fn not_under(&mut self, prefix: &[u8; 32], above: &[u8; 32], key: &[u8]) {
        let stated = (Subtree::new(*prefix), Subtree::new(*above), key.to_vec());
        self.unlay();
        self.not_under.state(stated.clone(), stated);
    }

    /// States that what the batch is applied with leaves a record of
    /// `keyspace` behind under `prefix` on an engine that drops a subtree
    /// when its drop is drained: a subtree that is dropped flat with the
    /// batch ([`Self::drop_subtree`]) held one there. The batch is then
    /// applied with the mark of the prefix and the keyspace
    /// ([`left_behind_key`](super::left_behind_key)): one record with no
    /// value, in the aux keyspace of the subtree `home`, which has to be
    /// entered, put after the writes of the batch. The mark is charged
    /// nothing, is a write into no subtree for the batch
    /// ([`Self::written`], [`Self::put_into`]), and is handed over
    /// whatever the batch leaves out ([`Self::leave_out`]). A cursor of a
    /// handle that was told `home` counts it as one record beside its
    /// subtree
    /// ([`LigninNodeStore::left_behind_in`](super::LigninNodeStore::left_behind_in)),
    /// from this batch on in the transaction that takes it.
    ///
    /// Nothing is stated for the roots keyspace, which has no marks.
    /// [`Self::forget_drops`] takes the statements back.
    pub fn leave_behind(&mut self, home: &[u8; 32], keyspace: Keyspace, prefix: &[u8; 32]) {
        let Some(key) = super::left_behind_key(keyspace, prefix) else {
            return;
        };
        let mark = (Subtree::new(*home), key);
        self.unlay();
        self.left_behind.state(mark.clone(), mark);
    }

    /// What the batch holds for the records of `keyspace` of the subtree
    /// `prefix`, each by its key: a put, of a record with its value and
    /// of a node with the value it states, or a removal. In the data
    /// keyspace the nodes and the flat records.
    pub fn held(
        &self,
        keyspace: Keyspace,
        prefix: &[u8; 32],
    ) -> impl Iterator<Item = (&[u8], LigninOutcome<'_>)> {
        let unit = Unit::new(column(keyspace), Subtree::new(*prefix));
        let held = self.resolved.outcomes_of(unit);
        // The nodes that are kept beside the resolved batch are of the
        // data keyspace, of which that batch then holds nothing.
        let laid = match keyspace {
            Keyspace::Data => laid_of(&self.laid, prefix),
            Keyspace::Aux | Keyspace::Roots | Keyspace::Meta => None,
        };
        let laid = laid.into_iter().flat_map(Laid::outcomes);
        let held = held.map(|outcome| {
            let write = match outcome.write {
                Staged::Record(value) => LigninOutcome::Put(Some(value)),
                Staged::Node(node) => LigninOutcome::Put(node.value.as_deref()),
                Staged::Removed | Staged::NodeRemoved => LigninOutcome::Removed,
            };
            (outcome.key, write)
        });
        held.chain(laid)
    }

    /// States a move that the batch was told of
    /// ([`LigninBatch::move_subtree`]), for the transaction to make it
    /// with the batch (`lignindb::txn::SubtreeWrite::Move`): after the
    /// batch's drops and before anything is entered or written. Whoever
    /// applies the batch says what the subtree directory holds of the
    /// subtree: the element that hosts it, the key that element has
    /// afterwards, and which of the batch's pairs are of subtrees below
    /// it. It also says what the node under the new key hosts
    /// ([`Self::host`]).
    ///
    /// The move is dated at the read of the node that hosts the subtree
    /// before, as the handle that put or removed that node first read it:
    /// a commit beside the transaction that wrote the node since refuses
    /// the batch as a conflict.
    pub fn move_as(&mut self, moved: &LigninMove) {
        let subtree = |prefix: &Prefix| Subtree::new(*prefix);
        let host = (moved.above, moved.old_key.clone());
        self.unlay();
        self.moved.push(StatedMove {
            from: subtree(&moved.from),
            to: subtree(&moved.to),
            above: subtree(&moved.above),
            key: moved.new_key.clone(),
            position: moved.position,
            read: self.tree_reads.get(&host).map(|read| read.handle()),
            below: (moved.below.iter())
                .map(|(from, to)| (subtree(from), subtree(to)))
                .collect(),
        });
    }

    /// Takes back every statement of [`Self::move_as`].
    pub fn forget_moves(&mut self) {
        self.moved.clear();
    }

    /// States `subtree` anew with the batch, as [`LigninBatch::convert`]
    /// does for a batch that is not settled: a tree of `tree_type`, at
    /// the place its prefix has in
    /// [`LigninHost::hosted`](super::LigninHost::hosted) among the
    /// subtrees of its host.
    ///
    /// Whoever applies the batch knows where an element names its
    /// subtrees once the batch is applied, which no handle does. The
    /// subtree is entered before the batch, which neither enters nor
    /// drops nor clears it, by its own writes or by what it was told
    /// ([`Self::drop_subtree`], the enters of [`Self::apply`]): the
    /// transaction refuses a batch that does. Subtrees of one element
    /// that change places are stated with one batch, the one that puts
    /// the node of the element. Of two statements of one subtree the
    /// later stands, and one that is made here stands over one that a
    /// handle staged ([`Self::states_anew`]).
    pub fn state_anew(&mut self, subtree: &LigninSubtree, tree_type: &[u8]) -> Result<(), Error> {
        let stated = converting(subtree, tree_type)?;
        self.restated
            .retain(|known| changed(known) != &subtree.prefix);
        self.restated.push(stated);
        Ok(())
    }

    /// Takes back every statement of [`Self::state_anew`]: the batch
    /// states anew what its handles staged a statement of.
    pub fn forget_stated(&mut self) {
        self.restated.clear();
    }

    /// Whether a handle that staged into the batch stated the subtree
    /// `prefix` anew ([`LigninBatch::convert`]).
    pub fn states_anew(&self, prefix: &[u8; 32]) -> bool {
        self.converted
            .iter()
            .any(|stated| changed(stated) == prefix)
    }

    /// Whether one of the statements of subtrees that were staged into
    /// the resolved batch, its enters, drops, clears and moves, is as
    /// `named` says.
    fn stages(&self, named: impl Fn(&SubtreeWrite<'_>) -> bool) -> bool {
        let resolved = &self.resolved;
        let any = !resolved.enters().is_empty() || resolved.leaves() || resolved.moves();
        any && resolved.with_batch(|batch| batch.subtrees.iter().any(named))
    }

    /// Whether the batch holds a statement of the subtree `prefix`:
    /// something that was staged into it says that the subtree is
    /// entered, dropped, cleared, stated anew or moved away, or that
    /// another subtree is moved to the prefix. An enter of the subtree
    /// is not put off to such a batch ([`Self::apply_kept`]); of these
    /// statements, the transaction refuses an enter beside a move away
    /// from the prefix or to it. What whoever applies the batch said of
    /// a subtree since ([`Self::drop_subtree`], [`Self::state_anew`]) is
    /// none.
    pub(super) fn states(&self, prefix: &Prefix) -> bool {
        let subtree = Subtree::new(*prefix);
        let named = |write: &SubtreeWrite<'_>| {
            let arrives = write.moving().is_some_and(|moving| moving.to == subtree);
            write.subtree() == subtree || arrives
        };
        self.states_anew(prefix)
            || (self.moves.iter()).any(|(from, to)| from == prefix || to == prefix)
            || self.stages(named)
    }

    /// Whether the batch needs the subtree `prefix` entered where it is
    /// applied: it holds a write of a key of it ([`Self::written`]), it
    /// says that the subtree is entered, dropped, cleared, stated anew
    /// or moved away, or it enters a subtree under an element of it. A
    /// move of another subtree to the prefix is no need of it: the move
    /// brings the entry.
    pub(super) fn needs(&self, prefix: &Prefix) -> bool {
        let subtree = Subtree::new(*prefix);
        let named = |write: &SubtreeWrite<'_>| {
            let host = write.entering().and_then(|entering| entering.host);
            write.subtree() == subtree || host.is_some_and(|host| host.subtree == subtree)
        };
        self.written.contains_key(prefix)
            || self.states_anew(prefix)
            || self.moves.iter().any(|(from, _)| from == prefix)
            || self.stages(named)
    }

    /// Whether handles that staged into the batch named two different
    /// elements as the host of one subtree the batch holds a write for,
    /// or one element with two different first subtrees.
    /// [`Self::written`] has the later of the two; the store does not
    /// choose between them, and whoever applies the batch may refuse it.
    pub fn names_two_hosts(&self) -> bool {
        self.two_hosts
    }

    /// Says which Merks the element `host` hosts once the batch is
    /// applied, by position, in the place of what the handles that staged
    /// into the batch said of it ([`LigninSubtree::host`]): the node of
    /// the element names them if the batch puts it, and each of them that
    /// the batch writes is anchored if it does not.
    ///
    /// A handle knows the one subtree it is of. Whoever applies the batch
    /// knows the element as the batch leaves it, and says here what an
    /// element hosts that hosts more than the subtree of its own path. Of
    /// two statements of one element the later stands.
    pub fn host(&mut self, host: &LigninHost) {
        self.unlay();
        let hosted = host.hosted.iter().copied().map(Subtree::new).collect();
        (self.hosts).say(Subtree::new(host.subtree), &host.key, hosted);
    }

    /// Takes back every statement of [`Self::host`]: each element hosts
    /// what the handles that staged into the batch said.
    pub fn forget_hosts(&mut self) {
        self.hosts.clear();
    }

    /// Says that the batch stops at the Merk `merk`: it writes nodes of
    /// the Merk, and the node of the element that hosts it is written by
    /// a later write of the transaction and by no batch of its group
    /// (`tree-layout.md` T3). The Merk is handed over anchored, in a
    /// group of more than one batch too: no batch holds its element for
    /// it (`node-store.md`, "A batch that stops below an element"), and
    /// whoever applies the batch has marked that element pending.
    pub fn stop_at(&mut self, merk: &[u8; 32]) {
        self.stops.insert(Subtree::new(*merk));
    }

    /// Takes back every statement of [`Self::stop_at`].
    pub fn forget_stops(&mut self) {
        self.stops.clear();
    }

    /// Has the batch hold the element of each Merk that it hands over
    /// anchored, those it stops at among them ([`Self::stop_at`]), and
    /// also where it is applied by itself: the node of the element and
    /// the node above it are put again as the transaction holds them,
    /// and the Merk is anchored no more, as in a batch of a group of
    /// several. It is what a caller says of batches that the tree pages
    /// refused for a page with no room ([`LigninEntryRefused::NoRoom`])
    /// before it applies them again: a root that the write holds the
    /// element of can leave its page. The element keeps its value, and
    /// its mark where it has one.
    pub fn hold_hosts(&mut self) {
        self.holds = true;
    }

    /// The storage cost of the batch, which is owed once the transaction
    /// took its writes.
    pub fn pending_cost(&self) -> &OperationCost {
        &self.pending
    }

    /// Whether the batch holds nothing for the transaction: no write of
    /// a handle that staged into it, no subtree that such a handle moves
    /// or states anew, and no drop or statement anew that whoever
    /// applies it said ([`Self::drop_subtree`], [`Self::state_anew`]).
    /// What [`Self::leave_out`] takes from a batch does not make it
    /// empty, and a mark that it is applied with
    /// ([`Self::leave_behind`]) is nothing that it holds.
    pub fn is_empty(&self) -> bool {
        let stated = self.converted.is_empty() && self.restated.is_empty();
        let told = self.drops.is_empty();
        let nothing = self.resolved.is_empty() && self.laid.is_empty();
        nothing && self.moves.is_empty() && stated && told
    }

    /// The subtrees the batch moves, each with the prefix it goes to, in
    /// the order they were said ([`LigninBatch::move_subtree`]).
    pub fn moves(&self) -> &[([u8; 32], [u8; 32])] {
        &self.moves
    }

    /// Whether a handle of the batch that put or removed the node `key`
    /// of the Merk `above` first read it as the element of a tree: a drop
    /// under that node, and a move from under it, can be dated at that
    /// read ([`Self::drop_under`], [`Self::move_as`]).
    pub fn read_as_tree(&self, above: &[u8; 32], key: &[u8]) -> bool {
        self.tree_reads.contains_key(&(*above, key.to_vec()))
    }

    /// The subtrees that the walk of a move found none of, each with the
    /// prefix it was to go to, in the order they were said
    /// ([`LigninBatch::move_of_none`]).
    pub fn moves_of_none(&self) -> &[([u8; 32], [u8; 32])] {
        &self.absent
    }

    /// The nodes that the batch puts in the Merk `prefix` with a stated
    /// value: each by its key, with that value.
    pub fn stated(&self, prefix: &[u8; 32]) -> impl Iterator<Item = (&[u8], &[u8])> {
        // A node is a record of the data column.
        let nodes = (self.resolved).outcomes_of(Unit::data(Subtree::new(*prefix)));
        let laid = laid_of(&self.laid, prefix).into_iter().flat_map(|laid| {
            let nodes = laid.nodes.iter();
            nodes.filter_map(|(node, _)| match &node.value {
                ValueWrite::Stated(value) => Some((node.key.as_slice(), value.as_slice())),
                ValueWrite::Kept => None,
            })
        });
        let nodes = nodes.filter_map(|outcome| match outcome.write {
            Staged::Node(node) => Some((outcome.key, node.value.as_deref()?)),
            _ => None,
        });
        nodes.chain(laid)
    }

    /// The nodes that the batch puts with a stated value, in every Merk:
    /// each by its subtree and its key, with that value. Those of one
    /// Merk come in the order of [`Self::stated`]. Whoever needs the
    /// nodes of many Merks reads the batch once by this.
    pub fn stated_nodes(&self) -> impl Iterator<Item = ([u8; 32], &[u8], &[u8])> {
        let laid = self.laid.iter().flat_map(|laid| {
            let nodes = laid.nodes.iter();
            nodes.filter_map(move |(node, _)| match &node.value {
                ValueWrite::Stated(value) => {
                    Some((laid.prefix, node.key.as_slice(), value.as_slice()))
                }
                ValueWrite::Kept => None,
            })
        });
        let resolved = (self.resolved.outcomes()).filter_map(|outcome| match outcome.write {
            Staged::Node(node) => {
                let subtree = *outcome.unit.subtree.as_bytes();
                Some((subtree, outcome.key, node.value.as_deref()?))
            }
            _ => None,
        });
        resolved.chain(laid)
    }

    /// The subtrees the batch holds a write for, in any column, each as
    /// the handle that staged the write named it: with the element that
    /// hosts it, and only the subtrees of which a write is left: one
    /// whose every write a later operation of the batch took back is
    /// none. A root-key record that its handle keeps outside its subtree
    /// ([`LigninNodeStore::root_key_kept_in`](super::LigninNodeStore::root_key_kept_in))
    /// is no write for the handle's subtree here, nor for the subtree it
    /// is kept under, and a change set that held nothing but such a
    /// record named its handle's subtree to nobody.
    pub fn written(&self) -> impl Iterator<Item = &LigninSubtree> {
        self.written.values()
    }

    /// Whether the batch itself enters the subtree `prefix`.
    pub fn enters(&self, prefix: &[u8; 32]) -> bool {
        self.resolved.enters().contains(&Subtree::new(*prefix))
    }

    /// Whether the batch itself enters, drops or clears a subtree, or
    /// states one anew: what whoever applies it has entered, dropped or
    /// stated anew with it does not count.
    pub fn writes_directory(&self) -> bool {
        self.resolved.leaves() || !self.resolved.enters().is_empty() || !self.converted.is_empty()
    }

    /// What the batch holds for the node `key` of the Merk under `prefix`,
    /// or `None` if it holds nothing for it.
    pub fn node(&self, prefix: &[u8; 32], key: &[u8]) -> Option<LigninOutcome<'_>> {
        if let Some(laid) = laid_of(&self.laid, prefix) {
            if let Some(node) = laid.node(key) {
                return Some(LigninOutcome::Put(match &node.value {
                    ValueWrite::Stated(value) => Some(value.as_slice()),
                    ValueWrite::Kept => None,
                }));
            }
            return laid.removes(key).then_some(LigninOutcome::Removed);
        }
        match self.resolved.held(Subtree::new(*prefix), key)? {
            Staged::Node(node) => Some(LigninOutcome::Put(node.value.as_deref())),
            Staged::NodeRemoved => Some(LigninOutcome::Removed),
            Staged::Record(_) | Staged::Removed => None,
        }
    }

    /// Applies `parts` to the transaction that `view` writes, in their
    /// order: all of them or nothing. `enters` are subtrees that are
    /// entered with them, each with its tree type as the bytes the
    /// directory keeps: those that a part writes into and that neither the
    /// transaction nor a part has entered, a subtree after the one its
    /// host is in. Each is entered with the part that enters the subtree
    /// its host is in; one that no part holds a write for, with the
    /// first part that puts the node of its host, where that part holds
    /// no statement of it ([`Self::states`]) and no part before that one
    /// needs it entered ([`Self::needs`], or a subtree of `enters` under
    /// an element of it that a part needs); every other with the first
    /// part.
    ///
    /// Each is entered if it is absent (`SubtreeWrite::EnterIfAbsent`): a
    /// subtree that a commit beside the transaction entered since the
    /// caller looked, or enters before the transaction commits, is found
    /// where the write is laid out, and stays as that commit left it. Where
    /// it is entered there as another tree, or under another element, the
    /// write is refused.
    ///
    /// The cost is the storage cost of every part, which is owed only if
    /// the transaction took the writes (`cost-model.md`, B1).
    pub fn apply<'v>(
        mut parts: Vec<Self>,
        view: impl Into<LigninView<'v>>,
        enters: &[(LigninSubtree, Vec<u8>)],
    ) -> CostResult<LigninApplied, Error> {
        Self::apply_kept(&mut parts, view, enters).map_err(|refused| refused.error)
    }

    /// As [`Self::apply`], for a caller that may apply the parts again
    /// where the transaction took none of them. `parts` then holds the
    /// batches that were handed in, and the transaction holds no write of
    /// them; a write scope of the caller's keeps what the application
    /// claimed in it. The refusal says where the transaction refused
    /// them with one of the refusals that [`LigninEntryRefused`] names.
    /// Where the transaction took the batches, `parts` is left with none.
    pub fn apply_kept<'v>(
        parts: &mut Vec<Self>,
        view: impl Into<LigninView<'v>>,
        enters: &[(LigninSubtree, Vec<u8>)],
    ) -> CostResult<LigninApplied, LigninRefused> {
        let mut pending = OperationCost::default();
        for part in parts.iter() {
            pending += part.pending.clone();
        }
        // A move is made as it was stated ([`Self::move_as`]): a pair that
        // the batch was told of and that nobody stated is not made.
        let unstated = |part: &Self| {
            if part.moves.is_empty() {
                return false;
            }
            // Every pair that a stated move is of, or takes along.
            let mut taken: HashSet<(Subtree, Subtree)> = HashSet::new();
            for moved in &part.moved {
                taken.insert((moved.from, moved.to));
                taken.extend(moved.below.iter().copied());
            }
            let stated = |(from, to): &(Prefix, Prefix)| {
                taken.contains(&(Subtree::new(*from), Subtree::new(*to)))
            };
            !part.moves.iter().all(stated)
        };
        if parts.iter().any(unstated) {
            let moving = "lignindb: the move of a subtree that was not stated where its batch is \
                          applied";
            let error = Error::NotSupported(moving.to_owned());
            return Err(LigninRefused { error, entry: None })
                .wrap_with_cost(MODEL.batch_written(pending, false));
        }
        // A subtree is entered by the part that enters the subtree its
        // host is in, or that the enter of that one goes with. One that
        // no part holds a write for is entered for its host alone, by
        // the first part that puts the node of the host, where that part
        // holds no statement of it and no part before that one needs it
        // entered: what that part drops or states anew has left the
        // place by then. Every other is entered by the first part.
        //
        // The first part that needs each of them entered: for itself,
        // or for a subtree under an element of it, which comes after it.
        let mut needed: Vec<Option<usize>> = (enters.iter())
            .map(|(subtree, _)| parts.iter().position(|part| part.needs(&subtree.prefix)))
            .collect();
        // The first of `enters` that is of each subtree.
        let mut first: HashMap<Prefix, usize> = HashMap::with_capacity(enters.len());
        for (at, (subtree, _)) in enters.iter().enumerate() {
            first.entry(subtree.prefix).or_insert(at);
        }
        // The one of `enters` before the one at `at` that is of `above`.
        let before =
            |at: usize, above: &Prefix| first.get(above).copied().filter(|given| *given < at);
        for at in (0..enters.len()).rev() {
            let above = enters[at].0.host.as_ref().map(|host| host.subtree);
            let parent = above.and_then(|above| before(at, &above));
            if let (Some(parent), Some(need)) = (parent, needed[at]) {
                needed[parent] = Some(needed[parent].map_or(need, |known| known.min(need)));
            }
        }
        let mut entered_by: Vec<usize> = Vec::with_capacity(enters.len());
        for (at, (subtree, _)) in enters.iter().enumerate() {
            let above = subtree.host.as_ref().map(|host| host.subtree);
            let part = above.and_then(|above| {
                let own = parts.iter().position(|part| part.enters(&above));
                let given = before(at, &above).map(|given| entered_by[given]);
                own.or(given)
            });
            let for_its_host = || {
                let host = subtree.host.as_ref()?;
                let prefix = &subtree.prefix;
                if parts.iter().any(|part| part.written.contains_key(prefix)) {
                    return None;
                }
                let puts = |part: &Self| {
                    let node = part.node(&host.subtree, &host.key);
                    matches!(node, Some(LigninOutcome::Put(_)))
                };
                let put = parts.iter().position(puts)?;
                let earlier = needed[at].is_some_and(|need| need < put);
                (!earlier && !parts[put].states(prefix)).then_some(put)
            };
            entered_by.push(part.or_else(for_its_host).unwrap_or(0));
        }
        let mut entry = None;
        let applied = (enters.iter().zip(entered_by))
            .map(|((subtree, tree_type), part)| Ok((part, entering(subtree, tree_type, true)?)))
            .collect::<Result<Vec<_>, _>>()
            .and_then(|mut changes| {
                // What a part states anew goes with that part: what its
                // handles staged, and what was said of it since, which
                // stands over a statement of the handles.
                for (at, part) in parts.iter().enumerate() {
                    let since = |stated: &&SubtreeChange| {
                        let mut later = part.restated.iter();
                        !later.any(|later| changed(later) == changed(stated))
                    };
                    let staged = part.converted.iter().filter(since);
                    let stated = staged.chain(&part.restated).cloned();
                    changes.extend(stated.map(|stated| (at, stated)));
                }
                let batches: Vec<&dyn BatchPart> =
                    parts.iter().map(|part| part as &dyn BatchPart).collect();
                view.into().0.apply_parts(&batches, &changes, &mut entry)
            });
        match applied {
            Ok(written) => {
                let mut applied = LigninApplied::default();
                for (part, written) in parts.drain(..).zip(written) {
                    applied.take_in(part.resolved, part.laid, written);
                }
                Ok(applied).wrap_with_cost(MODEL.batch_written(pending, true))
            }
            Err(error) => Err(LigninRefused { error, entry })
                .wrap_with_cost(MODEL.batch_written(pending, false)),
        }
    }
}

/// Batches of which a transaction took none ([`LigninSettled::apply_kept`]).
#[derive(Debug)]
pub struct LigninRefused {
    /// Why, as [`LigninSettled::apply`] answers it.
    pub error: Error,
    /// The entry of a subtree as the transaction found it, where it
    /// refused the batches with `NotEntered` or `EnteredOtherwise`; that
    /// the tree pages had no room, where they refused them so; and
    /// `None` with any other refusal.
    pub entry: Option<LigninEntryRefused>,
}

/// Feeds `charge` one charge of a moved record: a put or a delete of a
/// data record, with the writer's cost.
fn charge_moved(charge: &mut BatchCharge, attached: Charge) -> Result<(), Error> {
    match attached {
        Charge::Put(put) => charge.put_staged(&put).map_err(cost_refused),
        Charge::Delete(Some(cost)) => {
            charge.delete(cost);
            Ok(())
        }
        Charge::Delete(None) => Err(Error::CorruptedState(
            "a record of a moved subtree is cleared with no cost",
        )),
    }
}

/// Feeds `charge` every outcome of the batch: the keyspaces in the order
/// of the cost rules, and within each the writes by stored key. A put
/// adds what was worked out for it where it was staged, a delete is
/// charged here.
///
/// The charges of moved records (`moved`) are charges of data records
/// that no outcome of the batch stands for. They take their place among
/// the outcomes by stored key, as the puts and deletes of the copy have
/// it in a storage batch (`cost-model.md` B1). A batch that holds a write
/// of its own under the stored key of one of them is refused.
///
/// A record that its handle keeps outside its subtree (`kept`: by the
/// subtree it is kept under, the key it has there) is charged as the
/// record of its subtree that it is for its writer: by its own key, and
/// in the place that its own stored key has among the records of its
/// keyspace, which is where a storage batch has it. The order is part of
/// the charge: what a batch is charged before a put that is refused for
/// its cost, and the sum of the bytes that removals free.
fn charge_outcomes(
    resolved: &Resolved<Charge>,
    moved: BTreeMap<(Prefix, Vec<u8>), (u64, Charge)>,
    kept: &BTreeMap<Prefix, BTreeSet<Vec<u8>>>,
    access: &dyn Access,
    charge: &mut BatchCharge,
) -> Result<(), Error> {
    let mut moved = moved.into_iter().peekable();
    // The outcomes come keyspace by keyspace, and in each by the subtree
    // they are staged under and their key, which is the order of a
    // storage batch but for a record that is kept outside its subtree.
    // A batch in which no such record was staged is charged as it comes.
    // One in which one was staged is put in order, whether or not the
    // record is among its outcomes still.
    let outcomes = resolved.outcomes();
    let (as_they_come, in_order) = match kept.is_empty() {
        true => (Some(outcomes), Vec::new()),
        false => {
            // The place of each: its keyspace's, then for a record of
            // the roots keyspace its own stored key, the prefix of its
            // subtree and then its own key, which is the key that a kept
            // record is kept under, and then where it came.
            let (mut run, mut last) = (0usize, None);
            let mut placed = Vec::new();
            for (at, outcome) in outcomes.enumerate() {
                let unit = outcome.unit;
                if last.is_some_and(|last| last != unit.column) {
                    run += 1;
                }
                last = Some(unit.column);
                let stored = match keyspace(unit.column) {
                    Keyspace::Roots if kept_record(kept, unit, outcome.key) => outcome.key.to_vec(),
                    Keyspace::Roots => [unit.subtree.as_bytes().as_slice(), outcome.key].concat(),
                    Keyspace::Data | Keyspace::Aux | Keyspace::Meta => Vec::new(),
                };
                placed.push(((run, stored, at), outcome));
            }
            placed.sort_by(|(one, _), (other, _)| one.cmp(other));
            (
                None,
                placed.into_iter().map(|(_, outcome)| outcome).collect(),
            )
        }
    };
    for outcome in as_they_come.into_iter().flatten().chain(in_order) {
        let keyspace = keyspace(outcome.unit.column);
        let prefix = outcome.unit.subtree.as_bytes();
        // The data keyspace is the last, and a moved record comes before
        // the outcome whose stored key is the first after its own.
        let before = |((subtree, key), _): &((Prefix, Vec<u8>), (u64, Charge))| {
            keyspace == Keyspace::Data && (subtree, key.as_slice()) < (prefix, outcome.key)
        };
        while let Some((_, (_, attached))) = moved.next_if(before) {
            charge_moved(charge, attached)?;
        }
        // A storage batch keeps one of two writes under one stored key,
        // and nothing here says which of a moved record and a write of
        // the batch that would be.
        let same = |((subtree, key), _): &((Prefix, Vec<u8>), (u64, Charge))| {
            keyspace == Keyspace::Data && (subtree, key.as_slice()) == (prefix, outcome.key)
        };
        if moved.peek().is_some_and(same) {
            return Err(refused(
                "a write under the key that a record of a moved subtree is charged at",
            ));
        }
        // The stored key of a delete that came with no cost: a record
        // that its handle keeps outside its subtree is charged by its
        // own key.
        let stored_key_len = || {
            stored_key_len(match kept_record(kept, outcome.unit, outcome.key) {
                true => own_key(outcome.key),
                false => outcome.key,
            })
        };
        match (outcome.write, outcome.tag) {
            (Staged::Record(_) | Staged::Node(_), Charge::Put(put)) => {
                charge.put_staged(put).map_err(cost_refused)?;
            }
            (Staged::Removed | Staged::NodeRemoved, Charge::Delete(Some(cost))) => {
                charge.delete(cost.clone());
            }
            (Staged::NodeRemoved, Charge::Delete(None)) => {
                let committed = access
                    .committed_node(prefix, outcome.key)
                    .and_then(|node| node.as_deref().map(record_len).transpose());
                charge.delete_uncosted(stored_key_len(), committed)?;
            }
            (Staged::Removed, Charge::Delete(None)) => {
                let committed = access
                    .committed_record(keyspace, prefix, outcome.key)
                    .map(|record| record.map(|record| record.len()));
                charge.delete_uncosted(stored_key_len(), committed)?;
            }
            (Staged::Record(_) | Staged::Node(_), Charge::Delete(_))
            | (Staged::Removed | Staged::NodeRemoved, Charge::Put(_)) => {
                return Err(Error::CorruptedState(
                    "an outcome of a batch does not have the charge of its call",
                ));
            }
        }
    }
    for (_, (_, attached)) in moved {
        charge_moved(charge, attached)?;
    }
    Ok(())
}

/// Feeds `charge` the nodes of the change sets that a batch kept beside
/// the engine's batch (`laid`, in the order of their prefixes): the puts
/// and the removals of each Merk by key, which is the order their stored
/// keys have in the data keyspace. A put adds what was worked out for it
/// where it was staged, and a removal is charged as [`charge_outcomes`]
/// charges one.
fn charge_laid(laid: &[Laid], access: &dyn Access, charge: &mut BatchCharge) -> Result<(), Error> {
    for laid in laid {
        let delete =
            |charge: &mut BatchCharge, key: &[u8], cost: &Option<KeyValueStorageCost>| match cost {
                Some(cost) => {
                    charge.delete(cost.clone());
                    Ok(())
                }
                None => {
                    let committed = access
                        .committed_node(&laid.prefix, key)
                        .and_then(|node| node.as_deref().map(record_len).transpose());
                    charge.delete_uncosted(stored_key_len(key), committed)
                }
            };
        let mut removed = laid.removed.iter().peekable();
        for ((node, _), put) in laid.nodes.iter().zip(&laid.charges) {
            let key = node.key.as_slice();
            while let Some((gone, cost)) = removed.next_if(|(gone, _)| gone.as_slice() < key) {
                delete(charge, gone, cost)?;
            }
            let Charge::Put(put) = put else {
                return Err(Error::CorruptedState(
                    "a put that a batch kept beside it does not have the charge of a put",
                ));
            };
            charge.put_staged(put).map_err(cost_refused)?;
        }
        for (gone, cost) in removed {
            delete(charge, gone, cost)?;
        }
    }
    Ok(())
}

fn cost_refused(error: grovedb_costs::error::Error) -> Error {
    Error::StorageError(StorageError::CostError(error))
}
