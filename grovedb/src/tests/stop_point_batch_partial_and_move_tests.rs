//! Partial batches and moves on grove version 6: a partial batch stops as
//! a batch does, in both of its segments, and a move waits for the
//! finalize of what stopped at or under the keys it names.

use std::{cell::RefCell, collections::BTreeSet};

use grovedb_costs::OperationCost;
use grovedb_merk::TreeType;
use grovedb_version::version::{v5::GROVE_V5, v6::GROVE_V6, GroveVersion};

use super::stop_point_batch_support::{apply, insert, marks, path, refused, Groves, Path, ROOT};
use crate::{
    batch::{BatchApplyOptions, OpsByLevelPath, QualifiedGroveDbOp, SubelementsDeletionBehavior},
    Element, Error, GroveDb, Transaction,
};

fn item(value: &[u8]) -> Element {
    Element::new_item(value.to_vec())
}

fn set_of(paths: &[&[&[u8]]]) -> BTreeSet<Path> {
    paths.iter().map(|segments| path(segments)).collect()
}

fn as_set(paths: Vec<Path>) -> BTreeSet<Path> {
    paths.into_iter().collect()
}

/// A tree `a` that holds a tree `b` that holds a tree `c`, a tree `e` in
/// `a`, and beside `a` a tree `d`. Every Merk has an item `i`.
fn build(db: &GroveDb, grove_version: &GroveVersion) {
    let put = |at: &[&[u8]], key: &[u8], element: Element| {
        db.insert(at, key, element, None, None, grove_version)
            .unwrap()
            .expect("the grove is built");
    };
    put(ROOT, b"a", Element::empty_tree());
    put(ROOT, b"d", Element::empty_tree());
    put(ROOT, b"i", item(b"root"));
    put(&[b"a"], b"b", Element::empty_tree());
    put(&[b"a"], b"e", Element::empty_tree());
    put(&[b"a"], b"i", item(b"in a"));
    put(&[b"a", b"b"], b"c", Element::empty_tree());
    put(&[b"a", b"b"], b"i", item(b"in b"));
    put(&[b"a", b"b", b"c"], b"i", item(b"in c"));
    put(&[b"a", b"e"], b"i", item(b"in e"));
    put(&[b"d"], b"i", item(b"in d"));
}

/// The operations a paused batch still has, counted.
fn pending(left_over: &Option<OpsByLevelPath>) -> usize {
    left_over.as_ref().map_or(0, |levels| {
        levels
            .iter()
            .flat_map(|(_, paths)| paths.values())
            .map(|ops_on_path| ops_on_path.len())
            .sum()
    })
}

/// Applies `first` as a partial batch that pauses at `pause_height` and is
/// given `second` to go on with. Gives what the pause showed: the cost up
/// to it, and the number of operations still to run.
fn apply_in_two<'db>(
    db: &'db GroveDb,
    first: Vec<QualifiedGroveDbOp>,
    second: Vec<QualifiedGroveDbOp>,
    pause_height: Option<u8>,
    tx: &Transaction<'db>,
    grove_version: &GroveVersion,
) -> (OperationCost, usize) {
    let at_the_pause = RefCell::new(None);
    db.apply_partial_batch(
        first,
        Some(BatchApplyOptions {
            batch_pause_height: pause_height,
            ..Default::default()
        }),
        |cost, left_over| {
            *at_the_pause.borrow_mut() = Some((cost.clone(), pending(left_over)));
            Ok(second.clone())
        },
        Some(tx),
        grove_version,
    )
    .unwrap()
    .expect("the partial batch is applied");
    at_the_pause.into_inner().expect("the batch paused")
}

#[test]
fn a_partial_batch_stops_in_both_of_its_segments() {
    let groves = Groves::built_by(build);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    let first = || {
        vec![
            insert(&[b"a", b"b", b"c"], b"k1", item(b"1")),
            insert(&[b"d"], b"k1", item(b"2")),
            insert(&[], b"k1", item(b"3")),
        ]
    };
    // The second segment writes a Merk the first left at its stop point
    // again, one above it, and the root Merk.
    let second = || {
        vec![
            insert(&[b"a", b"b", b"c"], b"k2", item(b"4")),
            insert(&[b"a", b"b"], b"k2", item(b"5")),
            insert(&[], b"k2", item(b"6")),
        ]
    };
    let (carried_cost, carried_pending) = apply_in_two(
        &groves.carried,
        first(),
        second(),
        None,
        &carried_tx,
        &GROVE_V5,
    );
    let (stopped_cost, stopped_pending) = apply_in_two(
        &groves.stopped,
        first(),
        second(),
        None,
        &stopped_tx,
        &GROVE_V6,
    );
    // At the pause above the root Merk, a batch that carries has its own
    // operation there and the two trees it carried into. A batch that
    // stops has its own operation alone, and was charged for no level
    // above its stop points.
    assert_eq!(carried_pending, 3);
    assert_eq!(stopped_pending, 1);
    assert!(stopped_cost.seek_count < carried_cost.seek_count);
    assert_eq!(
        as_set(groves.marks(&stopped_tx)),
        set_of(&[&[b"a", b"b"], &[b"a", b"b", b"c"], &[b"d"]])
    );
    groves.end_alike(
        carried_tx,
        stopped_tx,
        &[
            (&[], b"a"),
            (&[b"a"], b"b"),
            (&[b"a", b"b"], b"c"),
            (&[], b"d"),
        ],
    );
}

#[test]
fn a_partial_batch_pauses_at_a_level_it_has_no_operation_at() {
    let groves = Groves::built_by(build);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    let first = || {
        vec![
            insert(&[b"a", b"b", b"c"], b"k1", item(b"1")),
            insert(&[b"d"], b"k1", item(b"2")),
        ]
    };
    // The pause is two levels deep. A batch that stops has nothing to run
    // there: what it has one level up waits all the same.
    let (_, stopped_pending) = apply_in_two(
        &groves.stopped,
        first(),
        vec![insert(&[b"a"], b"k2", item(b"3"))],
        Some(2),
        &stopped_tx,
        &GROVE_V6,
    );
    assert_eq!(stopped_pending, 1);
    apply_in_two(
        &groves.carried,
        first(),
        vec![insert(&[b"a"], b"k2", item(b"3"))],
        Some(2),
        &carried_tx,
        &GROVE_V5,
    );
    assert_eq!(
        as_set(groves.marks(&stopped_tx)),
        set_of(&[&[b"a"], &[b"a", b"b", b"c"], &[b"d"]])
    );
    groves.end_alike(carried_tx, stopped_tx, &[(&[], b"a"), (&[], b"d")]);
}

#[test]
fn a_partial_batch_that_removes_a_tree_takes_the_marks_at_and_under_it() {
    let groves = Groves::built_by(build);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![
            insert(&[b"a", b"b"], b"k", item(b"1")),
            insert(&[b"a", b"b", b"c"], b"k", item(b"2")),
        ]
    });
    groves.write(&carried_tx, &stopped_tx, |db, tx, grove_version| {
        apply_in_two(
            db,
            vec![insert(&[b"d"], b"k", item(b"3"))],
            vec![QualifiedGroveDbOp::delete_tree_op(
                path(&[b"a"]),
                b"b".to_vec(),
                TreeType::NormalTree,
                SubelementsDeletionBehavior::DeleteChildren,
            )],
            None,
            tx,
            grove_version,
        );
    });
    assert_eq!(
        as_set(groves.marks(&stopped_tx)),
        set_of(&[&[b"a"], &[b"d"]])
    );
    groves.end_alike(carried_tx, stopped_tx, &[(&[], b"a"), (&[], b"d")]);
}

#[test]
fn the_second_segment_of_a_partial_batch_fills_a_tree_the_first_put() {
    let groves = Groves::built_by(build);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    // Until the batch is applied the two trees are in no state but the
    // batch's own. What the second segment puts in them is carried into
    // the elements the first put, as what the first put in them was.
    groves.write(&carried_tx, &stopped_tx, |db, tx, grove_version| {
        apply_in_two(
            db,
            vec![
                insert(&[b"d"], b"t", Element::empty_tree()),
                insert(&[b"d", b"t"], b"k1", item(b"1")),
                insert(&[b"d"], b"u", Element::empty_tree()),
            ],
            vec![
                insert(&[b"d", b"t"], b"k2", item(b"2")),
                insert(&[b"d", b"u"], b"k2", item(b"3")),
            ],
            None,
            tx,
            grove_version,
        );
    });
    assert_eq!(as_set(groves.marks(&stopped_tx)), set_of(&[&[b"d"]]));
    groves.end_alike(
        carried_tx,
        stopped_tx,
        &[(&[], b"d"), (&[b"d"], b"t"), (&[b"d"], b"u")],
    );
}

/// The two segments of a partial batch.
type TwoSegments = (
    fn() -> Vec<QualifiedGroveDbOp>,
    fn() -> Vec<QualifiedGroveDbOp>,
);

#[test]
fn a_partial_batch_does_not_write_again_the_element_of_a_tree_its_first_segment_left() {
    // A tree the first segment wrote into is put again by the second, and
    // a tree the first segment emptied is removed by the second.
    let put_again: TwoSegments = (
        || vec![insert(&[b"d"], b"k", item(b"1"))],
        || {
            vec![insert(
                &[],
                b"d",
                Element::empty_tree_with_flags(Some(vec![7])),
            )]
        },
    );
    let removed_once_emptied: TwoSegments = (
        || vec![QualifiedGroveDbOp::delete_op(path(&[b"d"]), b"i".to_vec())],
        || vec![QualifiedGroveDbOp::delete_op(path(&[]), b"d".to_vec())],
    );
    for (first, second) in [put_again, removed_once_emptied] {
        let groves = Groves::built_by(build);
        let carried_tx = groves.carried.start_transaction();
        let stopped_tx = groves.stopped.start_transaction();
        let in_two = |db: &GroveDb, tx: &Transaction, grove_version: &GroveVersion| {
            db.apply_partial_batch(first(), None, |_, _| Ok(second()), Some(tx), grove_version)
                .unwrap()
        };
        // A batch that carries still has the carry into the tree to run
        // at the pause, and the second segment's operation is made one
        // with it.
        in_two(&groves.carried, &carried_tx, &GROVE_V5).expect("grove version 5 applies it");
        // A batch that stops left the tree at its stop point, with no
        // operation at its element: the second segment's would put an
        // element that names none of what the first wrote, and is refused.
        let refusal = in_two(&groves.stopped, &stopped_tx, &GROVE_V6)
            .expect_err("grove version 6 refuses it");
        assert!(
            matches!(
                &refusal,
                Error::InvalidBatchOperation(why) if why.contains("the initial segment wrote into")
            ),
            "{refusal:?}"
        );
        // Nothing of the refused batch was staged.
        assert!(groves.marks(&stopped_tx).is_empty());
        assert!(groves.stopped.is_finalized(Some(&stopped_tx)).unwrap());
    }
}

/// Whether the transaction in which a write stopped under a key moves that
/// key once it is finalized.
///
/// RocksDB does. LigninDB lays a move out on its pages, which do not say
/// where a mark of the transaction stood among its writes, and refuses a
/// move that names a subtree in which a host was behind at any point of
/// the transaction (`lignindb::txn::BatchError::MoveBeside`): there the
/// move is made by the next transaction. The test asserts each for the
/// engine it runs on.
const MOVED_AFTER_THE_FINALIZE: bool = !cfg!(any(
    grovedb_test_engine = "lignin",
    grovedb_test_engine = "either-lignin"
));

#[test]
fn a_move_from_a_key_that_a_write_stopped_under_waits_for_the_finalize() {
    let groves = Groves::built_by(build);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![insert(
            &[b"a", b"b", b"c"],
            b"k",
            item(b"under the moved key"),
        )]
    });
    let moved = |from: &[u8], to: &[u8]| {
        vec![QualifiedGroveDbOp::move_op(
            path(&[b"a"]),
            from.to_vec(),
            to.to_vec(),
        )]
    };
    let stopped = &groves.stopped;
    let before = marks(stopped, &stopped_tx);
    assert_eq!(before, vec![path(&[b"a", b"b", b"c"])]);
    // The tree under `b` has still to be carried into the elements that
    // host it, and so has `b` as the one side of a swap.
    for refused_move in [
        moved(b"b", b"b2"),
        [moved(b"b", b"e"), moved(b"e", b"b")].concat(),
    ] {
        let refusal = refused(stopped, refused_move, None, &stopped_tx, &GROVE_V6);
        assert!(
            matches!(&refusal, Error::NotSupported(why) if why.contains("finalized first")),
            "{refusal:?}"
        );
    }
    // Nothing of the refused batches was staged.
    assert_eq!(marks(stopped, &stopped_tx), before);
    // A key beside it, with no mark at or under it, is moved.
    apply(stopped, moved(b"e", b"e2"), &stopped_tx, &GROVE_V6);
    assert_eq!(
        as_set(marks(stopped, &stopped_tx)),
        set_of(&[&[b"a"], &[b"a", b"b", b"c"]])
    );
    stopped
        .finalize(&stopped_tx, &GROVE_V6)
        .unwrap()
        .expect("the finalize");
    let stopped_tx = if MOVED_AFTER_THE_FINALIZE {
        apply(stopped, moved(b"b", b"b2"), &stopped_tx, &GROVE_V6);
        stopped_tx
    } else {
        // The engine refuses the move, and the transaction is as it was.
        let refusal = refused(stopped, moved(b"b", b"b2"), None, &stopped_tx, &GROVE_V6);
        assert!(
            format!("{refusal:?}").contains("is moved where the move cannot be laid out"),
            "{refusal:?}"
        );
        assert!(marks(stopped, &stopped_tx).is_empty());
        stopped
            .commit_transaction(stopped_tx)
            .unwrap()
            .expect("the transaction commits without the move");
        let next = stopped.start_transaction();
        apply(stopped, moved(b"b", b"b2"), &next, &GROVE_V6);
        next
    };
    assert_eq!(as_set(marks(stopped, &stopped_tx)), set_of(&[&[b"a"]]));

    // Grove version 5 has no mark, and moves at once.
    let carried = &groves.carried;
    apply(carried, moved(b"e", b"e2"), &carried_tx, &GROVE_V5);
    apply(carried, moved(b"b", b"b2"), &carried_tx, &GROVE_V5);

    // What was moved is written where it landed.
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![
            insert(&[b"a", b"b2", b"c"], b"k2", item(b"after the move")),
            insert(&[b"a", b"e2"], b"k2", item(b"after the move")),
        ]
    });
    assert_eq!(
        as_set(groves.marks(&stopped_tx)),
        set_of(&[&[b"a"], &[b"a", b"b2", b"c"], &[b"a", b"e2"]])
    );
    groves.end_alike(
        carried_tx,
        stopped_tx,
        &[(&[], b"a"), (&[b"a"], b"b2"), (&[b"a"], b"e2")],
    );
}

/// A rollback to a savepoint takes back what the transaction did since:
/// the write that stopped, its mark, and the finalize after it. A host
/// that was behind only in what was rolled back was not behind in what
/// the transaction is now. So a move that names the subtree is taken, by
/// LigninDB too, which otherwise refuses one for the rest of a
/// transaction in which a host was behind under it: the engine reads that
/// from its log of marks, which the rollback rewinds with the writes.
#[test]
fn a_move_is_taken_after_a_rollback_to_a_savepoint_that_was_set_before_the_stop() {
    let groves = Groves::built_by(build);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    let stopped = &groves.stopped;
    for (db, tx) in [(&groves.carried, &carried_tx), (stopped, &stopped_tx)] {
        db.set_savepoint(tx).expect("a savepoint");
    }
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![insert(
            &[b"a", b"b", b"c"],
            b"k",
            item(b"under the moved key"),
        )]
    });
    assert_eq!(marks(stopped, &stopped_tx), vec![path(&[b"a", b"b", b"c"])]);
    stopped
        .finalize(&stopped_tx, &GROVE_V6)
        .unwrap()
        .expect("the finalize");
    for (db, tx) in [(&groves.carried, &carried_tx), (stopped, &stopped_tx)] {
        db.rollback_to_savepoint(tx).expect("the rollback");
    }
    assert!(marks(stopped, &stopped_tx).is_empty());
    assert!(stopped.is_finalized(Some(&stopped_tx)).unwrap());

    // The move, in the transaction in which a host was behind under the
    // key and is so no longer: taken on every engine.
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![QualifiedGroveDbOp::move_op(
            path(&[b"a"]),
            b"b".to_vec(),
            b"b2".to_vec(),
        )]
    });
    assert_eq!(as_set(marks(stopped, &stopped_tx)), set_of(&[&[b"a"]]));
    // What was moved is written where it landed.
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![insert(&[b"a", b"b2", b"c"], b"k2", item(b"after the move"))]
    });
    groves.end_alike(carried_tx, stopped_tx, &[(&[], b"a"), (&[b"a"], b"b2")]);
}

/// Whether grove version 5 takes a partial batch whose second segment is a
/// trusted refresh of a reference at the element of a tree one level above
/// the tree its first segment wrote into. RocksDB does. LigninDB refuses
/// it: the subtree that was written into has no tree to be entered under.
const TAKEN_BY_THE_CARRY: bool = !cfg!(any(
    grovedb_test_engine = "lignin",
    grovedb_test_engine = "either-lignin"
));

#[test]
fn the_second_segment_of_a_partial_batch_is_refused_every_operation_at_a_tree_its_first_wrote_into()
{
    use crate::reference_path::ReferencePathType;

    // A refresh of a reference under `key` in `at`, to the item `i` beside
    // it. One that is trusted reads nothing of what is there.
    fn refresh(at: &[&[u8]], key: &[u8], trusted: bool) -> QualifiedGroveDbOp {
        QualifiedGroveDbOp::refresh_reference_op(
            path(at),
            key.to_vec(),
            ReferencePathType::SiblingReference(b"i".to_vec()),
            None,
            None,
            false,
            trusted,
        )
    }
    type Second = fn() -> Vec<QualifiedGroveDbOp>;
    // What grove version 5 answers: the text it refuses with, or that it
    // takes the batch.
    type Case = (&'static str, Second, Option<&'static str>);
    let under_a_refresh = Some("insertion of element under a refreshed reference");
    // The first segment writes into `d`, and the second has an operation at
    // the element of `d`. On grove version 5 the first segment left a carry
    // pending at that element, and the second segment's operation meets
    // it.
    let at_the_tree: [Case; 5] = [
        (
            "a refresh that is trusted",
            || vec![refresh(&[], b"d", true)],
            under_a_refresh,
        ),
        (
            "a refresh that is not trusted",
            || vec![refresh(&[], b"d", false)],
            under_a_refresh,
        ),
        (
            "an item put in its place",
            || {
                vec![QualifiedGroveDbOp::replace_op(
                    vec![],
                    b"d".to_vec(),
                    item(b"x"),
                )]
            },
            Some("add-on element must preserve the pending tree type"),
        ),
        (
            "its removal with what it holds",
            || {
                vec![QualifiedGroveDbOp::delete_tree_op(
                    vec![],
                    b"d".to_vec(),
                    TreeType::NormalTree,
                    SubelementsDeletionBehavior::DeleteChildren,
                )]
            },
            Some("modification of tree when it will be deleted"),
        ),
        (
            "a tree put if none is there",
            || {
                vec![QualifiedGroveDbOp::insert_if_not_exists_op(
                    vec![],
                    b"d".to_vec(),
                    Element::empty_tree(),
                )]
            },
            Some("attempting to insert subtree that already exists"),
        ),
    ];
    let into_d: Second = || vec![insert(&[b"d"], b"k", item(b"1"))];
    // And a trusted refresh at the element of a tree above the one the
    // first segment wrote into: `a` in the root Merk, and `b` in `a`.
    //
    // Grove version 5 refuses the first. The second it takes on RocksDB:
    // `b` is a reference afterwards, and what `b` held is behind an
    // element that is no tree. LigninDB refuses that batch as a storage
    // error, since the subtree the first segment wrote into has no tree
    // element to be entered under once the batch is applied. Each is held
    // to be what grove version 5 does there, and not held to be right: a
    // refresh that is trusted is a caller's word that a reference is
    // there, and here the word is false.
    let into_c: Second = || vec![insert(&[b"a", b"b", b"c"], b"k", item(b"1"))];
    let above_the_tree: [Case; 2] = [
        (
            "a refresh two levels above",
            || vec![refresh(&[], b"a", true)],
            under_a_refresh,
        ),
        (
            "a refresh one level above",
            || vec![refresh(&[b"a"], b"b", true)],
            None,
        ),
    ];
    let cases = (at_the_tree.into_iter().map(|case| (into_d, case)))
        .chain(above_the_tree.into_iter().map(|case| (into_c, case)));
    let (mut refused_on_both, mut taken_by_the_carry) = (0, 0);
    for (first, (what, second, carried_says)) in cases {
        let groves = Groves::built_by(build);
        let carried_tx = groves.carried.start_transaction();
        let stopped_tx = groves.stopped.start_transaction();
        let in_two = |db: &GroveDb, tx: &Transaction, grove_version: &GroveVersion| {
            db.apply_partial_batch(first(), None, |_, _| Ok(second()), Some(tx), grove_version)
                .unwrap()
        };
        let root = |db: &GroveDb, tx: Option<&Transaction>, grove_version: &GroveVersion| {
            db.root_hash(tx, grove_version)
                .unwrap()
                .expect("a root hash")
        };
        let committed = root(&groves.carried, None, &GROVE_V5);
        let carried = in_two(&groves.carried, &carried_tx, &GROVE_V5);
        match (carried, carried_says) {
            (Err(Error::InvalidBatchOperation(why)), Some(says)) => {
                assert_eq!(why, says, "{what}");
                // Nothing of it was staged.
                assert_eq!(
                    root(&groves.carried, Some(&carried_tx), &GROVE_V5),
                    committed,
                    "{what}"
                );
                refused_on_both += 1;
            }
            (Err(Error::StorageError(refused)), None) if !TAKEN_BY_THE_CARRY => {
                assert!(
                    format!("{refused:?}").contains("is not entered"),
                    "{what}: {refused:?}"
                );
                assert_eq!(
                    root(&groves.carried, Some(&carried_tx), &GROVE_V5),
                    committed,
                    "{what}"
                );
                taken_by_the_carry += 1;
            }
            (Ok(()), None) if TAKEN_BY_THE_CARRY => {
                let b = groves
                    .carried
                    .get_raw(
                        grovedb_path::SubtreePath::from(&[b"a".as_slice()][..]),
                        b"b",
                        Some(&carried_tx),
                        &GROVE_V5,
                    )
                    .unwrap()
                    .expect("the element under b");
                assert!(b.is_reference(), "{what}: {b:?}");
                taken_by_the_carry += 1;
            }
            (answered, _) => panic!("{what}: grove version 5 answered {answered:?}"),
        }
        // A batch that stops left the tree at its stop point, with nothing
        // pending at its element. The gate between the segments refuses
        // the operation, whatever its kind and at whatever level above
        // what the first segment wrote.
        let stopped = in_two(&groves.stopped, &stopped_tx, &GROVE_V6)
            .expect_err("grove version 6 refuses it");
        assert!(
            matches!(
                &stopped,
                Error::InvalidBatchOperation(why) if why.contains("the initial segment wrote into")
            ),
            "{what}: {stopped:?}"
        );
        // The gate is not one of the checks of a segment that a caller can
        // turn off: with them off the refusal is the same.
        let unchecked = BatchApplyOptions {
            disable_operation_consistency_check: true,
            ..Default::default()
        };
        let stopped = (groves.stopped)
            .apply_partial_batch(
                first(),
                Some(unchecked),
                |_, _| Ok(second()),
                Some(&stopped_tx),
                &GROVE_V6,
            )
            .unwrap()
            .expect_err("grove version 6 refuses it with the checks of a segment off");
        assert!(
            matches!(
                &stopped,
                Error::InvalidBatchOperation(why) if why.contains("the initial segment wrote into")
            ),
            "{what}: {stopped:?}"
        );
        // Nothing of the refused batch was staged: the transaction has no
        // mark and the root hash of what is committed, which is the same
        // grove on both.
        assert!(groves.marks(&stopped_tx).is_empty(), "{what}");
        assert!(
            groves.stopped.is_finalized(Some(&stopped_tx)).unwrap(),
            "{what}"
        );
        assert_eq!(root(&groves.stopped, None, &GROVE_V6), committed, "{what}");
        assert_eq!(
            root(&groves.stopped, Some(&stopped_tx), &GROVE_V6),
            committed,
            "{what}"
        );
    }
    // Six that both grove versions refuse, and the one that grove version
    // 5 answers by its engine.
    assert_eq!((refused_on_both, taken_by_the_carry), (6, 1));

    // A write beside the first segment's, into the same tree, is at no
    // element of a tree and is taken on both.
    let groves = Groves::built_by(build);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    for (db, tx, grove_version) in [
        (&groves.carried, &carried_tx, &GROVE_V5),
        (&groves.stopped, &stopped_tx, &GROVE_V6),
    ] {
        db.apply_partial_batch(
            into_d(),
            None,
            |_, _| Ok(vec![insert(&[b"d"], b"k2", item(b"2"))]),
            Some(tx),
            grove_version,
        )
        .unwrap()
        .expect("a write beside the first segment's is taken");
    }
    assert_eq!(groves.marks(&stopped_tx), vec![path(&[b"d"])]);
    groves.end_alike(carried_tx, stopped_tx, &[(ROOT, b"d")]);
}
