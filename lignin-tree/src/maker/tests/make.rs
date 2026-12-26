//! The maker of one group, on a tree in memory: after every write-back
//! the pages read back are the tree.

use std::collections::{BTreeMap, HashMap};

use lignin_format::{
    v2::{
        spine::{Heights, ValueKind, SHORT_FEATURE},
        Counter, Hash, Identity, Image, NodePlace, PageNumber, Place,
    },
    CommitVersion,
};
use lignin_store::v2::Pages;

use super::model::Rng;
use crate::maker::{
    check::Walk,
    group::{
        Change, EntryBy, Group, HostingBy, LinkBy, Named, RecordBy, RootBy, RootKind, ValueBy,
    },
    lay_out,
    mem::MemStore,
    GroupFault, MakeError, MakeReport,
};

fn id(raw: u64) -> Identity {
    Identity::new(raw).unwrap()
}

/// A node of the model.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MNode {
    key: Vec<u8>,
    value: Vec<u8>,
    left: Option<u64>,
    right: Option<u64>,
}

/// One Merk as a search tree by key, its nodes by identity, and where the
/// pages have each.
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

impl Model {
    fn height(&self, node: Option<u64>) -> u8 {
        node.map_or(0, |node| {
            let node = &self.nodes[&node];
            1 + self.height(node.left).max(self.height(node.right))
        })
    }

    /// A hash that follows from everything at and under a node.
    fn hash(&self, node: u64, memo: &mut HashMap<u64, Hash>) -> Hash {
        if let Some(hash) = memo.get(&node) {
            return *hash;
        }
        let held = &self.nodes[&node];
        let mut state = 0xcbf2_9ce4_8422_2325u64;
        let mut mix = |bytes: &[u8]| {
            for &byte in bytes {
                state = (state ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
            }
            state = state.rotate_left(17) ^ bytes.len() as u64;
        };
        mix(&held.key);
        mix(&held.value);
        for child in [held.left, held.right] {
            match child {
                Some(child) => mix(&self.hash(child, memo)),
                None => mix(&[0xff]),
            }
        }
        let mut hash = [0u8; 32];
        for chunk in hash.chunks_mut(8) {
            state = state.wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(29);
            chunk.copy_from_slice(&state.to_le_bytes());
        }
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

    /// The node under `key`, and the node above it with the side it
    /// hangs on, or where it would hang.
    fn seek(&self, key: &[u8]) -> (Option<u64>, Option<(u64, bool)>) {
        let (mut at, mut above) = (self.root, None);
        while let Some(node) = at {
            let held = &self.nodes[&node];
            let left = match key.cmp(&held.key) {
                std::cmp::Ordering::Equal => return (Some(node), above),
                std::cmp::Ordering::Less => true,
                std::cmp::Ordering::Greater => false,
            };
            above = Some((node, left));
            at = if left { held.left } else { held.right };
        }
        (None, above)
    }

    fn hang(&mut self, above: Option<(u64, bool)>, child: Option<u64>) {
        match above {
            None => self.root = child,
            Some((above, true)) => self.nodes.get_mut(&above).unwrap().left = child,
            Some((above, false)) => self.nodes.get_mut(&above).unwrap().right = child,
        }
    }

    fn put(&mut self, key: &[u8], value: Vec<u8>) {
        match self.seek(key) {
            (Some(node), _) => self.nodes.get_mut(&node).unwrap().value = value,
            (None, above) => {
                self.given += 1;
                let node = MNode {
                    key: key.to_vec(),
                    value,
                    left: None,
                    right: None,
                };
                self.nodes.insert(self.given, node);
                self.hang(above, Some(self.given));
            }
        }
    }

    /// Removes the node under `key` where it has at most one child, and
    /// turns the tree at it where it has two.
    fn remove_or_turn(&mut self, key: &[u8]) {
        let (Some(node), above) = self.seek(key) else {
            return;
        };
        let held = self.nodes[&node].clone();
        match (held.left, held.right) {
            (Some(left), Some(_)) => {
                // The left child goes up, and the node becomes its right
                // child.
                let between = self.nodes[&left].right;
                self.nodes.get_mut(&node).unwrap().left = between;
                self.nodes.get_mut(&left).unwrap().right = Some(node);
                self.hang(above, Some(left));
            }
            (child, None) | (None, child) => {
                self.nodes.remove(&node);
                self.hang(above, child);
            }
        }
    }

    fn any_key(&self, rng: &mut Rng) -> Option<Vec<u8>> {
        let count = self.nodes.len() as u64;
        (count > 0).then(|| {
            let at = rng.below(count) as usize;
            self.nodes.values().nth(at).unwrap().key.clone()
        })
    }

    /// One change of the tree.
    fn step(&mut self, rng: &mut Rng) {
        let value = |rng: &mut Rng| {
            let len = rng.below(129) as usize;
            rng.bytes(len)
        };
        match rng.below(10) {
            0..=4 => {
                let len = match rng.one_in(20) {
                    true => 100 + rng.below(150) as usize,
                    false => 1 + rng.below(40) as usize,
                };
                let key = rng.bytes(len);
                let value = value(rng);
                self.put(&key, value);
            }
            5..=6 => {
                if let Some(key) = self.any_key(rng) {
                    let value = value(rng);
                    self.put(&key, value);
                }
            }
            _ => {
                if let Some(key) = self.any_key(rng) {
                    self.remove_or_turn(&key);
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
        left: Option<OwnedLink>,
        right: Option<OwnedLink>,
    },
    Hashes {
        left: Option<Hash>,
        right: Option<Hash>,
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
    /// What turned `before` into `after`. A value that did not change is
    /// kept or stated again, by `rng`.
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
            let was = before.nodes.get(&node).map(|was| {
                let links = [
                    before.link(was.left, &mut old),
                    before.link(was.right, &mut old),
                ];
                (was, links)
            });
            let owned = |link: &Option<MLink>| {
                link.clone().map(|link| OwnedLink {
                    named: named(link.child),
                    link,
                })
            };
            let whole = |value: Option<Vec<u8>>| OwnedChange::Record {
                key: held.key.clone(),
                value,
                left: owned(&links[0]),
                right: owned(&links[1]),
            };
            let change = match was {
                None => whole(Some(held.value.clone())),
                Some((was, before_links)) => {
                    let same_but_hash = |side: usize| match (&before_links[side], &links[side]) {
                        (None, None) => true,
                        (Some(one), Some(other)) => {
                            (one.child, one.key_len, one.heights)
                                == (other.child, other.key_len, other.heights)
                        }
                        _ => false,
                    };
                    let same_value = was.value == held.value;
                    if before_links == links && same_value {
                        continue;
                    }
                    if same_value && same_but_hash(0) && same_but_hash(1) && !rng.one_in(8) {
                        let hash = |side: usize| {
                            (links[side].as_ref())
                                .filter(|_| before_links[side] != links[side])
                                .map(|link| link.hash)
                        };
                        OwnedChange::Hashes {
                            left: hash(0),
                            right: hash(1),
                        }
                    } else {
                        let keep = same_value && rng.one_in(2);
                        whole((!keep).then(|| held.value.clone()))
                    }
                }
            };
            (group.entries).insert(node, (before.places.get(&node).copied(), change));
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
                OwnedChange::Hashes { left, right } => Change::Hashes {
                    left: left.as_ref(),
                    right: right.as_ref(),
                    value_hash: None,
                },
                OwnedChange::Record {
                    key,
                    value,
                    left,
                    right,
                } => Change::Record(RecordBy {
                    key,
                    left: link(left),
                    right: link(right),
                    feature: SHORT_FEATURE,
                    value_hash: None,
                    hosting: HostingBy::Kept,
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
/// of its children and their hashes.
type Read = (u64, NodePlace, Vec<u8>, [Vec<u8>; 2], [Option<Hash>; 2]);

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
/// key, at the place the model has, with the model's value, children and
/// hashes; no record more, and no page that nothing names.
fn hold(store: &MemStore, model: &Model, root: Option<NodePlace>) {
    assert_eq!(root.is_some(), model.root.is_some());
    assert_eq!(root, model.root.map(|root| model.places[&root]));
    let mut walk = Walk::new(store);
    let mut seen: BTreeMap<Vec<u8>, Read> = BTreeMap::new();
    if let Some(root) = root {
        walk.merk(root, false, &mut |record| {
            let node = &record.node;
            let entry = (
                node.identity.get(),
                record.place,
                record.value.to_vec(),
                [record.child_keys[0].to_vec(), record.child_keys[1].to_vec()],
                [
                    node.left.map(|link| *link.hash),
                    node.right.map(|link| *link.hash),
                ],
            );
            assert!(seen.insert(node.key.to_vec(), entry).is_none());
        })
        .expect("the pages are ones a reader may rely on");
    }
    assert_eq!(seen.len(), model.nodes.len());
    let mut memo = HashMap::new();
    for (&node, held) in &model.nodes {
        let (identity, place, value, child_keys, hashes) = &seen[&held.key];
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
    }
    assert_eq!(walk.lost(store.numbers()), Vec::new());
    assert_eq!(walk.unnamed_values(), 0);
}

/// Runs `groups` groups of `steps` changes each over a store that begins
/// with no page, and holds the pages to the model after each.
fn run(seed: u64, groups: u64, first: u64, steps: u64) -> MakeReport {
    let mut rng = Rng::new(seed);
    let (mut store, mut model) = (MemStore::new(), Model::default());
    let mut sum = MakeReport::default();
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
        // The same group over the same pages gives the same bytes.
        let mut twin = store.clone();
        let (twin_root, twin_moved, twin_images, _) =
            write_back(&mut twin, &group).unwrap_or_else(|error| panic!("round {round}: {error}"));
        let (root, moved, images, report) =
            write_back(&mut store, &group).unwrap_or_else(|error| panic!("round {round}: {error}"));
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
    }
    sum
}

#[test]
fn a_tree_that_groups_change_reads_back_after_every_write_back() {
    let mut all = MakeReport::default();
    for seed in 0..24 {
        let report = run(seed, 40, 1 + seed * 30, 60);
        all.made += report.made;
        all.new += report.new;
        all.given_up += report.given_up;
        all.shared += report.shared;
        all.split += report.split;
        all.joined += report.joined;
    }
    // The runs split pages, share between pages, join pages and give
    // pages up.
    assert!(all.split > 0 && all.shared > 0, "{all:?}");
    assert!(all.joined > 0 && all.given_up > 0, "{all:?}");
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
        left: None,
        right: None,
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
