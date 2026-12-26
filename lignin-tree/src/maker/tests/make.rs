//! The maker of one group, on a forest in memory: after every write-back
//! the pages read back are the forest.
//!
//! The forest is the root Merk and the Merks that its nodes host, one to
//! four a host, to any depth. Each Merk is a search tree by key, of any
//! shape: the maker knows no rule of balance.

use std::collections::{BTreeMap, HashMap, HashSet};

use lignin_format::{
    v2::{
        spine::{Heights, Hosting, ValueKind, SHORT_FEATURE},
        Counter, Generation, Hash, Identity, Image, NodePlace, PageNumber, Place,
    },
    CommitVersion,
};
use lignin_store::v2::Pages;

use super::model::Rng;
use crate::maker::{
    check::Walk,
    group::{
        Change, EntryBy, Group, HostingBy, LinkBy, MerkBy, Named, RecordBy, RootBy, RootKind,
        ValueBy,
    },
    lay_out,
    mem::MemStore,
    GroupFault, MakeError, MakeReport,
};

fn id(raw: u64) -> Identity {
    Identity::new(raw).unwrap()
}

/// A Merk that a node of the model hosts.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MMerk {
    generation: u64,
    tree_type: u8,
    unlinked: bool,
    root: Option<u64>,
}

/// A node of the model.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MNode {
    key: Vec<u8>,
    value: Vec<u8>,
    left: Option<u64>,
    right: Option<u64>,
    hosted: Vec<MMerk>,
}

/// A Merk of the model: the root Merk, or the one at a position of a
/// host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum MerkAt {
    Base,
    Hosted(u64, usize),
}

/// What a node hangs from: a node and the side, or a Merk as its root.
#[derive(Debug, Clone, Copy)]
enum Above {
    Root(MerkAt),
    Node(u64, bool),
}

/// The forest, its nodes by identity, and where the pages have each.
#[derive(Debug, Clone, Default)]
struct Model {
    nodes: BTreeMap<u64, MNode>,
    root: Option<u64>,
    given: u64,
    places: HashMap<u64, NodePlace>,
}

/// What a link says of a child, and the child.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MLink {
    child: u64,
    key_len: u8,
    heights: (u8, u8),
    hash: Hash,
}

fn mix(state: &mut u64, bytes: &[u8]) {
    for &byte in bytes {
        *state = (*state ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
    }
    *state = state.rotate_left(17) ^ bytes.len() as u64;
}

fn spread(mut state: u64) -> Hash {
    let mut hash = [0u8; 32];
    for chunk in hash.chunks_mut(8) {
        state = state.wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(29);
        chunk.copy_from_slice(&state.to_le_bytes());
    }
    hash
}

impl Model {
    fn height(&self, node: Option<u64>) -> u8 {
        node.map_or(0, |node| {
            let node = &self.nodes[&node];
            1 + self.height(node.left).max(self.height(node.right))
        })
    }

    /// The hash of a node's value: of a host, it follows from the roots
    /// it hosts, and its record keeps it.
    fn value_hash(&self, node: u64, memo: &mut HashMap<u64, Hash>) -> Option<Hash> {
        let held = &self.nodes[&node];
        if held.hosted.is_empty() {
            return None;
        }
        let mut state = 0x6a09_e667_f3bc_c908u64;
        mix(&mut state, &held.value);
        for merk in &held.hosted {
            mix(&mut state, &merk.generation.to_le_bytes());
            match merk.root {
                Some(root) => mix(&mut state, &self.hash(root, memo)),
                None => mix(&mut state, &[0xfe]),
            }
        }
        Some(spread(state))
    }

    /// A hash that follows from everything at and under a node.
    fn hash(&self, node: u64, memo: &mut HashMap<u64, Hash>) -> Hash {
        if let Some(hash) = memo.get(&node) {
            return *hash;
        }
        let held = &self.nodes[&node];
        let mut state = 0xcbf2_9ce4_8422_2325u64;
        mix(&mut state, &held.key);
        match self.value_hash(node, memo) {
            Some(hash) => mix(&mut state, &hash),
            None => mix(&mut state, &held.value),
        }
        for child in [held.left, held.right] {
            match child {
                Some(child) => mix(&mut state, &self.hash(child, memo)),
                None => mix(&mut state, &[0xff]),
            }
        }
        let hash = spread(state);
        memo.insert(node, hash);
        hash
    }

    fn link(&self, child: Option<u64>, memo: &mut HashMap<u64, Hash>) -> Option<MLink> {
        child.map(|child| {
            let held = &self.nodes[&child];
            MLink {
                child,
                key_len: held.key.len() as u8,
                heights: (self.height(held.left), self.height(held.right)),
                hash: self.hash(child, memo),
            }
        })
    }

    fn root_of(&self, merk: MerkAt) -> Option<u64> {
        match merk {
            MerkAt::Base => self.root,
            MerkAt::Hosted(host, position) => self.nodes[&host].hosted[position].root,
        }
    }

    /// Every Merk of the forest.
    fn merks(&self) -> Vec<MerkAt> {
        let hosted = self.nodes.iter().flat_map(|(&host, held)| {
            (0..held.hosted.len()).map(move |position| MerkAt::Hosted(host, position))
        });
        std::iter::once(MerkAt::Base).chain(hosted).collect()
    }

    /// The nodes of a Merk, from its root down.
    fn nodes_of(&self, merk: MerkAt) -> Vec<u64> {
        let mut nodes = Vec::new();
        let mut waiting: Vec<u64> = self.root_of(merk).into_iter().collect();
        while let Some(node) = waiting.pop() {
            nodes.push(node);
            let held = &self.nodes[&node];
            waiting.extend(held.left.into_iter().chain(held.right));
        }
        nodes
    }

    /// The node under `key` in `merk`, and what it hangs from, or would.
    fn seek(&self, merk: MerkAt, key: &[u8]) -> (Option<u64>, Above) {
        let (mut at, mut above) = (self.root_of(merk), Above::Root(merk));
        while let Some(node) = at {
            let held = &self.nodes[&node];
            let left = match key.cmp(&held.key) {
                std::cmp::Ordering::Equal => return (Some(node), above),
                std::cmp::Ordering::Less => true,
                std::cmp::Ordering::Greater => false,
            };
            above = Above::Node(node, left);
            at = if left { held.left } else { held.right };
        }
        (None, above)
    }

    fn hang(&mut self, above: Above, child: Option<u64>) {
        match above {
            Above::Root(MerkAt::Base) => self.root = child,
            Above::Root(MerkAt::Hosted(host, position)) => {
                self.nodes.get_mut(&host).unwrap().hosted[position].root = child;
            }
            Above::Node(above, true) => self.nodes.get_mut(&above).unwrap().left = child,
            Above::Node(above, false) => self.nodes.get_mut(&above).unwrap().right = child,
        }
    }

    fn put(&mut self, merk: MerkAt, key: &[u8], value: Vec<u8>) {
        match self.seek(merk, key) {
            (Some(node), _) => self.nodes.get_mut(&node).unwrap().value = value,
            (None, above) => {
                self.given += 1;
                let node = MNode {
                    key: key.to_vec(),
                    value,
                    left: None,
                    right: None,
                    hosted: Vec::new(),
                };
                self.nodes.insert(self.given, node);
                self.hang(above, Some(self.given));
            }
        }
    }

    /// Takes a node out of the forest with everything it hosts.
    fn forget(&mut self, node: u64) {
        let held = self.nodes.remove(&node).expect("the node");
        for merk in held.hosted {
            let mut waiting: Vec<u64> = merk.root.into_iter().collect();
            while let Some(below) = waiting.pop() {
                let under = &self.nodes[&below];
                waiting.extend(under.left.into_iter().chain(under.right));
                self.forget(below);
            }
        }
    }

    /// Removes the node under `key` where it has at most one child, and
    /// turns the tree at it where it has two.
    fn remove_or_turn(&mut self, merk: MerkAt, key: &[u8]) {
        let (Some(node), above) = self.seek(merk, key) else {
            return;
        };
        let (left, right) = (self.nodes[&node].left, self.nodes[&node].right);
        match (left, right) {
            (Some(left), Some(_)) => {
                // The left child goes up, and the node becomes its right
                // child.
                let between = self.nodes[&left].right;
                self.nodes.get_mut(&node).unwrap().left = between;
                self.nodes.get_mut(&left).unwrap().right = Some(node);
                self.hang(above, Some(left));
            }
            (child, None) | (None, child) => {
                self.hang(above, child);
                self.forget(node);
            }
        }
    }

    fn any_key(&self, merk: MerkAt, rng: &mut Rng) -> Option<(u64, Vec<u8>)> {
        let nodes = self.nodes_of(merk);
        (!nodes.is_empty()).then(|| {
            let node = nodes[rng.below(nodes.len() as u64) as usize];
            (node, self.nodes[&node].key.clone())
        })
    }

    /// One change of the forest.
    fn step(&mut self, rng: &mut Rng) {
        let value = |rng: &mut Rng| {
            let len = rng.below(129) as usize;
            rng.bytes(len)
        };
        let merks = self.merks();
        // The root Merk half of the time, so that it stays the largest.
        let merk = match rng.one_in(2) {
            true => MerkAt::Base,
            false => merks[rng.below(merks.len() as u64) as usize],
        };
        match rng.below(20) {
            0..=9 => {
                let len = match rng.one_in(20) {
                    true => 100 + rng.below(150) as usize,
                    false => 1 + rng.below(40) as usize,
                };
                let key = rng.bytes(len);
                let value = value(rng);
                self.put(merk, &key, value);
            }
            10..=12 => {
                if let Some((_, key)) = self.any_key(merk, rng) {
                    let value = value(rng);
                    self.put(merk, &key, value);
                }
            }
            13..=14 => {
                // A node begins to host one to four Merks with no node,
                // or hosts none any more.
                if let Some((node, _)) = self.any_key(merk, rng) {
                    if self.nodes[&node].hosted.is_empty() {
                        let hosted = (0..1 + rng.below(4))
                            .map(|_| {
                                self.given += 1;
                                MMerk {
                                    generation: self.given,
                                    tree_type: rng.below(8) as u8,
                                    unlinked: rng.one_in(6),
                                    root: None,
                                }
                            })
                            .collect();
                        self.nodes.get_mut(&node).unwrap().hosted = hosted;
                    } else if rng.one_in(3) {
                        let held = self.nodes[&node].clone();
                        self.forget(node);
                        self.nodes.insert(
                            node,
                            MNode {
                                hosted: Vec::new(),
                                ..held
                            },
                        );
                    }
                }
            }
            15 => {
                // A node with no child that hosts nothing is removed and
                // made again with what it had: another node, and no hash
                // above it changes.
                if let Some((node, key)) = self.any_key(merk, rng) {
                    let held = self.nodes[&node].clone();
                    if held.left.is_none() && held.right.is_none() && held.hosted.is_empty() {
                        self.remove_or_turn(merk, &key);
                        self.put(merk, &key, held.value);
                    }
                }
            }
            _ => {
                if let Some((_, key)) = self.any_key(merk, rng) {
                    self.remove_or_turn(merk, &key);
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
struct OwnedLink {
    named: Named,
    link: MLink,
}

#[derive(Debug, Clone)]
enum OwnedChange {
    Record {
        key: Vec<u8>,
        value: Option<Vec<u8>>,
        value_hash: Option<Hash>,
        left: Option<OwnedLink>,
        right: Option<OwnedLink>,
        /// The Merks it hosts, or `None` for what its record has.
        hosted: Option<Vec<MerkBy>>,
    },
    Hashes {
        left: Option<Hash>,
        right: Option<Hash>,
        value_hash: Option<Hash>,
    },
    Removed,
}

/// A group from two states of the model.
#[derive(Debug, Clone, Default)]
struct OwnedGroup {
    entries: BTreeMap<u64, (Option<NodePlace>, OwnedChange)>,
    root: Option<Named>,
    covers: u64,
    counter: u64,
}

impl OwnedGroup {
    /// What turned `before` into `after`. What did not change of a node
    /// is kept or stated again, by `rng`.
    fn between(before: &Model, after: &Model, covers: u64, rng: &mut Rng) -> Self {
        let named = |node: u64| Named {
            identity: id(node),
            at: before.places.get(&node).copied(),
        };
        let (mut old, mut new) = (HashMap::new(), HashMap::new());
        let mut group = Self {
            root: after.root.map(named),
            covers,
            counter: after.given,
            ..Self::default()
        };
        for (&node, held) in &after.nodes {
            let links = [
                after.link(held.left, &mut new),
                after.link(held.right, &mut new),
            ];
            let value_hash = after.value_hash(node, &mut new);
            let was = before.nodes.get(&node).map(|was| {
                let links = [
                    before.link(was.left, &mut old),
                    before.link(was.right, &mut old),
                ];
                (was, links, before.value_hash(node, &mut old))
            });
            let owned = |link: &Option<MLink>| {
                link.clone().map(|link| OwnedLink {
                    named: named(link.child),
                    link,
                })
            };
            let hosted = || -> Vec<MerkBy> {
                (held.hosted.iter())
                    .map(|merk| MerkBy {
                        tree_type: merk.tree_type,
                        generation: Generation::new(merk.generation).unwrap(),
                        unlinked: merk.unlinked,
                        root: merk.root.map(named),
                    })
                    .collect()
            };
            let whole = |value: Option<Vec<u8>>, hosted: Option<Vec<MerkBy>>| OwnedChange::Record {
                key: held.key.clone(),
                value,
                value_hash,
                left: owned(&links[0]),
                right: owned(&links[1]),
                hosted,
            };
            let change = match was {
                None => whole(Some(held.value.clone()), Some(hosted())),
                Some((was, before_links, before_value_hash)) => {
                    let same_but_hash = |side: usize| match (&before_links[side], &links[side]) {
                        (None, None) => true,
                        (Some(one), Some(other)) => {
                            (one.child, one.key_len, one.heights)
                                == (other.child, other.key_len, other.heights)
                        }
                        _ => false,
                    };
                    let same_value = was.value == held.value;
                    let same_hosted = was.hosted == held.hosted;
                    let same_hash = before_value_hash == value_hash;
                    if before_links == links && same_value && same_hosted && same_hash {
                        continue;
                    }
                    let hashes_alone = same_value
                        && same_hosted
                        && same_but_hash(0)
                        && same_but_hash(1)
                        && before_value_hash.is_some() == value_hash.is_some();
                    if hashes_alone && !rng.one_in(8) {
                        let hash = |side: usize| {
                            (links[side].as_ref())
                                .filter(|_| before_links[side] != links[side])
                                .map(|link| link.hash)
                        };
                        OwnedChange::Hashes {
                            left: hash(0),
                            right: hash(1),
                            value_hash: value_hash.filter(|_| before_value_hash != value_hash),
                        }
                    } else {
                        let keep = same_value && rng.one_in(2);
                        let keep_hosted = same_hosted && rng.one_in(2);
                        whole(
                            (!keep).then(|| held.value.clone()),
                            (!keep_hosted).then(hosted),
                        )
                    }
                }
            };
            (group.entries).insert(node, (before.places.get(&node).copied(), change));
        }
        // The way to an entry is entries (G3), also where a record on it
        // did not change: a child that was removed and made again with
        // what it had leaves the hash of the record above as it was.
        let mut above: HashMap<u64, u64> = HashMap::new();
        for (&node, held) in &after.nodes {
            let hosted = held.hosted.iter().filter_map(|merk| merk.root);
            for below in held.left.into_iter().chain(held.right).chain(hosted) {
                above.insert(below, node);
            }
        }
        let changed: Vec<u64> = group.entries.keys().copied().collect();
        for node in changed {
            let mut at = node;
            while let Some(&up) = above.get(&at) {
                if group.entries.contains_key(&up) {
                    break;
                }
                let unchanged = OwnedChange::Hashes {
                    left: None,
                    right: None,
                    value_hash: None,
                };
                (group.entries).insert(up, (before.places.get(&up).copied(), unchanged));
                at = up;
            }
        }
        for &node in before.nodes.keys() {
            if !after.nodes.contains_key(&node) {
                let at = before.places.get(&node).copied();
                group.entries.insert(node, (at, OwnedChange::Removed));
            }
        }
        group
    }

    fn by<'a>(&'a self, node: u64, at: Option<NodePlace>, change: &'a OwnedChange) -> EntryBy<'a> {
        let link = |link: &'a Option<OwnedLink>| {
            link.as_ref().map(|owned| LinkBy {
                child: owned.named,
                key_len: owned.link.key_len,
                heights: Heights {
                    left: owned.link.heights.0,
                    right: owned.link.heights.1,
                },
                hash: &owned.link.hash,
                aggregate: SHORT_FEATURE,
            })
        };
        EntryBy {
            identity: id(node),
            at,
            change: match change {
                OwnedChange::Removed => Change::Removed,
                OwnedChange::Hashes {
                    left,
                    right,
                    value_hash,
                } => Change::Hashes {
                    left: left.as_ref(),
                    right: right.as_ref(),
                    value_hash: value_hash.as_ref(),
                },
                OwnedChange::Record {
                    key,
                    value,
                    value_hash,
                    left,
                    right,
                    hosted,
                } => Change::Record(RecordBy {
                    key,
                    left: link(left),
                    right: link(right),
                    feature: SHORT_FEATURE,
                    value_hash: value_hash.as_ref(),
                    hosting: match hosted {
                        None => HostingBy::Kept,
                        Some(hosted) if hosted.is_empty() => HostingBy::Nothing,
                        Some(hosted) => HostingBy::Merks(hosted),
                    },
                    value: match value {
                        Some(value) => ValueBy::Stated(value, ValueKind([0, 0])),
                        None => ValueBy::Kept,
                    },
                }),
            },
        }
    }
}

impl Group for OwnedGroup {
    fn covers(&self) -> CommitVersion {
        CommitVersion::new(self.covers).unwrap()
    }

    fn counter(&self) -> Counter {
        Identity::new(self.counter).map_or(Counter::NONE, Counter::at)
    }

    fn entry(&self, identity: Identity) -> Option<EntryBy<'_>> {
        let node = identity.get();
        (self.entries.get(&node)).map(|(at, change)| self.by(node, *at, change))
    }

    fn entries(&self) -> impl Iterator<Item = EntryBy<'_>> + '_ {
        (self.entries.iter()).map(|(&node, (at, change))| self.by(node, *at, change))
    }

    fn roots(&self) -> impl Iterator<Item = RootBy> + '_ {
        std::iter::once(RootBy {
            kind: RootKind::Base,
            root: self.root,
        })
    }
}

type Images = Vec<(PageNumber, Place, Box<Image>)>;

/// What a write-back made: the place of the root, the nodes that were
/// given a place, the images and the counts.
type Written = (
    Option<NodePlace>,
    Vec<(Identity, NodePlace)>,
    Images,
    MakeReport,
);

/// What a walk saw of a record: its node, its place, its value, the keys
/// of its children and their hashes, the hash of its value where the
/// record keeps it, and the Merks it hosts.
type Read = (
    u64,
    NodePlace,
    Vec<u8>,
    [Vec<u8>; 2],
    [Option<Hash>; 2],
    Option<Hash>,
    Vec<(u64, u8, bool, Option<NodePlace>)>,
);

/// Makes the group over the store, carries it out, and gives the place
/// of the root with what was made.
fn write_back(store: &mut MemStore, group: &OwnedGroup) -> Result<Written, MakeError> {
    let layout = lay_out(store, group)?;
    let mut made = layout.write(store)?;
    made.name_top(store)?;
    let back = made.back();
    let images = (back.images())
        .map(|((page, place), image)| (page, place, Box::new(*image)))
        .collect();
    let moved = (back.moved_nodes().iter())
        .map(|moved| (moved.identity, moved.place))
        .collect();
    store.carry_out(back)?;
    let root = made.roots()[0].1;
    Ok((root, moved, images, made.report()))
}

/// Holds the pages of the store to the model: every record under its
/// Merk and its key, at the place the model has, with the model's value,
/// children, hashes and hosted Merks; no record more, and no page that
/// nothing names.
fn hold(store: &MemStore, model: &Model, root: Option<NodePlace>) {
    assert_eq!(root.is_some(), model.root.is_some());
    assert_eq!(root, model.root.map(|root| model.places[&root]));
    let mut walk = Walk::new(store);
    let mut seen: BTreeMap<(MerkAt, Vec<u8>), Read> = BTreeMap::new();
    if let Some(root) = root {
        walk.merk(root, false, &mut |record| {
            let node = &record.node;
            let merk = match record.host {
                None => MerkAt::Base,
                Some((host, position)) => MerkAt::Hosted(host.get(), position),
            };
            let hosted = match &node.hosting {
                Hosting::Merks(merks) => (merks.iter())
                    .map(|merk| {
                        (
                            merk.generation.get(),
                            merk.tree_type,
                            merk.unlinked,
                            merk.root,
                        )
                    })
                    .collect(),
                _ => Vec::new(),
            };
            let entry = (
                node.identity.get(),
                record.place,
                record.value.to_vec(),
                [record.child_keys[0].to_vec(), record.child_keys[1].to_vec()],
                [
                    node.left.map(|link| *link.hash),
                    node.right.map(|link| *link.hash),
                ],
                node.value_hash.copied(),
                hosted,
            );
            assert!(seen.insert((merk, node.key.to_vec()), entry).is_none());
        })
        .expect("the pages are ones a reader may rely on");
    }
    assert_eq!(seen.len(), model.nodes.len());
    let mut memo = HashMap::new();
    for merk in model.merks() {
        for node in model.nodes_of(merk) {
            let held = &model.nodes[&node];
            let (identity, place, value, child_keys, hashes, value_hash, hosted) =
                &seen[&(merk, held.key.clone())];
            assert_eq!(*identity, node);
            assert_eq!(*place, model.places[&node], "node {node}");
            assert_eq!(value, &held.value, "node {node}");
            for (side, child) in [held.left, held.right].into_iter().enumerate() {
                let key = child.map_or(Vec::new(), |child| model.nodes[&child].key.clone());
                assert_eq!(child_keys[side], key, "node {node}");
                assert_eq!(
                    hashes[side],
                    child.map(|child| model.hash(child, &mut memo))
                );
            }
            assert_eq!(
                *value_hash,
                model.value_hash(node, &mut memo),
                "node {node}"
            );
            let expected: Vec<_> = (held.hosted.iter())
                .map(|merk| {
                    let root = merk.root.map(|root| model.places[&root]);
                    (merk.generation, merk.tree_type, merk.unlinked, root)
                })
                .collect();
            assert_eq!(hosted, &expected, "node {node}");
        }
    }
    assert_eq!(walk.lost(store.numbers()), Vec::new());
    assert_eq!(walk.unnamed_values(), 0);
}

/// What the groups of a run held, summed over its rounds.
#[derive(Debug, Clone, Copy, Default)]
struct Held {
    /// Nodes that host, and of the Merks they host those with a node and
    /// those with none.
    hosts: u64,
    hosted: u64,
    empty: u64,
    /// Merks hosted by a node of a hosted Merk.
    deep: u64,
    /// Entries that state the hash of a value alone, entries that state
    /// no hash, entries that keep their record's Merks, and entries of
    /// removed nodes.
    value_hash_alone: u64,
    nothing: u64,
    kept_hosting: u64,
    removed: u64,
}

impl Held {
    fn count(&mut self, model: &Model, group: &OwnedGroup) {
        let base: std::collections::BTreeSet<u64> =
            model.nodes_of(MerkAt::Base).into_iter().collect();
        for (node, held) in &model.nodes {
            self.hosts += u64::from(!held.hosted.is_empty());
            for merk in &held.hosted {
                self.hosted += u64::from(merk.root.is_some());
                self.empty += u64::from(merk.root.is_none());
                self.deep += u64::from(!base.contains(node));
            }
        }
        for (_, change) in group.entries.values() {
            match change {
                OwnedChange::Removed => self.removed += 1,
                OwnedChange::Hashes {
                    left: None,
                    right: None,
                    value_hash,
                } => match value_hash {
                    Some(_) => self.value_hash_alone += 1,
                    None => self.nothing += 1,
                },
                OwnedChange::Record { hosted: None, .. } => self.kept_hosting += 1,
                _ => {}
            }
        }
    }
}

/// Runs `groups` groups of `steps` changes each over a store that begins
/// with no page, and holds the pages to the model after each.
fn run(seed: u64, groups: u64, first: u64, steps: u64) -> (MakeReport, Held) {
    let mut rng = Rng::new(seed);
    let (mut store, mut model) = (MemStore::new(), Model::default());
    let mut sum = MakeReport::default();
    let mut held = Held::default();
    for round in 0..groups {
        let before = model.clone();
        let count = if round == 0 {
            first
        } else {
            1 + rng.below(steps)
        };
        for _ in 0..count {
            model.step(&mut rng);
        }
        let group = OwnedGroup::between(&before, &model, round + 1, &mut rng);
        held.count(&model, &group);
        // The same group over the same pages gives the same bytes.
        let mut twin = store.clone();
        let (twin_root, twin_moved, twin_images, _) =
            write_back(&mut twin, &group).unwrap_or_else(|error| panic!("round {round}: {error}"));
        let (root, moved, images, report) =
            write_back(&mut store, &group).unwrap_or_else(|error| panic!("round {round}: {error}"));
        // Only what hangs from a record at hand is moved, so the pages
        // that are made are no more than the pages that held a record of
        // an entry, the subtrees that were shared, the pages that were
        // joined and the new pages together.
        let held: HashSet<PageNumber> = (group.entries.values())
            .filter_map(|(at, _)| at.map(|place| place.page()))
            .collect();
        let most = held.len() as u64 + report.shared + report.joined + report.new;
        assert!(
            report.made <= most,
            "round {round}: {report:?} over {}",
            held.len()
        );
        assert_eq!(images.len() as u64, report.made);
        assert_eq!((root, &moved), (twin_root, &twin_moved));
        assert_eq!(images.len(), twin_images.len());
        for (one, other) in images.iter().zip(&twin_images) {
            assert_eq!((one.0, one.1), (other.0, other.1));
            assert!(one.2[..] == other.2[..], "page {} differs", one.0);
        }
        // Every node that was given a place is in the list, once.
        for (identity, place) in moved {
            assert!(model.nodes.contains_key(&identity.get()));
            model.places.insert(identity.get(), place);
        }
        model
            .places
            .retain(|node, _| model.nodes.contains_key(node));
        hold(&store, &model, root);
        sum.read += report.read;
        sum.made += report.made;
        sum.new += report.new;
        sum.given_up += report.given_up;
        sum.shared += report.shared;
        sum.split += report.split;
        sum.joined += report.joined;
        sum.moved += report.moved;
        sum.held_back += report.held_back;
    }
    (sum, held)
}

#[test]
fn a_forest_that_groups_change_reads_back_after_every_write_back() {
    let mut all = MakeReport::default();
    let mut held = Held::default();
    for seed in 0..24 {
        let (report, of_run) = run(seed, 40, 1 + seed * 30, 60);
        held.hosts += of_run.hosts;
        held.hosted += of_run.hosted;
        held.empty += of_run.empty;
        held.deep += of_run.deep;
        held.value_hash_alone += of_run.value_hash_alone;
        held.nothing += of_run.nothing;
        held.kept_hosting += of_run.kept_hosting;
        held.removed += of_run.removed;
        all.made += report.made;
        all.new += report.new;
        all.given_up += report.given_up;
        all.shared += report.shared;
        all.split += report.split;
        all.joined += report.joined;
        all.held_back += report.held_back;
    }
    // The runs split pages, share between pages, join pages and give
    // pages up.
    assert!(all.split > 0 && all.shared > 0, "{all:?}");
    assert!(all.joined > 0 && all.given_up > 0, "{all:?}");
    // And subtrees stayed because the record that names them was not
    // at hand, though it was in memory.
    assert!(all.held_back > 0, "{all:?}");
    // The forests held hosts of Merks with nodes and with none, Merks
    // under hosted Merks, and the groups every kind of entry.
    println!("{all:?} {held:?}");
    assert!(
        held.hosts > 0 && held.hosted > 0 && held.empty > 0 && held.deep > 0,
        "{held:?}"
    );
    assert!(
        held.value_hash_alone > 0 && held.kept_hosting > 0,
        "{held:?}"
    );
    assert!(held.nothing > 0 && held.removed > 0, "{held:?}");
}

#[test]
fn a_group_that_breaks_a_rule_is_refused_by_the_rules_name() {
    let mut rng = Rng::new(7);
    let (mut store, mut model) = (MemStore::new(), Model::default());
    for _ in 0..40 {
        model.step(&mut rng);
    }
    let first = OwnedGroup::between(&Model::default(), &model, 1, &mut rng);
    let (root, moved, ..) = write_back(&mut store, &first).unwrap();
    for (identity, place) in moved {
        model.places.insert(identity.get(), place);
    }
    hold(&store, &model, root);
    let before = model.clone();
    for _ in 0..30 {
        model.step(&mut rng);
    }
    let good = OwnedGroup::between(&before, &model, 2, &mut rng);
    let refused = |group: &OwnedGroup| match lay_out(&store, group) {
        Err(MakeError::Group(fault)) => fault,
        other => panic!("{:?}", other.map(|layout| layout.report())),
    };
    let some = |wanted: &dyn Fn(&OwnedChange) -> bool| {
        (good.entries.iter())
            .find(|(_, (_, change))| wanted(change))
            .map(|(&node, _)| node)
            .expect("the group has such an entry")
    };
    let made = some(&|change| matches!(change, OwnedChange::Record { .. }));
    let gone = some(&|change| matches!(change, OwnedChange::Removed));

    // An entry that nothing names.
    let mut group = good.clone();
    let stray = model.given + 1;
    let alone = OwnedChange::Record {
        key: vec![1],
        value: Some(vec![2]),
        value_hash: None,
        left: None,
        right: None,
        hosted: None,
    };
    group.entries.insert(stray, (None, alone));
    assert_eq!(
        refused(&group),
        GroupFault::Unreached {
            identity: id(stray)
        }
    );
    // A root that the group removed.
    let mut group = good.clone();
    group.root = Some(Named {
        identity: id(gone),
        at: good.entries[&gone].0,
    });
    assert_eq!(refused(&group), GroupFault::Removed { identity: id(gone) });
    // A root with no record and no entry.
    let mut group = good.clone();
    group.root = Some(Named {
        identity: id(stray),
        at: None,
    });
    assert_eq!(
        refused(&group),
        GroupFault::NoEntry {
            identity: id(stray)
        }
    );
    // An entry at another place than its node is named at.
    let mut group = good.clone();
    let root = good.root.unwrap();
    if let Some(entry) = group.entries.get_mut(&root.identity.get()) {
        entry.0 = None;
        assert_eq!(
            refused(&group),
            GroupFault::Place {
                identity: root.identity
            }
        );
    }
    // An entry that keeps the value of a node with no record.
    let mut group = good.clone();
    let fresh = (good.entries.iter())
        .find(|(_, (at, change))| at.is_none() && matches!(change, OwnedChange::Record { .. }))
        .map(|(&node, _)| node);
    if let Some(fresh) = fresh {
        if let Some((_, OwnedChange::Record { value, .. })) = group.entries.get_mut(&fresh) {
            *value = None;
        }
        assert_eq!(
            refused(&group),
            GroupFault::NothingKept {
                identity: id(fresh)
            }
        );
    }
    let _ = made;
    // The group as it was is taken.
    let (root, moved, ..) = write_back(&mut store, &good).unwrap();
    for (identity, place) in moved {
        model.places.insert(identity.get(), place);
    }
    model
        .places
        .retain(|node, _| model.nodes.contains_key(node));
    hold(&store, &model, root);
}
