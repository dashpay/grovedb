use std::sync::Arc;

use grovedb_costs::OperationCost;
use grovedb_element::indexed::IndexAxis;
use grovedb_merk::proofs::query::Query;
use grovedb_storage::StorageBatch;
use grovedb_version::version::GroveVersion;

use crate::{
    batch::QualifiedGroveDbOp as Op,
    bidirectional_references::BidirectionalReference,
    operations::{
        get::ReferenceMerks,
        insert::InsertOptions,
        proof::{
            indexed_axis::target_chain::build_target_chain, prove_test_hooks::AFTER_PROOF_SNAPSHOT,
            ProveOptions, V1LimitState,
        },
        MAX_REFERENCE_HOPS,
    },
    query::validated::ValidatedPathQuery,
    reference_path::ReferencePathType::AbsolutePathReference,
    tests::{make_test_grovedb, TempGroveDb, ANOTHER_TEST_LEAF, TEST_LEAF},
    util::compat::REUSED_MERKS,
    BackwardsReferences, Element, GroveDb, PathQuery, SizedQuery,
};

struct ClearSnapshotHook;

impl Drop for ClearSnapshotHook {
    fn drop(&mut self) {
        AFTER_PROOF_SNAPSHOT.with(|hook| *hook.borrow_mut() = None);
    }
}

fn with_after_snapshot_hook<F: FnMut() + 'static, R>(f: F, run: impl FnOnce() -> R) -> R {
    let _guard = ClearSnapshotHook;
    AFTER_PROOF_SNAPSHOT.with(|hook| *hook.borrow_mut() = Some(Box::new(f)));
    run()
}

fn root_hash(db: &TempGroveDb, v: &GroveVersion) -> [u8; 32] {
    db.root_hash(None, v).unwrap().unwrap()
}

fn abs_ref(tree: &[u8], key: &[u8]) -> Element {
    Element::new_reference(AbsolutePathReference(vec![tree.to_vec(), key.to_vec()]))
}

fn abs_bidi(path: &[&[u8]], key: &[u8]) -> Element {
    let mut full: Vec<Vec<u8>> = path.iter().map(|s| s.to_vec()).collect();
    full.push(key.to_vec());
    Element::BidirectionalReference(
        BidirectionalReference {
            forward_reference_path: AbsolutePathReference(full),
            backward_references: Vec::new(),
            cascade_on_update: true,
            max_hop: None,
        },
        None,
    )
}

fn full_dummy_merks<'a>() -> ReferenceMerks<'a> {
    let mut merks = ReferenceMerks::default();
    for i in 0..MAX_REFERENCE_HOPS {
        merks.slot(&[vec![0xff, i as u8]]);
    }
    merks
}

fn encode_layer(layer: &crate::operations::proof::LayerProof) -> Vec<u8> {
    let config = bincode::config::standard()
        .with_big_endian()
        .with_no_limit();
    bincode::encode_to_vec(layer, config).unwrap()
}

fn assert_v1_reuse_matches_fresh(
    db: &TempGroveDb,
    pq: &PathQuery,
    expected_reuses: usize,
    v: &GroveVersion,
) {
    let validated = ValidatedPathQuery::for_proof(pq, v).unwrap();
    let opts = ProveOptions::default();
    let tx = db.start_snapshot_read_transaction();

    let mut fresh_limit = V1LimitState::new(pq.query.limit);
    let mut no_reuse = full_dummy_merks();
    REUSED_MERKS.set(0);
    let fresh = db.prove_subqueries_v1_inner(
        &tx,
        &mut no_reuse,
        vec![],
        &validated,
        &mut fresh_limit,
        None,
        &opts,
        0,
        v,
    );
    assert_eq!(REUSED_MERKS.get(), 0);
    let fresh_layer = fresh.value.unwrap();

    let mut reused_limit = V1LimitState::new(pq.query.limit);
    let mut opened = ReferenceMerks::default();
    REUSED_MERKS.set(0);
    let reused = db.prove_subqueries_v1_inner(
        &tx,
        &mut opened,
        vec![],
        &validated,
        &mut reused_limit,
        None,
        &opts,
        0,
        v,
    );
    assert_eq!(REUSED_MERKS.get(), expected_reuses);
    let reused_layer = reused.value.unwrap();

    assert_eq!(reused.cost, fresh.cost);
    assert_eq!(encode_layer(&reused_layer), encode_layer(&fresh_layer));

    let proof = db.prove_query(pq, None, v).unwrap().unwrap();
    let (verified_root, _) = GroveDb::verify_query(&proof, pq, v).unwrap();
    assert_eq!(verified_root, root_hash(db, v));
}

#[test]
fn reference_proof_stays_on_snapshot_across_concurrent_commit() {
    let v = GroveVersion::latest();
    let db = Arc::new(make_test_grovedb(v));

    db.apply_batch(
        vec![
            Op::insert_or_replace_op(
                vec![TEST_LEAF.to_vec()],
                b"plain".to_vec(),
                Element::empty_tree(),
            ),
            Op::insert_or_replace_op(
                vec![TEST_LEAF.to_vec()],
                b"counted".to_vec(),
                Element::empty_provable_count_tree(),
            ),
            Op::insert_or_replace_op(
                vec![TEST_LEAF.to_vec()],
                b"b_items".to_vec(),
                Element::empty_tree(),
            ),
            Op::insert_or_replace_op(
                vec![TEST_LEAF.to_vec()],
                b"b_refs".to_vec(),
                Element::empty_tree(),
            ),
        ],
        None,
        None,
        v,
    )
    .unwrap()
    .unwrap();

    let write_plain_and_counted = |db: &TempGroveDb, payload: &[u8]| {
        let mut ops = Vec::new();
        for k in 0u8..4 {
            ops.push(Op::insert_or_replace_op(
                vec![ANOTHER_TEST_LEAF.to_vec()],
                vec![k],
                Element::new_item(payload.to_vec()),
            ));
            ops.push(Op::insert_or_replace_op(
                vec![TEST_LEAF.to_vec(), b"plain".to_vec()],
                vec![k],
                abs_ref(ANOTHER_TEST_LEAF, &[k]),
            ));
            ops.push(Op::insert_or_replace_op(
                vec![TEST_LEAF.to_vec(), b"counted".to_vec()],
                vec![k],
                abs_ref(ANOTHER_TEST_LEAF, &[k]),
            ));
        }
        db.apply_batch(ops, None, None, v).unwrap().unwrap();
    };
    write_plain_and_counted(&db, b"v1");

    let bidi_opts = Some(InsertOptions {
        backwards_references: BackwardsReferences::Check,
        ..Default::default()
    });
    for k in 0u8..4 {
        db.insert(
            &[TEST_LEAF, b"b_items"],
            &[k],
            Element::new_item_allowing_bidirectional_references(b"b_v1".to_vec()),
            bidi_opts.clone(),
            None,
            v,
        )
        .unwrap()
        .unwrap();
        db.insert(
            &[TEST_LEAF, b"b_refs"],
            &[k],
            Element::BidirectionalReference(
                BidirectionalReference {
                    forward_reference_path: AbsolutePathReference(vec![
                        TEST_LEAF.to_vec(),
                        b"b_items".to_vec(),
                        vec![k],
                    ]),
                    backward_references: Vec::new(),
                    cascade_on_update: true,
                    max_hop: None,
                },
                None,
            ),
            bidi_opts.clone(),
            None,
            v,
        )
        .unwrap()
        .unwrap();
    }

    // 1. Plain reference rows (`rewrite_reference_row_v1`).
    let root_before_plain = root_hash(&db, v);
    let mut q = Query::new();
    q.insert_all();
    let plain_pq = PathQuery::new_unsized(vec![TEST_LEAF.to_vec(), b"plain".to_vec()], q.clone());
    let writer = Arc::clone(&db);
    let plain_proof = with_after_snapshot_hook(
        move || write_plain_and_counted(&writer, b"v2"),
        || db.prove_query(&plain_pq, None, v).unwrap().unwrap(),
    );
    assert_ne!(root_hash(&db, v), root_before_plain);
    let (verified_root, results) = GroveDb::verify_query(&plain_proof, &plain_pq, v).unwrap();
    assert_eq!(verified_root, root_before_plain);
    assert_eq!(results.len(), 4);
    for (_, _, elem) in results {
        assert_eq!(elem.unwrap(), Element::new_item(b"v1".to_vec()));
    }

    // 2. Global count-offset reference rows (`prove_count_offset_layer_v1`).
    let root_before_counted = root_hash(&db, v);
    let counted_pq = PathQuery::new(
        vec![TEST_LEAF.to_vec(), b"counted".to_vec()],
        SizedQuery::new(q.clone(), Some(3), Some(1)),
    );
    let writer = Arc::clone(&db);
    let counted_proof = with_after_snapshot_hook(
        move || write_plain_and_counted(&writer, b"v3"),
        || db.prove_query(&counted_pq, None, v).unwrap().unwrap(),
    );
    assert_ne!(root_hash(&db, v), root_before_counted);
    let (verified_root, results) = GroveDb::verify_query(&counted_proof, &counted_pq, v).unwrap();
    assert_eq!(verified_root, root_before_counted);
    assert_eq!(results.len(), 3);
    for (_, _, elem) in results {
        assert_eq!(elem.unwrap(), Element::new_item(b"v2".to_vec()));
    }

    // 3. Filler bidirectional reference rows (`rewrite_filler_bidirectional_row_v1`).
    // Put a child tree `sub` with 2 items at key 0x00 and bidirectional references at
    // keys 0x01..0x04. A query with global limit=2 and a conditional subquery on 0x00
    // emits 0x00 and 0x01 in the parent Merk proof; descending into 0x00 spends both
    // limit slots, so 0x01 is rewritten past the limit as a filler bidirectional row.
    // Only b_items[1] is modified in the hook, isolating `rewrite_filler_bidirectional_row_v1`.
    db.insert(
        &[TEST_LEAF, b"b_refs"],
        &[0u8],
        Element::empty_tree(),
        None,
        None,
        v,
    )
    .unwrap()
    .unwrap();
    for s in 0u8..2 {
        db.insert(
            &[TEST_LEAF, b"b_refs", &[0u8]],
            &[s],
            Element::new_item(vec![s]),
            None,
            None,
            v,
        )
        .unwrap()
        .unwrap();
    }
    let root_before_bidi = root_hash(&db, v);
    let mut sub_q = Query::new();
    sub_q.insert_all();
    let mut bidi_q = Query::new();
    bidi_q.insert_all();
    bidi_q.add_conditional_subquery(
        grovedb_merk::proofs::query::QueryItem::Key(vec![0u8]),
        None,
        Some(sub_q),
    );
    let bidi_pq = PathQuery::new(
        vec![TEST_LEAF.to_vec(), b"b_refs".to_vec()],
        SizedQuery::new(bidi_q, Some(2), None),
    );
    let writer = Arc::clone(&db);
    let bidi_proof = with_after_snapshot_hook(
        move || {
            writer
                .insert(
                    &[TEST_LEAF, b"b_items"],
                    &[1u8],
                    Element::new_item_allowing_bidirectional_references(b"b_v2".to_vec()),
                    bidi_opts.clone(),
                    None,
                    v,
                )
                .unwrap()
                .unwrap();
        },
        || db.prove_query(&bidi_pq, None, v).unwrap().unwrap(),
    );
    assert_ne!(root_hash(&db, v), root_before_bidi);
    let (verified_root, results) = GroveDb::verify_query(&bidi_proof, &bidi_pq, v).unwrap();
    assert_eq!(verified_root, root_before_bidi);
    assert_eq!(results.len(), 2);
}

#[test]
fn proved_references_match_fresh_bytes_and_cost() {
    let v = GroveVersion::latest();
    let db = make_test_grovedb(v);

    db.apply_batch(
        vec![
            Op::insert_or_replace_op(
                vec![TEST_LEAF.to_vec()],
                b"plain".to_vec(),
                Element::empty_tree(),
            ),
            Op::insert_or_replace_op(
                vec![TEST_LEAF.to_vec()],
                b"mid".to_vec(),
                Element::empty_tree(),
            ),
            Op::insert_or_replace_op(
                vec![TEST_LEAF.to_vec()],
                b"chain".to_vec(),
                Element::empty_tree(),
            ),
            Op::insert_or_replace_op(
                vec![TEST_LEAF.to_vec()],
                b"counted".to_vec(),
                Element::empty_provable_count_tree(),
            ),
            Op::insert_or_replace_op(
                vec![TEST_LEAF.to_vec()],
                b"b_items".to_vec(),
                Element::empty_tree(),
            ),
            Op::insert_or_replace_op(
                vec![TEST_LEAF.to_vec()],
                b"b_refs".to_vec(),
                Element::empty_tree(),
            ),
        ],
        None,
        None,
        v,
    )
    .unwrap()
    .unwrap();

    let mut ops = Vec::new();
    for k in 0u8..6 {
        ops.push(Op::insert_or_replace_op(
            vec![ANOTHER_TEST_LEAF.to_vec()],
            vec![k],
            Element::new_item(vec![k; k as usize + 1]),
        ));
        ops.push(Op::insert_or_replace_op(
            vec![TEST_LEAF.to_vec(), b"plain".to_vec()],
            vec![k],
            abs_ref(ANOTHER_TEST_LEAF, &[k]),
        ));
        ops.push(Op::insert_or_replace_op(
            vec![TEST_LEAF.to_vec(), b"mid".to_vec()],
            vec![k],
            abs_ref(ANOTHER_TEST_LEAF, &[k]),
        ));
        ops.push(Op::insert_or_replace_op(
            vec![TEST_LEAF.to_vec(), b"chain".to_vec()],
            vec![k],
            Element::new_reference(AbsolutePathReference(vec![
                TEST_LEAF.to_vec(),
                b"mid".to_vec(),
                vec![k],
            ])),
        ));
        ops.push(Op::insert_or_replace_op(
            vec![TEST_LEAF.to_vec(), b"counted".to_vec()],
            vec![k],
            abs_ref(ANOTHER_TEST_LEAF, &[k]),
        ));
    }
    db.apply_batch(ops, None, None, v).unwrap().unwrap();

    let bidi_opts = Some(InsertOptions {
        backwards_references: BackwardsReferences::Check,
        ..Default::default()
    });
    for k in 0u8..6 {
        db.insert(
            &[TEST_LEAF, b"b_items"],
            &[k],
            Element::new_item_allowing_bidirectional_references(vec![k; 4]),
            bidi_opts.clone(),
            None,
            v,
        )
        .unwrap()
        .unwrap();
        db.insert(
            &[TEST_LEAF, b"b_refs"],
            &[k],
            abs_bidi(&[TEST_LEAF, b"b_items"], &[k]),
            bidi_opts.clone(),
            None,
            v,
        )
        .unwrap()
        .unwrap();
    }

    // Plain references (both directions): 6 rows -> 1 target -> 5 reuses.
    for left_to_right in [true, false] {
        let mut q = Query::new_with_direction(left_to_right);
        q.insert_all();
        let pq = PathQuery::new_unsized(vec![TEST_LEAF.to_vec(), b"plain".to_vec()], q);
        assert_v1_reuse_matches_fresh(&db, &pq, 5, v);
    }

    // Chained 2-hop references: 6 rows -> mid + ANOTHER_TEST_LEAF -> 10 reuses.
    let mut q = Query::new();
    q.insert_all();
    let chain_pq = PathQuery::new_unsized(vec![TEST_LEAF.to_vec(), b"chain".to_vec()], q.clone());
    assert_v1_reuse_matches_fresh(&db, &chain_pq, 10, v);

    // Bidirectional references: full range (5 reuses) and filler rows past limit
    // reusing the target Merk opened in a child layer.
    let bidi_full = PathQuery::new_unsized(vec![TEST_LEAF.to_vec(), b"b_refs".to_vec()], q.clone());
    assert_v1_reuse_matches_fresh(&db, &bidi_full, 5, v);
    db.insert(
        &[TEST_LEAF, b"b_refs"],
        &[0u8],
        Element::empty_tree(),
        None,
        None,
        v,
    )
    .unwrap()
    .unwrap();
    for s in 0u8..3 {
        db.insert(
            &[TEST_LEAF, b"b_refs", &[0u8]],
            &[s],
            abs_bidi(&[TEST_LEAF, b"b_items"], &[s]),
            bidi_opts.clone(),
            None,
            v,
        )
        .unwrap()
        .unwrap();
    }
    let mut sub_q = Query::new();
    sub_q.insert_all();
    let mut bidi_filler_q = Query::new();
    bidi_filler_q.insert_all();
    bidi_filler_q.add_conditional_subquery(
        grovedb_merk::proofs::query::QueryItem::Key(vec![0u8]),
        None,
        Some(sub_q),
    );
    // Global limit=3 emits 0x00, 0x01, 0x02 at b_refs; 0x00's 3 bidirectional refs
    // exhaust the limit (2 reuses), then filler rows 0x01 and 0x02 reuse b_items (2 more).
    let bidi_filler = PathQuery::new(
        vec![TEST_LEAF.to_vec(), b"b_refs".to_vec()],
        SizedQuery::new(bidi_filler_q, Some(3), None),
    );
    assert_v1_reuse_matches_fresh(&db, &bidi_filler, 4, v);

    // Global count-offset paginated references: 4 returned rows -> 3 reuses.
    let counted_global = PathQuery::new(
        vec![TEST_LEAF.to_vec(), b"counted".to_vec()],
        SizedQuery::new(q.clone(), Some(4), Some(1)),
    );
    assert_v1_reuse_matches_fresh(&db, &counted_global, 3, v);

    // Branch-local count-offset paginated references: 4 returned rows -> 3 reuses.
    let mut sub = Query::new();
    sub.insert_all();
    sub.offset = Some(1);
    sub.limit = Some(4);
    let mut outer = Query::new();
    outer.insert_key(b"counted".to_vec());
    outer.set_subquery(sub);
    let counted_local = PathQuery::new_unsized(vec![TEST_LEAF.to_vec()], outer);
    assert_v1_reuse_matches_fresh(&db, &counted_local, 3, v);
}

#[test]
fn indexed_target_chain_reuses_primary_and_reference_targets_with_identical_bytes_and_cost() {
    let v = GroveVersion::latest();
    let db = make_test_grovedb(v);
    let idx_path = vec![TEST_LEAF.to_vec(), b"idx".to_vec()];

    db.insert(
        &[TEST_LEAF],
        b"idx",
        Element::empty_provable_sum_indexed_tree(),
        None,
        None,
        v,
    )
    .unwrap()
    .unwrap();

    // Shared target subtree plus > MAX_REFERENCE_HOPS distinct subtrees to also
    // exercise the bounded-cache fallback in `ReferenceMerks::read`.
    let distinct = MAX_REFERENCE_HOPS + 2;
    for t in 0..distinct {
        let name = format!("t{t}").into_bytes();
        db.insert(
            &[ANOTHER_TEST_LEAF],
            &name,
            Element::empty_tree(),
            None,
            None,
            v,
        )
        .unwrap()
        .unwrap();
        db.insert(
            &[ANOTHER_TEST_LEAF, name.as_slice()],
            b"v",
            Element::new_item(vec![t as u8; 4]),
            None,
            None,
            v,
        )
        .unwrap()
        .unwrap();
    }

    let mut keys = Vec::new();
    // 5 rows pointing to the same target subtree `t0`.
    for i in 0u8..5 {
        let key = format!("shared_{i}").into_bytes();
        let elem = Element::new_reference_with_sum_item(
            AbsolutePathReference(vec![
                ANOTHER_TEST_LEAF.to_vec(),
                b"t0".to_vec(),
                b"v".to_vec(),
            ]),
            100 + i as i64,
        );
        db.insert_into_provable_sum_indexed_tree(&[TEST_LEAF, b"idx"], &key, elem, None, v)
            .unwrap()
            .unwrap();
        keys.push(key);
    }
    // Distinct target subtrees beyond MAX_REFERENCE_HOPS.
    for t in 1..distinct {
        let key = format!("dist_{t:02}").into_bytes();
        let name = format!("t{t}").into_bytes();
        let elem = Element::new_reference_with_sum_item(
            AbsolutePathReference(vec![ANOTHER_TEST_LEAF.to_vec(), name, b"v".to_vec()]),
            10 + t as i64,
        );
        db.insert_into_provable_sum_indexed_tree(&[TEST_LEAF, b"idx"], &key, elem, None, v)
            .unwrap()
            .unwrap();
        keys.push(key);
    }

    let tx = db.start_snapshot_read_transaction();
    let batch = StorageBatch::new();

    // Opening fresh on every row.
    REUSED_MERKS.set(0);
    let mut fresh_cost = OperationCost::default();
    let mut fresh_chains = Vec::with_capacity(keys.len());
    for key in &keys {
        let mut head = None;
        let mut targets = ReferenceMerks::default();
        let chain =
            build_target_chain(&db, &idx_path, &mut head, &mut targets, key, &tx, &batch, v)
                .unwrap_add_cost(&mut fresh_cost)
                .unwrap();
        fresh_chains.push(chain);
    }
    assert_eq!(REUSED_MERKS.get(), 0);

    // Reusing primary and reference target Merks across all rows.
    REUSED_MERKS.set(0);
    let mut reused_cost = OperationCost::default();
    let mut reused_chains = Vec::with_capacity(keys.len());
    let mut head = None;
    let mut targets = ReferenceMerks::default();
    for key in &keys {
        let chain =
            build_target_chain(&db, &idx_path, &mut head, &mut targets, key, &tx, &batch, v)
                .unwrap_add_cost(&mut reused_cost)
                .unwrap();
        reused_chains.push(chain);
    }
    // Primary reused on every row after the first; `t0` reused on the 4 remaining shared rows.
    assert_eq!(REUSED_MERKS.get(), (keys.len() - 1) + 4);
    assert_eq!(reused_cost, fresh_cost);
    assert_eq!(reused_chains, fresh_chains);

    // End-to-end axis proof also reuses primary + shared target and verifies.
    let pq = PathQuery::new_axis_top_k(idx_path, IndexAxis::Sum, keys.len() as u16, 0, true);
    REUSED_MERKS.set(0);
    let proof = db.prove_query(&pq, None, v).unwrap().unwrap();
    assert_eq!(REUSED_MERKS.get(), (keys.len() - 1) + 4);
    GroveDb::verify_path_query(&proof, &pq, v).unwrap();
}
