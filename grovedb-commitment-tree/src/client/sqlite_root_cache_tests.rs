//! Compares cached queries with a plain `ShardTree` on the same database. That
//! tree never reads the cache, and issues the same statements as wallets built
//! before the cache existed.

use std::{
    collections::BTreeMap,
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use incrementalmerkletree::{frontier::Frontier, Address, Hashable, Marking, Position, Retention};
use orchard::tree::{Anchor, MerkleHashOrchard, MerklePath};
use rand::{rngs::StdRng, RngExt, SeedableRng};
use rusqlite::{
    hooks::{AuthAction, AuthContext, Authorization},
    Connection, OpenFlags,
};
use shardtree::{store::ShardStore, ShardTree, Tree};

use super::{ClientPersistentCommitmentTree, SqliteShardStore, SHARD_HEIGHT};
use crate::{commitment_frontier::merkle_hash_from_bytes, test_utils::test_leaf};

struct Wallet {
    conn: Arc<Mutex<Connection>>,
    tree: ClientPersistentCommitmentTree,
    plain: ShardTree<SqliteShardStore, 32, SHARD_HEIGHT>,
}

impl Wallet {
    fn open(conn: Connection, max_checkpoints: usize) -> Self {
        let conn = Arc::new(Mutex::new(conn));
        let store = SqliteShardStore::new_shared(conn.clone()).unwrap();
        Self {
            tree: ClientPersistentCommitmentTree::open_on_shared_connection(
                conn.clone(),
                max_checkpoints,
            )
            .unwrap(),
            plain: ShardTree::new(store, max_checkpoints),
            conn,
        }
    }

    fn in_memory(max_checkpoints: usize) -> Self {
        Self::open(Connection::open_in_memory().unwrap(), max_checkpoints)
    }

    fn append(&mut self, leaves: impl IntoIterator<Item = u64>) {
        for i in leaves {
            self.tree.append(test_leaf(i), Retention::Marked).unwrap();
        }
    }

    fn sql(&self, sql: &str) {
        self.conn.lock().unwrap().execute_batch(sql).unwrap();
    }

    fn rows(&self, sql: &str) -> BTreeMap<i64, Vec<u8>> {
        let conn = self.conn.lock().unwrap();
        let Ok(mut stmt) = conn.prepare(sql) else {
            return BTreeMap::new();
        };
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)));
        rows.unwrap().map(Result::unwrap).collect()
    }

    fn cache(&self) -> BTreeMap<i64, Vec<u8>> {
        self.rows("SELECT node, CAST(digest || root AS BLOB) FROM commitment_tree_root_cache")
    }

    fn shards(&self) -> BTreeMap<i64, Vec<u8>> {
        self.rows("SELECT shard_index, shard_data FROM commitment_tree_shards")
    }

    /// Asks the cache directly, so that a fallback to `ShardTree` is a failure.
    fn check(&self) {
        let store = self.plain.store();
        for depth in 0..store.checkpoint_count().unwrap() {
            let Some(tip) = self.plain.max_leaf_position(Some(depth)).unwrap() else {
                continue;
            };
            let tip = u64::from(tip);
            for position in [0, tip / 2, tip, tip + 1].map(Position::from) {
                let expected = self.plain.witness_at_checkpoint_depth(position, depth);
                assert_eq!(
                    store.cached_witness(position, depth),
                    expected.ok().flatten(),
                    "{position:?} at depth {depth}"
                );
            }
        }
        let expected = self.plain.root_at_checkpoint_depth(None).unwrap().unwrap();
        assert_eq!(store.cached_root(), Some(expected));
        assert_eq!(self.tree.anchor().unwrap(), expected.into());
    }

    fn check_not_cached(&self) {
        let store = self.plain.store();
        assert_eq!(store.cached_root(), None);
        assert_eq!(store.cached_witness(Position::from(0), 0), None);
        let expected = self.plain.root_at_checkpoint_depth(None).unwrap().unwrap();
        assert_eq!(self.tree.anchor().unwrap(), expected.into());
        let tip = self.plain.max_leaf_position(Some(0)).unwrap().unwrap();
        for position in [Position::from(0), tip] {
            let expected = self.plain.witness_at_checkpoint_depth(position, 0);
            let path = self.tree.witness(position, 0);
            assert_eq!(
                path.ok().flatten().map(|p| p.auth_path()),
                expected
                    .ok()
                    .flatten()
                    .map(|p| MerklePath::from(p).auth_path())
            );
        }
    }
}

fn changed(before: &BTreeMap<i64, Vec<u8>>, after: &BTreeMap<i64, Vec<u8>>) -> Vec<i64> {
    let differs = |(k, v): &(&i64, &Vec<u8>)| before.get(k) != Some(v);
    after.iter().filter(differs).map(|(k, _)| *k).collect()
}

const RESET: &str = "DELETE FROM commitment_tree_checkpoint_marks_removed;
    DELETE FROM commitment_tree_checkpoints;
    DELETE FROM commitment_tree_shards;";

#[test]
fn replaced_shards_are_hashed_again() {
    for (sql, rewind) in [
        ("", true),
        (RESET, false),
        (
            "DROP TABLE commitment_tree_shards; DELETE FROM commitment_tree_checkpoints;",
            false,
        ),
        (
            "CREATE TABLE copy (shard_index INTEGER PRIMARY KEY, shard_data BLOB NOT NULL);
             INSERT INTO copy SELECT * FROM commitment_tree_shards;
             DROP TABLE commitment_tree_shards;
             ALTER TABLE copy RENAME TO commitment_tree_shards;",
            true,
        ),
    ] {
        let mut wallet = Wallet::in_memory(10);
        wallet.append(0..41);
        wallet.tree.checkpoint(1).unwrap();
        wallet.append(41..64);
        wallet.check();
        wallet.sql(sql);
        if rewind {
            assert!(wallet.plain.truncate_to_checkpoint(&1).unwrap());
        }
        let conn = wallet.conn.clone();
        wallet.tree = ClientPersistentCommitmentTree::open_on_shared_connection(conn, 10).unwrap();
        wallet.append(1000..1070);
        wallet.tree.checkpoint(2).unwrap();
        wallet.check();
        wallet.check();
    }
}

#[test]
fn one_changed_byte_in_an_old_shard_is_noticed() {
    let mut wallet = Wallet::in_memory(10);
    wallet.append(0..128);
    wallet.tree.checkpoint(1).unwrap();
    let before = wallet.tree.anchor().unwrap();
    let mut data = wallet.shards().remove(&2).unwrap();
    // Four parents of two bytes each, one tag, then the hash of the first leaf.
    data[9] ^= 1;
    wallet
        .conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE commitment_tree_shards SET shard_data = ?1 WHERE shard_index = 2",
            [data],
        )
        .unwrap();
    wallet.check();
    assert_ne!(wallet.tree.anchor().unwrap(), before);
}

#[test]
fn damaged_cache_rows_are_replaced() {
    let mut wallet = Wallet::in_memory(10);
    wallet.append(0..70);
    wallet.tree.checkpoint(1).unwrap();
    wallet.check();
    let good = wallet.cache();
    // Shards 0 to 3, two pairs and one group of four.
    assert_eq!(
        good.keys().copied().collect::<Vec<_>>(),
        [0, 1, 2, 3, 4, 5, 6]
    );
    for sql in [
        "UPDATE commitment_tree_root_cache SET root = zeroblob(3)",
        "UPDATE commitment_tree_root_cache SET root = CAST(printf('%032d', 0) AS BLOB) || 'x'",
        "UPDATE commitment_tree_root_cache SET root = unhex(printf('%.64c', 'f'))",
        "UPDATE commitment_tree_root_cache SET digest = zeroblob(32)",
        "UPDATE commitment_tree_root_cache SET root =
            (SELECT root FROM commitment_tree_root_cache WHERE node = 2) WHERE node = 0",
        "UPDATE commitment_tree_root_cache SET root = zeroblob(32) WHERE node = 3",
        "DELETE FROM commitment_tree_root_cache WHERE node > 0",
        "DROP TABLE commitment_tree_root_cache",
    ] {
        wallet.sql(sql);
        wallet.check();
        assert_eq!(wallet.cache(), good, "{sql}");
    }

    // Shard 4 is not complete, so no query replaces this row.
    wallet.sql("INSERT INTO commitment_tree_root_cache VALUES (8, zeroblob(3), zeroblob(3))");
    let changes = || wallet.conn.lock().unwrap().total_changes();
    let before = changes();
    wallet.check();
    assert_eq!(changes(), before, "one damaged row hid the others");
}

#[test]
fn sync_past_100_checkpoints_hashes_only_changed_shards() {
    let mut wallet = Wallet::in_memory(100);
    let sync = |wallet: &mut Wallet, id: u32| {
        wallet.append(u64::from(id) * 5..u64::from(id) * 5 + 5);
        wallet.tree.checkpoint(id).unwrap();
    };
    for id in 0..103 {
        sync(&mut wallet, id);
    }
    wallet.tree.anchor().unwrap();
    let (cache, shards) = (wallet.cache(), wallet.shards());
    for id in 103..106 {
        sync(&mut wallet, id);
    }
    // A query writes one row for every root it had to compute.
    let computed = || {
        let changes = || wallet.conn.lock().unwrap().total_changes();
        let before = changes();
        wallet.tree.anchor().unwrap();
        (changes() - before) as usize
    };
    let first = computed();
    assert_eq!(computed(), 0);

    let complete = (106 * 5) >> SHARD_HEIGHT;
    let mut rewritten = changed(&shards, &wallet.shards());
    rewritten.retain(|shard| *shard < complete);
    assert!(rewritten[0] < 2, "pruning must rewrite an old shard");
    assert!(rewritten.len() < 5);
    let hashed = changed(&cache, &wallet.cache());
    let hashed_shards: Vec<_> = hashed
        .iter()
        .filter(|n| *n % 2 == 0)
        .map(|n| n / 2)
        .collect();
    assert_eq!(hashed_shards, rewritten);
    assert_eq!(hashed.len(), first);
    assert!(hashed.len() <= rewritten.len() * 6);
    let expected = wallet.plain.root_at_checkpoint_depth(None).unwrap();
    assert_eq!(wallet.plain.store().cached_root(), expected);
}

#[test]
fn an_imported_cap_is_left_to_the_uncached_tree() {
    let mut wallet = Wallet::in_memory(10);
    let mut frontier = Frontier::<MerkleHashOrchard, 32>::empty();
    for i in 0..96 {
        frontier.append(MerkleHashOrchard::from_bytes(&test_leaf(i)).unwrap());
    }
    let checkpoint = Retention::Checkpoint {
        id: 1,
        marking: Marking::None,
    };
    wallet.plain.insert_frontier(frontier, checkpoint).unwrap();
    let cap = wallet.plain.store().get_cap().unwrap();
    assert!(!cap.is_empty());
    wallet.append(96..150);
    wallet.tree.checkpoint(2).unwrap();
    wallet.check_not_cached();
    assert!(wallet.cache().is_empty());
    assert_eq!(wallet.plain.store().get_cap().unwrap(), cap);
    assert!(wallet.plain.truncate_to_checkpoint(&1).unwrap());
    wallet.check_not_cached();

    // The same after the shards have cached roots.
    let mut wallet = Wallet::in_memory(10);
    wallet.append(0..96);
    wallet.tree.checkpoint(1).unwrap();
    wallet.check();
    wallet.plain.store_mut().put_cap(cap).unwrap();
    wallet.check_not_cached();
    wallet.plain.store_mut().put_cap(Tree::empty()).unwrap();
    wallet.check();
}

#[test]
fn checkpoints_inside_and_on_the_edge_of_a_shard() {
    let mut wallet = Wallet::in_memory(20);
    for i in 0..130 {
        wallet.append([i]);
        if [0, 14, 15, 16, 31, 32, 46, 47, 63, 64, 100].contains(&i) {
            wallet.tree.checkpoint(i as u32).unwrap();
        }
    }
    let shallow = |position: u64, depth| {
        let path = wallet.tree.witness(Position::from(position), depth);
        path.unwrap().unwrap();
        wallet.cache().into_keys().last()
    };
    assert_eq!(shallow(0, 10), None);
    assert_eq!(shallow(0, 7), Some(0));
    // The checkpoint after leaf 47 covers shards 0 to 2, and not the later ones.
    assert_eq!(shallow(0, 3), Some(4));
    wallet.check();
    assert_eq!(wallet.cache().into_keys().last(), Some(14));
}

fn file(path: &Path) -> Connection {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch("PRAGMA journal_mode = WAL").unwrap();
    conn
}

#[test]
fn failed_cache_writes_do_not_fail_or_delay_queries() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wallet.db");
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch("PRAGMA page_size = 512").unwrap();
    let mut wallet = Wallet::open(conn, 10);
    wallet.append(0..150);
    wallet.tree.checkpoint(1).unwrap();
    let query = |wallet: &Wallet| {
        wallet.check();
        assert!(wallet.conn.lock().unwrap().is_autocommit());
        assert!(wallet.cache().is_empty());
    };

    let read_only = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY);
    query(&Wallet::open(read_only.unwrap(), 10));

    let hour = Duration::from_secs(3600);
    wallet.conn.lock().unwrap().busy_timeout(hour).unwrap();
    let other = Connection::open(&path).unwrap();
    for lock in [
        "BEGIN IMMEDIATE",
        "BEGIN; SELECT * FROM commitment_tree_cap",
    ] {
        other.execute_batch(lock).unwrap();
        let start = Instant::now();
        query(&wallet);
        assert!(start.elapsed() < hour);
        other.execute_batch("ROLLBACK").unwrap();
    }
    let timeout = |conn: &Connection| {
        conn.query_row("PRAGMA busy_timeout", [], |row| row.get::<_, u32>(0))
            .unwrap()
    };
    assert_eq!(timeout(&wallet.conn.lock().unwrap()), 3_600_000);

    // A busy handler belongs to the wallet and has to survive the query.
    let calls = Arc::new(Mutex::new(0));
    let counter = calls.clone();
    let handler = move |_| {
        *counter.lock().unwrap() += 1;
        false
    };
    let set_handler = |handler| wallet.conn.lock().unwrap().busy_handler(handler).unwrap();
    set_handler(Some(handler));
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    query(&wallet);
    let during_query = *calls.lock().unwrap();
    let begin = wallet.conn.lock().unwrap().execute_batch("BEGIN IMMEDIATE");
    assert!(begin.is_err());
    assert_eq!(*calls.lock().unwrap(), during_query + 1);
    other.execute_batch("ROLLBACK").unwrap();

    let limit = |pages: u32| {
        let conn = wallet.conn.lock().unwrap();
        conn.pragma_update(None, "max_page_count", pages).unwrap();
    };
    wallet.sql("VACUUM");
    let pages = other.query_row("PRAGMA page_count", [], |row| row.get(0));
    limit(pages.unwrap());
    query(&wallet);
    limit(100_000);
    wallet.check();
    assert!(!wallet.cache().is_empty());
}

#[test]
fn queries_do_not_write_inside_a_wallet_transaction() {
    let mut wallet = Wallet::in_memory(10);
    wallet.append(0..31);
    wallet.sql("CREATE TABLE notes (id INTEGER PRIMARY KEY); BEGIN");
    wallet.append(31..40);
    wallet.tree.checkpoint(1).unwrap();
    let changes = || wallet.conn.lock().unwrap().total_changes();
    let before = changes();
    wallet.check();
    assert_eq!(changes(), before);
    assert!(wallet.cache().is_empty());
    wallet.sql("ROLLBACK");

    wallet.append(1000..1009);
    wallet.sql("INSERT INTO notes VALUES (77)");
    wallet.check();
    assert!(!wallet.cache().is_empty());
    assert_eq!(wallet.conn.lock().unwrap().last_insert_rowid(), 77);
}

#[test]
fn a_query_reads_one_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wallet.db");
    let mut wallet = Wallet::open(file(&path), 10);
    wallet.append(0..40);
    wallet.tree.checkpoint(1).unwrap();
    wallet.append(40..64);
    let expected = wallet.plain.root_at_checkpoint_depth(None).unwrap();

    // Another connection rewinds and grows the tree after the tip was read.
    let other = Mutex::new(Some(Wallet::open(file(&path), 10)));
    let interfere = move |ctx: AuthContext<'_>| {
        let reads_cap = matches!(
            ctx.action,
            AuthAction::Read {
                table_name: "commitment_tree_cap",
                ..
            }
        );
        if let Some(mut other) = reads_cap.then(|| other.lock().unwrap().take()).flatten() {
            other.plain.truncate_to_checkpoint(&1).unwrap();
            other.append(1000..1050);
        }
        Authorization::Allow
    };
    wallet
        .conn
        .lock()
        .unwrap()
        .authorizer(Some(interfere))
        .unwrap();
    assert_eq!(wallet.plain.store().cached_root(), expected);
    assert_ne!(
        wallet.plain.root_at_checkpoint_depth(None).unwrap(),
        expected
    );
    wallet.check();
}

#[test]
fn random_histories_match_the_uncached_tree() {
    let mut rng = StdRng::seed_from_u64(5891);
    for max_checkpoints in [1, 3, 8] {
        let mut wallet = Wallet::in_memory(max_checkpoints);
        let mut leaf = 0;
        for id in 0..40 {
            for _ in 0..rng.random_range(1..24) {
                leaf += 1;
                let retention = match rng.random_range(0..4) {
                    0 => Retention::Ephemeral,
                    1 => Retention::Reference,
                    _ => Retention::Marked,
                };
                wallet.tree.append(test_leaf(leaf), retention).unwrap();
            }
            wallet.tree.checkpoint(id).unwrap();
            match rng.random_range(0..5) {
                0 => {
                    let depth = rng.random_range(0..max_checkpoints);
                    wallet.plain.truncate_to_checkpoint_depth(depth).unwrap();
                }
                1 => {
                    let tip = wallet.plain.max_leaf_position(None).unwrap().unwrap();
                    let position = rng.random_range(0..=u64::from(tip)).into();
                    wallet.plain.remove_mark(position, None).unwrap();
                }
                _ => {}
            }
            if rng.random_bool(0.7) {
                wallet.check();
            }
        }
    }
}

#[test]
fn thread_budgets_match_single_threaded_results_and_cache_rows() {
    let budgets = [1, 2, 3, 16];
    let sizes = [
        15, 16, 17, 31, 32, 33, 63, 64, 65, 100, 127, 128, 129, 255, 256, 257, 295,
    ];
    for n in sizes {
        let mut wallet = Wallet::in_memory(10);
        wallet.append(0..n);
        wallet.tree.checkpoint(1).unwrap();

        let store = wallet.plain.store();
        let tip = n - 1;
        let expected_root = wallet
            .plain
            .root_at_checkpoint_depth(None)
            .unwrap()
            .unwrap();
        let expected_anchor = Anchor::from(expected_root);
        let positions = [0, tip / 2, tip].map(Position::from);
        let expected_witnesses: Vec<_> = positions
            .into_iter()
            .map(|p| (p, wallet.plain.witness_at_checkpoint_depth(p, 0).unwrap()))
            .collect();

        let mut baseline_root_cache = None;
        let mut baseline_witness_cache = None;
        for budget in budgets {
            wallet.sql("DROP TABLE IF EXISTS commitment_tree_root_cache");
            let root = store.cached_root_with_threads(budget).unwrap();
            assert_eq!(
                root, expected_root,
                "root mismatch at n={n}, budget={budget}"
            );
            assert_eq!(Anchor::from(root), expected_anchor);
            let root_cache = wallet.cache();
            match &baseline_root_cache {
                None => baseline_root_cache = Some(root_cache),
                Some(expected) => assert_eq!(
                    &root_cache, expected,
                    "root cache rows differ at n={n}, budget={budget}"
                ),
            }

            wallet.sql("DROP TABLE IF EXISTS commitment_tree_root_cache");
            for (pos, expected_w) in &expected_witnesses {
                let got = store.cached_witness_with_threads(*pos, 0, budget);
                assert_eq!(
                    &got, expected_w,
                    "witness mismatch at n={n}, pos={pos:?}, budget={budget}"
                );
            }
            let witness_cache = wallet.cache();
            match &baseline_witness_cache {
                None => baseline_witness_cache = Some(witness_cache),
                Some(expected) => assert_eq!(
                    &witness_cache, expected,
                    "witness cache rows differ at n={n}, budget={budget}"
                ),
            }
        }
        assert_eq!(wallet.tree.anchor().unwrap(), expected_anchor);
    }

    // Partial warm cache: 256 warm notes followed by 30 new notes.
    let mut wallet = Wallet::in_memory(10);
    wallet.append(0..256);
    wallet.tree.checkpoint(1).unwrap();
    wallet.tree.anchor().unwrap();
    let warm_cache = wallet.cache();
    wallet.append(256..286);
    wallet.tree.checkpoint(2).unwrap();
    let expected_root = wallet
        .plain
        .root_at_checkpoint_depth(None)
        .unwrap()
        .unwrap();
    let expected_witness = wallet
        .plain
        .witness_at_checkpoint_depth(Position::from(200), 0)
        .unwrap();
    let mut baseline_cache = None;
    for budget in budgets {
        wallet.sql("DELETE FROM commitment_tree_root_cache");
        {
            let conn = wallet.conn.lock().unwrap();
            let mut ins = conn
                .prepare("INSERT INTO commitment_tree_root_cache VALUES (?1, ?2, ?3)")
                .unwrap();
            for (&node, blob) in &warm_cache {
                ins.execute((node, &blob[..32], &blob[32..])).unwrap();
            }
        }
        let store = wallet.plain.store();
        assert_eq!(
            store.cached_witness_with_threads(Position::from(200), 0, budget),
            expected_witness
        );
        assert_eq!(store.cached_root_with_threads(budget), Some(expected_root));
        let rows = wallet.cache();
        match &baseline_cache {
            None => baseline_cache = Some(rows),
            Some(expected) => {
                assert_eq!(&rows, expected, "partial cache mismatch at budget={budget}")
            }
        }
    }
}

#[test]
fn missing_and_damaged_shards_fall_back_across_thread_budgets() {
    let budgets = [1, 2, 3, 16];
    let mut wallet = Wallet::in_memory(10);
    wallet.append(0..130);
    wallet.tree.checkpoint(1).unwrap();
    let original = wallet.shards();

    let assert_fallback = |wallet: &Wallet, label: &str| {
        let store = wallet.plain.store();
        for budget in budgets {
            assert_eq!(
                store.cached_root_with_threads(budget),
                None,
                "{label} root at budget={budget}"
            );
            assert_eq!(
                store.cached_witness_with_threads(Position::from(0), 0, budget),
                None,
                "{label} witness at budget={budget}"
            );
            assert!(
                wallet.cache().is_empty(),
                "{label} cache at budget={budget}"
            );
        }
    };

    // Missing complete shard.
    wallet.sql("DELETE FROM commitment_tree_shards WHERE shard_index = 2");
    assert_fallback(&wallet, "missing shard");
    wallet
        .conn
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO commitment_tree_shards VALUES (2, ?1)",
            [&original[&2]],
        )
        .unwrap();

    // Corrupt serialization bytes in a complete shard.
    wallet.sql("UPDATE commitment_tree_shards SET shard_data = zeroblob(3) WHERE shard_index = 5");
    assert_fallback(&wallet, "corrupt bytes");
    wallet
        .conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE commitment_tree_shards SET shard_data = ?1 WHERE shard_index = 5",
            [&original[&5]],
        )
        .unwrap();

    // Valid empty shard tree replacing a complete shard (fails root_hash in worker).
    wallet.sql("UPDATE commitment_tree_shards SET shard_data = X'00' WHERE shard_index = 3");
    assert_fallback(&wallet, "empty shard");
}

#[test]
fn whole_and_pruned_shards_hashed_together_match_shardtree() {
    let mut wallet = Wallet::in_memory(10);
    for i in 0..36 * 16 + 5 {
        // Shards 3, 10, 11 and 20 lose all leaves, and shard 5 its right half.
        let retention = match i / 16 {
            3 | 10 | 11 | 20 => Retention::Ephemeral,
            5 if i % 16 >= 8 => Retention::Ephemeral,
            _ => Retention::Marked,
        };
        wallet.tree.append(test_leaf(i), retention).unwrap();
    }
    wallet.tree.checkpoint(1).unwrap();
    wallet.check();

    let rows = wallet.rows("SELECT node, root FROM commitment_tree_root_cache");
    let mut checked = 0;
    for level in SHARD_HEIGHT..10 {
        for index in 0..36u64 >> (level - SHARD_HEIGHT) {
            let addr = Address::from_parts(level.into(), index);
            let node = (((2 * index + 1) << (level - SHARD_HEIGHT)) - 1) as i64;
            let expected = wallet.plain.root(addr, addr.position_range_end()).unwrap();
            assert_eq!(rows[&node], expected.to_bytes(), "{addr:?}");
            checked += 1;
        }
    }
    assert_eq!(checked, rows.len());
}

/// Hashes every leaf with `orchard`, without any tree code.
fn root_of(leaves: u64) -> MerkleHashOrchard {
    let leaf = |i| merkle_hash_from_bytes(&test_leaf(i)).unwrap();
    let hashes = (0..leaves).map(leaf).collect::<Vec<_>>();
    let up = |hashes: Vec<_>, level: u8| {
        let empty = MerkleHashOrchard::empty_root(level.into());
        let combine = |pair: &[_]| {
            let right = pair.get(1).unwrap_or(&empty);
            MerkleHashOrchard::combine(level.into(), &pair[0], right)
        };
        hashes.chunks(2).map(combine).collect()
    };
    (0..32).fold(hashes, up)[0]
}

#[test]
fn notes_in_a_partial_last_shard_count() {
    for leaves in [1, 16, 17, 31, 33, 145, 160, 161] {
        let mut wallet = Wallet::in_memory(10);
        wallet.append(0..leaves);
        wallet.tree.checkpoint(1).unwrap();
        let root = wallet.plain.store().cached_root();
        assert_eq!(root, Some(root_of(leaves)), "{leaves} notes");
        wallet.check();
    }
}

#[test]
fn queries_do_not_call_the_rollback_hook() {
    let mut wallet = Wallet::in_memory(10);
    wallet.append(0..40);
    wallet.tree.checkpoint(1).unwrap();
    let rollbacks = Arc::new(AtomicUsize::new(0));
    let count = rollbacks.clone();
    let hook = move || {
        count.fetch_add(1, Ordering::Relaxed);
    };
    wallet
        .conn
        .lock()
        .unwrap()
        .rollback_hook(Some(hook))
        .unwrap();
    wallet.check();
    assert!(!wallet.cache().is_empty());
    assert_eq!(rollbacks.load(Ordering::Relaxed), 0);

    // The cache table does not fit.
    wallet.sql("DROP TABLE commitment_tree_root_cache; VACUUM");
    let pages: i64 = {
        let conn = wallet.conn.lock().unwrap();
        conn.query_row("PRAGMA page_count", [], |row| row.get(0))
            .unwrap()
    };
    wallet.sql(&format!("PRAGMA max_page_count = {pages}"));
    wallet.check();
    assert!(wallet.cache().is_empty());
    assert_eq!(rollbacks.load(Ordering::Relaxed), 0);

    // A shard cannot be read.
    wallet.sql("UPDATE commitment_tree_shards SET shard_data = x'ff' WHERE shard_index = 1");
    assert_eq!(wallet.plain.store().cached_root(), None);
    assert!(wallet.conn.lock().unwrap().is_autocommit());
    assert_eq!(rollbacks.load(Ordering::Relaxed), 0);
}

#[test]
fn a_negative_shard_number_is_left_to_the_uncached_tree() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE commitment_tree_shards (
            shard_index INTEGER PRIMARY KEY, shard_data BLOB NOT NULL)",
    )
    .unwrap();
    let mut wallet = Wallet::open(conn, 10);
    wallet.append(0..40);
    wallet.tree.checkpoint(1).unwrap();
    wallet.sql("INSERT INTO commitment_tree_shards SELECT -1, shard_data FROM commitment_tree_shards WHERE shard_index = 0");
    wallet.check_not_cached();
}
