//! A forest in memory that states what changed in it as a group: for
//! tests, and for a driver that runs steps through the maker.
//!
//! It stands where a writer stands. It holds every node of a store by its
//! identity: the key, the links, the Merks that the node hosts, the place
//! of the record, and of the value its length. A caller puts and removes
//! nodes by key; the forest keeps each Merk in Merk's own shape, a tree
//! whose two sides differ in height by one at most, and notes what
//! changed. [`Forest::group`] gives the changes since the last group as a
//! [`Group`], and [`Forest::taken`] takes what the maker made of it: the
//! places of the records that got one.
//!
//! It makes no hash of Merk's. The hash of a node that changed is 32
//! bytes of the forest's own making, another at every change, so that a
//! record that states it differs from the one before.
//!
//! A put of a new key and a removal recurse by the depth of the Merk that
//! they change: one call for each node on the way from the root to the
//! place of the node, and where a removed node has two children one more
//! for each node down to the edge that takes its place. A put under a
//! key that is there makes no such call. A Merk that the forest made is
//! in balance. A Merk that was read from pages ([`Forest::from_pages`])
//! is as deep as its pages have it, which is no deeper than the walk
//! that reads them lets pass. Nothing holds the depth of these calls to
//! the stack of a thread.
//!
//! The forest holds the root Merk and the Merks that nodes host. A Merk
//! that no element hosts and a subtree that was dropped are not of it.

use std::{cmp::Ordering, collections::HashMap};

use lignin_format::{
    v2::{
        spine::{Heights, Hosting, Link, Value, ValueKind, SHORT_FEATURE},
        Columns, Counter, Generation, Hash, Identity, NodePlace,
    },
    CommitVersion,
};
use lignin_store::v2::Pages;

use super::{
    check::{CheckError, Seen, Walk},
    group::{
        Change, EntryBy, Group, HostingBy, LinkBy, MerkBy, Named, RecordBy, RootBy, RootKind,
        RootRow, RowBy, ValueBy,
    },
    Made,
};

const NONE: u32 = u32::MAX;

/// What [`Forest::shape`] says of a node.
#[cfg(test)]
pub(super) type Outline = (
    Identity,
    Vec<u8>,
    [Option<Identity>; 2],
    u8,
    Option<NodePlace>,
    Generation,
    Vec<(Generation, Option<Identity>)>,
);

/// The record of the node is stated whole.
const RECORD: u8 = 1;
/// The hash of the left child, of the right child, and of the value are
/// others than the record of the epoch below has.
const LEFT: u8 = 2;
const RIGHT: u8 = 4;
const VALUE_HASH: u8 = 8;
/// The Merks that the node hosts are stated.
const HOSTING: u8 = 16;

/// A Merk of a forest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MerkId(u32);

/// A node of a forest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NodeId(u32);

#[derive(Debug, Clone)]
enum Held {
    /// The value that the record of the epoch below has.
    Kept,
    /// These bytes, which the next group states.
    Stated(Vec<u8>),
}

#[derive(Debug, Clone)]
struct Nd {
    identity: Identity,
    merk: u32,
    key: Box<[u8]>,
    child: [u32; 2],
    above: u32,
    height: u8,
    hash: Hash,
    /// The aggregate of the subtree under the node, as the link to it
    /// states it.
    aggregate: Box<[u8]>,
    feature: Box<[u8]>,
    value_hash: Option<Hash>,
    value: Held,
    kind: ValueKind,
    hosted: Vec<u32>,
    at: Option<NodePlace>,
    flags: u8,
    live: bool,
}

#[derive(Debug, Clone)]
struct Mk {
    generation: Generation,
    tree_type: u8,
    unlinked: bool,
    root: u32,
    /// The node that hosts it, or `NONE` for the root Merk.
    host: u32,
    own: bool,
}

/// A node that was removed and had a record in the epoch below.
#[derive(Debug, Clone, Copy)]
struct Gone {
    identity: Identity,
    generation: Generation,
    at: NodePlace,
}

/// The row that names the root of the root Merk, without the root.
#[derive(Debug, Clone)]
pub struct BaseRow {
    /// The key of the row.
    pub key: Vec<u8>,
    /// The type of the tree.
    pub tree_type: u8,
    /// The columns that hold records of the root Merk's namespace.
    pub columns: Columns,
    /// The root Merk holds a record that no node links.
    pub unlinked: bool,
}

/// What a new node is like beside its key and its value.
#[derive(Debug, Clone, Copy)]
pub struct Shape<'a> {
    /// The bytes of its feature.
    pub feature: &'a [u8],
    /// The bytes of the aggregate that a link to it states.
    pub aggregate: &'a [u8],
}

/// A forest in memory.
#[derive(Debug, Clone)]
pub struct Forest {
    nodes: Vec<Nd>,
    by_identity: HashMap<Identity, u32>,
    merks: Vec<Mk>,
    counter: Counter,
    generations: u64,
    changed: Vec<u32>,
    gone: Vec<Gone>,
    /// The Merks that went with their hosts since the last group and had
    /// a node: the group names each, for the values of the nodes it lost.
    ended: Vec<Generation>,
    stamp: u64,
    base_row: BaseRow,
}

fn side_of(right: bool) -> usize {
    usize::from(right)
}

impl Forest {
    /// A forest whose root Merk, of the generation `generation`, has no
    /// node.
    pub fn new(generation: Generation, base_row: BaseRow) -> Self {
        Self {
            nodes: Vec::new(),
            by_identity: HashMap::new(),
            merks: vec![Mk {
                generation,
                tree_type: base_row.tree_type,
                unlinked: base_row.unlinked,
                root: NONE,
                host: NONE,
                own: false,
            }],
            counter: Counter::NONE,
            generations: generation.get(),
            changed: Vec::new(),
            gone: Vec::new(),
            ended: Vec::new(),
            stamp: 0,
            base_row,
        }
    }

    /// The forest that the pages of a store hold: the root Merk from
    /// `root`, and every Merk below it. `own_value_pages` is what the
    /// root Merk's row says of its values, and `counter` the store's
    /// counter of identities.
    pub fn from_pages<P: Pages>(
        pages: &P,
        root: Option<NodePlace>,
        own_value_pages: bool,
        generation: Generation,
        base_row: BaseRow,
        counter: Counter,
    ) -> Result<Self, CheckError> {
        let mut forest = Self::new(generation, base_row);
        forest.counter = counter;
        forest.merks[0].own = own_value_pages;
        let Some(root) = root else {
            return Ok(forest);
        };
        // Each record as the walk shows it, then the links by the places
        // they name.
        struct RawLink {
            place: NodePlace,
            hash: Hash,
            aggregate: Box<[u8]>,
        }
        struct RawMerk {
            tree_type: u8,
            generation: Generation,
            unlinked: bool,
            own: bool,
            root: Option<NodePlace>,
        }
        struct Raw {
            host: Option<(Identity, usize)>,
            links: [Option<RawLink>; 2],
            hosted: Vec<RawMerk>,
        }
        let mut raws: Vec<Raw> = Vec::new();
        let mut by_place: HashMap<NodePlace, u32> = HashMap::new();
        let mut walk = Walk::new(pages);
        let nodes = &mut forest.nodes;
        let by_identity = &mut forest.by_identity;
        walk.merk(root, own_value_pages, &mut |seen: &Seen<'_>| {
            let node = &seen.node;
            let index = nodes.len() as u32;
            by_place.insert(seen.place, index);
            by_identity.insert(node.identity, index);
            let link = |link: Option<Link<'_>>| {
                link.map(|link| RawLink {
                    place: link.child,
                    hash: *link.hash,
                    aggregate: Box::from(link.aggregate),
                })
            };
            let height = |link: Option<Link<'_>>| {
                link.map_or(0, |link| 1 + link.heights.left.max(link.heights.right))
            };
            raws.push(Raw {
                host: seen.host,
                links: [link(node.left), link(node.right)],
                hosted: match &node.hosting {
                    Hosting::Merks(merks) => (merks.iter())
                        .map(|merk| RawMerk {
                            tree_type: merk.tree_type,
                            generation: merk.generation,
                            unlinked: merk.unlinked,
                            own: merk.own_value_pages,
                            root: merk.root,
                        })
                        .collect(),
                    _ => Vec::new(),
                },
            });
            nodes.push(Nd {
                identity: node.identity,
                merk: 0,
                key: Box::from(node.key),
                child: [NONE; 2],
                above: NONE,
                height: 1 + height(node.left).max(height(node.right)),
                hash: [0; 32],
                aggregate: Box::from(SHORT_FEATURE),
                feature: Box::from(node.feature),
                value_hash: node.value_hash.copied(),
                value: Held::Kept,
                kind: match node.value {
                    Value::Outside { kind, .. } => kind,
                    Value::Inline(_) => ValueKind([0, 0]),
                },
                hosted: Vec::new(),
                at: Some(seen.place),
                flags: 0,
                live: true,
            });
        })?;
        forest.merks[0].root = by_place[&root];
        for (index, raw) in raws.iter_mut().enumerate() {
            for (side, link) in raw.links.iter_mut().enumerate() {
                let Some(link) = link.take() else {
                    continue;
                };
                let child = by_place[&link.place];
                forest.nodes[index].child[side] = child;
                let below = &mut forest.nodes[child as usize];
                below.above = index as u32;
                below.hash = link.hash;
                below.aggregate = link.aggregate;
            }
            for hosted in std::mem::take(&mut raw.hosted) {
                let merk = forest.merks.len() as u32;
                forest.generations = forest.generations.max(hosted.generation.get());
                forest.merks.push(Mk {
                    generation: hosted.generation,
                    tree_type: hosted.tree_type,
                    unlinked: hosted.unlinked,
                    root: hosted.root.map_or(NONE, |root| by_place[&root]),
                    host: index as u32,
                    own: hosted.own,
                });
                forest.nodes[index].hosted.push(merk);
            }
        }
        // The Merk of each node: that of its host's position.
        for (index, raw) in raws.iter().enumerate() {
            if let Some((host, position)) = raw.host {
                let host = forest.by_identity[&host];
                forest.nodes[index].merk = forest.nodes[host as usize].hosted[position];
            }
        }
        Ok(forest)
    }

    /// The root Merk.
    pub fn base(&self) -> MerkId {
        MerkId(0)
    }

    /// The identity counter: the last identity that the forest gave or
    /// was read with.
    pub fn counter(&self) -> Counter {
        self.counter
    }

    /// Whether every value of the root Merk lies in value pages of its
    /// own, as the last write-back that the forest took said.
    pub fn base_own(&self) -> bool {
        self.merks[0].own
    }

    /// How many nodes the forest holds.
    pub fn len(&self) -> usize {
        self.by_identity.len()
    }

    /// Whether the forest holds no node.
    pub fn is_empty(&self) -> bool {
        self.by_identity.is_empty()
    }

    /// The node under `key` in `merk`.
    pub fn find(&self, merk: MerkId, key: &[u8]) -> Option<NodeId> {
        let mut at = self.merks[merk.0 as usize].root;
        while at != NONE {
            let node = &self.nodes[at as usize];
            at = match key.cmp(&node.key) {
                Ordering::Equal => return Some(NodeId(at)),
                Ordering::Less => node.child[0],
                Ordering::Greater => node.child[1],
            };
        }
        None
    }

    /// The Merk at `position` among those that `node` hosts.
    pub fn hosted(&self, node: NodeId, position: usize) -> Option<MerkId> {
        (self.nodes[node.0 as usize].hosted.get(position)).map(|&merk| MerkId(merk))
    }

    /// The place of the node's record, where it has one.
    pub fn place(&self, node: NodeId) -> Option<NodePlace> {
        self.nodes[node.0 as usize].at
    }

    /// The value that the node was given since the last group, where it
    /// was given one: what the next group states.
    pub fn stated(&self, node: NodeId) -> Option<&[u8]> {
        match &self.nodes[node.0 as usize].value {
            Held::Stated(bytes) => Some(bytes),
            Held::Kept => None,
        }
    }

    /// The key of the node.
    pub fn key(&self, node: NodeId) -> &[u8] {
        &self.nodes[node.0 as usize].key
    }

    /// The root of `merk`.
    pub fn root(&self, merk: MerkId) -> Option<NodeId> {
        Some(self.merks[merk.0 as usize].root)
            .filter(|&root| root != NONE)
            .map(NodeId)
    }

    /// The node with the identity `identity`.
    pub fn node_of(&self, identity: Identity) -> Option<NodeId> {
        self.by_identity.get(&identity).map(|&node| NodeId(node))
    }

    /// The identity of the node.
    pub fn identity(&self, node: NodeId) -> Identity {
        self.nodes[node.0 as usize].identity
    }

    /// The Merk that the node is in.
    pub fn merk_of(&self, node: NodeId) -> MerkId {
        MerkId(self.nodes[node.0 as usize].merk)
    }

    /// The node that names `node` as its child.
    pub fn above(&self, node: NodeId) -> Option<NodeId> {
        Some(self.nodes[node.0 as usize].above)
            .filter(|&above| above != NONE)
            .map(NodeId)
    }

    /// The left child of the node and the right one.
    pub fn children(&self, node: NodeId) -> [Option<NodeId>; 2] {
        (self.nodes[node.0 as usize].child)
            .map(|child| Some(child).filter(|&child| child != NONE).map(NodeId))
    }

    /// How many Merks the node hosts.
    pub fn hosts(&self, node: NodeId) -> usize {
        self.nodes[node.0 as usize].hosted.len()
    }

    /// The node that hosts `merk`, or `None` for the root Merk.
    pub fn host_of(&self, merk: MerkId) -> Option<NodeId> {
        Some(self.merks[merk.0 as usize].host)
            .filter(|&host| host != NONE)
            .map(NodeId)
    }

    fn tall(&self, node: u32) -> i32 {
        match node {
            NONE => 0,
            node => i32::from(self.nodes[node as usize].height),
        }
    }

    /// The heights of the two sides of a node, which the link to it
    /// states.
    fn sides(&self, node: u32) -> (i32, i32) {
        match node {
            NONE => (0, 0),
            node => {
                let child = self.nodes[node as usize].child;
                (self.tall(child[0]), self.tall(child[1]))
            }
        }
    }

    /// What the record of `node` says of its child on the side `right`
    /// changed: the child's hash, and the whole link where the child's
    /// sides have other heights than `before`.
    fn relink(&mut self, node: u32, right: bool, before: (i32, i32)) {
        let child = self.nodes[node as usize].child[side_of(right)];
        let link = if right { RIGHT } else { LEFT };
        let whole = if self.sides(child) != before {
            RECORD
        } else {
            0
        };
        self.mark(node, link | whole);
        self.rehash(node);
    }

    fn mark(&mut self, node: u32, flags: u8) {
        let held = &mut self.nodes[node as usize];
        if held.flags == 0 {
            self.changed.push(node);
        }
        held.flags |= flags;
    }

    /// Gives the node another hash: something of it or under it changed.
    fn rehash(&mut self, node: u32) {
        self.stamp += 1;
        let mut state = self.stamp ^ (self.nodes[node as usize].identity.get() << 20);
        let mut hash = [0u8; 32];
        for chunk in hash.chunks_mut(8) {
            state = state
                .wrapping_mul(0x9e37_79b9_7f4a_7c15)
                .wrapping_add(0x2545_f491_4f6c_dd1d);
            state ^= state >> 29;
            chunk.copy_from_slice(&state.to_le_bytes());
        }
        self.nodes[node as usize].hash = hash;
    }

    fn set_child(&mut self, node: u32, side: usize, child: u32) {
        if self.nodes[node as usize].child[side] == child {
            return;
        }
        self.nodes[node as usize].child[side] = child;
        if child != NONE {
            self.nodes[child as usize].above = node;
        }
        self.mark(node, RECORD);
    }

    /// As Merk balances a node whose child changed.
    fn balance(&mut self, node: u32) -> u32 {
        let child = self.nodes[node as usize].child;
        self.nodes[node as usize].height = (1 + self.tall(child[0]).max(self.tall(child[1]))) as u8;
        let factor = self.tall(child[1]) - self.tall(child[0]);
        if factor.abs() <= 1 {
            return node;
        }
        let left = factor < 0;
        let heavy = child[side_of(!left)];
        let below = self.nodes[heavy as usize].child;
        if left == (self.tall(below[1]) - self.tall(below[0]) > 0) {
            let turned = self.rotate(heavy, !left);
            self.set_child(node, side_of(!left), turned);
        }
        self.rotate(node, left)
    }

    /// Lifts the child on the side `left` says over the node.
    fn rotate(&mut self, node: u32, left: bool) -> u32 {
        let child = self.nodes[node as usize].child[side_of(!left)];
        let grandchild = self.nodes[child as usize].child[side_of(left)];
        self.set_child(node, side_of(!left), grandchild);
        self.rehash(node);
        let node = self.balance(node);
        self.set_child(child, side_of(left), node);
        self.mark(child, RECORD);
        self.rehash(child);
        self.balance(child)
    }

    fn insert(&mut self, node: u32, new: u32) -> u32 {
        let right = self.nodes[new as usize].key > self.nodes[node as usize].key;
        let child = self.nodes[node as usize].child[side_of(right)];
        let before = self.sides(child);
        let below = match child {
            NONE => new,
            child => self.insert(child, new),
        };
        self.set_child(node, side_of(right), below);
        self.relink(node, right, before);
        self.balance(node)
    }

    /// Takes the node under `key` out of the tree under `node`: the root
    /// of what is left, and the node.
    fn delete(&mut self, node: u32, key: &[u8]) -> (u32, u32) {
        let right = match key.cmp(&self.nodes[node as usize].key) {
            Ordering::Equal => return (self.unlink(node), node),
            Ordering::Less => false,
            Ordering::Greater => true,
        };
        let child = self.nodes[node as usize].child[side_of(right)];
        let before = self.sides(child);
        let (below, removed) = self.delete(child, key);
        self.set_child(node, side_of(right), below);
        self.relink(node, right, before);
        (self.balance(node), removed)
    }

    /// As Merk removes a node: what takes its place.
    fn unlink(&mut self, node: u32) -> u32 {
        let [left_child, right_child] = self.nodes[node as usize].child;
        let left = self.tall(left_child) > self.tall(right_child);
        match (left_child != NONE, right_child != NONE) {
            (true, true) => {
                let (tall, short) = match left {
                    true => (left_child, right_child),
                    false => (right_child, left_child),
                };
                self.promote_edge(tall, !left, short)
            }
            (false, false) => NONE,
            _ => match left {
                true => left_child,
                false => right_child,
            },
        }
    }

    fn promote_edge(&mut self, node: u32, left: bool, attach: u32) -> u32 {
        let (edge, rest) = self.remove_edge(node, left);
        self.set_child(edge, side_of(left), rest);
        self.set_child(edge, side_of(!left), attach);
        self.mark(edge, RECORD);
        self.rehash(edge);
        self.balance(edge)
    }

    fn remove_edge(&mut self, node: u32, left: bool) -> (u32, u32) {
        match self.nodes[node as usize].child[side_of(!left)] {
            NONE => {
                let other = self.nodes[node as usize].child[side_of(left)];
                self.set_child(node, side_of(left), NONE);
                (node, other)
            }
            child => {
                let before = self.sides(child);
                let (edge, rest) = self.remove_edge(child, left);
                self.set_child(node, side_of(!left), rest);
                self.relink(node, !left, before);
                (edge, self.balance(node))
            }
        }
    }

    /// The root of `merk` is `root` now. The hashes up to the root of the
    /// root Merk change: each record above says another hash of what is
    /// under it.
    fn rooted(&mut self, merk: u32, root: u32) {
        if root != NONE {
            self.nodes[root as usize].above = NONE;
        }
        let mut merk = merk;
        let mut changed = self.merks[merk as usize].root != root;
        self.merks[merk as usize].root = root;
        loop {
            let host = self.merks[merk as usize].host;
            if host == NONE {
                return;
            }
            // The host says the root it hosts and the hash of its value,
            // which is made with the root's hash.
            self.mark(
                host,
                VALUE_HASH | if changed { RECORD | HOSTING } else { 0 },
            );
            self.rehash(host);
            if self.nodes[host as usize].value_hash.is_some() {
                let hash = self.nodes[host as usize].hash;
                self.nodes[host as usize].value_hash = Some(hash);
            }
            let mut at = host;
            loop {
                let above = self.nodes[at as usize].above;
                if above == NONE {
                    break;
                }
                let right = self.nodes[above as usize].child[1] == at;
                self.mark(above, if right { RIGHT } else { LEFT });
                self.rehash(above);
                at = above;
            }
            merk = self.nodes[host as usize].merk;
            changed = false;
        }
    }

    /// Puts `value` under `key` in `merk`: a new node, or another value
    /// of the node that is there. `kind` is the kind of the element, and
    /// `keeps_value_hash` says that the record keeps the hash of the
    /// value: it is not made from the value alone. A new node has the
    /// short feature, and a link to it states no aggregate.
    pub fn put(
        &mut self,
        merk: MerkId,
        key: &[u8],
        value: &[u8],
        kind: ValueKind,
        keeps_value_hash: bool,
    ) -> NodeId {
        let shape = Shape {
            feature: SHORT_FEATURE,
            aggregate: SHORT_FEATURE,
        };
        self.put_shaped(merk, key, value, kind, keeps_value_hash, shape)
    }

    /// As [`Self::put`], and a new node is of the shape `shape`: the
    /// bytes of its feature, and those of the aggregate that a link to
    /// it states. The forest makes no aggregate: the bytes stay as they
    /// are given, whatever comes under the node.
    pub fn put_shaped(
        &mut self,
        merk: MerkId,
        key: &[u8],
        value: &[u8],
        kind: ValueKind,
        keeps_value_hash: bool,
        shape: Shape<'_>,
    ) -> NodeId {
        let root = self.merks[merk.0 as usize].root;
        if let Some(NodeId(node)) = self.find(merk, key) {
            self.nodes[node as usize].value = Held::Stated(value.to_vec());
            self.nodes[node as usize].kind = kind;
            self.mark(node, RECORD);
            self.rehash(node);
            if self.nodes[node as usize].value_hash.is_some() || keeps_value_hash {
                let hash = self.nodes[node as usize].hash;
                self.nodes[node as usize].value_hash = Some(hash);
            }
            let mut at = node;
            loop {
                let above = self.nodes[at as usize].above;
                if above == NONE {
                    break;
                }
                let right = self.nodes[above as usize].child[1] == at;
                self.mark(above, if right { RIGHT } else { LEFT });
                self.rehash(above);
                at = above;
            }
            self.rooted(merk.0, root);
            return NodeId(node);
        }
        let Some((identity, counter)) = self.counter.next() else {
            panic!("the forest gave its last identity");
        };
        self.counter = counter;
        let node = self.nodes.len() as u32;
        self.nodes.push(Nd {
            identity,
            merk: merk.0,
            key: Box::from(key),
            child: [NONE; 2],
            above: NONE,
            height: 1,
            hash: [0; 32],
            aggregate: Box::from(shape.aggregate),
            feature: Box::from(shape.feature),
            value_hash: None,
            value: Held::Stated(value.to_vec()),
            kind,
            hosted: Vec::new(),
            at: None,
            flags: 0,
            live: true,
        });
        self.by_identity.insert(identity, node);
        self.mark(node, RECORD);
        self.rehash(node);
        if keeps_value_hash {
            let hash = self.nodes[node as usize].hash;
            self.nodes[node as usize].value_hash = Some(hash);
        }
        let root = match root {
            NONE => node,
            root => self.insert(root, node),
        };
        self.rooted(merk.0, root);
        NodeId(node)
    }

    /// Takes the node under `key` out of `merk`, with every Merk that it
    /// hosts, and says whether there was one.
    pub fn remove(&mut self, merk: MerkId, key: &[u8]) -> bool {
        let root = self.merks[merk.0 as usize].root;
        if self.find(merk, key).is_none() {
            return false;
        }
        let (root, removed) = self.delete(root, key);
        self.rooted(merk.0, root);
        let mut going = vec![removed];
        while let Some(node) = going.pop() {
            let held = &mut self.nodes[node as usize];
            held.live = false;
            self.by_identity.remove(&held.identity);
            let generation = self.merks[held.merk as usize].generation;
            if let Some(at) = held.at {
                self.gone.push(Gone {
                    identity: held.identity,
                    generation,
                    at,
                });
            }
            // What it hosts goes with it, node by node: each Merk has
            // ended, also one that lost its last node before, whose
            // nodes this group may have removed.
            for merk in std::mem::take(&mut held.hosted) {
                let mut below = vec![self.merks[merk as usize].root];
                self.ended.push(self.merks[merk as usize].generation);
                while let Some(at) = below.pop() {
                    if at == NONE {
                        continue;
                    }
                    below.extend(self.nodes[at as usize].child);
                    going.push(at);
                }
                self.merks[merk as usize].root = NONE;
            }
        }
        true
    }

    /// Gives `node` a Merk with no node, of a tree of the type
    /// `tree_type`, behind those it hosts.
    pub fn host(&mut self, node: NodeId, tree_type: u8) -> MerkId {
        self.generations += 1;
        let generation = Generation::new(self.generations).expect("a generation is left");
        let merk = self.merks.len() as u32;
        self.merks.push(Mk {
            generation,
            tree_type,
            unlinked: false,
            root: NONE,
            host: node.0,
            own: false,
        });
        self.nodes[node.0 as usize].hosted.push(merk);
        self.mark(node.0, RECORD | HOSTING);
        MerkId(merk)
    }

    /// What changed since the last group, as the group that ends with the
    /// commit `covers`.
    pub fn group(&self, covers: CommitVersion) -> ForestGroup<'_> {
        let mut entries: Vec<(Identity, u32)> = (self.changed.iter())
            .filter(|&&node| self.nodes[node as usize].live)
            .map(|&node| (self.nodes[node as usize].identity, node))
            .collect();
        entries
            .extend((0..self.gone.len()).map(|at| (self.gone[at].identity, NONE - 1 - at as u32)));
        entries.sort_unstable();
        // The Merks that each stated record hosts, where it states them.
        let mut hostings: Vec<MerkBy> = Vec::new();
        let mut hosting_of: HashMap<u32, (usize, usize)> = HashMap::new();
        for &(_, node) in &entries {
            if node > NONE - 1 - self.gone.len() as u32 {
                continue;
            }
            let held = &self.nodes[node as usize];
            let states = held.flags & HOSTING != 0 || held.at.is_none();
            if held.flags & RECORD == 0 || !states || held.hosted.is_empty() {
                continue;
            }
            let from = hostings.len();
            for &merk in &held.hosted {
                let merk = &self.merks[merk as usize];
                hostings.push(MerkBy {
                    tree_type: merk.tree_type,
                    generation: merk.generation,
                    unlinked: merk.unlinked,
                    root: self.named(merk.root),
                });
            }
            hosting_of.insert(node, (from, hostings.len()));
        }
        ForestGroup {
            forest: self,
            covers,
            entries,
            gone: (self.gone.iter().enumerate())
                .map(|(at, gone)| (gone.identity, at))
                .collect(),
            hostings,
            hosting_of,
        }
    }

    /// Every node by its identity with its key, the identities of its
    /// children, its height, its place, and of the Merks it hosts the
    /// generation and the root: what two forests of the same store agree
    /// in.
    #[cfg(test)]
    pub(super) fn shape(&self) -> Vec<Outline> {
        let identity = |node: u32| (node != NONE).then(|| self.nodes[node as usize].identity);
        let mut shape: Vec<Outline> = (self.nodes.iter())
            .filter(|held| held.live)
            .map(|held| {
                (
                    held.identity,
                    held.key.to_vec(),
                    [identity(held.child[0]), identity(held.child[1])],
                    held.height,
                    held.at,
                    self.merks[held.merk as usize].generation,
                    (held.hosted.iter())
                        .map(|&merk| {
                            let merk = &self.merks[merk as usize];
                            (merk.generation, identity(merk.root))
                        })
                        .collect(),
                )
            })
            .collect();
        shape.sort();
        shape
    }

    /// Whether the two sides of every node differ in height by one at
    /// most, and every height is one more than the taller side's.
    #[cfg(test)]
    pub(super) fn is_balanced(&self) -> bool {
        self.nodes.iter().filter(|held| held.live).all(|held| {
            let (left, right) = (self.tall(held.child[0]), self.tall(held.child[1]));
            (left - right).abs() <= 1 && i32::from(held.height) == 1 + left.max(right)
        })
    }

    fn named(&self, node: u32) -> Option<Named> {
        (node != NONE).then(|| {
            let held = &self.nodes[node as usize];
            Named {
                identity: held.identity,
                at: held.at,
            }
        })
    }

    /// Takes what the maker made of the last group: the place of every
    /// record that got one, and what the write-back says of the root
    /// Merk's values. The changes of that group are forgotten.
    pub fn taken(&mut self, made: &Made) {
        for moved in made.back().moved_nodes() {
            if let Some(&node) = self.by_identity.get(&moved.identity) {
                self.nodes[node as usize].at = Some(moved.place);
            }
        }
        for node in std::mem::take(&mut self.changed) {
            let held = &mut self.nodes[node as usize];
            held.flags = 0;
            held.value = Held::Kept;
        }
        self.gone.clear();
        self.ended.clear();
        if let Some(base) = made.roots().first() {
            self.merks[0].own = base.own_value_pages;
        }
    }
}

/// The changes of a forest since its last group.
#[derive(Debug)]
pub struct ForestGroup<'a> {
    forest: &'a Forest,
    covers: CommitVersion,
    /// The entries by identity: a node, or a removed one counted down
    /// from the end.
    entries: Vec<(Identity, u32)>,
    gone: HashMap<Identity, usize>,
    hostings: Vec<MerkBy>,
    hosting_of: HashMap<u32, (usize, usize)>,
}

impl<'a> ForestGroup<'a> {
    /// How many entries the group has.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the group has no entry.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn removed(&self, at: usize) -> EntryBy<'_> {
        let gone = &self.forest.gone[at];
        EntryBy {
            identity: gone.identity,
            generation: gone.generation,
            at: Some(gone.at),
            change: Change::Removed,
        }
    }

    fn link(&self, child: u32) -> Option<LinkBy<'_>> {
        (child != NONE).then(|| {
            let forest = self.forest;
            let held = &forest.nodes[child as usize];
            LinkBy {
                child: Named {
                    identity: held.identity,
                    at: held.at,
                },
                key_len: held.key.len() as u8,
                heights: Heights {
                    left: forest.tall(held.child[0]) as u8,
                    right: forest.tall(held.child[1]) as u8,
                },
                hash: &held.hash,
                aggregate: &held.aggregate,
            }
        })
    }

    fn stated(&self, node: u32) -> EntryBy<'_> {
        let forest = self.forest;
        let held = &forest.nodes[node as usize];
        let hash_of = |child: u32, flag: u8| {
            (held.flags & flag != 0 && child != NONE).then(|| &forest.nodes[child as usize].hash)
        };
        let change = match held.flags & RECORD != 0 || held.at.is_none() {
            false => Change::Hashes {
                left: hash_of(held.child[0], LEFT),
                right: hash_of(held.child[1], RIGHT),
                value_hash: match held.flags & VALUE_HASH != 0 {
                    true => held.value_hash.as_ref(),
                    false => None,
                },
            },
            true => Change::Record(RecordBy {
                key: &held.key,
                left: self.link(held.child[0]),
                right: self.link(held.child[1]),
                feature: &held.feature,
                value_hash: held.value_hash.as_ref(),
                hosting: match self.hosting_of.get(&node) {
                    Some(&(from, to)) => HostingBy::Merks(&self.hostings[from..to]),
                    None if held.at.is_some() => HostingBy::Kept,
                    None => HostingBy::Nothing,
                },
                value: match &held.value {
                    Held::Stated(bytes) => ValueBy::Stated(bytes, held.kind),
                    Held::Kept => ValueBy::Kept,
                },
            }),
        };
        EntryBy {
            identity: held.identity,
            generation: forest.merks[held.merk as usize].generation,
            at: held.at,
            change,
        }
    }

    fn by(&self, node: u32) -> EntryBy<'_> {
        let first_gone = NONE - 1 - self.forest.gone.len() as u32;
        match node > first_gone {
            true => self.removed((NONE - 1 - node) as usize),
            false => self.stated(node),
        }
    }
}

impl Group for ForestGroup<'_> {
    fn covers(&self) -> CommitVersion {
        self.covers
    }

    fn counter(&self) -> Counter {
        self.forest.counter
    }

    fn entry(&self, identity: Identity) -> Option<EntryBy<'_>> {
        if let Some(&at) = self.gone.get(&identity) {
            return Some(self.removed(at));
        }
        let &node = self.forest.by_identity.get(&identity)?;
        (self.forest.nodes[node as usize].flags != 0
            || self.forest.nodes[node as usize].at.is_none())
        .then(|| self.stated(node))
    }

    fn entries(&self) -> impl Iterator<Item = EntryBy<'_>> + '_ {
        self.entries.iter().map(|&(_, node)| self.by(node))
    }

    fn roots(&self) -> impl Iterator<Item = RootBy<'_>> + '_ {
        let forest = self.forest;
        let base = &forest.merks[0];
        let base = RootBy {
            kind: RootKind::Base,
            generation: base.generation,
            own_value_pages: base.own,
            root: forest.named(base.root),
            row: Some(RootRow {
                key: &forest.base_row.key,
                tree_type: forest.base_row.tree_type,
                columns: forest.base_row.columns,
                unlinked: forest.base_row.unlinked,
            }),
        };
        // A Merk that went with its host is named with no node and no
        // row: it has ended.
        let ended = forest.ended.iter().map(|&generation| RootBy {
            kind: RootKind::Dropped,
            generation,
            own_value_pages: false,
            root: None,
            row: None,
        });
        std::iter::once(base).chain(ended)
    }

    fn rows(&self) -> impl Iterator<Item = RowBy<'_>> + '_ {
        std::iter::empty()
    }
}
