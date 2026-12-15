//! Stop points and finalize on the operations that are not batches, in
//! ordinary trees: inserts, deletes, clears and drops, the marks a write
//! that removes a host takes with it, and what is read before a finalize.

use grovedb_merk::proofs::Query;
use grovedb_version::version::{v5::GROVE_V5, v6::GROVE_V6, GroveVersion};

use super::stop_point_ops_common::{put, stops, Twins, EMPTY};
use crate::{
    operations::{
        delete::{ClearOptions, DeleteOptions},
        insert::InsertOptions,
    },
    query_result_type::QueryResultType,
    BackwardsReferences, Element, GroveDb, PathQuery, TransactionArg,
};

fn item(value: u8) -> Element {
    Element::new_item(vec![value])
}

/// A tree `a` that holds a tree `b`, which holds a tree `d`; a tree `e`
/// with nothing in it under `a`; beside `a` a tree `c`; and an item `i` in
/// each Merk but `e`.
fn nested(db: &GroveDb) {
    let v = &GROVE_V5;
    put(db, EMPTY, b"a", Element::empty_tree(), None, v);
    put(db, EMPTY, b"c", Element::empty_tree(), None, v);
    put(db, EMPTY, b"i", item(1), None, v);
    put(db, &[b"a"], b"b", Element::empty_tree(), None, v);
    put(db, &[b"a"], b"e", Element::empty_tree(), None, v);
    put(db, &[b"a"], b"i", item(2), None, v);
    put(db, &[b"a", b"b"], b"d", Element::empty_tree(), None, v);
    put(db, &[b"a", b"b"], b"i", item(3), None, v);
    put(db, &[b"a", b"b", b"d"], b"i", item(4), None, v);
    put(db, &[b"c"], b"i", item(5), None, v);
}

fn delete<'db>(
    db: &'db GroveDb,
    path: &[&[u8]],
    key: &[u8],
    transaction: TransactionArg<'db, '_>,
    grove_version: &GroveVersion,
) {
    let options = DeleteOptions {
        allow_deleting_non_empty_trees: true,
        deleting_non_empty_trees_returns_error: false,
        ..Default::default()
    };
    db.delete(path, key, Some(options), transaction, grove_version)
        .unwrap()
        .expect("the delete");
}

#[test]
fn a_delete_of_a_tree_takes_the_marks_at_and_under_it() {
    let twins = Twins::made_by(nested);
    let open = twins.open();
    open.both(|db, tx, v| {
        put(db, &[b"a", b"b"], b"k1", item(11), tx, v);
        put(db, &[b"a", b"b", b"d"], b"k2", item(12), tx, v);
        put(db, &[b"c"], b"k3", item(13), tx, v);
    });
    open.marked(&[&[b"a", b"b"], &[b"a", b"b", b"d"], &[b"c"]]);
    // The delete changes `a`, which stops, and takes the host of `b` with
    // everything under it.
    open.both(|db, tx, v| delete(db, &[b"a"], b"b", tx, v));
    open.marked(&[&[b"a"], &[b"c"]]);
    // A tree that is put where the deleted one was is opened by its own
    // host, and no boundary of the deleted one is left to open it by.
    open.both(|db, tx, v| {
        put(db, &[b"a"], b"b", Element::empty_tree(), tx, v);
        put(db, &[b"a", b"b"], b"k4", item(14), tx, v);
        let read = db.get([b"a".as_slice(), b"b"].as_ref(), b"k4", tx, v);
        assert_eq!(read.unwrap().expect("the item"), item(14));
        let gone = db.get([b"a".as_slice(), b"b"].as_ref(), b"k1", tx, v);
        assert!(gone.unwrap().is_err());
    });
    open.marked(&[&[b"a"], &[b"a", b"b"], &[b"c"]]);
    open.close();
}

#[test]
fn a_delete_of_an_item_takes_no_mark() {
    let twins = Twins::made_by(nested);
    let open = twins.open();
    open.both(|db, tx, v| {
        put(db, &[b"a", b"b", b"d"], b"k", item(11), tx, v);
        delete(db, &[b"a", b"b"], b"i", tx, v);
    });
    // The delete of `i` stops at `b`, and the mark under `b` stands.
    open.marked(&[&[b"a", b"b"], &[b"a", b"b", b"d"]]);
    open.close();
}

#[test]
fn a_delete_that_keeps_a_tree_that_is_not_empty_takes_no_mark() {
    let twins = Twins::made_by(nested);
    let open = twins.open();
    open.both(|db, tx, v| {
        put(db, &[b"a", b"e"], b"k", item(11), tx, v);
        // `e` was empty at the last finalize, and is not now.
        let kept = db.delete_if_empty_tree([b"a".as_slice()].as_ref(), b"e", tx, v);
        assert!(!kept.unwrap().expect("the delete answers"));
    });
    open.marked(&[&[b"a", b"e"]]);
    open.both(|db, tx, v| {
        delete(db, &[b"a", b"e"], b"k", tx, v);
        // Empty again, with its mark: the delete takes both.
        let gone = db.delete_if_empty_tree([b"a".as_slice()].as_ref(), b"e", tx, v);
        assert!(gone.unwrap().expect("the delete answers"));
    });
    open.marked(&[&[b"a"]]);
    open.close();
}

#[test]
fn a_delete_with_a_sectional_storage_function_takes_the_marks_at_and_under_the_tree() {
    let twins = Twins::made_by(nested);
    let open = twins.open();
    open.both(|db, tx, v| {
        put(db, &[b"a", b"b", b"d"], b"k", item(11), tx, v);
        let options = DeleteOptions {
            allow_deleting_non_empty_trees: true,
            deleting_non_empty_trees_returns_error: false,
            ..Default::default()
        };
        db.delete_with_sectional_storage_function(
            [b"a".as_slice()].as_ref().into(),
            b"b",
            Some(options),
            tx,
            &mut |_, _, _| panic!("no element here has flags"),
            v,
        )
        .unwrap()
        .expect("the delete");
    });
    open.marked(&[&[b"a"]]);
    open.close();
}

#[test]
fn an_insert_over_a_tree_takes_the_marks_at_and_under_it() {
    let twins = Twins::made_by(nested);
    let open = twins.open();
    open.both(|db, tx, v| {
        put(db, &[b"a", b"b"], b"k1", item(11), tx, v);
        put(db, &[b"a", b"b", b"d"], b"k2", item(12), tx, v);
        let over_a_tree = InsertOptions {
            validate_insertion_does_not_override_tree: false,
            ..Default::default()
        };
        (db.insert(
            [b"a".as_slice()].as_ref(),
            b"b",
            item(20),
            Some(over_a_tree),
            tx,
            v,
        ))
        .unwrap()
        .expect("an item is put over the tree");
    });
    open.marked(&[&[b"a"]]);
    open.close();
}

#[test]
fn an_insert_of_a_tree_over_a_tree_takes_the_boundary_of_the_one_it_replaces() {
    let twins = Twins::made_by(nested);
    let open = twins.open();
    open.both(|db, tx, v| {
        // `e` is written and emptied again: it holds nothing, and it has
        // the boundary of a tree with no aggregate.
        put(db, &[b"a", b"e"], b"k", item(11), tx, v);
        delete(db, &[b"a", b"e"], b"k", tx, v);
        let over_a_tree = InsertOptions {
            validate_insertion_does_not_override_tree: false,
            ..Default::default()
        };
        (db.insert(
            [b"a".as_slice()].as_ref(),
            b"e",
            Element::empty_sum_tree(),
            Some(over_a_tree),
            tx,
            v,
        ))
        .unwrap()
        .expect("a sum tree is put over the tree");
        // The Merk under the new element is one that keeps a sum.
        put(db, &[b"a", b"e"], b"s", Element::new_sum_item(7), tx, v);
    });
    open.marked(&[&[b"a"], &[b"a", b"e"]]);
    open.close();
}

#[test]
fn an_insert_that_is_refused_takes_no_mark() {
    let twins = Twins::made_by(nested);
    let open = twins.open();
    open.both(|db, tx, v| {
        put(db, &[b"a", b"b"], b"k1", item(11), tx, v);
        let refused = db.insert([b"a".as_slice()].as_ref(), b"b", item(20), None, tx, v);
        assert!(refused.unwrap().is_err());
        let exists = db.insert_if_not_exists([b"a".as_slice()].as_ref(), b"b", item(20), tx, v);
        assert!(!exists.unwrap().expect("the insert answers"));
    });
    open.marked(&[&[b"a", b"b"]]);
    open.close();
}

#[test]
fn the_inserts_that_look_before_they_put_see_what_was_written_since_the_last_finalize() {
    let twins = Twins::made_by(nested);
    let open = twins.open();
    let e: &[&[u8]] = &[b"a", b"e"];
    let a: &[&[u8]] = &[b"a"];
    open.both(|db, tx, v| put(db, e, b"k", item(11), tx, v));
    // `e` held nothing at the last finalize, and its host says so still.
    let answers = open.both_answer(|db, tx, v| {
        let put_first = db.insert_if_not_exists(e, b"k", item(12), tx, v).unwrap();
        let put_new = db.insert_if_not_exists(e, b"n", item(13), tx, v).unwrap();
        let found = db
            .insert_if_not_exists_return_existing_element(e, b"k", item(14), tx, v)
            .unwrap();
        let same = db
            .insert_if_changed_value(e, b"k", item(11), tx, v)
            .unwrap();
        let changed = db
            .insert_if_changed_value(e, b"k", item(15), tx, v)
            .unwrap();
        // The element of a tree is never put over by these: they keep the
        // rule that an insert does not write over a tree.
        let over_a_tree = db
            .insert_if_changed_value(a, b"e", item(16), tx, v)
            .unwrap();
        format!("{put_first:?} {put_new:?} {found:?} {same:?} {changed:?} {over_a_tree:?}")
    });
    assert!(
        answers.starts_with("Ok(false) Ok(true) Ok(Some("),
        "{answers}"
    );
    assert!(answers.contains("OverrideNotAllowed"), "{answers}");
    open.marked(&[&[b"a", b"e"]]);
    open.close();
}

#[test]
fn a_clear_takes_the_marks_under_the_merk_it_clears_and_leaves_its_own() {
    for check_for_subtrees in [false, true] {
        let twins = Twins::made_by(nested);
        let open = twins.open();
        open.both(|db, tx, v| {
            put(db, &[b"a", b"b"], b"k1", item(11), tx, v);
            put(db, &[b"a", b"b", b"d"], b"k2", item(12), tx, v);
            put(db, &[b"c"], b"k3", item(13), tx, v);
            let options = ClearOptions {
                check_for_subtrees,
                allow_deleting_subtrees: true,
                trying_to_clear_with_subtrees_returns_error: true,
                backwards_references: BackwardsReferences::DontCheck,
            };
            let cleared = db.clear_subtree([b"a".as_slice()].as_ref(), Some(options), tx, v);
            assert!(cleared.expect("the clear"));
            assert!(db
                .is_empty_tree([b"a".as_slice()].as_ref(), tx, v)
                .unwrap()
                .expect("the tree is asked"));
        });
        open.marked(&[&[b"a"], &[b"c"]]);
        open.both(|db, tx, v| put(db, &[b"a"], b"k4", item(14), tx, v));
        open.close();
    }
}

#[test]
fn a_clear_of_a_merk_that_was_written_stops_at_it() {
    let twins = Twins::made_by(nested);
    let open = twins.open();
    open.both(|db, tx, v| {
        put(db, &[b"c"], b"k1", item(11), tx, v);
        let cleared = db.clear_subtree([b"c".as_slice()].as_ref(), None, tx, v);
        assert!(cleared.expect("the clear"));
        let gone = db.get([b"c".as_slice()].as_ref(), b"k1", tx, v);
        assert!(gone.unwrap().is_err());
    });
    open.marked(&[&[b"c"]]);
    open.close();
}

#[test]
fn a_drop_of_a_flat_subtree_takes_the_marks_at_and_under_it() {
    let twins = Twins::made_by(nested);
    let open = twins.open();
    open.both(|db, tx, v| {
        put(db, &[b"c"], b"k1", item(11), tx, v);
        put(db, &[b"a", b"b"], b"k2", item(12), tx, v);
        db.drop_flat_subtree(EMPTY, b"c", BackwardsReferences::DontCheck, tx, v)
            .unwrap()
            .expect("the drop");
    });
    // The drop changes the root Merk, which has no host and no mark.
    open.marked(&[&[b"a", b"b"]]);
    open.close();
}

/// Each kind of tree that keeps its elements in one Merk and an aggregate
/// of them, with the element it adds to that aggregate.
fn aggregate_kinds() -> Vec<(&'static [u8], Element, fn(i64) -> Element)> {
    let sum: fn(i64) -> Element = Element::new_sum_item;
    let plain: fn(i64) -> Element = |value| Element::new_item(value.to_be_bytes().to_vec());
    vec![
        (b"sum", Element::empty_sum_tree(), sum),
        (b"big_sum", Element::empty_big_sum_tree(), sum),
        (b"count", Element::empty_count_tree(), plain),
        (b"count_sum", Element::empty_count_sum_tree(), sum),
        (b"count_big_sum", Element::empty_count_big_sum_tree(), sum),
        (b"prov_count", Element::empty_provable_count_tree(), plain),
        (
            b"prov_count_sum",
            Element::empty_provable_count_sum_tree(),
            sum,
        ),
        (b"prov_sum", Element::empty_provable_sum_tree(), sum),
        (b"prov_big_sum", Element::empty_provable_big_sum_tree(), sum),
        (
            b"prov_count_prov_sum",
            Element::empty_provable_count_provable_sum_tree(),
            sum,
        ),
        (
            b"prov_count_prov_big_sum",
            Element::empty_provable_count_provable_big_sum_tree(),
            sum,
        ),
    ]
}

/// A tree of each aggregate kind at the root, each with a tree of its own
/// kind inside, and two elements in each of the two.
fn aggregates(db: &GroveDb) {
    let v = &GROVE_V5;
    for (name, tree, element) in aggregate_kinds() {
        put(db, EMPTY, name, tree.clone(), None, v);
        put(db, &[name], b"inner", tree, None, v);
        for (key, value) in [(b"x", 3), (b"y", 4)] {
            put(db, &[name], key, element(value), None, v);
            put(db, &[name, b"inner"], key, element(value + 10), None, v);
        }
    }
}

#[test]
fn the_aggregates_of_every_kind_of_tree_are_carried_by_a_finalize() {
    let twins = Twins::made_by(aggregates);
    let open = twins.open();
    open.both(|db, tx, v| {
        for (name, _, element) in aggregate_kinds() {
            put(db, &[name, b"inner"], b"z", element(100), tx, v);
            put(db, &[name], b"z", element(200), tx, v);
            // One element is put again with another value, and one leaves.
            put(db, &[name, b"inner"], b"x", element(-50), tx, v);
            delete(db, &[name], b"y", tx, v);
        }
    });
    open.is_not_finalized();
    open.finalize();
    // A second finalize in the transaction carries what was written after
    // the first.
    open.both(|db, tx, v| {
        for (name, _, element) in aggregate_kinds() {
            put(db, &[name, b"inner"], b"w", element(1_000), tx, v);
            delete(db, &[name, b"inner"], b"y", tx, v);
        }
    });
    open.close();
}

#[test]
fn a_get_of_a_tree_whose_subtree_is_marked_is_as_of_the_last_finalize() {
    let twins = Twins::made_by(|db| {
        put(db, EMPTY, b"s", Element::empty_sum_tree(), None, &GROVE_V5);
        put(db, &[b"s"], b"a", Element::new_sum_item(5), None, &GROVE_V5);
    });
    let open = twins.open();
    open.both(|db, tx, v| put(db, &[b"s"], b"b", Element::new_sum_item(7), tx, v));
    let sum_of = |db: &GroveDb, tx, v| {
        let tree = db.get(EMPTY, b"s", tx, v).unwrap().expect("the tree");
        tree.sum_value_or_default()
    };
    let stopped = open.stopped();
    assert_eq!(sum_of(stopped, Some(&open.stopped_tx), &GROVE_V6), 5);
    assert_eq!(
        sum_of(&twins.carried, Some(&open.carried_tx), &GROVE_V5),
        12
    );
    open.is_not_finalized();
    open.finalize();
    assert_eq!(sum_of(stopped, Some(&open.stopped_tx), &GROVE_V6), 12);
    open.close_finalized_or_not();
}

#[test]
fn what_is_in_a_marked_subtree_is_read_as_it_was_written() {
    let twins = Twins::made_by(nested);
    let open = twins.open();
    open.both(|db, tx, v| {
        // `e` had nothing at the last finalize, so its host names no root.
        put(db, &[b"a", b"e"], b"k1", item(11), tx, v);
        put(db, &[b"a", b"e"], b"k2", item(12), tx, v);
        put(db, &[b"a", b"e"], b"k0", item(10), tx, v);
        delete(db, &[b"a", b"b"], b"i", tx, v);
    });
    open.is_not_finalized();
    open.both(|db, tx, v| {
        let e: &[&[u8]] = &[b"a", b"e"];
        let b: &[&[u8]] = &[b"a", b"b"];
        for (key, value) in [(b"k0", 10), (b"k1", 11), (b"k2", 12)] {
            assert_eq!(
                db.get(e, key, tx, v).unwrap().expect("an item"),
                item(value)
            );
            assert!(db
                .has_raw(e, key, tx, v)
                .unwrap()
                .expect("the key is asked"));
        }
        assert!(!db
            .has_raw(b, b"i", tx, v)
            .unwrap()
            .expect("the key is asked"));
        assert!(db.get(b, b"i", tx, v).unwrap().is_err());
        assert!(!db
            .is_empty_tree(e, tx, v)
            .unwrap()
            .expect("the tree is asked"));
        let mut all = Query::new();
        all.insert_all();
        let query = PathQuery::new_unsized(vec![b"a".to_vec(), b"e".to_vec()], all);
        let (found, _) = db
            .query_raw(
                &query,
                true,
                true,
                true,
                QueryResultType::QueryKeyElementPairResultType,
                tx,
                v,
            )
            .unwrap()
            .expect("the subtree is queried");
        let found: Vec<_> = found.to_key_elements();
        let expected: Vec<_> = [(b"k0", 10), (b"k1", 11), (b"k2", 12)]
            .map(|(key, value)| (key.to_vec(), item(value)))
            .into();
        assert_eq!(found, expected, "on {}", if stops(v) { 6 } else { 5 });
    });
    open.close();
}

#[test]
fn a_rollback_to_a_savepoint_takes_the_marks_of_the_writes_it_undoes() {
    let twins = Twins::made_by(nested);
    let open = twins.open();
    open.both(|db, tx, v| put(db, &[b"a", b"b"], b"k1", item(11), tx, v));
    open.marked(&[&[b"a", b"b"]]);
    open.both(|db, tx, v| {
        let tx_ref = tx.expect("a transaction");
        db.set_savepoint(tx_ref).expect("a savepoint");
        put(db, &[b"c"], b"k2", item(12), tx, v);
        put(db, &[b"a", b"b", b"d"], b"k3", item(13), tx, v);
        put(db, &[b"a", b"b"], b"k4", item(14), tx, v);
    });
    open.marked(&[&[b"a", b"b"], &[b"a", b"b", b"d"], &[b"c"]]);
    open.both(|db, tx, v| {
        db.rollback_to_savepoint(tx.expect("a transaction"))
            .expect("the rollback");
        // What the first write left is what the subtree is opened by again.
        let b: &[&[u8]] = &[b"a", b"b"];
        assert_eq!(db.get(b, b"k1", tx, v).unwrap().expect("an item"), item(11));
        assert!(db.get(b, b"k4", tx, v).unwrap().is_err());
    });
    open.marked(&[&[b"a", b"b"]]);
    open.both(|db, tx, v| put(db, &[b"a", b"b"], b"k5", item(15), tx, v));
    open.close();
}

#[test]
fn two_finalizes_in_one_transaction_each_carry_what_was_written_before_them() {
    let twins = Twins::made_by(nested);
    let open = twins.open();
    open.both(|db, tx, v| {
        put(db, &[b"a", b"b", b"d"], b"k1", item(11), tx, v);
        put(db, &[b"a", b"e"], b"k2", item(12), tx, v);
    });
    open.is_not_finalized();
    open.finalize();
    open.marked(&[]);
    open.both(|db, tx, v| {
        put(db, &[b"a", b"b", b"d"], b"k3", item(13), tx, v);
        delete(db, &[b"a"], b"e", tx, v);
        put(db, &[b"c"], b"k4", item(14), tx, v);
    });
    open.marked(&[&[b"a"], &[b"a", b"b", b"d"], &[b"c"]]);
    open.close();
}

#[test]
fn the_operations_finalize_themselves_with_no_transaction() {
    let twins = Twins::made_by(|db| {
        nested(db);
        aggregates(db);
    });
    twins.agree_with_no_transaction(|db, tx, v| {
        put(db, &[b"a", b"b", b"d"], b"k1", item(11), tx, v);
        put(db, &[b"a", b"e"], b"k2", item(12), tx, v);
        delete(db, &[b"a", b"b"], b"i", tx, v);
        delete(db, &[b"a", b"b"], b"d", tx, v);
        let cleared = db.clear_subtree([b"c".as_slice()].as_ref(), None, tx, v);
        assert!(cleared.expect("the clear"));
        db.drop_flat_subtree(
            [b"a".as_slice()].as_ref(),
            b"e",
            BackwardsReferences::DontCheck,
            tx,
            v,
        )
        .unwrap()
        .expect("the drop");
        for (name, _, element) in aggregate_kinds() {
            put(db, &[name, b"inner"], b"z", element(100), tx, v);
            delete(db, &[name], b"y", tx, v);
        }
        let gone = db.delete_if_empty_tree(EMPTY, b"c", tx, v);
        assert!(gone.unwrap().expect("the delete answers"));
    });
}
