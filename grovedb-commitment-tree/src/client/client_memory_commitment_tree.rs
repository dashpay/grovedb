use std::{
    sync::{Arc, RwLock, RwLockReadGuard},
    thread::available_parallelism,
};

use incrementalmerkletree::{Address, Position, Retention};
use orchard::{
    tree::{MerkleHashOrchard, MerklePath},
    Anchor, NOTE_COMMITMENT_TREE_DEPTH,
};
use shardtree::{
    store::{memory::MemoryShardStore, ShardStore},
    LocatedTree, PrunableTree, RetentionFlags, ShardTree, Tree,
};

use super::{
    hash_batch::{combine_pairs, shard_roots},
    SHARD_HEIGHT,
};
use crate::commitment_frontier::{merkle_hash_from_bytes, CommitmentTreeError};

const SHARD_LEAVES: usize = 1 << SHARD_HEIGHT;
/// Appended leaves wait here so that whole shards of ephemeral ones can be
/// hashed together. A query or a checkpoint inserts them first.
const PENDING_FLUSH_THRESHOLD: usize = 16_384;

type Leaf = (MerkleHashOrchard, Retention<u32>);

type Inner = ShardTree<
    MemoryShardStore<MerkleHashOrchard, u32>,
    { NOTE_COMMITMENT_TREE_DEPTH as u8 },
    SHARD_HEIGHT,
>;

struct State {
    inner: Inner,
    pending: Vec<Leaf>,
    next_pos: u64,
    pending_max_checkpoint: Option<u32>,
    /// The roots of the complete subtrees that start `0..` levels above the
    /// shards, in order. Leaves are only ever appended, so these never change.
    /// A rewind would have to clear them, `cap_shards` and the cap of `inner`.
    roots: Vec<Vec<MerkleHashOrchard>>,
    /// The number of shards whose roots are in the cap of `inner`.
    cap_shards: usize,
}

/// Inserts `leaves` at `pos` and counts in `done` those that are in the tree.
/// `roots` has the start and the root of each whole shard of ephemeral leaves.
fn insert_leaves(
    inner: &mut Inner,
    pos: u64,
    leaves: &[Leaf],
    roots: impl Iterator<Item = (usize, MerkleHashOrchard)>,
    done: &mut usize,
) -> Result<(), CommitmentTreeError> {
    let insert_until = |inner: &mut Inner, done: &mut usize, end: usize| {
        if *done < end {
            let start = Position::from(pos + *done as u64);
            inner
                .batch_insert(start, leaves[*done..end].iter().cloned())
                .map_err(|e| CommitmentTreeError::InvalidData(format!("append failed: {e}")))?;
            *done = end;
        }
        Ok(())
    };
    for (start, root) in roots {
        insert_until(inner, done, start)?;
        let addr = Address::above_position(SHARD_HEIGHT.into(), Position::from(pos + start as u64));
        let shard = LocatedTree::with_root_value(addr, (root, RetentionFlags::EPHEMERAL));
        let Ok(()) = inner.store_mut().put_shard(shard);
        *done = start + SHARD_LEAVES;
    }
    insert_until(inner, done, leaves.len())
}

/// The subtree `index` at `height` levels above the shards, with the roots of
/// what lies in the first `shards` shards.
fn cap(
    roots: &[Vec<MerkleHashOrchard>],
    shards: usize,
    height: usize,
    index: usize,
) -> PrunableTree<MerkleHashOrchard> {
    if index << height >= shards {
        return Tree::empty();
    }
    if height == 0 {
        return Tree::leaf((roots[0][index], RetentionFlags::EPHEMERAL));
    }
    let complete = (index + 1) << height <= shards;
    let child = |i| cap(roots, shards, height - 1, 2 * index + i);
    Tree::parent(
        complete.then(|| Arc::new(roots[height][index])),
        child(0),
        child(1),
    )
}

fn threads() -> usize {
    available_parallelism().map_or(1, usize::from).min(16)
}

impl State {
    /// How many complete shards the checkpoint covers. The tip if it is `None`.
    fn shards_at(&self, checkpoint_depth: Option<usize>) -> usize {
        let last = self.inner.max_leaf_position(checkpoint_depth);
        last.ok()
            .flatten()
            .map_or(0, |last| (u64::from(last) + 1) >> SHARD_HEIGHT) as usize
    }

    /// Hashes the subtrees completed since the last query.
    fn update_roots(&mut self, max_threads: usize) {
        for index in self.roots[0].len()..self.shards_at(None) {
            let addr = Address::from_parts(SHARD_HEIGHT.into(), index as u64);
            let Ok(shard) = self.inner.store().get_shard(addr);
            let root = shard.and_then(|s| s.root_hash(addr.position_range_end()).ok());
            let Some(root) = root else { break };
            self.roots[0].push(root);
        }
        for height in 1..self.roots.len() {
            let (children, parents) = self.roots.split_at_mut(height);
            let (children, parents) = (&children[height - 1], &mut parents[0]);
            let pairs = children[2 * parents.len()..].as_chunks().0;
            let level = SHARD_HEIGHT + height as u8 - 1;
            parents.extend(combine_pairs(level.into(), pairs, max_threads));
        }
    }

    /// Gives `ShardTree` the roots of the first `shards` shards. Any number
    /// leads to the same answers. The fastest is what the checkpoint covers,
    /// because a query also visits every node after it.
    fn set_cap(&mut self, shards: usize) {
        let shards = shards.min(self.roots[0].len());
        if shards != self.cap_shards {
            let cap = cap(&self.roots, shards, self.roots.len() - 1, 0);
            let Ok(()) = self.inner.store_mut().put_cap(cap);
            self.cap_shards = shards;
        }
    }

    fn flush(&mut self) -> Result<(), CommitmentTreeError> {
        self.flush_with_threads(threads())
    }

    fn flush_with_threads(&mut self, max_threads: usize) -> Result<(), CommitmentTreeError> {
        self.flush_with(max_threads, shard_roots)
    }

    /// Leaves stay in `pending` until they are in the tree, so an error or a
    /// panic on the way loses none of them.
    fn flush_with(
        &mut self,
        max_threads: usize,
        hash: impl FnOnce(Vec<MerkleHashOrchard>, usize) -> Vec<MerkleHashOrchard>,
    ) -> Result<(), CommitmentTreeError> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let pos = self.next_pos - self.pending.len() as u64;
        let align = (SHARD_LEAVES - (pos as usize & (SHARD_LEAVES - 1))) & (SHARD_LEAVES - 1);
        let starts: Vec<usize> = (align..self.pending.len().saturating_sub(SHARD_LEAVES - 1))
            .step_by(SHARD_LEAVES)
            .filter(|&s| {
                self.pending[s..s + SHARD_LEAVES]
                    .iter()
                    .all(|(_, r)| matches!(r, Retention::Ephemeral))
            })
            .collect();
        let leaves = starts
            .iter()
            .flat_map(|&s| &self.pending[s..s + SHARD_LEAVES])
            .map(|(leaf, _)| *leaf)
            .collect();
        let roots = hash(leaves, max_threads);
        let roots = starts.into_iter().zip(roots);
        let mut done = 0;
        let result = insert_leaves(&mut self.inner, pos, &self.pending, roots, &mut done);
        self.pending.drain(..done);
        if self.pending.is_empty() {
            self.pending_max_checkpoint = None;
            // Keep a small buffer, for callers that query after every append.
            self.pending.shrink_to(SHARD_LEAVES);
        }
        result
    }
}

/// Client-side Orchard commitment tree with full Merkle witness support.
///
/// Wraps `ShardTree<MemoryShardStore<MerkleHashOrchard, u32>, 32, 4>` with
/// a convenient Orchard-typed API. All state is in-memory and lost on drop.
///
/// Use this for:
/// - Wallet note tracking and spend witness generation
/// - Test harnesses that construct valid Orchard spend bundles
///
/// Do **not** use this for server-side anchor tracking — use
/// [`CommitmentFrontier`](crate::commitment_frontier::CommitmentFrontier)
/// instead.
pub struct ClientMemoryCommitmentTree {
    state: RwLock<State>,
}

impl ClientMemoryCommitmentTree {
    /// Create a new empty client commitment tree.
    ///
    /// `max_checkpoints` controls how many checkpoints are retained before
    /// the oldest are pruned.
    pub fn new(max_checkpoints: usize) -> Self {
        Self {
            state: RwLock::new(State {
                inner: ShardTree::new(MemoryShardStore::empty(), max_checkpoints),
                pending: Vec::new(),
                next_pos: 0,
                pending_max_checkpoint: None,
                roots: vec![Vec::new(); NOTE_COMMITMENT_TREE_DEPTH + 1 - SHARD_HEIGHT as usize],
                cap_shards: 0,
            }),
        }
    }

    /// Append a note commitment to the tree.
    ///
    /// `cmx` is the 32-byte extracted note commitment. `retention` controls
    /// whether the leaf is marked for witness generation, checkpointed, or
    /// ephemeral.
    ///
    /// Checkpoint ids must be strictly increasing: appending with
    /// `Retention::Checkpoint { id, .. }` where `id` is not greater than the
    /// current maximum checkpoint id fails with
    /// [`CommitmentTreeError::CheckpointOutOfOrder`] before anything is
    /// modified. This matches
    /// [`ClientPersistentCommitmentTree`](crate::ClientPersistentCommitmentTree)
    /// (and `ShardTree::append`); the in-memory store would otherwise
    /// silently replace the existing checkpoint.
    pub fn append(
        &mut self,
        cmx: [u8; 32],
        retention: Retention<u32>,
    ) -> Result<(), CommitmentTreeError> {
        let leaf = merkle_hash_from_bytes(&cmx).ok_or(CommitmentTreeError::InvalidFieldElement)?;
        let state = self.state.get_mut().expect("commitment tree lock poisoned");
        // `ShardTree::batch_insert` (unlike `ShardTree::append`) does not
        // check checkpoint-id ordering, and `MemoryShardStore` silently
        // replaces a checkpoint with a duplicate id. Refuse before mutating,
        // keeping memory and SQLite backends on the same contract.
        let mut flush_now = false;
        if let Retention::Checkpoint { id, .. } = &retention {
            let max = state
                .pending_max_checkpoint
                .or_else(|| state.inner.store().max_checkpoint_id().ok().flatten());
            if max.as_ref() >= Some(id) {
                return Err(CommitmentTreeError::CheckpointOutOfOrder {
                    provided: *id,
                    max: max.expect("comparison above requires max to be Some"),
                });
            }
            if state.inner.max_checkpoints() > 0 {
                state.pending_max_checkpoint = Some(*id);
            } else {
                flush_now = true;
            }
        }
        state.pending.push((leaf, retention));
        state.next_pos += 1;
        if flush_now || state.pending.len() >= PENDING_FLUSH_THRESHOLD {
            state.flush()?;
        }
        Ok(())
    }

    /// Create a checkpoint at the current tree state.
    ///
    /// Checkpoints allow `witness_at_checkpoint_depth` to produce witnesses
    /// relative to historical anchors.
    pub fn checkpoint(&mut self, checkpoint_id: u32) -> Result<bool, CommitmentTreeError> {
        let state = self.state.get_mut().expect("commitment tree lock poisoned");
        state.flush()?;
        state
            .inner
            .checkpoint(checkpoint_id)
            .map_err(|e| CommitmentTreeError::InvalidData(format!("checkpoint failed: {e}")))
    }

    /// Get the position of the most recently appended leaf.
    ///
    /// Returns `None` if the tree is empty.
    pub fn max_leaf_position(&self) -> Result<Option<Position>, CommitmentTreeError> {
        let state = self.state.read().expect("commitment tree lock poisoned");
        Ok(state.next_pos.checked_sub(1).map(Position::from))
    }

    /// Generate a Merkle witness (authentication path) for spending a note
    /// at the given position.
    ///
    /// `checkpoint_depth` is 0 for the current tree state, 1 for the
    /// previous checkpoint, etc. The leaf at `position` must have been
    /// inserted with `Retention::Marked` or `Retention::Checkpoint { marking:
    /// Marking::Marked, .. }`.
    pub fn witness(
        &self,
        position: Position,
        checkpoint_depth: usize,
    ) -> Result<Option<MerklePath>, CommitmentTreeError> {
        self.read_flushed(Some(checkpoint_depth))?
            .inner
            .witness_at_checkpoint_depth(position, checkpoint_depth)
            .map(|opt| opt.map(MerklePath::from))
            .map_err(|e| CommitmentTreeError::InvalidData(format!("witness failed: {e}")))
    }

    /// Get the current root as an Orchard `Anchor`.
    ///
    /// Returns the empty tree anchor if no leaves have been appended.
    pub fn anchor(&self) -> Result<Anchor, CommitmentTreeError> {
        match self
            .read_flushed(None)?
            .inner
            .root_at_checkpoint_depth(None)
            .map_err(|e| CommitmentTreeError::InvalidData(format!("root failed: {e}")))?
        {
            Some(root) => Ok(Anchor::from(root)),
            None => Ok(Anchor::empty_tree()),
        }
    }

    /// The tree with every leaf in it, ready for a query at the checkpoint.
    fn read_flushed(
        &self,
        checkpoint_depth: Option<usize>,
    ) -> Result<RwLockReadGuard<'_, State>, CommitmentTreeError> {
        let state = self.state.read().expect("commitment tree lock poisoned");
        if state.pending.is_empty() && state.cap_shards == state.shards_at(checkpoint_depth) {
            return Ok(state);
        }
        drop(state);
        let mut state = self.state.write().expect("commitment tree lock poisoned");
        state.flush()?;
        state.update_roots(threads());
        let shards = state.shards_at(checkpoint_depth);
        state.set_cap(shards);
        drop(state);
        Ok(self.state.read().expect("commitment tree lock poisoned"))
    }
}

#[cfg(test)]
mod unit_tests {
    use std::collections::BTreeMap;

    use incrementalmerkletree::{Marking, Position, Retention};
    use orchard::tree::Anchor;
    use rand::{rngs::StdRng, RngExt, SeedableRng};
    use shardtree::{
        store::{memory::MemoryShardStore, Checkpoint, ShardStore},
        Node, ShardTree,
    };

    use super::*;
    use crate::test_utils::test_leaf;

    type RefTree = ShardTree<
        MemoryShardStore<MerkleHashOrchard, u32>,
        { NOTE_COMMITMENT_TREE_DEPTH as u8 },
        SHARD_HEIGHT,
    >;

    fn collect_checkpoints(tree: &RefTree) -> BTreeMap<u32, Checkpoint> {
        let mut out = BTreeMap::new();
        let Ok(count) = tree.store().checkpoint_count();
        let Ok(()) = tree.store().for_each_checkpoint(count, |id, ckpt| {
            out.insert(*id, ckpt.clone());
            Ok(())
        });
        out
    }

    fn assert_cap_is_right(
        cap: &PrunableTree<MerkleHashOrchard>,
        addr: Address,
        expected: &RefTree,
    ) {
        let root = match &**cap {
            Node::Nil => return,
            Node::Leaf { value } => Some(value.0),
            Node::Parent { ann, left, right } => {
                let (l, r) = addr.children().unwrap();
                assert_cap_is_right(left, l, expected);
                assert_cap_is_right(right, r, expected);
                ann.as_deref().copied()
            }
        };
        if let Some(root) = root {
            let expected = expected.root(addr, addr.position_range_end());
            assert_eq!(expected, Ok(root), "cap differs at {addr:?}");
        }
    }

    fn assert_trees_equal(got: &RefTree, expected: &RefTree) {
        let Ok(got_roots) = got.store().get_shard_roots();
        let Ok(exp_roots) = expected.store().get_shard_roots();
        assert_eq!(got_roots, exp_roots, "shard root addresses differ");
        for addr in &exp_roots {
            let Ok(g) = got.store().get_shard(*addr);
            let Ok(e) = expected.store().get_shard(*addr);
            assert_eq!(g, e, "shard at {addr:?} differs");
        }
        let Ok(cap) = got.store().get_cap();
        assert_cap_is_right(&cap, RefTree::root_addr(), expected);
        let got_ckpts: Vec<_> = collect_checkpoints(got)
            .into_iter()
            .map(|(id, c)| (id, c.position(), c.marks_removed().clone()))
            .collect();
        let exp_ckpts: Vec<_> = collect_checkpoints(expected)
            .into_iter()
            .map(|(id, c)| (id, c.position(), c.marks_removed().clone()))
            .collect();
        assert_eq!(got_ckpts, exp_ckpts, "checkpoints differ");
        assert_eq!(
            got.max_leaf_position(None),
            expected.max_leaf_position(None),
            "max_leaf_position differs"
        );
        assert_eq!(
            got.root_at_checkpoint_depth(None),
            expected.root_at_checkpoint_depth(None),
            "tip root differs"
        );
        let Ok(ckpts) = expected.store().checkpoint_count();
        let marked = expected.marked_positions().expect("marked_positions");
        assert_eq!(got.marked_positions().expect("marked_positions"), marked);
        for depth in 0..ckpts {
            assert_eq!(
                got.root_at_checkpoint_depth(Some(depth)),
                expected.root_at_checkpoint_depth(Some(depth)),
                "root at checkpoint depth {depth} differs"
            );
            for &pos in marked.iter().take(4) {
                let g_w = got
                    .witness_at_checkpoint_depth(pos, depth)
                    .map(|o| o.map(|p| p.path_elems().to_vec()));
                let e_w = expected
                    .witness_at_checkpoint_depth(pos, depth)
                    .map(|o| o.map(|p| p.path_elems().to_vec()));
                assert_eq!(g_w, e_w, "witness at pos {pos:?}, depth {depth} differs");
            }
        }
    }

    /// Without the cap: `ShardTree` can keep wrong roots in it after a rewind,
    /// which `ClientMemoryCommitmentTree` does not offer.
    fn clone_shard_tree(src: &RefTree) -> RefTree {
        let mut store = MemoryShardStore::empty();
        let Ok(roots) = src.store().get_shard_roots();
        for addr in roots {
            if let Ok(Some(shard)) = src.store().get_shard(addr) {
                let Ok(()) = store.put_shard(shard);
            }
        }
        for (id, ckpt) in collect_checkpoints(src) {
            let Ok(()) = store.add_checkpoint(id, ckpt);
        }
        ShardTree::new(store, src.max_checkpoints())
    }

    fn assert_later_pruning_and_rewinds_equal(got: &RefTree, expected: &RefTree, next_ckpt: u32) {
        let Ok(ckpts) = expected.store().checkpoint_count();
        for depth in 0..ckpts {
            let mut g = clone_shard_tree(got);
            let mut e = clone_shard_tree(expected);
            assert_eq!(
                g.truncate_to_checkpoint_depth(depth),
                e.truncate_to_checkpoint_depth(depth),
                "truncate_to_checkpoint_depth({depth}) return differs"
            );
            assert_trees_equal(&g, &e);
        }
        let mut g = clone_shard_tree(got);
        let mut e = clone_shard_tree(expected);
        let extra = expected.max_checkpoints() + 2;
        for i in 0..extra {
            let leaf = merkle_hash_from_bytes(&test_leaf(10_000 + i as u64)).unwrap();
            let ret = Retention::Checkpoint {
                id: next_ckpt + i as u32,
                marking: Marking::None,
            };
            let pos = g
                .max_leaf_position(None)
                .unwrap()
                .map_or(Position::from(0), |p| p + 1);
            g.batch_insert(pos, std::iter::once((leaf, ret))).unwrap();
            e.batch_insert(pos, std::iter::once((leaf, ret))).unwrap();
            assert_trees_equal(&g, &e);
        }
    }

    fn ref_append(tree: &mut RefTree, cmx: [u8; 32], retention: Retention<u32>) {
        let leaf = merkle_hash_from_bytes(&cmx).unwrap();
        let pos = tree
            .max_leaf_position(None)
            .unwrap()
            .map_or(Position::from(0), |p| p + 1);
        tree.batch_insert(pos, std::iter::once((leaf, retention)))
            .unwrap();
    }

    #[test]
    fn test_send_sync_and_concurrent_reads() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<ClientMemoryCommitmentTree>();

        let mut tree = ClientMemoryCommitmentTree::new(4);
        for i in 0..40u64 {
            let ret = if i == 17 {
                Retention::Marked
            } else {
                Retention::Ephemeral
            };
            tree.append(test_leaf(i), ret).unwrap();
        }
        // Leave notes pending, then query concurrently from several threads via &self.
        let expected_anchor = {
            let mut r = RefTree::new(MemoryShardStore::empty(), 4);
            for i in 0..40u64 {
                let ret = if i == 17 {
                    Retention::Marked
                } else {
                    Retention::Ephemeral
                };
                ref_append(&mut r, test_leaf(i), ret);
            }
            Anchor::from(r.root_at_checkpoint_depth(None).unwrap().unwrap())
        };
        std::thread::scope(|s| {
            let handles: Vec<_> = (0..4)
                .map(|_| {
                    s.spawn(|| {
                        assert_eq!(tree.max_leaf_position().unwrap(), Some(Position::from(39)));
                        assert_eq!(tree.anchor().unwrap(), expected_anchor);
                    })
                })
                .collect();
            for h in handles {
                h.join().unwrap();
            }
        });
    }

    #[test]
    fn test_checkpoints_at_every_shard_position_and_threads() {
        let markings = [Marking::None, Marking::Marked, Marking::Reference];
        for pos_in_shard in 0..SHARD_LEAVES {
            for &marking in &markings {
                let threads = if pos_in_shard % 2 == 0 { 4 } else { 1 };
                let mut tree = ClientMemoryCommitmentTree::new(2);
                let mut reference = RefTree::new(MemoryShardStore::empty(), 2);
                let total = SHARD_LEAVES * 2 + 5;
                let ckpt_pos = SHARD_LEAVES + pos_in_shard;
                for i in 0..total {
                    let cmx = test_leaf(i as u64 + 100);
                    let ret = if i == ckpt_pos {
                        Retention::Checkpoint { id: 1, marking }
                    } else {
                        Retention::Ephemeral
                    };
                    tree.append(cmx, ret).unwrap();
                    ref_append(&mut reference, cmx, ret);
                }
                tree.state
                    .get_mut()
                    .unwrap()
                    .flush_with_threads(threads)
                    .unwrap();
                assert_trees_equal(&tree.state.get_mut().unwrap().inner, &reference);
                if pos_in_shard == 0 || pos_in_shard == 7 || pos_in_shard == SHARD_LEAVES - 1 {
                    assert_later_pruning_and_rewinds_equal(
                        &tree.state.get_mut().unwrap().inner,
                        &reference,
                        2,
                    );
                }
            }
        }
    }

    #[test]
    fn test_explicit_checkpoint_at_every_shard_position() {
        for len in 1..=(SHARD_LEAVES * 2 + 1) {
            let mut tree = ClientMemoryCommitmentTree::new(3);
            let mut reference = RefTree::new(MemoryShardStore::empty(), 3);
            for i in 0..len {
                let cmx = test_leaf(i as u64 + 500);
                tree.append(cmx, Retention::Ephemeral).unwrap();
                ref_append(&mut reference, cmx, Retention::Ephemeral);
            }
            assert_eq!(
                tree.checkpoint(1).unwrap(),
                reference.checkpoint(1).unwrap()
            );
            for i in len..(len + SHARD_LEAVES * 2) {
                let cmx = test_leaf(i as u64 + 500);
                tree.append(cmx, Retention::Ephemeral).unwrap();
                ref_append(&mut reference, cmx, Retention::Ephemeral);
            }
            assert_eq!(
                tree.checkpoint(2).unwrap(),
                reference.checkpoint(2).unwrap()
            );
            assert_trees_equal(&tree.state.get_mut().unwrap().inner, &reference);
            assert_later_pruning_and_rewinds_equal(
                &tree.state.get_mut().unwrap().inner,
                &reference,
                3,
            );
        }
    }

    #[test]
    fn test_random_histories_all_retentions_and_queries() {
        let mut rng = StdRng::seed_from_u64(0x5EED_1044);
        for case in 0..24usize {
            let max_checkpoints = match case % 6 {
                0 => 0,
                1 => 1,
                2 => 2,
                3 => 3,
                4 => 5,
                _ => 8,
            };
            let threads = [1, 2, 3, 16][case % 4];
            let mut tree = ClientMemoryCommitmentTree::new(max_checkpoints);
            let mut reference = RefTree::new(MemoryShardStore::empty(), max_checkpoints);
            let mut next_ckpt_id = 1u32;
            let mut leaf_seed = (case as u64) * 1_000;
            let steps = rng.random_range(5..28);

            for _ in 0..steps {
                let op: u8 = rng.random_range(0..100);
                if op < 72 {
                    let burst = if op < 20 { rng.random_range(16..24) } else { 1 };
                    let all_eph = op < 15;
                    for _ in 0..burst {
                        let cmx = test_leaf(leaf_seed);
                        leaf_seed += 1;
                        let ret = if all_eph {
                            Retention::Ephemeral
                        } else {
                            match rng.random_range(0..10) {
                                0..=4 => Retention::Ephemeral,
                                5..=6 => Retention::Marked,
                                7 => Retention::Reference,
                                _ => {
                                    let id = if max_checkpoints == 0 && rng.random_bool(0.3) {
                                        next_ckpt_id
                                    } else {
                                        let id = next_ckpt_id;
                                        next_ckpt_id += 1;
                                        id
                                    };
                                    let marking = match rng.random_range(0..3) {
                                        0 => Marking::None,
                                        1 => Marking::Marked,
                                        _ => Marking::Reference,
                                    };
                                    Retention::Checkpoint { id, marking }
                                }
                            }
                        };
                        tree.append(cmx, ret).unwrap();
                        ref_append(&mut reference, cmx, ret);
                    }
                } else if op < 82 {
                    let id = if rng.random_bool(0.2) && next_ckpt_id > 1 {
                        next_ckpt_id - 1
                    } else {
                        let id = next_ckpt_id;
                        next_ckpt_id += 1;
                        id
                    };
                    assert_eq!(
                        tree.checkpoint(id).unwrap(),
                        reference.checkpoint(id).unwrap()
                    );
                } else if op < 90 {
                    assert_eq!(
                        tree.max_leaf_position().unwrap(),
                        reference.max_leaf_position(None).unwrap()
                    );
                    let got_anchor = tree.anchor().unwrap();
                    let exp_anchor = reference
                        .root_at_checkpoint_depth(None)
                        .unwrap()
                        .map_or_else(Anchor::empty_tree, Anchor::from);
                    assert_eq!(got_anchor, exp_anchor);
                } else if op < 96 {
                    tree.state
                        .get_mut()
                        .unwrap()
                        .flush_with_threads(threads)
                        .unwrap();
                } else {
                    let pos = Position::from(
                        rng.random_range(0..=leaf_seed.saturating_sub(case as u64 * 1_000)),
                    );
                    let depth = rng.random_range(0..=max_checkpoints + 1);
                    let g_w = tree.witness(pos, depth).map(|o| o.map(|p| p.auth_path()));
                    let e_w = reference
                        .witness_at_checkpoint_depth(pos, depth)
                        .map(|o| o.map(|p| MerklePath::from(p).auth_path()));
                    assert_eq!(g_w.is_ok(), e_w.is_ok());
                    if let (Ok(g), Ok(e)) = (g_w, e_w) {
                        assert_eq!(g, e);
                    }
                }
            }
            tree.state
                .get_mut()
                .unwrap()
                .flush_with_threads(threads)
                .unwrap();
            assert_trees_equal(&tree.state.get_mut().unwrap().inner, &reference);
            if case < 6 {
                assert_later_pruning_and_rewinds_equal(
                    &tree.state.get_mut().unwrap().inner,
                    &reference,
                    next_ckpt_id + 1,
                );
            }
        }
    }

    #[test]
    fn test_errors_immediate_without_mutation() {
        let mut tree = ClientMemoryCommitmentTree::new(4);
        tree.append(test_leaf(0), Retention::Ephemeral).unwrap();
        tree.append(
            test_leaf(1),
            Retention::Checkpoint {
                id: 5,
                marking: Marking::Marked,
            },
        )
        .unwrap();
        // Checkpoint 5 is still buffered in `pending`; duplicate and lower IDs must fail now.
        assert!(!tree.state.get_mut().unwrap().pending.is_empty());
        for bad in [5u32, 4u32] {
            let err = tree
                .append(
                    test_leaf(2),
                    Retention::Checkpoint {
                        id: bad,
                        marking: Marking::None,
                    },
                )
                .expect_err("out-of-order buffered checkpoint must fail immediately");
            assert!(matches!(
                err,
                CommitmentTreeError::CheckpointOutOfOrder {
                    provided,
                    max: 5
                } if provided == bad
            ));
            assert_eq!(tree.max_leaf_position().unwrap(), Some(Position::from(1)));
        }

        // Invalid field element mid-batch fails immediately without mutating pending.
        let err = tree
            .append([0xFF; 32], Retention::Ephemeral)
            .expect_err("invalid field element must fail immediately");
        assert!(matches!(err, CommitmentTreeError::InvalidFieldElement));
        assert_eq!(tree.max_leaf_position().unwrap(), Some(Position::from(1)));

        // Valid append after errors succeeds and matches reference.
        tree.append(
            test_leaf(2),
            Retention::Checkpoint {
                id: 6,
                marking: Marking::None,
            },
        )
        .unwrap();
        let mut reference = RefTree::new(MemoryShardStore::empty(), 4);
        ref_append(&mut reference, test_leaf(0), Retention::Ephemeral);
        ref_append(
            &mut reference,
            test_leaf(1),
            Retention::Checkpoint {
                id: 5,
                marking: Marking::Marked,
            },
        );
        ref_append(
            &mut reference,
            test_leaf(2),
            Retention::Checkpoint {
                id: 6,
                marking: Marking::None,
            },
        );
        tree.state.get_mut().unwrap().flush().unwrap();
        assert_trees_equal(&tree.state.get_mut().unwrap().inner, &reference);
    }

    #[test]
    fn test_a_panic_while_hashing_loses_no_leaves() {
        use std::panic::{catch_unwind, AssertUnwindSafe};

        let mut tree = ClientMemoryCommitmentTree::new(4);
        let mut reference = RefTree::new(MemoryShardStore::empty(), 4);
        for i in 0..200u64 {
            let retention = match i {
                70 => Retention::Marked,
                130 => Retention::Checkpoint {
                    id: 1,
                    marking: Marking::None,
                },
                _ => Retention::Ephemeral,
            };
            tree.append(test_leaf(i), retention).unwrap();
            ref_append(&mut reference, test_leaf(i), retention);
            if i == 99 || i == 150 {
                let state = tree.state.get_mut().unwrap();
                for threads in [1, 4] {
                    let panic = catch_unwind(AssertUnwindSafe(|| {
                        state.flush_with(threads, |_, _| panic!("no hash today"))
                    }))
                    .unwrap_err();
                    assert_eq!(panic.downcast_ref::<&str>(), Some(&"no hash today"));
                }
                assert_eq!(state.pending.len() as u64, i + 1);
            }
        }
        tree.state.get_mut().unwrap().flush().unwrap();
        assert_trees_equal(&tree.state.get_mut().unwrap().inner, &reference);
        assert!(matches!(
            tree.append(
                test_leaf(200),
                Retention::Checkpoint {
                    id: 1,
                    marking: Marking::None,
                },
            ),
            Err(CommitmentTreeError::CheckpointOutOfOrder { .. })
        ));
    }

    #[test]
    fn test_max_checkpoints_zero_duplicate_ids_same_shard() {
        let mut tree = ClientMemoryCommitmentTree::new(0);
        let mut reference = RefTree::new(MemoryShardStore::empty(), 0);
        for i in 0..SHARD_LEAVES {
            let cmx = test_leaf(i as u64);
            let ret = if i == 3 || i == 7 || i == 15 {
                Retention::Checkpoint {
                    id: 1,
                    marking: Marking::None,
                }
            } else {
                Retention::Ephemeral
            };
            tree.append(cmx, ret).unwrap();
            ref_append(&mut reference, cmx, ret);
        }
        tree.state.get_mut().unwrap().flush().unwrap();
        assert_trees_equal(&tree.state.get_mut().unwrap().inner, &reference);
    }

    #[test]
    fn test_queries_keep_the_roots_their_checkpoint_covers() {
        let mut tree = ClientMemoryCommitmentTree::new(4);
        let mut reference = RefTree::new(MemoryShardStore::empty(), 4);
        let marked = [0, 16, 17, 30, 69, 137, 299, 310];
        let mut next = 0;
        // Leaves, and the complete shards at each checkpoint, the last one first.
        let rounds: [(u64, &[usize]); 3] = [(70, &[4]), (300, &[18, 4]), (432, &[27, 18, 4])];
        for (id, (leaves, covered)) in (1..).zip(rounds) {
            for i in next..leaves {
                let retention = match marked.contains(&i) {
                    true => Retention::Marked,
                    false => Retention::Ephemeral,
                };
                tree.append(test_leaf(i), retention).unwrap();
                ref_append(&mut reference, test_leaf(i), retention);
            }
            next = leaves;
            assert!(tree.checkpoint(id).unwrap() && reference.checkpoint(id).unwrap());

            for (depth, &shards) in covered.iter().enumerate() {
                for position in marked.map(Position::from) {
                    let expected = reference.witness_at_checkpoint_depth(position, depth);
                    let expected = expected.ok().flatten().map(MerklePath::from);
                    let path = tree.witness(position, depth).ok().flatten();
                    assert_eq!(
                        path.map(|p| p.auth_path()),
                        expected.map(|p| p.auth_path()),
                        "{position:?} at depth {depth}"
                    );
                    let state = tree.state.get_mut().unwrap();
                    assert_eq!(state.cap_shards, shards);
                    let Ok(cap) = state.inner.store().get_cap();
                    assert_cap_is_right(&cap, RefTree::root_addr(), &reference);
                    let left = Address::from_parts((SHARD_HEIGHT + 2).into(), 0);
                    let root = reference.root(left, left.position_range_end()).unwrap();
                    assert!(format!("{cap:?}").contains(&format!("{root:?}")));
                }
            }
            let expected = reference.root_at_checkpoint_depth(None).unwrap().unwrap();
            assert_eq!(tree.anchor().unwrap(), Anchor::from(expected));
            assert_eq!(tree.state.get_mut().unwrap().cap_shards, covered[0]);
        }
        let error = tree.witness(Position::from(0), 9).map(|p| p.is_some());
        let expected = reference.witness_at_checkpoint_depth(0.into(), 9);
        assert_eq!(error.ok(), expected.map(|p| p.is_some()).ok());
    }

    #[test]
    fn test_reference_leaf_never_collapsed_as_ephemeral() {
        for pos_in_shard in 0..SHARD_LEAVES {
            let mut tree = ClientMemoryCommitmentTree::new(2);
            let mut reference = RefTree::new(MemoryShardStore::empty(), 2);
            for i in 0..(SHARD_LEAVES * 2) {
                let cmx = test_leaf(i as u64 + 700);
                let ret = if i == pos_in_shard {
                    Retention::Reference
                } else {
                    Retention::Ephemeral
                };
                tree.append(cmx, ret).unwrap();
                ref_append(&mut reference, cmx, ret);
            }
            tree.state.get_mut().unwrap().flush_with_threads(4).unwrap();
            assert_trees_equal(&tree.state.get_mut().unwrap().inner, &reference);
        }
    }

    #[test]
    fn test_thread_budgets_match_one_by_one_multi_shard() {
        let count = SHARD_LEAVES * 20 + 7;
        let mut reference = RefTree::new(MemoryShardStore::empty(), 4);
        for i in 0..count {
            let ret = if i == 50 || i == 211 {
                Retention::Marked
            } else {
                Retention::Ephemeral
            };
            ref_append(&mut reference, test_leaf(i as u64), ret);
        }
        reference.checkpoint(1).unwrap();
        for &threads in &[1usize, 2, 3, 16] {
            let mut tree = ClientMemoryCommitmentTree::new(4);
            for i in 0..count {
                let ret = if i == 50 || i == 211 {
                    Retention::Marked
                } else {
                    Retention::Ephemeral
                };
                tree.append(test_leaf(i as u64), ret).unwrap();
            }
            tree.state
                .get_mut()
                .unwrap()
                .flush_with_threads(threads)
                .unwrap();
            tree.checkpoint(1).unwrap();
            assert_trees_equal(&tree.state.get_mut().unwrap().inner, &reference);
        }
    }
}
