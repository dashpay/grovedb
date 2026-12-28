//! Remembers node hashes between queries of a client tree.
//!
//! A node hash depends only on its level and its two children, so a remembered
//! one is right whatever happens to the stored tree, and nothing has to be
//! cleared on a rewind, a rollback or a reset.

use std::collections::HashMap;

use incrementalmerkletree::{Address, Hashable, Level, MerklePath, Position};
use orchard::{tree::MerkleHashOrchard, NOTE_COMMITMENT_TREE_DEPTH};
use shardtree::{store::ShardStore, Node, PrunableTree};

use super::SHARD_HEIGHT;

const DEPTH: u8 = NOTE_COMMITMENT_TREE_DEPTH as u8;

/// Every query returns `None` when it cannot answer. The caller then asks the
/// `ShardTree`, which also decides on the error.
#[derive(Default)]
pub(super) struct RootMemo(pub(super) HashMap<(u8, [u8; 32], [u8; 32]), MerkleHashOrchard>);

impl RootMemo {
    /// The root of the whole tree.
    pub(super) fn root<S>(&mut self, store: &S) -> Option<MerkleHashOrchard>
    where
        S: ShardStore<H = MerkleHashOrchard>,
    {
        let tip = store.last_shard().ok()??.max_position()?;
        self.has_no_cap(store)?;
        self.subtree_root(store, Address::from_parts(DEPTH.into(), 0), tip + 1)
    }

    /// The path of the note at `position`, as of a checkpoint.
    pub(super) fn witness<S>(
        &mut self,
        store: &S,
        position: Position,
        checkpoint_depth: usize,
    ) -> Option<MerklePath<MerkleHashOrchard, DEPTH>>
    where
        S: ShardStore<H = MerkleHashOrchard>,
    {
        let (_, checkpoint) = store.get_checkpoint_at_depth(checkpoint_depth).ok()??;
        let end = checkpoint.position().filter(|tip| position <= *tip)? + 1;
        self.has_no_cap(store)?;
        let mut addr = Address::above_position(SHARD_HEIGHT.into(), position);
        let mut path = store.get_shard(addr).ok()??.witness(position, end).ok()?;
        while addr.level() < DEPTH.into() {
            path.push(self.subtree_root(store, addr.sibling(), end)?);
            addr = addr.parent();
        }
        MerklePath::from_parts(path, position).ok()
    }

    /// A cap holds roots of subtrees whose shards may be missing.
    fn has_no_cap<S: ShardStore>(&self, store: &S) -> Option<()> {
        store.get_cap().ok()?.is_empty().then_some(())
    }

    /// The root of `addr` in a tree that ends before `end`.
    fn subtree_root<S>(
        &mut self,
        store: &S,
        addr: Address,
        end: Position,
    ) -> Option<MerkleHashOrchard>
    where
        S: ShardStore<H = MerkleHashOrchard>,
    {
        if end <= addr.position_range_start() {
            return Some(MerkleHashOrchard::empty_root(addr.level()));
        }
        if addr.level() == SHARD_HEIGHT.into() {
            return self.node_root(store.get_shard(addr).ok()??.root(), addr, end);
        }
        let (left, right) = addr.children()?;
        let left_root = self.subtree_root(store, left, end)?;
        let right_root = self.subtree_root(store, right, end)?;
        let complete = end >= addr.position_range_end();
        Some(self.combine(left.level(), left_root, right_root, complete))
    }

    /// `PrunableTree::root_hash`, with remembered hashes.
    fn node_root(
        &mut self,
        tree: &PrunableTree<MerkleHashOrchard>,
        addr: Address,
        end: Position,
    ) -> Option<MerkleHashOrchard> {
        if end <= addr.position_range_start() {
            return Some(MerkleHashOrchard::empty_root(addr.level()));
        }
        let complete = end >= addr.position_range_end();
        match &**tree {
            Node::Leaf { value } if complete => Some(value.0),
            Node::Parent {
                ann: Some(root), ..
            } if complete => Some(**root),
            Node::Parent { left, right, .. } => {
                let (l_addr, r_addr) = addr.children()?;
                let left_root = self.node_root(left, l_addr, end)?;
                let right_root = self.node_root(right, r_addr, end)?;
                Some(self.combine(l_addr.level(), left_root, right_root, complete))
            }
            _ => None,
        }
    }

    /// The next note changes the hash of an incomplete node, so it is not kept.
    fn combine(
        &mut self,
        level: Level,
        left: MerkleHashOrchard,
        right: MerkleHashOrchard,
        complete: bool,
    ) -> MerkleHashOrchard {
        if !complete {
            return MerkleHashOrchard::combine(level, &left, &right);
        }
        *self
            .0
            .entry((level.into(), left.to_bytes(), right.to_bytes()))
            .or_insert_with(|| MerkleHashOrchard::combine(level, &left, &right))
    }
}
