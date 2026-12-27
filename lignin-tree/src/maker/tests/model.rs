//! A grove in memory that tests give to a builder, and hold what was
//! built to.

use std::collections::HashMap;

use lignin_format::v2::{
    spine::{Heights, Hosting, INLINE_VALUE_MAX},
    value, Generation, Identity, NodePlace, PageNumber,
};

use lignin_store::v2::Load;

use crate::maker::{
    check::{Seen, Walk},
    mem::MemStore,
    Built, Bulk, HostedIn, HostingIn, LinkIn, MakeError, MerkIn, NodeIn,
};

/// Numbers that follow from a seed, the same on every machine.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// A number below `bound`.
    pub fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound.max(1)
    }

    /// One time in `of`.
    pub fn one_in(&mut self, of: u64) -> bool {
        self.below(of) == 0
    }

    pub fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.next() as u8).collect()
    }
}

/// What hangs under a node of the model.
#[derive(Debug, Clone, Default)]
pub enum Under {
    #[default]
    Nothing,
    /// A subtree that no element names.
    Entered,
    Merks(Vec<TestMerk>),
}

/// A Merk of the model.
#[derive(Debug, Clone, Default)]
pub struct TestMerk {
    pub tree_type: u8,
    pub generation: u64,
    pub unlinked: bool,
    pub root: Option<Box<TestNode>>,
}

/// A node of the model.
#[derive(Debug, Clone, Default)]
pub struct TestNode {
    pub identity: u64,
    pub key: Vec<u8>,
    pub value: Vec<u8>,
    pub feature: Vec<u8>,
    pub aggregates: [Vec<u8>; 2],
    /// Whether the value hash is the one a reader makes.
    pub made: bool,
    pub left: Option<Box<TestNode>>,
    pub right: Option<Box<TestNode>>,
    pub under: Under,
}

impl TestNode {
    /// The height of the subtree under the node, itself counted.
    pub fn height(&self) -> u8 {
        1 + child_height(&self.left).max(child_height(&self.right))
    }

    pub fn heights(&self) -> Heights {
        Heights {
            left: child_height(&self.left),
            right: child_height(&self.right),
        }
    }

    /// A hash that follows from the node: what its parent's link holds.
    pub fn hash(&self) -> [u8; 32] {
        hash_of(self.identity, 0x11)
    }

    pub fn value_hash(&self) -> [u8; 32] {
        hash_of(self.identity, 0x77)
    }

    pub fn count(&self) -> usize {
        let hosted = match &self.under {
            Under::Merks(merks) => merks.iter().map(TestMerk::count).sum(),
            _ => 0,
        };
        1 + hosted
            + self.left.as_ref().map_or(0, |n| n.count())
            + self.right.as_ref().map_or(0, |n| n.count())
    }

    /// The nodes of the node's own Merk at and under it, in the order of
    /// their keys.
    pub fn in_order<'a>(&'a self, out: &mut Vec<&'a TestNode>) {
        if let Some(left) = &self.left {
            left.in_order(out);
        }
        out.push(self);
        if let Some(right) = &self.right {
            right.in_order(out);
        }
    }
}

impl TestMerk {
    pub fn count(&self) -> usize {
        self.root.as_ref().map_or(0, |root| root.count())
    }

    pub fn nodes(&self) -> Vec<&TestNode> {
        let mut nodes = Vec::new();
        if let Some(root) = &self.root {
            root.in_order(&mut nodes);
        }
        nodes
    }

    /// Whether a builder that never had to lay out early gives the Merk
    /// value pages of its own, and whether every value then lies there.
    pub fn own_value_pages(&self) -> (bool, bool) {
        let nodes = self.nodes();
        let outside: Vec<_> = (nodes.iter())
            .filter(|node| node.value.len() > INLINE_VALUE_MAX)
            .collect();
        let bytes: usize = outside.iter().map(|node| entry_len(node)).sum();
        let own = bytes >= value::OWN_ROOM / 2;
        (own, own && outside.len() == nodes.len())
    }
}

/// The bytes the entry of a node's value takes in a value page, with its
/// field of the directory.
pub fn entry_len(node: &TestNode) -> usize {
    let head = 2 + value::ENTRY_HEAD + node.key.len();
    match value::is_whole(node.key.len(), node.value.len()) {
        true => head + node.value.len(),
        false => {
            let len = node.value.len() as u32;
            let level = value::list_level(node.key.len(), len);
            let most = value::MAX_ENTRY - value::ENTRY_HEAD;
            let (tail, shape) = crate::maker::values::long_plan(node.key.len(), len, most, level);
            head + 6 + 4 * shape.listed(level) as usize + tail
        }
    }
}

fn child_height(child: &Option<Box<TestNode>>) -> u8 {
    child.as_ref().map_or(0, |child| child.height())
}

pub fn hash_of(identity: u64, salt: u8) -> [u8; 32] {
    let mut hash = [salt; 32];
    hash[..8].copy_from_slice(&identity.to_le_bytes());
    hash[31] = (identity as u8).wrapping_mul(31).wrapping_add(salt);
    hash
}

pub fn identity(raw: u64) -> Identity {
    Identity::new(raw).expect("an identity")
}

/// How a tree over sorted keys is shaped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// The middle key on top, always.
    Even,
    /// A key near the middle on top.
    Leaning,
    /// The first key on top: a chain to the right.
    Right,
    /// The last key on top: a chain to the left.
    Left,
}

/// Gives out identities and generations, each once.
#[derive(Debug, Default)]
pub struct Ids(pub u64);

impl Ids {
    pub fn take(&mut self) -> u64 {
        self.0 += 1;
        self.0
    }
}

/// A tree over `keys`, which ascend, with a value for each by `value`.
pub fn tree(
    rng: &mut Rng,
    ids: &mut Ids,
    keys: &[Vec<u8>],
    shape: Shape,
    value: &mut dyn FnMut(&mut Rng, &[u8]) -> Vec<u8>,
) -> Option<Box<TestNode>> {
    if keys.is_empty() {
        return None;
    }
    let top = match shape {
        Shape::Even => keys.len() / 2,
        Shape::Leaning => {
            let (from, to) = (keys.len() / 4, keys.len() - keys.len() / 4);
            from + rng.below((to - from) as u64) as usize
        }
        Shape::Right => 0,
        Shape::Left => keys.len() - 1,
    };
    let left = tree(rng, ids, &keys[..top], shape, value);
    let key = keys[top].clone();
    let node_value = value(rng, &key);
    let identity = ids.take();
    let right = tree(rng, ids, &keys[top + 1..], shape, value);
    Some(Box::new(TestNode {
        identity,
        value: node_value,
        feature: vec![0],
        aggregates: [vec![0], vec![0]],
        made: false,
        key,
        left,
        right,
        under: Under::Nothing,
    }))
}

/// `count` keys of `len` bytes that ascend.
pub fn keys(rng: &mut Rng, count: usize, len: usize) -> Vec<Vec<u8>> {
    let mut keys: Vec<Vec<u8>> = (0..count).map(|_| rng.bytes(len.max(1))).collect();
    keys.sort();
    keys.dedup();
    keys
}

/// Gives `merk` to `bulk`, each Merk it hosts before the node that hosts
/// it, and ends it.
pub fn give<L: Load>(bulk: &mut Bulk, load: &mut L, merk: &TestMerk) -> Result<Built, MakeError> {
    let id = bulk.begin();
    for node in merk.nodes() {
        let mut hosted = Vec::new();
        let hosting = match &node.under {
            Under::Nothing => HostingIn::Nothing,
            Under::Entered => HostingIn::Under,
            Under::Merks(merks) => {
                for below in merks {
                    let built = match &below.root {
                        Some(_) => MerkIn::Built(give(bulk, load, below)?),
                        None => MerkIn::Empty,
                    };
                    hosted.push(HostedIn {
                        tree_type: below.tree_type,
                        generation: Generation::new(below.generation).expect("a generation"),
                        unlinked: below.unlinked,
                        merk: built,
                    });
                }
                HostingIn::Merks(&hosted)
            }
        };
        let hashes = [
            node.left.as_ref().map(|child| child.hash()),
            node.right.as_ref().map(|child| child.hash()),
        ];
        let link = |side: usize, child: &Option<Box<TestNode>>| {
            child.as_ref().map(|child| LinkIn {
                key_len: child.key.len() as u8,
                heights: child.heights(),
                hash: hashes[side].as_ref().expect("the hash of a child"),
                aggregate: &node.aggregates[side],
            })
        };
        let value_hash = node.value_hash();
        bulk.push(
            load,
            id,
            &NodeIn {
                identity: identity(node.identity),
                key: &node.key,
                feature: &node.feature,
                value: &node.value,
                kind: kind_of(&node.value),
                value_hash: &value_hash,
                value_hash_made: node.made,
                left: link(0, &node.left),
                right: link(1, &node.right),
                hosting,
            },
        )?;
    }
    bulk.end(load, id)
}

pub fn kind_of(value: &[u8]) -> [u8; 2] {
    [
        value.first().copied().unwrap_or(0),
        value.get(1).copied().unwrap_or(0),
    ]
}

/// What a walk saw of a link: the child's place, the heights, the
/// length of the child's key, its hash and the aggregate.
pub type FoundLink = (NodePlace, Heights, u8, [u8; 32], Vec<u8>);

/// What a walk saw of a hosted Merk: tree type, generation, the root's
/// place, and the flags for a record that no node links and for value
/// pages of the Merk's own.
pub type FoundMerk = (u8, u64, Option<NodePlace>, bool, bool);

/// What a walk saw of one node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub place: NodePlace,
    pub key: Vec<u8>,
    pub value: Vec<u8>,
    pub feature: Vec<u8>,
    pub value_hash: Option<[u8; 32]>,
    /// The link on each side.
    pub links: [Option<FoundLink>; 2],
    /// `None` for nothing, an empty list for a subtree that no element
    /// names, else the Merks.
    pub hosting: Option<Vec<FoundMerk>>,
    pub value_page: Option<PageNumber>,
    pub host: Option<(u64, usize)>,
}

pub fn found(seen: &Seen<'_>) -> (u64, Found) {
    let link = |link: &Option<lignin_format::v2::Link<'_>>| {
        link.map(|link| {
            (
                link.child,
                link.heights,
                link.key_len,
                *link.hash,
                link.aggregate.to_vec(),
            )
        })
    };
    let hosting = match &seen.node.hosting {
        Hosting::Nothing => None,
        Hosting::Under => Some(Vec::new()),
        Hosting::Merks(merks) => Some(
            (merks.iter())
                .map(|merk| {
                    (
                        merk.tree_type,
                        merk.generation.get(),
                        merk.root,
                        merk.unlinked,
                        merk.own_value_pages,
                    )
                })
                .collect(),
        ),
    };
    let value_page = match seen.node.value {
        lignin_format::v2::Value::Outside { page, kind, .. } => {
            assert_eq!(
                kind.0,
                kind_of(seen.value),
                "the kind is the value's first bytes"
            );
            Some(page)
        }
        lignin_format::v2::Value::Inline(_) => None,
    };
    (
        seen.node.identity.get(),
        Found {
            place: seen.place,
            key: seen.node.key.to_vec(),
            value: seen.value.to_vec(),
            feature: seen.node.feature.to_vec(),
            value_hash: seen.node.value_hash.copied(),
            links: [link(&seen.node.left), link(&seen.node.right)],
            hosting,
            value_page,
            host: seen
                .host
                .map(|(identity, position)| (identity.get(), position)),
        },
    )
}

/// Walks the pages of `store` from `root`, holds every page to its form
/// and returns what was seen of each node.
pub fn walk(
    store: &MemStore,
    root: NodePlace,
    own_value_pages: bool,
) -> (HashMap<u64, Found>, Walk<'_, MemStore>) {
    let mut walk = Walk::new(store);
    let mut all = HashMap::new();
    walk.merk(root, own_value_pages, &mut |seen| {
        let (identity, found) = found(seen);
        assert!(
            all.insert(identity, found).is_none(),
            "the node {identity} was seen twice"
        );
    })
    .expect("pages that a reader may rely on");
    (all, walk)
}

/// Holds what a walk found to the model: every node of `merk` and of the
/// Merks below it is there once, with every field as it was given.
/// `pressed` says that the builder may have laid out early, which gives a
/// Merk value pages of its own before it has shown half a page of values.
pub fn hold(
    all: &HashMap<u64, Found>,
    merk: &TestMerk,
    host: Option<(u64, usize)>,
    pressed: bool,
) -> usize {
    let mut count = 0;
    for node in merk.nodes() {
        count += 1;
        let found = all
            .get(&node.identity)
            .unwrap_or_else(|| panic!("the node {} is lost", node.identity));
        assert_eq!(found.key, node.key, "the key of {}", node.identity);
        assert_eq!(found.value, node.value, "the value of {}", node.identity);
        assert_eq!(found.feature, node.feature);
        assert_eq!(found.host, host, "the host of {}", node.identity);
        let is_inline = node.value.len() <= INLINE_VALUE_MAX;
        let kept = (!(node.made && is_inline)).then(|| node.value_hash());
        assert_eq!(
            found.value_hash, kept,
            "the value hash of {}",
            node.identity
        );
        assert_eq!(found.value_page.is_none(), is_inline);
        for (side, child) in [&node.left, &node.right].into_iter().enumerate() {
            match (child, &found.links[side]) {
                (None, None) => {}
                (Some(child), Some((place, heights, key_len, hash, aggregate))) => {
                    assert_eq!(
                        all[&child.identity].place, *place,
                        "a link of {}",
                        node.identity
                    );
                    assert_eq!(*heights, child.heights());
                    assert_eq!(usize::from(*key_len), child.key.len());
                    assert_eq!(*hash, child.hash());
                    assert_eq!(*aggregate, node.aggregates[side]);
                }
                _ => panic!(
                    "the node {} has another child than it was given",
                    node.identity
                ),
            }
        }
        match (&node.under, &found.hosting) {
            (Under::Nothing, None) => {}
            (Under::Entered, Some(merks)) => assert!(merks.is_empty()),
            (Under::Merks(merks), Some(hosted)) => {
                assert_eq!(merks.len(), hosted.len());
                for (position, (below, hosted)) in merks.iter().zip(hosted).enumerate() {
                    assert_eq!(hosted.0, below.tree_type);
                    assert_eq!(hosted.1, below.generation);
                    assert_eq!(hosted.3, below.unlinked);
                    let root = below.root.as_ref().map(|root| all[&root.identity].place);
                    assert_eq!(hosted.2, root, "the root under {}", node.identity);
                    let (own, flag) = below.own_value_pages();
                    if !pressed || own {
                        assert_eq!(
                            hosted.4, flag,
                            "the flag of the Merk under {}",
                            node.identity
                        );
                    }
                    count += hold(all, below, Some((node.identity, position)), pressed);
                }
            }
            _ => panic!(
                "another thing hangs under the node {} than was given",
                node.identity
            ),
        }
    }
    count
}

/// A grove of random Merks: `merks` of them at most, one inside the
/// other up to `depth`, with keys and values of every kind of length.
pub fn grove(rng: &mut Rng, ids: &mut Ids, depth: usize, most: usize) -> TestMerk {
    let count = 1 + rng.below(most as u64) as usize;
    let key_len = match rng.below(8) {
        0 => 1 + rng.below(3) as usize,
        1 => 200 + rng.below(56) as usize,
        _ => 8 + rng.below(32) as usize,
    };
    let keys = keys(rng, count, key_len);
    let shape = match rng.below(8) {
        0 if count <= 150 => Shape::Right,
        1 if count <= 150 => Shape::Left,
        2 | 3 => Shape::Even,
        _ => Shape::Leaning,
    };
    // What the values of this Merk are like.
    let style = rng.below(6);
    let mut value = |rng: &mut Rng, _: &[u8]| {
        let len = match style {
            0 => rng.below(40),
            1 => 129 + rng.below(500),
            2 if rng.one_in(30) => 4_000 + rng.below(9_000),
            3 => [0, 1, 127, 128, 129, 130][rng.below(6) as usize],
            _ => match rng.below(10) {
                0 => 129 + rng.below(3_000),
                1 => rng.below(129),
                _ => rng.below(100),
            },
        };
        rng.bytes(len as usize)
    };
    let mut root = tree(rng, ids, &keys, shape, &mut value);
    if let Some(root) = &mut root {
        // About six of its nodes host a Merk, whatever its size.
        let hosts = (keys.len() as u64 / 6).max(2);
        dress(rng, ids, root, depth, most, hosts);
    }
    TestMerk {
        tree_type: rng.below(7) as u8,
        generation: ids.take(),
        unlinked: rng.one_in(9),
        root,
    }
}

/// Gives the nodes at and under `node` features, aggregates, and Merks
/// to host.
fn dress(rng: &mut Rng, ids: &mut Ids, node: &mut TestNode, depth: usize, most: usize, hosts: u64) {
    node.made = rng.one_in(3);
    if rng.one_in(5) {
        let len = 1 + rng.below(9) as usize;
        node.feature = rng.bytes(len);
    }
    for aggregate in &mut node.aggregates {
        if rng.one_in(6) {
            let len = 1 + rng.below(17) as usize;
            *aggregate = rng.bytes(len);
        }
    }
    if rng.one_in(40) {
        node.under = Under::Entered;
    } else if depth > 0 && rng.one_in(hosts) {
        let hosted = match rng.below(12) {
            0 => 2 + rng.below(3),
            _ => 1,
        };
        node.under = Under::Merks(
            (0..hosted)
                .map(|_| match rng.one_in(6) {
                    true => TestMerk {
                        tree_type: rng.below(7) as u8,
                        generation: ids.take(),
                        unlinked: rng.one_in(5),
                        root: None,
                    },
                    false => grove(rng, ids, depth - 1, (most / 2).max(1)),
                })
                .collect(),
        );
    }
    for child in [&mut node.left, &mut node.right].into_iter().flatten() {
        dress(rng, ids, child, depth, most, hosts);
    }
}
