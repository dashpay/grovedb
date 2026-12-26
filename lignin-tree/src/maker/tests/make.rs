//! The maker of one group, on a forest in memory: after every write-back
//! the pages read back are the forest.
//!
//! The forest is the root Merk and the Merks that its nodes host, one to
//! four a host, to any depth. Each Merk is a search tree by key, of any
//! shape: the maker knows no rule of balance.

use std::collections::{BTreeMap, HashMap, HashSet};

use lignin_format::{
    v2::{
        flat, long,
        spine::{Heights, Hosting, Value, ValueKind, SHORT_FEATURE},
        value, Columns, Counter, Generation, Hash, Identity, Image, NamespaceEntry, NodePlace,
        PageNumber, Place, SpinePage, Unhosted, ValuePage,
    },
    CommitVersion,
};
use lignin_store::v2::Pages;

use super::model::Rng;
use crate::maker::{
    check::Walk,
    group::{
        Change, EntryBy, Group, HostingBy, LinkBy, MerkBy, Named, RecordBy, RootBy, RootKind,
        RootRow, RowBy, ValueBy,
    },
    lay_out,
    mem::MemStore,
    GroupFault, MakeError, MakeReport, RootMade,
};

fn id(raw: u64) -> Identity {
    Identity::new(raw).unwrap()
}

/// The generation of the root Merk: one that no hosted Merk is given.
const BASE: u64 = 1 << 39;

fn generation(raw: u64) -> Generation {
    Generation::new(raw).unwrap()
}

/// The key of the row that names the root of the root Merk: its entry
/// among the namespaces.
fn base_row_key() -> Vec<u8> {
    let mut key = vec![16];
    key.extend_from_slice(&[0xee; 32]);
    key.extend_from_slice(&BASE.to_be_bytes()[3..]);
    key
}

/// The value of that row.
fn base_row_value(root: Option<NodePlace>, own_value_pages: bool) -> Vec<u8> {
    let entry = NamespaceEntry {
        tree_type: 3,
        columns: Columns::NONE,
        unlinked: false,
        unhosted: Some(Unhosted {
            root,
            own_value_pages,
        }),
    };
    let mut value = Vec::new();
    entry.write(&mut value).unwrap();
    value
}

/// The key of a flat row of a record: a column, a prefix, a generation
/// and the record's own key, which for many begins with the same bytes,
/// up to as many as make a branch hold two separators.
fn row_key(rng: &mut Rng) -> Vec<u8> {
    let mut key = vec![1 + rng.below(4) as u8];
    key.extend_from_slice(&[rng.below(3) as u8; 32]);
    key.extend_from_slice(&[0, 0, 0, 0, 1 + rng.below(2) as u8]);
    let stem = [0usize, 0, 40, 700, 1900][rng.below(5) as usize];
    key.extend(std::iter::repeat_n(7u8, stem));
    let own = 1 + rng.below(8) as usize;
    key.extend(rng.bytes(own));
    key
}

/// The value of a flat row: short, long, or longer than a leaf holds.
fn row_value(rng: &mut Rng) -> Vec<u8> {
    let len = match rng.below(40) {
        0 => 5000 + rng.below(6000),
        1..=4 => 600 + rng.below(2400),
        _ => rng.below(200),
    };
    rng.bytes(len as usize)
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
    /// Every value of the root Merk is long enough to lie outside its
    /// record.
    docs_base: bool,
    /// Whether every value of the root Merk lies in value pages of its
    /// own, as the last write-back said.
    base_own: bool,
    /// The flat rows, but the one that names the root of the root Merk.
    rows: BTreeMap<Vec<u8>, Vec<u8>>,
    /// Every step changes a flat row and nothing else, and no row names
    /// the root of the root Merk.
    rows_only: bool,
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
    // Of many bytes the first and the last: the values are random.
    let (first, last) = match bytes.len() > 64 {
        true => (&bytes[..32], &bytes[bytes.len() - 32..]),
        false => (bytes, &bytes[..0]),
    };
    for &byte in first.iter().chain(last) {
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

    /// The hash of a node's value, where its record keeps it: of a host,
    /// it follows from the roots it hosts; and a record whose value lies
    /// outside it keeps the hash.
    fn value_hash(&self, node: u64, memo: &mut HashMap<u64, Hash>) -> Option<Hash> {
        let held = &self.nodes[&node];
        if held.hosted.is_empty() && held.value.len() <= 128 {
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

    /// The generation of a Merk, and whether every value of it is long
    /// enough to lie outside its record.
    fn kind_of(&self, merk: MerkAt) -> (u64, bool) {
        match merk {
            MerkAt::Base => (BASE, self.docs_base),
            MerkAt::Hosted(host, position) => {
                let hosted = &self.nodes[&host].hosted[position];
                (hosted.generation, hosted.tree_type >= 6)
            }
        }
    }

    /// The generation of the Merk of every node.
    fn generations(&self) -> HashMap<u64, u64> {
        let mut generations = HashMap::new();
        for merk in self.merks() {
            let (generation, _) = self.kind_of(merk);
            for node in self.nodes_of(merk) {
                generations.insert(node, generation);
            }
        }
        generations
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

    /// One change of a flat row: a new row, another value for a row, or
    /// a row that goes.
    fn row_step(&mut self, rng: &mut Rng) {
        let held = |model: &Self, rng: &mut Rng| {
            let at = rng.below(model.rows.len() as u64) as usize;
            model.rows.keys().nth(at).cloned()
        };
        match rng.below(10) {
            0..=4 => {
                let (key, value) = (row_key(rng), row_value(rng));
                self.rows.insert(key, value);
            }
            5..=6 => {
                if let Some(key) = held(self, rng) {
                    self.rows.insert(key, row_value(rng));
                }
            }
            _ => {
                if let Some(key) = held(self, rng) {
                    self.rows.remove(&key);
                }
            }
        }
    }

    /// One change of the forest or of a flat row.
    fn step(&mut self, rng: &mut Rng) {
        if self.rows_only || rng.one_in(6) {
            return self.row_step(rng);
        }
        let merks = self.merks();
        // The root Merk half of the time, so that it stays the largest.
        let merk = match rng.one_in(2) {
            true => MerkAt::Base,
            false => merks[rng.below(merks.len() as u64) as usize],
        };
        // A value of up to 128 bytes lies in its record, a longer one in
        // a value page, and one that no page holds in pages of its own.
        let (_, docs) = self.kind_of(merk);
        let value = |rng: &mut Rng| {
            let len = match (docs, rng.below(100)) {
                (_, 0) => 4100 + rng.below(9000),
                (true, _) => 129 + rng.below(700),
                (false, 1..=12) => 129 + rng.below(900),
                (false, 13..=14) => 1000 + rng.below(3100),
                (false, _) => rng.below(129),
            };
            rng.bytes(len as usize)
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
    /// The generation of the Merk of each entry's node.
    generations: HashMap<u64, u64>,
    root: Option<Named>,
    /// What the epoch below said of the values of the root Merk.
    base_own: bool,
    /// The generations of the Merks that went with their hosts.
    dropped: Vec<u64>,
    /// The flat rows that changed, in the order of their keys: each with
    /// its value, or `None` for one that went.
    rows: Vec<(Vec<u8>, Option<Vec<u8>>)>,
    /// Whether the root of the root Merk is named with its row.
    base_row: bool,
    /// The key of that row.
    base_key: Vec<u8>,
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
        let mut rows: BTreeMap<Vec<u8>, Option<Vec<u8>>> = (before.rows.keys())
            .filter(|key| !after.rows.contains_key(*key))
            .map(|key| (key.clone(), None))
            .collect();
        for (key, value) in &after.rows {
            // A row that did not change is stated again now and then.
            if before.rows.get(key) != Some(value) || rng.one_in(50) {
                rows.insert(key.clone(), Some(value.clone()));
            }
        }
        let mut group = Self {
            root: after.root.map(named),
            base_own: before.base_own,
            rows: rows.into_iter().collect(),
            base_row: !after.rows_only,
            base_key: base_row_key(),
            covers,
            counter: after.given,
            ..Self::default()
        };
        // An entry states the generation of its node's Merk, a removed
        // node's too; and a Merk that went with its host is named as one
        // that was dropped, with no node.
        group.generations = before.generations();
        group.generations.extend(after.generations());
        let hosted = |model: &Model| -> std::collections::BTreeSet<u64> {
            (model.nodes.values())
                .flat_map(|held| held.hosted.iter().map(|merk| merk.generation))
                .collect()
        };
        let stay = hosted(after);
        group.dropped = (hosted(before).into_iter())
            .filter(|generation| !stay.contains(generation))
            .collect();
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
            generation: generation(self.generations[&node]),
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

    fn roots(&self) -> impl Iterator<Item = RootBy<'_>> + '_ {
        let base = RootBy {
            kind: RootKind::Base,
            generation: generation(BASE),
            own_value_pages: self.base_own,
            root: self.root,
            row: self.base_row.then_some(RootRow {
                key: &self.base_key,
                tree_type: 3,
                columns: Columns::NONE,
                unlinked: false,
            }),
        };
        let dropped = self.dropped.iter().map(|&dropped| RootBy {
            kind: RootKind::Dropped,
            generation: generation(dropped),
            own_value_pages: false,
            root: None,
            row: None,
        });
        std::iter::once(base).chain(dropped)
    }

    fn rows(&self) -> impl Iterator<Item = RowBy<'_>> + '_ {
        self.rows.iter().map(|(key, value)| RowBy {
            key,
            value: value.as_deref(),
        })
    }
}

type Images = Vec<(PageNumber, Place, Box<Image>)>;

/// What a write-back made: the root Merk's root after it, the nodes that
/// were given a place, the images and the counts.
type Written = (RootMade, Vec<(Identity, NodePlace)>, Images, MakeReport);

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
    let layout = lay_out(store, store.flat_root(), group)?;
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
    Ok((made.roots()[0], moved, images, made.report()))
}

/// Holds the pages of the store to the model: every record under its
/// Merk and its key, at the place the model has, with the model's value,
/// children, hashes and hosted Merks; no record more, and no page that
/// nothing names.
///
/// It gives how many hosted Merks with a node have every value in value
/// pages of their own, by what their hosts say: the walk holds each to
/// it.
fn hold(store: &MemStore, model: &Model, base: RootMade) -> u64 {
    let root = base.root;
    assert_eq!(root.is_some(), model.root.is_some());
    assert_eq!(root, model.root.map(|root| model.places[&root]));
    let mut walk = Walk::new(store);
    let mut seen: BTreeMap<(MerkAt, Vec<u8>), Read> = BTreeMap::new();
    let mut own = 0;
    if let Some(root) = root {
        walk.merk(root, base.own_value_pages, &mut |record| {
            let node = &record.node;
            let merk = match record.host {
                None => MerkAt::Base,
                Some((host, position)) => MerkAt::Hosted(host.get(), position),
            };
            if let Hosting::Merks(merks) = &node.hosting {
                own += (merks.iter())
                    .filter(|merk| merk.root.is_some() && merk.own_value_pages)
                    .count() as u64;
            }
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
    // The flat tree holds the rows of the model, and the row that names
    // the root of the root Merk as the write-back made it.
    let mut rows: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    if let Some(flat_root) = store.flat_root() {
        walk.flat(flat_root, &mut |key, value| {
            rows.push((key.to_vec(), value.to_vec()))
        })
        .expect("the flat tree is one a reader may rely on");
    }
    let mut expected = model.rows.clone();
    if !model.rows_only {
        expected.insert(
            base_row_key(),
            base_row_value(base.root, base.own_value_pages),
        );
    }
    let held = rows.iter().map(|(key, value)| (key, value));
    assert!(held.eq(expected.iter()));
    assert_eq!(store.flat_root().is_some(), !expected.is_empty());
    assert_eq!(walk.lost(store.numbers()), Vec::new());
    assert_eq!(walk.unnamed_values(), 0);
    own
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
    /// Hosted Merks with a node whose every value lay in value pages of
    /// their own, the write-backs after which the root Merk's did, and
    /// the Merks that went with their hosts.
    own: u64,
    base_own: u64,
    dropped: u64,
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
        self.dropped += group.dropped.len() as u64;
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
fn run(seed: u64, groups: u64, first: u64, steps: u64, rows_only: bool) -> (MakeReport, Held) {
    let mut rng = Rng::new(seed);
    let (mut store, mut model) = (MemStore::new(), Model::default());
    // In one run of three every value of the root Merk lies outside its
    // record.
    model.docs_base = seed.is_multiple_of(3);
    model.rows_only = rows_only;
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
        // Only what hangs from a record at hand is moved, so the spine
        // pages that are made are no more than the pages that held a
        // record of an entry, the subtrees that were shared, the pages
        // that were joined, the new pages, and the records whose value
        // went to another page together.
        let at_hand: HashSet<PageNumber> = (group.entries.values())
            .filter_map(|(at, _)| at.map(|place| place.page()))
            .collect();
        let most =
            at_hand.len() as u64 + report.shared + report.joined + report.new + report.values_moved;
        assert!(
            report.made <= most,
            "round {round}: {report:?} over {}",
            at_hand.len()
        );
        assert_eq!(
            images.len() as u64,
            report.made + report.value_made + report.long_made + report.flat_made
        );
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
        model.base_own = root.own_value_pages;
        held.own += hold(&store, &model, root);
        held.base_own += u64::from(root.own_value_pages && root.root.is_some());
        sum.value_read += report.value_read;
        sum.value_made += report.value_made;
        sum.value_new += report.value_new;
        sum.value_given_up += report.value_given_up;
        sum.value_shared += report.value_shared;
        sum.value_split += report.value_split;
        sum.value_joined += report.value_joined;
        sum.promoted += report.promoted;
        sum.before_by_spine += report.before_by_spine;
        sum.flat_read += report.flat_read;
        sum.flat_made += report.flat_made;
        sum.flat_new += report.flat_new;
        sum.flat_given_up += report.flat_given_up;
        sum.flat_split += report.flat_split;
        sum.flat_joined += report.flat_joined;
        sum.values_moved += report.values_moved;
        sum.long_made += report.long_made;
        sum.long_given_up += report.long_given_up;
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
        let (report, of_run) = run(seed, 40, 1 + seed * 30, 60, false);
        held.hosts += of_run.hosts;
        held.hosted += of_run.hosted;
        held.empty += of_run.empty;
        held.deep += of_run.deep;
        held.value_hash_alone += of_run.value_hash_alone;
        held.nothing += of_run.nothing;
        held.kept_hosting += of_run.kept_hosting;
        held.removed += of_run.removed;
        held.own += of_run.own;
        held.base_own += of_run.base_own;
        held.dropped += of_run.dropped;
        all.value_read += report.value_read;
        all.value_made += report.value_made;
        all.value_new += report.value_new;
        all.value_given_up += report.value_given_up;
        all.value_shared += report.value_shared;
        all.value_split += report.value_split;
        all.value_joined += report.value_joined;
        all.promoted += report.promoted;
        all.before_by_spine += report.before_by_spine;
        all.flat_made += report.flat_made;
        all.flat_new += report.flat_new;
        all.flat_given_up += report.flat_given_up;
        all.flat_split += report.flat_split;
        all.flat_joined += report.flat_joined;
        all.values_moved += report.values_moved;
        all.long_made += report.long_made;
        all.long_given_up += report.long_given_up;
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
    // Values lay in value pages: pages were made, begun and given up,
    // Merks got pages of their own, such pages shared out what they held,
    // values went to another page, and values longer than a page were
    // made and given up.
    assert!(
        all.value_new > 0 && all.value_made > all.value_new,
        "{all:?}"
    );
    assert!(all.value_given_up > 0 && all.promoted > 0, "{all:?}");
    assert!(all.value_shared > 0 && all.value_split > 0, "{all:?}");
    assert!(all.value_joined > 0 && all.values_moved > 0, "{all:?}");
    assert!(all.long_made > 0 && all.long_given_up > 0, "{all:?}");
    // And the page before a page was found through the spine, where its
    // hint did not lead back.
    assert!(all.before_by_spine > 0, "{all:?}");
    // Hosts said of Merks, and write-backs of the root Merk, that every
    // value lies in pages of the Merk's own; and Merks went with their
    // hosts.
    assert!(
        held.own > 0 && held.base_own > 0 && held.dropped > 0,
        "{held:?}"
    );
}

#[test]
fn a_group_that_breaks_a_rule_is_refused_by_the_rules_name() {
    let mut rng = Rng::new(7);
    let (mut store, mut model) = (MemStore::new(), Model::default());
    for _ in 0..40 {
        model.step(&mut rng);
    }
    // A node of the root Merk whose value lies outside its record, which
    // the second group removes.
    model.put(MerkAt::Base, b"outside", vec![7; 500]);
    let (outside, _) = model.seek(MerkAt::Base, b"outside");
    let outside = outside.expect("the node");
    let first = OwnedGroup::between(&Model::default(), &model, 1, &mut rng);
    let (root, moved, ..) = write_back(&mut store, &first).unwrap();
    for (identity, place) in moved {
        model.places.insert(identity.get(), place);
    }
    model.base_own = root.own_value_pages;
    hold(&store, &model, root);
    let before = model.clone();
    for _ in 0..30 {
        model.step(&mut rng);
    }
    while model.nodes.contains_key(&outside) {
        model.remove_or_turn(MerkAt::Base, b"outside");
    }
    let good = OwnedGroup::between(&before, &model, 2, &mut rng);
    let refused = |group: &OwnedGroup| match lay_out(&store, store.flat_root(), group) {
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
    group.generations.insert(stray, BASE);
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
    // An entry that states another generation than its Merk has.
    let mut group = good.clone();
    group.generations.insert(made, model.given + 2);
    assert_eq!(
        refused(&group),
        GroupFault::Generation { identity: id(made) }
    );
    // A removed node with a value outside its record, of a Merk that
    // the group does not reach.
    let mut group = good.clone();
    assert!(matches!(group.entries[&outside].1, OwnedChange::Removed));
    group.generations.insert(outside, model.given + 2);
    assert_eq!(
        refused(&group),
        GroupFault::NoMerk {
            identity: id(outside)
        }
    );
    // A Merk that is named twice.
    let mut group = good.clone();
    group.dropped.push(BASE);
    assert_eq!(
        refused(&group),
        GroupFault::MerkTwice {
            generation: generation(BASE)
        }
    );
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

/// A store and the model of it, on which groups are carried out one
/// after the other.
struct Bench {
    store: MemStore,
    model: Model,
    rng: Rng,
    round: u64,
}

impl Bench {
    fn new() -> Self {
        Self {
            store: MemStore::new(),
            model: Model::default(),
            rng: Rng::new(11),
            round: 0,
        }
    }

    /// Carries out what `change` does to the model as one group, holds
    /// the pages to the model, and gives what the maker counted.
    fn group(&mut self, change: impl FnOnce(&mut Model)) -> MakeReport {
        let before = self.model.clone();
        change(&mut self.model);
        self.round += 1;
        let group = OwnedGroup::between(&before, &self.model, self.round, &mut self.rng);
        let (root, moved, _, report) = write_back(&mut self.store, &group).unwrap();
        for (identity, place) in moved {
            self.model.places.insert(identity.get(), place);
        }
        let nodes = &self.model.nodes;
        self.model.places.retain(|node, _| nodes.contains_key(node));
        self.model.base_own = root.own_value_pages;
        hold(&self.store, &self.model, root);
        report
    }

    /// Takes the node under `key` out of the root Merk.
    fn remove(model: &mut Model, key: &[u8]) {
        while model.seek(MerkAt::Base, key).0.is_some() {
            model.remove_or_turn(MerkAt::Base, key);
        }
    }

    /// The value page of the node under `key` in the root Merk, and
    /// whether it is a page of a Merk's own.
    fn value_page(&self, key: &[u8]) -> (PageNumber, bool) {
        let (node, _) = self.model.seek(MerkAt::Base, key);
        let place = self.model.places[&node.expect("the node")];
        let image = self.store.page(place.page()).unwrap();
        let page = SpinePage::from_opened(image).unwrap();
        let node = page.node(place.slot()).unwrap().expect("the record");
        let Value::Outside { page, .. } = node.value else {
            panic!("the value lies in its record");
        };
        let image = self.store.page(page).unwrap();
        (page, ValuePage::from_opened(image).unwrap().is_own())
    }

    /// The next page of a Merk's own after `page`.
    fn next(&self, page: PageNumber) -> Option<PageNumber> {
        let image = self.store.page(page).unwrap();
        ValuePage::from_opened(image).unwrap().next()
    }
}

#[test]
fn half_a_page_of_values_is_where_a_group_gives_a_merk_pages_of_its_own() {
    // An entry is its value and 16 bytes with a key of 8: two values of
    // 1,003 bytes are a byte under half a page.
    let entry = |value: usize| 2 + Identity::ENCODED_LEN + 1 + 8 + value;
    assert_eq!(entry(1003) * 2 + 1, value::OWN_ROOM / 2);
    for (second, own) in [(1003, false), (1004, true)] {
        let mut bench = Bench::new();
        let report = bench.group(|model| model.put(MerkAt::Base, b"value..1", vec![1; 1003]));
        assert_eq!((report.promoted, report.value_new), (0, 1));
        assert!(!bench.value_page(b"value..1").1);
        let report = bench.group(|model| model.put(MerkAt::Base, b"value..2", vec![2; second]));
        // With pages of the Merk's own the shared page is given up, and
        // the record of the value that lay in it is written again.
        assert_eq!(report.promoted, u64::from(own));
        assert_eq!(report.value_given_up, u64::from(own));
        assert_eq!(report.values_moved, u64::from(own));
        let (one, other) = (bench.value_page(b"value..1"), bench.value_page(b"value..2"));
        assert_eq!((one.0 == other.0, one.1, other.1), (true, own, own));
        // Every value of the Merk then lies in pages of its own, and the
        // write-back says so.
        assert_eq!(bench.model.base_own, own);
    }
}

#[test]
fn a_page_that_loses_its_last_value_leaves_and_the_page_before_it_names_the_next() {
    let mut bench = Bench::new();
    let key = |at: u8| [b'k', at];
    for at in 0..12u8 {
        bench.group(|model| model.put(MerkAt::Base, &key(at), vec![at; 1300]));
    }
    let of: Vec<PageNumber> = (0..12u8)
        .map(|at| {
            let (page, own) = bench.value_page(&key(at));
            assert!(own);
            page
        })
        .collect();
    let mut pages = of.clone();
    pages.dedup();
    assert!(pages.len() >= 4, "{pages:?}");
    for pair in pages.windows(2) {
        assert_eq!(bench.next(pair[0]), Some(pair[1]));
    }
    assert_eq!(bench.next(pages[pages.len() - 1]), None);
    // The second page loses every value: it is given up, and the first
    // names the third.
    let lost =
        |page: PageNumber| -> Vec<u8> { (0..12u8).filter(|&at| of[at as usize] == page).collect() };
    let report = bench.group(|model| {
        for at in lost(pages[1]) {
            Bench::remove(model, &key(at));
        }
    });
    assert_eq!((report.value_given_up, report.before_by_spine), (1, 0));
    assert_eq!(bench.next(pages[0]), Some(pages[2]));
    // The third page still names the second as the one before it, which
    // is no page any more. When the third loses every value, the page
    // before it is found through the spine.
    let report = bench.group(|model| {
        for at in lost(pages[2]) {
            Bench::remove(model, &key(at));
        }
    });
    assert_eq!((report.value_given_up, report.before_by_spine), (1, 1));
    assert_eq!(bench.next(pages[0]), Some(pages[3]));
}

#[test]
fn a_value_that_replaces_one_in_a_page_of_its_merks_own_takes_its_place() {
    let mut bench = Bench::new();
    let key = |at: u8| [b'k', at];
    bench.group(|model| {
        for at in 0..6u8 {
            model.put(MerkAt::Base, &key(at), vec![at; 600]);
        }
    });
    let before: Vec<(PageNumber, bool)> = (0..6u8).map(|at| bench.value_page(&key(at))).collect();
    assert!(before.iter().all(|&(_, own)| own));
    let report = bench.group(|model| model.put(MerkAt::Base, &key(3), vec![9; 600]));
    assert_eq!((report.values_moved, report.value_new), (0, 0));
    let after: Vec<(PageNumber, bool)> = (0..6u8).map(|at| bench.value_page(&key(at))).collect();
    assert_eq!(before, after);
    // A value of 128 bytes lies in its record: the entry leaves, and
    // not every value of the Merk lies in pages of its own any more.
    assert!(bench.model.base_own);
    let report = bench.group(|model| model.put(MerkAt::Base, &key(3), vec![9; 128]));
    assert_eq!(report.values_moved, 0);
    assert!(!bench.model.base_own);
}

#[test]
fn the_pages_of_a_value_longer_than_a_page_are_made_and_given_up_with_it() {
    let mut bench = Bench::new();
    // 10,000 bytes: two whole pages of their own, and the rest in the
    // value's entry.
    let pages = (10_000 / long::LONG_ROOM) as u64;
    let report = bench.group(|model| model.put(MerkAt::Base, b"long", vec![1; 10_000]));
    assert_eq!((report.long_made, report.long_given_up), (pages, 0));
    let report = bench.group(|model| model.put(MerkAt::Base, b"long", vec![2; 10_001]));
    assert_eq!((report.long_made, report.long_given_up), (pages, pages));
    let report = bench.group(|model| model.put(MerkAt::Base, b"long", vec![3; 300]));
    assert_eq!((report.long_made, report.long_given_up), (0, pages));
    let report = bench.group(|model| model.put(MerkAt::Base, b"long", vec![4; 10_000]));
    assert_eq!((report.long_made, report.long_given_up), (pages, 0));
    let report = bench.group(|model| Bench::remove(model, b"long"));
    assert_eq!((report.long_made, report.long_given_up), (0, pages));
    assert_eq!(report.value_given_up, 1);
}

#[test]
fn a_value_of_a_large_merk_between_values_in_their_records_goes_to_a_shared_page() {
    let mut bench = Bench::new();
    let key = |at: u16| at.to_be_bytes();
    // More nodes than a Merk that is read whole has, every second key.
    bench.group(|model| {
        for at in 0..100u16 {
            model.put(MerkAt::Base, &key(at * 2), vec![1; 20]);
        }
    });
    // Half a page of values and more, each between two values that lie
    // in their records: the Merk gets no page of its own.
    for at in [21u16, 41, 61] {
        let report = bench.group(|model| model.put(MerkAt::Base, &key(at), vec![2; 900]));
        assert_eq!(report.promoted, 0);
        assert!(!bench.value_page(&key(at)).1);
    }
    assert_eq!(bench.value_page(&key(21)).0, bench.value_page(&key(61)).0);
    assert!(!bench.model.base_own);
}

#[test]
fn rows_that_groups_change_read_back_from_the_flat_tree_after_every_write_back() {
    let mut all = MakeReport::default();
    for seed in 0..6 {
        // Many rows at first, then groups that put and remove some; and
        // a last group that removes every row.
        let (report, _) = run(100 + seed, 30, 400, 120, true);
        all.flat_made += report.flat_made;
        all.flat_new += report.flat_new;
        all.flat_given_up += report.flat_given_up;
        all.flat_split += report.flat_split;
        all.flat_joined += report.flat_joined;
        all.long_made += report.long_made;
        all.long_given_up += report.long_given_up;
    }
    println!("{all:?}");
    // Pages were shared out and joined, pages were given up, and values
    // longer than a leaf holds were made and given up.
    assert!(all.flat_split > 0 && all.flat_joined > 0, "{all:?}");
    assert!(all.flat_new > 0 && all.flat_given_up > 0, "{all:?}");
    assert!(all.long_made > 0 && all.long_given_up > 0, "{all:?}");
}

#[test]
fn a_tree_whose_every_row_goes_has_no_page_and_a_row_put_as_it_is_changes_none() {
    let mut bench = Bench::new();
    bench.model.rows_only = true;
    let mut rng = Rng::new(3);
    let rows: Vec<(Vec<u8>, Vec<u8>)> = (0..300)
        .map(|_| (row_key(&mut rng), row_value(&mut rng)))
        .collect();
    let report = bench.group(|model| model.rows.extend(rows.iter().cloned()));
    assert!(report.flat_new > 3 && report.flat_split > 0, "{report:?}");
    assert!(bench.store.flat_root().is_some());
    // Every row whose value lies in its leaf again, with the bytes it
    // has: no page is made.
    let before = bench.model.clone();
    let mut again = OwnedGroup::between(&before, &before, 2, &mut bench.rng);
    again.rows = (before.rows.iter())
        .filter(|(key, value)| flat::is_whole(key.len(), value.len()))
        .map(|(key, value)| (key.clone(), Some(value.clone())))
        .collect();
    assert!(again.rows.len() > 200 && again.rows.len() < before.rows.len());
    let (_, _, images, report) = write_back(&mut bench.store, &again).unwrap();
    assert_eq!(
        (images.len(), report.flat_made, report.flat_given_up),
        (0, 0, 0)
    );
    assert!(report.flat_read > 3);
    // A value that is longer than a leaf's entry holds lies in pages of
    // its own, which are not read: put again, it is made again.
    let long = (before.rows.iter())
        .find(|(key, value)| !flat::is_whole(key.len(), value.len()))
        .expect("a row with a long value");
    again.rows = vec![(long.0.clone(), Some(long.1.clone()))];
    again.covers = 3;
    let (_, _, _, report) = write_back(&mut bench.store, &again).unwrap();
    assert_eq!(report.flat_made, 1);
    assert!(report.long_made > 0 && report.long_made == report.long_given_up);
    bench.round = 3;
    // Every row goes: every page is given up, and the tree has no root.
    let report = bench.group(|model| model.rows.clear());
    assert_eq!(report.flat_made, 0);
    assert!(report.flat_given_up > 3, "{report:?}");
    assert_eq!(bench.store.flat_root(), None);
    assert_eq!(bench.store.numbers().count(), 0);
}
