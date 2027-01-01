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
        value, Column, Columns, Counter, Dropped, FlatBranch, FlatBranchBuilder, FlatLeafBuilder,
        Generation, Hash, Identity, Image, NamespaceEntry, NodePlace, PageKind, PageNumber, Place,
        Slot, SpinePage, Unhosted, ValuePage,
    },
    CommitVersion,
};
use lignin_store::v2::{Load, Pages, Places, TOP_LEVELS};

use super::model::Rng;
use crate::maker::make::by_walks;
use crate::maker::{
    check::{self, Seen, Walk},
    group::{
        Change, EntryBy, Group, HostingBy, LinkBy, MerkBy, Named, RecordBy, RootBy, RootKind,
        RootRow, RowBy, ValueBy,
    },
    lay_out, lay_out_relaying,
    mem::MemStore,
    GroupFault, MakeError, MakeReport, Pass, RootMade,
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

/// The columns that the row of a Merk names: the data column where the
/// Merk holds a record that no node links, since such a record is a row
/// of that column.
fn columns_of(unlinked: bool) -> Columns {
    match unlinked {
        true => Columns::NONE.with(Column::Data).unwrap(),
        false => Columns::NONE,
    }
}

/// The key of the row that names the root of a Merk that no element
/// hosts, or of a subtree that was dropped.
fn loose_row_key(merk: u64, dropped: bool) -> Vec<u8> {
    let mut key = vec![if dropped { 19 } else { 16 }];
    key.extend_from_slice(&[merk as u8; 32]);
    key.extend_from_slice(&merk.to_be_bytes()[3..]);
    key
}

/// The value of that row.
fn loose_row_value(loose: &Loose, root: Option<NodePlace>) -> Vec<u8> {
    let merk = Unhosted {
        root,
        own_value_pages: loose.own,
    };
    let (tree_type, unlinked) = (loose.merk.tree_type, loose.merk.unlinked);
    let columns = columns_of(unlinked);
    let mut value = Vec::new();
    match loose.dropped {
        true => Dropped {
            tree_type,
            columns,
            unlinked,
            merk,
        }
        .write(&mut value),
        false => NamespaceEntry {
            tree_type,
            columns,
            unlinked,
            unhosted: Some(merk),
        }
        .write(&mut value),
    }
    .unwrap();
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
    /// Something hangs under the node though its element is no tree.
    under: bool,
}

/// A Merk that no record hosts beside the root Merk: one that no element
/// hosts, or a subtree that was dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Loose {
    merk: MMerk,
    dropped: bool,
    /// Whether every value of it lies in value pages of its own, as its
    /// row says.
    own: bool,
}

/// A Merk of the model: the root Merk, the one at a position of a host,
/// or one that no record hosts, by its generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum MerkAt {
    Base,
    Hosted(u64, usize),
    Loose(u64),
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
    /// The Merks that no element hosts and the subtrees that were
    /// dropped, by their generations.
    loose: BTreeMap<u64, Loose>,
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
            // A side of more levels than a byte states is said with the
            // most that it states.
            (self.height(node.left).max(self.height(node.right))).saturating_add(1)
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
            MerkAt::Loose(merk) => self.loose[&merk].merk.root,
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
            MerkAt::Loose(merk) => (merk, self.loose[&merk].merk.tree_type >= 6),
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
        let loose = self.loose.keys().map(|&merk| MerkAt::Loose(merk));
        std::iter::once(MerkAt::Base)
            .chain(hosted)
            .chain(loose)
            .collect()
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
            Above::Root(MerkAt::Loose(merk)) => {
                self.loose.get_mut(&merk).unwrap().merk.root = child;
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
                    under: false,
                };
                self.nodes.insert(self.given, node);
                self.hang(above, Some(self.given));
            }
        }
    }

    /// Takes a node out of the forest. A Merk with a node that it hosted
    /// is a subtree that was dropped from then on, until its nodes are
    /// gone.
    fn forget(&mut self, node: u64) {
        let held = self.nodes.remove(&node).expect("the node");
        for merk in held.hosted {
            if merk.root.is_some() {
                let dropped = Loose {
                    merk,
                    dropped: true,
                    own: false,
                };
                self.loose.insert(dropped.merk.generation, dropped);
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
        self.forest_step(rng);
        // A subtree that was dropped is gone with its last node.
        self.loose
            .retain(|_, loose| !loose.dropped || loose.merk.root.is_some());
    }

    fn forest_step(&mut self, rng: &mut Rng) {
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
        match rng.below(24) {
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
                    if self.nodes[&node].hosted.is_empty() && rng.one_in(4) {
                        // Something hangs under a node whose element is no
                        // tree, or no longer does.
                        let held = self.nodes.get_mut(&node).unwrap();
                        held.under = !held.under;
                    } else if self.nodes[&node].hosted.is_empty() {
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
                        let held = self.nodes.get_mut(&node).unwrap();
                        (held.hosted, held.under) = (hosted, false);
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
            20 => {
                // A Merk with no node that no element hosts.
                self.given += 1;
                let merk = MMerk {
                    generation: self.given,
                    tree_type: rng.below(8) as u8,
                    unlinked: rng.one_in(6),
                    root: None,
                };
                let unhosted = Loose {
                    merk,
                    dropped: false,
                    own: false,
                };
                self.loose.insert(self.given, unhosted);
            }
            21 => {
                // A node of the root Merk that hosts nothing begins to
                // host a Merk that no element hosted.
                let unhosted: Vec<u64> = (self.loose.iter())
                    .filter(|(_, loose)| !loose.dropped)
                    .map(|(&merk, _)| merk)
                    .collect();
                let host = self.any_key(MerkAt::Base, rng);
                if let (false, Some((host, _))) = (unhosted.is_empty(), host)
                    && self.nodes[&host].hosted.is_empty()
                {
                    let merk = unhosted[rng.below(unhosted.len() as u64) as usize];
                    let hosted = self.loose.remove(&merk).expect("the Merk").merk;
                    let held = self.nodes.get_mut(&host).unwrap();
                    (held.hosted, held.under) = (vec![hosted], false);
                }
            }
            22..=23 => {
                // A subtree that was dropped loses some of its nodes.
                let dropped: Vec<u64> = (self.loose.iter())
                    .filter(|(_, loose)| loose.dropped)
                    .map(|(&merk, _)| merk)
                    .collect();
                if !dropped.is_empty() {
                    let merk = MerkAt::Loose(dropped[rng.below(dropped.len() as u64) as usize]);
                    for _ in 0..1 + rng.below(6) {
                        if let Some((_, key)) = self.any_key(merk, rng) {
                            self.remove_or_turn(merk, &key);
                        }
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

/// A root that a group of the model names.
#[derive(Debug, Clone)]
struct OwnedRoot {
    kind: RootKind,
    generation: u64,
    /// What the epoch below said of the values of its Merk.
    own: bool,
    root: Option<Named>,
    /// The key of its row, the type of its tree and whether its Merk
    /// holds a record that no node links, where the maker writes the row.
    row: Option<(Vec<u8>, u8, bool)>,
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
        /// With no Merk: something hangs under it all the same.
        under: bool,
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
    /// The roots: that of the root Merk first, then those of the Merks
    /// that no element hosts and of the subtrees that were dropped, and
    /// last, with no node and no row, the Merks that are gone.
    roots: Vec<OwnedRoot>,
    /// The flat rows that changed, in the order of their keys: each with
    /// its value, or `None` for one that went.
    rows: Vec<(Vec<u8>, Option<Vec<u8>>)>,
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
        // The row of a Merk that no record hosted goes where the Merk is
        // hosted now, is another kind of root now, or is gone.
        for (&merk, was) in &before.loose {
            if (after.loose.get(&merk)).is_none_or(|now| now.dropped != was.dropped) {
                rows.insert(loose_row_key(merk, was.dropped), None);
            }
        }
        let mut group = Self {
            rows: rows.into_iter().collect(),
            covers,
            counter: after.given,
            ..Self::default()
        };
        // An entry states the generation of its node's Merk, a removed
        // node's too.
        group.generations = before.generations();
        group.generations.extend(after.generations());
        group.roots.push(OwnedRoot {
            kind: RootKind::Base,
            generation: BASE,
            own: before.base_own,
            root: after.root.map(named),
            row: Some((base_row_key(), 3, false)),
        });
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
                under: held.under,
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
                    let same_hosted = was.hosted == held.hosted && was.under == held.under;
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
        // A Merk that no record hosts is named where the group changed
        // a node of it or its root, where it is such a Merk only now,
        // and now and then where nothing changed.
        let touched: HashSet<u64> = (group.entries.keys())
            .map(|node| group.generations[node])
            .collect();
        for (&merk, loose) in &after.loose {
            let was = before.loose.get(&merk);
            let same = was.is_some_and(|was| {
                was.merk.root == loose.merk.root && was.dropped == loose.dropped
            });
            if same && !touched.contains(&merk) && !rng.one_in(5) {
                continue;
            }
            group.roots.push(OwnedRoot {
                kind: match loose.dropped {
                    true => RootKind::Dropped,
                    false => RootKind::Unhosted,
                },
                generation: merk,
                own: was.is_some_and(|was| was.own && was.dropped == loose.dropped),
                root: loose.merk.root.map(named),
                row: Some((
                    loose_row_key(merk, loose.dropped),
                    loose.merk.tree_type,
                    loose.merk.unlinked,
                )),
            });
        }
        // A Merk that is gone is named as one that was dropped, with no
        // node and no row.
        let merks = |model: &Model| -> std::collections::BTreeSet<u64> {
            (model.nodes.values())
                .flat_map(|held| held.hosted.iter().map(|merk| merk.generation))
                .chain(model.loose.keys().copied())
                .collect()
        };
        let stay = merks(after);
        for gone in merks(before)
            .into_iter()
            .filter(|merk| !stay.contains(merk))
        {
            group.roots.push(OwnedRoot {
                kind: RootKind::Dropped,
                generation: gone,
                own: false,
                root: None,
                row: None,
            });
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
                    under,
                } => Change::Record(RecordBy {
                    key,
                    left: link(left),
                    right: link(right),
                    feature: SHORT_FEATURE,
                    value_hash: value_hash.as_ref(),
                    hosting: match hosted {
                        None => HostingBy::Kept,
                        Some(hosted) if hosted.is_empty() && *under => HostingBy::Under,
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
        self.roots.iter().map(|root| RootBy {
            kind: root.kind,
            generation: generation(root.generation),
            own_value_pages: root.own,
            root: root.root,
            row: (root.row.as_ref()).map(|(key, tree_type, unlinked)| RootRow {
                key,
                tree_type: *tree_type,
                columns: columns_of(*unlinked),
                unlinked: *unlinked,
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

type Images = Vec<(PageNumber, Place, Box<Image>)>;

/// What a write-back made: the roots of the group after it, the nodes
/// that were given a place, the images and the counts.
type Written = (
    Vec<RootMade>,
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
    bool,
);

/// What a write-back named beside its images and the nodes it moved:
/// the numbers it gave up, in their order, the pages of the top, and the
/// root of the flat tree.
type Rest = (Vec<PageNumber>, Vec<(PageNumber, u8)>, Option<PageNumber>);

/// Makes the group over the store, carries it out, and gives what was
/// made with all that the write-back named.
fn write_back_whole(
    store: &mut MemStore,
    group: &OwnedGroup,
) -> Result<(Written, Rest), MakeError> {
    let layout = lay_out(store, store.flat_root(), group)?;
    let made = layout.write(store)?.name_top(store)?;
    let back = made.back();
    let images: Images = (back.images())
        .map(|((page, place), image)| (page, place, Box::new(*image)))
        .collect();
    // The images come by their numbers, each at a higher place than the
    // one before it.
    for pair in images.windows(2) {
        assert!(pair[0].0 < pair[1].0 && pair[0].1 < pair[1].1);
    }
    let moved = (back.moved_nodes().iter())
        .map(|moved| (moved.identity, moved.place))
        .collect();
    let rest = (
        back.given_up().to_vec(),
        back.top_pages().to_vec(),
        back.flat_root(),
    );
    store.carry_out(back)?;
    let written = (made.roots().to_vec(), moved, images, made.report());
    Ok((written, rest))
}

/// Makes the group over the store, carries it out, and gives the place
/// of the root with what was made.
fn write_back(store: &mut MemStore, group: &OwnedGroup) -> Result<Written, MakeError> {
    write_back_whole(store, group).map(|(written, _)| written)
}

/// Takes into the model what a write-back said: the place of every node
/// that was given one, and of each root that the group named whether
/// every value of its Merk lies in value pages of its own. It gives the
/// root of the root Merk.
fn take(
    model: &mut Model,
    group: &OwnedGroup,
    roots: &[RootMade],
    moved: &[(Identity, NodePlace)],
) -> RootMade {
    for &(identity, place) in moved {
        assert!(model.nodes.contains_key(&identity.get()));
        model.places.insert(identity.get(), place);
    }
    let nodes = &model.nodes;
    model.places.retain(|node, _| nodes.contains_key(node));
    assert_eq!(group.roots.len(), roots.len());
    for (named, made) in group.roots.iter().zip(roots) {
        assert_eq!(named.kind, made.kind);
        // Each root is said where its node lies after the write-back,
        // and no Merk without a node to have values in pages of its own.
        let root = named.root.map(|root| model.places[&root.identity.get()]);
        assert_eq!(made.root, root);
        assert!(made.root.is_some() || !made.own_value_pages);
        match named.kind {
            RootKind::Base => model.base_own = made.own_value_pages,
            _ => {
                if let Some(loose) = model.loose.get_mut(&named.generation) {
                    loose.own = made.own_value_pages;
                }
            }
        }
    }
    roots[0]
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
    // The write-back named the top of the spine whole: the pages that
    // the first levels from the root have in the table as it is now.
    let top = match base.root {
        Some(root) => check::top(store, root, TOP_LEVELS).expect("the top reads"),
        None => Vec::new(),
    };
    assert_eq!(store.top(), top);
    held(store, store.flat_root(), model, base)
}

/// Holds the pages of one state of a store, whose flat tree has the
/// root `flat_root`, to the model, as [`hold`] says.
fn held<P: Pages>(store: &P, flat_root: Option<PageNumber>, model: &Model, base: RootMade) -> u64 {
    let root = base.root;
    assert_eq!(root.is_some(), model.root.is_some());
    assert_eq!(root, model.root.map(|root| model.places[&root]));
    let mut walk = Walk::new(store);
    let mut seen: BTreeMap<(MerkAt, Vec<u8>), Read> = BTreeMap::new();
    let mut own = 0;
    // The root Merk, then every Merk that no record hosts, each from
    // the root that its row names.
    let mut tops = vec![(MerkAt::Base, root, base.own_value_pages)];
    for (&merk, loose) in &model.loose {
        let root = loose.merk.root.map(|root| model.places[&root]);
        tops.push((MerkAt::Loose(merk), root, loose.own));
    }
    for (top, root, own_value_pages) in tops {
        let Some(root) = root else {
            continue;
        };
        walk.merk(root, own_value_pages, &mut |record: &Seen<'_>| {
            let node = &record.node;
            let merk = match record.host {
                None => top,
                Some((host, position)) => MerkAt::Hosted(host.get(), position),
            };
            if let Hosting::Merks(merks) = &node.hosting {
                own += (merks.iter())
                    .filter(|merk| merk.root.is_some() && merk.own_value_pages)
                    .count() as u64;
                // A Merk with no node is not said to have its values in
                // pages of its own.
                assert!(merks
                    .iter()
                    .all(|merk| merk.root.is_some() || !merk.own_value_pages));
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
                matches!(node.hosting, Hosting::Under),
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
            let (identity, place, value, child_keys, hashes, value_hash, hosted, under) =
                &seen[&(merk, held.key.clone())];
            assert_eq!(*under, held.under, "node {node}");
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
    if let Some(flat_root) = flat_root {
        walk.flat(flat_root, &mut |key, value| {
            rows.push((key.to_vec(), value.to_vec()))
        })
        .expect("the flat tree is one a reader may rely on");
    }
    let mut expected = model.rows.clone();
    expected.insert(
        base_row_key(),
        base_row_value(base.root, base.own_value_pages),
    );
    // Each Merk that no record hosts has its row, with the place its
    // root has: also one that the last group did not name.
    for (&merk, loose) in &model.loose {
        let root = loose.merk.root.map(|root| model.places[&root]);
        expected.insert(
            loose_row_key(merk, loose.dropped),
            loose_row_value(loose, root),
        );
    }
    let held = rows.iter().map(|(key, value)| (key, value));
    assert!(held.eq(expected.iter()));
    assert_eq!(flat_root.is_some(), !expected.is_empty());
    assert_eq!(walk.lost(store.numbers()), Vec::new());
    assert_eq!(walk.unnamed_values(), 0);
    own
}

/// What the groups of a run held, summed over its rounds.
#[derive(Debug, Clone, Copy, Default)]
struct Held {
    /// Nodes with something under them though their element is no tree.
    under: u64,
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
    /// their own, and the write-backs after which the root Merk's did.
    own: u64,
    base_own: u64,
    /// The roots that groups named: of Merks that no element hosts, of
    /// subtrees that were dropped, and of Merks that are gone; and the
    /// Merks that no record hosts which a group did not name.
    unhosted: u64,
    dropped: u64,
    gone: u64,
    loose_kept: u64,
    /// The Merks that no element hosted and that a node hosts now, and
    /// the subtrees that were dropped whose last node went.
    hosted_later: u64,
    reclaimed: u64,
    /// Of those subtrees, the ones that lost nodes in more than one
    /// group while they were dropped.
    in_pieces: u64,
    /// The nodes that a group does not state and that a record names
    /// as the root of a Merk which no record named so before: the root
    /// of a Merk that no record hosted, and the node that is the root
    /// of a hosted Merk once the root before it went.
    roots_first_named: u64,
}

impl Held {
    fn count(&mut self, model: &Model, group: &OwnedGroup) {
        let base: std::collections::BTreeSet<u64> =
            model.nodes_of(MerkAt::Base).into_iter().collect();
        for (node, held) in &model.nodes {
            self.under += u64::from(held.under);
            self.hosts += u64::from(!held.hosted.is_empty());
            for merk in &held.hosted {
                self.hosted += u64::from(merk.root.is_some());
                self.empty += u64::from(merk.root.is_none());
                self.deep += u64::from(!base.contains(node));
            }
        }
        for root in &group.roots {
            match (root.kind, &root.row, root.root) {
                (RootKind::Base, ..) => {}
                (RootKind::Unhosted, ..) => self.unhosted += 1,
                (RootKind::Dropped, Some(_), _) => self.dropped += 1,
                (RootKind::Dropped, None, _) => self.gone += 1,
            }
        }
        self.loose_kept += (model.loose.keys())
            .filter(|merk| group.roots.iter().all(|root| root.generation != **merk))
            .count() as u64;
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
    // In how many groups each subtree that was dropped lost a node.
    let mut pieces: HashMap<u64, u64> = HashMap::new();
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
        let hosted_roots = |model: &Model| -> HashMap<u64, Option<u64>> {
            let hosted = model.nodes.values().flat_map(|held| &held.hosted);
            hosted.map(|merk| (merk.generation, merk.root)).collect()
        };
        let named_before = hosted_roots(&before);
        for (generation, root) in hosted_roots(&model) {
            let Some(root) = root else {
                continue;
            };
            let first = named_before.get(&generation) != Some(&Some(root));
            let stays = before.nodes.contains_key(&root) && !group.entries.contains_key(&root);
            held.roots_first_named += u64::from(first && stays);
        }
        for (merk, was) in &before.loose {
            let stays = model.loose.contains_key(merk);
            if was.dropped {
                let had = before.nodes_of(MerkAt::Loose(*merk)).len();
                let has = match stays {
                    true => model.nodes_of(MerkAt::Loose(*merk)).len(),
                    false => 0,
                };
                *pieces.entry(*merk).or_default() += u64::from(has < had);
            }
            if !stays {
                held.hosted_later += u64::from(!was.dropped);
                held.reclaimed += u64::from(was.dropped);
                held.in_pieces += u64::from(was.dropped && pieces[merk] > 1);
            }
        }
        // The same group over the same pages, with the same numbers and
        // places to take, gives the same write-back, byte for byte:
        // also where the layout sums the records of each page that it
        // cuts by a walk from every one of them (M84).
        let mut twin = store.clone();
        let ((twin_root, twin_moved, twin_images, _), twin_rest) =
            by_walks(|| write_back_whole(&mut twin, &group))
                .unwrap_or_else(|error| panic!("round {round}: {error}"));
        let ((root, moved, images, report), rest) = write_back_whole(&mut store, &group)
            .unwrap_or_else(|error| panic!("round {round}: {error}"));
        assert_eq!(rest, twin_rest);
        // Only what hangs from a record at hand is moved, so the spine
        // pages that are made are no more than the pages that held a
        // record of an entry, the subtrees that were shared, the pages
        // that were joined, the new pages, and the pages that are made
        // for a value that went to another page alone, together.
        let at_hand: HashSet<PageNumber> = (group.entries.values())
            .filter_map(|(at, _)| at.map(|place| place.page()))
            .collect();
        let most = at_hand.len() as u64
            + report.shared
            + report.joined
            + report.new
            + report.spine_for_values;
        assert!(report.spine_for_values <= report.values_moved);
        // And no page is made for nothing but a subtree that moved from
        // under a record of it.
        assert_eq!(
            report.parents_outside, 0,
            "seed {seed}, round {round}: {report:?}"
        );
        assert!(
            report.made <= most,
            "round {round}: {report:?} over {}",
            at_hand.len()
        );
        assert_eq!(
            images.len() as u64,
            report.made + report.value_made + report.long_made + report.flat_made
        );
        assert_eq!((&root, &moved), (&twin_root, &twin_moved));
        assert_eq!(images.len(), twin_images.len());
        for (one, other) in images.iter().zip(&twin_images) {
            assert_eq!((one.0, one.1), (other.0, other.1));
            assert!(one.2[..] == other.2[..], "page {} differs", one.0);
        }
        // Every node that was given a place is in the list, once.
        let root = take(&mut model, &group, &root, &moved);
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
        sum.spine_for_values += report.spine_for_values;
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
        sum.places_known += report.places_known;
        sum.places_read += report.places_read;
    }
    (sum, held)
}

#[test]
fn a_forest_that_groups_change_reads_back_after_every_write_back() {
    let mut all = MakeReport::default();
    let mut held = Held::default();
    // Twenty-four runs, and two more in which a group would make a page
    // for nothing but a subtree that moved, were a subtree to leave its
    // page wherever the record that names it is in memory: one group in
    // some thousands does. The count of such pages, which every group is
    // held to, holds the rule of the record at hand in those two.
    let runs = (0..24u64)
        .map(|seed| (seed, 1 + seed * 30))
        .chain([(1019, 571), (1031, 211)]);
    for (seed, first) in runs {
        let (report, of_run) = run(seed, 40, first, 60, false);
        held.under += of_run.under;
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
        held.unhosted += of_run.unhosted;
        held.dropped += of_run.dropped;
        held.gone += of_run.gone;
        held.loose_kept += of_run.loose_kept;
        held.hosted_later += of_run.hosted_later;
        held.reclaimed += of_run.reclaimed;
        held.in_pieces += of_run.in_pieces;
        held.roots_first_named += of_run.roots_first_named;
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
        all.spine_for_values += report.spine_for_values;
        all.long_made += report.long_made;
        all.long_given_up += report.long_given_up;
        all.made += report.made;
        all.new += report.new;
        all.given_up += report.given_up;
        all.shared += report.shared;
        all.split += report.split;
        all.joined += report.joined;
        all.held_back += report.held_back;
        all.places_known += report.places_known;
        all.places_read += report.places_read;
    }
    // The groups named nodes that they did not state, and the maker
    // read a page for the place of some of them. What is held is a
    // sum over the runs: no more pages were read so than the groups
    // named roots of Merks which no record named as that root before,
    // the root of a Merk that no record hosted, which a row named, and
    // the root behind one that went, which a link named. Which node a
    // page was read for is not counted.
    println!(
        "the groups named {} nodes that they did not state, and a page was read for {} of them; \
         {} were roots that no record named as roots before",
        all.places_known + all.places_read,
        all.places_read,
        held.roots_first_named
    );
    assert!(all.places_known > 0 && all.places_read > 0, "{all:?}");
    assert!(
        all.places_read <= held.roots_first_named,
        "{all:?} {held:?}"
    );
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
    // And nodes with something under them though their element is no
    // tree.
    assert!(held.under > 0, "{held:?}");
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
    // value lies in pages of the Merk's own.
    assert!(held.own > 0 && held.base_own > 0, "{held:?}");
    // Groups named roots of all three kinds, and Merks that were gone;
    // Merks that no record hosts kept their rows through groups that did
    // not name them; Merks that no element hosted got a host; and
    // subtrees that were dropped lost their nodes over several groups.
    assert!(held.unhosted > 0 && held.dropped > 0, "{held:?}");
    assert!(held.gone > 0 && held.loose_kept > 0, "{held:?}");
    assert!(held.hosted_later > 0 && held.reclaimed > 0, "{held:?}");
    assert!(held.in_pieces > 0, "{held:?}");
}

/// A group with its entries against the order of their identities.
struct Backwards<'a>(&'a OwnedGroup);

impl Group for Backwards<'_> {
    fn covers(&self) -> CommitVersion {
        self.0.covers()
    }

    fn counter(&self) -> Counter {
        self.0.counter()
    }

    fn entry(&self, identity: Identity) -> Option<EntryBy<'_>> {
        self.0.entry(identity)
    }

    fn entries(&self) -> impl Iterator<Item = EntryBy<'_>> + '_ {
        let mut entries: Vec<EntryBy<'_>> = self.0.entries().collect();
        entries.reverse();
        entries.into_iter()
    }

    fn roots(&self) -> impl Iterator<Item = RootBy<'_>> + '_ {
        self.0.roots()
    }

    fn rows(&self) -> impl Iterator<Item = RowBy<'_>> + '_ {
        self.0.rows()
    }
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
    let (roots, moved, ..) = write_back(&mut store, &first).unwrap();
    let root = take(&mut model, &first, &roots, &moved);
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
    // A node of the root Merk that the group removed.
    let gone = outside;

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
        under: false,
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
    group.roots[0].root = Some(Named {
        identity: id(gone),
        at: good.entries[&gone].0,
    });
    assert_eq!(refused(&group), GroupFault::Removed { identity: id(gone) });
    // A root with no record and no entry.
    let mut group = good.clone();
    group.roots[0].root = Some(Named {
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
    let root = good.roots[0].root.unwrap();
    assert!(root.at.is_some());
    let entry = (group.entries.get_mut(&root.identity.get())).expect("the root has an entry");
    entry.0 = None;
    assert_eq!(
        refused(&group),
        GroupFault::Place {
            identity: root.identity
        }
    );
    // An entry that keeps the value of a node with no record.
    let mut group = good.clone();
    let fresh = (good.entries.iter())
        .find(|(_, (at, change))| at.is_none() && matches!(change, OwnedChange::Record { .. }))
        .map(|(&node, _)| node)
        .expect("the group made a node");
    match group.entries.get_mut(&fresh) {
        Some((_, OwnedChange::Record { value, .. })) => *value = None,
        _ => unreachable!(),
    }
    assert_eq!(
        refused(&group),
        GroupFault::NothingKept {
            identity: id(fresh)
        }
    );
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
    group.roots.push(OwnedRoot {
        kind: RootKind::Dropped,
        generation: BASE,
        own: false,
        root: None,
        row: None,
    });
    assert_eq!(
        refused(&group),
        GroupFault::MerkTwice {
            generation: generation(BASE)
        }
    );
    // Rows out of the order of their keys, a row twice, and a row under
    // the key of the row of a root of the group.
    let row = |key: &[u8]| (key.to_vec(), Some(vec![1]));
    for rows in [
        vec![row(&[2, 9]), row(&[2, 3])],
        vec![row(&[2, 9]), row(&[2, 9])],
        vec![row(&base_row_key())],
    ] {
        let mut group = good.clone();
        group.rows = rows;
        assert_eq!(refused(&group), GroupFault::RowOrder);
    }
    // The rows are held to their order before one of them is put: over
    // a flat tree whose root is no page, the first row would be refused
    // by the store.
    let no_page = PageNumber::new(4_000_000).unwrap();
    let mut group = good.clone();
    group.rows = vec![row(&[2, 3])];
    assert!(matches!(
        lay_out(&store, Some(no_page), &group),
        Err(MakeError::Store(_))
    ));
    group.rows = vec![row(&[2, 3]), row(&[2, 9]), row(&[2, 5])];
    match lay_out(&store, Some(no_page), &group) {
        Err(MakeError::Group(fault)) => assert_eq!(fault, GroupFault::RowOrder),
        other => panic!("{:?}", other.map(|layout| layout.report())),
    }
    // The entries against the order of their identities.
    assert!(good.entries.len() > 1);
    match lay_out(&store, store.flat_root(), &Backwards(&good)) {
        Err(MakeError::Group(fault)) => assert_eq!(fault, GroupFault::Order),
        other => panic!("{:?}", other.map(|layout| layout.report())),
    }
    // A record that states another node at the place of a child that
    // has an entry.
    let (node, side, place) = (good.entries.iter())
        .find_map(|(&node, (_, change))| {
            let OwnedChange::Record { left, right, .. } = change else {
                return None;
            };
            [left, right]
                .into_iter()
                .enumerate()
                .find_map(|(side, link)| {
                    let named = link.as_ref()?.named;
                    let has = good.entries.contains_key(&named.identity.get());
                    named.at.filter(|_| has).map(|place| (node, side, place))
                })
        })
        .expect("the group has such a link");
    let mut group = good.clone();
    match group.entries.get_mut(&node) {
        Some((_, OwnedChange::Record { left, right, .. })) => {
            let link = if side == 0 { left } else { right };
            link.as_mut().unwrap().named.identity = id(stray);
        }
        _ => unreachable!(),
    }
    assert_eq!(
        refused(&group),
        GroupFault::NoRecord {
            identity: id(stray),
            place
        }
    );
    // A node that two links of one record name.
    let mut group = good.clone();
    let twice = match group.entries.get_mut(&node) {
        Some((_, OwnedChange::Record { left, right, .. })) => {
            let (from, to) = if side == 0 {
                (left, right)
            } else {
                (right, left)
            };
            *to = from.clone();
            from.as_ref().unwrap().named.identity
        }
        _ => unreachable!(),
    };
    assert_eq!(
        refused(&group),
        GroupFault::ReachedTwice { identity: twice }
    );
    // An entry, and what names its node, at a place where the record of
    // another node lies.
    let mut group = good.clone();
    let root = good.roots[0].root.unwrap();
    group.roots[0].root = Some(Named {
        identity: root.identity,
        at: Some(place),
    });
    let entry = (group.entries.get_mut(&root.identity.get())).expect("the root has an entry");
    entry.0 = Some(place);
    assert_eq!(
        refused(&group),
        GroupFault::NoRecord {
            identity: root.identity,
            place
        }
    );
    // A root at a place of no page, and at a place in a page that is no
    // spine page.
    let flat_page = store.flat_root().expect("the flat tree has a page");
    for page in [no_page, flat_page] {
        let place = NodePlace::new(page, Slot::MIN);
        let mut group = good.clone();
        group.roots[0].root = Some(Named {
            identity: id(stray),
            at: Some(place),
        });
        assert_eq!(
            refused(&group),
            GroupFault::NoRecord {
                identity: id(stray),
                place
            }
        );
    }
    // A removed node whose entry states another Merk than the one that
    // the epoch below named it in: a Merk that the group names.
    let other = model.given + 2;
    let ended = OwnedRoot {
        kind: RootKind::Dropped,
        generation: other,
        own: false,
        root: None,
        row: None,
    };
    let mut group = good.clone();
    group.roots.push(ended.clone());
    assert!(lay_out(&store, store.flat_root(), &group).is_ok());
    group.generations.insert(outside, other);
    assert_eq!(
        refused(&group),
        GroupFault::Generation {
            identity: id(outside)
        }
    );
    // The root Merk's root with no row, and a root that has a node and
    // states no row.
    let mut group = good.clone();
    group.roots[0].row = None;
    assert_eq!(
        refused(&group),
        GroupFault::NoRow {
            generation: generation(BASE)
        }
    );
    let mut group = good.clone();
    group.roots.push(OwnedRoot {
        root: Some(Named {
            identity: id(stray),
            at: None,
        }),
        ..ended.clone()
    });
    assert_eq!(
        refused(&group),
        GroupFault::NoRow {
            generation: generation(other)
        }
    );
    // A root whose row has the key of a row of another kind, of another
    // generation, or of no row.
    for key in [
        loose_row_key(BASE, true),
        loose_row_key(other, false),
        vec![2, 9],
    ] {
        let mut group = good.clone();
        group.roots[0].row = Some((key, 3, false));
        assert_eq!(
            refused(&group),
            GroupFault::RowKey {
                generation: generation(BASE)
            }
        );
    }
    // A row of the group that names a root: an entry among the
    // namespaces of a Merk that no element hosts, and a drop record.
    let dropped = Loose {
        merk: MMerk {
            generation: other,
            tree_type: 3,
            unlinked: false,
            root: None,
        },
        dropped: true,
        own: false,
    };
    for (key, value) in [
        (loose_row_key(other, false), base_row_value(None, false)),
        (loose_row_key(other, true), loose_row_value(&dropped, None)),
    ] {
        let mut group = good.clone();
        group.rows = vec![(key, Some(value))];
        assert_eq!(refused(&group), GroupFault::RootRow);
    }
    // The root Merk named by no root, and by two.
    let mut group = good.clone();
    group.roots.remove(0);
    assert_eq!(refused(&group), GroupFault::Base { named: 0 });
    let mut group = good.clone();
    group.roots.push(OwnedRoot {
        kind: RootKind::Base,
        row: Some((loose_row_key(other, false), 3, false)),
        ..ended
    });
    assert_eq!(refused(&group), GroupFault::Base { named: 2 });
    // The group as it was is taken.
    let (roots, moved, ..) = write_back(&mut store, &good).unwrap();
    let root = take(&mut model, &good, &roots, &moved);
    hold(&store, &model, root);

    // A record that states another node at the place of a child that
    // has no entry, in the page that is read for the record: the group
    // holds the entry of one node, which names two that it did not
    // change.
    let mut bench = Bench::new();
    bench.group(|model| {
        for at in [5u8, 3, 7] {
            model.put(MerkAt::Base, &[at], vec![at; 20]);
        }
    });
    let before = bench.model.clone();
    let (top, _) = before.seek(MerkAt::Base, &[5]);
    bench.model.put(MerkAt::Base, &[5], vec![9; 20]);
    let mut group = OwnedGroup::between(&before, &bench.model, 2, &mut bench.rng);
    assert_eq!(group.entries.len(), 1);
    let place = match group.entries.get_mut(&top.expect("the node")) {
        Some((_, OwnedChange::Record { left, .. })) => {
            let link = left.as_mut().expect("a child to the left");
            link.named.identity = id(999);
            link.named.at.expect("the child has a record")
        }
        _ => panic!("the record of the node is stated"),
    };
    match lay_out(&bench.store, bench.store.flat_root(), &group) {
        Err(MakeError::Group(fault)) => assert_eq!(
            fault,
            GroupFault::NoRecord {
                identity: id(999),
                place
            }
        ),
        other => panic!("{:?}", other.map(|layout| layout.report())),
    }
    bench.model = before.clone();
    // An entry that states the hash of a child that its record does not
    // link: of a node with no child.
    let (leaf, _) = before.seek(MerkAt::Base, &[3]);
    let leaf = leaf.expect("the node");
    bench.model.put(MerkAt::Base, &[3], vec![9; 20]);
    let mut group = OwnedGroup::between(&before, &bench.model, 2, &mut bench.rng);
    match group.entries.get_mut(&leaf) {
        Some((_, change)) => {
            *change = OwnedChange::Hashes {
                left: Some(spread(1)),
                right: None,
                value_hash: None,
            }
        }
        None => panic!("the node has an entry"),
    }
    match lay_out(&bench.store, bench.store.flat_root(), &group) {
        Err(MakeError::Group(fault)) => {
            assert_eq!(fault, GroupFault::NoLink { identity: id(leaf) })
        }
        other => panic!("{:?}", other.map(|layout| layout.report())),
    }
    bench.model = before.clone();
    // A record that stays and names a node that the group removed, in a
    // page that is read: the group holds the entry of the removed node
    // and none of the record that named it.
    let (gone, _) = before.seek(MerkAt::Base, &[3]);
    let gone = gone.expect("the node");
    Bench::remove(&mut bench.model, &[3]);
    let mut group = OwnedGroup::between(&before, &bench.model, 2, &mut bench.rng);
    assert!(group.entries.len() > 1);
    group.entries.retain(|&node, _| node == gone);
    match lay_out(&bench.store, bench.store.flat_root(), &group) {
        Err(MakeError::Group(fault)) => {
            assert_eq!(fault, GroupFault::Removed { identity: id(gone) })
        }
        other => panic!("{:?}", other.map(|layout| layout.report())),
    }
}

/// The places of the keys of a balanced tree in the order that makes
/// one of a search tree by key: the middle of each run first.
fn middles(from: usize, to: usize, into: &mut Vec<usize>) {
    if from < to {
        let at = from + (to - from) / 2;
        into.push(at);
        middles(from, at, into);
        middles(at + 1, to, into);
    }
}

/// A record that an entry states names each child, and the root of
/// each Merk that it hosts, with the place of that node's record in the
/// epoch below (G2). Where the group does not state that node, the
/// maker writes the place into the record as it is given, so the place
/// has to hold the node's record. One that holds nothing, one that
/// holds a record which nothing of the group names, and one that
/// another record of the group named for its own child are each
/// refused by the rule's name, in pages that the lay-out reads for
/// nothing else; and so is the place of the other child, in the page
/// of the record. A group that says the places as they are is laid out
/// with no page read for one, and where it says another hash of the
/// child than its link had, the page is read and the node is found.
/// What the maker does not see is not asked here: the identity that
/// is said of one node alone at a place which a record before named
/// by the same link.
///
/// Each name of a record is held by itself. Two children that are said
/// to lie at one place, and the roots of two Merks of one host, are two
/// nodes to look for there: the one whose record the place does not
/// hold is refused, whichever of the two is said first and whichever
/// of them the place was named for before, also where both are said
/// by the link that the place was named with.
#[test]
fn a_node_that_a_record_names_and_no_entry_states_is_held_to_the_place_that_is_said() {
    let key = |of: u8, at: usize| vec![of, (at >> 8) as u8, at as u8];
    let mut order = Vec::new();
    middles(0, 240, &mut order);
    // The root Merk of 240 nodes, and a Merk of 60 under one of them.
    let mut bench = Bench::new();
    let mut host = 0;
    bench.group(|model| {
        for &at in &order {
            model.put(MerkAt::Base, &key(b'b', at), vec![at as u8; 100]);
        }
        host = model
            .seek(MerkAt::Base, &key(b'b', 200))
            .0
            .expect("the node");
        model.given += 1;
        let hosted = MMerk {
            generation: model.given,
            tree_type: 0,
            unlinked: false,
            root: None,
        };
        model.nodes.get_mut(&host).unwrap().hosted = vec![hosted];
        for &at in order.iter().filter(|at| **at < 60) {
            model.put(MerkAt::Hosted(host, 0), &key(b'h', at), vec![at as u8; 100]);
        }
    });
    let before = bench.model.clone();
    let page = |node: u64| before.places[&node].page();
    // The pages that a group reads for a node of the root Merk that it
    // states: the node's own, and those of the nodes above it.
    let read_for = |node: u64| -> Vec<PageNumber> {
        let above = way(&before, &before.nodes[&node].key);
        above.into_iter().map(page).collect()
    };
    let refused = |group: &OwnedGroup| match lay_out(&bench.store, bench.store.flat_root(), group) {
        Err(MakeError::Group(fault)) => fault,
        other => panic!("{:?}", other.map(|layout| layout.report())),
    };
    let laid = |group: &OwnedGroup| {
        let layout = lay_out(&bench.store, bench.store.flat_root(), group);
        layout.expect("the group is laid out").report()
    };
    let mut rng = Rng::new(5);

    // Two nodes of the root Merk whose left child lies in a page that a
    // group which states both reads for nothing else, while the right
    // child lies in the page of its record; and a third node in the
    // page of the first of those left children.
    let base = before.nodes_of(MerkAt::Base);
    let apart: Vec<(u64, u64, u64)> = (base.iter())
        .filter_map(|&node| {
            let held = &before.nodes[&node];
            let (left, right) = (held.left?, held.right?);
            let apart = !read_for(node).contains(&page(left)) && page(right) == page(node);
            (node != host && apart).then_some((node, left, right))
        })
        .collect();
    let (one, other) = (apart.iter())
        .find_map(|one| {
            let other = apart.iter().find(|other| {
                // Neither lies under the other: the children of each
                // are stated by no entry.
                let above = |node: u64| way(&before, &before.nodes[&node].key);
                let beside = !above(one.0).contains(&other.0) && !above(other.0).contains(&one.0);
                let read = [read_for(one.0), read_for(other.0)].concat();
                let left = [page(one.1), page(other.1)];
                beside && left[0] != left[1] && !read.contains(&left[0]) && !read.contains(&left[1])
            })?;
            Some((*one, *other))
        })
        .expect("two such nodes");
    let (parent, left, right) = one;
    let third = (base.iter().copied())
        .find(|&node| node != left && page(node) == page(left))
        .expect("a third node");
    let mut after = before.clone();
    for node in [parent, other.0] {
        after.put(MerkAt::Base, &before.nodes[&node].key, vec![0xee; 100]);
    }
    let good = OwnedGroup::between(&before, &after, 2, &mut rng);
    for node in [left, right, other.1, other.2, third] {
        assert!(!good.entries.contains_key(&node), "the node {node}");
    }
    let stating = |change: &dyn Fn(&mut OwnedLink)| {
        let mut group = good.clone();
        match group.entries.get_mut(&parent) {
            Some((_, OwnedChange::Record { left, .. })) => change(left.as_mut().unwrap()),
            _ => unreachable!(),
        }
        group
    };
    // Each of the two records names one child in its own page, which
    // is read, and one that it named before.
    let report = laid(&good);
    assert_eq!((report.places_known, report.places_read), (4, 0));
    let nothing = NodePlace::new(page(left), Slot::MAX);
    let wrong = [
        nothing,
        before.places[&third],
        before.places[&other.1],
        before.places[&right],
    ];
    for place in wrong {
        let group = stating(&|link| link.named.at = Some(place));
        let identity = id(left);
        assert_eq!(refused(&group), GroupFault::NoRecord { identity, place });
    }
    // The place as it is, with another hash of the child than its link
    // had: nothing that was read says that the node lies there.
    let report = laid(&stating(&|link| link.link.hash[0] ^= 1));
    assert_eq!((report.places_known, report.places_read), (3, 1));
    // Both links at the place of the left child, which lies in a page
    // that is read for nothing else. The right child is not there. And
    // where the left link says another node with the link as it was,
    // and the right link the left child, the page that is read for the
    // right link shows what the left one said.
    let both_at_the_left = |left_is: u64, right_is: u64| {
        let place = before.places[&left];
        let named = |node: u64| Named {
            identity: id(node),
            at: Some(place),
        };
        let mut group = good.clone();
        match group.entries.get_mut(&parent) {
            Some((_, OwnedChange::Record { left, right, .. })) => {
                left.as_mut().unwrap().named = named(left_is);
                right.as_mut().unwrap().named = named(right_is);
            }
            _ => unreachable!(),
        }
        group
    };
    let place = before.places[&left];
    for (left_is, right_is, not_there) in [(left, right, right), (third, left, third)] {
        let identity = id(not_there);
        assert_eq!(
            refused(&both_at_the_left(left_is, right_is)),
            GroupFault::NoRecord { identity, place },
            "the left link names {left_is} and the right link {right_is}"
        );
        // The same with the link of the left child on both sides,
        // word for word: what the record before said of the place is
        // said of both nodes, and one of them alone is taken at that
        // word.
        let mut group = both_at_the_left(left_is, right_is);
        match group.entries.get_mut(&parent) {
            Some((_, OwnedChange::Record { left, right, .. })) => {
                right.as_mut().unwrap().link = left.as_ref().unwrap().link.clone();
            }
            _ => unreachable!(),
        }
        assert_eq!(
            refused(&group),
            GroupFault::NoRecord { identity, place },
            "with one link: the left names {left_is} and the right {right_is}"
        );
    }
    // Two records of the group say one place, by the same link word
    // for word: the other record says its own left child where the
    // left child of the first lies.
    let mut group = good.clone();
    let said = match group.entries.get(&parent) {
        Some((_, OwnedChange::Record { left, .. })) => left.clone().expect("the left link"),
        _ => unreachable!(),
    };
    match group.entries.get_mut(&other.0) {
        Some((_, OwnedChange::Record { left, .. })) => {
            let left = left.as_mut().unwrap();
            left.named = Named {
                identity: id(other.1),
                at: Some(place),
            };
            left.link = said.link;
        }
        _ => unreachable!(),
    }
    let identity = id(other.1);
    assert_eq!(refused(&group), GroupFault::NoRecord { identity, place });

    // The root of the Merk under the host, which the record of the host
    // names with its place where it states what it hosts.
    let merk = before.nodes[&host].hosted[0].clone();
    let top = merk.root.expect("the root of the Merk");
    let below = before.nodes[&top].left.expect("a child of the root");
    let mut after = before.clone();
    after.put(MerkAt::Base, &before.nodes[&host].key, vec![0xee; 100]);
    let good = OwnedGroup::between(&before, &after, 2, &mut rng);
    assert!(!good.entries.contains_key(&top));
    let stating = |at: NodePlace| {
        let mut group = good.clone();
        let named = Named {
            identity: id(top),
            at: Some(at),
        };
        match group.entries.get_mut(&host) {
            Some((_, OwnedChange::Record { hosted, .. })) => {
                *hosted = Some(vec![MerkBy {
                    tree_type: merk.tree_type,
                    generation: generation(merk.generation),
                    unlinked: merk.unlinked,
                    root: Some(named),
                }]);
            }
            _ => unreachable!(),
        }
        group
    };
    // The root and its child lie in pages that the group reads for
    // nothing else.
    let read = read_for(host);
    assert!(!read.contains(&page(top)) && !read.contains(&page(below)));
    let report = laid(&stating(before.places[&top]));
    assert_eq!((report.places_known, report.places_read), (2, 0));
    let nothing = NodePlace::new(page(below), Slot::MAX);
    for place in [nothing, before.places[&below]] {
        let identity = id(top);
        assert_eq!(
            refused(&stating(place)),
            GroupFault::NoRecord { identity, place }
        );
    }
    // A second Merk under the host whose root is said at the place of
    // the first one's: another node, which is not there.
    let place = before.places[&top];
    let mut group = stating(place);
    match group.entries.get_mut(&host) {
        Some((_, OwnedChange::Record { hosted, .. })) => {
            let named = Named {
                identity: id(below),
                at: Some(place),
            };
            hosted.as_mut().unwrap().push(MerkBy {
                tree_type: merk.tree_type,
                generation: generation(before.given + 1),
                unlinked: false,
                root: Some(named),
            });
        }
        _ => unreachable!(),
    }
    let identity = id(below);
    assert_eq!(refused(&group), GroupFault::NoRecord { identity, place });
}

/// The place that a record says of a node which no entry states may
/// lie in a page that the lay-out has not read where it comes to the
/// name, and reads behind it for another record of the group. The name
/// waits until every record that the group states was read, and the
/// page shows by then what lies at the place: the record of another
/// node there is refused by the rule's name (G2), as it is in a page
/// that was read before the name. Two records that lie beside each
/// other each say a place in the page of the other, at which a node
/// lies that no entry states: whichever of the two the lay-out comes
/// to first, its name is read before the page of the place that it
/// says.
#[test]
fn a_place_in_a_page_that_is_read_behind_the_record_that_says_it_is_held_to_that_page() {
    let key = |at: usize| vec![b'b', (at >> 8) as u8, at as u8];
    let mut order = Vec::new();
    middles(0, 240, &mut order);
    let mut bench = Bench::new();
    bench.group(|model| {
        for &at in &order {
            model.put(MerkAt::Base, &key(at), vec![at as u8; 100]);
        }
    });
    let before = bench.model.clone();
    let page = |node: u64| before.places[&node].page();
    // The nodes from the root to a node, the node among them: a group
    // that states the node states them and reads their pages.
    let above = |node: u64| way(&before, &before.nodes[&node].key);
    let read_for = |node: u64| -> Vec<PageNumber> { above(node).into_iter().map(page).collect() };
    let base = before.nodes_of(MerkAt::Base);
    let with_a_left: Vec<(u64, u64)> = (base.iter())
        .filter_map(|&node| Some((node, before.nodes[&node].left?)))
        .collect();
    // Two nodes beside each other, the page of each off the way to the
    // other, and in the page of each a node that is on neither way and
    // is not the left child of the other.
    let (one, other) = (with_a_left.iter())
        .find_map(|&(one, one_left)| {
            with_a_left.iter().find_map(|&(other, other_left)| {
                let beside = !above(one).contains(&other) && !above(other).contains(&one);
                let apart =
                    !read_for(one).contains(&page(other)) && !read_for(other).contains(&page(one));
                if !(beside && apart) {
                    return None;
                }
                let stated = [above(one), above(other)].concat();
                let beside_in = |of: u64, not: u64| {
                    let mut nodes = base.iter().copied();
                    nodes.find(|&node| {
                        page(node) == page(of) && !stated.contains(&node) && node != not
                    })
                };
                let in_other = beside_in(other, one_left)?;
                let in_one = beside_in(one, other_left)?;
                Some(((one, one_left, in_other), (other, other_left, in_one)))
            })
        })
        .expect("two such nodes");
    let mut after = before.clone();
    for node in [one.0, other.0] {
        after.put(MerkAt::Base, &before.nodes[&node].key, vec![0xee; 100]);
    }
    let mut rng = Rng::new(7);
    let good = OwnedGroup::between(&before, &after, 2, &mut rng);
    for node in [one.1, one.2, other.1, other.2] {
        assert!(!good.entries.contains_key(&node), "the node {node}");
    }
    let layout = lay_out(&bench.store, bench.store.flat_root(), &good);
    layout.expect("the group is laid out");
    for (parent, left, there) in [one, other] {
        let place = before.places[&there];
        let mut group = good.clone();
        match group.entries.get_mut(&parent) {
            Some((_, OwnedChange::Record { left, .. })) => {
                left.as_mut().unwrap().named.at = Some(place);
            }
            _ => unreachable!(),
        }
        let identity = id(left);
        match lay_out(&bench.store, bench.store.flat_root(), &group) {
            Err(MakeError::Group(fault)) => {
                assert_eq!(fault, GroupFault::NoRecord { identity, place })
            }
            other => panic!("{:?}", other.map(|layout| layout.report())),
        }
    }
}

/// A store and the model of it, on which groups are carried out one
/// after the other.
struct Bench {
    store: MemStore,
    model: Model,
    rng: Rng,
    round: u64,
    /// How many nodes the last group's write-back gave a place.
    moved: usize,
}

impl Bench {
    fn new() -> Self {
        Self {
            store: MemStore::new(),
            model: Model::default(),
            rng: Rng::new(11),
            round: 0,
            moved: 0,
        }
    }

    /// Carries out what `change` does to the model as one group, holds
    /// the pages to the model, and gives what the maker counted.
    fn group(&mut self, change: impl FnOnce(&mut Model)) -> MakeReport {
        let before = self.model.clone();
        change(&mut self.model);
        self.round += 1;
        let group = OwnedGroup::between(&before, &self.model, self.round, &mut self.rng);
        let (roots, moved, _, report) = write_back(&mut self.store, &group).unwrap();
        self.moved = moved.len();
        let root = take(&mut self.model, &group, &roots, &moved);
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
fn the_hash_of_a_value_that_an_entry_states_of_a_record_that_keeps_none_makes_the_record_longer() {
    // A node with a short value and no Merk under it keeps no hash of
    // its value. An entry that states hashes alone and such a hash: the
    // record is as it was but for the hash, which it keeps from then on,
    // and its page holds the 32 bytes more.
    let mut bench = Bench::new();
    bench.group(|model| {
        for at in [5u8, 3, 7] {
            model.put(MerkAt::Base, &[at], vec![at; 20]);
        }
    });
    let before = bench.model.clone();
    let (leaf, _) = before.seek(MerkAt::Base, &[3]);
    let leaf = leaf.expect("the node");
    let place = before.places[&leaf];
    let read = |store: &MemStore, place: NodePlace| {
        let page = SpinePage::from_opened(store.page(place.page()).unwrap()).unwrap();
        assert_eq!(page.check(), Ok(()));
        let record = page.record(place.slot()).unwrap().expect("the record");
        let node = record.node().unwrap();
        let value = match node.value {
            Value::Inline(value) => value.to_vec(),
            Value::Outside { .. } => panic!("the value lies in its record"),
        };
        (record.bytes().len(), node.value_hash.copied(), value)
    };
    let (len, kept, value) = read(&bench.store, place);
    assert_eq!((kept, value), (None, vec![3; 20]));
    bench.model.put(MerkAt::Base, &[3], vec![9; 20]);
    let mut group = OwnedGroup::between(&before, &bench.model, 2, &mut bench.rng);
    match group.entries.get_mut(&leaf) {
        Some((_, change)) => {
            *change = OwnedChange::Hashes {
                left: None,
                right: None,
                value_hash: Some(spread(1)),
            }
        }
        None => panic!("the node has an entry"),
    }
    let (_, moved, ..) = write_back(&mut bench.store, &group).unwrap();
    let now = (moved.iter())
        .find(|(identity, _)| *identity == id(leaf))
        .map_or(place, |&(_, place)| place);
    assert_eq!(
        read(&bench.store, now),
        (len + 32, Some(spread(1)), vec![3; 20])
    );
    // The same of a record that keeps a hash: the hash is another, and
    // the record is as long as it was.
    let mut again = group.clone();
    again.covers = 3;
    match again.entries.get_mut(&leaf) {
        Some((at, change)) => {
            *at = Some(now);
            *change = OwnedChange::Hashes {
                left: None,
                right: None,
                value_hash: Some(spread(2)),
            }
        }
        None => panic!("the node has an entry"),
    }
    for (node, (at, _)) in again.entries.iter_mut() {
        if let Some(&(_, place)) = moved.iter().find(|(identity, _)| *identity == id(*node)) {
            *at = Some(place);
        }
    }
    let (_, moved_again, ..) = write_back(&mut bench.store, &again).unwrap();
    assert!(moved_again.is_empty(), "{moved_again:?}");
    assert_eq!(
        read(&bench.store, now),
        (len + 32, Some(spread(2)), vec![3; 20])
    );
}

#[test]
fn half_a_page_of_values_is_where_a_group_gives_a_merk_pages_of_its_own() {
    // An entry is its value and 18 bytes with a key of 8: two values of
    // 1,001 bytes are a byte under half a page.
    let entry = |value: usize| 2 + value::ENTRY_HEAD + 8 + value;
    assert_eq!(entry(1001) * 2 + 1, value::OWN_ROOM / 2);
    for (second, own) in [(1001, false), (1002, true)] {
        let mut bench = Bench::new();
        let report = bench.group(|model| model.put(MerkAt::Base, b"value..1", vec![1; 1001]));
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
    for at in 0..12u8 {
        bench.group(|model| model.put(MerkAt::Base, &key(at), vec![at; 1300]));
    }
    let pages = |bench: &Bench| -> Vec<(PageNumber, bool)> {
        (0..12u8).map(|at| bench.value_page(&key(at))).collect()
    };
    let before = pages(&bench);
    assert!(before.iter().all(|&(_, own)| own));
    let mut distinct: Vec<PageNumber> = before.iter().map(|&(page, _)| page).collect();
    distinct.dedup();
    assert!(distinct.len() >= 4);
    // A value of the same length in the middle of the Merk: its page is
    // made again, no entry goes to another page, and no other value page
    // is read, since the page holds no less than before.
    let report = bench.group(|model| model.put(MerkAt::Base, &key(5), vec![99; 1300]));
    assert_eq!((report.value_read, report.value_made), (1, 1));
    assert_eq!((report.values_moved, report.value_new), (0, 0));
    assert_eq!(before, pages(&bench));
    // A value of 128 bytes lies in its record: the entry leaves, and
    // not every value of the Merk lies in pages of its own any more.
    assert!(bench.model.base_own);
    let report = bench.group(|model| model.put(MerkAt::Base, &key(5), vec![9; 128]));
    assert_eq!(report.values_moved, 0);
    assert!(!bench.model.base_own);
    // A value in a page again, and the Merk is asked anew: every value
    // lies in a page of its own.
    bench.group(|model| model.put(MerkAt::Base, &key(5), vec![9; 1300]));
    assert!(bench.model.base_own);
    assert!(bench.value_page(&key(5)).1);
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
    // A Merk with no node is not said to have every value in pages of
    // its own.
    assert!(bench.model.root.is_none() && !bench.model.base_own);
    // A value whose pages its entry cannot list has them listed by index
    // pages, which are made and given up with them.
    let len = 4_200_000usize;
    assert_eq!(value::list_level(4, len as u32), 1);
    let listed = len.div_ceil(long::LONG_ROOM);
    let most = (listed + listed.div_ceil(long::INDEX_ENTRIES)) as u64;
    let report = bench.group(|model| model.put(MerkAt::Base, b"long", vec![5; len]));
    assert!(report.long_made > listed as u64 - 2 && report.long_made <= most);
    let made = report.long_made;
    let report = bench.group(|model| Bench::remove(model, b"long"));
    assert_eq!((report.long_made, report.long_given_up), (0, made));
    assert_eq!(bench.store.numbers().count(), 1);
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
fn a_merk_that_a_group_makes_with_more_nodes_than_are_read_whole_gets_pages_of_its_own() {
    let mut bench = Bench::new();
    let key = |at: u16| at.to_be_bytes();
    // A hundred nodes in one group, each with its value outside its
    // record: more nodes than a Merk that is read whole has, and none of
    // them was there before the group.
    let entry = 2 + value::ENTRY_HEAD + 2 + 300;
    let report = bench.group(|model| {
        for at in 0..100u16 {
            model.put(MerkAt::Base, &key(at * 2), vec![1; 300]);
        }
    });
    // Pages of the Merk's own and no shared page: each takes the entries
    // as far as it can, in the order of the keys, and names the next.
    let a_page = value::OWN_ROOM / entry;
    let pages = 100usize.div_ceil(a_page) as u64;
    assert_eq!(
        (report.promoted, report.value_new, report.values_moved),
        (1, pages, 0)
    );
    let mut page = bench.value_page(&key(0)).0;
    for at in 0..100u16 {
        let (now, own) = bench.value_page(&key(at * 2));
        assert!(own, "the value of node {at}");
        if now != page {
            assert_eq!(usize::from(at) % a_page, 0, "node {at}");
            assert_eq!(bench.next(page), Some(now));
            page = now;
        }
    }
    assert_eq!(bench.next(page), None);
    // Every value of the Merk lies in pages of its own, and the
    // write-back says so.
    assert!(bench.model.base_own);
    // A value that comes later finds its neighbours in those pages.
    let report = bench.group(|model| model.put(MerkAt::Base, &key(41), vec![2; 300]));
    assert_eq!(report.promoted, 0);
    assert!(bench.value_page(&key(41)).1 && bench.model.base_own);
}

#[test]
fn half_a_page_of_values_is_where_a_merk_that_a_group_makes_gets_pages_of_its_own() {
    // As for a Merk that is read whole: two values of 1,001 bytes under
    // keys of 8 are a byte under half a page.
    let entry = |value: usize| 2 + value::ENTRY_HEAD + 8 + value;
    assert_eq!(entry(1001) * 2 + 1, value::OWN_ROOM / 2);
    let key = |at: u64| at.to_be_bytes();
    for (second, own) in [(1001, false), (1002, true)] {
        let mut bench = Bench::new();
        // A hundred nodes in one group, two of them with a value
        // outside its record.
        let report = bench.group(|model| {
            for at in 0..100u64 {
                let value = match at {
                    30 => vec![1; 1001],
                    60 => vec![2; second],
                    _ => vec![0; 20],
                };
                model.put(MerkAt::Base, &key(at), value);
            }
        });
        // Under half a page they lie together in one shared page, with
        // half a page in one page of the Merk's own.
        assert_eq!(
            (report.promoted, report.value_new, report.values_moved),
            (u64::from(own), 1, 0)
        );
        let (one, other) = (bench.value_page(&key(30)), bench.value_page(&key(60)));
        assert_eq!((one.0 == other.0, one.1, other.1), (true, own, own));
        // The other values lie in their records, so the Merk is not said
        // to have every value in pages of its own.
        assert!(!bench.model.base_own);
    }
}

#[test]
fn a_merk_with_a_node_that_gets_more_than_are_read_whole_in_one_group_is_laid_whole() {
    let mut bench = Bench::new();
    let key = |at: u16| at.to_be_bytes();
    // One node with a value outside its record: under half a page, in a
    // shared page.
    bench.group(|model| model.put(MerkAt::Base, &key(50), vec![1; 300]));
    assert!(!bench.value_page(&key(50)).1 && !bench.model.base_own);
    // A hundred more in one group. One node of the Merk has a record
    // below, so the Merk is read whole: its values go into pages of its
    // own, the one that lay in a shared page with them, and that page
    // is given up.
    let report = bench.group(|model| {
        for at in 0..100u16 {
            model.put(MerkAt::Base, &key(100 + at), vec![2; 300]);
        }
    });
    assert_eq!(
        (report.promoted, report.values_moved, report.value_given_up),
        (1, 1, 1)
    );
    assert!(bench.value_page(&key(50)).1);
    assert!((0..100u16).all(|at| bench.value_page(&key(100 + at)).1));
    assert!(bench.model.base_own);
}

#[test]
fn a_merk_is_read_whole_while_at_most_64_of_its_nodes_were_there_before_the_group() {
    let key = |at: u16| at.to_be_bytes();
    for (old, own) in [(64u16, true), (65, false)] {
        let mut bench = Bench::new();
        // Nodes with their values in their records, and one with its
        // value in a shared page.
        bench.group(|model| {
            for at in 0..old {
                let value = match at {
                    7 => vec![1; 300],
                    _ => vec![0; 20],
                };
                model.put(MerkAt::Base, &key(at), value);
            }
        });
        assert!(!bench.value_page(&key(7)).1);
        // A hundred nodes more in one group, each with a value outside
        // its record. With 64 records below the Merk is read whole and
        // gets pages of its own, the value from the shared page with
        // the others; with 65 it is not, and every value goes into a
        // shared page.
        let report = bench.group(|model| {
            for at in 0..100u16 {
                model.put(MerkAt::Base, &key(1000 + at), vec![2; 300]);
            }
        });
        assert_eq!(
            (report.promoted, report.values_moved),
            (u64::from(own), u64::from(own))
        );
        assert_eq!(bench.value_page(&key(7)).1, own);
        assert!((0..100u16).all(|at| bench.value_page(&key(1000 + at)).1 == own));
        // Values lie in records: the Merk is not said to have every
        // value in pages of its own.
        assert!(!bench.model.base_own);
    }
}

#[test]
fn a_merk_that_is_laid_whole_with_less_than_half_a_page_keeps_its_values_in_one_shared_page() {
    let mut bench = Bench::new();
    let key = |at: u16| at.to_be_bytes();
    // Five such entries are less than half a page.
    let entry = 2 + value::ENTRY_HEAD + 2 + 300;
    assert!(5 * entry < value::OWN_ROOM / 2);
    // Two nodes, each with its value outside its record: together in
    // one shared page.
    bench.group(|model| {
        model.put(MerkAt::Base, &key(10), vec![1; 300]);
        model.put(MerkAt::Base, &key(20), vec![1; 300]);
    });
    let (one, other) = (bench.value_page(&key(10)), bench.value_page(&key(20)));
    assert_eq!((one.0 == other.0, one.1, other.1), (true, false, false));
    // A hundred nodes more in one group, three of them with a value
    // outside its record. Two nodes of the Merk have a record below, so
    // it is read whole and laid whole: the three go into the shared
    // page that holds the two, no value moves and no value page is new.
    let report = bench.group(|model| {
        for at in 0..100u16 {
            let value = match at {
                30 | 60 | 90 => vec![2; 300],
                _ => vec![0; 20],
            };
            model.put(MerkAt::Base, &key(1000 + at), value);
        }
    });
    assert_eq!(
        (report.promoted, report.values_moved, report.value_new),
        (0, 0, 0)
    );
    let home = bench.value_page(&key(10));
    assert!(!home.1);
    for at in [20u16, 1030, 1060, 1090] {
        assert_eq!(bench.value_page(&key(at)), home, "the value of node {at}");
    }
    assert!(!bench.model.base_own);
}

#[test]
fn a_merk_with_pages_of_its_own_that_gets_many_nodes_in_one_group_keeps_them_in_its_pages() {
    let mut bench = Bench::new();
    let key = |at: u16| at.to_be_bytes();
    // Thirty nodes with values outside their records: pages of the
    // Merk's own.
    bench.group(|model| {
        for at in 0..30u16 {
            model.put(MerkAt::Base, &key(at * 10), vec![1; 300]);
        }
    });
    assert!(bench.model.base_own);
    // A hundred more in one group: the Merk has pages of its own, so
    // each value goes by its neighbours into them, and none moves to a
    // shared page.
    let report = bench.group(|model| {
        for at in 0..100u16 {
            model.put(MerkAt::Base, &key(at * 10 + 5), vec![2; 300]);
        }
    });
    assert_eq!(report.promoted, 0);
    assert!((0..100u16).all(|at| bench.value_page(&key(at * 10 + 5)).1));
    assert!((0..30u16).all(|at| bench.value_page(&key(at * 10)).1));
    assert!(bench.model.base_own);
}

#[test]
fn a_merk_of_more_nodes_than_are_read_whole_that_was_there_gets_no_page_of_its_own() {
    let mut bench = Bench::new();
    let key = |at: u16| at.to_be_bytes();
    bench.group(|model| {
        for at in 0..100u16 {
            model.put(MerkAt::Base, &key(at), vec![1; 20]);
        }
    });
    // Every node gets a value outside its record in one group. The
    // nodes were there before it: the Merk is not laid whole, and with
    // no page of its own beside a value each goes into a shared page.
    let report = bench.group(|model| {
        for at in 0..100u16 {
            model.put(MerkAt::Base, &key(at), vec![2; 300]);
        }
    });
    assert_eq!(report.promoted, 0);
    assert!((0..100u16).all(|at| !bench.value_page(&key(at)).1));
    assert!(!bench.model.base_own);
}

#[test]
fn rows_that_groups_change_read_back_from_the_flat_tree_after_every_write_back() {
    let mut all = MakeReport::default();
    for seed in 0..6 {
        // Many rows at first, then groups that put and remove some.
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
fn a_row_put_as_it_is_changes_no_page_and_rows_that_go_leave_the_row_of_the_root_merk() {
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
    // A row that is not there is taken out: nothing changes.
    again.rows = vec![(vec![2, 0, 9], None)];
    again.covers = 4;
    let (_, _, images, report) = write_back(&mut bench.store, &again).unwrap();
    assert_eq!((images.len(), report.flat_given_up), (0, 0));
    bench.round = 4;
    // Every row of the model goes: the pages are given up but one leaf,
    // which holds the row that names the root of the root Merk.
    let report = bench.group(|model| model.rows.clear());
    assert_eq!(report.flat_made, 1);
    assert!(report.flat_given_up > 3, "{report:?}");
    assert_eq!(bench.store.numbers().count(), 1);
}

/// Writes a leaf of the flat tree with a row of eight bytes under each
/// of `keys`, as a load does, and gives its number. Under the key of the
/// row of the root Merk it writes that row, of a Merk with no node.
fn leaf_of(store: &mut MemStore, keys: &[&[u8]]) -> PageNumber {
    let (number, place) = (store.number().unwrap(), store.place().unwrap());
    let shared = flat::common_prefix_len(keys[0], keys[keys.len() - 1]);
    let mut builder = FlatLeafBuilder::new(number, &keys[0][..shared]).unwrap();
    let of_base = base_row_value(None, false);
    for key in keys {
        let bytes: &[u8] = match *key == base_row_key() {
            true => &of_base,
            false => &[7; 8],
        };
        builder.push(key, &value::EntryValue::Whole(bytes)).unwrap();
    }
    let image = builder.finish(place).unwrap();
    store.write(number, place, &image).unwrap();
    number
}

/// Writes a branch of the flat tree, as a load does, and gives its
/// number.
fn branch_of(
    store: &mut MemStore,
    level: u8,
    first: PageNumber,
    separators: &[(&[u8], PageNumber)],
) -> PageNumber {
    let (number, place) = (store.number().unwrap(), store.place().unwrap());
    let (low, high) = (separators[0].0, separators[separators.len() - 1].0);
    let shared = flat::common_prefix_len(low, high);
    let mut builder = FlatBranchBuilder::new(number, level, &low[..shared], first).unwrap();
    for (separator, child) in separators {
        builder.push(separator, *child).unwrap();
    }
    let image = builder.finish(place).unwrap();
    store.write(number, place, &image).unwrap();
    number
}

/// A group that changes nothing but these rows, over a root Merk with
/// no node.
fn rows_alone(rows: Vec<(Vec<u8>, Option<Vec<u8>>)>) -> OwnedGroup {
    OwnedGroup {
        roots: vec![OwnedRoot {
            kind: RootKind::Base,
            generation: BASE,
            own: false,
            root: None,
            row: Some((base_row_key(), 3, false)),
        }],
        rows,
        covers: 1,
        ..OwnedGroup::default()
    }
}

/// The keys of the rows of the flat tree, as a walk reads them; no page
/// of the store is one that nothing names.
fn keys_of(store: &MemStore) -> Vec<Vec<u8>> {
    let mut walk = Walk::new(store);
    let mut keys = Vec::new();
    if let Some(root) = store.flat_root() {
        walk.flat(root, &mut |key, _| keys.push(key.to_vec()))
            .expect("the flat tree is one a reader may rely on");
    }
    assert_eq!(walk.lost(store.numbers()), Vec::new());
    keys
}

#[test]
fn a_tree_that_loses_its_last_row_gives_its_page_up() {
    // One leaf with one row, whose key is before the key of the row of
    // the root Merk. The row goes, and its leaf, which is the root, is
    // given up; the row of the root Merk, which every group puts, then
    // comes into a new leaf. The tree that the group leaves has that row.
    let mut store = MemStore::new();
    let only = leaf_of(&mut store, &[&[2, 0, 9]]);
    let group = rows_alone(vec![(vec![2, 0, 9], None)]);
    let layout = lay_out(&store, Some(only), &group).unwrap();
    let made = layout.write(&mut store).unwrap().name_top(&store).unwrap();
    let report = made.report();
    assert_eq!((report.flat_given_up, report.flat_new), (1, 1));
    assert_eq!(made.back().given_up(), &[only]);
    store.carry_out(made.back()).unwrap();
    assert_eq!(keys_of(&store), vec![base_row_key()]);
}

#[test]
fn branches_that_share_out_give_the_branch_above_a_key_that_it_is_held_to() {
    // A tree of three levels of pages. Its root has three separators:
    // a short one and two of 1,800 bytes. Under the short one, to the
    // left, a branch of two leaves, and to the right a branch whose two
    // separators are as long as a key may be.
    let longest = |first: u8| vec![first; flat::MAX_KEY];
    let (c, d) = (longest(b'c'), longest(b'd'));
    let under = |first: u8, last: u8| [&[first; 1_800][..], &[last]].concat();
    let (e, f) = (vec![b'e'; 1_800], vec![b'f'; 1_800]);
    let mut store = MemStore::new();
    let base = base_row_key();
    let leaves = [
        leaf_of(&mut store, &[&base, b"a0"]),
        leaf_of(&mut store, &[b"a1"]),
        leaf_of(&mut store, &[b"b0"]),
        leaf_of(&mut store, &[&c]),
        leaf_of(&mut store, &[&d]),
        leaf_of(&mut store, &[&under(b'e', 0)]),
        leaf_of(&mut store, &[&under(b'e', 1)]),
        leaf_of(&mut store, &[&under(b'f', 0)]),
        leaf_of(&mut store, &[&under(b'f', 1)]),
    ];
    let left = branch_of(&mut store, 1, leaves[0], &[(b"a1", leaves[1])]);
    let right = branch_of(
        &mut store,
        1,
        leaves[2],
        &[(&c, leaves[3]), (&d, leaves[4])],
    );
    let third = branch_of(&mut store, 1, leaves[5], &[(&under(b'e', 1), leaves[6])]);
    let fourth = branch_of(&mut store, 1, leaves[7], &[(&under(b'f', 1), leaves[8])]);
    let top = branch_of(
        &mut store,
        2,
        left,
        &[(b"b", right), (&e, third), (&f, fourth)],
    );
    // The row `a0` goes. Its leaf goes into the one behind it, the
    // branch over the two has no separator left and shares out with the
    // branch behind it: the two hold three separators that one branch
    // does not take, and the long one between them goes up in the place
    // of the short one. The root does not hold it with its other two,
    // and is shared out: a root above it has one separator.
    let group = rows_alone(vec![(b"a0".to_vec(), None)]);
    let layout = lay_out(&store, Some(top), &group).unwrap();
    let made = layout.write(&mut store).unwrap().name_top(&store).unwrap();
    let report = made.report();
    assert_eq!((report.flat_joined, report.flat_split), (1, 1));
    store.carry_out(made.back()).unwrap();
    let root = store.flat_root().expect("a root");
    let level = FlatBranch::from_opened(store.page(root).unwrap())
        .unwrap()
        .level();
    assert_eq!(level, 3);
    let expected: Vec<Vec<u8>> = vec![
        base,
        b"a1".to_vec(),
        b"b0".to_vec(),
        c,
        d,
        under(b'e', 0),
        under(b'e', 1),
        under(b'f', 0),
        under(b'f', 1),
    ];
    assert_eq!(keys_of(&store), expected);
}

#[test]
fn a_group_that_changes_rows_alone_names_the_top_of_the_spine_as_it_is() {
    let mut bench = Bench::new();
    bench.group(|model| {
        for at in 0..200u16 {
            model.put(MerkAt::Base, &(at * 37 % 200).to_be_bytes(), vec![1; 100]);
        }
    });
    let top = bench.store.top().to_vec();
    assert!(top.len() > 1, "{top:?}");
    // The group names the root of the root Merk, which it did not
    // change: no spine page is made, and the top is named as it was.
    let report = bench.group(|model| {
        model.rows.insert(vec![2, 0, 9], vec![1; 10]);
    });
    assert_eq!((report.made, report.flat_made), (0, 1));
    assert_eq!(bench.store.top(), top);
}

#[test]
fn the_row_of_a_root_follows_the_roots_place_and_a_row_that_stays_as_it_is_is_not_made() {
    let mut bench = Bench::new();
    let key = |at: u8| [b'k', at];
    // The first group makes the row with the root's place.
    let report = bench.group(|model| {
        for at in [5u8, 3, 7] {
            model.put(MerkAt::Base, &key(at), vec![at; 20]);
        }
    });
    assert_eq!((report.flat_new, report.flat_made), (1, 1));
    // Another node under the same root, which stays where it lies: the
    // row is read, and no flat page is made.
    let report = bench.group(|model| model.put(MerkAt::Base, &key(4), vec![4; 20]));
    assert_eq!((report.flat_read, report.flat_made), (1, 0));
    // Another node is the root: the row names its place.
    let before = bench.model.root;
    let report = bench.group(|model| Bench::remove(model, &key(5)));
    assert_ne!(bench.model.root, before);
    assert_eq!((report.flat_read, report.flat_made), (1, 1));
    // The root Merk loses its last node: the row names no root.
    let report = bench.group(|model| {
        for at in [3u8, 4, 7] {
            Bench::remove(model, &key(at));
        }
    });
    assert_eq!(bench.model.root, None);
    assert_eq!((report.flat_made, report.given_up), (1, 1));
}

#[test]
fn leaves_that_lost_rows_and_are_under_half_join_the_leaf_beside_them() {
    let mut bench = Bench::new();
    bench.model.rows_only = true;
    // Rows of one size, some forty to a leaf.
    let key = |at: u16| [&[2u8; 38][..], &at.to_be_bytes()].concat();
    let report = bench.group(|model| {
        for at in 0..600u16 {
            model.rows.insert(key(at), vec![at as u8; 100]);
        }
    });
    let leaves = |store: &MemStore| {
        (store.numbers())
            .filter(|&page| store.page(page).unwrap()[0] == PageKind::FlatLeaf as u8)
            .count() as u64
    };
    let before = leaves(&bench.store);
    assert!(before > 12 && report.flat_split + 1 >= before, "{report:?}");
    // Three rows of four go. No leaf loses its last row, and every leaf
    // is under half: each takes in the leaf behind it while the two fill
    // no more than nine tenths.
    let report = bench.group(|model| {
        for at in (0..600u16).filter(|at| at % 4 != 0) {
            model.rows.remove(&key(at));
        }
    });
    let after = leaves(&bench.store);
    assert!(after * 2 <= before, "{before} {after}");
    assert_eq!(report.flat_joined, before - after);
    assert_eq!(report.flat_given_up, report.flat_joined);
}

#[test]
fn two_leaves_that_fill_more_than_nine_tenths_together_stay_two() {
    let mut bench = Bench::new();
    bench.model.rows_only = true;
    let key = |at: u16| [&[2u8; 38][..], &at.to_be_bytes()].concat();
    let leaves = |store: &MemStore| {
        (store.numbers())
            .filter(|&page| store.page(page).unwrap()[0] == PageKind::FlatLeaf as u8)
            .count()
    };
    // Sixty rows are more than two leaves hold. The first two leaves
    // hold rows of these alone, about twenty each; the row of the root
    // Merk lies in the last.
    bench.group(|model| {
        for at in 0..60u16 {
            model.rows.insert(key(at), vec![at as u8; 100]);
        }
    });
    assert_eq!(leaves(&bench.store), 3);
    // The first loses three rows and is under half. A leaf would hold
    // what the first two have, at more than nine tenths: they stay two.
    let report = bench.group(|model| {
        for at in 0..3u16 {
            model.rows.remove(&key(at));
        }
    });
    assert_eq!((leaves(&bench.store), report.flat_joined), (3, 0));
    // Six rows fewer, and the two fill less than nine tenths: one leaf.
    let report = bench.group(|model| {
        for at in 3..9u16 {
            model.rows.remove(&key(at));
        }
    });
    assert_eq!((leaves(&bench.store), report.flat_joined), (2, 1));
}

#[test]
fn a_merk_that_loses_every_node_is_not_said_to_have_its_values_in_pages_of_its_own() {
    let mut bench = Bench::new();
    let key = |at: u8| [b'k', at];
    // Two values that are more than half a page: they lie in a page of
    // the Merk's own, and the write-back says so of the Merk.
    bench.group(|model| {
        for at in [1u8, 2] {
            model.put(MerkAt::Base, &key(at), vec![at; 1_100]);
        }
    });
    assert!(bench.model.base_own && bench.value_page(&key(1)).1);
    // Both nodes go in one group: the page is given up, and the Merk,
    // which has no node, is not said to have values in pages of its own.
    let report = bench.group(|model| {
        for at in [1u8, 2] {
            Bench::remove(model, &key(at));
        }
    });
    assert_eq!(report.value_given_up, 1);
    assert!(bench.model.root.is_none() && !bench.model.base_own);
}

#[test]
fn values_that_come_into_a_shared_page_end_what_was_said_of_pages_of_the_merks_own() {
    let mut bench = Bench::new();
    let key = |at: u8| [b'k', at];
    bench.group(|model| {
        for at in [1u8, 2] {
            model.put(MerkAt::Base, &key(at), vec![at; 1_100]);
        }
    });
    assert!(bench.model.base_own);
    // In one group both nodes go and a node comes whose value is under
    // half a page. The page of the Merk's own is given up, the value
    // lies in a shared page, and the Merk, which has a node, is not said
    // to have every value in pages of its own.
    let report = bench.group(|model| {
        for at in [1u8, 2] {
            Bench::remove(model, &key(at));
        }
        model.put(MerkAt::Base, &key(3), vec![3; 500]);
    });
    assert_eq!((report.value_given_up, report.value_new), (1, 1));
    assert!(bench.model.root.is_some());
    assert!(!bench.value_page(&key(3)).1);
    assert!(!bench.model.base_own);
}

#[test]
fn a_record_that_stays_in_its_page_keeps_its_slot_and_one_that_comes_takes_the_lowest_free() {
    let mut bench = Bench::new();
    bench.group(|model| {
        for at in [5u8, 3, 7, 1, 9] {
            model.put(MerkAt::Base, &[at], vec![at; 20]);
        }
    });
    let place = |bench: &Bench, key: u8| {
        let (node, _) = bench.model.seek(MerkAt::Base, &[key]);
        bench.model.places[&node.expect("the node")]
    };
    let before: Vec<NodePlace> = [5u8, 3, 7, 1, 9]
        .iter()
        .map(|&key| place(&bench, key))
        .collect();
    // The five records lie in one page, in the slots from the lowest.
    let mut slots: Vec<usize> = before.iter().map(|at| at.slot().index()).collect();
    slots.sort_unstable();
    assert_eq!(slots, vec![0, 1, 2, 3, 4]);
    assert!(before.iter().all(|at| at.page() == before[0].page()));
    // Another value in the record of one of them: no record has another
    // place.
    let report = bench.group(|model| model.put(MerkAt::Base, &[3], vec![8; 30]));
    assert_eq!((report.made, bench.moved), (1, 0));
    // One goes. The four that stay keep their slots, the record above it
    // is written again where it lay.
    let freed = place(&bench, 3);
    let report = bench.group(|model| Bench::remove(model, &[3]));
    assert_eq!((report.made, bench.moved), (1, 0));
    for (at, key) in before.iter().zip([5u8, 3, 7, 1, 9]) {
        if key != 3 {
            assert_eq!(place(&bench, key), *at);
        }
    }
    // One comes: it takes the slot that was freed, which is the lowest
    // free one, and is the one record that is given a place.
    bench.group(|model| model.put(MerkAt::Base, &[4], vec![4; 20]));
    assert_eq!(bench.moved, 1);
    assert_eq!(place(&bench, 4), freed);
}

#[test]
fn a_value_goes_into_the_page_of_its_merks_own_that_holds_the_nearest_key_below_it() {
    let mut bench = Bench::new();
    let key = |at: u8| [b'k', at, 0];
    for at in 0..12u8 {
        bench.group(|model| model.put(MerkAt::Base, &key(at), vec![at; 900]));
    }
    let of: Vec<PageNumber> = (0..12u8)
        .map(|at| {
            let (page, own) = bench.value_page(&key(at));
            assert!(own);
            page
        })
        .collect();
    // Two keys that follow each other and lie in two pages: a value
    // under a key between them goes into the page of the lower, which
    // has room for it.
    let lower = (0..11usize)
        .find(|&at| of[at] != of[at + 1])
        .expect("two pages");
    let between = [b'k', lower as u8, 1];
    let report = bench.group(|model| model.put(MerkAt::Base, &between, vec![7; 150]));
    assert_eq!((report.value_shared, report.value_split), (0, 0));
    assert_eq!(bench.value_page(&between).0, of[lower]);
    assert_ne!(of[lower], of[lower + 1]);
    // No key is below the lowest: the page of the nearest key above
    // takes a value under a lower key still.
    let lowest = [b'a', 0, 0];
    bench.group(|model| model.put(MerkAt::Base, &lowest, vec![8; 150]));
    assert_eq!(bench.value_page(&lowest).0, bench.value_page(&key(0)).0);
}

#[test]
fn a_node_with_something_under_it_though_its_element_is_no_tree_comes_through() {
    let mut bench = Bench::new();
    bench.group(|model| {
        for at in [5u8, 3, 7] {
            model.put(MerkAt::Base, &[at], vec![at; 20]);
        }
    });
    let under = |model: &mut Model, key: u8, under: bool| {
        let (node, _) = model.seek(MerkAt::Base, &[key]);
        model.nodes.get_mut(&node.expect("the node")).unwrap().under = under;
    };
    // The record says so from the group that states it, through groups
    // that change the node otherwise or not at all, until a group states
    // that nothing hangs under it.
    bench.group(|model| under(model, 3, true));
    bench.group(|model| model.put(MerkAt::Base, &[3], vec![9; 30]));
    bench.group(|model| model.put(MerkAt::Base, &[4], vec![4; 20]));
    bench.group(|model| under(model, 3, false));
}

/// The key at `at` of the keys of [`chains`], `long` bytes long.
fn chain_key(at: u8, long: usize) -> Vec<u8> {
    let mut key = vec![b'k'; long];
    key[long - 1] = at;
    key
}

/// A root Merk of `2 * each + 1` nodes with keys of `long` bytes and
/// values of `value` bytes that one group made. The root has the middle
/// key; the keys below it hang from one another to the right and the
/// keys above it to the left, so that the keys nearest to the root's are
/// the deepest.
fn chains(each: u8, long: usize, value: usize) -> Bench {
    let mut bench = Bench::new();
    bench.group(|model| {
        let below = 0..each;
        let above = (each + 1..=2 * each).rev();
        for at in [each].into_iter().chain(below).chain(above) {
            model.put(MerkAt::Base, &chain_key(at, long), vec![at; value]);
        }
    });
    bench
}

/// The nodes on the way from the root of the root Merk to the node
/// under `key`, that node the last.
fn way(model: &Model, key: &[u8]) -> Vec<u64> {
    let mut way = Vec::new();
    let mut at = model.root;
    while let Some(node) = at {
        way.push(node);
        let held = &model.nodes[&node];
        at = match key.cmp(&held.key) {
            std::cmp::Ordering::Equal => return way,
            std::cmp::Ordering::Less => held.left,
            std::cmp::Ordering::Greater => held.right,
        };
    }
    panic!("no node under the key");
}

/// The store with links that lead in a round of `rounds` records: the
/// record that names the last node of `way` names the record of the
/// node `rounds` before the last in its place. Every record of the page
/// is in its form and the page under its checksum.
fn turned_back(store: &MemStore, model: &Model, way: &[u64], rounds: usize) -> MemStore {
    let last = way.len() - 1;
    let place_of = |at: usize| model.places[&way[at]];
    let (from, old, new) = (place_of(last - 1), place_of(last), place_of(last - rounds));
    let number = from.page();
    let (place, image) = store.get(number).expect("the page of the record");
    let page = SpinePage::from_opened(image).unwrap();
    let mut builder = lignin_format::v2::SpineBuilder::new(number);
    let mut turned = 0;
    for index in 0..Slot::PER_PAGE {
        let slot = Slot::new(index).unwrap();
        let Some(mut node) = page.node(slot).unwrap() else {
            continue;
        };
        if slot == from.slot() {
            for link in [&mut node.left, &mut node.right].into_iter().flatten() {
                if link.child == old {
                    link.child = new;
                    turned += 1;
                }
            }
        }
        builder.push(slot, &node).unwrap();
    }
    assert_eq!(turned, 1);
    let mut store = store.clone();
    store.swap(number, Box::new(builder.finish(place).unwrap()));
    store
}

/// What the layout of the group over the store ends in. A layout that
/// has not ended after a minute is taken for one that does not end: it
/// runs on a thread of its own, which the test leaves behind.
fn ends(
    store: &MemStore,
    flat_root: Option<PageNumber>,
    group: &OwnedGroup,
) -> Result<MakeReport, MakeError> {
    let (store, group) = (store.clone(), group.clone());
    let (tell, told) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let ended = lay_out(&store, flat_root, &group).map(|layout| layout.report());
        let _ = tell.send(ended);
    });
    told.recv_timeout(std::time::Duration::from_secs(60))
        .expect("the layout does not end")
}

/// The layout of the group over the store ends with the error of links
/// that lead deeper than a Merk is, of the root Merk, and took nothing
/// of the store.
fn too_deep(store: &MemStore, group: &OwnedGroup) {
    let error = match ends(store, store.flat_root(), group) {
        Ok(report) => panic!("{report:?}"),
        Err(error) => error,
    };
    assert!(
        matches!(error, MakeError::TooDeep { generation: named } if named == generation(BASE)),
        "{error}"
    );
    assert_eq!(
        error.to_string(),
        format!(
            "the links of the Merk of generation {} lead deeper than a Merk is",
            generation(BASE)
        )
    );
    assert_eq!(store.unwritten(), (0, 0));
}

/// The value page of the node under `key` in the root Merk.
fn value_page_of(store: &MemStore, model: &Model, key: &[u8]) -> PageNumber {
    let (node, _) = model.seek(MerkAt::Base, key);
    let place = model.places[&node.expect("the node")];
    let page = SpinePage::from_opened(store.page(place.page()).unwrap()).unwrap();
    let node = page.node(place.slot()).unwrap().expect("the record");
    match node.value {
        Value::Outside { page, .. } => page,
        _ => panic!("the value lies in its record"),
    }
}

#[test]
fn links_in_a_round_below_a_record_whose_value_asks_its_neighbours_end_the_layout_by_name() {
    // More nodes than a Merk has that is read whole, each value in its
    // record. The value of the root then goes outside its record: the
    // group states the record of the root alone, and the layout asks the
    // nearest node on each side of the root's key, down the links of
    // records that the group does not state.
    let mut bench = chains(40, 2, 20);
    let before = bench.model.clone();
    let mut after = before.clone();
    after.put(MerkAt::Base, &chain_key(40, 2), vec![2; 900]);
    let group = OwnedGroup::between(&before, &after, bench.round + 1, &mut bench.rng);
    assert_eq!(group.entries.len(), 1);
    // What the group makes of the store as it is.
    let expected = write_back(&mut bench.store.clone(), &group).unwrap();
    // The way to the nearest key below the root's. The record before
    // its last names a record above itself: a round of two records, and
    // one of three.
    let way = way(&before, &chain_key(39, 2));
    assert_eq!(way.len(), 41);
    for rounds in [2, 3] {
        too_deep(&turned_back(&bench.store, &before, &way, rounds), &group);
    }
    // The layouts that ended left nothing behind: the group makes of the
    // store what it made before them.
    let made = write_back(&mut bench.store, &group).unwrap();
    assert_eq!((&made.1, &made.2), (&expected.1, &expected.2));
    let root = take(&mut after, &group, &made.0, &made.1);
    hold(&bench.store, &after, root);
}

#[test]
fn a_page_in_which_a_record_is_named_twice_is_cut_as_by_a_walk_from_each_record() {
    let key = |at: u16| at.to_be_bytes();
    let mut bench = Bench::new();
    bench.group(|model| {
        for at in 0..120u16 {
            model.put(MerkAt::Base, &key(at * 7 % 120), vec![1; 20]);
        }
    });
    let before = bench.model.clone();
    let page_of = |node: u64| before.places[&node].page();
    // The nodes at and under a node.
    let under = |top: u64| {
        let (mut all, mut next) = (HashSet::new(), vec![top]);
        while let Some(node) = next.pop() {
            all.insert(node);
            next.extend(
                before.nodes[&node]
                    .left
                    .iter()
                    .chain(&before.nodes[&node].right),
            );
        }
        all
    };
    // A record whose two children lie in its page, the one with the
    // fewest nodes under it, and the page with its right link naming the
    // left child too: that child is named twice in the page, and the
    // right child by none.
    let (parent, twice) = (before.nodes.iter())
        .filter_map(|(&node, held)| {
            let (left, right) = (held.left?, held.right?);
            let page = page_of(node);
            (page_of(left) == page && page_of(right) == page).then_some((node, left))
        })
        .min_by_key(|&(node, _)| (under(node).len(), node))
        .expect("a record with both children in its page");
    let apart = under(parent);
    let (from, twice) = (before.places[&parent], before.places[&twice]);
    let number = from.page();
    let (place, image) = bench.store.get(number).expect("the page of the record");
    let page = SpinePage::from_opened(image).unwrap();
    let mut builder = lignin_format::v2::SpineBuilder::new(number);
    for index in 0..Slot::PER_PAGE {
        let slot = Slot::new(index).unwrap();
        let Some(mut node) = page.node(slot).unwrap() else {
            continue;
        };
        if slot == from.slot() {
            node.right.as_mut().expect("a right link").child = twice;
        }
        builder.push(slot, &node).unwrap();
    }
    let mut damaged = bench.store.clone();
    damaged.swap(number, Box::new(builder.finish(place).unwrap()));
    // The values of the other records of the page grow, so that the page
    // holds too much. The group reaches neither the record nor what
    // lies under it: nothing there changed.
    let mut after = before.clone();
    let others: Vec<Vec<u8>> = (before.nodes.iter())
        .filter(|&(node, _)| page_of(*node) == number && !apart.contains(node))
        .map(|(_, held)| held.key.clone())
        .collect();
    assert!(others.len() >= 8, "{}", others.len());
    for key in &others {
        after.put(MerkAt::Base, key, vec![3; 120]);
    }
    let group = OwnedGroup::between(&before, &after, bench.round + 1, &mut bench.rng);
    // What a layout over a store makes, and what it counted.
    let lay = |store: &MemStore| {
        write_back_whole(&mut store.clone(), &group)
            .map(|((roots, moved, images, report), rest)| ((roots, moved, images, rest), report))
    };
    // Over the pages as they were the page is cut, the two ways give the
    // same pages, and the sums look at fewer records than the walks.
    let (sums, walks) = (
        lay(&bench.store).unwrap(),
        by_walks(|| lay(&bench.store)).unwrap(),
    );
    assert!(sums.0 == walks.0);
    assert!(sums.1.split + sums.1.shared > 0, "{:?}", sums.1);
    assert!(sums.1.looked < walks.1.looked, "{:?} {:?}", sums.1, walks.1);
    // Over the damaged page the layout walks without being asked: the
    // same pages again, and as many records looked at.
    let (sums, walks) = (lay(&damaged), by_walks(|| lay(&damaged)));
    match (sums, walks) {
        (Ok(sums), Ok(walks)) => {
            assert!(sums.0 == walks.0);
            assert!(sums.1.split + sums.1.shared > 0, "{:?}", sums.1);
            assert_eq!(sums.1.looked, walks.1.looked);
        }
        (sums, walks) => panic!(
            "{:?} {:?}",
            sums.map(|made| made.1),
            walks.map(|made| made.1)
        ),
    }
}

/// A root Merk of several pages and a group that changes the value of
/// one node of it: what the tests of a record that two records name
/// lay out.
///
/// The walk from the roots holds an entry to one name, and it passes
/// no record that the group does not state. In each of these tests a
/// second record names a record where the walk does not look. The
/// layout tells each record in memory which record in memory names it,
/// and ends by name where that is a second one while a record may
/// still move.
struct Twice {
    bench: Bench,
    before: Model,
    /// The node that the group changes: one with nothing under it
    /// whose way from the root passes the fewest pages.
    leaf: u64,
    /// The pages on that way: those that a layout reads for the group.
    read: HashSet<PageNumber>,
    /// The group as the model gives it.
    good: OwnedGroup,
    /// The node whose record names each node.
    above: HashMap<u64, u64>,
}

impl Twice {
    fn new() -> Self {
        let key = |at: u16| at.to_be_bytes();
        let mut bench = Bench::new();
        bench.group(|model| {
            for at in 0..240u16 {
                model.put(MerkAt::Base, &key(at * 37 % 240), vec![1; 20]);
            }
        });
        let before = bench.model.clone();
        let above: HashMap<u64, u64> = (before.nodes.iter())
            .flat_map(|(&node, held)| {
                (held.left.iter().chain(&held.right)).map(move |&child| (child, node))
            })
            .collect();
        let pages_to = |node: u64| -> HashSet<PageNumber> {
            let to_it = way(&before, &before.nodes[&node].key);
            to_it
                .iter()
                .map(|node| before.places[node].page())
                .collect()
        };
        let (_, leaf) = (before.nodes.iter())
            .filter(|(_, held)| held.left.is_none() && held.right.is_none())
            .map(|(&node, _)| (pages_to(node).len(), node))
            .min()
            .expect("a node with nothing under it");
        let read = pages_to(leaf);
        let mut after = before.clone();
        after.put(MerkAt::Base, &before.nodes[&leaf].key, vec![2; 20]);
        let good = OwnedGroup::between(&before, &after, bench.round + 1, &mut bench.rng);
        assert_eq!(
            good.entries.len(),
            way(&before, &before.nodes[&leaf].key).len()
        );
        for relayout in [false, true] {
            let report = Self::ends(&bench.store, &good, relayout).expect("the group as it is");
            assert_eq!(report.places_read, 0, "{report:?}");
        }
        Self {
            bench,
            before,
            leaf,
            read,
            good,
            above,
        }
    }

    /// What a layout of `group` over `store` ends with, with a relayout
    /// of the whole tree or without one.
    fn ends(store: &MemStore, group: &OwnedGroup, relayout: bool) -> Result<MakeReport, MakeError> {
        let root = store.flat_root();
        match relayout {
            true => lay_out_relaying(store, root, group, &Pass::new(), 64),
            false => lay_out(store, root, group),
        }
        .map(|layout| layout.report())
    }

    /// The rule by whose name a layout of `group` over `store` ends.
    fn refused(store: &MemStore, group: &OwnedGroup, relayout: bool) -> GroupFault {
        match Self::ends(store, group, relayout) {
            Err(MakeError::Group(fault)) => fault,
            other => panic!("{other:?}"),
        }
    }

    fn page_of(&self, node: u64) -> PageNumber {
        self.before.places[&node].page()
    }

    /// The group with the entry of the changed node linking the node
    /// `to` on its left, as the epoch below has that node.
    fn linking(&self, to: u64) -> OwnedGroup {
        let mut group = self.good.clone();
        let link = OwnedLink {
            named: Named {
                identity: id(to),
                at: Some(self.before.places[&to]),
            },
            link: self.before.link(Some(to), &mut HashMap::new()).unwrap(),
        };
        match group.entries.get_mut(&self.leaf) {
            Some((_, OwnedChange::Record { left, .. })) => *left = Some(link),
            other => panic!("{other:?}"),
        }
        group
    }

    /// The nodes whose records lie in pages that a layout does not read
    /// for the group, in the order of their identities. The group
    /// states none of them.
    fn off_the_way(&self) -> impl Iterator<Item = u64> + '_ {
        (self.before.nodes.keys().copied()).filter(|node| !self.read.contains(&self.page_of(*node)))
    }

    /// Whether the record that names `node` lies in a page that a
    /// layout reads for the group.
    fn named_from_the_way(&self, node: u64) -> bool {
        (self.above.get(&node)).is_some_and(|&over| self.read.contains(&self.page_of(over)))
    }

    /// `store` with its page `number` made again, the first link of it
    /// that `takes` turned to `to`: a page that no builder made.
    /// `takes` is told the slot of the link's record. `None` where the
    /// page has no such link, or does not hold its records with the
    /// link turned.
    fn turned(
        &self,
        store: &MemStore,
        number: PageNumber,
        to: NodePlace,
        takes: impl Fn(Slot, &lignin_format::v2::spine::Link<'_>) -> bool,
    ) -> Option<MemStore> {
        let (place, image) = store.get(number).expect("the page");
        let page = SpinePage::from_opened(image).unwrap();
        let mut builder = lignin_format::v2::SpineBuilder::new(number);
        let mut turned = false;
        for index in 0..Slot::PER_PAGE {
            let slot = Slot::new(index).unwrap();
            let Some(mut node) = page.node(slot).unwrap() else {
                continue;
            };
            for link in [node.left.as_mut(), node.right.as_mut()]
                .into_iter()
                .flatten()
            {
                if !turned && takes(slot, link) {
                    link.child = to;
                    turned = true;
                }
            }
            builder.push(slot, &node).ok()?;
        }
        let mut damaged = store.clone();
        damaged.swap(number, Box::new(builder.finish(place).unwrap()));
        turned.then_some(damaged)
    }

    /// `store` with a page on the way made again, a page that no
    /// builder made: one more record of it that the group does not
    /// state names the node `node`, by a link that named none of
    /// `named` before. It is a record that did not name the node yet.
    /// The record is in memory when every record is told which record
    /// names it, and the group reads no page for the place that it
    /// names.
    fn with_a_name_from_the_way(&self, store: &MemStore, node: u64, named: &[u64]) -> MemStore {
        let at = |node: &u64| self.before.places[node];
        let stated: HashSet<NodePlace> = self.good.entries.keys().map(at).collect();
        let named: HashSet<NodePlace> = named.iter().map(at).collect();
        let mut on_the_way: Vec<PageNumber> = self.read.iter().copied().collect();
        on_the_way.sort();
        // The records on the way that name the node already.
        let mut names_it: HashSet<NodePlace> = HashSet::new();
        for &number in &on_the_way {
            let (_, image) = store.get(number).expect("the page");
            let page = SpinePage::from_opened(image).unwrap();
            for index in 0..Slot::PER_PAGE {
                let slot = Slot::new(index).unwrap();
                let Some(held) = page.node(slot).unwrap() else {
                    continue;
                };
                let links = [held.left, held.right];
                if links.iter().flatten().any(|link| link.child == at(&node)) {
                    names_it.insert(NodePlace::new(number, slot));
                }
            }
        }
        let free = |number: PageNumber, slot: Slot, child: NodePlace| {
            let record = NodePlace::new(number, slot);
            !stated.contains(&record) && !names_it.contains(&record) && !named.contains(&child)
        };
        // A link that leaves its page is as long when it names the
        // node. One within its page gets four bytes longer, which its
        // page may not hold: such a page is passed over.
        (on_the_way.iter())
            .find_map(|&number| {
                self.turned(store, number, at(&node), |slot, link| {
                    link.child.page() != number && free(number, slot, link.child)
                })
            })
            .or_else(|| {
                (on_the_way.iter()).find_map(|&number| {
                    self.turned(store, number, at(&node), |slot, link| {
                        free(number, slot, link.child)
                    })
                })
            })
            .expect("a record on the way that the group does not state, with a link to turn")
    }
}

/// Two records that a layout has in memory, when it tells every record
/// which record names it, name one record. The entry of the changed
/// node links a node that the group does not state, which the record of
/// that node's parent names:
///
/// - a node of the changed node's page: the three records are read for
///   the group;
/// - a node in a page off the way, under a node on it: its page is read
///   for the place that the entry says of it, with a relayout or
///   without one.
#[test]
fn a_record_that_two_records_read_for_the_group_name_ends_the_layout_by_name() {
    let twice = Twice::new();
    let beside = (twice.before.nodes.keys().copied())
        .filter(|node| !twice.good.entries.contains_key(node))
        .filter(|node| twice.page_of(*node) == twice.page_of(twice.leaf))
        .find(|node| twice.named_from_the_way(*node))
        .expect("a node of the changed node's page that the group does not state");
    assert_eq!(
        Twice::refused(&twice.bench.store, &twice.linking(beside), false),
        GroupFault::ReachedTwice {
            identity: id(beside)
        }
    );
    let away = (twice.off_the_way())
        .find(|node| twice.named_from_the_way(*node))
        .expect("a node off the way under a node on it");
    for relayout in [false, true] {
        assert_eq!(
            Twice::refused(&twice.bench.store, &twice.linking(away), relayout),
            GroupFault::ReachedTwice { identity: id(away) },
            "{relayout}"
        );
    }
}

/// Two records that a layout has in memory name a place whose record it
/// has not read: a node in a page off the way, which the record of its
/// parent on the way names, is named by a record of a page on the way
/// that the group does not state too, in a page that no builder made.
/// The group is as the model gives it, and no page is read for a place.
/// The layout keeps the place, and ends when a relayout reads the
/// record at it. With no relayout the page is not read, and the maker
/// reads none to look for a second name: the group is laid out.
#[test]
fn a_place_that_two_records_name_ends_the_layout_when_its_record_is_read() {
    let twice = Twice::new();
    let away = (twice.off_the_way())
        .find(|node| twice.named_from_the_way(*node))
        .expect("a node off the way under a node on it");
    let damaged = twice.with_a_name_from_the_way(&twice.bench.store, away, &[]);
    assert_eq!(
        Twice::refused(&damaged, &twice.good, true),
        GroupFault::ReachedTwice { identity: id(away) }
    );
    let unread = Twice::ends(&damaged, &twice.good, false);
    let report = unread.expect("the group is laid out where no record at the place is read");
    assert_eq!(report.read, twice.read.len() as u64, "{report:?}");
    assert_eq!(report.places_read, 0, "{report:?}");
}

/// A page that a layout reads for a relayout alone holds a record that
/// no builder made: it names the node that the group changed, whose
/// record is in memory and is named by the record of its parent. The
/// group is as the model gives it.
#[test]
fn a_record_of_a_page_read_behind_the_group_that_names_a_record_in_memory_ends_the_layout_by_name()
{
    let twice = Twice::new();
    let store = &twice.bench.store;
    let leaf_at = twice.before.places[&twice.leaf];
    let mut off: Vec<PageNumber> = (twice.off_the_way())
        .map(|node| twice.page_of(node))
        .collect();
    off.sort();
    off.dedup();
    // A link that leaves its page is as long when it names the changed
    // node. One within its page gets four bytes longer, which its page
    // may not hold: such a page is passed over.
    let damaged = (off.iter())
        .find_map(|&number| {
            twice.turned(store, number, leaf_at, |_, link| {
                link.child.page() != number
            })
        })
        .or_else(|| {
            (off.iter()).find_map(|&number| twice.turned(store, number, leaf_at, |_, _| true))
        })
        .expect("a page off the way with a link that can name the changed node");
    assert_eq!(
        Twice::refused(&damaged, &twice.good, true),
        GroupFault::ReachedTwice {
            identity: id(twice.leaf)
        }
    );
}

/// A record that is named from its own page and from a page that was
/// read before. When a relayout reads the page, a record in memory
/// waits for the record at the place, and a record of the page names
/// it too. The layout ends whichever of the two the record that is
/// read is told of first. The group is as the model gives it, over a
/// page that no builder made:
///
/// - a record of a page on the way that the group does not state names
///   a node in a page off the way, which a record of that page at a
///   lower slot names: the record that is read is told of the record
///   of its page first;
/// - a node in a page off the way is named by the record of its parent
///   in a page on the way, and a record of its own page at a higher
///   slot names it too: the record that is read is told of the record
///   that waited first.
#[test]
fn a_record_that_a_record_of_its_page_and_one_read_before_name_ends_the_layout_by_name() {
    let twice = Twice::new();
    let store = &twice.bench.store;
    let place = |node: u64| twice.before.places[&node];
    let mut wrong = Vec::new();
    let mut holds = |what: &str, node: u64, ended: Result<MakeReport, MakeError>| match ended {
        Err(MakeError::Group(GroupFault::ReachedTwice { identity })) if identity == id(node) => {}
        other => wrong.push(format!("{what}: {other:?}")),
    };

    let under = (twice.off_the_way())
        .find(|node| {
            (twice.above.get(node)).is_some_and(|&over| {
                twice.page_of(over) == twice.page_of(*node) && place(over) < place(*node)
            })
        })
        .expect("a node off the way under a record of its page at a lower slot");
    let damaged = twice.with_a_name_from_the_way(store, under, &[]);
    let ended = Twice::ends(&damaged, &twice.good, true);
    holds("told of the record of its page first", under, ended);

    // A link within the page is as long when it names another record
    // of the page, and one that leaves the page gets shorter.
    let (away, damaged) = (twice.off_the_way())
        .filter(|node| twice.named_from_the_way(*node))
        .find_map(|node| {
            let at = place(node);
            let damaged = twice.turned(store, at.page(), at, |slot, _| slot > at.slot())?;
            Some((node, damaged))
        })
        .expect("a node off the way under a node on it, and a link at a higher slot of its page");
    let ended = Twice::ends(&damaged, &twice.good, true);
    holds("told of the record that waited first", away, ended);
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Two records that are each named twice, found in one read of a page:
/// the layout ends by the one that is found first, the one at the lower
/// slot.
///
/// Two nodes of one page off the way, each of which a record of that
/// page at a lower slot names, are each named too by a record of a page
/// on the way that the group does not state, in a page that no builder
/// made: each is found when it is told of the record that waited for
/// it. Then a second such record names the one at the higher slot: two
/// records in memory name its place, so it is found by its place as
/// well, and the layout ends by the other all the same. The group is
/// as the model gives it.
#[test]
fn of_two_records_that_are_named_twice_the_one_found_first_ends_the_layout() {
    let twice = Twice::new();
    let place = |node: u64| twice.before.places[&node];
    let under: Vec<u64> = (twice.off_the_way())
        .filter(|node| {
            (twice.above.get(node)).is_some_and(|&over| {
                twice.page_of(over) == twice.page_of(*node) && place(over) < place(*node)
            })
        })
        .collect();
    let (first, last) = (under.iter())
        .find_map(|&one| {
            let other = (under.iter().copied())
                .find(|&other| other != one && twice.page_of(other) == twice.page_of(one))?;
            Some(match place(one) < place(other) {
                true => (one, other),
                false => (other, one),
            })
        })
        .expect("two nodes of one page off the way under records of their page");
    let each = twice.with_a_name_from_the_way(&twice.bench.store, first, &[]);
    let each = twice.with_a_name_from_the_way(&each, last, &[first]);
    let by_its_place = twice.with_a_name_from_the_way(&each, last, &[first, last]);
    let mut wrong = Vec::new();
    for (what, store) in [
        ("each found by the record that waited", &each),
        (
            "the one at the higher slot found by its place too",
            &by_its_place,
        ),
    ] {
        match Twice::ends(store, &twice.good, true) {
            Err(MakeError::Group(GroupFault::ReachedTwice { identity }))
                if identity == id(first) => {}
            other => wrong.push(format!("{what}: {other:?}")),
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn links_in_a_round_above_a_value_that_goes_to_another_page_end_the_layout_by_name() {
    // Every value in a page of the Merk's own, and keys so long that
    // the records take more than one spine page. The value of the root
    // grows: its page holds too much, and a value beside it goes to
    // another page. Its record is found by its key from the root, down
    // the links of records that the group does not state.
    let mut bench = chains(20, 150, 900);
    assert!(bench.model.base_own);
    let root = chain_key(20, 150);
    let before = bench.model.clone();
    let mut after = before.clone();
    after.put(MerkAt::Base, &root, vec![2; 2_300]);
    let group = OwnedGroup::between(&before, &after, bench.round + 1, &mut bench.rng);
    assert_eq!(group.entries.len(), 1);
    // What the group makes of the store as it is, and the values that
    // went to another page with it.
    let mut sound = bench.store.clone();
    let expected = write_back(&mut sound, &group).unwrap();
    assert!(expected.3.values_moved > 0);
    let mut with_places = after.clone();
    take(&mut with_places, &group, &expected.0, &expected.1);
    let went = |key: &[u8]| {
        value_page_of(&bench.store, &before, key) != value_page_of(&sound, &with_places, key)
    };
    // The deepest of them lies deep enough for a round of three records
    // under the root's, in another spine page than the root: a page that
    // the layout reads only on its way to the value's record.
    let ways: Vec<Vec<u64>> = (0..=40u8)
        .map(|at| chain_key(at, 150))
        .filter(|key| *key != root && went(key))
        .map(|key| way(&before, &key))
        .collect();
    let lens: Vec<usize> = ways.iter().map(Vec::len).collect();
    let way = (ways.iter().max_by_key(|way| way.len())).expect("a value went");
    assert!(way.len() >= 5, "{lens:?}");
    let page_of = |at: usize| before.places[&way[at]].page();
    let last = way.len() - 1;
    assert!(
        (last - 3..last).all(|at| page_of(at) != page_of(0)),
        "{lens:?}"
    );
    for rounds in [2, 3] {
        too_deep(&turned_back(&bench.store, &before, way, rounds), &group);
    }
    let made = write_back(&mut bench.store, &group).unwrap();
    assert_eq!((&made.1, &made.2), (&expected.1, &expected.2));
    let root = take(&mut after, &group, &made.0, &made.1);
    hold(&bench.store, &after, root);
}

#[test]
fn a_way_by_key_passes_as_many_records_as_the_walk_allows_and_no_more() {
    // The root has the highest key, and the keys below it hang from one
    // another to the right: the way to the nearest key below the root's
    // passes the root and every other record. No link leads in a round.
    // With one record more than a way may pass, the Merk is one that no
    // link can state the heights of.
    let key = |at: usize| (at as u16).to_be_bytes();
    for records in [check::DEEPEST, check::DEEPEST + 1] {
        let mut rng = Rng::new(11);
        let mut model = Model::default();
        model.put(MerkAt::Base, &key(records), vec![1; 20]);
        for at in 1..records {
            model.put(MerkAt::Base, &key(at), vec![1; 20]);
        }
        assert_eq!(way(&model, &key(records - 1)).len(), records);
        let mut store = MemStore::new();
        let group = OwnedGroup::between(&Model::default(), &model, 1, &mut rng);
        let (roots, moved, _, _) = write_back(&mut store, &group).unwrap();
        take(&mut model, &group, &roots, &moved);
        // The value of the root goes outside its record, and the layout
        // asks the nearest node below the root's key.
        let mut after = model.clone();
        after.put(MerkAt::Base, &key(records), vec![2; 900]);
        let group = OwnedGroup::between(&model, &after, 2, &mut rng);
        match records > check::DEEPEST {
            false => {
                ends(&store, store.flat_root(), &group).unwrap();
            }
            true => too_deep(&store, &group),
        }
    }
}

/// Writes the branch `number` of the flat tree, `level` above the
/// leaves, with one separator: `first` before it and `behind` from it
/// on.
fn branch_at(
    store: &mut MemStore,
    number: PageNumber,
    level: u8,
    first: PageNumber,
    separator: &[u8],
    behind: PageNumber,
) {
    let place = store.place().unwrap();
    let mut builder = FlatBranchBuilder::new(number, level, separator, first).unwrap();
    builder.push(separator, behind).unwrap();
    let image = builder.finish(place).unwrap();
    store.write(number, place, &image).unwrap();
}

#[test]
fn a_flat_page_that_is_not_one_level_under_its_branch_ends_the_layout_by_name() {
    let refused = |store: &MemStore, root: PageNumber, named: PageNumber| {
        // The row of the root Merk, which every group puts, lies before
        // every separator: its way leads through the first children.
        let error = match ends(store, Some(root), &rows_alone(Vec::new())) {
            Ok(report) => panic!("{report:?}"),
            Err(error) => error,
        };
        assert!(
            matches!(error, MakeError::FlatLevel { page } if page == named),
            "{error}"
        );
        assert_eq!(
            error.to_string(),
            format!("the flat page {named} is not one level under its branch")
        );
        assert_eq!(store.unwritten(), (0, 0));
    };
    // The tree: a branch of the second level over two branches of the
    // first, and what the branch on the left names as its first child.
    let tree = |first_of_left: &dyn Fn(&mut MemStore, PageNumber) -> PageNumber| {
        let mut store = MemStore::new();
        let leaves = [
            leaf_of(&mut store, &[b"f0"]),
            leaf_of(&mut store, &[b"m0"]),
            leaf_of(&mut store, &[b"t0"]),
        ];
        let (top, left, right) = (
            store.number().unwrap(),
            store.number().unwrap(),
            store.number().unwrap(),
        );
        let first = first_of_left(&mut store, top);
        branch_at(&mut store, left, 1, first, b"f", leaves[0]);
        branch_at(&mut store, right, 1, leaves[1], b"t", leaves[2]);
        branch_at(&mut store, top, 2, left, b"m", right);
        (store, top, first)
    };
    // A branch over the leaves where a leaf has to lie: no round, and
    // a way that would end in a leaf two levels under the top's leaves.
    let (store, top, first) = tree(&|store, _| {
        let (under, leaf) = (store.number().unwrap(), leaf_of(store, &[b"b0"]));
        let lowest = leaf_of(store, &[b"a0"]);
        branch_at(store, under, 1, lowest, b"b", leaf);
        under
    });
    refused(&store, top, first);
    // The branch above: a round of two pages, which a way that is not
    // held to the levels follows without an end.
    let (store, top, first) = tree(&|_, top| top);
    assert_eq!(first, top);
    refused(&store, top, top);
    // With a leaf there, the tree takes the group.
    let (mut store, top, _) = tree(&|store, _| leaf_of(store, &[b"a0"]));
    let layout = lay_out(&store, Some(top), &rows_alone(Vec::new())).unwrap();
    let made = layout.write(&mut store).unwrap().name_top(&store).unwrap();
    store.carry_out(made.back()).unwrap();
    assert_eq!(keys_of(&store).len(), 5);
}

mod adopted;
