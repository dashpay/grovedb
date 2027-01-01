//! Histories that no workload makes, which a case can take beside the
//! streams of its workloads (GROVE-10).
//!
//! A workload steers around what the callers of GroveDB are told not to
//! do, and around what its grove version leaves wrong. Two histories
//! that a named open difference of the engines begins with
//! ([`super::families`]) are made here instead, each as a stream of its
//! own under root keys of its own, so that a case deals its blocks among
//! those of its workloads as it deals theirs:
//!
//! - [`Scene::PlainDelete`]: a tree that holds an element is removed by a
//!   batch's plain delete, which removes nothing below its key, and a
//!   tree is made again at the key, with reads of the tree, of the key
//!   it held and of the tree above between the steps. It is a shape
//!   recorded from real blocks: there the tree holds one element, an
//!   empty sum tree under the key `01`, and the batch that makes the
//!   tree puts that element, with operations that declare no check of
//!   backward references. A stream varies what the tree holds, in how
//!   many batches it is made again, what is written into it before the
//!   old key, and whether its batches are of such operations
//!   ([`Op::FlagsBatch`]) or of checked ones ([`Op::Batch`]). Every
//!   grove version.
//! - [`Scene::RootDelete`]: trees at the root path that hold an element
//!   are deleted one by one by `GroveDb::delete`, each delete followed
//!   by reads and by a write. On grove versions 1 to 3 such a delete
//!   leaves the root-key record of the root Merk behind where it changes
//!   that Merk's root, which depends on the keys the case has at the
//!   root. Those versions alone.
//!
//! A third history is of no open difference, and no case takes it unless
//! its shape names it:
//!
//! - [`Scene::IndexedBehindOpens`]: an indexed tree is made, takes its
//!   first entry, loses an entry, is put again with an axis fewer and
//!   then with more, and is dropped flat, with the reclaim of the drop
//!   in the block behind. Its calls come in blocks under the root key
//!   [`INDEXED_ROOT`], and where a case draws opens of the candidate's
//!   database, the commit of a block that holds a write below that key
//!   gets one ([`drawn_behind`](super::case::drawn_behind)).
//!   Every grove version; the flat drop where the version has one.

use grovedb::Element;
use grovedb_version::version::GroveVersion;

use crate::workload::{
    zoo::TreeKind, BatchOp, Features, Fetch, IndexedTree, Op, Path, Query, QueryItem, Read, Rng,
    Write,
};

const SCENE: u64 = 0x0073_6365_6e65;

/// A history that no workload makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scene {
    /// A tree that holds an element, removed by a batch's plain delete
    /// and made again.
    PlainDelete,
    /// Trees that hold an element, deleted at the root path by
    /// `GroveDb::delete`.
    RootDelete,
    /// An indexed tree, the calls on which come in blocks under
    /// [`INDEXED_ROOT`]. Not among [`Scene::ALL`]: a shape names it.
    IndexedBehindOpens,
}

/// The root key of the scene of an indexed tree
/// ([`Scene::IndexedBehindOpens`]).
pub const INDEXED_ROOT: &[u8] = b"indexed-behind-opens";

/// The key of the indexed tree of that scene, under its root key.
pub const INDEXED_KEY: &[u8] = b"ranked";

impl Scene {
    /// Every scene that a case takes unless its shape says otherwise:
    /// the histories of the named open differences.
    pub const ALL: [Scene; 2] = [Scene::PlainDelete, Scene::RootDelete];

    /// What a recipe calls the stream of the scene.
    pub fn name(self) -> &'static str {
        match self {
            Scene::PlainDelete => "scene-plain-delete",
            Scene::RootDelete => "scene-root-delete",
            Scene::IndexedBehindOpens => "scene-indexed-behind-opens",
        }
    }

    /// Whether a case of `grove_version` can take the scene.
    pub fn is_for(self, grove_version: &GroveVersion) -> bool {
        match self {
            Scene::PlainDelete => true,
            Scene::RootDelete => grove_version.protocol_version <= 3,
            Scene::IndexedBehindOpens => true,
        }
    }

    /// The scene a case of `seed` takes on `grove_version`, where `taken`
    /// of `out_of` cases take one of the scenes `among`: drawn from the
    /// seed apart from everything else of the case, so a case that
    /// takes none is the case it was before there were scenes.
    pub fn draw(
        seed: u64,
        grove_version: &GroveVersion,
        taken: u64,
        out_of: u64,
        among: &[Scene],
    ) -> Option<(Scene, Placing, u64)> {
        let mut rng = Rng::derive(seed, SCENE, 0);
        let every = Scene::ALL.into_iter().chain([Scene::IndexedBehindOpens]);
        let scenes: Vec<Scene> = every
            .filter(|scene| among.contains(scene) && scene.is_for(grove_version))
            .collect();
        if scenes.is_empty() || !rng.chance(taken, out_of.max(1)) {
            return None;
        }
        let scene = scenes[rng.index(scenes.len())];
        let placing = [Placing::First, Placing::Last, Placing::Dealt][rng.index(3)];
        Some((scene, placing, rng.next_u64()))
    }

    /// The stream of the scene for `seed`, on the latest grove version.
    pub fn stream(self, seed: u64) -> Vec<Op> {
        self.stream_on(seed, GroveVersion::latest())
    }

    /// The stream of the scene for `seed` on `grove_version`: the scene
    /// of an indexed tree has the calls that the version has.
    pub fn stream_on(self, seed: u64, grove_version: &GroveVersion) -> Vec<Op> {
        let mut rng = Rng::derive(seed, SCENE, 1);
        match self {
            Scene::PlainDelete => plain_delete(&mut rng),
            Scene::RootDelete => root_delete(&mut rng),
            Scene::IndexedBehindOpens => {
                let features = Features::for_grove_version(grove_version);
                indexed_behind_opens(&mut rng, features.flat_drop)
            }
        }
    }
}

/// Where the stream of a scene goes among the streams of a case.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placing {
    /// Before every stream of a workload.
    First,
    /// After every stream of a workload.
    Last,
    /// Its blocks dealt among those of the workloads.
    Dealt,
}

fn joined(path: &[Vec<u8>], key: &[u8]) -> Path {
    let mut joined = path.to_vec();
    joined.push(key.to_vec());
    joined
}

fn insert(path: &[Vec<u8>], key: &[u8], element: Element) -> Op {
    Op::Write(Write::Insert {
        path: path.to_vec(),
        key: key.to_vec(),
        element,
    })
}

fn put(path: &[Vec<u8>], key: &[u8], element: Element) -> BatchOp {
    BatchOp::InsertOrReplace {
        path: path.to_vec(),
        key: key.to_vec(),
        element,
    }
}

fn plain(path: &[Vec<u8>], key: &[u8]) -> BatchOp {
    BatchOp::Delete {
        path: path.to_vec(),
        key: key.to_vec(),
    }
}

fn get(path: &[Vec<u8>], key: &[u8]) -> Op {
    Op::Read(Read::Get {
        path: path.to_vec(),
        key: key.to_vec(),
    })
}

fn has(path: &[Vec<u8>], key: &[u8]) -> Op {
    Op::Read(Read::HasRaw {
        path: path.to_vec(),
        key: key.to_vec(),
    })
}

/// Every element in `path` as stored, and with `below` every element of
/// the trees among them.
fn range(path: &[Vec<u8>], below: bool) -> Op {
    Op::Read(Read::Query(Query {
        path: path.to_vec(),
        items: vec![QueryItem::RangeFull],
        subquery_path: None,
        subquery_all: below,
        limit: None,
        left_to_right: true,
        raw: true,
    }))
}

/// Whether `op` is an insert, an indexed insert, an indexed delete or
/// a flat drop at a path that begins with the root key `root`, or a
/// batch with an operation at such a path: the writes of the scene of
/// an indexed tree, but for the insert of its root key itself.
pub fn writes_under(op: &Op, root: &[u8]) -> bool {
    let under = |path: &Path| path.first().is_some_and(|first| first == root);
    match op {
        Op::Write(
            Write::Insert { path, .. }
            | Write::IndexedInsert { path, .. }
            | Write::IndexedDelete { path, .. }
            | Write::DropFlat { path, .. },
        ) => under(path),
        Op::Batch(_)
        | Op::PartialBatch(_)
        | Op::FlagsBatch(_)
        | Op::FlagsPartialBatch(_)
        | Op::FlagsHandoverBatch(_) => op.batch_ops().any(|op| under(op.path())),
        _ => false,
    }
}

/// The scene of an indexed tree ([`Scene::IndexedBehindOpens`]): a
/// tree under [`INDEXED_ROOT`] holds the indexed tree under the key
/// `ranked`. The calls below come in blocks, each of which ends with
/// its commit and a read of everything under the root key: a block for
/// each call, but that the two trees are made in one and the tree is
/// made again in the block of the reclaim.
///
/// 1. the two trees are made, the indexed one ranking by count and sum;
/// 2. its first entry is inserted, and then one or two more;
/// 3. an entry is deleted, and then every other;
/// 4. the empty tree is put again ranking by count alone, an axis
///    fewer, and takes an entry and loses it;
/// 5. it is put again ranking by count and sum, an axis more, and
///    takes entries;
/// 6. where the grove version has flat drops (`flat_drop`), the tree is
///    dropped flat with its entries, the drops are reclaimed in the
///    block behind, and a tree is made again under the key and takes
///    an entry.
fn indexed_behind_opens(rng: &mut Rng, flat_drop: bool) -> Vec<Op> {
    let root = vec![INDEXED_ROOT.to_vec()];
    let key = INDEXED_KEY;
    let tree = joined(&root, key);
    let entry = |rng: &mut Rng, ranked: IndexedTree, at: u8| {
        let length = rng.between(1, 40) as u32;
        let value = rng.bytes(length);
        let element = match ranked {
            IndexedTree::Count => Element::new_item(value),
            _ => Element::new_item_with_sum_item(value, rng.between(0, 1_000) as i64 - 500),
        };
        Op::Write(Write::IndexedInsert {
            path: tree.clone(),
            key: vec![b'e', at],
            element,
            tree: ranked,
        })
    };
    let delete = |ranked: IndexedTree, at: u8| {
        Op::Write(Write::IndexedDelete {
            path: tree.clone(),
            key: vec![b'e', at],
            tree: ranked,
        })
    };
    let both = IndexedTree::CountSum;
    let wide = || TreeKind::CountSumIndexed.element();
    let mut ops = Vec::new();
    // What a block ends with: its commit, and a read of all that is
    // under the root key, which is of committed state.
    let end = |ops: &mut Vec<Op>| {
        ops.push(Op::Commit);
        ops.push(range(&root, true));
    };
    ops.push(insert(&[], INDEXED_ROOT, Element::empty_tree()));
    ops.push(insert(&root, key, wide()));
    end(&mut ops);
    // The first entry, and more.
    let more = rng.between(1, 2) as u8;
    for at in 0..=more {
        ops.push(entry(rng, both, at));
        end(&mut ops);
    }
    // A delete, and the others.
    for at in 0..=more {
        ops.push(delete(both, at));
        end(&mut ops);
    }
    // An axis fewer.
    ops.push(Op::Batch(vec![put(
        &root,
        key,
        TreeKind::CountIndexed.element(),
    )]));
    end(&mut ops);
    ops.push(entry(rng, IndexedTree::Count, 0));
    end(&mut ops);
    ops.push(delete(IndexedTree::Count, 0));
    end(&mut ops);
    // An axis more.
    ops.push(Op::Batch(vec![put(&root, key, wide())]));
    end(&mut ops);
    for at in 0..=more {
        ops.push(entry(rng, both, at));
        end(&mut ops);
    }
    if flat_drop {
        // A flat drop, and its reclaim in the block behind.
        ops.push(Op::Write(Write::DropFlat {
            path: root.clone(),
            key: key.to_vec(),
        }));
        end(&mut ops);
        ops.push(Op::FlushPendingDrops);
        ops.push(insert(&root, key, wide()));
        end(&mut ops);
        ops.push(entry(rng, both, 0));
        end(&mut ops);
    }
    ops
}

/// The key under which a tree of [`plain_delete`] holds its element.
const HELD: &[u8] = &[1];
/// Keys on either side of it.
const BESIDE: [&[u8]; 2] = [&[0], &[2]];

/// The reads of the tree under `key` in `parent`: its element, the
/// element under [`HELD`] in it by each way of reading one key, whether
/// it is empty, and a range of it, of the tree above and of both. One
/// of them, drawn first, is taken in any case, and each of the others
/// with one chance in two.
fn looked_at(ops: &mut Vec<Op>, rng: &mut Rng, parent: &[Vec<u8>], key: &[u8]) {
    let tree = joined(parent, key);
    let fetch = |fetch, cache| {
        Op::Read(Read::Fetch {
            path: tree.clone(),
            key: HELD.to_vec(),
            fetch,
            cache,
        })
    };
    let reads = [
        get(parent, key),
        has(parent, key),
        has(&tree, HELD),
        get(&tree, HELD),
        fetch(Fetch::Raw, false),
        fetch(Fetch::RawOptional, true),
        Op::Read(Read::IsEmptyTree { path: tree.clone() }),
        range(&tree, false),
        range(parent, false),
        range(parent, true),
    ];
    let sure = rng.index(reads.len());
    for (at, read) in reads.into_iter().enumerate() {
        if at == sure || rng.chance(1, 2) {
            ops.push(read);
        }
    }
}

/// The flags of every element of [`plain_delete`]: storage flags of one
/// epoch and no owner, which the callbacks of an [`Op::FlagsBatch`]
/// take.
fn flags() -> Option<Vec<u8>> {
    Some(vec![0, 0, 4])
}

/// What a tree of [`plain_delete`] holds under [`HELD`], drawn for each
/// tree in each round: an empty sum tree three times in four.
fn held(rng: &mut Rng) -> Element {
    match rng.index(8) {
        0 => Element::empty_tree_with_flags(flags()),
        1 => Element::new_item_with_flags(rng.bytes(12), flags()),
        _ => Element::empty_sum_tree_with_flags(flags()),
    }
}

/// The stream of [`Scene::PlainDelete`].
///
/// Up to four trees in one tree, which is up to three trees below a root
/// key of the scene, under keys of 2 to 32 bytes. In each of two to four rounds every tree is made
/// with an element under [`HELD`], by one batch or step by step: the
/// tree, sometimes an element beside the key, then the element. Then
/// sometimes an element is put below a held sum tree, and then every
/// tree is removed by one batch: a tree that is emptied first, with one
/// chance in four, after the elements it holds, and the others by a
/// plain delete alone. After every batch its block is committed and
/// some reads of each tree follow ([`looked_at`]), but for one removal
/// in eight, which is first applied and rolled back, with such reads
/// after the rollback, and then applied again and committed. One stream
/// in two applies its batches with
/// operations that declare no check of backward references, and the
/// flags callbacks ([`Op::FlagsBatch`]); the other with checked
/// operations ([`Op::Batch`]).
fn plain_delete(rng: &mut Rng) -> Vec<Op> {
    let unchecked = rng.chance(1, 2);
    let batch = |ops: Vec<BatchOp>| match unchecked {
        true => Op::FlagsBatch(ops),
        false => Op::Batch(ops),
    };
    let a_tree = || Element::empty_tree_with_flags(flags());
    let mut ops = Vec::new();
    let mut parent: Path = Vec::new();
    let depth = rng.between(1, 4);
    for level in 0..depth {
        let key = match level {
            0 => b"removed-by-a-plain-delete".to_vec(),
            _ => vec![b'l', level as u8],
        };
        ops.push(insert(&parent, &key, Element::empty_tree()));
        parent.push(key);
    }
    ops.push(Op::Commit);
    let trees: Vec<Vec<u8>> = (0..rng.between(1, 4))
        .map(|n| {
            let mut key = vec![0; rng.between(2, 32) as usize];
            *key.last_mut().expect("a key of two bytes at least") = n as u8 + 1;
            key
        })
        .collect();
    let look = |ops: &mut Vec<Op>, rng: &mut Rng| {
        ops.push(Op::Commit);
        for tree in &trees {
            looked_at(ops, rng, &parent, tree);
        }
    };
    for _ in 0..rng.between(2, 4) {
        // What each tree holds this round, and whether a sum item is
        // under its held element.
        let mut holds: Vec<(Element, Vec<&[u8]>, bool)> = Vec::new();
        let mut together = Vec::new();
        for key in &trees {
            let (element, inside) = (held(rng), joined(&parent, key));
            let mut beside = Vec::new();
            if rng.chance(1, 2) {
                together.push(put(&parent, key, a_tree()));
                together.push(put(&inside, HELD, element.clone()));
            } else {
                ops.push(batch(vec![put(&parent, key, a_tree())]));
                look(&mut ops, rng);
                for beside_key in BESIDE {
                    if rng.chance(1, 3) {
                        let item = Element::new_item_with_flags(rng.bytes(8), flags());
                        ops.push(batch(vec![put(&inside, beside_key, item)]));
                        beside.push(beside_key);
                        look(&mut ops, rng);
                    }
                }
                ops.push(batch(vec![put(&inside, HELD, element.clone())]));
                look(&mut ops, rng);
            }
            holds.push((element, beside, false));
        }
        if !together.is_empty() {
            ops.push(batch(together));
            look(&mut ops, rng);
        }
        for (key, (element, _, filled)) in trees.iter().zip(&mut holds) {
            if element.is_sum_tree() && rng.chance(1, 2) {
                let below = joined(&joined(&parent, key), HELD);
                let sum = Element::new_sum_item_with_flags(rng.between(1, 9) as i64, flags());
                ops.push(batch(vec![put(&below, &[0xee; 32], sum)]));
                *filled = true;
                look(&mut ops, rng);
            }
        }
        let mut removal = Vec::new();
        for (tree, (_, beside, filled)) in trees.iter().zip(&holds) {
            if rng.chance(1, 4) {
                let inside = joined(&parent, tree);
                if *filled {
                    removal.push(plain(&joined(&inside, HELD), &[0xee; 32]));
                }
                removal.push(plain(&inside, HELD));
                removal.extend(beside.iter().map(|key| plain(&inside, key)));
            }
            removal.push(plain(&parent, tree));
        }
        if rng.chance(1, 8) {
            ops.push(batch(removal.clone()));
            ops.push(Op::Transaction(crate::workload::TransactionOp::Rollback));
            for tree in &trees {
                looked_at(&mut ops, rng, &parent, tree);
            }
        }
        ops.push(batch(removal));
        look(&mut ops, rng);
    }
    ops
}

/// The stream of [`Scene::RootDelete`].
///
/// Three to nine trees at the root path, under keys that begin with a
/// byte of the stream's own and so fall among the root keys of the
/// workloads, each with an item in it. Then the trees are deleted in an
/// order of the stream's own by `GroveDb::delete`, each delete in a
/// block with reads before and after it, and followed by a write: an
/// item into a tree that stands, or a tree at the root. One delete in
/// eight is rolled back and made again.
fn root_delete(rng: &mut Rng) -> Vec<Op> {
    let root: Path = Vec::new();
    let mut trees: Vec<Vec<u8>> = (0..rng.between(3, 9))
        .map(|n| {
            let mut key = vec![rng.below(256) as u8];
            key.extend_from_slice(b"-deleted-at-the-root-");
            key.push(n as u8);
            key
        })
        .collect();
    let mut ops = Vec::new();
    for tree in &trees {
        ops.push(insert(&root, tree, Element::empty_tree()));
        let item = Element::new_item(rng.bytes(8));
        ops.push(insert(&joined(&root, tree), b"held", item));
    }
    ops.push(Op::Commit);
    rng.shuffle(&mut trees);
    let delete = |tree: &[u8]| {
        Op::Write(Write::Delete {
            path: Vec::new(),
            key: tree.to_vec(),
        })
    };
    let mut written = 0u8;
    while let Some(tree) = trees.pop() {
        ops.push(get(&root, &tree));
        if rng.chance(1, 8) {
            ops.push(delete(&tree));
            ops.push(Op::Transaction(crate::workload::TransactionOp::Rollback));
            ops.push(get(&root, &tree));
        }
        ops.push(delete(&tree));
        ops.push(Op::Commit);
        ops.push(get(&root, &tree));
        ops.push(has(&root, &tree));
        ops.push(range(&joined(&root, &tree), false));
        written += 1;
        let write = match trees.first() {
            Some(standing) if rng.chance(2, 3) => insert(
                &joined(&root, standing),
                &[b'w', written],
                Element::new_item(rng.bytes(8)),
            ),
            _ => insert(
                &root,
                &[rng.below(256) as u8, b'-', b'w', written],
                Element::empty_tree(),
            ),
        };
        ops.push(write);
        ops.push(Op::Commit);
        if let Some(standing) = trees.first() {
            ops.push(range(&joined(&root, standing), false));
        }
    }
    ops
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use grovedb_version::version::GROVE_VERSIONS;

    use super::*;
    use crate::workload::TransactionOp;

    /// A scene is for the grove versions its history is ruled on, and a
    /// case takes one by its seed alone: one case in four where the
    /// shape says so, each scene of the version and each placing among
    /// them, and none where the shape takes none.
    #[test]
    fn a_scene_is_drawn_from_the_seed_for_the_grove_versions_it_is_for() {
        let versions = |scene: Scene| -> Vec<u32> {
            let versions = GROVE_VERSIONS.iter().filter(|v| scene.is_for(v));
            versions.map(|v| v.protocol_version).collect()
        };
        assert_eq!(versions(Scene::PlainDelete), [1, 2, 3, 4, 5]);
        assert_eq!(versions(Scene::RootDelete), [1, 2, 3]);

        const SEEDS: u64 = 4000;
        for grove_version in GROVE_VERSIONS.iter() {
            let number = grove_version.protocol_version;
            let mut drawn = BTreeSet::new();
            let mut taken = 0;
            for seed in 0..SEEDS {
                let all = &Scene::ALL;
                let scene = Scene::draw(seed, grove_version, 1, 4, all);
                assert_eq!(scene, Scene::draw(seed, grove_version, 1, 4, all));
                assert_eq!(Scene::draw(seed, grove_version, 0, 4, all), None);
                assert_eq!(Scene::draw(seed, grove_version, 1, 4, &[]), None);
                // With one scene left out, the other is drawn or none.
                let other = Scene::draw(seed, grove_version, 1, 4, &[Scene::RootDelete]);
                assert!(other.is_none_or(|(scene, ..)| scene == Scene::RootDelete));
                assert_eq!(other.is_some(), scene.is_some() && number <= 3);
                if let Some((scene, placing, _)) = scene {
                    assert!(scene.is_for(grove_version));
                    drawn.insert((scene.name(), format!("{placing:?}")));
                    taken += 1;
                }
            }
            let scenes = Scene::ALL
                .iter()
                .filter(|scene| scene.is_for(grove_version));
            assert_eq!(drawn.len(), 3 * scenes.count(), "grove version {number}");
            assert!((800..1200).contains(&taken), "{taken} on {number}");
        }
    }

    fn batch_ops(op: &Op) -> &[BatchOp] {
        match op {
            Op::Batch(ops) | Op::FlagsBatch(ops) => ops,
            _ => &[],
        }
    }

    /// The streams of a plain delete, of 64 seeds. Every stream is a
    /// function of its seed, removes every tree it makes by a plain
    /// delete, and puts a tree under the key of each again afterwards.
    /// Among them are the kinds that a stream varies:
    /// a tree removed with its element in it and one emptied first, an
    /// element under the held key that is a sum tree, a tree and an
    /// item, a tree made with its element by one batch and step by
    /// step, an element put beside the key before it, an element below
    /// the held sum tree, a removal that is rolled back, and batches of
    /// checked operations and of operations that declare no check.
    #[test]
    fn the_streams_of_a_plain_delete_remove_trees_with_an_element_and_make_them_again() {
        let mut kinds = BTreeSet::new();
        for seed in 0..64 {
            let ops = Scene::PlainDelete.stream(seed);
            assert_eq!(ops, Scene::PlainDelete.stream(seed));
            // The trees: the places that a batch puts an empty tree at.
            let mut trees = BTreeSet::new();
            let mut removed = BTreeSet::new();
            let mut made_again = BTreeSet::new();
            let unchecked = ops.iter().any(|op| matches!(op, Op::FlagsBatch(_)));
            let checked = ops.iter().any(|op| matches!(op, Op::Batch(_)));
            assert!(unchecked != checked, "seed {seed}");
            kinds.insert(match unchecked {
                true => "operations that declare no check",
                false => "checked operations",
            });
            for op in &ops {
                let batch = batch_ops(op);
                for batch_op in batch {
                    match batch_op {
                        BatchOp::InsertOrReplace { path, key, element } => {
                            let place = joined(path, key);
                            assert!(element.get_flags().is_some(), "seed {seed}");
                            if matches!(element, Element::Tree(..)) && key.as_slice() != HELD {
                                if removed.contains(&place) {
                                    made_again.insert(place.clone());
                                }
                                trees.insert(place);
                                continue;
                            }
                            if key.as_slice() != HELD {
                                kinds.insert(match path.last() {
                                    Some(last) if last.as_slice() == HELD => "an element below",
                                    _ => "an element beside the key",
                                });
                                continue;
                            }
                            kinds.insert(match element {
                                Element::SumTree(..) => "a sum tree held",
                                Element::Tree(..) => "a tree held",
                                _ => "an item held",
                            });
                            kinds.insert(match batch.len() {
                                1 => "made step by step",
                                _ => "made by one batch",
                            });
                        }
                        BatchOp::Delete { path, key } => {
                            let place = joined(path, key);
                            if !trees.contains(&place) {
                                continue;
                            }
                            removed.insert(place.clone());
                            let emptied = batch.iter().any(|other| {
                                matches!(other, BatchOp::Delete { path, key }
                                    if *path == place && key.as_slice() == HELD)
                            });
                            kinds.insert(match emptied {
                                true => "emptied first",
                                false => "removed with its element",
                            });
                        }
                        other => panic!("seed {seed}: {other:?}"),
                    }
                }
                if matches!(op, Op::Transaction(TransactionOp::Rollback)) {
                    kinds.insert("a removal rolled back");
                }
            }
            assert!((1..=4).contains(&trees.len()), "seed {seed}");
            assert_eq!(removed, trees, "seed {seed}");
            // Each tree is made again after it was removed.
            assert_eq!(made_again, trees, "seed {seed}");
            let reads = ops.iter().filter(|op| matches!(op, Op::Read(_))).count();
            assert!(reads >= 4, "seed {seed}: {reads} reads");
        }
        let expected = [
            "a removal rolled back",
            "a sum tree held",
            "a tree held",
            "an element below",
            "an element beside the key",
            "an item held",
            "checked operations",
            "emptied first",
            "made by one batch",
            "made step by step",
            "operations that declare no check",
            "removed with its element",
        ];
        assert_eq!(kinds.into_iter().collect::<Vec<_>>(), expected);
    }

    /// The streams of a delete at the root path, of 64 seeds. Every
    /// stream is a function of its seed, makes three to nine trees at
    /// the root path with an item in each, deletes each of them there by
    /// `GroveDb::delete`, and follows each delete with a write. Among
    /// them are a write into a tree that stands, a tree made at the
    /// root, and a delete that is rolled back and made again.
    #[test]
    fn the_streams_of_a_root_delete_delete_every_tree_they_made_and_write_after_each() {
        let mut kinds = BTreeSet::new();
        for seed in 0..64 {
            let ops = Scene::RootDelete.stream(seed);
            assert_eq!(ops, Scene::RootDelete.stream(seed));
            let mut made = BTreeSet::new();
            let mut filled = BTreeSet::new();
            let mut deleted = Vec::new();
            let mut deletes = 0;
            let mut rollbacks = 0;
            let mut writes_after = 0;
            // Whether a delete stands with no write after it yet.
            let mut owed = false;
            for op in &ops {
                match op {
                    Op::Write(Write::Insert { path, key, element }) if deleted.is_empty() => {
                        match path.as_slice() {
                            [] => {
                                assert_eq!(*element, Element::empty_tree());
                                made.insert(key.clone());
                            }
                            [tree] => {
                                assert!(made.contains(tree) && key.as_slice() == b"held");
                                filled.insert(tree.clone());
                            }
                            _ => panic!("seed {seed}: {op:?}"),
                        }
                    }
                    Op::Write(Write::Insert { path, .. }) => {
                        assert!(owed, "seed {seed}: a write that follows no delete");
                        owed = false;
                        writes_after += 1;
                        kinds.insert(match path.len() {
                            0 => "a tree made at the root",
                            _ => "a write into a tree that stands",
                        });
                    }
                    Op::Write(Write::Delete { path, key }) => {
                        assert!(path.is_empty() && made.contains(key), "seed {seed}");
                        assert!(!owed, "seed {seed}: no write after the delete before");
                        owed = true;
                        deletes += 1;
                        if deleted.last() != Some(key) {
                            deleted.push(key.clone());
                        }
                    }
                    Op::Transaction(TransactionOp::Rollback) => {
                        owed = false;
                        rollbacks += 1;
                        kinds.insert("a delete rolled back");
                    }
                    Op::Read(_) | Op::Commit => {}
                    other => panic!("seed {seed}: {other:?}"),
                }
            }
            assert!((3..=9).contains(&made.len()), "seed {seed}");
            assert_eq!(filled, made, "seed {seed}");
            let all: BTreeSet<_> = deleted.iter().cloned().collect();
            assert_eq!((all.len(), &all), (deleted.len(), &made), "seed {seed}");
            assert_eq!(deletes, made.len() + rollbacks, "seed {seed}");
            assert_eq!(writes_after, made.len(), "seed {seed}");
            assert!(!owed, "seed {seed}: no write after the last delete");
        }
        let expected = [
            "a delete rolled back",
            "a tree made at the root",
            "a write into a tree that stands",
        ];
        assert_eq!(kinds.into_iter().collect::<Vec<_>>(), expected);
    }

    /// The scene of an indexed tree is drawn only where a shape names
    /// it, on every grove version, and its stream is a function of its
    /// seed whose every block holds a write under its root key: a case
    /// that draws opens draws one behind the commit of each of them.
    #[test]
    fn every_block_of_the_scene_of_an_indexed_tree_is_followed_by_an_open() {
        use crate::diff::case::{drawn_behind, Rates};

        let named = [
            Scene::PlainDelete,
            Scene::RootDelete,
            Scene::IndexedBehindOpens,
        ];
        for grove_version in GROVE_VERSIONS.iter() {
            let number = grove_version.protocol_version;
            let mut taken = 0;
            for seed in 0..400 {
                let unnamed = Scene::draw(seed, grove_version, 1, 4, &Scene::ALL);
                assert!(unnamed.is_none_or(|(scene, ..)| scene != Scene::IndexedBehindOpens));
                let drawn = Scene::draw(seed, grove_version, 1, 4, &named);
                assert_eq!(
                    drawn.is_some(),
                    unnamed.is_some(),
                    "seed {seed} on {number}"
                );
                taken +=
                    u32::from(drawn.is_some_and(|(scene, ..)| scene == Scene::IndexedBehindOpens));
            }
            assert!(taken > 10, "{taken} on {number}");
            for seed in 0..8 {
                let scene = Scene::IndexedBehindOpens;
                let ops = scene.stream_on(seed, grove_version);
                assert_eq!(ops, scene.stream_on(seed, grove_version));
                let flat = Features::for_grove_version(grove_version).flat_drop;
                let dropped = |op: &Op| matches!(op, Op::Write(Write::DropFlat { .. }));
                assert_eq!(ops.iter().any(dropped), flat, "seed {seed} on {number}");
                assert_eq!(ops.contains(&Op::FlushPendingDrops), flat);
                // The reclaim is in the block behind the drop's.
                if let Some(at) = ops.iter().position(dropped) {
                    assert_eq!(ops[at + 1], Op::Commit);
                    let mut behind = ops[at + 1..].iter();
                    let reclaim = behind.position(|op| *op == Op::FlushPendingDrops);
                    assert!(reclaim.is_some_and(|reclaim| reclaim <= 2), "{reclaim:?}");
                }
                let rates = Rates {
                    opens: 1_000_000,
                    hand_overs: 0,
                    inside: 0,
                };
                let behind = drawn_behind(&ops, seed, rates);
                let mut writes = false;
                for (op, behind) in ops.iter().zip(&behind) {
                    writes |= writes_under(op, INDEXED_ROOT);
                    if matches!(op, Op::Commit) {
                        assert!(writes && behind.opens(), "seed {seed} on {number}");
                        writes = false;
                    } else {
                        assert!(!behind.opens());
                    }
                }
                // With no opens drawn at all, the scene has none either.
                let never = drawn_behind(&ops, seed, Rates::default());
                assert!(never.iter().all(|behind| !behind.opens()));
            }
        }
    }
}
