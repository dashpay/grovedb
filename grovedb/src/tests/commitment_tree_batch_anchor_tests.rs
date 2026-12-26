//! A batch of `CommitmentTreeInsert` ops derives the Sinsemilla anchor once,
//! and is otherwise the per-note derivation: same op, cost, stored bytes and
//! errors under every grove version.

use std::collections::BTreeMap;

use grovedb_commitment_tree::{ciphertext_payload_size, CommitmentTree, DashMemo};
use grovedb_costs::{cost_return_on_error, CostResult, CostsExt, OperationCost};
use grovedb_path::SubtreePath;
use grovedb_storage::{RawIterator, Storage, StorageBatch, StorageContext};
use grovedb_version::version::{GroveVersion, GROVE_VERSIONS};

use crate::{
    batch::{key_info::KeyInfo, GroveOp, KeyInfoPath, NonMerkTreeMeta, QualifiedGroveDbOp},
    tests::{common::EMPTY_PATH, make_empty_grovedb, TempGroveDb},
    Element, Error, Transaction,
};

const KEY: &[u8] = b"notes";

fn note(i: u64) -> QualifiedGroveDbOp {
    let field = |tag: u8| {
        let mut b = [0u8; 32];
        b[..8].copy_from_slice(&i.to_le_bytes());
        b[8] = tag;
        b
    };
    let mut payload = vec![0u8; ciphertext_payload_size::<DashMemo>()];
    payload[..8].copy_from_slice(&i.to_le_bytes());
    QualifiedGroveDbOp::commitment_tree_insert_op(
        vec![KEY.to_vec()],
        field(1),
        field(2),
        field(3),
        payload,
    )
}

fn notes(from: u64, count: u64) -> Vec<QualifiedGroveDbOp> {
    (from..from + count).map(note).collect()
}

fn db_with_tree(chunk_power: u8, grove_version: &GroveVersion) -> TempGroveDb {
    let db = make_empty_grovedb();
    db.insert(
        EMPTY_PATH,
        KEY,
        Element::empty_commitment_tree(chunk_power).expect("chunk power"),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("insert tree");
    db
}

/// The batch preprocessing with `append_raw`, which derives a root per note.
fn preprocess_per_note(
    db: &TempGroveDb,
    ops: &[QualifiedGroveDbOp],
    tx: &Transaction,
    batch: &StorageBatch,
    grove_version: &GroveVersion,
) -> CostResult<Vec<QualifiedGroveDbOp>, Error> {
    let mut cost = OperationCost::default();
    let ct_err =
        |e: grovedb_commitment_tree::CommitmentTreeError| Error::CommitmentTreeError(e.to_string());
    let element = cost_return_on_error!(
        &mut cost,
        db.get_raw_caching_optional(EMPTY_PATH, KEY, true, Some(tx), grove_version)
    );
    let Element::CommitmentTree(total_count, chunk_power, _) = element else {
        panic!("not a commitment tree");
    };
    let segments = [KEY];
    let ctx = db
        .db
        .get_transactional_storage_context(SubtreePath::from(segments.as_slice()), Some(batch), tx)
        .unwrap_add_cost(&mut cost);
    let mut ct = cost_return_on_error!(
        &mut cost,
        CommitmentTree::<_, DashMemo>::open(total_count, chunk_power, ctx, grove_version)
            .map_err(ct_err)
    );
    for op in ops {
        let GroveOp::CommitmentTreeInsert {
            cmx,
            rho,
            cv_net,
            payload,
        } = &op.op
        else {
            panic!("not a note");
        };
        let appended = cost_return_on_error!(
            &mut cost,
            ct.append_raw(*cmx, *rho, *cv_net, payload, grove_version)
                .map_err(ct_err)
        );
        assert_eq!(appended.sinsemilla_root, ct.root_hash());
    }
    cost_return_on_error!(&mut cost, ct.save(grove_version).map_err(ct_err));
    let hash = ct
        .compute_current_state_root(grove_version)
        .expect("state root");
    let total_count = ct.total_count();
    ct.commit_mmr(grove_version).expect("commit mmr");
    Ok(vec![QualifiedGroveDbOp {
        path: KeyInfoPath::from_known_owned_path(vec![]),
        key: Some(KeyInfo::KnownKey(KEY.to_vec())),
        op: GroveOp::ReplaceNonMerkTreeRoot {
            hash,
            meta: NonMerkTreeMeta::CommitmentTree {
                total_count,
                chunk_power,
            },
        },
    }])
    .wrap_with_cost(cost)
}

fn stored(db: &TempGroveDb, tx: &Transaction) -> BTreeMap<Vec<u8>, Vec<u8>> {
    let segments = [KEY];
    let ctx = db
        .db
        .get_transactional_storage_context(SubtreePath::from(segments.as_slice()), None, tx)
        .unwrap();
    let mut iter = ctx.raw_iter();
    let mut data = BTreeMap::new();
    iter.seek_to_first().unwrap();
    while iter.valid().unwrap() {
        data.insert(
            iter.key().unwrap().expect("key").to_vec(),
            iter.value().unwrap().expect("value").to_vec(),
        );
        iter.next().unwrap();
    }
    data
}

/// Runs both derivations from the committed state, each in a transaction that
/// is then dropped, and checks that everything they produce is equal.
fn assert_matches_per_note(
    db: &TempGroveDb,
    ops: &[QualifiedGroveDbOp],
    grove_version: &GroveVersion,
) -> Result<(), String> {
    let run = |per_note: bool| {
        let tx = db.start_transaction();
        let batch = StorageBatch::new();
        let r = if per_note {
            preprocess_per_note(db, ops, &tx, &batch, grove_version)
        } else {
            db.preprocess_commitment_tree_ops(ops.to_vec(), &tx, &batch, grove_version)
        };
        // Committed after an error too, to compare what a failed batch staged.
        let write = db.db.commit_multi_context_batch(batch, Some(&tx));
        write.value.expect("commit");
        let outcome = r.value.map(|ops| format!("{ops:?}"));
        (
            r.cost,
            outcome.map_err(|e| e.to_string()),
            write.cost,
            stored(db, &tx),
        )
    };
    let expected = run(true);
    assert_eq!(expected, run(false));
    expected.1.map(|_| ())
}

#[test]
fn batch_matches_per_note_derivation() {
    std::thread::scope(|scope| {
        for grove_version in GROVE_VERSIONS {
            scope.spawn(move || {
                // Epochs of 8 and 32: batches start mid-buffer and cross one
                // or more compactions.
                for chunk_power in [3, 5] {
                    let db = db_with_tree(chunk_power, grove_version);
                    let mut total = 0;
                    for size in [1, 2, 16, 100, 1, 16] {
                        let ops = notes(total, size);
                        assert_matches_per_note(&db, &ops, grove_version).expect("batch");
                        db.apply_batch(ops, None, None, grove_version)
                            .unwrap()
                            .expect("apply");
                        total += size;
                    }
                    let issues = db
                        .verify_grovedb(None, true, true, grove_version)
                        .expect("verify");
                    assert!(issues.is_empty());
                }
            });
        }
    });
}

#[test]
fn failed_and_rolled_back_batches_leave_the_tree_unchanged() {
    std::thread::scope(|scope| {
        for grove_version in GROVE_VERSIONS {
            scope.spawn(move || {
                let db = db_with_tree(3, grove_version);
                db.apply_batch(notes(0, 5), None, None, grove_version)
                    .unwrap()
                    .expect("seed");
                let state = |tx: &Transaction| {
                    let root = db.root_hash(Some(tx), grove_version).unwrap();
                    (root.expect("root"), stored(&db, tx))
                };
                let before = state(&db.start_transaction());

                for size in [1u64, 2, 16] {
                    let ops = notes(5, size);
                    let last = size as usize - 1;
                    let mut bad_cmx = ops.clone();
                    let mut bad_payload = ops.clone();
                    if let GroveOp::CommitmentTreeInsert { cmx, .. } = &mut bad_cmx[last].op {
                        *cmx = [0xFF; 32];
                    }
                    if let GroveOp::CommitmentTreeInsert { payload, .. } = &mut bad_payload[last].op
                    {
                        payload.pop();
                    }
                    for (bad, message) in [
                        (bad_cmx, "invalid Pallas field element"),
                        (bad_payload, "payload size"),
                    ] {
                        let error = assert_matches_per_note(&db, &bad, grove_version)
                            .expect_err("last note is invalid");
                        assert!(error.contains(message), "{error}");
                        let tx = db.start_transaction();
                        db.apply_batch(bad, None, Some(&tx), grove_version)
                            .unwrap()
                            .expect_err("last note is invalid");
                        assert_eq!(state(&tx), before);
                    }

                    let apply = |tx: &Transaction| {
                        let r = db.apply_batch(ops.clone(), None, Some(tx), grove_version);
                        r.value.expect("apply");
                        (r.cost, state(tx))
                    };
                    let tx = db.start_transaction();
                    let first = apply(&tx);
                    db.rollback_transaction(&tx).expect("rollback");
                    assert_eq!(state(&tx), before);
                    assert_eq!(apply(&tx), first);
                }
            });
        }
    });
}
