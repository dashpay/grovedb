//! Paths of the write that stops which a caller reaches on grove version 6
//! and which no other test of stop points runs: found by reading the
//! coverage of the tests against the code. Each is held to the same call on
//! grove version 5 where grove version 5 takes it.

use std::collections::BTreeSet;

use grovedb_path::SubtreePath;
use grovedb_version::version::{v5::GROVE_V5, v6::GROVE_V6, GroveVersion};

use super::{
    stop_point_batch_support::{insert, marks, path, Groves, Path, ROOT},
    stop_point_batch_tree_kinds_tests::{build_indexed, Indexed},
};
use crate::{
    batch::{BatchApplyOptions, GroveOp, QualifiedGroveDbOp, SubelementsDeletionBehavior},
    operations::delete::DeleteOptions,
    query_result_type::QueryResultType,
    reference_path::ReferencePathType,
    tests::{make_empty_grovedb, SuiteBatch},
    Element, Error, GroveDb, MaybeTree, PathQuery, Query, SizedQuery, TreeType,
};

fn as_set(paths: Vec<Path>) -> BTreeSet<Path> {
    paths.into_iter().collect()
}

fn item(byte: u8) -> Element {
    Element::new_item(vec![byte])
}

fn put(db: &GroveDb, at: &[&[u8]], key: &[u8], element: Element, grove_version: &GroveVersion) {
    db.insert(at, key, element, None, None, grove_version)
        .unwrap()
        .expect("an element of the grove");
}

/// A grove with a tree `a` that holds an item `i`, and a tree `t`.
fn small(db: &GroveDb, grove_version: &GroveVersion) {
    put(db, ROOT, b"a", Element::empty_tree(), grove_version);
    put(db, &[b"a"], b"i", item(1), grove_version);
    put(db, ROOT, b"t", Element::empty_tree(), grove_version);
}

#[test]
fn a_batch_into_the_root_merk_whose_root_key_record_is_not_free_ends_as_on_grove_version_5() {
    let groves = Groves::built_by(small);
    let options = || {
        Some(BatchApplyOptions {
            base_root_storage_is_free: false,
            ..Default::default()
        })
    };
    let ops = || vec![insert(ROOT, b"k", item(7))];
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    (groves.carried)
        .apply_batch(ops(), options(), Some(&carried_tx), &GROVE_V5)
        .unwrap()
        .expect("the batch that carries");
    (groves.stopped)
        .apply_batch(ops(), options(), Some(&stopped_tx), &GROVE_V6)
        .unwrap()
        .expect("the batch that stops");
    // The root Merk has no host: a write of it leaves no mark.
    assert!(groves.marks(&stopped_tx).is_empty());
    assert!(groves.stopped.is_finalized(Some(&stopped_tx)).unwrap());
    groves.commit_alike(carried_tx, stopped_tx, &[(ROOT, b"k")]);
}

/// An indexed tree by count and sum, as an entry of the tree of that kind
/// that `build_indexed` makes.
fn build_nested(db: &GroveDb, grove_version: &GroveVersion) {
    build_indexed(db, grove_version);
    let inner = Indexed::CountSum.empty();
    db.apply_batch(
        vec![insert(&[b"x", Indexed::CountSum.key()], b"nested", inner)],
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("an indexed tree as an entry of another");
}

#[test]
fn an_inner_primary_is_carried_into_a_level_where_the_batch_has_operations_of_its_own() {
    let outer: &[&[u8]] = &[b"x", Indexed::CountSum.key()];
    let inner: &[&[u8]] = &[b"x", Indexed::CountSum.key(), b"nested"];
    let beside: &[&[u8]] = &[b"x", Indexed::Count.key()];
    // An entry of the outer primary itself, in the same batch: the carry
    // of the inner primary joins the operations of that Merk.
    let groves = Groves::built_by(build_nested);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![
            insert(inner, b"n1", Element::new_sum_item(4)),
            insert(outer, b"e9", Element::new_sum_item(7)),
        ]
    });
    assert_eq!(
        as_set(groves.marks(&stopped_tx)),
        BTreeSet::from([path(outer)])
    );
    groves.end_alike(
        carried_tx,
        stopped_tx,
        &[(&[b"x"], Indexed::CountSum.key()), (outer, b"nested")],
    );

    // An operation in another Merk of the level of the outer primary: the
    // carry is the first operation of its own Merk there.
    let groves = Groves::built_by(build_nested);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![
            insert(inner, b"n1", Element::new_sum_item(4)),
            insert(beside, b"e9", item(9)),
        ]
    });
    assert_eq!(
        as_set(groves.marks(&stopped_tx)),
        BTreeSet::from([path(outer), path(beside)])
    );
    groves.end_alike(
        carried_tx,
        stopped_tx,
        &[
            (&[b"x"], Indexed::CountSum.key()),
            (&[b"x"], Indexed::Count.key()),
            (outer, b"nested"),
        ],
    );
}

#[test]
fn a_second_segment_writes_again_under_an_entry_whose_carry_is_pending() {
    // A batch in two segments that pauses at the level of the Merk under
    // an entry of an indexed tree: the carry of that Merk into its entry
    // is pending when the second segment adds a write of the same Merk.
    let under: &[&[u8]] = &[b"x", Indexed::Count.key(), b"tree"];
    let groves = Groves::built_by(build_indexed);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    for (db, tx, grove_version) in [
        (&groves.carried, &carried_tx, &GROVE_V5),
        (&groves.stopped, &stopped_tx, &GROVE_V6),
    ] {
        db.apply_partial_batch(
            vec![insert(under, b"k", item(1))],
            Some(BatchApplyOptions {
                batch_pause_height: Some(3),
                ..Default::default()
            }),
            |_cost, _left_over| Ok(vec![insert(under, b"k2", item(2))]),
            Some(tx),
            grove_version,
        )
        .unwrap()
        .expect("the batch in two segments");
    }
    assert_eq!(
        as_set(groves.marks(&stopped_tx)),
        BTreeSet::from([path(&[b"x", Indexed::Count.key()])])
    );
    groves.end_alike(
        carried_tx,
        stopped_tx,
        &[
            (&[b"x"], Indexed::Count.key()),
            (under, b"k"),
            (under, b"k2"),
        ],
    );
}

#[test]
fn a_tree_that_is_put_if_it_is_not_there_is_carried_with_what_the_batch_puts_in_it() {
    let groves = Groves::built_by(small);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![
            QualifiedGroveDbOp::insert_if_not_exists_op(
                path(&[b"a"]),
                b"made".to_vec(),
                Element::empty_tree(),
            ),
            insert(&[b"a", b"made"], b"k", item(3)),
        ]
    });
    // The batch carries the tree it puts into its element, and stops at
    // the Merk that holds the element.
    assert_eq!(
        as_set(groves.marks(&stopped_tx)),
        BTreeSet::from([path(&[b"a"])])
    );
    groves.end_alike(carried_tx, stopped_tx, &[(&[b"a"], b"made")]);
}

#[test]
fn a_refresh_of_a_reference_at_a_tree_that_the_batch_writes_into_is_refused_as_before() {
    for grove_version in [&GROVE_V5, &GROVE_V6] {
        let db = make_empty_grovedb();
        small(&db, &GROVE_V5);
        let tx = db.start_transaction();
        let refused = db
            .apply_batch(
                vec![
                    QualifiedGroveDbOp::refresh_reference_op(
                        path(ROOT),
                        b"t".to_vec(),
                        ReferencePathType::AbsolutePathReference(vec![
                            b"a".to_vec(),
                            b"i".to_vec(),
                        ]),
                        None,
                        None,
                        false,
                        true,
                    ),
                    insert(&[b"t"], b"k", item(5)),
                ],
                None,
                Some(&tx),
                grove_version,
            )
            .unwrap()
            .expect_err("the batch is refused");
        assert!(
            matches!(refused, Error::InvalidBatchOperation(_)),
            "{refused:?}"
        );
        assert!(marks(&db, &tx).is_empty());
        assert!(db.is_finalized(Some(&tx)).unwrap());
    }
}

#[test]
fn a_batch_under_a_path_that_is_not_there_or_under_an_item_is_refused_as_before() {
    type Refusal = fn(&Error) -> bool;
    let cases: [(&[&[u8]], Refusal); 2] = [
        (&[b"missing"], |error| {
            matches!(error, Error::InvalidPath(_))
        }),
        (&[b"a", b"i"], |error| {
            matches!(error, Error::CorruptedPath(_))
        }),
    ];
    for (at, is_the_refusal) in cases {
        for grove_version in [&GROVE_V5, &GROVE_V6] {
            let db = make_empty_grovedb();
            small(&db, &GROVE_V5);
            let tx = db.start_transaction();
            let refused = db
                .apply_batch(
                    vec![insert(at, b"k", item(5))],
                    None,
                    Some(&tx),
                    grove_version,
                )
                .unwrap()
                .expect_err("the batch is refused");
            assert!(is_the_refusal(&refused), "under {at:?}: {refused:?}");
            assert!(marks(&db, &tx).is_empty());
        }
    }
}

#[test]
fn the_root_merk_of_an_empty_grove_is_opened_for_a_batch_with_no_node() {
    for grove_version in [&GROVE_V5, &GROVE_V6] {
        let db = make_empty_grovedb();
        let tx = db.start_transaction();
        let batch = SuiteBatch::default();
        let merk = db
            .open_batch_transactional_merk_at_path(
                &batch,
                SubtreePath::<[u8; 0]>::empty(),
                &tx,
                true,
                grove_version,
            )
            .unwrap()
            .expect("the root Merk");
        assert_eq!(merk.root_key(), None);
        assert_eq!(merk.tree_type, TreeType::NormalTree);
    }
}

#[test]
fn the_committed_state_is_finalized_and_a_path_segment_too_long_has_no_mark() {
    let db = make_empty_grovedb();
    small(&db, &GROVE_V5);
    assert!(db.is_finalized(None).expect("no mark is read"));
    // A segment of a path longer than a key can be: the look for a mark
    // under it finds none, and the insert answers as on grove version 5.
    let too_long = [7u8; 256];
    for grove_version in [&GROVE_V5, &GROVE_V6] {
        let tx = db.start_transaction();
        let refused = db
            .insert_if_changed_value(
                &[too_long.as_slice()],
                b"k",
                Element::empty_tree(),
                Some(&tx),
                grove_version,
            )
            .unwrap()
            .expect_err("no such path");
        assert!(matches!(refused, Error::InvalidInput(_)), "{refused:?}");
    }
}

#[test]
fn a_page_after_a_local_offset_returns_a_tree_that_a_write_left_with_no_node() {
    // A tree with a count that holds an item and an empty tree. In a
    // transaction the empty tree gets an element and loses it again: its
    // element is that of an empty tree, and its boundary says it has no
    // node. A page after a local offset returns the row, as on grove
    // version 5.
    let build = |db: &GroveDb, grove_version: &GroveVersion| {
        put(
            db,
            ROOT,
            b"p",
            Element::empty_provable_count_tree(),
            grove_version,
        );
        put(db, &[b"p"], b"a", item(1), grove_version);
        put(db, &[b"p"], b"b", Element::empty_tree(), grove_version);
    };
    let mut pages = Vec::new();
    for grove_version in [&GROVE_V5, &GROVE_V6] {
        let db = make_empty_grovedb();
        build(&db, &GROVE_V5);
        let tx = db.start_transaction();
        (db.insert(&[b"p", b"b"], b"i", item(2), None, Some(&tx), grove_version)
            .unwrap())
        .expect("an element of the tree");
        (db.delete(&[b"p", b"b"], b"i", None, Some(&tx), grove_version)
            .unwrap())
        .expect("the element is removed");
        // The write stopped at the tree, on a grove version whose writes
        // stop: its element is as it was, and behind.
        let stopped = match std::ptr::eq(grove_version, &GROVE_V6) {
            true => vec![path(&[b"p", b"b"])],
            false => Vec::new(),
        };
        assert_eq!(marks(&db, &tx), stopped);
        let mut page = Query::new_range_full();
        page.offset = Some(1);
        page.limit = Some(5);
        let query = PathQuery::new(path(&[b"p"]), SizedQuery::new(page, None, None));
        let rows = QueryResultType::QueryKeyElementPairResultType;
        let (found, _) = db
            .query_raw(&query, true, true, true, rows, Some(&tx), grove_version)
            .unwrap()
            .expect("the page");
        pages.push(found.to_key_elements());
    }
    // The one row is the tree, with the element of a tree that holds
    // nothing: the write that stopped left its element as it was.
    let the_row = vec![(b"b".to_vec(), Element::empty_tree())];
    assert_eq!(pages, [the_row.clone(), the_row]);
}

#[test]
fn a_bidirectional_reference_into_no_subtree_is_refused_as_before() {
    type Refusal = fn(&Error) -> bool;
    let cases: [(&[&[u8]], Refusal); 2] = [
        // Into a subtree that is not there.
        (&[b"a", b"missing", b"k"], |error| {
            matches!(error, Error::PathKeyNotFound(_))
        }),
        // Through an item.
        (&[b"a", b"i", b"k"], |error| {
            matches!(error, Error::CorruptedData(_))
        }),
    ];
    for (target, is_the_refusal) in cases {
        for grove_version in [&GROVE_V5, &GROVE_V6] {
            let db = make_empty_grovedb();
            small(&db, &GROVE_V5);
            let tx = db.start_transaction();
            let reference = Element::new_bidirectional_reference(
                ReferencePathType::AbsolutePathReference(path(target)),
            );
            let refused = db
                .insert(&[b"a"], b"r", reference, None, Some(&tx), grove_version)
                .unwrap()
                .expect_err("the reference is refused");
            assert!(is_the_refusal(&refused), "to {target:?}: {refused:?}");
            assert!(marks(&db, &tx).is_empty());
        }
    }
}

#[test]
fn an_item_that_may_have_referrers_is_put_in_the_root_merk_with_no_mark() {
    let groves = Groves::built_by(small);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    groves.write(&carried_tx, &stopped_tx, |db, tx, grove_version| {
        db.insert(
            ROOT,
            b"it",
            Element::new_item_allowing_bidirectional_references(vec![1]),
            None,
            Some(tx),
            grove_version,
        )
        .unwrap()
        .expect("the item");
    });
    assert!(groves.marks(&stopped_tx).is_empty());
    groves.commit_alike(carried_tx, stopped_tx, &[(ROOT, b"it")]);
}

#[test]
fn the_removal_of_a_flat_tree_that_its_caller_names_asks_the_count_the_tree_was_left_with() {
    // A caller that says what kind of tree is under the key saves the
    // read of the element. Whether the tree is empty is then asked of the
    // element, and where a write stopped at the tree, of its boundary.
    for grove_version in [&GROVE_V5, &GROVE_V6] {
        let db = make_empty_grovedb();
        small(&db, &GROVE_V5);
        put(&db, &[b"a"], b"m", Element::empty_mmr_tree(), &GROVE_V5);
        let named = Some(MaybeTree::Tree(TreeType::MmrTree));
        let operation = |tx| {
            db.delete_operation_for_delete_internal(
                SubtreePath::from(&[b"a".as_slice()][..]),
                b"m",
                &DeleteOptions::default(),
                named,
                &[],
                tx,
                grove_version,
            )
            .unwrap()
        };
        let empty = operation(None)
            .expect("the tree is empty")
            .expect("an operation");
        assert!(
            matches!(
                empty.op,
                GroveOp::DeleteTree(
                    TreeType::MmrTree,
                    SubelementsDeletionBehavior::DontCheckWithNoCleanup
                )
            ),
            "{:?}",
            empty.op
        );
        let tx = db.start_transaction();
        (db.mmr_tree_append(&[b"a"], b"m", vec![1; 8], Some(&tx), grove_version)
            .unwrap())
        .expect("an append");
        let refused = operation(Some(&tx)).expect_err("the tree holds a leaf");
        assert!(
            matches!(refused, Error::DeletingNonEmptyTree(_)),
            "{refused:?}"
        );
    }
}

#[test]
fn a_tree_that_holds_an_item_that_may_have_referrers_is_not_removed_as_an_empty_one() {
    for grove_version in [&GROVE_V5, &GROVE_V6] {
        let db = make_empty_grovedb();
        small(&db, &GROVE_V5);
        put(
            &db,
            &[b"t"],
            b"it",
            Element::new_item_allowing_bidirectional_references(vec![1]),
            &GROVE_V5,
        );
        let removed = db
            .delete_if_empty_tree(ROOT, b"t", None, grove_version)
            .unwrap()
            .expect("the tree is asked");
        assert!(!removed);
        assert!(db.get(ROOT, b"t", None, grove_version).unwrap().is_ok());
    }
}

#[test]
fn a_second_segment_that_writes_into_a_tree_the_first_put_and_filled_answers_as_on_grove_version_5()
{
    // A batch in two segments whose first puts a tree and fills it, and
    // whose second writes into that tree again: the first segment carried
    // the tree into the insert of its element, and the walk of the second
    // meets that insert. Grove version 5 refuses the batch, with "we can
    // not do this operation twice", and nothing is staged. Grove version 6
    // answers as grove version 5 does, in the walk that stops. That is
    // held here to be the same on both, and is not held to be right
    // (issue #1098): the
    // same second segment is taken after a first that only puts the tree,
    // and after one into a tree that was there, which the two cases below
    // hold on both grove versions.
    let answer = |grove_version: &GroveVersion| {
        let db = make_empty_grovedb();
        let tx = db.start_transaction();
        let answered = db
            .apply_partial_batch(
                vec![
                    insert(ROOT, b"t", Element::empty_tree()),
                    insert(&[b"t"], b"k1", item(1)),
                ],
                None,
                |_cost, _left_over| Ok(vec![insert(&[b"t"], b"k2", item(2))]),
                Some(&tx),
                grove_version,
            )
            .unwrap()
            .map_err(|refused| refused.to_string());
        let staged = db
            .get(ROOT, b"t", Some(&tx), grove_version)
            .unwrap()
            .is_ok();
        (answered, marks(&db, &tx), staged)
    };
    let (on_5, on_6) = (answer(&GROVE_V5), answer(&GROVE_V6));
    assert_eq!(on_6, on_5);
    let (answered, marked, staged) = on_5;
    let refusal = answered.expect_err("the batch is refused");
    assert!(
        refusal.contains("we can not do this operation twice"),
        "{refusal}"
    );
    assert!(marked.is_empty() && !staged);

    // The first segment only puts the tree, and the second fills it.
    let groves = Groves::built_by(|_, _| {});
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    groves.write(&carried_tx, &stopped_tx, |db, tx, grove_version| {
        db.apply_partial_batch(
            vec![insert(ROOT, b"t", Element::empty_tree())],
            None,
            |_cost, _left_over| Ok(vec![insert(&[b"t"], b"k2", item(2))]),
            Some(tx),
            grove_version,
        )
        .unwrap()
        .expect("the batch in two segments");
    });
    // The batch carries the tree it puts into its element, which is in
    // the root Merk: no mark, and no finalize to make.
    assert!(groves.marks(&stopped_tx).is_empty());
    groves.commit_alike(carried_tx, stopped_tx, &[(ROOT, b"t"), (&[b"t"], b"k2")]);

    // The tree was there, and each segment writes into it.
    let groves = Groves::built_by(small);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    groves.write(&carried_tx, &stopped_tx, |db, tx, grove_version| {
        db.apply_partial_batch(
            vec![insert(&[b"t"], b"k1", item(1))],
            None,
            |_cost, _left_over| Ok(vec![insert(&[b"t"], b"k2", item(2))]),
            Some(tx),
            grove_version,
        )
        .unwrap()
        .expect("the batch in two segments");
    });
    groves.end_alike(
        carried_tx,
        stopped_tx,
        &[(ROOT, b"t"), (&[b"t"], b"k1"), (&[b"t"], b"k2")],
    );
}

/// A tree indexed by count with a private document store as an entry,
/// under the key `documents`: `build` makes the grove, and the store is put
/// into the indexed tree at `primary`. A tree indexed by a sum takes no
/// store as an entry.
fn with_a_store(
    build: fn(&GroveDb, &GroveVersion),
    primary: &'static [&'static [u8]],
) -> impl Fn(&GroveDb, &GroveVersion) {
    move |db, grove_version| {
        build(db, grove_version);
        let store = Element::empty_private_document_store(12, 2).expect("a store");
        Indexed::Count
            .insert_entry_at(db, primary, b"documents", store, None, grove_version)
            .unwrap()
            .expect("an entry that keeps its data flat");
    }
}

/// The append of an entry to the store of [`with_a_store`], by the call
/// that makes one append and no batch, on both groves. The grove that
/// stops is left with `marked`; after one finalize it has the root hash of
/// the grove that carries, and both commit.
///
/// The row of the store's entry in each secondary is left naming the hash
/// the store had before the append, by every grove version: the call does
/// not write the row again as the batch does, and `verify_grovedb` says so
/// of both groves. That is held here to be the same on both, and is not
/// held to be right (issue #1099).
fn append_to_the_store(groves: &Groves, primary: &[&[u8]], marked: &[&[u8]]) {
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    groves.write(&carried_tx, &stopped_tx, |db, tx, grove_version| {
        (db.private_document_store_insert(
            primary,
            b"documents",
            vec![1; 12],
            Some(tx),
            grove_version,
        )
        .unwrap())
        .expect("an entry of the store");
    });
    assert_eq!(groves.marks(&stopped_tx), [path(marked)]);
    groves.finalize(&carried_tx, &stopped_tx);
    (groves.stopped.commit_transaction(stopped_tx).unwrap()).expect("a finalized transaction");
    (groves.carried.commit_transaction(carried_tx).unwrap()).expect("the transaction that carried");
    assert_eq!(
        groves.stopped.root_hash(None, &GROVE_V6).unwrap().unwrap(),
        groves.carried.root_hash(None, &GROVE_V5).unwrap().unwrap()
    );
    let issues = |db: &GroveDb, grove_version| {
        db.verify_grovedb(None, true, false, grove_version)
            .expect("the grove is verified")
    };
    assert_eq!(
        issues(&groves.stopped, &GROVE_V6),
        issues(&groves.carried, &GROVE_V5)
    );
}

#[test]
fn an_append_by_itself_to_a_store_that_is_an_entry_of_an_indexed_tree_stops_at_the_primary() {
    const PRIMARY: &[&[u8]] = &[b"x", b"by count"];
    assert_eq!(PRIMARY[1], Indexed::Count.key());
    let groves = Groves::built_by(with_a_store(build_indexed, PRIMARY));
    append_to_the_store(&groves, PRIMARY, PRIMARY);
}

#[test]
fn an_append_by_itself_to_a_store_in_an_indexed_tree_inside_another_stops_at_the_outermost() {
    const OUTER: &[&[u8]] = &[b"x", b"by count"];
    const INNER: &[&[u8]] = &[b"x", b"by count", b"nested"];
    fn build(db: &GroveDb, grove_version: &GroveVersion) {
        build_indexed(db, grove_version);
        Indexed::Count
            .insert_entry(db, b"nested", Indexed::Count.empty(), None, grove_version)
            .unwrap()
            .expect("an indexed tree as an entry of another");
    }
    let groves = Groves::built_by(with_a_store(build, INNER));
    append_to_the_store(&groves, INNER, OUTER);
}

#[test]
fn a_boundary_is_given_to_no_subtree_that_is_not_there() {
    type Refusal = fn(&Error) -> bool;
    let cases: [(&[&[u8]], Refusal); 2] = [
        (&[b"missing"], |error| {
            matches!(error, Error::PathParentLayerNotFound(_))
        }),
        (&[b"a", b"i"], |error| {
            matches!(error, Error::CorruptedPath(_))
        }),
    ];
    let db = make_empty_grovedb();
    small(&db, &GROVE_V5);
    let tx = db.start_transaction();
    for (at, is_the_refusal) in cases {
        let refused = db
            .give_boundary(&path(at), &tx, &GROVE_V6)
            .expect_err("no subtree to give a boundary to");
        assert!(is_the_refusal(&refused), "at {at:?}: {refused:?}");
        // A grove version whose writes carry gives no boundary, and looks
        // at nothing.
        db.give_boundary(&path(at), &tx, &GROVE_V5)
            .expect("nothing is given");
    }
    assert!(marks(&db, &tx).is_empty());
}

/// Whether the engine keeps the records of a tree that a plain delete took
/// the element of, and opens the subtree by them. RocksDB does. LigninDB
/// has no such subtree once its element is gone.
const KEEPS_RECORDS_BELOW_A_PLAIN_DELETE: bool = !cfg!(any(
    grovedb_test_engine = "lignin",
    grovedb_test_engine = "either-lignin"
));

#[test]
fn a_write_below_a_plain_delete_of_a_tree_is_finalized_at_the_second_asking() {
    // A history that a caller is told not to make: a tree `t` that holds a
    // sum tree under `01` is removed by a plain delete, which removes
    // nothing below the key, and made again without `01`. RocksDB keeps
    // the record of `01`, linked by no node of the new `t`, and opens the
    // subtree under it by that record. LigninDB has no such subtree, and
    // refuses a write into it on every grove version.
    //
    // On grove version 5 RocksDB takes the write and carries it: the
    // element under `01` is put into `t` as a new node. On grove version 6
    // the write stops, and the finalize puts that node. A finalize adds no
    // bytes (FZ4) and refuses an event that does, so it answers with that
    // refusal, after its batch is applied: the element is in `t`, the
    // boundary says it was carried, and the mark stands. Asked again it
    // carries nothing, takes the mark away, and the transaction commits to
    // the grove of grove version 5. The bytes of the new node are in no
    // cost. This is held to be what grove version 6 does, and not held to
    // be right.
    let below: &[&[u8]] = &[b"p", b"t", &[1]];
    let mut roots = Vec::new();
    for version in [&GROVE_V5, &GROVE_V6] {
        let db = make_empty_grovedb();
        put(&db, ROOT, b"p", Element::empty_tree(), version);
        put(&db, &[b"p"], b"t", Element::empty_tree(), version);
        put(&db, &[b"p", b"t"], &[1], Element::empty_sum_tree(), version);
        db.apply_batch(
            vec![QualifiedGroveDbOp::delete_op(path(&[b"p"]), b"t".to_vec())],
            None,
            None,
            version,
        )
        .unwrap()
        .expect("a plain delete of a tree that holds an element");
        put(&db, &[b"p"], b"t", Element::empty_tree(), version);
        put(&db, &[b"p", b"t"], &[0], item(7), version);
        put(&db, &[b"p", b"t"], &[2], item(7), version);

        let tx = db.start_transaction();
        let written = db
            .apply_batch(
                vec![insert(below, b"k", Element::new_sum_item(4))],
                None,
                Some(&tx),
                version,
            )
            .unwrap();
        if !KEEPS_RECORDS_BELOW_A_PLAIN_DELETE {
            assert!(matches!(written, Err(Error::InvalidPath(_))), "{written:?}");
            assert!(db.is_finalized(Some(&tx)).unwrap());
            continue;
        }
        written.expect("the write is taken");
        if crate::propagation::writes_stop(version).expect("a known grove version") {
            assert_eq!(marks(&db, &tx), vec![path(below)]);
            let first = db.finalize(&tx, version);
            let refused = first.value.expect_err("the finalize adds bytes");
            assert!(
                matches!(
                    &refused,
                    Error::MerkError(grovedb_merk::Error::CorruptedCodeExecution(why))
                        if why.contains("a finalize added or removed bytes")
                ),
                "{refused:?}"
            );
            assert_eq!(first.cost.storage_cost.added_bytes, 0);
            // The mark stands, and a commit would be refused.
            assert_eq!(marks(&db, &tx), vec![path(below)]);
            assert!(!db.is_finalized(Some(&tx)).unwrap());
            let again = db.finalize(&tx, version);
            again.value.expect("the finalize, asked again");
            assert_eq!(again.cost.storage_cost.added_bytes, 0);
            assert!(db.is_finalized(Some(&tx)).unwrap());
        } else {
            assert!(db.is_finalized(Some(&tx)).unwrap());
        }
        let host = db
            .get_raw(SubtreePath::from(&below[..2]), &[1], Some(&tx), version)
            .unwrap()
            .expect("the element under the old key");
        assert!(
            matches!(&host, Element::SumTree(Some(root), 4, _) if root == b"k"),
            "{host:?}"
        );
        db.commit_transaction(tx).unwrap().expect("the commit");
        let issues = db.verify_grovedb(None, true, false, version).unwrap();
        assert!(issues.is_empty(), "{issues:?}");
        roots.push(db.root_hash(None, version).unwrap().expect("a root hash"));
    }
    if KEEPS_RECORDS_BELOW_A_PLAIN_DELETE {
        assert_eq!(roots.len(), 2);
        assert_eq!(roots[0], roots[1]);
    }
}
