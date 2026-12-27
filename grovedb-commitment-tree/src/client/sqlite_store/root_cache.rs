//! Cached roots of complete shards and of the complete subtrees above them.
//!
//! Every root is stored with a digest of itself and of the shard bytes below it,
//! and is used only while both still have that digest. Nothing has to invalidate
//! the cache, whichever program changes the shards. A query that cannot be answered
//! here returns `None`, and the caller asks `ShardTree` instead.

use std::{collections::HashMap, time::Duration};

use incrementalmerkletree::{Address, Hashable, MerklePath, Position};
use orchard::{tree::MerkleHashOrchard, NOTE_COMMITMENT_TREE_DEPTH};
use rusqlite::{Connection, Transaction, TransactionBehavior};
use shardtree::{LocatedPrunableTree, LocatedTree, Node, PrunableTree, Tree};

use super::{
    sql_helpers::{sql_get_cap, sql_get_checkpoint_at_depth, sql_last_shard},
    tree_serialization::deserialize_tree,
    SqliteShardStore, SqliteShardStoreError, SHARD_HEIGHT,
};
use crate::commitment_frontier::merkle_hash_from_bytes;

const DEPTH: u8 = NOTE_COMMITMENT_TREE_DEPTH as u8;

/// Change the version when the shard encoding or the tree hash changes.
const DIGEST_KEY: &[u8; 32] = b"grovedb/commitment-tree/roots/v1";

type Cap = PrunableTree<MerkleHashOrchard>;
type Digest = [u8; 32];

struct Roots {
    tip: Position,
    cap: Cap,
    /// Digests of the shards up to `tip`, with the bytes of those to be read.
    shards: HashMap<i64, (Digest, Vec<u8>)>,
    cached: HashMap<i64, (Digest, Option<MerkleHashOrchard>)>,
    fresh: Vec<(i64, Digest, MerkleHashOrchard)>,
}

impl SqliteShardStore {
    pub(crate) fn cached_root(&self) -> Option<MerkleHashOrchard> {
        self.query_roots(None, None, |roots| {
            let cap = roots.cap.clone();
            Some(roots.root(root_address(), &cap)?.0)
        })
    }

    pub(crate) fn cached_witness(
        &self,
        position: Position,
        checkpoint_depth: usize,
    ) -> Option<MerklePath<MerkleHashOrchard, DEPTH>> {
        self.query_roots(Some(checkpoint_depth), Some(position), |roots| {
            MerklePath::from_parts(roots.witness(position)?, position).ok()
        })
    }

    fn query_roots<T>(
        &self,
        checkpoint_depth: Option<usize>,
        position: Option<Position>,
        query: impl FnOnce(&mut Roots) -> Option<T>,
    ) -> Option<T> {
        let mut roots = self
            .with_conn(|conn| load(conn, checkpoint_depth, position))
            .ok()??;
        let result = query(&mut roots);
        if !roots.fresh.is_empty() {
            let _ = self.with_conn(|conn| publish(conn, &roots.fresh));
        }
        result
    }
}

impl Roots {
    fn known(&self, node: i64, digest: &Digest) -> Option<MerkleHashOrchard> {
        let (stored, root) = self.cached.get(&node)?;
        root.filter(|root| *stored == seal(digest, root))
    }

    fn shard(&self, addr: Address) -> Option<LocatedPrunableTree<MerkleHashOrchard>> {
        let tree = deserialize_tree(&self.shards.get(&(addr.index() as i64))?.1, &mut 0).ok()?;
        LocatedTree::from_parts(addr, tree).ok()
    }

    /// The root of `addr` as of `tip`. The digest is present only if the root
    /// depends on nothing but complete shards, so not on an imported cap.
    fn root(&mut self, addr: Address, cap: &Cap) -> Option<(MerkleHashOrchard, Option<Digest>)> {
        if addr.position_range_start() > self.tip {
            return Some((MerkleHashOrchard::empty_root(addr.level()), None));
        }
        let complete = addr.max_position() <= self.tip;
        if let Some(root) = cap.node_value().filter(|_| complete) {
            return Some((*root, None));
        }
        let (digest, children) = if addr.level() == SHARD_HEIGHT.into() {
            let (digest, _) = self.shards.get(&(addr.index() as i64))?;
            (complete.then_some(*digest), None)
        } else {
            let [(l_addr, l_cap), (r_addr, r_cap)] = children(addr, cap)?;
            let (left, l_digest) = self.root(l_addr, &l_cap)?;
            let (right, r_digest) = self.root(r_addr, &r_cap)?;
            let digest = l_digest.zip(r_digest).map(|(l, r)| digest_pair(&l, &r));
            (digest, Some((left, right)))
        };
        if let Some(root) = digest.and_then(|d| self.known(node(addr), &d)) {
            return Some((root, digest));
        }
        let root = match children {
            Some((left, right)) => MerkleHashOrchard::combine(addr.level() - 1, &left, &right),
            None => self.shard(addr)?.root_hash(self.tip + 1).ok()?,
        };
        if let Some(digest) = digest {
            self.fresh.push((node(addr), digest, root));
        }
        Some((root, digest))
    }

    fn witness(&mut self, position: Position) -> Option<Vec<MerkleHashOrchard>> {
        let shard = self.shard(Address::above_position(SHARD_HEIGHT.into(), position))?;
        let mut path = shard.witness(position, self.tip + 1).ok()?;

        let mut siblings = Vec::new();
        let (mut addr, mut cap) = (root_address(), self.cap.clone());
        while addr.level() > SHARD_HEIGHT.into() {
            let [left, right] = children(addr, &cap)?;
            let (next, sibling) = if position < right.0.position_range_start() {
                (left, right)
            } else {
                (right, left)
            };
            siblings.push(self.root(sibling.0, &sibling.1)?.0);
            (addr, cap) = next;
        }
        path.extend(siblings.into_iter().rev());
        Some(path)
    }
}

fn root_address() -> Address {
    Address::from_parts(DEPTH.into(), 0)
}

fn children(addr: Address, cap: &Cap) -> Option<[(Address, Cap); 2]> {
    let (l_addr, r_addr) = addr.children()?;
    let (left, right) = match &**cap {
        Node::Parent { left, right, .. } => (left.as_ref().clone(), right.as_ref().clone()),
        _ => (Tree::empty(), Tree::empty()),
    };
    Some([(l_addr, left), (r_addr, right)])
}

/// In-order number of a subtree. It does not change when the tree grows, and
/// the subtrees inside shards `0..=n` have the numbers `0..=2n`.
fn node(addr: Address) -> i64 {
    (((2 * addr.index() + 1) << (u8::from(addr.level()) - SHARD_HEIGHT)) - 1) as i64
}

fn digest(data: &[u8]) -> Digest {
    blake3::keyed_hash(DIGEST_KEY, data).into()
}

/// What the cache stores beside a root, so that a changed root is noticed too.
fn seal(shards: &Digest, root: &MerkleHashOrchard) -> Digest {
    digest_pair(shards, &root.to_bytes())
}

fn digest_pair(left: &[u8; 32], right: &[u8; 32]) -> Digest {
    let mut data = [0; 64];
    data[..32].copy_from_slice(left);
    data[32..].copy_from_slice(right);
    digest(&data)
}

fn load(
    conn: &Connection,
    checkpoint_depth: Option<usize>,
    position: Option<Position>,
) -> Result<Option<Roots>, SqliteShardStoreError> {
    let _snapshot = conn
        .is_autocommit()
        .then(|| Transaction::new_unchecked(conn, TransactionBehavior::Deferred))
        .transpose()?;
    let tip = match checkpoint_depth {
        Some(depth) => sql_get_checkpoint_at_depth(conn, depth)?.and_then(|(_, c)| c.position()),
        None => sql_last_shard(conn)?.and_then(|shard| shard.max_position()),
    };
    let Some(tip) = tip.filter(|tip| position.is_none_or(|p| p <= *tip)) else {
        return Ok(None);
    };
    let shard_index = |p: Position| (u64::from(p) >> SHARD_HEIGHT) as i64;
    let last = shard_index(tip);
    let target = position.map(shard_index);
    let mut roots = Roots {
        tip,
        cap: sql_get_cap(conn)?,
        shards: HashMap::new(),
        cached: read_cache(conn, 2 * last).unwrap_or_default(),
        fresh: Vec::new(),
    };
    let mut stmt = conn.prepare(
        "SELECT shard_index, shard_data FROM commitment_tree_shards WHERE shard_index <= ?1",
    )?;
    let mut rows = stmt.query([last])?;
    while let Some(row) = rows.next()? {
        let index = row.get(0)?;
        let data = row.get_ref(1)?.as_blob().map_err(rusqlite::Error::from)?;
        let digest = digest(data);
        let needed =
            index == last || Some(index) == target || roots.known(2 * index, &digest).is_none();
        let data = if needed { data.to_vec() } else { Vec::new() };
        roots.shards.insert(index, (digest, data));
    }
    Ok(Some(roots))
}

fn read_cache(
    conn: &Connection,
    last_node: i64,
) -> rusqlite::Result<HashMap<i64, (Digest, Option<MerkleHashOrchard>)>> {
    conn.prepare("SELECT node, digest, root FROM commitment_tree_root_cache WHERE node <= ?1")?
        .query_map([last_node], |row| {
            let root = merkle_hash_from_bytes(&row.get(2)?);
            Ok((row.get(0)?, (row.get(1)?, root)))
        })?
        .collect()
}

fn publish(conn: &Connection, fresh: &[(i64, Digest, MerkleHashOrchard)]) -> rusqlite::Result<()> {
    if !conn.is_autocommit() {
        return Ok(());
    }
    // Do not make a query wait for a writer. Zero can also mean that the wallet
    // installed a busy handler. Setting a timeout would remove it, so the
    // handler stays and decides how long to wait.
    let wait: i32 = conn.query_row("PRAGMA busy_timeout", [], |row| row.get(0))?;
    if wait > 0 {
        conn.busy_timeout(Duration::ZERO)?;
    }
    let result = write_cache(conn, fresh);
    if wait > 0 {
        conn.busy_timeout(Duration::from_millis(wait as u64))?;
    }
    result
}

fn write_cache(
    conn: &Connection,
    fresh: &[(i64, Digest, MerkleHashOrchard)],
) -> rusqlite::Result<()> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    // WITHOUT ROWID keeps the wallet's last_insert_rowid() unchanged.
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS commitment_tree_root_cache (
            node   INTEGER PRIMARY KEY,
            digest BLOB NOT NULL,
            root   BLOB NOT NULL
        ) WITHOUT ROWID",
    )?;
    let mut insert =
        tx.prepare("INSERT OR REPLACE INTO commitment_tree_root_cache VALUES (?1, ?2, ?3)")?;
    for (node, digest, root) in fresh {
        insert.execute((node, seal(digest, root), root.to_bytes()))?;
    }
    drop(insert);
    tx.commit()
}
