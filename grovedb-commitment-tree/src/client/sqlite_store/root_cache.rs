//! Cached roots of complete shards and of the complete subtrees above them.
//!
//! Every root is stored with a digest of itself and of the shard bytes below it,
//! and is used only while both still have that digest. Nothing has to invalidate
//! the cache, whichever program changes the shards. A query that cannot be answered
//! here returns `None`, and the caller asks the `ShardTree` on the database. That
//! includes every query while `commitment_tree_cap` holds an imported root.

use std::{
    collections::HashMap, fmt::Debug, num::NonZeroUsize, panic::resume_unwind, sync::Arc,
    thread::Builder, time::Duration,
};

use incrementalmerkletree::{Address, MerklePath, Position};
use orchard::{tree::MerkleHashOrchard, NOTE_COMMITMENT_TREE_DEPTH};
use rusqlite::{Connection, DropBehavior, Transaction, TransactionBehavior};
use shardtree::{
    store::{memory::MemoryShardStore, Checkpoint, ShardStore},
    Node, PrunableTree, RetentionFlags, ShardTree, Tree,
};

use super::{
    sql_helpers::{parse_shard, sql_get_cap, sql_get_checkpoint_at_depth, sql_last_shard},
    SqliteShardStore, SqliteShardStoreError, SHARD_HEIGHT,
};
use crate::{client::hash_batch::combine_pairs, commitment_frontier::merkle_hash_from_bytes};

/// Fewer shards are hashed one by one.
const MIN_COLD_SHARDS: usize = 8;

const DEPTH: u8 = NOTE_COMMITMENT_TREE_DEPTH as u8;

/// Change the version when the shard encoding or the tree hash changes.
const DIGEST_KEY: &[u8; 32] = b"grovedb/commitment-tree/roots/v1";

/// Debug builds check every answer in trees of up to this many notes.
#[cfg(debug_assertions)]
const MAX_CHECKED_NOTES: u64 = 2048;

type Cap = PrunableTree<MerkleHashOrchard>;
type CapNode = (Cap, Option<Digest>);
type Digest = [u8; 32];
type FreshRoot = (i64, Digest, MerkleHashOrchard);
type MemoryStore = MemoryShardStore<MerkleHashOrchard, u32>;
type MemoryTree = ShardTree<MemoryStore, DEPTH, SHARD_HEIGHT>;

struct Roots {
    tip: Position,
    /// Whether this is committed state. Roots of a wallet's open transaction
    /// are not saved, even if it has ended when they are known.
    committed: bool,
    /// One checkpoint at `tip`, and the shards whose root is not cached or that
    /// the query looks inside.
    store: MemoryStore,
    digests: HashMap<i64, Digest>,
    cached: HashMap<i64, (Digest, Option<MerkleHashOrchard>)>,
    /// Complete shards whose root is not cached, in order.
    cold: Vec<u64>,
    /// Roots of subtrees hashed by `hash_whole_shards`.
    hashed: HashMap<i64, MerkleHashOrchard>,
    /// The same snapshot with every shard and without cached roots.
    #[cfg(debug_assertions)]
    uncached: MemoryStore,
}

impl SqliteShardStore {
    pub(crate) fn cached_root(&self) -> Option<MerkleHashOrchard> {
        self.query_roots(None, None, threads(), |tree| {
            tree.root_at_checkpoint_depth(Some(0)).ok()?
        })
    }

    pub(crate) fn cached_witness(
        &self,
        position: Position,
        checkpoint_depth: usize,
    ) -> Option<MerklePath<MerkleHashOrchard, DEPTH>> {
        self.query_roots(Some(checkpoint_depth), Some(position), threads(), |tree| {
            tree.witness_at_checkpoint_depth(position, 0).ok()?
        })
    }

    #[cfg(test)]
    pub(crate) fn cached_root_with_threads(&self, threads: usize) -> Option<MerkleHashOrchard> {
        self.query_roots(None, None, threads, |tree| {
            tree.root_at_checkpoint_depth(Some(0)).ok()?
        })
    }

    #[cfg(test)]
    pub(crate) fn cached_witness_with_threads(
        &self,
        position: Position,
        checkpoint_depth: usize,
        threads: usize,
    ) -> Option<MerklePath<MerkleHashOrchard, DEPTH>> {
        self.query_roots(Some(checkpoint_depth), Some(position), threads, |tree| {
            tree.witness_at_checkpoint_depth(position, 0).ok()?
        })
    }

    fn query_roots<T: PartialEq + Debug>(
        &self,
        checkpoint_depth: Option<usize>,
        position: Option<Position>,
        threads: usize,
        query: impl Fn(&MemoryTree) -> Option<T>,
    ) -> Option<T> {
        let mut roots = self
            .with_conn(|conn| load(conn, checkpoint_depth, position))
            .ok()??;
        roots.hash_whole_shards(threads);
        let budget = threads.min(roots.cold.len()).max(1);
        let mut fresh = Vec::new();
        let (cap, _) = roots.cap(Address::from_parts(DEPTH.into(), 0), budget, &mut fresh)?;
        let Ok(()) = roots.store.put_cap(cap);
        let result = query(&ShardTree::new(roots.store, 1));
        #[cfg(debug_assertions)]
        if result.is_some() && u64::from(roots.tip) < MAX_CHECKED_NOTES {
            let uncached = query(&ShardTree::new(roots.uncached, 1));
            assert_eq!(result, uncached, "cached roots changed the answer");
        }
        if roots.committed && !fresh.is_empty() {
            let _ = self.with_conn(|conn| publish(conn, &fresh));
        }
        result
    }
}

impl Roots {
    /// Hashes the cold shards that still have all their leaves, and the subtrees
    /// made only of those, many at a time.
    fn hash_whole_shards(&mut self, threads: usize) {
        if self.cold.len() < MIN_COLD_SHARDS {
            return;
        }
        let mut indices = Vec::new();
        let mut hashes = Vec::new();
        self.cold.retain(|&i| {
            let addr = Address::from_parts(SHARD_HEIGHT.into(), i);
            let Ok(shard) = self.store.get_shard(addr);
            let start = hashes.len();
            let whole = shard.is_some_and(|s| push_leaves(s.root(), SHARD_HEIGHT, &mut hashes));
            if whole {
                indices.push(i);
            } else {
                hashes.truncate(start);
            }
            !whole
        });
        for level in 0..SHARD_HEIGHT {
            hashes = combine_pairs(level.into(), hashes.as_chunks().0, threads);
        }
        let mut nodes: Vec<_> = indices.into_iter().zip(hashes).collect();
        for level in SHARD_HEIGHT..DEPTH {
            let level = level.into();
            self.hashed.extend(
                nodes
                    .iter()
                    .map(|&(i, h)| (node(Address::from_parts(level, i)), h)),
            );
            let siblings = |w: &&[(u64, _)]| w[0].0 % 2 == 0 && w[0].0 + 1 == w[1].0;
            let (parents, pairs): (Vec<_>, Vec<_>) = nodes
                .windows(2)
                .filter(siblings)
                .map(|w| (w[0].0 / 2, [w[0].1, w[1].1]))
                .unzip();
            if parents.is_empty() {
                break;
            }
            nodes = parents
                .into_iter()
                .zip(combine_pairs(level, &pairs, threads))
                .collect();
        }
    }

    fn known(&self, node: i64, digest: &Digest) -> Option<MerkleHashOrchard> {
        let (stored, root) = self.cached.get(&node)?;
        root.filter(|root| *stored == seal(digest, root))
    }

    /// Shares the threads between two subtrees by the shards left to hash in each.
    /// With zero for either of them, one thread does both.
    fn split(&self, l_addr: Address, r_addr: Address, budget: usize) -> (usize, usize) {
        if budget <= 1 {
            return (0, 0);
        }
        let s = u8::from(l_addr.level()) - SHARD_HEIGHT;
        let lo = self.cold.partition_point(|&i| i < l_addr.index() << s);
        let mid = lo + self.cold[lo..].partition_point(|&i| i < r_addr.index() << s);
        let hi = mid + self.cold[mid..].partition_point(|&i| i < (r_addr.index() + 1) << s);
        let (l, total) = ((mid - lo) as u64, (hi - lo) as u64);
        if total == 0 {
            return (0, 0);
        }
        let left = ((budget as u64 * l + total / 2) / total) as usize;
        (left, budget - left)
    }

    /// The roots of `addr` and of the subtrees below it, down to the shards. A
    /// subtree has a root and a digest if all its shards are complete.
    fn cap(&self, addr: Address, budget: usize, fresh: &mut Vec<FreshRoot>) -> Option<CapNode> {
        let first_shard = Address::above_position(SHARD_HEIGHT.into(), addr.position_range_start());
        if first_shard.max_position() > self.tip {
            return Some((Tree::empty(), None));
        }
        let (digest, tree) = if addr == first_shard {
            let Ok(shard) = self.store.get_shard(addr);
            let digest = self.digests.get(&(addr.index() as i64))?;
            (Some(*digest), shard?.take_root())
        } else {
            let (l_addr, r_addr) = addr.children()?;
            let ((left, l_digest), (right, r_digest)) = match self.split(l_addr, r_addr, budget) {
                (l, r) if l > 0 && r > 0 => {
                    let half = |addr, budget| {
                        let mut fresh = Vec::new();
                        Some((self.cap(addr, budget, &mut fresh)?, fresh))
                    };
                    let (left, right) = std::thread::scope(|s| {
                        let left = Builder::new().spawn_scoped(s, || half(l_addr, l));
                        let right = half(r_addr, r);
                        let left = match left {
                            Ok(left) => left.join().unwrap_or_else(|p| resume_unwind(p)),
                            // The system has no thread left to give.
                            Err(_) => half(l_addr, 1),
                        };
                        (left, right)
                    });
                    let ((left, l_fresh), (right, r_fresh)) = (left?, right?);
                    fresh.extend(l_fresh);
                    fresh.extend(r_fresh);
                    (left, right)
                }
                (l, r) => (
                    self.cap(l_addr, l.max(1), fresh)?,
                    self.cap(r_addr, r.max(1), fresh)?,
                ),
            };
            let digest = l_digest.zip(r_digest).map(|(l, r)| digest_pair(&l, &r));
            (digest, Tree::parent(None, left, right))
        };
        let Some(digest) = digest else {
            return Some((tree, None));
        };
        let root = match self.known(node(addr), &digest) {
            Some(root) => root,
            None => {
                let root = match self.hashed.get(&node(addr)) {
                    Some(root) => *root,
                    None => tree.root_hash(addr, addr.position_range_end()).ok()?,
                };
                fresh.push((node(addr), digest, root));
                root
            }
        };
        let tree = if addr == first_shard {
            Tree::leaf((root, RetentionFlags::EPHEMERAL))
        } else {
            tree.reannotate_root(Some(Arc::new(root)))
        };
        Some((tree, Some(digest)))
    }
}

/// Adds the leaves below `tree` if none was pruned and no hash is stored above them.
fn push_leaves(tree: &Cap, height: u8, leaves: &mut Vec<MerkleHashOrchard>) -> bool {
    match &**tree {
        Node::Leaf { value: (leaf, _) } if height == 0 => {
            leaves.push(*leaf);
            true
        }
        Node::Parent {
            ann: None,
            left,
            right,
        } if height > 0 => {
            push_leaves(left, height - 1, leaves) && push_leaves(right, height - 1, leaves)
        }
        _ => false,
    }
}

fn threads() -> usize {
    std::thread::available_parallelism()
        .map_or(1, NonZeroUsize::get)
        .min(16)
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
    let snapshot = conn
        .is_autocommit()
        .then(|| Transaction::new_unchecked(conn, TransactionBehavior::Deferred))
        .transpose()?;
    let roots = read(conn, checkpoint_depth, position, snapshot.is_some());
    // Dropping it would call the wallet's rollback hook.
    if let Some(snapshot) = snapshot {
        snapshot.commit()?;
    }
    roots
}

fn read(
    conn: &Connection,
    checkpoint_depth: Option<usize>,
    position: Option<Position>,
    committed: bool,
) -> Result<Option<Roots>, SqliteShardStoreError> {
    let tip = match checkpoint_depth {
        Some(depth) => sql_get_checkpoint_at_depth(conn, depth)?.and_then(|(_, c)| c.position()),
        None => sql_last_shard(conn)?.and_then(|shard| shard.max_position()),
    };
    let Some(tip) = tip.filter(|tip| position.is_none_or(|p| p <= *tip)) else {
        return Ok(None);
    };
    if !sql_get_cap(conn)?.is_empty() {
        return Ok(None);
    }
    let shard_index = |p: Position| (u64::from(p) >> SHARD_HEIGHT) as i64;
    let last = shard_index(tip);
    let target = shard_index(position.unwrap_or(tip));
    let mut roots = Roots {
        tip,
        committed,
        store: store_at(tip),
        digests: HashMap::new(),
        cached: read_cache(conn, 2 * last).unwrap_or_default(),
        cold: Vec::new(),
        hashed: HashMap::new(),
        #[cfg(debug_assertions)]
        uncached: store_at(tip),
    };
    let mut stmt = conn.prepare(
        "SELECT shard_index, shard_data FROM commitment_tree_shards WHERE shard_index <= ?1",
    )?;
    let mut rows = stmt.query([last])?;
    while let Some(row) = rows.next()? {
        let index = row.get(0)?;
        // Tables made before the check for it can have negative numbers.
        let Ok(shard) = u64::try_from(index) else {
            return Ok(None);
        };
        let data = row.get_ref(1)?.as_blob().map_err(rusqlite::Error::from)?;
        let digest = digest(data);
        roots.digests.insert(index, digest);
        let addr = Address::from_parts(SHARD_HEIGHT.into(), shard);
        let cold = roots.known(node(addr), &digest).is_none();
        if index == last || index == target || cold {
            let Ok(()) = roots.store.put_shard(parse_shard(addr, data)?);
        }
        if cold && addr.max_position() <= tip {
            roots.cold.push(shard);
        }
        #[cfg(debug_assertions)]
        if u64::from(tip) < MAX_CHECKED_NOTES {
            let Ok(()) = roots.uncached.put_shard(parse_shard(addr, data)?);
        }
    }
    roots.cold.sort_unstable();
    Ok(Some(roots))
}

fn store_at(tip: Position) -> MemoryStore {
    let mut store = MemoryStore::empty();
    let Ok(()) = store.add_checkpoint(0, Checkpoint::at_position(tip));
    store
}

fn read_cache(
    conn: &Connection,
    last_node: i64,
) -> rusqlite::Result<HashMap<i64, (Digest, Option<MerkleHashOrchard>)>> {
    conn.prepare("SELECT node, digest, root FROM commitment_tree_root_cache WHERE node <= ?1")?
        .query_map([last_node], |row| {
            // A damaged row must not hide the others.
            let root = row.get(2).ok().and_then(|r| merkle_hash_from_bytes(&r));
            Ok((row.get(0)?, (row.get(1).unwrap_or_default(), root)))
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
    let mut tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    // After an error, keep the rows written so far. Each is valid on its own,
    // and a rollback would call the wallet's hook.
    tx.set_drop_behavior(DropBehavior::Commit);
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

#[cfg(test)]
mod tests {
    use incrementalmerkletree::{Address, Position};

    use super::*;

    #[test]
    fn split_shares_budget_by_cold_shards_and_skips_warm_cache() {
        let mut roots = Roots {
            tip: Position::from((2048 + 14) * 16 - 1),
            committed: true,
            store: store_at(Position::from(0)),
            digests: HashMap::new(),
            cached: HashMap::new(),
            cold: (0..2048 + 14).collect(),
            hashed: HashMap::new(),
            #[cfg(debug_assertions)]
            uncached: store_at(Position::from(0)),
        };
        let (left, right) = Address::from_parts(16.into(), 0).children().unwrap();
        assert_eq!(roots.split(left, right, 2), (2, 0));
        assert_eq!(roots.split(left, right, 4), (4, 0));
        assert_eq!(roots.split(left, right, 16), (16, 0));
        assert_eq!(roots.split(left, right, 1), (0, 0));

        // 512 left + 50 right splits proportionally, not half each.
        roots.cold = (0..512 + 50).collect();
        let (l10, r10) = Address::from_parts(14.into(), 0).children().unwrap();
        assert_eq!(roots.split(l10, r10, 6), (5, 1));
        assert_eq!(roots.split(l10, r10, 16), (15, 1));

        // Warm cache has no cold shards, so no threads are spawned.
        roots.cold.clear();
        assert_eq!(roots.split(left, right, 16), (0, 0));

        // Real warm SQLite database loads with zero cold shards.
        let conn = Connection::open_in_memory().unwrap();
        let store = SqliteShardStore::new(conn).unwrap();
        let mut tree = ShardTree::<_, DEPTH, SHARD_HEIGHT>::new(store, 10);
        for i in 0..40u64 {
            let leaf = crate::test_utils::test_leaf(i);
            let h = merkle_hash_from_bytes(&leaf).unwrap();
            tree.append(h, incrementalmerkletree::Retention::Marked)
                .unwrap();
        }
        tree.checkpoint(1).unwrap();
        let store = tree.store();
        assert!(store.cached_root().is_some());
        let loaded = store
            .with_conn(|c| load(c, Some(0), Some(Position::from(0))))
            .unwrap()
            .unwrap();
        assert!(loaded.cold.is_empty());
    }
}

#[cfg(test)]
mod rollback_tests {
    use std::sync::Mutex;

    use incrementalmerkletree::Retention;

    use super::*;
    use crate::{test_utils::test_leaf, ClientPersistentCommitmentTree};

    #[test]
    fn a_rollback_during_a_query_leaves_no_cache() {
        let conn = Arc::new(Mutex::new(Connection::open_in_memory().unwrap()));
        let mut tree =
            ClientPersistentCommitmentTree::open_on_shared_connection(conn.clone(), 10).unwrap();
        let sql = |sql: &str| conn.lock().unwrap().execute_batch(sql).unwrap();
        sql("BEGIN");
        for i in 0..40 {
            tree.append(test_leaf(i), Retention::Marked).unwrap();
        }
        let store = SqliteShardStore::new_shared(conn.clone()).unwrap();
        let ended = std::cell::Cell::new(false);
        let root = store.query_roots(None, None, 1, |tree| {
            if !ended.replace(true) {
                sql("ROLLBACK");
            }
            tree.root_at_checkpoint_depth(Some(0)).ok()?
        });
        assert!(root.is_some());
        let conn = conn.lock().unwrap();
        assert!(conn.is_autocommit());
        assert!(
            read_cache(&conn, i64::MAX).is_err(),
            "the table was created"
        );
    }
}
