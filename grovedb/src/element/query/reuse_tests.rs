use grovedb_costs::{CostsExt, OperationCost};
use grovedb_version::version::{v3::GROVE_V3, GroveVersion, GROVE_VERSIONS};

use super::{
    ElementQueryExtensions, PathQueryPushArgs, QueryElementResultType as ITEMS, QueryOptions,
};
use crate::{
    reference_path::ReferencePathType::AbsolutePathReference,
    tests::{
        faultable_reads::with_one_failed_parent_read, make_test_grovedb, TempGroveDb,
        ANOTHER_TEST_LEAF, TEST_LEAF,
    },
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
            for parent in [TEST_LEAF, ANOTHER_TEST_LEAF] {
                let (result, reopened) = with_one_failed_parent_read(parent, 1, || run(&p));
                assert_eq!(reopened, cfg!(debug_assertions));
                assert_eq!(result.cost, cost);
                assert_eq!(result.value.unwrap().0.to_elements(), expected);
            }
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
    for (tx, expected_opens, expected_value) in [
        (&snapshot, 1 + usize::from(cfg!(debug_assertions)), 0),
        (&live, 2, 2),
    ] {
        let opens = std::cell::Cell::new(0);
        let mut slot = None;
        let mut read = || {
            QueryMerk::read(
                &mut slot,
                tx,
                || {
                    opens.set(opens.get() + 1);
                    merk_optional_tx(&db.db, (&[TEST_LEAF]).into(), tx, None, v)
                },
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
        assert_eq!(opens.get(), expected_opens);
    }
}
