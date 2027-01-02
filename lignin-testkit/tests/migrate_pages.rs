//! `lignin migrate --trial-page-store`: a RocksDB grove into a store of
//! pages, which no engine opens yet (LigninDB task PERF-12-U8).
//!
//! What a RocksDB grove can hold, by keyspace and by the form of the key,
//! what becomes of it in a store of pages, where the engine looks for
//! it, and the test here that shows it. A prefix is the 32 bytes of a
//! subtree, and the namespace is the one of the pending-drop records
//! (`grovedb_storage::flat::pending_prefix_drops_namespace`).
//!
//! | Keyspace: the key | What becomes of it | Where the engine looks | The test |
//! | --- | --- | --- | --- |
//! | data: the prefix of a subtree that an element leads to, and the key of a node of its Merk | a record of the spine | from the entry of the root Merk's namespace down, through the record of each host (`Spine::base`, `hosted`, `find`) | `a_grove_becomes_a_store_of_pages_under_the_name_of_the_target`, `every_carried_record_lies_where_the_engine_looks_for_it` |
//! | data: such a node whose element is an item, a sum item or an item with a sum, with another value hash than its value's | the source is refused | | `an_item_with_another_value_hash_than_its_values_refuses_the_source_by_its_path` |
//! | data: the prefix of a Merk and the key of a node record that its tree does not link, also of a Merk with no node | a row of the data column, under the generation that the host's record states | the host's record says that the Merk holds such a record, and a miss by key is passed on to Merk; the row lies under the stated generation | `a_record_that_no_tree_links_is_a_row_of_the_data_column`, `every_carried_record_lies_where_the_engine_looks_for_it` |
//! | data: the prefix of a tree that keeps flat records, and the key of one | a row of the data column, under the generation that the host's record states | under that generation | `every_carried_record_lies_where_the_engine_looks_for_it` |
//! | aux, meta: the prefix of a subtree that an element leads to, or of the root Merk, and a key | a row of its column, under the generation of the subtree | under the generation that the host's record states, or the root Merk's entry | `every_carried_record_lies_where_the_engine_looks_for_it` |
//! | roots: the prefix of the root Merk and `r` | a row of the roots column of the root Merk's namespace | there (`Spine::base_root_key`) | `every_carried_record_lies_where_the_engine_looks_for_it` |
//! | roots: any other prefix and `r`, whatever lies under the prefix | a row of the roots column of the namespace, under the prefix and then `r`; the namespace's own under `r` alone | there (`kept_root_key`; `engine.md`, "The root-key record of a subtree") | `every_carried_record_lies_where_the_engine_looks_for_it`; what an open is charged, once the engine opens such a store: `after_a_migration_the_open_of_a_secondary_whose_element_names_no_root_costs_what_on_rocksdb`, ignored |
//! | meta: the prefix of the namespace and the key of a pending-drop record | the source is refused: the store is made with no drop record and no mark | | `a_pending_drop_refuses_the_source_by_name_until_it_is_drained` |
//! | data, aux, meta: a prefix that no element leads to, and a key | left behind, carried as a row of a namespace that no element hosts (a data record as one that no node links), or the source is refused, as the run is told | by the entry of that namespace, which is found by its prefix | `records_that_no_element_leads_to_are_left_refused_or_carried` |
//!
//! Every other record refuses the source for this store as it does for
//! today's, by the survey, and `tests/migrate.rs` shows each: a record
//! that Merk does not decode or encodes otherwise, the node of a keyed
//! child among the flat records of a tree (grove versions 1 to 3), a
//! record of the roots keyspace under another key than `r`, a data or an
//! aux record under the prefix of the namespace, a meta record there
//! that is no pending-drop record, the mark of a restore that did not
//! finish, an aux record of the root under the key of the migrator's
//! journal, and a key that is shorter than a prefix.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Write},
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use grovedb::{
    batch::QualifiedGroveDbOp,
    engine::lignin::{reader::hosts::GroveNames, NO_TREE_TYPE},
    reference_path::ReferencePathType,
    BackwardsReferences, Element, GroveDb, LigninEngine, RocksDbEngine,
};
use grovedb_merk::{
    store::lignin::{
        kept_root_key,
        reader::{walked::fringe, Lower, Record as _, Spine, Stop},
    },
    tree::{kv::ValueDefinedCostType, TreeNode},
};
use grovedb_storage::{
    flat::pending_prefix_drops_namespace, prefix::build_prefix, Storage, StorageContext,
};
use grovedb_version::version::{GroveVersion, GROVE_VERSIONS};
use lignin_format::{
    v2::{
        check_row, flat,
        rows::{Column, NamespaceEntry, Row, Unhosted},
        spine::{
            Heights, HostedMerk, HostedMerks, Hosting, SpineBuilder, SpinePage, Value, ValueKind,
        },
        EntryValue, FlatLeaf, FlatLeafBuilder, Generation, NodePlace, PageKind,
    },
    CommitVersion,
};
use lignin_io::{
    sim::{CrashPoint, SimConfig, SimVfs},
    StdVfs, Vfs,
};
use lignin_store::v2::{
    Error as StoreError, First, Image, Load, Options as StoreOptions, PageNumber, Pages, Place,
    Places, Store,
};
use lignin_testkit::{
    golden::{
        plan,
        run::{Runner, STACK_BYTES},
    },
    maker::{
        feed::feed,
        measure::measure_at,
        run::{base_of, forest_of, gets, value_at},
    },
    workload::Op,
};
use lignin_tools::{
    migrate::{migrate, work_dir, Migration, Unreachable, WORK_DATABASE},
    Outcome, PAGE_FRINGE,
};
use lignin_tree::maker::{check::Walk as PageWalk, mem::MemStore, BulkParams, Placed};
use lignindb::{txn::Subtree, Options};

type Rocks = GroveDb<RocksDbEngine>;

const ROOT: &[&[u8]] = &[];

fn rocks(dir: &Path) -> Rocks {
    Rocks::open_with_engine(dir).expect("a grove on RocksDB")
}

fn root_of(db: &Rocks) -> [u8; 32] {
    let root = db.root_hash(None, GroveVersion::latest());
    root.unwrap().expect("a root hash")
}

fn put(db: &Rocks, path: &[&[u8]], key: &[u8], element: Element) {
    let inserted = db.insert(path, key, element, None, None, GroveVersion::latest());
    inserted.unwrap().expect("an element");
}

/// Fills a grove: trees three deep, of items short and long and of sums,
/// a reference, a tree with one item, a tree with none, a tree of flat
/// records, and aux records.
fn fill(db: &Rocks) {
    let v = GroveVersion::latest();
    for name in [b"a", b"c", b"e", b"n"] {
        put(db, ROOT, name, Element::empty_tree());
    }
    put(db, ROOT, b"m", Element::empty_mmr_tree());
    for n in 0..5u8 {
        let appended = db.mmr_tree_append(ROOT, b"m", vec![n; 60], None, v);
        appended.unwrap().expect("an append");
    }
    put(db, ROOT, b"b", Element::empty_sum_tree());
    for n in 0..40u8 {
        put(db, &[b"a"], &[b'k', n], Element::new_item(vec![n; 50]));
    }
    for n in 0..12u8 {
        put(db, &[b"b"], &[b's', n], Element::new_sum_item(i64::from(n)));
    }
    put(db, &[b"c"], b"in", Element::empty_tree());
    put(db, &[b"c", b"in"], b"deep", Element::empty_tree());
    for n in 0..9u8 {
        let item = Element::new_item(vec![n; 300]);
        put(db, &[b"c", b"in", b"deep"], &[n], item);
    }
    let to = ReferencePathType::AbsolutePathReference(vec![b"a".to_vec(), vec![b'k', 3]]);
    put(db, &[b"c"], b"ref", Element::new_reference(to));
    put(
        db,
        &[b"e"],
        b"only",
        Element::new_item(b"one item".to_vec()),
    );
    for n in 0..5u8 {
        let aux = db.put_aux([b'x', n], &[n; 30], None, None);
        aux.unwrap().expect("an aux record");
    }
}

/// The nodes of the Merks of a grove of [`fill`]: six trees at the root,
/// and what five of them hold.
const NODES: u64 = 6 + 40 + 12 + 2 + 1 + 9 + 1;

/// The nodes of [`fill`] whose record goes without its value hash: the
/// items and the sum items whose value lies in its record.
const HASH_LEFT_OUT: u64 = 40 + 12 + 1;

/// A grove of [`fill`] on RocksDB in `dir`, closed. Returns its root hash.
fn small(dir: &Path) -> [u8; 32] {
    let db = rocks(dir);
    fill(&db);
    root_of(&db)
}

/// Writes one record beside GroveDB into the RocksDB grove in `dir`,
/// under `prefix`: into the data (`d`), the aux (`a`), the roots (`r`) or
/// the meta (`m`) keyspace.
fn raw(dir: &Path, prefix: [u8; 32], keyspace: char, key: &[u8], value: &[u8]) {
    let db = rocks(dir);
    let storage = db.engine().storage();
    let transaction = storage.start_transaction();
    {
        let context = storage
            .get_immediate_storage_context_by_subtree_prefix(prefix, &transaction)
            .value;
        let written = match keyspace {
            'd' => context.put(key, value, None, None),
            'a' => context.put_aux(key, value, None),
            'r' => context.put_root(key, value, None),
            'm' => context.put_meta(key, value, None),
            other => panic!("no raw write {other:?}"),
        };
        written.unwrap().expect("a raw write");
    }
    let committed = storage.commit_transaction(transaction);
    committed.unwrap().expect("a raw commit");
}

/// The data record under `key` of `prefix` in the RocksDB grove in `dir`.
fn raw_record(dir: &Path, prefix: [u8; 32], key: &[u8]) -> Vec<u8> {
    let db = rocks(dir);
    let storage = db.engine().storage();
    let transaction = storage.start_transaction();
    let context = storage
        .get_immediate_storage_context_by_subtree_prefix(prefix, &transaction)
        .value;
    let record = context.get(key).unwrap().expect("a raw read");
    record.expect("the record is there")
}

fn prefix_of(path: &[&[u8]]) -> [u8; 32] {
    build_prefix(path.into()).value
}

/// A migration of `source` into a store of pages at `target`.
fn migration(source: &Path, target: &Path) -> Migration {
    Migration {
        source: source.to_path_buf(),
        target: Some(target.to_path_buf()),
        options: Options::default(),
        batch_bytes: 1,
        progress: Duration::ZERO,
        unreachable: Unreachable::Leave,
        memory_limit: None,
        trial_page_store: true,
        page_fringe: PAGE_FRINGE,
    }
}

/// Runs `migration`: how it ended, and what it wrote.
fn ran(migration: &Migration) -> (Result<Outcome, String>, String) {
    let mut out = Vec::new();
    let outcome = migrate(migration, &mut out).map_err(|error| error.to_string());
    (outcome, String::from_utf8_lossy(&out).into_owned())
}

/// The value of the word `name=` on the line of `out` that begins with
/// `line`.
fn word(out: &str, line: &str, name: &str) -> u64 {
    let line = out.lines().find(|found| found.starts_with(line));
    let line = line.unwrap_or_else(|| panic!("no line {line:?} in:\n{out}"));
    let word = line.split_whitespace().find_map(|word| {
        let value = word.strip_prefix(name)?.strip_prefix('=')?;
        value.parse().ok()
    });
    word.unwrap_or_else(|| panic!("no word {name} in {line:?}"))
}

/// The store of pages at `dir` on the disk, opened and verified.
fn verified(dir: &Path) -> Store {
    let store = Store::open(Arc::new(StdVfs), dir, StoreOptions::default());
    let store = store.unwrap_or_else(|error| panic!("{} opens as a store: {error}", dir.display()));
    store.verify().expect("the store verifies");
    store
}

/// The names of everything in `dir`, at any depth, with the length of
/// each file.
fn listing(dir: &Path) -> Vec<(String, u64)> {
    let mut listed = Vec::new();
    let mut to_list = vec![dir.to_path_buf()];
    while let Some(at) = to_list.pop() {
        for entry in std::fs::read_dir(&at).expect("a directory") {
            let entry = entry.expect("an entry");
            let file = entry.metadata().expect("what it is");
            listed.push((entry.path().to_string_lossy().into_owned(), file.len()));
            if file.is_dir() {
                to_list.push(entry.path());
            }
        }
    }
    listed.sort();
    listed
}

/// A grove of every kind of subtree is made into a store of pages that
/// has the name of the target, opens and verifies; every node was read
/// back and every hash made again; the work directory is gone, and the
/// last line says that no engine opens the store.
#[test]
fn a_grove_becomes_a_store_of_pages_under_the_name_of_the_target() {
    let dir = tempfile::tempdir().expect("a directory");
    let (source, target) = (dir.path().join("rocksdb"), dir.path().join("pages"));
    let root = small(&source);
    let before = listing(&source);
    let (outcome, out) = ran(&migration(&source, &target));
    assert_eq!(outcome, Ok(Outcome::Done), "{out}");
    assert_eq!(listing(&source), before, "the source is as it was");
    for line in ["migrate: survey", "migrate: looked", "migrate: loaded"] {
        assert_eq!(word(&out, line, "nodes"), NODES, "{line}\n{out}");
    }
    let flat = word(&out, "migrate: survey", "flat");
    assert!(flat >= 5, "{out}");
    let loaded = |name| word(&out, "migrate: loaded", name);
    assert_eq!(loaded("flat_and_unlinked"), flat, "{out}");
    assert_eq!(loaded("aux"), 5, "{out}");
    assert_eq!(loaded("root_keys"), 1, "{out}");
    assert_eq!(loaded("meta"), 0, "{out}");
    // The root Merk, with its aux records and its root key, the tree of
    // flat records, and the namespace of the pending-drop records, which
    // every store has.
    assert_eq!(loaded("namespaces"), 3, "{out}");
    assert_eq!(loaded("root_keys_in_the_namespace"), 0, "{out}");
    // An item or a sum item whose value lies in its record goes without
    // its value hash, and every other node keeps it.
    assert_eq!(loaded("hash_left_out"), HASH_LEFT_OUT, "{out}");
    assert_eq!(loaded("hash_kept"), NODES - HASH_LEFT_OUT, "{out}");
    // The kinds that keep the hash their record has, each by its name:
    // the seven trees of nodes, the tree of flat records, the reference,
    // and the nine items whose value lies outside its record.
    let hashes = |name| word(&out, "migrate: value_hashes", name);
    assert_eq!(hashes("left_out"), HASH_LEFT_OUT, "{out}");
    assert_eq!(hashes("kept"), NODES - HASH_LEFT_OUT, "{out}");
    let by_kind = [
        "trees",
        "flat_trees",
        "references",
        "other_elements",
        "no_element",
        "outside_their_record",
    ];
    assert_eq!(by_kind.map(hashes), [7, 1, 1, 0, 0, 9], "{out}");

    // What was held behind the making.
    let compared = |name| word(&out, "migrate: compared", name);
    assert_eq!(compared("nodes"), NODES, "{out}");
    assert_eq!(compared("records"), NODES, "{out}");
    assert_eq!(compared("data_rows"), flat, "{out}");
    assert_eq!(compared("aux"), 5, "{out}");
    assert_eq!(compared("root_keys"), 1, "{out}");
    assert_eq!(compared("namespaces"), 3, "{out}");
    assert_eq!(compared("differing"), 0, "{out}");
    // The hash of a reference and of a tree of flat records is its
    // writer's to state: each is carried and counted. Every other value
    // hash is the one Merk's rules make.
    assert_eq!(compared("stated_references"), 1, "{out}");
    assert_eq!(compared("stated_flat_trees"), 1, "{out}");
    assert_eq!(compared("stated_no_element"), 0, "{out}");
    assert_eq!(compared("value_hashes_made"), NODES - 2, "{out}");
    assert_eq!(compared("left_hashes") + compared("at_insert"), 0, "{out}");
    assert!(
        out.contains(&format!("root_hash={}", hex::encode(root))),
        "{out}"
    );

    let last = out.lines().last().expect("a last line");
    assert!(
        last.contains("IS A STORE OF PAGES") && last.contains("no engine opens it yet"),
        "{out}"
    );
    assert!(
        !work_dir(&target).expect("a work directory").exists(),
        "the work directory is gone"
    );
    let store = verified(&target);
    let pages = store.view().table().head();
    assert!(pages.flat_root.is_some(), "the store has a flat tree");
    drop(store);
    // The engine of today does not open it.
    let opened = GroveDb::<LigninEngine>::open_with_engine(&target);
    assert!(opened.is_err(), "today's engine opens no store of pages");
    // A target that is there is refused, as for today's store.
    let (outcome, out) = ran(&migration(&source, &target));
    let refused = outcome.expect_err("a target that is there");
    assert!(
        refused.contains("is there and is not empty"),
        "{refused}\n{out}"
    );
}

/// A drop that was not drained refuses the source by name, with what to
/// do, before anything is made; the survey with the option says the
/// same, and the survey for today's store takes the source. Once the
/// drop is drained the source is migrated.
#[test]
fn a_pending_drop_refuses_the_source_by_name_until_it_is_drained() {
    let v = GroveVersion::latest();
    let dir = tempfile::tempdir().expect("a directory");
    let (source, target) = (dir.path().join("rocksdb"), dir.path().join("pages"));
    {
        let db = rocks(&source);
        fill(&db);
        put(&db, ROOT, b"d", Element::empty_tree());
        for n in 0..6u8 {
            put(&db, &[b"d"], &[n], Element::new_item(vec![n; 20]));
        }
        let unchecked = BackwardsReferences::DontCheck;
        let transaction = db.start_transaction();
        let dropped = db.drop_flat_subtree(ROOT, b"d", unchecked, Some(&transaction), v);
        dropped.unwrap().expect("a flat drop");
        let committed = db.commit_transaction(transaction);
        committed.unwrap().expect("the commit of the flat drop");
    }
    let work = work_dir(&target).expect("a work directory");
    let survey = |trial_page_store| Migration {
        target: None,
        trial_page_store,
        ..migration(&source, &target)
    };
    for telling in [migration(&source, &target), survey(true)] {
        let (outcome, out) = ran(&telling);
        let refused = outcome.expect_err("a source with a pending drop");
        assert!(refused.contains("does not take"), "{refused}\n{out}");
        assert!(
            out.contains("NOT CARRIED INTO A STORE OF PAGES: 1 pending-drop records"),
            "{out}"
        );
        assert!(
            out.contains("which drains them at its start or after its next block"),
            "{out}"
        );
        assert!(!work.exists() && !target.exists(), "nothing was made");
    }
    // Today's store carries a pending drop.
    let (outcome, out) = ran(&survey(false));
    assert_eq!(outcome, Ok(Outcome::Done), "{out}");

    let drained = rocks(&source).flush_pending_prefix_drops(v);
    assert_eq!(drained.expect("a drain").reclaimed_records, 1);
    let (outcome, out) = ran(&migration(&source, &target));
    assert_eq!(outcome, Ok(Outcome::Done), "{out}");
    assert_eq!(word(&out, "migrate: compared", "nodes"), NODES, "{out}");
    verified(&target);
}

/// An item and a sum item whose record holds another value hash than the
/// hash of its value are damage: the source is refused by the path and
/// the key of each, before anything is made.
#[test]
fn an_item_with_another_value_hash_than_its_values_refuses_the_source_by_its_path() {
    type NoCost = fn(&[u8], &GroveVersion) -> Option<ValueDefinedCostType>;
    let v = GroveVersion::latest();
    let dir = tempfile::tempdir().expect("a directory");
    let (source, target) = (dir.path().join("rocksdb"), dir.path().join("pages"));
    small(&source);
    for (path, key) in [(b"a", [b'k', 7]), (b"b", [b's', 3])] {
        let prefix = prefix_of(&[path.as_slice()]);
        let mut record = raw_record(&source, prefix, &key);
        let node = TreeNode::decode_raw(&record, key.to_vec(), None::<NoCost>, v);
        let value_len = node.expect("a node").value_as_slice().len();
        // Merk's record ends with the value hash and the value.
        let hash_at = record.len() - value_len - 32;
        record[hash_at] ^= 1;
        raw(&source, prefix, 'd', &key, &record);
    }
    let (outcome, out) = ran(&migration(&source, &target));
    let refused = outcome.expect_err("a source with a damaged item");
    assert!(refused.contains("does not take"), "{refused}\n{out}");
    for at in ["/a key 6b07", "/b key 7303"] {
        let line = format!("NOT CARRIED INTO A STORE OF PAGES: {at}: the element is an item");
        assert!(out.contains(&line), "{line}\n{out}");
    }
    assert!(out.contains("the record is damaged"), "{out}");
    let work = work_dir(&target).expect("a work directory");
    assert!(!work.exists() && !target.exists(), "nothing was made");
}

/// A node record under the prefix of a Merk that its tree does not link
/// is carried as a row of the data column: beside the nodes of a Merk,
/// and in a Merk that has no node.
#[test]
fn a_record_that_no_tree_links_is_a_row_of_the_data_column() {
    let dir = tempfile::tempdir().expect("a directory");
    let (source, target) = (dir.path().join("rocksdb"), dir.path().join("pages"));
    small(&source);
    let node = raw_record(&source, prefix_of(&[b"a"]), &[b'k', 7]);
    raw(&source, prefix_of(&[b"a"]), 'd', b"left behind", &node);
    raw(
        &source,
        prefix_of(&[b"a"]),
        'd',
        b"\x00 before every node",
        &node,
    );
    // The tree at `n` has no node: its element names no root.
    raw(
        &source,
        prefix_of(&[b"n"]),
        'd',
        b"in a Merk with no node",
        &node,
    );
    let (outcome, out) = ran(&migration(&source, &target));
    assert_eq!(outcome, Ok(Outcome::Done), "{out}");
    let flat = word(&out, "migrate: survey", "flat");
    assert_eq!(word(&out, "migrate: survey", "unlinked"), 3, "{out}");
    assert_eq!(word(&out, "migrate: loaded", "unlinked"), 3, "{out}");
    assert_eq!(word(&out, "migrate: loaded", "nodes"), NODES, "{out}");
    assert_eq!(
        word(&out, "migrate: compared", "data_rows"),
        flat + 3,
        "{out}"
    );
    // Each of the two Merks has an entry among the namespaces for its
    // rows, beside the root Merk, the tree of flat records and the
    // namespace of the pending-drop records.
    assert_eq!(word(&out, "migrate: compared", "namespaces"), 5, "{out}");
    assert_eq!(word(&out, "migrate: compared", "differing"), 0, "{out}");
    verified(&target);
}

/// The path of the tree that [`with_orphans`] deletes with what it holds.
const GONE: &[&[u8]] = &[b"c", b"gone"];

/// A grove of [`fill`] in `dir` with records that nothing leads to: the
/// tree at [`GONE`] is deleted by a batch while it holds one element, and
/// RocksDB keeps that node; a record of the tree's root key is written
/// beside it, and an aux record under a prefix of no path.
fn with_orphans(dir: &Path) {
    let v = GroveVersion::latest();
    {
        let db = rocks(dir);
        fill(&db);
        put(&db, &[b"c"], b"gone", Element::empty_tree());
        put(&db, GONE, &[1], Element::empty_sum_tree());
        let delete = QualifiedGroveDbOp::delete_op(vec![b"c".to_vec()], b"gone".to_vec());
        let deleted = db.apply_batch(vec![delete], None, None, v);
        deleted.unwrap().expect("the batch that deletes the tree");
    }
    raw(dir, prefix_of(GONE), 'r', b"r", &[1]);
    raw(dir, [0xAB; 32], 'a', b"an aux record", b"of no tree");
}

/// The records under a prefix that no element leads to are left behind
/// unless the run is told: refused, or carried as rows of a namespace
/// that no element hosts, the data records as records that no node
/// links. The record of a root key under such a prefix is carried
/// whatever the run is told.
#[test]
fn records_that_no_element_leads_to_are_left_refused_or_carried() {
    let dir = tempfile::tempdir().expect("a directory");
    let source = dir.path().join("rocksdb");
    with_orphans(&source);
    let told = |unreachable, target: &Path| Migration {
        unreachable,
        ..migration(&source, target)
    };
    let target = dir.path().join("refused");
    let work = work_dir(&target).expect("a work directory");
    let (outcome, out) = ran(&told(Unreachable::Refuse, &target));
    let refused = outcome.expect_err("a source with records that nothing leads to");
    assert!(refused.contains("does not carry"), "{refused}\n{out}");
    assert!(!work.exists() && !target.exists(), "nothing was made");

    let target = dir.path().join("left");
    let (outcome, out) = ran(&told(Unreachable::Leave, &target));
    assert_eq!(outcome, Ok(Outcome::Done), "{out}");
    assert!(
        out.contains("LEFT BEHIND, AS --unreachable leave SAYS"),
        "{out}"
    );
    assert_eq!(word(&out, "migrate: survey", "orphan_prefixes"), 2, "{out}");
    let flat = word(&out, "migrate: survey", "flat");
    let compared = |name| word(&out, "migrate: compared", name);
    assert_eq!(compared("nodes"), NODES, "{out}");
    // The node of the deleted tree and the aux record of no tree are
    // left, and the root key under the prefix of the deleted tree is
    // carried beside the root Merk's.
    assert_eq!(compared("data_rows"), flat, "{out}");
    assert_eq!(compared("aux"), 5, "{out}");
    assert_eq!(compared("root_keys"), 2, "{out}");
    // The root Merk, the tree of flat records, and the namespace of the
    // pending-drop records, which keeps that root key.
    assert_eq!(compared("namespaces"), 3, "{out}");
    assert_eq!(
        word(&out, "migrate: loaded", "root_keys_in_the_namespace"),
        1,
        "{out}"
    );
    assert_eq!(compared("differing"), 0, "{out}");
    verified(&target);

    let target = dir.path().join("carried");
    let (outcome, out) = ran(&told(Unreachable::Carry, &target));
    assert_eq!(outcome, Ok(Outcome::Done), "{out}");
    assert!(out.contains("CARRIED AS RECORDS NO TREE LINKS"), "{out}");
    let compared = |name| word(&out, "migrate: compared", name);
    assert_eq!(compared("nodes"), NODES, "{out}");
    assert_eq!(compared("data_rows"), flat + 1, "{out}");
    assert_eq!(compared("aux"), 5 + 1, "{out}");
    assert_eq!(compared("root_keys"), 2, "{out}");
    // The prefix of the deleted tree and the prefix of the aux record of
    // no tree have each an entry as well.
    assert_eq!(compared("namespaces"), 5, "{out}");
    assert_eq!(compared("differing"), 0, "{out}");
    verified(&target);
}

/// The record of the root key under `prefix` in the RocksDB grove in
/// `dir`.
fn raw_root_key(dir: &Path, prefix: [u8; 32]) -> Option<Vec<u8>> {
    let db = rocks(dir);
    let storage = db.engine().storage();
    let transaction = storage.start_transaction();
    let context = storage
        .get_immediate_storage_context_by_subtree_prefix(prefix, &transaction)
        .value;
    context.get_root(b"r").unwrap().expect("a raw read")
}

/// The bytes that today's engine enters the namespace of the
/// pending-drop records with, as the type of its tree. They are read
/// from a database that the engine made.
fn namespace_tree_type_of_the_engine(dir: &Path) -> Vec<u8> {
    let grove = GroveDb::<LigninEngine>::open_with_engine(dir).expect("a grove on LigninDB");
    let snapshot = grove.engine().database().snapshot();
    let operation = snapshot.operation();
    let namespace = Subtree::new(*pending_prefix_drops_namespace());
    let entered = operation.open(namespace).expect("a read of the directory");
    let entered = entered.expect("the engine enters the namespace at its making");
    entered.entry().tree_type().to_vec()
}

/// Every sort of record that a migration carries lies where the engine
/// looks for it. The root Merk is found by the entry of its namespace and
/// its root key under the same prefix, as the reader's lower half finds
/// them. Every other root-key record lies in the roots column of the
/// namespace of the pending-drop records, under the key the engine keeps
/// it by, whatever stands under its prefix; and that namespace stands as
/// the engine enters it. A Merk and a tree of flat records are found
/// from the record of their host, and their aux and meta records, their
/// flat records and the records that no node links lie under the
/// generation that the host's record states.
///
/// The namespace, the key of a root-key record that is kept there and
/// every read of the spine are the engine's own
/// (`pending_prefix_drops_namespace`, `kept_root_key`, `Spine`). The name
/// of a row and the entry of a namespace are made and read with the
/// functions of the format (`flat::name_head`, `Row`, `NamespaceEntry`),
/// which are what the reader's lower half finds them with: the engine
/// has no function of its own for them over a store of pages yet.
#[test]
fn every_carried_record_lies_where_the_engine_looks_for_it() {
    let dir = tempfile::tempdir().expect("a directory");
    let (source, target) = (dir.path().join("rocksdb"), dir.path().join("pages"));
    small(&source);
    let root = [0; 32];
    let (a, m, n) = (prefix_of(&[b"a"]), prefix_of(&[b"m"]), prefix_of(&[b"n"]));
    let deep = prefix_of(&[b"c", b"in", b"deep"]);
    let namespace = *pending_prefix_drops_namespace();
    let node = raw_record(&source, a, &[b'k', 7]);
    raw(&source, a, 'a', b"an aux record", b"of a Merk");
    raw(&source, a, 'm', b"a meta record", b"of a Merk");
    raw(&source, a, 'd', b"left behind", &node);
    raw(&source, m, 'm', b"a meta record", b"of flat records");
    raw(&source, deep, 'a', b"", b"under no key");
    // Root-key records: under a Merk with nodes, under a tree that holds
    // nothing else, under a prefix of no tree, and the namespace's own.
    let kept: [([u8; 32], &[u8]); 3] = [
        (a, b"k\x07"),
        (n, b"a root key that names no node"),
        ([0xCD; 32], b"a root key of no tree"),
    ];
    for (prefix, value) in kept {
        raw(&source, prefix, 'r', b"r", value);
    }
    raw(&source, namespace, 'r', b"r", b"the namespace's own");
    let of_the_root = raw_root_key(&source, root).expect("the root Merk has a root key");

    let (outcome, out) = ran(&migration(&source, &target));
    assert_eq!(outcome, Ok(Outcome::Done), "{out}");
    let compared = |name| word(&out, "migrate: compared", name);
    assert_eq!(compared("aux"), 5 + 2, "{out}");
    assert_eq!(compared("meta"), 2, "{out}");
    assert_eq!(compared("root_keys"), 5, "{out}");
    assert_eq!(
        word(&out, "migrate: loaded", "root_keys_in_the_namespace"),
        4,
        "{out}"
    );
    // The root Merk, the trees at `a`, `m` and `c/in/deep`, and the
    // namespace of the pending-drop records: no namespace is made for a
    // root-key record.
    assert_eq!(compared("namespaces"), 5, "{out}");
    assert_eq!(compared("differing"), 0, "{out}");

    let store = verified(&target);
    let view = store.view();
    let flat_root = view.table().head().flat_root;
    let mut walk = PageWalk::new(&view);
    let mut rows = BTreeMap::new();
    walk.flat(flat_root.expect("a flat tree"), &mut |key, value| {
        rows.insert(key.to_vec(), value.to_vec());
    })
    .expect("the flat tree is walked");
    // The entry of a namespace is found by its prefix: the first row at
    // or above the head of that prefix among the namespaces.
    let entry_of = |prefix: &[u8; 32]| -> Option<(Generation, NamespaceEntry)> {
        let from = [&[Column::Namespaces.code()][..], prefix].concat();
        let (key, value) = rows.range(from..).next()?;
        match Row::of(key) {
            Ok(Row::Namespace {
                prefix: found,
                generation,
            }) if found == prefix => {
                Some((generation, NamespaceEntry::read(value).expect("an entry")))
            }
            _ => None,
        }
    };
    let row = |column: Column, prefix: &[u8; 32], generation, key: &[u8]| {
        let name = [&flat::name_head(column.code(), prefix, generation)[..], key].concat();
        rows.get(&name).cloned()
    };
    let rows_under = |column: Column, prefix: &[u8; 32]| {
        let head = [&[column.code()][..], prefix].concat();
        rows.keys().filter(|key| key.starts_with(&head)).count()
    };

    // The root Merk, as the reader's lower half finds it.
    let mut spine = Spine::new(&view, flat_root);
    let base = spine.base().expect("the root Merk");
    assert_eq!(
        spine.base_root_key().expect("a root key"),
        Some(of_the_root.clone())
    );
    let (root_generation, root_entry) = entry_of(&root).expect("the root Merk's entry");
    let of_the_base = root_entry.unhosted.expect("no element hosts the root Merk");
    assert_eq!(
        row(Column::Roots, &root, root_generation, b"r"),
        Some(of_the_root)
    );
    assert_eq!(
        row(Column::Aux, &root, root_generation, &[b'x', 2]),
        Some(vec![2; 30])
    );

    // The namespace of the pending-drop records, as the engine enters
    // it, with every other root-key record under the engine's own key.
    let (kept_generation, kept_entry) = entry_of(&namespace).expect("the namespace stands");
    let hostless = Unhosted {
        root: None,
        own_value_pages: false,
    };
    assert_eq!(kept_entry.unhosted, Some(hostless));
    assert!(!kept_entry.unlinked);
    // The engine enters it with no tree type, and a store of pages has
    // a byte of its own for that: zero would be a normal tree.
    let engine_dir = dir.path().join("made-by-the-engine");
    assert!(namespace_tree_type_of_the_engine(&engine_dir).is_empty());
    assert_eq!(kept_entry.tree_type, NO_TREE_TYPE);
    assert_ne!(NO_TREE_TYPE, 0);
    for (prefix, value) in kept {
        assert_eq!(
            row(
                Column::Roots,
                &namespace,
                kept_generation,
                &kept_root_key(&prefix)
            ),
            Some(value.to_vec()),
            "the root key of the prefix {}",
            hex::encode(prefix)
        );
        assert_eq!(rows_under(Column::Roots, &prefix), 0);
    }
    assert_eq!(
        row(Column::Roots, &namespace, kept_generation, b"r"),
        Some(b"the namespace's own".to_vec())
    );
    assert_eq!(rows_under(Column::Roots, &namespace), 4);
    assert!(entry_of(&n).is_none() && entry_of(&[0xCD; 32]).is_none());

    // What the record of each host states of the subtree it hosts, by
    // the key of the host in the root Merk.
    let mut stated = BTreeMap::new();
    let base_root = of_the_base.root.expect("the root Merk has a root");
    walk.merk(base_root, of_the_base.own_value_pages, &mut |seen| {
        if let (None, Hosting::Merks(merks)) = (seen.host, &seen.node.hosting) {
            let first = merks.get(0).expect("a host names a subtree");
            stated.insert(seen.node.key.to_vec(), (first.generation, first.unlinked));
        }
    })
    .expect("the spine is walked");

    // A Merk, found from the record of its host, with its rows under the
    // generation that the record states.
    let none: [Vec<u8>; 0] = [];
    let at_a = [b"a".to_vec()];
    let host = spine.find(&base, &none, b"a").expect("a read");
    let merk = spine.hosted(&host.expect("the host of `a`"), 0, &at_a);
    let merk = merk.expect("the Merk at `a`");
    let read = spine.find(&merk, &at_a, &[b'k', 7]).expect("a read");
    let read = read.expect("a node of the Merk");
    assert_eq!(read.record_len().expect("a length"), node.len());
    let (a_generation, a_entry) = entry_of(&a).expect("the entry of the rows of `a`");
    assert_eq!(stated.get(b"a".as_slice()), Some(&(a_generation, true)));
    assert!(a_entry.unhosted.is_none() && a_entry.unlinked);
    let row_of_a = |column, key: &[u8]| row(column, &a, a_generation, key);
    assert_eq!(
        row_of_a(Column::Aux, b"an aux record"),
        Some(b"of a Merk".to_vec())
    );
    assert_eq!(
        row_of_a(Column::Meta, b"a meta record"),
        Some(b"of a Merk".to_vec())
    );
    assert_eq!(row_of_a(Column::Data, b"left behind"), Some(node));
    // A miss by key in a Merk that holds a record which no node links
    // is passed on to Merk, which finds such a record among the nodes;
    // in a Merk that holds none the reader answers the miss itself.
    let missed = spine.find(&merk, &at_a, b"no such key");
    assert!(matches!(missed, Err(Stop::Passed(_))), "{missed:?}");
    let at_e = [b"e".to_vec()];
    let host = spine.find(&base, &none, b"e").expect("a read");
    let merk = spine.hosted(&host.expect("the host of `e`"), 0, &at_e);
    let missed = spine.find(&merk.expect("the Merk at `e`"), &at_e, b"no such key");
    assert!(matches!(missed, Ok(None)), "{missed:?}");

    // A tree of flat records: its records and its meta record under the
    // generation that its host states.
    let (m_generation, m_entry) = entry_of(&m).expect("the entry of the rows of `m`");
    assert_eq!(stated.get(b"m".as_slice()), Some(&(m_generation, false)));
    assert!(m_entry.unhosted.is_none() && !m_entry.unlinked);
    assert_eq!(
        rows_under(Column::Data, &m) as u64,
        word(&out, "migrate: survey", "flat"),
        "{out}"
    );
    assert_eq!(
        row(Column::Meta, &m, m_generation, b"a meta record"),
        Some(b"of flat records".to_vec())
    );
    // An aux record under a key of no byte, three trees down.
    let (deep_generation, _) = entry_of(&deep).expect("the entry of the rows of `c/in/deep`");
    assert_eq!(
        row(Column::Aux, &deep, deep_generation, b""),
        Some(b"under no key".to_vec())
    );
}

/// What only an open of the engine over the pages can show, for when
/// there is one: after a migration, the open of a secondary whose
/// element names no root costs what it costs on RocksDB. On RocksDB
/// that open reads the root-key record under the secondary's prefix,
/// which a row that was deleted leaves there, and is charged the bytes
/// of its key and the fetch of the node it names; the store of pages
/// keeps that record in the namespace of the pending-drop records, where
/// the engine reads it.
#[test]
#[ignore = "waits for the engine's open over a store of pages (LigninDB task PERF-12-U6b)"]
fn after_a_migration_the_open_of_a_secondary_whose_element_names_no_root_costs_what_on_rocksdb() {
    let dir = tempfile::tempdir().expect("a directory");
    let (source, target) = (dir.path().join("rocksdb"), dir.path().join("pages"));
    {
        let db = rocks(&source);
        fill(&db);
        // An indexed tree whose row is put and deleted again: the
        // element names no root for its axis then, and the record of
        // the secondary's root key stays.
        put(
            &db,
            ROOT,
            b"ranked",
            Element::empty_provable_count_indexed_tree(),
        );
        put(&db, &[b"ranked"], b"row", Element::new_item(vec![1; 8]));
        let v = GroveVersion::latest();
        let deleted = db.delete(&[b"ranked".as_slice()], b"row", None, None, v);
        deleted.unwrap().expect("the delete of the row");
    }
    let (outcome, out) = ran(&migration(&source, &target));
    assert_eq!(outcome, Ok(Outcome::Done), "{out}");
    assert!(
        word(&out, "migrate: loaded", "root_keys_in_the_namespace") > 0,
        "{out}"
    );
    unimplemented!(
        "open the store of pages at {} with the engine, open the secondary of `ranked` on both \
         engines with no root key given, and hold the two costs equal",
        target.display()
    );
}

/// A run says what peak of memory it projects before its look, and a
/// source that projects more than the limit is refused there, by a run
/// and by a survey alike: nothing is looked at, and nothing is made. The
/// projection of a store of pages has no part that a setting makes
/// less.
#[test]
fn a_source_that_projects_more_memory_than_the_limit_is_refused_before_the_look() {
    let dir = tempfile::tempdir().expect("a directory");
    let (source, target) = (dir.path().join("rocksdb"), dir.path().join("pages"));
    small(&source);
    let work = work_dir(&target).expect("a work directory");
    let limited = |memory_limit, to: Option<&Path>| Migration {
        memory_limit: Some(memory_limit),
        target: to.map(Path::to_path_buf),
        ..migration(&source, &target)
    };
    for telling in [limited(1 << 20, Some(&target)), limited(1 << 20, None)] {
        let (outcome, out) = ran(&telling);
        let refused = outcome.expect_err("a limit of one MiB");
        assert!(
            refused.contains("above the limit of 1 MiB (as --memory-limit says)"),
            "{refused}\n{out}"
        );
        assert!(
            refused.contains("no setting of a migration into a store of pages makes that less"),
            "{refused}"
        );
        assert!(
            out.contains("migrate: memory projected_peak_bytes="),
            "{out}"
        );
        assert!(!out.contains("migrate: looked"), "{out}");
        assert!(!work.exists() && !target.exists(), "nothing was made");
    }
    // What a small source projects is what any run holds and what its
    // records take: far below the budget of the builder.
    let (outcome, out) = ran(&limited(200 << 20, Some(&target)));
    assert_eq!(outcome, Ok(Outcome::Done), "{out}");
    let projected = word(&out, "migrate: memory", "projected_peak_bytes");
    assert!((96 << 20..200 << 20).contains(&projected), "{out}");
    assert_eq!(word(&out, "migrate: memory", "limit_bytes"), 200 << 20);
    verified(&target);
}

/// The projection counts what a run keeps of every subtree until it
/// ends. A prefix that no element leads to is kept as a subtree with
/// rows of its own is: each one that the source gains adds the same to
/// the projected peak, and is one more among those the report counts.
#[test]
fn the_projection_counts_what_is_kept_of_each_subtree() {
    let dir = tempfile::tempdir().expect("a directory");
    let source = dir.path().join("rocksdb");
    small(&source);
    let survey = Migration {
        target: None,
        ..migration(&source, &dir.path().join("pages"))
    };
    let projected = |out: &str| word(out, "migrate: memory", "projected_peak_bytes");
    let with_rows = |out: &str| -> u64 {
        let counted = out.split("subtrees until the run ends, of which ").nth(1);
        let counted = counted.unwrap_or_else(|| panic!("no count of them in:\n{out}"));
        let count = counted.split(' ').next().expect("a word");
        count.parse().expect("a count")
    };
    let (outcome, before) = ran(&survey);
    outcome.unwrap_or_else(|error| panic!("the survey: {error}\n{before}"));
    for n in 0..3u8 {
        raw(&source, [0xA0 + n; 32], 'a', b"k", b"v");
    }
    let (outcome, after) = ran(&survey);
    outcome.unwrap_or_else(|error| panic!("the survey: {error}\n{after}"));
    assert_eq!(with_rows(&after), with_rows(&before) + 3, "{after}");
    let more = projected(&after) - projected(&before);
    assert!(
        more >= 3 * 64 && more % 3 == 0,
        "{more} bytes more:\n{after}"
    );
}

/// What a migration writes, which fails once a line that begins with
/// `at` is written: the run ends there, as a stop of the process would
/// end it.
struct StopAt {
    at: &'static str,
    out: Vec<u8>,
}

impl Write for StopAt {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if String::from_utf8_lossy(bytes).starts_with(self.at) {
            return Err(io::Error::other("the run is stopped here"));
        }
        self.out.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Runs `migration` until it writes a line that begins with `at`, and
/// returns what it wrote before.
fn stopped(migration: &Migration, at: &'static str) -> String {
    let mut out = StopAt {
        at,
        out: Vec::new(),
    };
    let outcome = migrate(migration, &mut out);
    let said = String::from_utf8_lossy(&out.out).into_owned();
    assert!(outcome.is_err(), "the run was stopped at {at:?}:\n{said}");
    said
}

/// A run that stops once the store is made and before it has its name
/// leaves a whole store in the work directory. The next run makes none:
/// it holds that store to the source as one it made, and names it.
#[test]
fn a_store_that_a_run_left_whole_is_held_to_the_source_before_it_is_named() {
    let dir = tempfile::tempdir().expect("a directory");
    let (source, target) = (dir.path().join("rocksdb"), dir.path().join("pages"));
    small(&source);
    stopped(&migration(&source, &target), "migrate: loaded");
    let work = work_dir(&target).expect("a work directory");
    assert!(!target.exists());
    drop(verified(&work.join(WORK_DATABASE)));

    let (outcome, out) = ran(&migration(&source, &target));
    assert_eq!(outcome, Ok(Outcome::Done), "{out}");
    assert!(
        out.contains("holds a store of pages that an earlier run made"),
        "{out}"
    );
    assert!(!out.contains("migrate: loaded"), "{out}");
    assert_eq!(word(&out, "migrate: compared", "nodes"), NODES, "{out}");
    assert_eq!(word(&out, "migrate: compared", "differing"), 0, "{out}");
    assert!(!work.exists());
    verified(&target);
}

/// The rows of the bound and of the fringe in the flat tree of `pages`,
/// as the maker's check walk passes them.
fn fringe_rows<P: Pages>(pages: &P, flat_root: Option<PageNumber>) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut rows = Vec::new();
    let mut walk = PageWalk::new(pages);
    let walked = walk.flat(flat_root.expect("a flat tree"), &mut |key, value| {
        let row = check_row(key, value);
        if matches!(row, Ok(Row::Bound { .. } | Row::Fringe { .. })) {
            rows.push((key.to_vec(), value.to_vec()));
        }
    });
    walked.expect("the flat tree is walked");
    rows
}

/// A migration writes the rows of the fringe by the function that makes
/// them for every maker of a store, with as many prefixes an end as it is
/// told. They are the rows that a walk of the store's own pages makes,
/// and to the byte the rows that the feeder of the test kit writes for
/// the same grove, the generations above each prefix among them; and
/// what lies beside a subtree is answered from them as from the
/// feeder's. A store that an
/// earlier run left whole with another length is found by its rows and
/// is not named.
#[test]
fn a_migration_writes_the_rows_of_the_fringe_as_every_maker_of_a_store_does() {
    let dir = tempfile::tempdir().expect("a directory");
    let source = dir.path().join("rocksdb");
    small(&source);
    for length in [PAGE_FRINGE, 2, 0] {
        let target = dir.path().join(format!("pages-{length}"));
        let told = Migration {
            page_fringe: length,
            ..migration(&source, &target)
        };
        let (outcome, out) = ran(&told);
        assert_eq!(outcome, Ok(Outcome::Done), "{out}");
        let store = verified(&target);
        let view = store.view();
        let flat_root = view.table().head().flat_root;
        let kept = fringe_rows(&view, flat_root);
        let mut spine = Spine::new(&view, flat_root);
        let walked = fringe(&mut spine, &mut GroveNames, length).expect("a fringe");
        assert_eq!(kept, walked.rows(), "a fringe of {length}");
        for line in ["migrate: loaded", "migrate: compared"] {
            assert_eq!(word(&out, line, "fringe_rows"), kept.len() as u64, "{out}");
        }
        assert_eq!(word(&out, "migrate: compared", "differing"), 0, "{out}");
        // The bound of each end of the three lines, and the prefixes that
        // the ends keep. With two an end those are two at each end of the
        // data line, and at each end of the aux line the root Merk's, the
        // one prefix that has an aux record.
        let prefixes = kept.len() - 6;
        match length {
            0 => assert_eq!(prefixes, 0),
            2 => assert_eq!(prefixes, 2 + 2 + 1 + 1),
            _ => assert!(prefixes > 6, "{prefixes}"),
        }

        // The feeder is given the same grove and writes the same rows,
        // to the byte: the two makers come to the subtrees of a grove in
        // one order, so the generations above a prefix are the same.
        let db = rocks(&source);
        let mut fed_to = MemStore::new();
        let fed = feed(
            &db,
            GroveVersion::latest(),
            &mut fed_to,
            BulkParams::DEFAULT,
            90,
            Some(length),
        );
        let fed = fed.expect("the grove is fed");
        let of_the_feeder = fringe_rows(&fed_to, fed.flat_root);
        assert_eq!(kept, of_the_feeder, "a fringe of {length}");

        // What lies beside a subtree: every data record and every aux
        // record of the grove lies before the last of all prefixes, and
        // each count is the one that the feeder's store gives.
        let data = spine.beyond(Column::Data, &[0xff; 32], true, usize::MAX, &mut GroveNames);
        let all = NODES + word(&out, "migrate: loaded", "flat_and_unlinked");
        assert_eq!(data.expect("a count") as u64, all, "{out}");
        let aux = spine.beyond(Column::Aux, &[0xff; 32], true, usize::MAX, &mut GroveNames);
        assert_eq!(aux.expect("a count"), 5);
        let mut of_feeder = Spine::new(&fed_to, fed.flat_root);
        let mut asked: Vec<[u8; 32]> = vec![[0; 32], [0xff; 32], prefix_of(&[b"a"])];
        let prefix_in = |key: &Vec<u8>| <[u8; 32]>::try_from(key.get(3..35)?).ok();
        asked.extend(kept.iter().filter_map(|(key, _)| prefix_in(key)));
        for prefix in &asked {
            for back in [false, true] {
                for limit in [1, 2, 5, usize::MAX] {
                    for line in [Column::Data, Column::Aux, Column::Meta] {
                        let here = spine.beyond(line, prefix, back, limit, &mut GroveNames);
                        let there = of_feeder.beyond(line, prefix, back, limit, &mut GroveNames);
                        assert_eq!(
                            here.expect("a count"),
                            there.expect("a count"),
                            "{line:?} back {back} limit {limit}, a fringe of {length}"
                        );
                    }
                }
            }
        }
    }

    // A store that a run left whole with two prefixes an end is not the
    // store of a run that is told three: its rows are not those that the
    // walk makes for that length, and it is not named. Told two again,
    // the run names it.
    let target = dir.path().join("pages-of-two");
    let two = Migration {
        page_fringe: 2,
        ..migration(&source, &target)
    };
    stopped(&two, "migrate: loaded");
    let three = Migration {
        page_fringe: 3,
        ..two.clone()
    };
    let (outcome, out) = ran(&three);
    assert_eq!(outcome, Ok(Outcome::NotSound), "{out}");
    assert!(differs(&out, "rows of the fringe"), "{out}");
    let work = work_dir(&target).expect("a work directory");
    assert!(work.exists() && !target.exists());
    let (outcome, out) = ran(&two);
    assert_eq!(outcome, Ok(Outcome::Done), "{out}");
    assert_eq!(word(&out, "migrate: compared", "differing"), 0, "{out}");
    verified(&target);

    // A store that its maker gave no row of the fringe, as the feeder
    // makes one where it is told no length, is not named either: the
    // walk makes rows, and the store has none to hold against the first
    // of them.
    let target = dir.path().join("pages-of-none");
    stopped(&migration(&source, &target), "migrate: loaded");
    let work = work_dir(&target).expect("a work directory");
    let database = work.join(WORK_DATABASE);
    std::fs::remove_dir_all(&database).expect("the store of the run is removed");
    fed_with(&source, &database, Change::Nothing, None);
    let (outcome, out) = ran(&migration(&source, &target));
    assert_eq!(outcome, Ok(Outcome::NotSound), "{out}");
    assert!(differs(&out, "the store has 0 rows of the fringe"), "{out}");
    assert!(differs(&out, "the row none of the store"), "{out}");
    let named = out.lines().filter(|line| line.contains("DIFFERS:"));
    assert_eq!(named.count(), 1, "{out}");
    assert!(work.exists() && !target.exists());
}

/// A store that is not its source is not named: the store of an earlier
/// run is held to a source that was changed since, in each of several
/// ways, and each is found by what it is. An item that has another value
/// is found twice: by the read of its node through the reader, and by
/// Merk's record of it, made again from the pages.
#[test]
fn a_store_that_differs_from_its_source_is_found_and_not_named() {
    let item = |byte: u8| Element::new_item(vec![byte; 50]);
    type Change = Box<dyn Fn(&Path)>;
    let changes: Vec<(&str, Change, &[&str])> = vec![
        (
            "an aux record has another value",
            Box::new(|source| raw(source, [0; 32], 'a', &[b'x', 2], b"another value")),
            &["the aux row under the key 7802"],
        ),
        (
            "an aux record more",
            Box::new(|source| raw(source, [0; 32], 'a', b"one more", b"record")),
            &["the store has 5 aux rows, and the survey counted 6"],
        ),
        (
            "an item has another value",
            Box::new(move |source| put(&rocks(source), &[b"a"], &[b'k', 3], item(99))),
            &[
                "/a key 6b03: the value is not the source's",
                "/a key 6b03: Merk's record, made again from the pages, is not the record of \
                 the source",
            ],
        ),
        (
            "an item more",
            Box::new(move |source| put(&rocks(source), &[b"a"], b"one more", item(7))),
            &["/a key 6f6e65206d6f7265: the store holds no such node"],
        ),
        (
            "a record more that no tree links",
            Box::new(|source| {
                let node = raw_record(source, prefix_of(&[b"e"]), b"only");
                raw(source, prefix_of(&[b"e"]), 'd', b"unlinked", &node);
            }),
            &["data rows, and the survey counted"],
        ),
        (
            "a root key more",
            Box::new(|source| raw(source, [0xCD; 32], 'r', b"r", b"of no tree")),
            &["the store has 1 roots rows, and the survey counted 2"],
        ),
        (
            "a meta record more",
            Box::new(|source| raw(source, prefix_of(&[b"a"]), 'm', b"meta", b"record")),
            &["the store has 0 meta rows, and the survey counted 1"],
        ),
    ];
    for (what, change, found) in &changes {
        let dir = tempfile::tempdir().expect("a directory");
        let (source, target) = (dir.path().join("rocksdb"), dir.path().join("pages"));
        small(&source);
        stopped(&migration(&source, &target), "migrate: loaded");
        change(&source);
        let (outcome, out) = ran(&migration(&source, &target));
        assert_eq!(outcome, Ok(Outcome::NotSound), "{what}:\n{out}");
        assert!(
            out.contains("THE TARGET IS NOT ITS SOURCE"),
            "{what}:\n{out}"
        );
        for found in *found {
            assert!(
                differs(&out, found),
                "{what}: no difference {found:?} in:\n{out}"
            );
        }
        let work = work_dir(&target).expect("a work directory");
        assert!(work.exists() && !target.exists(), "{what}");
    }
    assert_eq!(Outcome::NotSound.status(), 3);
}

/// Whether `out` names a difference with the words `found`.
fn differs(out: &str, found: &str) -> bool {
    (out.lines()).any(|line| line.contains("DIFFERS:") && line.contains(found))
}

/// What a run that found a store of pages in its work directory did
/// other than it has to, or `None`. It has to name every kind of
/// difference in `kinds` and no other. With none it ends with the store
/// at the name of the target, and with one it leaves the store in its
/// work directory and says that the target is not sound.
fn not_as_it_has_to(
    kinds: &[&str],
    outcome: &Result<Outcome, String>,
    out: &str,
    work: &Path,
    target: &Path,
) -> Option<String> {
    assert!(
        out.contains("holds a store of pages that an earlier run made"),
        "{out}"
    );
    let named: Vec<&str> = (out.lines())
        .filter(|line| line.contains("DIFFERS:"))
        .collect();
    let each_kind = (kinds.iter()).all(|kind| named.iter().any(|line| line.contains(kind)));
    let no_other = (named.iter()).all(|line| kinds.iter().any(|kind| line.contains(kind)));
    // The store as its maker left it gets its name, and no other.
    let (ends, left) = match kinds.is_empty() {
        true => (Outcome::Done, !work.exists() && target.exists()),
        false => (Outcome::NotSound, work.exists() && !target.exists()),
    };
    if *outcome == Ok(ends) && each_kind && no_other && left {
        if kinds.is_empty() {
            drop(verified(target));
        }
        return None;
    }
    Some(format!(
        "{outcome:?}, the store is where it has to be: {left}, and the run named\n{}",
        named.join("\n")
    ))
}

/// What a [`Changed`] load changes of the pages on their way into the
/// store: one thing, or nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Change {
    /// Nothing: the store is its maker's.
    Nothing,
    /// The first record of the spine whose value lies outside it states
    /// another kind of that value.
    Kind,
    /// The first record that hosts a Merk states another type of tree
    /// for the first Merk it hosts.
    HostedType,
    /// The first record that has a left child states other heights under
    /// that child, each one more, which no read through the reader
    /// shows.
    Heights,
    /// The entry of the root Merk states the type of a tree that sums.
    RootType,
    /// The entry of the root Merk says that it holds no record that no
    /// node links.
    RootUnlinked,
    /// The entry of the tree of flat records states the type of a tree
    /// of nodes, which the record of its host does not.
    EntryType,
    /// The entry of the tree of flat records says that no element hosts
    /// it.
    EntryUnhosted,
    /// The record of a root key that the namespace of the pending-drop
    /// records keeps lies under the prefix of its own subtree.
    RootKeyUnderItsOwn,
    /// The namespace of the pending-drop records has neither its entry
    /// nor its row.
    NoNamespace,
    /// The entry of that namespace states the type of a tree of nodes.
    NamespaceType,
    /// The entry of that namespace says that an element hosts it.
    NamespaceHosted,
    /// The entry of that namespace names a root: the root Merk's.
    NamespaceRoot,
}

/// A load that hands every page on to the load it is over, one of them
/// with what its [`Change`] names changed.
struct Changed<'a, L> {
    load: &'a mut L,
    change: Change,
    /// How many records and rows were changed.
    made: usize,
    /// How many leaves of the flat tree went by.
    leaves: usize,
}

impl<L: Load> Changed<'_, L> {
    /// The leaf of the flat tree, which holds every row of a small
    /// grove, with its rows as the change leaves them.
    fn leaf(&mut self, page: PageNumber, place: Place, leaf: &FlatLeaf<'_>) -> Image {
        self.leaves += 1;
        let (root, namespace) = ([0; 32], *pending_prefix_drops_namespace());
        let (flat_tree, a) = (prefix_of(&[b"m"]), prefix_of(&[b"a"]));
        let rows = leaf.entries().map(|entry| {
            let entry = entry.expect("an entry of a leaf that a builder made");
            let EntryValue::Whole(value) = entry.value else {
                panic!("a row of a small grove lies whole in its leaf");
            };
            ([leaf.prefix(), entry.suffix].concat(), value.to_vec())
        });
        let rows: Vec<(Vec<u8>, Vec<u8>)> = rows.collect();
        let base = rows.iter().find_map(|(key, value)| match Row::of(key) {
            Ok(Row::Namespace { prefix, .. }) if *prefix == root => {
                let entry = NamespaceEntry::read(value).expect("an entry");
                entry.unhosted.and_then(|merk| merk.root)
            }
            _ => None,
        });
        let mut changed = BTreeMap::new();
        for (key, value) in &rows {
            let row = Row::of(key).expect("a row of the format");
            let (key, value) = match (self.change, row) {
                (
                    Change::NoNamespace,
                    Row::Record { prefix, .. } | Row::Namespace { prefix, .. },
                ) if *prefix == namespace => {
                    self.made += 1;
                    continue;
                }
                (
                    Change::RootKeyUnderItsOwn,
                    Row::Record {
                        column: Column::Roots,
                        prefix,
                        generation,
                        key: kept,
                    },
                ) if *prefix == namespace && kept == &kept_root_key(&a)[..] => {
                    let moved = Row::Record {
                        column: Column::Roots,
                        prefix: &a,
                        generation,
                        key: b"r".as_slice(),
                    };
                    self.made += 1;
                    (moved.key().expect("a row of the roots"), value.clone())
                }
                (change, Row::Namespace { prefix, .. }) => {
                    let mut entry = NamespaceEntry::read(value).expect("an entry");
                    let stated = entry;
                    match change {
                        Change::RootType if *prefix == root => entry.tree_type = 1,
                        Change::RootUnlinked if *prefix == root => entry.unlinked = false,
                        Change::EntryType if *prefix == flat_tree => entry.tree_type = 0,
                        Change::EntryUnhosted if *prefix == flat_tree => {
                            entry.unhosted = Some(Unhosted::default());
                        }
                        Change::NamespaceType if *prefix == namespace => entry.tree_type = 0,
                        Change::NamespaceHosted if *prefix == namespace => entry.unhosted = None,
                        Change::NamespaceRoot if *prefix == namespace => {
                            entry.unhosted = Some(Unhosted {
                                root: base,
                                own_value_pages: false,
                            });
                        }
                        _ => {}
                    }
                    self.made += usize::from(entry != stated);
                    let mut value = Vec::new();
                    entry.write(&mut value).expect("an entry");
                    (key.clone(), value)
                }
                _ => (key.clone(), value.clone()),
            };
            changed.insert(key, value);
        }
        let first = changed.keys().next().expect("a row");
        let last = changed.keys().next_back().expect("a row");
        let shared = &first[..flat::common_prefix_len(first, last)];
        let mut builder = FlatLeafBuilder::new(page, shared).expect("a leaf");
        for (key, value) in &changed {
            let pushed = builder.push(key, &EntryValue::Whole(value));
            pushed.expect("the row fits in the leaf");
        }
        builder.finish(place).expect("the leaf is whole")
    }
}

impl<L: Load> Places for Changed<'_, L> {
    fn number(&mut self) -> Result<PageNumber, StoreError> {
        self.load.number()
    }

    fn place(&mut self) -> Result<Place, StoreError> {
        self.load.place()
    }

    fn places(&mut self, count: usize) -> Result<Vec<Place>, StoreError> {
        self.load.places(count)
    }
}

impl<L: Load> Load for Changed<'_, L> {
    fn write(&mut self, page: PageNumber, place: Place, image: &Image) -> Result<(), StoreError> {
        if let Ok(leaf) = FlatLeaf::from_opened(image) {
            let image = self.leaf(page, place, &leaf);
            return self.load.write(page, place, &image);
        }
        let of_the_spine = matches!(
            self.change,
            Change::Kind | Change::HostedType | Change::Heights
        );
        let spine = match SpinePage::from_opened(image) {
            Ok(spine) if of_the_spine && self.made == 0 => spine,
            _ => return self.load.write(page, place, image),
        };
        let mut builder = SpineBuilder::new(page);
        for node in spine.nodes() {
            let (slot, mut node) = node.expect("a record of a page that a builder made");
            let mut merks: Vec<HostedMerk> = Vec::new();
            match (self.made, self.change, node.value, node.left, node.hosting) {
                (0, Change::Kind, Value::Outside { page, len, kind }, ..) => {
                    let kind = ValueKind([kind.0[0], !kind.0[1]]);
                    node.value = Value::Outside { page, len, kind };
                    self.made += 1;
                }
                (0, Change::Heights, _, Some(mut left), _) => {
                    left.heights = Heights {
                        left: left.heights.left + 1,
                        right: left.heights.right + 1,
                    };
                    node.left = Some(left);
                    self.made += 1;
                }
                (0, Change::HostedType, _, _, Hosting::Merks(hosted)) => {
                    merks = hosted.iter().collect();
                    merks[0].tree_type = u8::from(merks[0].tree_type == 0);
                    self.made += 1;
                }
                _ => {}
            }
            if let Some(merks) = HostedMerks::new(&merks) {
                node.hosting = Hosting::Merks(merks);
            }
            builder
                .push(slot, &node)
                .expect("the record fits as before");
        }
        let image = builder.finish(place).expect("the page is whole");
        self.load.write(page, place, &image)
    }
}

/// Makes a store of pages of the grove in `source` at `database` with
/// the feeder of the test kit, through a load that makes `change`.
fn fed_through(source: &Path, database: &Path, change: Change) {
    fed_with(source, database, change, Some(PAGE_FRINGE));
}

/// The same, with the rows of a fringe of `fringe` prefixes an end, or
/// with no row of a fringe.
fn fed_with(source: &Path, database: &Path, change: Change, fringe: Option<usize>) {
    let db = rocks(source);
    let making = Store::make(Arc::new(StdVfs), database, StoreOptions::default());
    let mut making = making.expect("a making");
    let mut changed = Changed {
        load: &mut making,
        change,
        made: 0,
        leaves: 0,
    };
    let fed = feed(
        &db,
        GroveVersion::latest(),
        &mut changed,
        BulkParams::DEFAULT,
        90,
        fringe,
    );
    let fed = fed.expect("the grove is fed");
    // The namespace goes with its entry and the one row it has.
    let made = match change {
        Change::Nothing => 0,
        Change::NoNamespace => 2,
        _ => 1,
    };
    assert_eq!((changed.made, changed.leaves), (made, 1), "{change:?}");
    let first = First {
        covers: CommitVersion::EMPTY,
        counter: fed.counter,
        flat_root: fed.flat_root,
    };
    drop(making.finish(first).expect("the store is made"));
}

/// A whole store in the work directory is held to what the engine reads
/// of it, whoever made it. The feeder of the test kit makes a store of
/// pages of the same grove, in which a subtree has a record of its root
/// key and the root Merk a record that no node links. A run that finds
/// that store in its work directory holds it to the source and gives it
/// its name. Then one thing is changed in the pages on their way into
/// the store, in a store for each: what a record states of the kind of
/// its value, of the type of a tree it hosts, or of the heights under a
/// child; what the entry of the root Merk says of its type, or of
/// records that no node links; what the entry of a hosted tree says of
/// its type, or of its host; where the record of a root key lies; and
/// whether the namespace of the pending-drop records is there, with
/// what type, hosted by what, and with what root. A run that finds such
/// a store names every kind of difference that the change brings, and no
/// other, and does not give the store its name.
#[test]
fn a_store_that_another_maker_left_is_held_to_what_the_engine_reads_of_it() {
    let a = prefix_of(&[b"a"]);
    let under_its_own = format!(
        "the roots row under the key 72 of the prefix {} lies where the engine keeps no \
         root-key record",
        hex::encode(a)
    );
    let of_the_root = "the entry of the root Merk does not state the type of its tree";
    let of_a_host = "is not what the element and the rows of the subtree say";
    let not_entered = "the namespace of the pending-drop records is not as the engine enters it";
    let of_its_value = "the kind that the record states of its value is not the first two bytes";
    let made_again = "Merk's record, made again from the pages, is not the record of the source";
    let says_unhosted = "is one that no element hosts, and a record of the spine hosts it";
    let says_hosted = "is one that an element hosts, and no record of the spine hosts it";
    let no_entry = "the namespace of the pending-drop records has no entry";
    // What a root key under the prefix of its own subtree brings with it:
    // the source has no such record there for the engine, the subtree has
    // a row under another generation than its host states and no entry,
    // and the entry of the namespace names a column that has no row.
    let not_of_the_source = format!(
        "the roots row under the key 72 of the prefix {} is not the record of the source",
        hex::encode(a)
    );
    let rows_and_no_entry = "has rows and no entry among the namespaces";
    let not_its_columns = "does not name the generation and the columns of its rows";
    let a_row_less = "the store has 1 roots rows, and the survey counted 2";
    // What an entry of the namespace that names a root brings with it: a
    // Merk with a root has a node, which is a record of the data line, so
    // the walk that makes the fringe of the store's pages has the prefix
    // of the namespace at both ends of that line, and the rows of the
    // store have it at neither.
    let other_rows = "rows of the fringe, and a walk of its pages makes";
    let moved: [&str; 5] = [
        under_its_own.as_str(),
        not_of_the_source.as_str(),
        of_a_host,
        rows_and_no_entry,
        not_its_columns,
    ];
    let changes: [(Change, &[&str]); 13] = [
        (Change::Nothing, &[]),
        (Change::Kind, &[of_its_value]),
        (Change::HostedType, &[of_a_host]),
        (Change::Heights, &[made_again]),
        (Change::RootType, &[of_the_root]),
        (Change::RootUnlinked, &[of_the_root]),
        (Change::EntryType, &[of_a_host]),
        (Change::EntryUnhosted, &[of_a_host, says_unhosted]),
        (Change::RootKeyUnderItsOwn, &moved),
        (Change::NoNamespace, &[no_entry, a_row_less]),
        (Change::NamespaceType, &[not_entered]),
        (Change::NamespaceHosted, &[says_hosted]),
        (Change::NamespaceRoot, &[not_entered, other_rows]),
    ];
    let mut wrong = Vec::new();
    for (change, kinds) in changes {
        let dir = tempfile::tempdir().expect("a directory");
        let (source, target) = (dir.path().join("rocksdb"), dir.path().join("pages"));
        small(&source);
        raw(&source, a, 'r', b"r", b"k\x07");
        let node = raw_record(&source, prefix_of(ROOT), b"a");
        raw(&source, prefix_of(ROOT), 'd', b"unlinked", &node);
        // The work directory of a run, with the other store in the place
        // of the one that the run made.
        stopped(&migration(&source, &target), "migrate: loaded");
        let work = work_dir(&target).expect("a work directory");
        let database = work.join(WORK_DATABASE);
        std::fs::remove_dir_all(&database).expect("the store of the run is removed");
        fed_through(&source, &database, change);

        let (outcome, out) = ran(&migration(&source, &target));
        if let Some(other) = not_as_it_has_to(kinds, &outcome, &out, &work, &target) {
            wrong.push(format!("{change:?}: {other}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// What reads a store of pages for the measurements and the runs of the
/// test kit reads a migrated store as it reads one that the feeder made:
/// the root Merk by its entry among the namespaces, and from it every
/// Merk below, with the store's counter. Of one grove the two entries
/// state the same type, columns and unlinked flag of the root Merk, the
/// two forests hold as many nodes, and the nodes that host nothing have
/// the same keys and values. A measurement of the pages from that entry
/// holds every record of both to Merk's own record of its node in the
/// source, and counts the same pages on the way of each get.
#[test]
fn what_reads_a_fed_store_for_a_measurement_reads_a_migrated_one() {
    let dir = tempfile::tempdir().expect("a directory");
    let (source, migrated) = (dir.path().join("rocksdb"), dir.path().join("pages"));
    small(&source);
    let (outcome, out) = ran(&migration(&source, &migrated));
    assert_eq!(outcome, Ok(Outcome::Done), "{out}");
    let fed = dir.path().join("fed");
    fed_through(&source, &fed, Change::Nothing);

    let read = |at: &Path| {
        let store = verified(at);
        let view = store.view();
        let head = view.table().head();
        let base = base_of(&view, head.flat_root).expect("the entry of the root Merk");
        let forest = forest_of(&view, head.flat_root, head.counter).expect("a forest");
        assert!(base.root.is_some(), "{}", at.display());
        assert_eq!(forest.len() as u64, NODES, "{}", at.display());
        let values = gets(&forest).into_iter().map(|node| {
            let place = forest.place(node).expect("a node of the pages has a place");
            let value = value_at(&view, place).expect("its value");
            (forest.key(node).to_vec(), value)
        });
        let mut values: Vec<(Vec<u8>, Vec<u8>)> = values.collect();
        values.sort();
        let db = rocks(&source);
        let placed = Placed {
            root: base.root,
            own_value_pages: base.own_value_pages,
        };
        let held_to = Some((&db, GroveVersion::latest()));
        let measured = measure_at(&view, placed, head.flat_root, Some(NODES), held_to);
        let measured = measured.expect("the pages are the grove");
        assert_eq!(measured.held_to_the_source, NODES, "{}", at.display());
        assert!(measured.root_hash_held, "{}", at.display());
        let row = base.row;
        (
            (row.tree_type, row.columns, row.unlinked),
            values,
            measured.ways_of_gets,
        )
    };
    let (of_migrated, of_fed) = (read(&migrated), read(&fed));
    // The seven trees of nodes and the tree of flat records host.
    assert_eq!(of_migrated.1.len() as u64, NODES - 8);
    assert_eq!(of_migrated.2.values().sum::<u64>(), NODES - 8);
    assert_eq!(of_migrated, of_fed);
}

/// Makes at `to` a store of the pages of the store at `from`, each under
/// its number and at its place, with the entry of the namespace `prefix`
/// as `change` leaves it. `change` is given the place of the root of the
/// root Merk with the entry. Returns whether the entry is another than
/// it was.
fn copied(
    from: &Path,
    to: &Path,
    prefix: [u8; 32],
    change: fn(&mut NamespaceEntry, Option<NodePlace>),
) -> bool {
    let store = verified(from);
    let view = store.view();
    let head = view.table().head();
    let base = base_of(&view, head.flat_root).expect("the entry of the root Merk");
    // The pages that a load wrote. The others are the store's own, and a
    // making writes its own.
    let written = view.numbers().filter(|number| {
        let kind = PageKind::from_code(view.page(*number).expect("a page")[0]);
        matches!(
            kind,
            Ok(PageKind::Spine
                | PageKind::Long
                | PageKind::LongIndex
                | PageKind::FlatLeaf
                | PageKind::FlatBranch
                | PageKind::ValueOwn
                | PageKind::ValueShared)
        )
    });
    let written: Vec<(PageNumber, Place)> = written
        .map(|number| (number, view.table().place(number).expect("a place")))
        .collect();
    let making = Store::make(Arc::new(StdVfs), to, StoreOptions::default());
    let mut making = making.expect("a making");
    // A making gives numbers and places in their order: it is asked for
    // them until it gave every one that the store has a page under.
    let last = written.iter().map(|(number, _)| *number).max();
    let last = last.expect("a page");
    while making.number().expect("a number") < last {}
    let mut places: BTreeSet<Place> = written.iter().map(|(_, place)| *place).collect();
    for _ in 0..2 * written.len() + 64 {
        if places.is_empty() {
            break;
        }
        places.remove(&making.place().expect("a place"));
    }
    assert!(places.is_empty(), "a making gives the places of a store");

    let (mut found, mut other) = (0, false);
    for (number, place) in written {
        let image = view.page(number).expect("a page");
        // The leaf that holds the entry is made again with the entry as
        // it is changed, and every other page is given as it is.
        let leaf = FlatLeaf::from_opened(&image).ok().filter(|leaf| {
            leaf.entries().any(|entry| {
                let entry = entry.expect("an entry of a leaf that a builder made");
                let key = [leaf.prefix(), entry.suffix].concat();
                matches!(Row::of(&key), Ok(Row::Namespace { prefix: of, .. }) if *of == prefix)
            })
        });
        let Some(leaf) = leaf else {
            making.write(number, place, &image).expect("the page");
            continue;
        };
        let mut builder = FlatLeafBuilder::new(number, leaf.prefix()).expect("a leaf");
        let mut stated = Vec::new();
        for entry in leaf.entries() {
            let entry = entry.expect("an entry of a leaf that a builder made");
            let key = [leaf.prefix(), entry.suffix].concat();
            let of_it = matches!(
                Row::of(&key),
                Ok(Row::Namespace { prefix: of, .. }) if *of == prefix
            );
            let value = match (of_it, entry.value) {
                (true, EntryValue::Whole(value)) => {
                    let was = NamespaceEntry::read(value).expect("an entry");
                    let mut entry = was;
                    change(&mut entry, base.root);
                    stated.clear();
                    entry.write(&mut stated).expect("an entry");
                    found += 1;
                    other = entry != was;
                    EntryValue::Whole(&stated)
                }
                (_, value) => value,
            };
            let pushed = builder.push_suffix(entry.suffix, &value);
            pushed.expect("the entry fits in its leaf");
        }
        let image = builder.finish(place).expect("the leaf is whole");
        making.write(number, place, &image).expect("the leaf");
    }
    assert_eq!(found, 1, "the store has one entry of the namespace");
    let first = First {
        covers: head.covers,
        counter: head.counter,
        flat_root: head.flat_root,
    };
    drop(making.finish(first).expect("the store is made"));
    other
}

/// What an entry among the namespaces says of the records of its Merk
/// that no node links, and what the entry of a prefix that no element
/// leads to says, is held of a store that a run finds in its work
/// directory. The store is the run's own: of a grove in which a Merk
/// that an element hosts has a record that no node links, made with the
/// records under the prefixes that no element leads to carried. It is
/// made again page by page, as it is and with one entry changed:
///
/// - the entry of the hosted Merk says that it holds no such record, and
///   the entry of the tree of flat records that it holds one;
/// - the entry of a carried prefix with a data record states another
///   type of tree, says that it holds no such record, names a root, or
///   says that every value of its Merk lies in value pages of its own;
/// - the entry of a carried prefix with an aux record alone states the
///   type of a tree.
///
/// The run gives the store that is as it was its name. Of each other it
/// names that kind of difference and no other, and leaves the store in
/// its work directory.
#[test]
fn a_store_with_another_word_in_the_entry_of_a_hosted_merk_or_of_a_carried_prefix_is_not_named() {
    type Other = fn(&mut NamespaceEntry, Option<NodePlace>);
    let (a, flat_tree) = (prefix_of(&[b"a"]), prefix_of(&[b"m"]));
    let (gone, aux_alone) = (prefix_of(GONE), [0xAB; 32]);
    let of_a_host = "is not what the element and the rows of the subtree say";
    let of_a_carried =
        "which no element leads to, has a root, or does not state the type of its tree";
    let changes: [(&str, [u8; 32], Other, &[&str]); 8] = [
        ("the store as it was", a, |_, _| (), &[]),
        (
            "a hosted Merk with such a record: none",
            a,
            |entry, _| entry.unlinked = false,
            &[of_a_host],
        ),
        (
            "the tree of flat records: such a record",
            flat_tree,
            |entry, _| entry.unlinked = true,
            &[of_a_host],
        ),
        (
            "a carried prefix: another type",
            gone,
            |entry, _| entry.tree_type ^= 1,
            &[of_a_carried],
        ),
        (
            "a carried prefix: no such record",
            gone,
            |entry, _| entry.unlinked = false,
            &[of_a_carried],
        ),
        (
            "a carried prefix: a root",
            gone,
            |entry, root| {
                entry.unhosted = Some(Unhosted {
                    root,
                    own_value_pages: false,
                });
            },
            &[of_a_carried],
        ),
        (
            "a carried prefix: value pages of its own",
            gone,
            |entry, _| {
                entry.unhosted = Some(Unhosted {
                    root: None,
                    own_value_pages: true,
                });
            },
            &[of_a_carried],
        ),
        (
            "a carried prefix with an aux record alone: the type of a tree",
            aux_alone,
            |entry, _| entry.tree_type = 0,
            &[of_a_carried],
        ),
    ];
    let mut wrong = Vec::new();
    for (what, prefix, change, kinds) in changes {
        let dir = tempfile::tempdir().expect("a directory");
        let (source, target) = (dir.path().join("rocksdb"), dir.path().join("pages"));
        with_orphans(&source);
        let node = raw_record(&source, a, &[b'k', 7]);
        raw(&source, a, 'd', b"left behind", &node);
        let carried = Migration {
            unreachable: Unreachable::Carry,
            ..migration(&source, &target)
        };
        // The work directory of a run, with the copy in the place of the
        // store that the run made.
        stopped(&carried, "migrate: loaded");
        let work = work_dir(&target).expect("a work directory");
        let database = work.join(WORK_DATABASE);
        let copy = dir.path().join("copy");
        let other = copied(&database, &copy, prefix, change);
        assert_eq!(other, !kinds.is_empty(), "{what}");
        std::fs::remove_dir_all(&database).expect("the store of the run is removed");
        std::fs::rename(&copy, &database).expect("the copy takes its place");

        let (outcome, out) = ran(&carried);
        if let Some(other) = not_as_it_has_to(kinds, &outcome, &out, &work, &target) {
            wrong.push(format!("{what}: {other}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A work directory that holds the database of the other kind of target
/// is refused by name, and nothing in it is changed: today's database by
/// a run that makes a store of pages, and a store of pages by a run that
/// makes today's database.
#[test]
fn a_work_directory_of_the_other_kind_of_target_is_refused_by_name() {
    let dir = tempfile::tempdir().expect("a directory");
    let source = dir.path().join("rocksdb");
    small(&source);
    let today = |target: &Path| Migration {
        trial_page_store: false,
        ..migration(&source, target)
    };

    let target = dir.path().join("first-today");
    stopped(&today(&target), "migrate: loaded");
    let work = work_dir(&target).expect("a work directory");
    let before = listing(&work);
    let (outcome, out) = ran(&migration(&source, &target));
    let refused = outcome.expect_err("today's database in the work directory");
    assert!(refused.contains("--trial-page-store"), "{refused}\n{out}");
    assert!(
        refused.contains("Remove that directory"),
        "{refused}\n{out}"
    );
    assert_eq!(listing(&work), before, "the work directory is as it was");
    assert!(!target.exists());

    let target = dir.path().join("first-pages");
    stopped(&migration(&source, &target), "migrate: loaded");
    let work = work_dir(&target).expect("a work directory");
    let before = listing(&work);
    let (outcome, out) = ran(&today(&target));
    let refused = outcome.expect_err("a store of pages in the work directory");
    assert!(
        refused.contains("holds a store of pages"),
        "{refused}\n{out}"
    );
    assert_eq!(listing(&work), before, "the work directory is as it was");
    assert!(!target.exists());
}

/// A LigninDB database is no source: today's database and a store of
/// pages are each refused by name, with nothing made.
#[test]
fn a_lignindb_database_as_the_source_is_refused_by_name() {
    let dir = tempfile::tempdir().expect("a directory");
    let (source, pages) = (dir.path().join("rocksdb"), dir.path().join("pages"));
    small(&source);
    let (outcome, out) = ran(&migration(&source, &pages));
    assert_eq!(outcome, Ok(Outcome::Done), "{out}");
    let today = dir.path().join("today");
    let made = Migration {
        trial_page_store: false,
        ..migration(&source, &today)
    };
    let (outcome, out) = ran(&made);
    assert_eq!(outcome, Ok(Outcome::Done), "{out}");

    for old in [&today, &pages] {
        let target = dir.path().join("again");
        let (outcome, out) = ran(&migration(old, &target));
        let refused = outcome.expect_err("a LigninDB database as the source");
        assert!(
            refused.contains("this command reads a RocksDB database alone"),
            "{}: {refused}\n{out}",
            old.display()
        );
        let work = work_dir(&target).expect("a work directory");
        assert!(!work.exists() && !target.exists(), "nothing was made");
    }
}

/// The directory of the target on a simulated device.
const ON_DEVICE: &str = "/pages";

/// A migration of `source` into a store of pages on `device`.
fn on(device: &SimVfs, source: &Path) -> Migration {
    let options = Options {
        vfs: Arc::new(device.clone()),
        ..Options::default()
    };
    Migration {
        options,
        ..migration(source, Path::new(ON_DEVICE))
    }
}

/// What `dir` on `device` is: a store of pages that opens and verifies,
/// or no store.
fn whole_or_none(device: &SimVfs, dir: &Path) -> bool {
    let vfs: Arc<dyn Vfs> = Arc::new(device.clone());
    match Store::open(vfs, dir, StoreOptions::default()) {
        Ok(store) => {
            store.verify().expect("a store that opens verifies");
            true
        }
        Err(StoreError::NoStore | StoreError::Unfinished) => false,
        Err(other) => panic!("{} is neither a store nor none: {other}", dir.display()),
    }
}

/// The power goes off after every change that the run makes on the
/// device of the target, one run for each. What it leaves is no store or
/// a whole one, in the work directory and at the target, and the same
/// command then makes the store, or finds it at its name.
#[test]
fn a_power_cut_at_every_change_of_the_run_leaves_no_store_or_a_whole_one() {
    let dir = tempfile::tempdir().expect("a directory");
    let source = dir.path().join("rocksdb");
    small(&source);
    let target = Path::new(ON_DEVICE);
    let work = work_dir(target).expect("a work directory");
    let database = work.join(WORK_DATABASE);

    let whole = SimVfs::new(SimConfig::new(0));
    let (outcome, out) = ran(&on(&whole, &source));
    assert_eq!(outcome, Ok(Outcome::Done), "{out}");
    // The changes of the run alone: an open of the store makes changes
    // of its own.
    let changes = whole.stats().changes;
    assert!(changes > 20, "{changes} changes");
    assert!(whole_or_none(&whole, target), "the target is a store");

    let (mut none, mut unnamed, mut named, mut made_again, mut held) = (0, 0, 0, 0, 0);
    for after in 1..=changes {
        let device = SimVfs::new(SimConfig::new(after));
        device.crash_at(CrashPoint::AfterChange(after));
        let (outcome, out) = ran(&on(&device, &source));
        // Every run makes the same changes, so each is cut: the last
        // one after its last change, which is the removal of the work
        // directory.
        assert!(
            device.is_powered_off(),
            "after {after} of {changes}: {outcome:?}\n{out}"
        );
        let cut = device.crash(after);
        // What the cut left: a store at one of the two places, or none.
        // It is looked at on a copy of the device, since an open of a
        // store changes what it opens.
        let seen = cut.crash(after);
        let at_target = whole_or_none(&seen, target);
        let in_work = whole_or_none(&seen, &database);
        assert!(!(at_target && in_work), "after {after}: two stores");
        match (at_target, in_work) {
            (true, _) => named += 1,
            (_, true) => unnamed += 1,
            _ => none += 1,
        }
        // The same command, once more.
        let (outcome, out) = ran(&on(&cut, &source));
        match outcome {
            Ok(Outcome::Done) => {
                assert!(!at_target, "after {after}:\n{out}");
                assert_eq!(word(&out, "migrate: compared", "differing"), 0, "{out}");
                made_again += u64::from(out.contains("migrate: loaded"));
                held += u64::from(out.contains("that an earlier run made"));
                // A store that was whole is held to the source, and none
                // is made in its place.
                assert_eq!(
                    in_work,
                    !out.contains("migrate: loaded"),
                    "after {after}:\n{out}"
                );
            }
            Err(refused) => {
                let there = "a database that a migration left at the target is whole";
                assert!(
                    at_target && refused.contains(there),
                    "after {after}: {refused}\n{out}"
                );
            }
            other => panic!("after {after}: {other:?}\n{out}"),
        }
        assert!(
            whole_or_none(&cut, target),
            "after {after}: the target is a store"
        );
        assert!(!whole_or_none(&cut, &database), "after {after}: one store");
    }
    println!(
        "{changes} changes, a cut after each: {none} left no store, {unnamed} a whole store \
         with no name, {named} the store at its name; {made_again} second runs made the store \
         again, {held} held the store that was there"
    );
    assert!(
        none > 0 && unnamed > 0 && named > 0,
        "every kind of state was met"
    );
    assert!(made_again > 0 && held > 0);
}

/// A device that is full ends the run with the status of a migration
/// that is not complete, at whichever step it fills, and leaves no store
/// or a whole one. Once there is room the same command ends with the
/// store at the target.
#[test]
fn a_full_device_stops_the_run_and_the_same_command_ends_it_once_there_is_room() {
    let dir = tempfile::tempdir().expect("a directory");
    let source = dir.path().join("rocksdb");
    small(&source);
    let target = Path::new(ON_DEVICE);
    let database = work_dir(target)
        .expect("a work directory")
        .join(WORK_DATABASE);
    let whole = SimVfs::new(SimConfig::new(0));
    let (outcome, out) = ran(&on(&whole, &source));
    assert_eq!(outcome, Ok(Outcome::Done), "{out}");
    let used = whole.used_bytes();
    assert_eq!(Outcome::IncompleteMigration.status(), 4);

    let (mut stopped, mut made_again, mut held) = (0, 0, 0);
    for capacity in (0..=used).step_by((used / 64).max(1) as usize) {
        let device = SimVfs::new(SimConfig::new(capacity));
        device.set_capacity(Some(capacity));
        let (outcome, out) = ran(&on(&device, &source));
        match outcome {
            Ok(Outcome::IncompleteMigration) => {
                assert!(out.contains("IS FULL"), "{out}");
                assert!(
                    out.contains("it makes the store of pages again from its first page"),
                    "{out}"
                );
                stopped += 1;
            }
            // The device had room for all of it.
            Ok(Outcome::Done) => {}
            // The store has its name, and the name was not made durable.
            Err(named) if named.contains("could not be made durable") => {}
            other => panic!("a device of {capacity} bytes: {other:?}\n{out}"),
        }
        let seen = device.crash(capacity);
        let stores = [target, database.as_path()].map(|dir| whole_or_none(&seen, dir));
        assert!(
            stores != [true, true],
            "a device of {capacity} bytes: two stores"
        );

        device.set_capacity(None);
        let (outcome, out) = ran(&on(&device, &source));
        let there = "a database that a migration left at the target is whole";
        match outcome {
            Ok(Outcome::Done) => {
                made_again += u64::from(out.contains("migrate: loaded"));
                held += u64::from(out.contains("that an earlier run made"));
                assert_eq!(word(&out, "migrate: compared", "differing"), 0, "{out}");
            }
            Err(refused) if refused.contains(there) => {}
            other => panic!("after a device of {capacity} bytes: {other:?}\n{out}"),
        }
        assert!(
            whole_or_none(&device, target),
            "{capacity}: the target is a store"
        );
    }
    println!(
        "{stopped} devices of up to {used} bytes were full: {made_again} second runs made the \
         store again, {held} held the store that was there"
    );
    assert!(
        stopped >= 8 && made_again > 0,
        "{stopped} devices were full"
    );
}

/// One trace of the corpus: its grove version, its name and its
/// operations.
struct Trace {
    version: &'static GroveVersion,
    name: String,
    ops: Vec<Op>,
}

fn corpus() -> Vec<Trace> {
    let planned = GROVE_VERSIONS.iter().flat_map(plan::standard);
    let traces = planned.map(|planned| {
        let spec = planned.spec;
        let ops = (spec.segments.iter())
            .flat_map(|segment| segment.source.ops(spec.seed).collect::<Vec<_>>())
            .collect();
        Trace {
            version: spec.grove_version,
            name: spec.name,
            ops,
        }
    });
    traces.collect()
}

/// What the migrations of the corpus' groves came to, summed.
#[derive(Debug, Default)]
struct Went {
    migrated: u64,
    refused_by_the_survey: u64,
    nodes: u64,
    rows: u64,
    unlinked: u64,
    root_keys: u64,
    drained: u64,
    left_hashes: u64,
    at_insert: u64,
    stated: u64,
    orphan_prefixes: u64,
}

impl Went {
    fn add(&mut self, other: &Went) {
        self.migrated += other.migrated;
        self.refused_by_the_survey += other.refused_by_the_survey;
        self.nodes += other.nodes;
        self.rows += other.rows;
        self.unlinked += other.unlinked;
        self.root_keys += other.root_keys;
        self.drained += other.drained;
        self.left_hashes += other.left_hashes;
        self.at_insert += other.at_insert;
        self.stated += other.stated;
        self.orphan_prefixes += other.orphan_prefixes;
    }
}

/// Runs the first `cut` operations of `trace` on RocksDB, drains what is
/// pending, and migrates the grove into a store of pages. `None` says
/// that the grove is not at rest there.
fn grove_of(
    trace: &Trace,
    cut: usize,
    scratch: &Path,
    went: &mut Went,
) -> Result<Option<()>, String> {
    let dir = tempfile::Builder::new()
        .prefix("lignin-migrate-pages-")
        .tempdir_in(scratch)
        .map_err(|error| error.to_string())?;
    let (source, target) = (dir.path().join("rocksdb"), dir.path().join("pages"));
    let version = trace.version;
    {
        let db = Rocks::open_with_engine(&source).map_err(|error| error.to_string())?;
        let mut runner = Runner::new(&db, version).map_err(|error| error.to_string())?;
        for (step, op) in trace.ops[..cut].iter().enumerate() {
            (runner.step(op)).map_err(|error| format!("step {step} on RocksDB: {error}"))?;
        }
        if runner.transactions().snapshot().is_some() {
            return Ok(None);
        }
        drop(runner);
        let drained = db.flush_pending_prefix_drops(version);
        let drained = drained.map_err(|error| format!("the drain: {error}"))?;
        went.drained += drained.reclaimed_records;
        if drained.skipped_live + drained.unresolved_records > 0 {
            return Err(format!("a drop was not drained: {drained:?}"));
        }
    }
    let (outcome, out) = ran(&migration(&source, &target));
    match outcome {
        Ok(Outcome::Done) => {}
        // What refuses the source for today's store refuses it here.
        Err(refused) if refused.contains("holds what a migration does not carry") => {
            went.refused_by_the_survey += 1;
            return Ok(Some(()));
        }
        other => return Err(format!("{other:?}\n{out}")),
    }
    let compared = |name| word(&out, "migrate: compared", name);
    if compared("differing") != 0 || compared("nodes") != word(&out, "migrate: survey", "nodes") {
        return Err(out);
    }
    went.migrated += 1;
    went.nodes += compared("nodes");
    went.rows += ["data_rows", "aux", "root_keys", "meta"]
        .map(compared)
        .iter()
        .sum::<u64>();
    went.root_keys += compared("root_keys");
    went.unlinked += word(&out, "migrate: loaded", "unlinked");
    went.left_hashes += compared("left_hashes");
    went.at_insert += compared("at_insert");
    went.stated += [
        "stated_references",
        "stated_flat_trees",
        "stated_no_element",
    ]
    .map(compared)
    .iter()
    .sum::<u64>();
    went.orphan_prefixes += word(&out, "migrate: survey", "orphan_prefixes");
    let store = Store::open(Arc::new(StdVfs), &target, StoreOptions::default());
    let store = store.map_err(|error| format!("the target does not open: {error}"))?;
    store
        .verify()
        .map_err(|error| format!("the target does not verify: {error}"))?;
    Ok(Some(()))
}

/// Every trace of the corpus on every grove version, at its middle and
/// at its end: the grove that RocksDB holds there, with what was pending
/// drained, is made into a store of pages that is its source, record by
/// record and hash by hash, with its root hash.
#[test]
fn every_grove_of_the_corpus_becomes_a_store_of_pages_that_is_its_source() {
    let traces = corpus();
    assert!(!traces.is_empty());
    let scratch = tempfile::tempdir().expect("a directory");
    let plan: Vec<(usize, usize)> = (0..traces.len())
        .flat_map(|trace| [(trace, traces[trace].ops.len() / 2), (trace, usize::MAX)])
        .collect();
    let next = AtomicUsize::new(0);
    let ended = Mutex::new((Went::default(), Vec::new()));
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get().min(8));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let worker = || loop {
                let at = next.fetch_add(1, Ordering::Relaxed);
                let Some((trace, wanted)) = plan.get(at) else {
                    break;
                };
                let trace = &traces[*trace];
                let commits = trace.ops.iter().enumerate();
                let commits = commits.filter(|(_, op)| matches!(op, Op::Commit));
                let places: Vec<usize> = commits.map(|(at, _)| at + 1).collect();
                // The first place at or after the wanted one where the
                // grove is at rest, or the last before it.
                let after = places.iter().filter(|place| **place >= *wanted);
                let before = places.iter().rev().filter(|place| **place < *wanted);
                let mut went = Went::default();
                let mut failed = None;
                let mut done = false;
                for cut in after.chain(before).copied() {
                    let version = trace.version.protocol_version;
                    let name = format!("v{version} {} at {cut}", trace.name);
                    match grove_of(trace, cut, scratch.path(), &mut went) {
                        Ok(None) => continue,
                        Ok(Some(())) => {}
                        Err(what) => failed = Some(format!("{name}: {what}")),
                    }
                    done = true;
                    break;
                }
                if !done {
                    failed = Some(format!(
                        "{}: no place where its grove is at rest",
                        trace.name
                    ));
                }
                let mut ended = ended.lock().expect("no worker panics");
                ended.0.add(&went);
                ended.1.extend(failed);
            };
            std::thread::Builder::new()
                .stack_size(STACK_BYTES)
                .spawn_scoped(scope, worker)
                .expect("a thread");
        }
    });
    let (went, failed) = ended.into_inner().expect("no worker panics");
    println!(
        "{} groves of {} traces: {went:?}; {} failed",
        plan.len(),
        traces.len(),
        failed.len()
    );
    assert!(failed.is_empty(), "{}", failed.join("\n"));
    assert!(
        went.migrated > 0 && went.nodes > 0 && went.rows > 0,
        "{went:?}"
    );
}
