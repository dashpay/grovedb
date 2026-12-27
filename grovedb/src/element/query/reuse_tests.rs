use grovedb_costs::{CostsExt, OperationCost};
use grovedb_version::version::{v3::GROVE_V3, GroveVersion, GROVE_VERSIONS};
use integer_encoding::VarInt;

use super::{
    ElementQueryExtensions, PathQueryPushArgs, QueryElementResultType as ITEMS, QueryOptions,
};
use crate::{
    operations::{get::MAX_REFERENCE_HOPS, QueryItemOrSumReturnType},
    reference_path::ReferencePathType::AbsolutePathReference,
    tests::{
        faultable_reads::{with_hook_on_parent_read, with_one_failed_parent_read},
        make_test_grovedb, TempGroveDb, ANOTHER_TEST_LEAF, TEST_LEAF,
    },
    util::compat::REUSED_MERKS,
    Element, Error, PathQuery, Query, SizedQuery,
};

fn insert(db: &TempGroveDb, tree: &[u8], k: u8, element: Element, v: &GroveVersion) {
    db.insert(&[tree], &[k], element, None, None, v)
        .value
        .unwrap();
}

fn reference(tree: &[u8], key: u8) -> Element {
    Element::new_reference(AbsolutePathReference(vec![tree.to_vec(), vec![key]]))
}

fn keys(order: &[u8]) -> PathQuery {
    let mut q = Query::new();
    q.insert_keys(order.iter().map(|&k| vec![k]).collect());
    PathQuery::new_unsized(vec![TEST_LEAF.to_vec()], q)
}

#[test]
fn repeated_keys_and_reference_targets_open_once_and_charge_every_read() {
    for v in GROVE_VERSIONS {
        let db = make_test_grovedb(v);
        for k in 0..5 {
            let item = Element::new_item(vec![k; k as usize + 1]);
            insert(&db, ANOTHER_TEST_LEAF, k, item, v);
            insert(&db, TEST_LEAF, k, reference(ANOTHER_TEST_LEAF, k), v);
        }
        for cache in [false, true] {
            let run = |p: &PathQuery| db.query(p, cache, false, true, ITEMS, None, v);
            let mut cost = OperationCost::default();
            let mut expected = Vec::new();
            for k in (0..6).rev() {
                let (rows, _) = run(&keys(&[k])).unwrap_add_cost(&mut cost).unwrap();
                expected.extend(rows.to_elements());
            }
            let mut p = keys(&[0, 1, 2, 3, 4, 5]);
            p.query.query.left_to_right = false;
            REUSED_MERKS.set(0);
            let result = run(&p);
            // Six keys in one subtree, then five references into another.
            assert_eq!(REUSED_MERKS.get(), 5 + 4);
            assert_eq!(result.cost, cost);
            assert_eq!(result.value.unwrap().0.to_elements(), expected);
        }
    }
}

#[test]
fn commit_between_key_items_refreshes_the_cached_root_and_cost() {
    thread_local! {
        static DB: TempGroveDb = make_test_grovedb(GroveVersion::latest());
    }
    let v = GroveVersion::latest();
    DB.with(|db| {
        for k in 0..3 {
            insert(db, TEST_LEAF, k, Element::new_item(vec![k]), v);
        }
        let snapshot = db.start_snapshot_read_transaction();
        let raw = |ks: &[u8], tx| db.query_raw(&keys(ks), true, true, true, ITEMS, tx, v);
        let first = raw(&[0], None);
        let result = Element::get_query_apply_function(
            &db.db,
            &[TEST_LEAF],
            &keys(&[0, 1]).query,
            QueryOptions::default(),
            ITEMS,
            None,
            |args: PathQueryPushArgs, v| {
                if args.key == Some(&[0]) {
                    DB.with(|db| insert(db, TEST_LEAF, 1, Element::new_item(vec![9; 256]), v));
                }
                Element::basic_push(args, v).wrap_with_cost(Default::default())
            },
            v,
        );
        let second = raw(&[1], None);
        assert_eq!(result.cost, first.cost + second.cost);
        assert_eq!(
            result.value.unwrap().0.to_elements(),
            vec![Element::new_item(vec![0]), Element::new_item(vec![9; 256])]
        );
        let pinned = raw(&[0, 1], Some(&snapshot));
        assert_eq!(
            pinned.value.unwrap().0.to_elements(),
            vec![Element::new_item(vec![0]), Element::new_item(vec![1])]
        );
    });
}

#[test]
fn reference_errors_stop_at_the_first_failed_hop() {
    let db = make_test_grovedb(&GROVE_V3);
    let target = ANOTHER_TEST_LEAF;
    let put = |tree: &[u8], k, e| insert(&db, tree, k, e, &GROVE_V3);
    for k in 0..=14 {
        put(target, k, Element::new_item(vec![k]));
    }
    put(TEST_LEAF, 8, reference(target, 1));
    for k in [0, 1, 2, 4] {
        put(TEST_LEAF, k, reference(target, k));
    }
    db.delete(&[target], &[1], None, None, &GROVE_V3)
        .value
        .unwrap();
    put(target, 2, reference(target, 3));
    put(target, 3, reference(target, 2));
    for k in 4..14 {
        put(target, k, reference(target, k + 1));
    }
    for v in GROVE_VERSIONS {
        for k in [1, 2, 4] {
            let p = keys(&[0, k, 8]);
            let mut cost = db.query_raw(&p, true, true, true, ITEMS, None, v).cost;
            let follow = |i| db.follow_reference((&[target, &[i]]).into(), true, None, v);
            follow(0).unwrap_add_cost(&mut cost).unwrap();
            let expected = follow(k).unwrap_add_cost(&mut cost).unwrap_err();
            assert!(matches!(
                (k, &expected),
                (1, Error::CorruptedReferencePathKeyNotFound(_))
                    | (2, Error::CyclicReference)
                    | (4, Error::ReferenceLimit)
            ));
            let result = db.query(&p, true, true, true, ITEMS, None, v);
            assert_eq!(result.cost, cost);
            assert_eq!(result.value.unwrap_err().to_string(), expected.to_string());
        }
        let p = PathQuery::new(
            vec![TEST_LEAF.to_vec()],
            SizedQuery::new(Query::new_range_full(), Some(1), None),
        );
        assert_eq!(
            db.query(&p, true, true, true, ITEMS, None, v)
                .value
                .unwrap()
                .0
                .len(),
            1
        );
    }
}

#[test]
fn late_missing_or_corrupt_parent_is_only_read_when_selected() {
    use crate::tests::common::EMPTY_PATH;
    use grovedb_storage::{Storage, StorageContext};
    let v = GroveVersion::latest();
    let db = make_test_grovedb(v);
    insert(&db, TEST_LEAF, 0, Element::new_item(vec![0]), v);
    insert(&db, ANOTHER_TEST_LEAF, 1, Element::new_item(vec![1]), v);
    insert(&db, TEST_LEAF, 1, reference(ANOTHER_TEST_LEAF, 1), v);
    for corrupt in [false, true] {
        let tx = db.start_transaction();
        let root = db
            .db
            .get_immediate_storage_context(EMPTY_PATH, &tx)
            .unwrap();
        if corrupt {
            root.put(ANOTHER_TEST_LEAF, &[0xff], None, None)
                .value
                .unwrap();
        } else {
            root.delete(ANOTHER_TEST_LEAF, None).value.unwrap();
        }
        for v in GROVE_VERSIONS {
            let run = |p: &PathQuery| db.query(p, true, false, true, ITEMS, Some(&tx), v);
            let mut p = keys(&[0, 1]);
            p.query.limit = Some(1);
            let (limited, reached) = with_one_failed_parent_read(ANOTHER_TEST_LEAF, 0, || run(&p));
            assert!(!reached);
            assert_eq!(
                limited.value.unwrap().0.to_elements(),
                vec![Element::new_item(vec![0])]
            );
            p.query.limit = None;
            let expected =
                db.follow_reference((&[ANOTHER_TEST_LEAF, &[1]]).into(), true, Some(&tx), v);
            let result = run(&p);
            assert_eq!(
                result.cost,
                db.query_raw(&p, true, false, true, ITEMS, Some(&tx), v)
                    .cost
                    + expected.cost
            );
            assert_eq!(
                result.value.unwrap_err().to_string(),
                expected.value.unwrap_err().to_string()
            );
        }
    }
}

#[test]
fn references_into_many_sibling_subtrees_read_their_own_target() {
    // More targets than are kept open, all with the same key and path length.
    const TREES: u8 = 13;
    for v in GROVE_VERSIONS {
        let db = make_test_grovedb(v);
        for i in 0..TREES {
            insert(&db, ANOTHER_TEST_LEAF, i, Element::empty_tree(), v);
            db.insert(
                &[ANOTHER_TEST_LEAF, &[i]],
                b"k",
                Element::new_item(vec![i; i as usize + 1]),
                None,
                None,
                v,
            )
            .value
            .unwrap();
            let target =
                AbsolutePathReference(vec![ANOTHER_TEST_LEAF.to_vec(), vec![i], b"k".to_vec()]);
            for k in [i, i + 100] {
                insert(&db, TEST_LEAF, k, Element::new_reference(target.clone()), v);
            }
        }
        let run = |p: &PathQuery| db.query(p, true, true, true, ITEMS, None, v);
        let order: Vec<u8> = (0..TREES).chain(100..100 + TREES).collect();
        let mut cost = OperationCost::default();
        let mut expected = Vec::new();
        for &k in &order {
            let (rows, _) = run(&keys(&[k])).unwrap_add_cost(&mut cost).unwrap();
            assert_eq!(
                rows.clone().to_elements(),
                vec![Element::new_item(vec![k % 100; (k % 100) as usize + 1])]
            );
            expected.extend(rows.to_elements());
        }
        let result = run(&keys(&order));
        assert_eq!(result.cost, cost);
        assert_eq!(result.value.unwrap().0.to_elements(), expected);
    }
}

#[test]
fn a_write_by_the_push_function_is_seen_by_the_next_key() {
    thread_local! {
        static DB: TempGroveDb = make_test_grovedb(GroveVersion::latest());
    }
    let v = GroveVersion::latest();
    DB.with(|db| {
        for k in 0..3 {
            insert(db, TEST_LEAF, k, Element::new_item(vec![k]), v);
        }
        let tx = db.start_transaction();
        let result = Element::get_query_apply_function(
            &db.db,
            &[TEST_LEAF],
            &keys(&[0, 1]).query,
            QueryOptions::default(),
            ITEMS,
            Some(&tx),
            |args: PathQueryPushArgs, v| {
                if args.key == Some(&[0]) {
                    let item = Element::new_item(vec![9; 256]);
                    DB.with(|db| {
                        db.insert(&[TEST_LEAF], &[1], item, None, args.transaction, v)
                            .value
                            .unwrap()
                    });
                }
                Element::basic_push(args, v).wrap_with_cost(Default::default())
            },
            v,
        );
        assert_eq!(
            result.value.unwrap().0.to_elements(),
            vec![Element::new_item(vec![0]), Element::new_item(vec![9; 256])]
        );
    });
}

#[test]
fn a_commit_ends_the_reuse_except_on_a_snapshot() {
    use crate::util::compat::{merk_optional_tx, QueryMerk};
    use grovedb_merk::element::get::ElementFetchFromStorageExtensions;
    let v = GroveVersion::latest();
    let db = make_test_grovedb(v);
    insert(&db, TEST_LEAF, 0, Element::new_item(vec![0]), v);
    let live = db.start_transaction();
    let snapshot = db.start_snapshot_read_transaction();
    for (tx, expected_reuses, expected_value) in [(&snapshot, 1, 0), (&live, 0, 2)] {
        REUSED_MERKS.set(0);
        let mut slot = None;
        let mut read = || {
            QueryMerk::read(
                &mut slot,
                tx,
                || merk_optional_tx(&db.db, (&[TEST_LEAF]).into(), tx, None, v),
                |merk| Element::get(merk, [0], true, v).map_err(Into::into),
            )
        };
        let first = read();
        insert(&db, TEST_LEAF, 0, Element::new_item(vec![2]), v);
        let second = read();
        assert_eq!(
            second.value.unwrap(),
            Element::new_item(vec![expected_value])
        );
        assert_eq!(first.cost, second.cost);
        assert_eq!(REUSED_MERKS.get(), expected_reuses);
    }
}

#[test]
fn query_item_value_and_sum_reuse_reference_targets_and_charge_every_read() {
    for v in GROVE_VERSIONS {
        let db = make_test_grovedb(v);
        insert(&db, ANOTHER_TEST_LEAF, b's', Element::empty_sum_tree(), v);
        for k in 0..5u8 {
            let item = Element::new_item(vec![k; k as usize + 1]);
            insert(&db, ANOTHER_TEST_LEAF, k, item, v);
            insert(&db, TEST_LEAF, k, reference(ANOTHER_TEST_LEAF, k), v);
            db.insert(
                &[ANOTHER_TEST_LEAF, b"s"],
                &[k],
                Element::new_sum_item((k as i64 + 1) * 10),
                None,
                None,
                v,
            )
            .value
            .unwrap();
            let sum_ref = Element::new_reference(AbsolutePathReference(vec![
                ANOTHER_TEST_LEAF.to_vec(),
                b"s".to_vec(),
                vec![k],
            ]));
            insert(&db, TEST_LEAF, k + 10, sum_ref, v);
        }
        for cache in [false, true] {
            let mut p = keys(&[0, 1, 2, 3, 4, 5]);
            p.query.query.left_to_right = false;

            let mut expected_vals = Vec::new();
            let mut expected_val_cost = OperationCost::default();
            for k in (0..6).rev() {
                let (rows, _) = db
                    .query_item_value(&keys(&[k]), cache, false, true, None, v)
                    .unwrap_add_cost(&mut expected_val_cost)
                    .unwrap();
                expected_vals.extend(rows);
            }
            REUSED_MERKS.set(0);
            let result = db.query_item_value(&p, cache, false, true, None, v);
            assert_eq!(REUSED_MERKS.get(), 5 + 4);
            assert_eq!(result.cost, expected_val_cost);
            assert_eq!(result.value.unwrap().0, expected_vals);

            let mut expected_val_or_sum = Vec::new();
            let mut expected_vos_cost = OperationCost::default();
            let mut p_mixed = keys(&[0, 1, 2, 10, 11, 5]);
            p_mixed.query.query.left_to_right = false;
            for k in [5, 11, 10, 2, 1, 0] {
                let (rows, _) = db
                    .query_item_value_or_sum(&keys(&[k]), cache, false, true, None, v)
                    .unwrap_add_cost(&mut expected_vos_cost)
                    .unwrap();
                expected_val_or_sum.extend(rows);
            }
            REUSED_MERKS.set(0);
            let result = db.query_item_value_or_sum(&p_mixed, cache, false, true, None, v);
            // 5 key reuses in TEST_LEAF + 2 in ANOTHER_TEST_LEAF + 1 in ANOTHER_TEST_LEAF/s.
            assert_eq!(REUSED_MERKS.get(), 5 + 2 + 1);
            assert_eq!(result.cost, expected_vos_cost);
            assert_eq!(result.value.unwrap().0, expected_val_or_sum);

            let mut expected_sums = Vec::new();
            let mut expected_sums_cost = OperationCost::default();
            let p_sums = keys(&[10, 11, 12, 13, 14]);
            for k in 10..15 {
                let (rows, _) = db
                    .query_sums(&keys(&[k]), cache, false, true, None, v)
                    .unwrap_add_cost(&mut expected_sums_cost)
                    .unwrap();
                expected_sums.extend(rows);
            }
            REUSED_MERKS.set(0);
            let result = db.query_sums(&p_sums, cache, false, true, None, v);
            assert_eq!(REUSED_MERKS.get(), 4 + 4);
            assert_eq!(result.cost, expected_sums_cost);
            assert_eq!(result.value.unwrap().0, expected_sums);

            let p_range = PathQuery::new_unsized(vec![TEST_LEAF.to_vec()], {
                let mut q = Query::new();
                q.insert_range_inclusive(vec![0]..=vec![4]);
                q
            });
            let mut expected_encoded_cost = db
                .query_many_raw(&[&p_range], cache, false, true, ITEMS, None, v)
                .cost;
            for k in 0..5u8 {
                db.follow_reference((&[ANOTHER_TEST_LEAF, &[k]]).into(), cache, None, v)
                    .unwrap_add_cost(&mut expected_encoded_cost)
                    .unwrap();
            }
            REUSED_MERKS.set(0);
            #[allow(deprecated)]
            let result = db.query_encoded_many(&[&p_range], cache, false, true, None, v);
            assert_eq!(REUSED_MERKS.get(), 4);
            assert_eq!(result.cost, expected_encoded_cost);
            let mut expected_asc = expected_vals;
            expected_asc.reverse();
            assert_eq!(result.value.unwrap(), expected_asc);
        }
    }
}

#[test]
fn commit_between_reference_rows_refreshes_query_item_value_and_sum() {
    use std::cell::RefCell;

    thread_local! {
        static DB: RefCell<Option<TempGroveDb>> = const { RefCell::new(None) };
    }
    let v = GroveVersion::latest();
    const TARGET_A: &[u8] = b"a";
    const TARGET_B: &[u8] = b"b";
    let a: &[&[u8]] = &[ANOTHER_TEST_LEAF, TARGET_A];
    let b: &[&[u8]] = &[ANOTHER_TEST_LEAF, TARGET_B];

    for use_snapshot in [false, true] {
        for (round, new_sum) in [(0usize, 100i64), (1, 200), (2, 300), (3, 400)] {
            let db = make_test_grovedb(v);
            insert(
                &db,
                ANOTHER_TEST_LEAF,
                TARGET_A[0],
                Element::empty_sum_tree(),
                v,
            );
            insert(
                &db,
                ANOTHER_TEST_LEAF,
                TARGET_B[0],
                Element::empty_sum_tree(),
                v,
            );

            db.insert(a, &[0], Element::new_sum_item(10), None, None, v)
                .value
                .unwrap();
            db.insert(a, &[2], Element::new_sum_item(20), None, None, v)
                .value
                .unwrap();
            db.insert(b, &[1], Element::new_sum_item(15), None, None, v)
                .value
                .unwrap();

            let ref_to = |tree: &[u8], k: u8| {
                Element::new_reference(AbsolutePathReference(vec![
                    ANOTHER_TEST_LEAF.to_vec(),
                    tree.to_vec(),
                    vec![k],
                ]))
            };
            insert(&db, TEST_LEAF, 0, ref_to(TARGET_A, 0), v);
            insert(&db, TEST_LEAF, 1, ref_to(TARGET_B, 1), v);
            insert(&db, TEST_LEAF, 2, ref_to(TARGET_A, 2), v);

            // RangeFull avoids Key-item reuse on TEST_LEAF so REUSED_MERKS counts only targets.
            let range = PathQuery::new_unsized(vec![TEST_LEAF.to_vec()], Query::new_range_full());
            let raw_cost = db.query_raw(&range, true, true, true, ITEMS, None, v).cost;
            let pre_follow_0 = db
                .follow_reference((&[ANOTHER_TEST_LEAF, TARGET_A, &[0]]).into(), true, None, v)
                .cost;
            let pre_follow_1 = db
                .follow_reference((&[ANOTHER_TEST_LEAF, TARGET_B, &[1]]).into(), true, None, v)
                .cost;
            let pre_follow_2 = db
                .follow_reference((&[ANOTHER_TEST_LEAF, TARGET_A, &[2]]).into(), true, None, v)
                .cost;

            DB.with(|slot| *slot.borrow_mut() = Some(db));

            DB.with(|slot| {
                let db = slot.borrow();
                let db = db.as_ref().unwrap();
                let snapshot = use_snapshot.then(|| db.start_snapshot_read_transaction());
                let tx = snapshot.as_ref();
                REUSED_MERKS.set(0);
                let hook = move || {
                    DB.with(|slot| {
                        let db = slot.borrow();
                        let db = db.as_ref().unwrap();
                        // Update key 2 and insert a new key to change target_a's root cost too.
                        db.insert(a, &[2], Element::new_sum_item(new_sum), None, None, v)
                            .value
                            .unwrap();
                        db.insert(a, &[100], Element::new_sum_item(999), None, None, v)
                            .value
                            .unwrap();
                    });
                };
                let expected_sum = if use_snapshot { 20 } else { new_sum };
                let expected_reuses = usize::from(use_snapshot);
                let (cost, fired) = match round {
                    0 => {
                        let (res, fired) = with_hook_on_parent_read(TARGET_B, hook, || {
                            db.query_item_value(&range, true, true, true, tx, v)
                        });
                        let (vals, _) = res.value.unwrap();
                        assert_eq!(
                            vals,
                            vec![
                                10i64.encode_var_vec(),
                                15i64.encode_var_vec(),
                                expected_sum.encode_var_vec(),
                            ]
                        );
                        (res.cost, fired)
                    }
                    1 => {
                        let (res, fired) = with_hook_on_parent_read(TARGET_B, hook, || {
                            db.query_item_value_or_sum(&range, true, true, true, tx, v)
                        });
                        let (vals, _) = res.value.unwrap();
                        assert_eq!(
                            vals,
                            vec![
                                QueryItemOrSumReturnType::SumValue(10),
                                QueryItemOrSumReturnType::SumValue(15),
                                QueryItemOrSumReturnType::SumValue(expected_sum),
                            ]
                        );
                        (res.cost, fired)
                    }
                    2 => {
                        let (res, fired) = with_hook_on_parent_read(TARGET_B, hook, || {
                            db.query_sums(&range, true, true, true, tx, v)
                        });
                        let (vals, _) = res.value.unwrap();
                        assert_eq!(vals, vec![10, 15, expected_sum]);
                        (res.cost, fired)
                    }
                    _ => {
                        let (res, fired) = with_hook_on_parent_read(TARGET_B, hook, || {
                            #[allow(deprecated)]
                            db.query_encoded_many(&[&range], true, true, true, tx, v)
                        });
                        let vals = res.value.unwrap();
                        assert_eq!(
                            vals,
                            vec![
                                10i64.encode_var_vec(),
                                15i64.encode_var_vec(),
                                expected_sum.encode_var_vec(),
                            ]
                        );
                        (res.cost, fired)
                    }
                };
                assert!(fired);
                assert_eq!(REUSED_MERKS.get(), expected_reuses);
                let follow_2 = if use_snapshot {
                    pre_follow_2
                } else {
                    db.follow_reference(
                        (&[ANOTHER_TEST_LEAF, TARGET_A, &[2]]).into(),
                        true,
                        None,
                        v,
                    )
                    .cost
                };
                assert_eq!(cost, raw_cost + pre_follow_0 + pre_follow_1 + follow_2);
            });
            DB.with(|slot| *slot.borrow_mut() = None);
        }
    }
}

#[test]
fn query_item_value_and_sum_reference_errors_stop_at_the_first_failed_hop() {
    let db = make_test_grovedb(&GROVE_V3);
    insert(
        &db,
        ANOTHER_TEST_LEAF,
        b's',
        Element::empty_sum_tree(),
        &GROVE_V3,
    );
    let target = &[ANOTHER_TEST_LEAF, b"s"];
    let ref_to = |k: u8| {
        Element::new_reference(AbsolutePathReference(vec![
            ANOTHER_TEST_LEAF.to_vec(),
            b"s".to_vec(),
            vec![k],
        ]))
    };
    for k in 0..=14u8 {
        db.insert(
            target,
            &[k],
            Element::new_sum_item(k as i64),
            None,
            None,
            &GROVE_V3,
        )
        .value
        .unwrap();
    }
    insert(&db, TEST_LEAF, 8, ref_to(1), &GROVE_V3);
    for k in [0, 1, 2, 4] {
        insert(&db, TEST_LEAF, k, ref_to(k), &GROVE_V3);
    }
    // Key 3 points to a parent subtree that is deleted afterwards.
    insert(
        &db,
        ANOTHER_TEST_LEAF,
        b'm',
        Element::empty_tree(),
        &GROVE_V3,
    );
    db.insert(
        &[ANOTHER_TEST_LEAF, b"m"],
        &[0],
        Element::new_item(vec![0]),
        None,
        None,
        &GROVE_V3,
    )
    .value
    .unwrap();
    insert(
        &db,
        TEST_LEAF,
        3,
        Element::new_reference(AbsolutePathReference(vec![
            ANOTHER_TEST_LEAF.to_vec(),
            b"m".to_vec(),
            vec![0],
        ])),
        &GROVE_V3,
    );
    db.delete(&[ANOTHER_TEST_LEAF, b"m"], &[0], None, None, &GROVE_V3)
        .value
        .unwrap();
    db.delete(&[ANOTHER_TEST_LEAF], b"m", None, None, &GROVE_V3)
        .value
        .unwrap();
    db.delete(target, &[1], None, None, &GROVE_V3)
        .value
        .unwrap();
    db.insert(target, &[2], ref_to(3), None, None, &GROVE_V3)
        .value
        .unwrap();
    db.insert(target, &[3], ref_to(2), None, None, &GROVE_V3)
        .value
        .unwrap();
    for k in 4..14u8 {
        db.insert(target, &[k], ref_to(k + 1), None, None, &GROVE_V3)
            .value
            .unwrap();
    }
    for v in GROVE_VERSIONS {
        for k in [1, 2, 3, 4] {
            let p = keys(&[0, k, 8]);
            let mut cost = db.query_raw(&p, true, true, true, ITEMS, None, v).cost;
            let follow_target = |i: u8| {
                if i == 3 {
                    db.follow_reference(
                        (&[ANOTHER_TEST_LEAF, b"m".as_slice(), &[0]]).into(),
                        true,
                        None,
                        v,
                    )
                } else {
                    db.follow_reference(
                        (&[ANOTHER_TEST_LEAF, b"s".as_slice(), &[i]]).into(),
                        true,
                        None,
                        v,
                    )
                }
            };
            follow_target(0).unwrap_add_cost(&mut cost).unwrap();
            let expected = follow_target(k).unwrap_add_cost(&mut cost).unwrap_err();
            assert!(matches!(
                (k, &expected),
                (1, Error::CorruptedReferencePathKeyNotFound(_))
                    | (2, Error::CyclicReference)
                    | (3, Error::CorruptedReferencePathParentLayerNotFound(_))
                    | (4, Error::ReferenceLimit)
            ));

            let res_val = db.query_item_value(&p, true, true, true, None, v);
            assert_eq!(res_val.cost, cost);
            assert_eq!(res_val.value.unwrap_err().to_string(), expected.to_string());

            let res_vos = db.query_item_value_or_sum(&p, true, true, true, None, v);
            assert_eq!(res_vos.cost, cost);
            assert_eq!(res_vos.value.unwrap_err().to_string(), expected.to_string());

            let res_sums = db.query_sums(&p, true, true, true, None, v);
            assert_eq!(res_sums.cost, cost);
            assert_eq!(
                res_sums.value.unwrap_err().to_string(),
                expected.to_string()
            );

            #[allow(deprecated)]
            let res_many = db.query_encoded_many(&[&p], true, true, true, None, v);
            assert_eq!(res_many.cost, cost);
            assert_eq!(
                res_many.value.unwrap_err().to_string(),
                expected.to_string()
            );
        }
    }
}

#[test]
fn query_item_value_and_sum_many_reference_targets_keep_at_most_cap() {
    const TREES: u8 = 13;
    for v in GROVE_VERSIONS {
        let db = make_test_grovedb(v);
        for i in 0..TREES {
            insert(&db, ANOTHER_TEST_LEAF, i, Element::empty_sum_tree(), v);
            db.insert(
                &[ANOTHER_TEST_LEAF, &[i]],
                b"k",
                Element::new_sum_item((i as i64 + 1) * 100),
                None,
                None,
                v,
            )
            .value
            .unwrap();
            let target =
                AbsolutePathReference(vec![ANOTHER_TEST_LEAF.to_vec(), vec![i], b"k".to_vec()]);
            for k in [i, i + 100] {
                insert(&db, TEST_LEAF, k, Element::new_reference(target.clone()), v);
            }
        }
        let range = PathQuery::new_unsized(vec![TEST_LEAF.to_vec()], Query::new_range_full());
        let raw_cost = db.query_raw(&range, true, true, true, ITEMS, None, v).cost;
        let mut expected_cost = raw_cost;
        let mut expected_vals = Vec::new();
        let mut expected_vos = Vec::new();
        let mut expected_sums = Vec::new();
        for k in (0..TREES).chain(100..100 + TREES) {
            let i = k % 100;
            db.follow_reference(
                (&[ANOTHER_TEST_LEAF, &[i], b"k".as_slice()]).into(),
                true,
                None,
                v,
            )
            .unwrap_add_cost(&mut expected_cost)
            .unwrap();
            let sum = (i as i64 + 1) * 100;
            expected_vals.push(sum.encode_var_vec());
            expected_vos.push(QueryItemOrSumReturnType::SumValue(sum));
            expected_sums.push(sum);
        }

        REUSED_MERKS.set(0);
        let res = db.query_item_value(&range, true, true, true, None, v);
        assert_eq!(REUSED_MERKS.get(), MAX_REFERENCE_HOPS);
        assert_eq!(res.cost, expected_cost);
        assert_eq!(res.value.unwrap().0, expected_vals);

        REUSED_MERKS.set(0);
        let res = db.query_item_value_or_sum(&range, true, true, true, None, v);
        assert_eq!(REUSED_MERKS.get(), MAX_REFERENCE_HOPS);
        assert_eq!(res.cost, expected_cost);
        assert_eq!(res.value.unwrap().0, expected_vos);

        REUSED_MERKS.set(0);
        let res = db.query_sums(&range, true, true, true, None, v);
        assert_eq!(REUSED_MERKS.get(), MAX_REFERENCE_HOPS);
        assert_eq!(res.cost, expected_cost);
        assert_eq!(res.value.unwrap().0, expected_sums);

        REUSED_MERKS.set(0);
        #[allow(deprecated)]
        let res = db.query_encoded_many(&[&range], true, true, true, None, v);
        assert_eq!(REUSED_MERKS.get(), MAX_REFERENCE_HOPS);
        assert_eq!(res.cost, expected_cost);
        assert_eq!(res.value.unwrap(), expected_vals);
    }
}
