//! Commitment tree integration tests
//!
//! Tests for CommitmentTree (BulkAppendTree + Sinsemilla Frontier) as a GroveDB
//! subtree type.

use grovedb_commitment_tree::{
    serialize_ciphertext, Anchor, CommitmentFrontier, DashMemo, NoteBytesData,
    TransmittedNoteCiphertext,
};
use grovedb_merk::proofs::{
    query::{QueryItem, SubqueryBranch},
    Query,
};
use grovedb_version::version::GroveVersion;

use crate::{
    batch::QualifiedGroveDbOp,
    operations::delete::DeleteOptions,
    tests::{common::EMPTY_PATH, make_empty_grovedb},
    Element, Error, GroveDb, PathQuery, SizedQuery,
};

#[cfg(feature = "unsafe-dump-load")]
use grovedb_commitment_tree::CommitmentTree;
#[cfg(feature = "unsafe-dump-load")]
use grovedb_path::SubtreePath;
#[cfg(feature = "unsafe-dump-load")]
use grovedb_storage::{rocksdb_storage::RocksDbStorage, RawIterator, Storage, StorageContext};
#[cfg(feature = "unsafe-dump-load")]
use rocksdb::{Options, SstFileWriter};
#[cfg(feature = "unsafe-dump-load")]
use tempfile::TempDir;

/// Default chunk power for tests (2^10 = 1024, large enough that compaction
/// doesn't happen in most tests with only a few items).
const TEST_CHUNK_POWER: u8 = 10;

// ---------------------------------------------------------------------------
// Helper: generate a deterministic 32-byte cmx from an index
// ---------------------------------------------------------------------------
fn test_cmx(index: u8) -> [u8; 32] {
    let mut bytes = [0u8; 32];
    bytes[0] = index;
    // Ensure the bytes represent a valid Pallas field element by clearing the
    // top bit (Pallas modulus < 2^255).
    bytes[31] &= 0x7f;
    bytes
}

/// Generate a deterministic 32-byte rho (nullifier) from an index.
fn test_rho(index: u8) -> [u8; 32] {
    let mut bytes = [0u8; 32];
    bytes[0] = index;
    bytes[1] = 0xAA; // distinguishes rho from cmx/ciphertext
    bytes
}

/// Generate a deterministic 32-byte cv_net (value commitment) from an index.
fn test_cv_net(index: u8) -> [u8; 32] {
    let mut bytes = [0u8; 32];
    bytes[0] = index;
    bytes[1] = 0xCC; // distinguishes cv_net from cmx/rho/ciphertext
    bytes
}

/// Create a deterministic test ciphertext for DashMemo from an index.
///
/// Layout: `epk_bytes (32) || enc_ciphertext (104) || out_ciphertext (80)` =
/// 216 bytes.
fn test_ciphertext(index: u8) -> TransmittedNoteCiphertext<DashMemo> {
    let mut epk_bytes = [0u8; 32];
    epk_bytes[0] = index;
    epk_bytes[1] = index.wrapping_add(1);

    let mut enc_data = [0u8; 104];
    enc_data[0] = index;
    enc_data[1] = 0xEC;
    let enc_ciphertext = NoteBytesData(enc_data);

    let mut out_ciphertext = [0u8; 80];
    out_ciphertext[0] = index;
    out_ciphertext[1] = 0x0C;

    TransmittedNoteCiphertext::from_parts(epk_bytes, enc_ciphertext, out_ciphertext)
}

/// Build the expected sinsemilla root after appending `leaves` in order.
fn expected_root(leaves: &[[u8; 32]]) -> [u8; 32] {
    let mut frontier = CommitmentFrontier::new();
    for leaf in leaves {
        frontier.append(*leaf).value.expect("valid leaf");
    }
    frontier.root_hash()
}

// ===========================================================================
// Element tests
// ===========================================================================

#[test]
fn test_insert_commitment_tree_at_root() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    db.insert(
        EMPTY_PATH,
        b"commitments",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("successful commitment tree insert at root");

    let element = db
        .get(EMPTY_PATH, b"commitments", None, grove_version)
        .unwrap()
        .expect("should retrieve commitment tree");
    assert!(element.is_commitment_tree());
}

#[test]
fn test_commitment_tree_under_normal_tree() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    // Insert a normal tree as parent
    db.insert(
        EMPTY_PATH,
        b"parent",
        Element::empty_tree(),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert parent");

    // Insert commitment tree under it
    db.insert(
        [b"parent"].as_ref(),
        b"pool",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert commitment tree under parent");

    let element = db
        .get([b"parent"].as_ref(), b"pool", None, grove_version)
        .unwrap()
        .expect("should get pool");
    assert!(element.is_commitment_tree());
}

#[test]
fn test_commitment_tree_with_flags() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    let flags = Some(vec![1, 2, 3]);
    db.insert(
        EMPTY_PATH,
        b"flagged",
        Element::empty_commitment_tree_with_flags(TEST_CHUNK_POWER, flags.clone())
            .expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert flagged commitment tree");

    let element = db
        .get(EMPTY_PATH, b"flagged", None, grove_version)
        .unwrap()
        .expect("get flagged");
    assert!(element.is_commitment_tree());
}

#[test]
fn test_empty_commitment_tree_serialization_roundtrip() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    db.insert(
        EMPTY_PATH,
        b"ct",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert");

    // Re-fetch and verify
    let elem = db
        .get(EMPTY_PATH, b"ct", None, grove_version)
        .unwrap()
        .expect("get");
    assert!(elem.is_commitment_tree());
}

// ===========================================================================
// Insert tests
// ===========================================================================

#[test]
fn test_commitment_tree_insert_single() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    db.insert(
        EMPTY_PATH,
        b"pool",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert ct");

    let cmx = test_cmx(1);
    let ct = test_ciphertext(1);
    let payload = serialize_ciphertext(&ct);

    let (root, position) = db
        .commitment_tree_insert(
            EMPTY_PATH,
            b"pool",
            cmx,
            test_rho(1),
            test_cv_net(1),
            test_ciphertext(1),
            None,
            grove_version,
        )
        .unwrap()
        .expect("insert item");

    assert_eq!(position, 0);

    // Root should match expected sinsemilla computation
    let exp_root = expected_root(&[cmx]);
    assert_eq!(root, exp_root);

    // Verify the item was stored — use commitment_tree_get_value
    let stored = db
        .commitment_tree_get_value(EMPTY_PATH, b"pool", 0, None, grove_version)
        .unwrap()
        .expect("get stored value");

    // Item value is cmx || rho || cv_net || payload
    let value = stored.expect("value should exist");
    assert_eq!(&value[..32], &cmx);
    assert_eq!(&value[32..64], &test_rho(1));
    assert_eq!(&value[64..96], &test_cv_net(1));
    assert_eq!(&value[96..], &payload[..]);
}

#[test]
fn test_commitment_tree_insert_multiple() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    db.insert(
        EMPTY_PATH,
        b"pool",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert ct");

    let cmx0 = test_cmx(1);
    let cmx1 = test_cmx(2);
    let cmx2 = test_cmx(3);

    let (_, pos0) = db
        .commitment_tree_insert(
            EMPTY_PATH,
            b"pool",
            cmx0,
            test_rho(1),
            test_cv_net(1),
            test_ciphertext(1),
            None,
            grove_version,
        )
        .unwrap()
        .expect("insert 0");
    let (_, pos1) = db
        .commitment_tree_insert(
            EMPTY_PATH,
            b"pool",
            cmx1,
            test_rho(2),
            test_cv_net(2),
            test_ciphertext(2),
            None,
            grove_version,
        )
        .unwrap()
        .expect("insert 1");
    let (root2, pos2) = db
        .commitment_tree_insert(
            EMPTY_PATH,
            b"pool",
            cmx2,
            test_rho(3),
            test_cv_net(3),
            test_ciphertext(3),
            None,
            grove_version,
        )
        .unwrap()
        .expect("insert 2");

    assert_eq!(pos0, 0);
    assert_eq!(pos1, 1);
    assert_eq!(pos2, 2);

    // Final root should match appending all three leaves
    let exp = expected_root(&[cmx0, cmx1, cmx2]);
    assert_eq!(root2, exp);

    // Verify all items stored via commitment_tree_get_value
    for i in 0u64..3 {
        let value = db
            .commitment_tree_get_value(EMPTY_PATH, b"pool", i, None, grove_version)
            .unwrap()
            .expect("get value");
        assert!(value.is_some(), "value at position {} should exist", i);
    }
}

#[test]
fn test_commitment_tree_insert_with_transaction() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    db.insert(
        EMPTY_PATH,
        b"pool",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert ct");

    let tx = db.start_transaction();
    let cmx = test_cmx(42);

    let (_root, pos) = db
        .commitment_tree_insert(
            EMPTY_PATH,
            b"pool",
            cmx,
            test_rho(42),
            test_cv_net(42),
            test_ciphertext(42),
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("insert in tx");

    assert_eq!(pos, 0);

    // Not visible outside tx — count should still be 0
    let count_outside = db
        .commitment_tree_count(EMPTY_PATH, b"pool", None, grove_version)
        .unwrap()
        .expect("count outside tx");
    assert_eq!(count_outside, 0);

    // Visible inside tx
    let count_inside = db
        .commitment_tree_count(EMPTY_PATH, b"pool", Some(&tx), grove_version)
        .unwrap()
        .expect("count inside tx");
    assert_eq!(count_inside, 1);

    // Commit and verify visible
    db.commit_transaction(tx).unwrap().expect("commit");

    let count_after = db
        .commitment_tree_count(EMPTY_PATH, b"pool", None, grove_version)
        .unwrap()
        .expect("count after commit");
    assert_eq!(count_after, 1);
}

#[test]
fn test_commitment_tree_insert_transaction_rollback() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    db.insert(
        EMPTY_PATH,
        b"pool",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert ct");

    let tx = db.start_transaction();

    db.commitment_tree_insert(
        EMPTY_PATH,
        b"pool",
        test_cmx(1),
        test_rho(1),
        test_cv_net(1),
        test_ciphertext(1),
        Some(&tx),
        grove_version,
    )
    .unwrap()
    .expect("insert in tx");

    // Rollback by dropping the transaction
    db.rollback_transaction(&tx).expect("rollback");
    drop(tx);

    // Count should still be 0
    let count = db
        .commitment_tree_count(EMPTY_PATH, b"pool", None, grove_version)
        .unwrap()
        .expect("count after rollback");
    assert_eq!(count, 0);
}

// ===========================================================================
// Anchor / Frontier tests
// ===========================================================================

#[test]
fn test_commitment_tree_anchor_empty() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    db.insert(
        EMPTY_PATH,
        b"pool",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert ct");

    let anchor = db
        .commitment_tree_anchor(EMPTY_PATH, b"pool", None, grove_version)
        .unwrap()
        .expect("get anchor");

    // Empty frontier has a well-defined empty tree root (not all zeros)
    let empty_root = expected_root(&[]);
    assert_eq!(anchor, Anchor::from_bytes(empty_root).unwrap());
}

#[test]
fn test_commitment_tree_anchor_changes_after_insert() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    db.insert(
        EMPTY_PATH,
        b"pool",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert ct");

    let anchor_before = db
        .commitment_tree_anchor(EMPTY_PATH, b"pool", None, grove_version)
        .unwrap()
        .expect("get anchor before");

    db.commitment_tree_insert(
        EMPTY_PATH,
        b"pool",
        test_cmx(1),
        test_rho(1),
        test_cv_net(1),
        test_ciphertext(1),
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert");

    let anchor_after = db
        .commitment_tree_anchor(EMPTY_PATH, b"pool", None, grove_version)
        .unwrap()
        .expect("get anchor after");

    assert_ne!(anchor_before, anchor_after);
}

#[test]
fn test_commitment_tree_anchor_deterministic() {
    let grove_version = GroveVersion::latest();

    // Two independent databases with the same inserts should produce same anchor
    let db1 = make_empty_grovedb();
    let db2 = make_empty_grovedb();

    for db in [&db1, &db2] {
        db.insert(
            EMPTY_PATH,
            b"pool",
            Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("insert ct");

        db.commitment_tree_insert(
            EMPTY_PATH,
            b"pool",
            test_cmx(10),
            test_rho(10),
            test_cv_net(10),
            test_ciphertext(10),
            None,
            grove_version,
        )
        .unwrap()
        .expect("insert 1");

        db.commitment_tree_insert(
            EMPTY_PATH,
            b"pool",
            test_cmx(20),
            test_rho(20),
            test_cv_net(20),
            test_ciphertext(20),
            None,
            grove_version,
        )
        .unwrap()
        .expect("insert 2");
    }

    let anchor1 = db1
        .commitment_tree_anchor(EMPTY_PATH, b"pool", None, grove_version)
        .unwrap()
        .expect("anchor1");
    let anchor2 = db2
        .commitment_tree_anchor(EMPTY_PATH, b"pool", None, grove_version)
        .unwrap()
        .expect("anchor2");

    assert_eq!(anchor1, anchor2);
}

// ===========================================================================
// Root hash propagation tests
// ===========================================================================

#[test]
fn test_commitment_tree_insert_propagates_root_hash() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    let root_hash_before = db.root_hash(None, grove_version).unwrap().unwrap();

    db.insert(
        EMPTY_PATH,
        b"pool",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert ct");

    let root_hash_after_create = db.root_hash(None, grove_version).unwrap().unwrap();
    assert_ne!(root_hash_before, root_hash_after_create);

    db.commitment_tree_insert(
        EMPTY_PATH,
        b"pool",
        test_cmx(1),
        test_rho(1),
        test_cv_net(1),
        test_ciphertext(1),
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert item");

    let root_hash_after_insert = db.root_hash(None, grove_version).unwrap().unwrap();
    assert_ne!(root_hash_after_create, root_hash_after_insert);
}

#[test]
fn test_commitment_tree_nested_propagation() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    // parent (Tree) -> pool (CommitmentTree) -> items
    db.insert(
        EMPTY_PATH,
        b"parent",
        Element::empty_tree(),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert parent");

    db.insert(
        [b"parent"].as_ref(),
        b"pool",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert pool");

    let root_before = db.root_hash(None, grove_version).unwrap().unwrap();

    db.commitment_tree_insert(
        [b"parent"].as_ref(),
        b"pool",
        test_cmx(1),
        test_rho(1),
        test_cv_net(1),
        test_ciphertext(1),
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert into nested pool");

    let root_after = db.root_hash(None, grove_version).unwrap().unwrap();
    assert_ne!(root_before, root_after);
}

// ===========================================================================
// Count tests
// ===========================================================================

#[test]
fn test_commitment_tree_count() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    db.insert(
        EMPTY_PATH,
        b"pool",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert ct");

    // Check count is 0 initially
    let count = db
        .commitment_tree_count(EMPTY_PATH, b"pool", None, grove_version)
        .unwrap()
        .expect("count");
    assert_eq!(count, 0);

    // Insert 3 items
    for i in 0..3u8 {
        db.commitment_tree_insert(
            EMPTY_PATH,
            b"pool",
            test_cmx(i + 1),
            test_rho(i + 1),
            test_cv_net(i + 1),
            test_ciphertext(i + 1),
            None,
            grove_version,
        )
        .unwrap()
        .expect("insert");
    }

    let count = db
        .commitment_tree_count(EMPTY_PATH, b"pool", None, grove_version)
        .unwrap()
        .expect("count after inserts");
    assert_eq!(count, 3);
}

// ===========================================================================
// Get value tests
// ===========================================================================

#[test]
fn test_commitment_tree_get_value() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    db.insert(
        EMPTY_PATH,
        b"pool",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert ct");

    let cmx = test_cmx(42);
    let ct = test_ciphertext(42);
    let payload = serialize_ciphertext(&ct);

    db.commitment_tree_insert(
        EMPTY_PATH,
        b"pool",
        cmx,
        test_rho(42),
        test_cv_net(42),
        test_ciphertext(42),
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert");

    // Get the value at position 0
    let value = db
        .commitment_tree_get_value(EMPTY_PATH, b"pool", 0, None, grove_version)
        .unwrap()
        .expect("get value");
    let value = value.expect("value should exist");
    assert_eq!(&value[..32], &cmx);
    assert_eq!(&value[32..64], &test_rho(42));
    assert_eq!(&value[64..96], &test_cv_net(42));
    assert_eq!(&value[96..], payload.as_slice());

    // Position 1 should not exist
    let none_value = db
        .commitment_tree_get_value(EMPTY_PATH, b"pool", 1, None, grove_version)
        .unwrap()
        .expect("get value out of range");
    assert!(none_value.is_none());
}

// ===========================================================================
// Compaction test (small chunk_power)
// ===========================================================================

#[test]
fn test_commitment_tree_compaction() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    // Use chunk_power=2 (chunk_size=4) to trigger compaction after 4 items
    db.insert(
        EMPTY_PATH,
        b"pool",
        Element::empty_commitment_tree(2).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert ct");

    // Insert 6 items (triggers 1 compaction at item 4, 2 remain in buffer)
    for i in 0..6u8 {
        db.commitment_tree_insert(
            EMPTY_PATH,
            b"pool",
            test_cmx(i + 1),
            test_rho(i + 1),
            test_cv_net(i + 1),
            test_ciphertext(i + 1),
            None,
            grove_version,
        )
        .unwrap()
        .expect("insert");
    }

    let count = db
        .commitment_tree_count(EMPTY_PATH, b"pool", None, grove_version)
        .unwrap()
        .expect("count");
    assert_eq!(count, 6);

    // All items should be retrievable (from chunk blob or buffer)
    for i in 0..6u64 {
        let value = db
            .commitment_tree_get_value(EMPTY_PATH, b"pool", i, None, grove_version)
            .unwrap()
            .expect("get value");
        assert!(
            value.is_some(),
            "value at position {} should exist after compaction",
            i
        );
    }

    // Sinsemilla root should still be correct
    let leaves: Vec<[u8; 32]> = (0..6u8).map(|i| test_cmx(i + 1)).collect();
    let exp = expected_root(&leaves);
    let anchor = db
        .commitment_tree_anchor(EMPTY_PATH, b"pool", None, grove_version)
        .unwrap()
        .expect("anchor");
    assert_eq!(anchor, Anchor::from_bytes(exp).unwrap());
}

// ===========================================================================
// Batch operation tests
// ===========================================================================

#[test]
fn test_commitment_tree_batch_insert() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    // First insert the commitment tree
    db.insert(
        EMPTY_PATH,
        b"pool",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert ct");

    let ops = vec![
        QualifiedGroveDbOp::commitment_tree_insert_op_typed(
            vec![b"pool".to_vec()],
            test_cmx(1),
            test_rho(1),
            test_cv_net(1),
            &test_ciphertext(1),
        ),
        QualifiedGroveDbOp::commitment_tree_insert_op_typed(
            vec![b"pool".to_vec()],
            test_cmx(2),
            test_rho(2),
            test_cv_net(2),
            &test_ciphertext(2),
        ),
        QualifiedGroveDbOp::commitment_tree_insert_op_typed(
            vec![b"pool".to_vec()],
            test_cmx(3),
            test_rho(3),
            test_cv_net(3),
            &test_ciphertext(3),
        ),
    ];

    db.apply_batch(ops, None, None, grove_version)
        .unwrap()
        .expect("batch apply");

    // Verify items were stored
    for i in 0u64..3 {
        let value = db
            .commitment_tree_get_value(EMPTY_PATH, b"pool", i, None, grove_version)
            .unwrap()
            .expect("get value");
        assert!(value.is_some(), "value at position {} should exist", i);
    }

    // Verify count
    let count = db
        .commitment_tree_count(EMPTY_PATH, b"pool", None, grove_version)
        .unwrap()
        .expect("count");
    assert_eq!(count, 3);

    // Verify anchor matches expected
    let anchor = db
        .commitment_tree_anchor(EMPTY_PATH, b"pool", None, grove_version)
        .unwrap()
        .expect("anchor");
    let exp = expected_root(&[test_cmx(1), test_cmx(2), test_cmx(3)]);
    assert_eq!(anchor, Anchor::from_bytes(exp).unwrap());
}

#[test]
fn test_commitment_tree_batch_with_transaction() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    db.insert(
        EMPTY_PATH,
        b"pool",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert ct");

    let tx = db.start_transaction();

    let ops = vec![QualifiedGroveDbOp::commitment_tree_insert_op_typed(
        vec![b"pool".to_vec()],
        test_cmx(1),
        test_rho(1),
        test_cv_net(1),
        &test_ciphertext(1),
    )];

    db.apply_batch(ops, None, Some(&tx), grove_version)
        .unwrap()
        .expect("batch in tx");

    // Not visible outside transaction
    let count_outside = db
        .commitment_tree_count(EMPTY_PATH, b"pool", None, grove_version)
        .unwrap()
        .expect("count outside tx");
    assert_eq!(count_outside, 0);

    // Commit and verify
    db.commit_transaction(tx).unwrap().expect("commit");

    let count_after = db
        .commitment_tree_count(EMPTY_PATH, b"pool", None, grove_version)
        .unwrap()
        .expect("count after commit");
    assert_eq!(count_after, 1);
}

// ===========================================================================
// Batch + non-batch consistency test
// ===========================================================================

#[test]
fn test_commitment_tree_batch_and_nonbatch_same_result() {
    let grove_version = GroveVersion::latest();

    // Database A: use non-batch API
    let db_a = make_empty_grovedb();
    db_a.insert(
        EMPTY_PATH,
        b"pool",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert ct");

    for i in 1..=3u8 {
        db_a.commitment_tree_insert(
            EMPTY_PATH,
            b"pool",
            test_cmx(i),
            test_rho(i),
            test_cv_net(i),
            test_ciphertext(i),
            None,
            grove_version,
        )
        .unwrap()
        .expect("insert");
    }

    // Database B: use batch API
    let db_b = make_empty_grovedb();
    db_b.insert(
        EMPTY_PATH,
        b"pool",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert ct");

    let ops = (1..=3u8)
        .map(|i| {
            QualifiedGroveDbOp::commitment_tree_insert_op_typed(
                vec![b"pool".to_vec()],
                test_cmx(i),
                test_rho(i),
                test_cv_net(i),
                &test_ciphertext(i),
            )
        })
        .collect();

    db_b.apply_batch(ops, None, None, grove_version)
        .unwrap()
        .expect("batch");

    // Both should have same GroveDB root hash
    let root_a = db_a.root_hash(None, grove_version).unwrap().unwrap();
    let root_b = db_b.root_hash(None, grove_version).unwrap().unwrap();
    assert_eq!(root_a, root_b);

    // Both should have same anchor
    let anchor_a = db_a
        .commitment_tree_anchor(EMPTY_PATH, b"pool", None, grove_version)
        .unwrap()
        .expect("anchor a");
    let anchor_b = db_b
        .commitment_tree_anchor(EMPTY_PATH, b"pool", None, grove_version)
        .unwrap()
        .expect("anchor b");
    assert_eq!(anchor_a, anchor_b);
}

// ===========================================================================
// Delete tests
// ===========================================================================

#[test]
fn test_commitment_tree_delete() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    db.insert(
        EMPTY_PATH,
        b"pool",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert ct");

    // Insert an item
    db.commitment_tree_insert(
        EMPTY_PATH,
        b"pool",
        test_cmx(1),
        test_rho(1),
        test_cv_net(1),
        test_ciphertext(1),
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert");

    // Delete the entire commitment tree (non-empty, so must allow)
    let delete_opts = Some(DeleteOptions {
        allow_deleting_non_empty_trees: true,
        deleting_non_empty_trees_returns_error: false,
        ..Default::default()
    });
    db.delete(EMPTY_PATH, b"pool", delete_opts, None, grove_version)
        .unwrap()
        .expect("delete");

    let result = db.get(EMPTY_PATH, b"pool", None, grove_version).unwrap();
    assert!(result.is_err());
}

#[test]
fn test_commitment_tree_delete_and_recreate() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    // Create, insert, delete
    db.insert(
        EMPTY_PATH,
        b"pool",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("create");

    db.commitment_tree_insert(
        EMPTY_PATH,
        b"pool",
        test_cmx(1),
        test_rho(1),
        test_cv_net(1),
        test_ciphertext(1),
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert");

    let delete_opts = Some(DeleteOptions {
        allow_deleting_non_empty_trees: true,
        deleting_non_empty_trees_returns_error: false,
        ..Default::default()
    });
    db.delete(EMPTY_PATH, b"pool", delete_opts, None, grove_version)
        .unwrap()
        .expect("delete");

    // Recreate
    db.insert(
        EMPTY_PATH,
        b"pool",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("recreate");

    // Fresh commitment tree should have empty anchor
    let anchor = db
        .commitment_tree_anchor(EMPTY_PATH, b"pool", None, grove_version)
        .unwrap()
        .expect("anchor after recreate");
    let empty_root = expected_root(&[]);
    assert_eq!(anchor, Anchor::from_bytes(empty_root).unwrap());

    // Should be able to insert again at position 0
    let (_, pos) = db
        .commitment_tree_insert(
            EMPTY_PATH,
            b"pool",
            test_cmx(99),
            test_rho(99),
            test_cv_net(99),
            test_ciphertext(99),
            None,
            grove_version,
        )
        .unwrap()
        .expect("insert after recreate");
    assert_eq!(pos, 0);
}

// ===========================================================================
// Error handling tests
// ===========================================================================

#[test]
fn test_commitment_tree_insert_on_non_commitment_tree_fails() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    // Insert a normal tree
    db.insert(
        EMPTY_PATH,
        b"normal",
        Element::empty_tree(),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert normal tree");

    let result = db
        .commitment_tree_insert(
            EMPTY_PATH,
            b"normal",
            test_cmx(1),
            test_rho(1),
            test_cv_net(1),
            test_ciphertext(1),
            None,
            grove_version,
        )
        .unwrap();
    assert!(result.is_err());
}

#[test]
fn test_commitment_tree_anchor_on_non_commitment_tree_fails() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    db.insert(
        EMPTY_PATH,
        b"normal",
        Element::empty_tree(),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert normal tree");

    let result = db
        .commitment_tree_anchor(EMPTY_PATH, b"normal", None, grove_version)
        .unwrap();
    assert!(result.is_err());
}

// ===========================================================================
// Multi-pool architecture test
// ===========================================================================

#[test]
fn test_multiple_commitment_trees_independent() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    // Create two independent pools
    db.insert(
        EMPTY_PATH,
        b"pool_a",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert pool_a");

    db.insert(
        EMPTY_PATH,
        b"pool_b",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert pool_b");

    // Insert different data into each
    db.commitment_tree_insert(
        EMPTY_PATH,
        b"pool_a",
        test_cmx(1),
        test_rho(1),
        test_cv_net(1),
        test_ciphertext(1),
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert into pool_a");

    db.commitment_tree_insert(
        EMPTY_PATH,
        b"pool_b",
        test_cmx(2),
        test_rho(2),
        test_cv_net(2),
        test_ciphertext(2),
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert into pool_b");

    // Anchors should differ
    let anchor_a = db
        .commitment_tree_anchor(EMPTY_PATH, b"pool_a", None, grove_version)
        .unwrap()
        .expect("anchor_a");
    let anchor_b = db
        .commitment_tree_anchor(EMPTY_PATH, b"pool_b", None, grove_version)
        .unwrap()
        .expect("anchor_b");
    assert_ne!(anchor_a, anchor_b);

    // Each has count 1
    let count_a = db
        .commitment_tree_count(EMPTY_PATH, b"pool_a", None, grove_version)
        .unwrap()
        .expect("count_a");
    let count_b = db
        .commitment_tree_count(EMPTY_PATH, b"pool_b", None, grove_version)
        .unwrap()
        .expect("count_b");
    assert_eq!(count_a, 1);
    assert_eq!(count_b, 1);
}

// ---------------------------------------------------------------------------
// verify_grovedb tests
// ---------------------------------------------------------------------------

#[test]
fn test_verify_grovedb_commitment_tree_valid() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    // Insert a commitment tree and add some notes
    db.insert(
        EMPTY_PATH,
        b"ct",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert ct");

    db.commitment_tree_insert(
        EMPTY_PATH,
        b"ct",
        test_cmx(1),
        test_rho(1),
        test_cv_net(1),
        test_ciphertext(1),
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert 1");

    db.commitment_tree_insert(
        EMPTY_PATH,
        b"ct",
        test_cmx(2),
        test_rho(2),
        test_cv_net(2),
        test_ciphertext(2),
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert 2");

    // verify_grovedb should report no issues
    let issues = db
        .verify_grovedb(None, true, false, grove_version)
        .expect("verify");
    assert!(issues.is_empty(), "expected no issues, got: {:?}", issues);
}

// ===========================================================================
// Additional delete tests
// ===========================================================================

#[test]
fn test_commitment_tree_delete_empty() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    db.insert(
        EMPTY_PATH,
        b"ct",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert commitment tree");

    // Delete with default options (empty tree, should succeed since no notes
    // appended)
    db.delete(EMPTY_PATH, b"ct", None, None, grove_version)
        .unwrap()
        .expect("should delete empty commitment tree");

    // Verify tree is gone
    let result = db.get(EMPTY_PATH, b"ct", None, grove_version).unwrap();
    assert!(result.is_err(), "commitment tree should no longer exist");
}

#[test]
fn test_commitment_tree_delete_non_empty_error() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    db.insert(
        EMPTY_PATH,
        b"ct",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert commitment tree");

    // Append notes to make it non-empty
    for i in 0..3u8 {
        db.commitment_tree_insert(
            EMPTY_PATH,
            b"ct",
            test_cmx(i + 1),
            test_rho(i + 1),
            test_cv_net(i + 1),
            test_ciphertext(i + 1),
            None,
            grove_version,
        )
        .unwrap()
        .expect("insert note");
    }

    // Delete without allowing non-empty trees (default options)
    let result = db
        .delete(EMPTY_PATH, b"ct", None, None, grove_version)
        .unwrap();
    assert!(
        matches!(result, Err(Error::DeletingNonEmptyTree(_))),
        "should return DeletingNonEmptyTree error, got: {:?}",
        result
    );
}

#[test]
fn test_verify_grovedb_after_commitment_tree_delete() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    // Insert a normal tree and a commitment tree as siblings
    db.insert(
        EMPTY_PATH,
        b"sibling",
        Element::empty_tree(),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert sibling tree");

    db.insert(
        EMPTY_PATH,
        b"ct",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert commitment tree");

    // Append notes
    for i in 0..3u8 {
        db.commitment_tree_insert(
            EMPTY_PATH,
            b"ct",
            test_cmx(i + 1),
            test_rho(i + 1),
            test_cv_net(i + 1),
            test_ciphertext(i + 1),
            None,
            grove_version,
        )
        .unwrap()
        .expect("insert note");
    }

    // Also insert an item into the sibling tree so the DB is not trivially empty
    db.insert(
        [b"sibling"].as_ref(),
        b"item",
        Element::new_item(b"hello".to_vec()),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert item into sibling");

    // Delete the commitment tree (allow non-empty)
    db.delete(
        EMPTY_PATH,
        b"ct",
        Some(DeleteOptions {
            allow_deleting_non_empty_trees: true,
            deleting_non_empty_trees_returns_error: true,
            ..Default::default()
        }),
        None,
        grove_version,
    )
    .unwrap()
    .expect("should delete non-empty commitment tree");

    // verify_grovedb on the remaining database should be clean
    let issues = db
        .verify_grovedb(None, true, false, grove_version)
        .expect("verify should not fail");
    assert!(
        issues.is_empty(),
        "expected no issues after delete, got: {:?}",
        issues
    );
}

// ===========================================================================
// V1 proof tests
// ===========================================================================

#[test]
fn test_commitment_tree_prove_query_v1_empty() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    // Insert a parent tree and an empty CommitmentTree
    db.insert(
        EMPTY_PATH,
        b"root",
        Element::empty_tree(),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert root tree");

    db.insert(
        &[b"root"],
        b"pool",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert commitment tree");

    // Query all positions [0..1) — should return nothing (tree is empty)
    let mut inner_query = Query::new();
    inner_query.insert_range_inclusive(0u64.to_be_bytes().to_vec()..=0u64.to_be_bytes().to_vec());

    let path_query = PathQuery {
        path: vec![b"root".to_vec()],
        query: SizedQuery {
            query: Query {
                items: vec![QueryItem::Key(b"pool".to_vec())],
                default_subquery_branch: SubqueryBranch {
                    subquery_path: None,
                    subquery: Some(inner_query.into()),
                },
                left_to_right: true,
                conditional_subquery_branches: None,
                add_parent_tree_on_subquery: false,
                read_mode: None,
                limit: None,
                offset: None,
            },
            limit: None,
            offset: None,
        },
    };

    let proof_bytes = db
        .prove_query(&path_query, None, grove_version)
        .unwrap()
        .expect("generate V1 proof for empty commitment tree");

    let (root_hash, result_set) = GroveDb::verify_query_with_options(
        &proof_bytes,
        &path_query,
        grovedb_merk::proofs::query::VerifyOptions {
            absence_proofs_for_non_existing_searched_keys: false,
            verify_proof_succinctness: false,
            include_empty_trees_in_result: false,
        },
        grove_version,
    )
    .expect("verify V1 proof for empty commitment tree");

    let expected_root = db.grove_db.root_hash(None, grove_version).unwrap().unwrap();
    assert_eq!(root_hash, expected_root, "root hash should match");
    assert_eq!(result_set.len(), 0, "empty tree should return no results");
}

#[test]
fn test_commitment_tree_prove_query_v1_buffer_only() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    // Insert a parent tree and CommitmentTree beneath it
    db.insert(
        EMPTY_PATH,
        b"root",
        Element::empty_tree(),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert root tree");

    db.insert(
        &[b"root"],
        b"pool",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert commitment tree");

    // Append 5 notes (all in buffer — well below chunk_size=2^TEST_CHUNK_POWER)
    let mut expected_values = Vec::new();
    for i in 0..5u8 {
        let cmx = test_cmx(i);
        let rho = test_rho(i);
        let cv_net = test_cv_net(i);
        let ct = test_ciphertext(i);
        let payload = serialize_ciphertext(&ct);
        db.commitment_tree_insert(
            &[b"root"],
            b"pool",
            cmx,
            rho,
            cv_net,
            test_ciphertext(i),
            None,
            grove_version,
        )
        .unwrap()
        .expect("commitment tree insert");

        let mut expected = Vec::with_capacity(32 + 32 + 32 + payload.len());
        expected.extend_from_slice(&cmx);
        expected.extend_from_slice(&rho);
        expected.extend_from_slice(&cv_net);
        expected.extend_from_slice(&payload);
        expected_values.push(expected);
    }

    // Build PathQuery: path=[b"root"], key=b"pool", subquery = range [0..5)
    let mut inner_query = Query::new();
    inner_query.insert_range_inclusive(0u64.to_be_bytes().to_vec()..=4u64.to_be_bytes().to_vec());

    let path_query = PathQuery {
        path: vec![b"root".to_vec()],
        query: SizedQuery {
            query: Query {
                items: vec![QueryItem::Key(b"pool".to_vec())],
                default_subquery_branch: SubqueryBranch {
                    subquery_path: None,
                    subquery: Some(inner_query.into()),
                },
                left_to_right: true,
                conditional_subquery_branches: None,
                add_parent_tree_on_subquery: false,
                read_mode: None,
                limit: None,
                offset: None,
            },
            limit: None,
            offset: None,
        },
    };

    // Generate V1 proof
    let proof_bytes = db
        .prove_query(&path_query, None, grove_version)
        .unwrap()
        .expect("generate V1 proof for commitment tree");

    // Verify the proof
    let (root_hash, result_set) = GroveDb::verify_query_with_options(
        &proof_bytes,
        &path_query,
        grovedb_merk::proofs::query::VerifyOptions {
            absence_proofs_for_non_existing_searched_keys: false,
            verify_proof_succinctness: false,
            include_empty_trees_in_result: false,
        },
        grove_version,
    )
    .expect("verify V1 proof for commitment tree");

    // Check root hash matches
    let expected_root = db.grove_db.root_hash(None, grove_version).unwrap().unwrap();
    assert_eq!(root_hash, expected_root, "root hash should match");

    // Check result set
    assert_eq!(result_set.len(), 5, "should have 5 results");
    for i in 0..5u64 {
        let (_, key, element) = &result_set[i as usize];
        assert_eq!(
            key,
            &i.to_be_bytes().to_vec(),
            "key should be position {}",
            i
        );
        match element.as_ref().expect("element should be Some") {
            Element::Item(data, _) => {
                assert_eq!(
                    data, &expected_values[i as usize],
                    "value at position {} should match (cmx || rho || cv_net || payload)",
                    i
                );
            }
            other => panic!("expected Item, got {:?}", other),
        }
    }
}

#[test]
fn test_commitment_tree_prove_query_v1_with_chunks() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();
    let chunk_power: u8 = 2;

    // Insert a parent tree and CommitmentTree with small chunk_power
    db.insert(
        EMPTY_PATH,
        b"root",
        Element::empty_tree(),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert root tree");

    db.insert(
        &[b"root"],
        b"pool",
        Element::empty_commitment_tree(chunk_power).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert commitment tree");

    // Append 6 notes: 1 full chunk (4) + 2 buffer entries
    let mut expected_values = Vec::new();
    for i in 0..6u8 {
        let cmx = test_cmx(i);
        let rho = test_rho(i);
        let cv_net = test_cv_net(i);
        let ct = test_ciphertext(i);
        let payload = serialize_ciphertext(&ct);
        db.commitment_tree_insert(
            &[b"root"],
            b"pool",
            cmx,
            rho,
            cv_net,
            test_ciphertext(i),
            None,
            grove_version,
        )
        .unwrap()
        .expect("commitment tree insert");

        let mut expected = Vec::with_capacity(32 + 32 + 32 + payload.len());
        expected.extend_from_slice(&cmx);
        expected.extend_from_slice(&rho);
        expected.extend_from_slice(&cv_net);
        expected.extend_from_slice(&payload);
        expected_values.push(expected);
    }

    // Query all 6 positions [0..6)
    let mut inner_query = Query::new();
    inner_query.insert_range_inclusive(0u64.to_be_bytes().to_vec()..=5u64.to_be_bytes().to_vec());

    let path_query = PathQuery {
        path: vec![b"root".to_vec()],
        query: SizedQuery {
            query: Query {
                items: vec![QueryItem::Key(b"pool".to_vec())],
                default_subquery_branch: SubqueryBranch {
                    subquery_path: None,
                    subquery: Some(inner_query.into()),
                },
                left_to_right: true,
                conditional_subquery_branches: None,
                add_parent_tree_on_subquery: false,
                read_mode: None,
                limit: None,
                offset: None,
            },
            limit: None,
            offset: None,
        },
    };

    let proof_bytes = db
        .prove_query(&path_query, None, grove_version)
        .unwrap()
        .expect("generate V1 proof with chunks");

    // Decode and display the proof structure
    let config = bincode::config::standard()
        .with_big_endian()
        .with_no_limit();
    let (_proof, _): (crate::operations::proof::GroveDBProof, _) =
        bincode::decode_from_slice(&proof_bytes, config).expect("decode proof for display");

    let (root_hash, result_set) = GroveDb::verify_query_with_options(
        &proof_bytes,
        &path_query,
        grovedb_merk::proofs::query::VerifyOptions {
            absence_proofs_for_non_existing_searched_keys: false,
            verify_proof_succinctness: false,
            include_empty_trees_in_result: false,
        },
        grove_version,
    )
    .expect("verify V1 proof with chunks");

    let expected_root = db.grove_db.root_hash(None, grove_version).unwrap().unwrap();
    assert_eq!(root_hash, expected_root, "root hash should match");
    assert_eq!(result_set.len(), 6, "should have 6 results");

    for i in 0..6u64 {
        let (_, key, element) = &result_set[i as usize];
        assert_eq!(key, &i.to_be_bytes().to_vec());
        match element.as_ref().expect("element should be Some") {
            Element::Item(data, _) => {
                assert_eq!(data, &expected_values[i as usize]);
            }
            other => panic!("expected Item at position {}, got {:?}", i, other),
        }
    }
}

#[test]
fn test_commitment_tree_prove_query_v1_partial_range() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    db.insert(
        EMPTY_PATH,
        b"root",
        Element::empty_tree(),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert root tree");

    db.insert(
        &[b"root"],
        b"pool",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert commitment tree");

    // Append 10 notes
    let mut expected_values = Vec::new();
    for i in 0..10u8 {
        let cmx = test_cmx(i);
        let rho = test_rho(i);
        let cv_net = test_cv_net(i);
        let ct = test_ciphertext(i);
        let payload = serialize_ciphertext(&ct);
        db.commitment_tree_insert(
            &[b"root"],
            b"pool",
            cmx,
            rho,
            cv_net,
            test_ciphertext(i),
            None,
            grove_version,
        )
        .unwrap()
        .expect("commitment tree insert");

        let mut expected = Vec::with_capacity(32 + 32 + 32 + payload.len());
        expected.extend_from_slice(&cmx);
        expected.extend_from_slice(&rho);
        expected.extend_from_slice(&cv_net);
        expected.extend_from_slice(&payload);
        expected_values.push(expected);
    }

    // Query only positions [3..7)
    let mut inner_query = Query::new();
    inner_query.insert_range_inclusive(3u64.to_be_bytes().to_vec()..=6u64.to_be_bytes().to_vec());

    let path_query = PathQuery {
        path: vec![b"root".to_vec()],
        query: SizedQuery {
            query: Query {
                items: vec![QueryItem::Key(b"pool".to_vec())],
                default_subquery_branch: SubqueryBranch {
                    subquery_path: None,
                    subquery: Some(inner_query.into()),
                },
                left_to_right: true,
                conditional_subquery_branches: None,
                add_parent_tree_on_subquery: false,
                read_mode: None,
                limit: None,
                offset: None,
            },
            limit: None,
            offset: None,
        },
    };

    let proof_bytes = db
        .prove_query(&path_query, None, grove_version)
        .unwrap()
        .expect("generate V1 proof for partial range");

    let (root_hash, result_set) = GroveDb::verify_query_with_options(
        &proof_bytes,
        &path_query,
        grovedb_merk::proofs::query::VerifyOptions {
            absence_proofs_for_non_existing_searched_keys: false,
            verify_proof_succinctness: false,
            include_empty_trees_in_result: false,
        },
        grove_version,
    )
    .expect("verify V1 proof for partial range");

    let expected_root = db.grove_db.root_hash(None, grove_version).unwrap().unwrap();
    assert_eq!(root_hash, expected_root, "root hash should match");
    assert_eq!(result_set.len(), 4, "should have 4 results (positions 3-6)");

    for (i, pos) in (3u64..=6u64).enumerate() {
        let (_, key, element) = &result_set[i];
        assert_eq!(key, &pos.to_be_bytes().to_vec());
        match element.as_ref().expect("element should be Some") {
            Element::Item(data, _) => {
                assert_eq!(data, &expected_values[pos as usize]);
            }
            other => panic!("expected Item at position {}, got {:?}", pos, other),
        }
    }
}

// ===========================================================================
// Error-path tests: wrong element type
// ===========================================================================

#[test]
fn test_commitment_tree_get_value_on_wrong_element_type() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    // Insert a normal tree (not a CommitmentTree)
    db.insert(
        EMPTY_PATH,
        b"normal",
        Element::empty_tree(),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert normal tree");

    let result = db
        .commitment_tree_get_value(EMPTY_PATH, b"normal", 0, None, grove_version)
        .unwrap();
    assert!(
        result.is_err(),
        "commitment_tree_get_value on a normal tree should fail"
    );
    match result {
        Err(Error::InvalidInput(msg)) => {
            assert_eq!(msg, "element is not a commitment tree");
        }
        other => panic!(
            "expected InvalidInput('element is not a commitment tree'), got: {:?}",
            other
        ),
    }
}

#[test]
fn test_commitment_tree_count_on_wrong_element_type() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    // Insert a normal tree (not a CommitmentTree)
    db.insert(
        EMPTY_PATH,
        b"normal",
        Element::empty_tree(),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert normal tree");

    let result = db
        .commitment_tree_count(EMPTY_PATH, b"normal", None, grove_version)
        .unwrap();
    assert!(
        result.is_err(),
        "commitment_tree_count on a normal tree should fail"
    );
    match result {
        Err(Error::InvalidInput(msg)) => {
            assert_eq!(msg, "element is not a commitment tree");
        }
        other => panic!(
            "expected InvalidInput('element is not a commitment tree'), got: {:?}",
            other
        ),
    }
}

// ===========================================================================
// Persistence-across-reopen tests
// ===========================================================================

#[test]
fn test_commitment_tree_persistence_across_reopen() {
    let grove_version = GroveVersion::latest();
    let tmp_dir = tempfile::TempDir::new().expect("should create temp dir");

    let anchor_before_close;

    // Open, insert CommitmentTree, append 3 notes
    {
        let db = crate::GroveDb::open(tmp_dir.path()).expect("should open grovedb");
        db.insert(
            EMPTY_PATH,
            b"pool",
            Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("insert commitment tree");

        for i in 1..=3u8 {
            db.commitment_tree_insert(
                EMPTY_PATH,
                b"pool",
                test_cmx(i),
                test_rho(i),
                test_cv_net(i),
                test_ciphertext(i),
                None,
                grove_version,
            )
            .unwrap()
            .expect("insert note");
        }

        anchor_before_close = db
            .commitment_tree_anchor(EMPTY_PATH, b"pool", None, grove_version)
            .unwrap()
            .expect("anchor before close");
    }
    // db is dropped here

    // Reopen and verify state
    {
        let db = crate::GroveDb::open(tmp_dir.path()).expect("should reopen grovedb");

        // Verify count == 3
        let count = db
            .commitment_tree_count(EMPTY_PATH, b"pool", None, grove_version)
            .unwrap()
            .expect("count after reopen");
        assert_eq!(count, 3, "count should be 3 after reopen");

        // Verify anchor (root hash) is unchanged
        let anchor_after_reopen = db
            .commitment_tree_anchor(EMPTY_PATH, b"pool", None, grove_version)
            .unwrap()
            .expect("anchor after reopen");
        assert_eq!(
            anchor_before_close, anchor_after_reopen,
            "anchor (sinsemilla root) should be stable across reopen"
        );

        // Verify the anchor matches expected computation
        let leaves: Vec<[u8; 32]> = (1..=3u8).map(test_cmx).collect();
        let exp = expected_root(&leaves);
        assert_eq!(
            anchor_after_reopen,
            Anchor::from_bytes(exp).expect("valid anchor"),
            "anchor should match expected sinsemilla root"
        );
    }
}

// ===========================================================================
// verify_grovedb empty tree test
// ===========================================================================

/// An empty CommitmentTree (no inserts) should pass verify_grovedb cleanly.
/// Both batch insertion and verification now use the same pre-computed
/// EMPTY_COMMITMENT_TREE_STATE_ROOT constant.
#[test]
fn test_verify_grovedb_commitment_tree_empty() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    // Insert an empty CommitmentTree (no inserts)
    db.insert(
        EMPTY_PATH,
        b"ct",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert empty commitment tree");

    let issues = db
        .verify_grovedb(None, true, false, grove_version)
        .expect("verify should not fail");
    assert!(
        issues.is_empty(),
        "empty commitment tree should verify cleanly, got: {:?}",
        issues
    );
}

// ===========================================================================
// Batch discard / transaction rollback tests
// ===========================================================================

/// A batch with commitment tree inserts succeeds, then a later op in the
/// batch fails. The entire batch must be discarded — count and anchor
/// should remain at pre-batch values.
#[test]
fn test_commitment_batch_discarded_on_later_op_failure() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    db.insert(
        EMPTY_PATH,
        b"parent",
        Element::empty_tree(),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert parent");

    db.insert(
        [b"parent"].as_ref(),
        b"pool",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert commitment tree");

    // Pre-insert an item so insert_if_not_exists will fail
    db.insert(
        [b"parent"].as_ref(),
        b"existing",
        Element::new_item(b"old".to_vec()),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert existing item");

    // Capture anchor before batch
    let anchor_before = db
        .commitment_tree_anchor([b"parent"].as_ref(), b"pool", None, grove_version)
        .unwrap()
        .expect("anchor before");

    // Batch: commitment insert + conflicting insert
    let ops = vec![
        QualifiedGroveDbOp::commitment_tree_insert_op_typed(
            vec![b"parent".to_vec(), b"pool".to_vec()],
            test_cmx(1),
            test_rho(1),
            test_cv_net(1),
            &test_ciphertext(1),
        ),
        QualifiedGroveDbOp::insert_if_not_exists_op(
            vec![b"parent".to_vec()],
            b"existing".to_vec(),
            Element::new_item(b"conflict".to_vec()),
        ),
    ];

    // Use an external (borrowed) transaction to verify no preprocessing data
    // leaks into it when the batch fails.
    let tx = db.start_transaction();
    let result = db.apply_batch(ops, None, Some(&tx), grove_version).unwrap();
    assert!(result.is_err(), "batch should fail due to duplicate key");

    // Count must remain 0 inside the transaction
    let count_in_tx = db
        .commitment_tree_count([b"parent"].as_ref(), b"pool", Some(&tx), grove_version)
        .unwrap()
        .expect("count in tx");
    assert_eq!(
        count_in_tx, 0,
        "count should be 0 inside tx after batch discard"
    );

    // Anchor must not change inside the transaction
    let anchor_in_tx = db
        .commitment_tree_anchor([b"parent"].as_ref(), b"pool", Some(&tx), grove_version)
        .unwrap()
        .expect("anchor in tx");
    assert_eq!(
        anchor_before, anchor_in_tx,
        "anchor should not change inside tx after batch discard"
    );

    // Also verify outside the transaction
    let count = db
        .commitment_tree_count([b"parent"].as_ref(), b"pool", None, grove_version)
        .unwrap()
        .expect("count");
    assert_eq!(count, 0, "count should be 0 after batch discard");

    let anchor_after = db
        .commitment_tree_anchor([b"parent"].as_ref(), b"pool", None, grove_version)
        .unwrap()
        .expect("anchor after");
    assert_eq!(
        anchor_before, anchor_after,
        "anchor should not change after batch discard"
    );

    db.rollback_transaction(&tx).expect("rollback");
}

/// Commitment tree inserts inside a transaction, then the transaction is
/// rolled back. Verifies count and anchor revert.
#[test]
fn test_commitment_transaction_rollback_reverts_inserts() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    db.insert(
        EMPTY_PATH,
        b"pool",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert commitment tree");

    // Insert one value outside the transaction
    db.commitment_tree_insert(
        EMPTY_PATH,
        b"pool",
        test_cmx(1),
        test_rho(1),
        test_cv_net(1),
        test_ciphertext(1),
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert 1");

    let count_before = db
        .commitment_tree_count(EMPTY_PATH, b"pool", None, grove_version)
        .unwrap()
        .expect("count before");
    assert_eq!(count_before, 1);

    let anchor_before = db
        .commitment_tree_anchor(EMPTY_PATH, b"pool", None, grove_version)
        .unwrap()
        .expect("anchor before");

    // Start transaction and insert more
    let tx = db.start_transaction();

    for i in 2u8..5 {
        db.commitment_tree_insert(
            EMPTY_PATH,
            b"pool",
            test_cmx(i),
            test_rho(i),
            test_cv_net(i),
            test_ciphertext(i),
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("insert in tx");
    }

    // Rollback
    db.rollback_transaction(&tx).expect("rollback");

    let count_after = db
        .commitment_tree_count(EMPTY_PATH, b"pool", None, grove_version)
        .unwrap()
        .expect("count after rollback");
    assert_eq!(count_after, 1, "count should revert after rollback");

    let anchor_after = db
        .commitment_tree_anchor(EMPTY_PATH, b"pool", None, grove_version)
        .unwrap()
        .expect("anchor after rollback");
    assert_eq!(
        anchor_before, anchor_after,
        "anchor should revert after rollback"
    );
}

/// Batch with multiple commitment tree inserts in a transaction, then
/// the transaction is dropped. Verifies the state fully reverts.
#[test]
fn test_commitment_batch_in_transaction_rollback() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    db.insert(
        EMPTY_PATH,
        b"pool",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert commitment tree");

    let tx = db.start_transaction();

    let ops: Vec<QualifiedGroveDbOp> = (1u8..4)
        .map(|i| {
            QualifiedGroveDbOp::commitment_tree_insert_op_typed(
                vec![b"pool".to_vec()],
                test_cmx(i),
                test_rho(i),
                test_cv_net(i),
                &test_ciphertext(i),
            )
        })
        .collect();

    db.apply_batch(ops, None, Some(&tx), grove_version)
        .unwrap()
        .expect("batch in tx");

    // Visible inside tx
    let count_in_tx = db
        .commitment_tree_count(EMPTY_PATH, b"pool", Some(&tx), grove_version)
        .unwrap()
        .expect("count in tx");
    assert_eq!(count_in_tx, 3);

    // Drop transaction (implicit rollback)
    drop(tx);

    let count_after = db
        .commitment_tree_count(EMPTY_PATH, b"pool", None, grove_version)
        .unwrap()
        .expect("count after drop");
    assert_eq!(
        count_after, 0,
        "commitment tree should be empty after tx drop"
    );
}

/// After a failed batch, a subsequent successful batch on the same
/// commitment tree should work correctly — no stale frontier/cache/overlay.
#[test]
fn test_commitment_successful_batch_after_failed_batch() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    db.insert(
        EMPTY_PATH,
        b"parent",
        Element::empty_tree(),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert parent");

    db.insert(
        [b"parent"].as_ref(),
        b"pool",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert commitment tree");

    db.insert(
        [b"parent"].as_ref(),
        b"existing",
        Element::new_item(b"old".to_vec()),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert existing item");

    // Use an external transaction — the failing batch must not leak
    // preprocessing data into the tx.
    let tx = db.start_transaction();

    // First batch: commitment insert + conflicting insert → fails
    let ops_fail = vec![
        QualifiedGroveDbOp::commitment_tree_insert_op_typed(
            vec![b"parent".to_vec(), b"pool".to_vec()],
            test_cmx(1),
            test_rho(1),
            test_cv_net(1),
            &test_ciphertext(1),
        ),
        QualifiedGroveDbOp::insert_if_not_exists_op(
            vec![b"parent".to_vec()],
            b"existing".to_vec(),
            Element::new_item(b"conflict".to_vec()),
        ),
    ];

    let result = db
        .apply_batch(ops_fail, None, Some(&tx), grove_version)
        .unwrap();
    assert!(result.is_err(), "first batch should fail");

    // Tx should be clean — no preprocessing data leaked
    let count_after_fail = db
        .commitment_tree_count([b"parent"].as_ref(), b"pool", Some(&tx), grove_version)
        .unwrap()
        .expect("count after fail");
    assert_eq!(
        count_after_fail, 0,
        "count in tx should be 0 after failed batch"
    );

    // Second batch: commitment insert only → should succeed in the same tx
    let ops_ok = vec![QualifiedGroveDbOp::commitment_tree_insert_op_typed(
        vec![b"parent".to_vec(), b"pool".to_vec()],
        test_cmx(2),
        test_rho(2),
        test_cv_net(2),
        &test_ciphertext(2),
    )];

    db.apply_batch(ops_ok, None, Some(&tx), grove_version)
        .unwrap()
        .expect("second batch should succeed");

    // Commit the transaction
    db.commit_transaction(tx)
        .unwrap()
        .expect("commit transaction");

    let count = db
        .commitment_tree_count([b"parent"].as_ref(), b"pool", None, grove_version)
        .unwrap()
        .expect("count");
    assert_eq!(count, 1, "only the second batch's insert should be present");

    // Anchor should reflect only cmx(2), not cmx(1)
    let anchor = db
        .commitment_tree_anchor([b"parent"].as_ref(), b"pool", None, grove_version)
        .unwrap()
        .expect("anchor");
    let expected = expected_root(&[test_cmx(2)]);
    assert_eq!(
        anchor.to_bytes(),
        expected,
        "anchor should reflect only the successful batch"
    );
}

/// Commitment tree inserts that trigger BulkAppendTree compaction within
/// a transaction, then the transaction is rolled back. Verifies that both
/// the dense buffer, MMR chunks, and Sinsemilla frontier fully revert.
#[test]
fn test_commitment_compaction_transaction_rollback() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    // Use small chunk_power=2 so compaction triggers after 4 appends
    let small_chunk_power: u8 = 2;
    let epoch_size = 1u64 << (small_chunk_power as u64); // 4

    db.insert(
        EMPTY_PATH,
        b"pool",
        Element::empty_commitment_tree(small_chunk_power).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert commitment tree");

    let tx = db.start_transaction();

    // Insert enough to trigger compaction: epoch_size = 4
    for i in 1u8..=(epoch_size as u8 + 1) {
        db.commitment_tree_insert(
            EMPTY_PATH,
            b"pool",
            test_cmx(i),
            test_rho(i),
            test_cv_net(i),
            test_ciphertext(i),
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("insert in tx");
    }

    let count_in_tx = db
        .commitment_tree_count(EMPTY_PATH, b"pool", Some(&tx), grove_version)
        .unwrap()
        .expect("count in tx");
    assert_eq!(count_in_tx, epoch_size + 1);

    // Rollback
    db.rollback_transaction(&tx).expect("rollback");

    let count_after = db
        .commitment_tree_count(EMPTY_PATH, b"pool", None, grove_version)
        .unwrap()
        .expect("count after rollback");
    assert_eq!(
        count_after, 0,
        "count should be 0 after compaction + rollback"
    );

    let anchor_after = db
        .commitment_tree_anchor(EMPTY_PATH, b"pool", None, grove_version)
        .unwrap()
        .expect("anchor after rollback");
    // Empty tree anchor
    let empty_anchor = expected_root(&[]);
    assert_eq!(
        anchor_after.to_bytes(),
        empty_anchor,
        "anchor should revert to empty tree after compaction + rollback"
    );
}

// ===========================================================================
// unsafe-dump-load: dump-then-restore subtree round-trip
// ===========================================================================
//
// Exercises the three escape-hatch APIs gated behind `unsafe-dump-load`
// (`GroveDb::raw_storage`, `RocksDbStorage::ingest_subtree_sst`,
// `GroveDb::replace_subtree_root`) in a single end-to-end round-trip on a
// real CommitmentTree subtree. The post-restore GroveDb root_hash must equal
// the source's, byte-for-byte, demonstrating the snapshot-bootstrap contract
// described in `replace_subtree_root.rs`'s module docs.

#[cfg(feature = "unsafe-dump-load")]
#[test]
fn unsafe_dump_load_subtree_roundtrip_preserves_root_hash() {
    let grove_version = GroveVersion::latest();
    const N: u8 = 5;

    // --- A: build a commitment-tree subtree, insert N items ---
    let db_a = make_empty_grovedb();
    db_a.insert(
        EMPTY_PATH,
        b"pool",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert empty ct on A");

    for i in 0..N {
        db_a.commitment_tree_insert(
            EMPTY_PATH,
            b"pool",
            test_cmx(i + 1),
            test_rho(i + 1),
            test_cv_net(i + 1),
            test_ciphertext(i + 1),
            None,
            grove_version,
        )
        .unwrap()
        .expect("insert leaf on A");
    }

    let root_a = db_a
        .root_hash(None, grove_version)
        .unwrap()
        .expect("source root_hash");

    // --- Compute combined_root by re-opening CommitmentTree on A's storage ---
    let pool_segments: [&[u8]; 1] = [b"pool"];
    let subtree_path = SubtreePath::from(pool_segments.as_slice());
    let prefix: [u8; 32] = RocksDbStorage::build_prefix(subtree_path.clone()).value;

    let tx_a = db_a.start_transaction();
    let ctx_open = db_a
        .raw_storage()
        .get_transactional_storage_context(subtree_path.clone(), None, &tx_a)
        .unwrap();
    let ct_a = CommitmentTree::<_, DashMemo>::open(
        u64::from(N),
        TEST_CHUNK_POWER,
        ctx_open,
        grove_version,
    )
    .value
    .expect("CommitmentTree::open on A");
    let combined_root = ct_a
        .compute_current_state_root(grove_version)
        .expect("compute_current_state_root on A");
    drop(ct_a);

    // --- Dump A's subtree to an SST (re-prepending the prefix that raw_iter strips) ---
    let pool_segments_iter: [&[u8]; 1] = [b"pool"];
    let iter_path = SubtreePath::from(pool_segments_iter.as_slice());
    let iter_ctx = db_a
        .raw_storage()
        .get_transactional_storage_context(iter_path, None, &tx_a)
        .unwrap();
    let sst_tmp = TempDir::new().expect("sst tempdir");
    let sst_path = sst_tmp.path().join("dump.sst");

    let opts = Options::default();
    let mut sst = SstFileWriter::create(&opts);
    sst.open(&sst_path).expect("SstFileWriter::open");

    let mut iter = iter_ctx.raw_iter();
    iter.seek_to_first().unwrap();
    let mut key_count: u64 = 0;
    while iter.valid().unwrap() {
        let user_key = iter
            .key()
            .unwrap()
            .expect("iter.key() during dump")
            .to_vec();
        let value = iter
            .value()
            .unwrap()
            .expect("iter.value() during dump")
            .to_vec();
        let mut full_key = Vec::with_capacity(32 + user_key.len());
        full_key.extend_from_slice(&prefix);
        full_key.extend_from_slice(&user_key);
        sst.put(&full_key, &value).expect("SstFileWriter::put");
        key_count += 1;
        iter.next().unwrap();
    }
    sst.finish().expect("SstFileWriter::finish");
    assert!(key_count > 0, "dumped SST must contain at least one key");
    drop(iter);
    drop(iter_ctx);
    drop(tx_a);
    drop(db_a);

    // --- B: fresh GroveDb with same empty commitment_tree skeleton ---
    let db_b = make_empty_grovedb();
    db_b.insert(
        EMPTY_PATH,
        b"pool",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert empty ct on B");

    db_b.ingest_subtree_sst("default", &sst_path)
        .expect("ingest_subtree_sst");

    let restored_element = Element::new_commitment_tree(u64::from(N), TEST_CHUNK_POWER, None);
    db_b.replace_subtree_root(
        EMPTY_PATH,
        b"pool",
        restored_element,
        combined_root,
        None,
        grove_version,
    )
    .unwrap()
    .expect("replace_subtree_root");

    let root_b = db_b
        .root_hash(None, grove_version)
        .unwrap()
        .expect("restored root_hash");

    assert_eq!(
        root_a, root_b,
        "post-restore GroveDB root_hash must match source byte-for-byte"
    );
}

#[cfg(feature = "unsafe-dump-load")]
#[test]
fn replace_subtree_root_rejects_non_tree_element() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();
    db.insert(
        EMPTY_PATH,
        b"pool",
        Element::empty_commitment_tree(TEST_CHUNK_POWER).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert ct");

    let item = Element::new_item(b"not a tree".to_vec());
    let result = db
        .replace_subtree_root(EMPTY_PATH, b"pool", item, [0u8; 32], None, grove_version)
        .unwrap();
    assert!(
        matches!(result, Err(Error::InvalidInput(_))),
        "expected InvalidInput for non-tree element, got {result:?}"
    );
}

/// Regression (Dash Platform shielded-notes shape): the note-count query.
///
/// Platform fetches shielded notes with one proof that subqueries INTO the
/// `CommitmentTree`, then extracts the on-chain total note count from those
/// SAME proof bytes by subset-verifying a single-key `PathQuery` that targets
/// the `CommitmentTree` element itself — no subquery, limit 1 — and reading
/// `Element::CommitmentTree(total_count, ..)`.
///
/// The proof therefore carries a lower layer at the tree's key while the
/// count query has nothing below it. That must verify, and the element must
/// come back bound to the parent-committed value hash via the lower layer's
/// derived state root.
#[test]
fn test_commitment_tree_element_count_subset_query_against_note_fetch_proof() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();
    let chunk_power: u8 = 2;

    db.insert(
        EMPTY_PATH,
        b"root",
        Element::empty_tree(),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert root tree");

    db.insert(
        &[b"root"],
        b"pool",
        Element::empty_commitment_tree(chunk_power).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert commitment tree");

    // 6 notes: one full chunk (4) plus 2 buffered.
    const NOTE_COUNT: u64 = 6;
    for i in 0..NOTE_COUNT as u8 {
        db.commitment_tree_insert(
            &[b"root"],
            b"pool",
            test_cmx(i),
            test_rho(i),
            test_cv_net(i),
            test_ciphertext(i),
            None,
            grove_version,
        )
        .unwrap()
        .expect("commitment tree insert");
    }

    // The note-fetch proof: descends into the CommitmentTree.
    let mut inner_query = Query::new();
    inner_query.insert_range_inclusive(0u64.to_be_bytes().to_vec()..=5u64.to_be_bytes().to_vec());
    let notes_query = PathQuery {
        path: vec![b"root".to_vec()],
        query: SizedQuery {
            query: Query {
                items: vec![QueryItem::Key(b"pool".to_vec())],
                default_subquery_branch: SubqueryBranch {
                    subquery_path: None,
                    subquery: Some(inner_query.into()),
                },
                left_to_right: true,
                conditional_subquery_branches: None,
                add_parent_tree_on_subquery: false,
                read_mode: None,
                limit: None,
                offset: None,
            },
            limit: None,
            offset: None,
        },
    };

    let proof_bytes = db
        .prove_query(&notes_query, None, grove_version)
        .unwrap()
        .expect("generate note-fetch proof");

    // The count query: the CommitmentTree element itself, no subquery.
    let count_query = PathQuery {
        path: vec![b"root".to_vec()],
        query: SizedQuery {
            query: Query::new_single_key(b"pool".to_vec()),
            limit: Some(1),
            offset: None,
        },
    };

    let (count_root_hash, count_results) =
        GroveDb::verify_subset_query(&proof_bytes, &count_query, grove_version)
            .expect("count query must subset-verify against the note-fetch proof");

    let expected_root = db.grove_db.root_hash(None, grove_version).unwrap().unwrap();
    assert_eq!(
        count_root_hash, expected_root,
        "the count sub-proof must derive the same root as the note-fetch proof"
    );
    assert_eq!(count_results.len(), 1, "exactly the CommitmentTree element");

    let (path, key, element) = &count_results[0];
    assert_eq!(path, &vec![b"root".to_vec()]);
    assert_eq!(key, b"pool");
    match element.as_ref().expect("element present") {
        Element::CommitmentTree(total_count, height, _) => {
            assert_eq!(
                *total_count, NOTE_COUNT,
                "total_count must be the on-chain note count"
            );
            assert_eq!(*height, chunk_power);
        }
        other => panic!("expected CommitmentTree element, got {:?}", other),
    }
}

// ===========================================================================
// Paginated position-range reads (get_range) and range proofs
// ===========================================================================

/// Helper: create a DB with a CommitmentTree at [b"root"]/b"pool"
/// (chunk_power = 2 → chunk size 4) holding `n` notes, returning the
/// expected `cmx || rho || cv_net || payload` bytes per position.
fn make_ct_db_with_notes(n: u8) -> (crate::tests::TempGroveDb, Vec<Vec<u8>>) {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    db.insert(
        EMPTY_PATH,
        b"root",
        Element::empty_tree(),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert root tree");

    db.insert(
        &[b"root"],
        b"pool",
        Element::empty_commitment_tree(2).expect("valid chunk_power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert commitment tree");

    let mut expected_values = Vec::new();
    for i in 0..n {
        let cmx = test_cmx(i);
        let rho = test_rho(i);
        let cv_net = test_cv_net(i);
        let payload = serialize_ciphertext(&test_ciphertext(i));
        db.commitment_tree_insert(
            &[b"root"],
            b"pool",
            cmx,
            rho,
            cv_net,
            test_ciphertext(i),
            None,
            grove_version,
        )
        .unwrap()
        .expect("commitment tree insert");

        let mut expected = Vec::with_capacity(32 + 32 + 32 + payload.len());
        expected.extend_from_slice(&cmx);
        expected.extend_from_slice(&rho);
        expected.extend_from_slice(&cv_net);
        expected.extend_from_slice(&payload);
        expected_values.push(expected);
    }

    (db, expected_values)
}

#[test]
fn test_commitment_tree_get_range_matches_get_value() {
    let grove_version = GroveVersion::latest();
    // 10 notes = 2 full chunks (8) + 2 buffered, chunk size 4
    let (db, expected_values) = make_ct_db_with_notes(10);

    for start in 0..11u64 {
        let page = db
            .commitment_tree_get_range(&[b"root"], b"pool", start, 4, None, grove_version)
            .unwrap()
            .expect("commitment tree get range");
        assert_eq!(page.total_count, 10);

        let end = (start + 4).min(10);
        let expected_len = end.saturating_sub(start.min(end));
        assert_eq!(page.entries.len(), expected_len as usize);

        for (i, (pos, value)) in page.entries.iter().enumerate() {
            assert_eq!(*pos, start + i as u64);
            assert_eq!(value, &expected_values[*pos as usize]);

            let per_position = db
                .commitment_tree_get_value(&[b"root"], b"pool", *pos, None, grove_version)
                .unwrap()
                .expect("commitment tree get value")
                .expect("value exists");
            assert_eq!(value, &per_position);
        }
    }
}

#[test]
fn test_commitment_tree_get_range_wrong_element_type() {
    let grove_version = GroveVersion::latest();
    let db = make_empty_grovedb();

    db.insert(
        EMPTY_PATH,
        b"normal",
        Element::empty_tree(),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert normal tree");

    let result = db
        .commitment_tree_get_range(EMPTY_PATH, b"normal", 0, 4, None, grove_version)
        .unwrap();
    assert!(matches!(result, Err(Error::InvalidInput(_))));
}

/// Helper: prove and verify a CommitmentTree position range page, asserting
/// the returned root hash matches the database root hash.
fn roundtrip_ct_range_proof(
    db: &crate::tests::TempGroveDb,
    start: u64,
    limit: u16,
) -> crate::RangePage {
    let grove_version = GroveVersion::latest();

    let proof = db
        .prove_bulk_position_range(
            vec![b"root".to_vec()],
            b"pool",
            start,
            limit,
            None,
            grove_version,
        )
        .unwrap()
        .expect("prove commitment tree position range");

    let (root_hash, page) = GroveDb::verify_bulk_position_range_proof(
        &proof,
        vec![b"root".to_vec()],
        b"pool",
        start,
        limit,
        grove_version,
    )
    .expect("verify commitment tree position range proof");

    let expected_root = db.root_hash(None, grove_version).unwrap().unwrap();
    assert_eq!(root_hash, expected_root, "proof root must match db root");

    page
}

#[test]
fn test_commitment_tree_position_range_proof_across_chunk_boundary() {
    let (db, expected_values) = make_ct_db_with_notes(10);

    // Page [3, 7) spans the chunk 0 / chunk 1 boundary
    let page = roundtrip_ct_range_proof(&db, 3, 4);
    assert_eq!(page.total_count, 10);
    assert_eq!(page.entries.len(), 4);
    for (i, (pos, value)) in page.entries.iter().enumerate() {
        assert_eq!(*pos, 3 + i as u64);
        assert_eq!(value, &expected_values[*pos as usize]);
    }

    // Page [6, 10) spans the chunk 1 / buffer boundary
    let page = roundtrip_ct_range_proof(&db, 6, 4);
    assert_eq!(page.entries.len(), 4);
    for (i, (pos, value)) in page.entries.iter().enumerate() {
        assert_eq!(*pos, 6 + i as u64);
        assert_eq!(value, &expected_values[*pos as usize]);
    }
}

#[test]
fn test_commitment_tree_position_range_proof_empty_and_past_end() {
    let (db, _) = make_ct_db_with_notes(10);

    // Empty range
    let page = roundtrip_ct_range_proof(&db, 3, 0);
    assert!(page.entries.is_empty());
    assert_eq!(page.total_count, 10);

    // Past the end: the verified total_count is the absence proof for
    // positions >= 10.
    let page = roundtrip_ct_range_proof(&db, 10, 5);
    assert!(page.entries.is_empty());
    assert_eq!(page.total_count, 10);

    // Clamped at the end
    let page = roundtrip_ct_range_proof(&db, 8, 100);
    assert_eq!(page.entries.len(), 2);
    assert_eq!(page.total_count, 10);
}

#[test]
fn test_commitment_tree_position_range_proof_single_entry_pages() {
    let (db, expected_values) = make_ct_db_with_notes(6);

    for pos in 0..6u64 {
        let page = roundtrip_ct_range_proof(&db, pos, 1);
        assert_eq!(page.total_count, 6);
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].0, pos);
        assert_eq!(page.entries[0].1, expected_values[pos as usize]);
    }
}

#[test]
fn test_commitment_tree_position_range_paged_scan() {
    // The shielded-pool scanning pattern: walk all notes since cursor 0 in
    // proved pages of 3 (not aligned to the chunk size of 4).
    let (db, expected_values) = make_ct_db_with_notes(10);

    let mut cursor = 0u64;
    let mut seen = Vec::new();
    loop {
        let page = roundtrip_ct_range_proof(&db, cursor, 3);
        if page.entries.is_empty() {
            assert!(cursor >= page.total_count, "empty page only at the end");
            break;
        }
        cursor += page.entries.len() as u64;
        seen.extend(page.entries);
    }
    assert_eq!(seen.len(), 10);
    for (i, (pos, value)) in seen.iter().enumerate() {
        assert_eq!(*pos, i as u64);
        assert_eq!(value, &expected_values[i]);
    }
}

#[test]
fn test_commitment_tree_position_range_proof_empty_tree() {
    let (db, _) = make_ct_db_with_notes(0);
    let page = roundtrip_ct_range_proof(&db, 0, 10);
    assert!(page.entries.is_empty());
    assert_eq!(page.total_count, 0);
}

/// The CommitmentTree envelope (`ProofBytes::CommitmentTree`, sinsemilla
/// prefix + bulk proof) must reject a wider range than was proved, same as
/// the plain BulkAppendTree envelope.
#[test]
fn test_commitment_tree_position_range_proof_wrong_range_rejected() {
    let grove_version = GroveVersion::latest();
    let (db, _) = make_ct_db_with_notes(10);

    // Proof generated for [0, 2) (inside chunk 0) must not verify a request
    // for [0, 6), which also needs chunk 1.
    let narrow_proof = db
        .prove_bulk_position_range(vec![b"root".to_vec()], b"pool", 0, 2, None, grove_version)
        .unwrap()
        .expect("prove narrow range");

    GroveDb::verify_bulk_position_range_proof(
        &narrow_proof,
        vec![b"root".to_vec()],
        b"pool",
        0,
        6,
        grove_version,
    )
    .expect_err("proof for a narrower range must be rejected");
}

#[test]
fn test_commitment_tree_anchor_and_proof_costs_unchanged_on_repeated_calls() {
    let grove_version = GroveVersion::latest();
    let (db, _) = make_ct_db_with_notes(10);

    let a1 = db.commitment_tree_anchor([b"root".as_slice()].as_ref(), b"pool", None, grove_version);
    let a2 = db.commitment_tree_anchor([b"root".as_slice()].as_ref(), b"pool", None, grove_version);
    assert_eq!(a1.value.expect("anchor 1"), a2.value.expect("anchor 2"));
    assert_eq!(a1.cost, a2.cost);

    let p1 =
        db.prove_bulk_position_range(vec![b"root".to_vec()], b"pool", 0, 5, None, grove_version);
    let p2 =
        db.prove_bulk_position_range(vec![b"root".to_vec()], b"pool", 0, 5, None, grove_version);
    assert_eq!(p1.value.expect("proof 1"), p2.value.expect("proof 2"));
    assert_eq!(p1.cost, p2.cost);
}
