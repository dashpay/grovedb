//! A batch of grove version 6 stops at stop points: what it leaves, what it
//! carries itself, and what a finalize makes of it, held to the same batch
//! of grove version 5.

use std::collections::BTreeSet;

use grovedb_costs::OperationCost;
use grovedb_merk::TreeType;
use grovedb_version::version::{v5::GROVE_V5, v6::GROVE_V6, GroveVersion};

use super::stop_point_batch_support::{apply, insert, marks, path, refused, Groves, Path, ROOT};
use crate::{
    batch::{BatchApplyOptions, QualifiedGroveDbOp, SubelementsDeletionBehavior},
    propagation,
    reference_path::ReferencePathType,
    tests::make_empty_grovedb,
    Element, Error, GroveDb,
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

/// A tree `a` that holds a tree `b` that holds a tree `c`, beside `a` a
/// tree `d`, and a tree `h` that hosts five trees. Every Merk has an item
/// `i`. In `a` there are also a tree `e` with one item and a tree `n` with
/// none.
fn build(db: &GroveDb, grove_version: &GroveVersion) {
    let put = |at: &[&[u8]], key: &[u8], element: Element| {
        db.insert(at, key, element, None, None, grove_version)
            .unwrap()
            .expect("the grove is built");
    };
    put(ROOT, b"a", Element::empty_tree());
    put(ROOT, b"d", Element::empty_tree());
    put(ROOT, b"h", Element::empty_tree());
    put(ROOT, b"i", item(b"root"));
    put(&[b"a"], b"b", Element::empty_tree());
    put(&[b"a"], b"e", Element::empty_tree());
    put(&[b"a"], b"n", Element::empty_tree());
    put(&[b"a"], b"i", item(b"in a"));
    put(&[b"a", b"b"], b"c", Element::empty_tree());
    put(&[b"a", b"b"], b"i", item(b"in b"));
    put(&[b"a", b"b", b"c"], b"i", item(b"in c"));
    put(&[b"a", b"e"], b"i", item(b"in e"));
    put(&[b"d"], b"i", item(b"in d"));
    for tree in [b"t1", b"t2", b"t3", b"t4", b"t5"] {
        put(&[b"h"], tree, Element::empty_tree());
        put(&[b"h", tree], b"i", item(b"in t"));
    }
}

#[test]
fn a_batch_leaves_every_merk_it_changes_at_its_stop_point() {
    let groves = Groves::built_by(build);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![
            insert(&[], b"k", item(b"1")),
            insert(&[b"a"], b"k", item(b"2")),
            insert(&[b"a", b"b"], b"k", item(b"3")),
            insert(&[b"a", b"b", b"c"], b"k", item(b"4")),
            insert(&[b"d"], b"k", item(b"5")),
        ]
    });
    // The root Merk has no host, and so no mark.
    assert_eq!(
        as_set(groves.marks(&stopped_tx)),
        set_of(&[&[b"a"], &[b"a", b"b"], &[b"a", b"b", b"c"], &[b"d"]])
    );
    assert!(groves.carried.is_finalized(Some(&carried_tx)).unwrap());
    // What the batch put is read before the finalize, through hosts that
    // are behind.
    let behind_their_hosts: [&[&[u8]]; 3] = [&[b"a", b"b", b"c"], &[b"a", b"b"], &[b"d"]];
    for at in behind_their_hosts {
        assert!(groves
            .stopped
            .get(at, b"k", Some(&stopped_tx), &GROVE_V6)
            .unwrap()
            .is_ok());
    }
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

/// A batch whose one operation finds its element there and skips it
/// leaves the element as it was. On grove version 5 it carries the Merk to
/// the root of the grove all the same, and on grove version 6 it leaves
/// the Merk at its stop point all the same: the transaction is not
/// finalized, and the finalize rewrites the hosts with what they had.
#[test]
fn a_batch_that_changes_nothing_stops_as_it_carries_on_the_grove_versions_before() {
    let groves = Groves::built_by(build);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    let (carried, stopped) = groves.apply(&carried_tx, &stopped_tx, || {
        vec![QualifiedGroveDbOp::insert_if_not_exists_or_skip_op(
            path(&[b"a", b"b"]),
            b"i".to_vec(),
            item(b"another"),
        )]
    });
    let (a_b, v5, v6): (&[&[u8]], _, _) = (&[b"a", b"b"], &GROVE_V5, &GROVE_V6);
    let kept = (groves
        .carried
        .get(a_b, b"i", Some(&carried_tx), v5)
        .unwrap())
    .expect("the item");
    assert_eq!(kept, item(b"in b"));
    let kept = (groves
        .stopped
        .get(a_b, b"i", Some(&stopped_tx), v6)
        .unwrap())
    .expect("the item");
    assert_eq!(kept, item(b"in b"));
    // Grove version 5 is charged the carry above the Merk of the operation,
    // and grove version 6 that Merk alone.
    assert!(carried.seek_count > stopped.seek_count, "{carried:?}");
    let replaced = |cost: &OperationCost| cost.storage_cost.replaced_bytes;
    assert!(replaced(&carried) > replaced(&stopped), "{carried:?}");
    assert_eq!(as_set(groves.marks(&stopped_tx)), set_of(&[&[b"a", b"b"]]));
    groves.end_alike(carried_tx, stopped_tx, &[(&[b"a"], b"b"), (&[], b"a")]);
}

/// A tree `t` with the flags `[0]`, which holds an item with the flags
/// `[0]`.
fn flagged(db: &GroveDb, grove_version: &GroveVersion) {
    let put = |at: &[&[u8]], key: &[u8], element: Element| {
        db.insert(at, key, element, None, None, grove_version)
            .unwrap()
            .expect("the grove is built");
    };
    put(ROOT, b"t", Element::empty_tree_with_flags(Some(vec![0])));
    let item = Element::new_item_with_flags(b"first".to_vec(), Some(vec![0]));
    put(&[b"t"], b"i", item);
}

/// The client of a batch is asked for the flags of every value the batch
/// replaces. On grove version 5 that is also the element of each tree the
/// batch carries into. A finalize calls no callback of a client and leaves
/// the flags of a host as they are (`cost-model.md`, FZ4), so on grove
/// version 6 the client is asked of the values the batch itself replaces,
/// and of no host above a stop point.
///
/// A client that sets the flags by the bytes a write adds or removes
/// leaves a host alone on grove version 5, since a carry adds and removes
/// none, and both grove versions end in one grove. A client that sets the
/// flags of whatever it is shown changes those of the host on grove
/// version 5 and not on grove version 6, and the two end in groves with
/// another root hash: the host keeps the flags it had.
#[test]
fn the_client_of_a_batch_is_asked_for_the_flags_of_no_host_above_a_stop_point() {
    use std::cell::RefCell;

    use grovedb_costs::storage_cost::{removal::StorageRemovedBytes, StorageCost};

    use crate::ElementFlags;

    let ops = || {
        let longer = Element::new_item_with_flags(b"a longer value".to_vec(), Some(vec![0]));
        vec![insert(&[b"t"], b"i", longer)]
    };
    let not_sectioned = |_: &mut ElementFlags, key_bytes: u32, value_bytes: u32| {
        Ok((
            StorageRemovedBytes::BasicStorageRemoval(key_bytes),
            StorageRemovedBytes::BasicStorageRemoval(value_bytes),
        ))
    };
    // What each grove ends as: the root hash, the flags of the tree, and
    // how often the client was asked.
    let ended = |by_the_bytes: bool| {
        [&GROVE_V5, &GROVE_V6].map(|grove_version| {
            let db = make_empty_grovedb();
            flagged(&db, grove_version);
            let asked = RefCell::new(0);
            let tx = db.start_transaction();
            let flags = |cost: &StorageCost, _old: Option<ElementFlags>, new: &mut ElementFlags| {
                *asked.borrow_mut() += 1;
                let changes = !by_the_bytes
                    || cost.added_bytes > 0
                    || cost.removed_bytes.total_removed_bytes() > 0;
                if changes {
                    *new = vec![1];
                }
                Ok(changes)
            };
            db.apply_batch_with_element_flags_update(
                ops(),
                None,
                flags,
                not_sectioned,
                Some(&tx),
                grove_version,
            )
            .unwrap()
            .expect("the batch is applied");
            db.finalize(&tx, grove_version)
                .unwrap()
                .expect("a finalize");
            let root = db.root_hash(Some(&tx), grove_version).unwrap().unwrap();
            let tree = (db.get(ROOT, b"t", Some(&tx), grove_version).unwrap()).expect("the tree");
            (root, tree.get_flags().clone(), asked.into_inner())
        })
    };
    let [carried, stopped] = ended(true);
    assert_eq!(carried.1, Some(vec![0]), "a carry adds no bytes");
    assert_eq!((&stopped.0, &stopped.1), (&carried.0, &carried.1));
    assert!(stopped.2 < carried.2, "{} and {}", stopped.2, carried.2);

    let [carried, stopped] = ended(false);
    assert_eq!(carried.1, Some(vec![1]));
    assert_eq!(stopped.1, Some(vec![0]));
    assert_ne!(stopped.0, carried.0);
}

#[test]
fn a_batch_that_changes_five_merks_under_one_host_leaves_five_marks() {
    let groves = Groves::built_by(build);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    groves.apply(&carried_tx, &stopped_tx, || {
        [b"t1", b"t2", b"t3", b"t4", b"t5"]
            .iter()
            .map(|tree| insert(&[b"h", *tree], b"k", item(*tree)))
            .collect()
    });
    // The Merk that hosts the five was not changed, and has none.
    assert_eq!(
        as_set(groves.marks(&stopped_tx)),
        set_of(&[
            &[b"h", b"t1"],
            &[b"h", b"t2"],
            &[b"h", b"t3"],
            &[b"h", b"t4"],
            &[b"h", b"t5"],
        ])
    );
    groves.end_alike(
        carried_tx,
        stopped_tx,
        &[(&[], b"h"), (&[b"h"], b"t1"), (&[b"h"], b"t5")],
    );
}

#[test]
fn a_batch_runs_its_operations_at_every_level_above_a_stop_point() {
    let groves = Groves::built_by(build);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    // Nothing is carried from the third level, and the batch has no
    // operation at the two levels between it and the root Merk.
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![
            insert(&[b"a", b"b", b"c"], b"k", item(b"deep")),
            insert(&[], b"k", item(b"at the root")),
        ]
    });
    assert_eq!(
        as_set(groves.marks(&stopped_tx)),
        set_of(&[&[b"a", b"b", b"c"]])
    );
    assert_eq!(
        groves
            .stopped
            .get(ROOT, b"k", Some(&stopped_tx), &GROVE_V6)
            .unwrap()
            .expect("the operation at the root Merk ran"),
        item(b"at the root")
    );
    groves.end_alike(carried_tx, stopped_tx, &[(&[b"a", b"b"], b"c")]);
}

#[test]
fn a_tree_that_a_batch_puts_and_fills_is_carried_into_by_the_batch() {
    let groves = Groves::built_by(build);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![
            insert(&[b"a"], b"t", Element::empty_tree()),
            insert(&[b"a", b"t"], b"k", item(b"in t")),
            // A tree in the new tree, filled as well.
            insert(&[b"a", b"t"], b"u", Element::empty_sum_tree()),
            insert(&[b"a", b"t", b"u"], b"s1", Element::new_sum_item(7)),
            insert(&[b"a", b"t", b"u"], b"s2", Element::new_sum_item(-2)),
            // A tree that is put and left empty.
            insert(&[b"d"], b"v", Element::empty_tree()),
        ]
    });
    // The new Merks are in the elements the batch put. The Merks those
    // elements are in are changed like any other.
    assert_eq!(
        as_set(groves.marks(&stopped_tx)),
        set_of(&[&[b"a"], &[b"d"]])
    );
    assert!(matches!(
        groves
            .stopped
            .get(&[b"a".as_slice(), b"t"], b"u", Some(&stopped_tx), &GROVE_V6)
            .unwrap()
            .expect("the tree the batch put"),
        Element::SumTree(Some(_), 5, _)
    ));
    groves.end_alike(
        carried_tx,
        stopped_tx,
        &[(&[b"a"], b"t"), (&[b"a", b"t"], b"u"), (&[b"d"], b"v")],
    );
}

#[test]
fn a_batch_that_replaces_patches_and_removes_items_stops_as_one_that_inserts() {
    let groves = Groves::built_by(build);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![
            QualifiedGroveDbOp::replace_op(path(&[b"a"]), b"i".to_vec(), item(b"replaced")),
            QualifiedGroveDbOp::patch_op(
                path(&[b"a", b"b"]),
                b"i".to_vec(),
                item(b"in b, patched"),
                9,
            ),
            // The one item of two Merks: each is left with no node.
            QualifiedGroveDbOp::delete_op(path(&[b"a", b"b", b"c"]), b"i".to_vec()),
            QualifiedGroveDbOp::delete_op(path(&[b"a", b"e"]), b"i".to_vec()),
            QualifiedGroveDbOp::delete_op(path(&[b"h", b"t3"]), b"i".to_vec()),
            insert(&[b"h", b"t3"], b"k", item(b"another root")),
        ]
    });
    assert_eq!(
        as_set(groves.marks(&stopped_tx)),
        set_of(&[
            &[b"a"],
            &[b"a", b"b"],
            &[b"a", b"b", b"c"],
            &[b"a", b"e"],
            &[b"h", b"t3"],
        ])
    );
    groves.end_alike(
        carried_tx,
        stopped_tx,
        &[
            (&[b"a"], b"b"),
            (&[b"a"], b"e"),
            (&[b"a", b"b"], b"c"),
            (&[b"h"], b"t3"),
        ],
    );
}

#[test]
fn a_batch_that_removes_a_tree_takes_the_marks_at_and_under_it() {
    let groves = Groves::built_by(build);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![
            insert(&[b"a", b"b"], b"k", item(b"1")),
            insert(&[b"a", b"b", b"c"], b"k", item(b"2")),
            insert(&[b"d"], b"k", item(b"3")),
        ]
    });
    assert_eq!(
        as_set(groves.marks(&stopped_tx)),
        set_of(&[&[b"a", b"b"], &[b"a", b"b", b"c"], &[b"d"]])
    );
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![QualifiedGroveDbOp::delete_tree_op(
            path(&[b"a"]),
            b"b".to_vec(),
            TreeType::NormalTree,
            SubelementsDeletionBehavior::DeleteChildren,
        )]
    });
    // The marks under the removed tree went with it. The Merk it was in
    // was changed, and the mark beside it stands.
    assert!(
        propagation::marked_under(&groves.stopped.db, &path(&[b"a", b"b"]), &stopped_tx)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        as_set(groves.marks(&stopped_tx)),
        set_of(&[&[b"a"], &[b"d"]])
    );
    groves.end_alike(carried_tx, stopped_tx, &[(&[], b"a"), (&[], b"d")]);
}

#[test]
fn a_tree_that_an_earlier_batch_emptied_is_removed_as_an_empty_one() {
    let groves = Groves::built_by(build);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![QualifiedGroveDbOp::delete_op(
            path(&[b"a", b"e"]),
            b"i".to_vec(),
        )]
    });
    assert_eq!(as_set(groves.marks(&stopped_tx)), set_of(&[&[b"a", b"e"]]));
    // The element that hosts the tree is behind: it names the root the
    // tree had. A removal that is refused for a tree that is not empty
    // goes by what the tree was left as.
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![QualifiedGroveDbOp::delete_tree_op(
            path(&[b"a"]),
            b"e".to_vec(),
            TreeType::NormalTree,
            SubelementsDeletionBehavior::Error,
        )]
    });
    assert_eq!(as_set(groves.marks(&stopped_tx)), set_of(&[&[b"a"]]));
    groves.end_alike(carried_tx, stopped_tx, &[(&[], b"a")]);
}

#[test]
fn a_tree_that_an_earlier_batch_filled_is_not_removed_as_an_empty_one() {
    let groves = Groves::built_by(build);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![insert(&[b"a", b"n"], b"k", item(b"no longer empty"))]
    });
    let remove = |behavior| {
        vec![QualifiedGroveDbOp::delete_tree_op(
            path(&[b"a"]),
            b"n".to_vec(),
            TreeType::NormalTree,
            behavior,
        )]
    };
    // The element that hosts the tree still names no root.
    groves.write(&carried_tx, &stopped_tx, |db, tx, grove_version| {
        assert!(matches!(
            refused(
                db,
                remove(SubelementsDeletionBehavior::Error),
                None,
                tx,
                grove_version
            ),
            Error::DeletingNonEmptyTree(_)
        ));
        // A removal that skips a tree that is not empty leaves it.
        apply(
            db,
            remove(SubelementsDeletionBehavior::Skip),
            tx,
            grove_version,
        );
        assert_eq!(
            db.get(&[b"a".as_slice(), b"n"], b"k", Some(tx), grove_version)
                .unwrap()
                .expect("the tree is there"),
            item(b"no longer empty")
        );
    });
    assert_eq!(as_set(groves.marks(&stopped_tx)), set_of(&[&[b"a", b"n"]]));
    groves.end_alike(carried_tx, stopped_tx, &[(&[b"a"], b"n")]);
}

/// An item that may be referred to by a reference that is kept in step
/// with it: a tree that holds one is not removed by a batch that leaves it.
fn referred_to() -> Element {
    Element::new_item_allowing_bidirectional_references(b"referred to".to_vec())
}

#[test]
fn the_removal_of_a_tree_looks_at_what_an_earlier_batch_put_in_it() {
    let groves = Groves::built_by(build);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![insert(&[b"a", b"n"], b"k", referred_to())]
    });
    // The element that hosts the tree still names no root, and a tree
    // with no node has nothing to look for.
    groves.write(&carried_tx, &stopped_tx, |db, tx, grove_version| {
        let refusal = refused(
            db,
            vec![QualifiedGroveDbOp::delete_op(path(&[b"a"]), b"n".to_vec())],
            None,
            tx,
            grove_version,
        );
        assert!(matches!(refusal, Error::NotSupported(_)), "{refusal:?}");
    });
    assert_eq!(as_set(groves.marks(&stopped_tx)), set_of(&[&[b"a", b"n"]]));
    groves.end_alike(carried_tx, stopped_tx, &[(&[b"a"], b"n")]);
}

#[test]
fn the_removal_of_a_tree_by_a_partial_batch_looks_at_what_an_earlier_batch_put_in_it() {
    let groves = Groves::built_by(build);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![insert(&[b"a", b"n"], b"k", referred_to())]
    });
    groves.write(&carried_tx, &stopped_tx, |db, tx, grove_version| {
        let refusal = db
            .apply_partial_batch(
                vec![QualifiedGroveDbOp::delete_op(path(&[b"a"]), b"n".to_vec())],
                None,
                |_, _| Ok(vec![]),
                Some(tx),
                grove_version,
            )
            .unwrap()
            .expect_err("the partial batch is refused");
        assert!(matches!(refusal, Error::NotSupported(_)), "{refusal:?}");
    });
    assert_eq!(as_set(groves.marks(&stopped_tx)), set_of(&[&[b"a", b"n"]]));
    groves.end_alike(carried_tx, stopped_tx, &[(&[b"a"], b"n")]);
}

#[test]
fn a_batch_that_puts_an_item_over_a_tree_takes_the_marks_at_and_under_it() {
    let groves = Groves::built_by(build);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![
            insert(&[b"h", b"t1"], b"k", item(b"1")),
            insert(&[b"h", b"t2"], b"k", item(b"2")),
        ]
    });
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![insert(&[b"h"], b"t1", item(b"a tree no more"))]
    });
    assert_eq!(
        as_set(groves.marks(&stopped_tx)),
        set_of(&[&[b"h"], &[b"h", b"t2"]])
    );
    groves.finalize(&carried_tx, &stopped_tx);
    assert_eq!(
        groves
            .stopped
            .get(&[b"h".as_slice()], b"t1", Some(&stopped_tx), &GROVE_V6)
            .unwrap()
            .expect("the item that was put"),
        item(b"a tree no more")
    );
    assert_eq!(
        groves
            .stopped
            .get(&[b"h".as_slice()], b"t2", Some(&stopped_tx), &GROVE_V6)
            .unwrap()
            .unwrap(),
        groves
            .carried
            .get(&[b"h".as_slice()], b"t2", Some(&carried_tx), &GROVE_V5)
            .unwrap()
            .unwrap()
    );
}

#[test]
fn a_tree_put_over_a_tree_and_filled_keeps_nothing_of_the_tree_it_replaced() {
    let groves = Groves::built_by(build);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![
            insert(&[b"h", b"t1"], b"k1", item(b"1")),
            insert(&[b"h", b"t1"], b"k2", item(b"2")),
        ]
    });
    assert_eq!(as_set(groves.marks(&stopped_tx)), set_of(&[&[b"h", b"t1"]]));
    // The new tree has the root of what this batch put in it, not the one
    // the tree it replaced was left with.
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![
            insert(&[b"h"], b"t1", Element::empty_tree()),
            insert(&[b"h", b"t1"], b"z", item(b"the one element")),
        ]
    });
    assert_eq!(as_set(groves.marks(&stopped_tx)), set_of(&[&[b"h"]]));
    // A batch after it opens the tree by the element that hosts it.
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![insert(&[b"h", b"t1"], b"y", item(b"a second"))]
    });
    assert_eq!(
        as_set(groves.marks(&stopped_tx)),
        set_of(&[&[b"h"], &[b"h", b"t1"]])
    );
    groves.finalize(&carried_tx, &stopped_tx);
    for (db, tx, grove_version) in [
        (&groves.stopped, &stopped_tx, &GROVE_V6),
        (&groves.carried, &carried_tx, &GROVE_V5),
    ] {
        assert!(matches!(
            db.get(&[b"h".as_slice()], b"t1", Some(tx), grove_version)
                .unwrap()
                .expect("the tree that was put"),
            Element::Tree(Some(root_key), _) if root_key == b"y" || root_key == b"z"
        ));
    }
}

#[test]
fn the_references_of_a_batch_commit_to_what_they_reach() {
    let reference = |target: &[&[u8]]| {
        Element::new_reference(ReferencePathType::AbsolutePathReference(path(target)))
    };
    let groves = Groves::built_by(build);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    // An earlier batch leaves the Merk of a target behind its host: the
    // node the host names as its root is gone, and another is the root.
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![
            QualifiedGroveDbOp::delete_op(path(&[b"a", b"e"]), b"i".to_vec()),
            insert(&[b"a", b"e"], b"x", item(b"written before")),
        ]
    });
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![
            // To an element of a Merk this batch does not change, whose
            // host is behind.
            insert(&[b"d"], b"r1", reference(&[b"a", b"e", b"x"])),
            // To an element of a Merk no batch changed.
            insert(&[b"a"], b"r2", reference(&[b"a", b"b", b"c", b"i"])),
            // To an element this batch puts, in another Merk.
            insert(&[b"h", b"t1"], b"new", item(b"written now")),
            insert(
                &[b"a", b"b", b"c"],
                b"r3",
                reference(&[b"h", b"t1", b"new"]),
            ),
            // Through a reference this batch puts.
            insert(&[b"d"], b"r4", reference(&[b"d", b"r1"])),
        ]
    });
    assert_eq!(
        as_set(groves.marks(&stopped_tx)),
        set_of(&[
            &[b"a"],
            &[b"a", b"b", b"c"],
            &[b"a", b"e"],
            &[b"d"],
            &[b"h", b"t1"],
        ])
    );
    groves.write(&carried_tx, &stopped_tx, |db, tx, grove_version| {
        assert_eq!(
            db.get(&[b"d".as_slice()], b"r4", Some(tx), grove_version)
                .unwrap()
                .expect("the reference is followed"),
            item(b"written before")
        );
    });
    groves.end_alike(carried_tx, stopped_tx, &[(&[], b"a"), (&[], b"d")]);
}

#[test]
fn two_batches_that_change_the_same_merks_are_carried_by_one_finalize() {
    let groves = Groves::built_by(build);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![
            insert(&[b"a"], b"k1", item(b"1")),
            insert(&[b"a", b"b"], b"k1", item(b"2")),
            insert(&[b"a", b"b"], b"k2", item(b"3")),
            insert(&[b"a", b"b", b"c"], b"k1", item(b"4")),
        ]
    });
    let after_one = as_set(groves.marks(&stopped_tx));
    assert_eq!(
        after_one,
        set_of(&[&[b"a"], &[b"a", b"b"], &[b"a", b"b", b"c"]])
    );
    // The second batch opens each Merk as the first left it: the hosts
    // name the roots from before the transaction.
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![
            QualifiedGroveDbOp::delete_op(path(&[b"a"]), b"i".to_vec()),
            QualifiedGroveDbOp::delete_op(path(&[b"a", b"b"]), b"i".to_vec()),
            QualifiedGroveDbOp::delete_op(path(&[b"a", b"b"]), b"k1".to_vec()),
            insert(&[b"a", b"b"], b"k3", item(b"5")),
            QualifiedGroveDbOp::replace_op(
                path(&[b"a", b"b", b"c"]),
                b"k1".to_vec(),
                item(b"replaced"),
            ),
        ]
    });
    assert_eq!(as_set(groves.marks(&stopped_tx)), after_one);
    groves.end_alike(
        carried_tx,
        stopped_tx,
        &[(&[], b"a"), (&[b"a"], b"b"), (&[b"a", b"b"], b"c")],
    );
}

#[test]
fn a_batch_after_a_finalize_stops_again() {
    let groves = Groves::built_by(build);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![
            insert(&[b"a", b"b"], b"k1", item(b"1")),
            insert(&[b"d"], b"k1", item(b"2")),
        ]
    });
    groves.finalize(&carried_tx, &stopped_tx);
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![
            insert(&[b"a", b"b"], b"k2", item(b"3")),
            insert(&[b"a", b"b", b"c"], b"k2", item(b"4")),
        ]
    });
    assert_eq!(
        as_set(groves.marks(&stopped_tx)),
        set_of(&[&[b"a", b"b"], &[b"a", b"b", b"c"]])
    );
    groves.end_alike(
        carried_tx,
        stopped_tx,
        &[(&[], b"a"), (&[b"a"], b"b"), (&[], b"d")],
    );
}

#[test]
fn a_rollback_to_a_savepoint_takes_the_marks_of_the_batches_after_it() {
    let groves = Groves::built_by(build);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![
            insert(&[b"a"], b"k1", item(b"1")),
            insert(&[b"a", b"b"], b"k1", item(b"2")),
        ]
    });
    let at_the_savepoint = as_set(groves.marks(&stopped_tx));
    assert_eq!(at_the_savepoint, set_of(&[&[b"a"], &[b"a", b"b"]]));
    groves.write(&carried_tx, &stopped_tx, |db, tx, _| {
        db.set_savepoint(tx).expect("a savepoint");
    });
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![
            insert(&[b"a", b"b"], b"k2", item(b"3")),
            insert(&[b"d"], b"k2", item(b"4")),
            insert(&[b"h", b"t1"], b"k2", item(b"5")),
        ]
    });
    assert_eq!(
        as_set(groves.marks(&stopped_tx)),
        set_of(&[&[b"a"], &[b"a", b"b"], &[b"d"], &[b"h", b"t1"]])
    );
    groves.write(&carried_tx, &stopped_tx, |db, tx, _| {
        db.rollback_to_savepoint(tx).expect("the rollback");
    });
    // The marks went with the writes that left them, and what the first
    // batch left a Merk as is what it is opened by again.
    assert_eq!(as_set(groves.marks(&stopped_tx)), at_the_savepoint);
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![insert(&[b"a", b"b"], b"k3", item(b"6"))]
    });
    assert_eq!(as_set(groves.marks(&stopped_tx)), at_the_savepoint);
    groves.end_alike(
        carried_tx,
        stopped_tx,
        &[(&[], b"a"), (&[b"a"], b"b"), (&[], b"d"), (&[b"h"], b"t1")],
    );
}

#[test]
fn a_batch_is_charged_nothing_above_its_stop_points() {
    // The same Merk one level deep and four levels deep.
    let db = make_empty_grovedb();
    let put = |at: &[&[u8]], key: &[u8], element: Element| {
        db.insert(at, key, element, None, None, &GROVE_V5)
            .unwrap()
            .expect("the grove is built");
    };
    put(ROOT, b"x", Element::empty_tree());
    put(&[b"x"], b"i", item(b"the same"));
    put(ROOT, b"a", Element::empty_tree());
    put(&[b"a"], b"b", Element::empty_tree());
    put(&[b"a", b"b"], b"c", Element::empty_tree());
    put(&[b"a", b"b", b"c"], b"x", Element::empty_tree());
    put(&[b"a", b"b", b"c", b"x"], b"i", item(b"the same"));

    let shallow: &[&[u8]] = &[b"x"];
    let deep: &[&[u8]] = &[b"a", b"b", b"c", b"x"];
    let charged = |at: &[&[u8]], grove_version: &GroveVersion| {
        let tx = db.start_transaction();
        let cost = apply(
            &db,
            vec![insert(at, b"k", item(b"put"))],
            &tx,
            grove_version,
        );
        (cost, marks(&db, &tx))
    };
    let (stopped_shallow, marks_shallow) = charged(shallow, &GROVE_V6);
    let (stopped_deep, marks_deep) = charged(deep, &GROVE_V6);
    assert_eq!(marks_shallow, vec![path(shallow)]);
    assert_eq!(marks_deep, vec![path(deep)]);
    // The prefix of a longer path is hashed in as many blocks here.
    assert_eq!(stopped_deep, stopped_shallow);

    let (carried_deep, _) = charged(deep, &GROVE_V5);
    assert_eq!(
        carried_deep.storage_cost.added_bytes,
        stopped_deep.storage_cost.added_bytes
    );
    assert!(carried_deep.seek_count > stopped_deep.seek_count);
    assert!(carried_deep.storage_loaded_bytes > stopped_deep.storage_loaded_bytes);
    assert!(carried_deep.storage_cost.replaced_bytes > stopped_deep.storage_cost.replaced_bytes);
    assert!(carried_deep.hash_node_calls > stopped_deep.hash_node_calls);
}

#[test]
fn a_merk_is_opened_at_one_charge_whether_its_host_is_behind_or_not() {
    let first = || vec![insert(&[b"a", b"b"], b"k1", item(b"first"))];
    let second = || {
        vec![
            insert(&[b"a", b"b"], b"k2", item(b"second")),
            QualifiedGroveDbOp::delete_op(path(&[b"a", b"b"]), b"i".to_vec()),
        ]
    };
    let charged_for_the_second = |finalize_between: bool| {
        let db = make_empty_grovedb();
        build(&db, &GROVE_V5);
        let tx = db.start_transaction();
        apply(&db, first(), &tx, &GROVE_V6);
        if finalize_between {
            db.finalize(&tx, &GROVE_V6).unwrap().expect("the finalize");
            assert!(marks(&db, &tx).is_empty());
        } else {
            assert_eq!(marks(&db, &tx), vec![path(&[b"a", b"b"])]);
        }
        apply(&db, second(), &tx, &GROVE_V6)
    };
    // With the finalize between them the Merk is opened by the element
    // that hosts it, which is read for nothing. Without it the element is
    // behind, and is not read.
    assert_eq!(charged_for_the_second(true), charged_for_the_second(false));
}

#[test]
fn a_batch_of_one_write_is_charged_what_the_write_is_charged_alone() {
    let depths: [&[&[u8]]; 3] = [ROOT, &[b"a"], &[b"a", b"b"]];
    for at in depths {
        let fresh = || {
            let db = make_empty_grovedb();
            build(&db, &GROVE_V5);
            db
        };
        // An insert of a new key, by itself and as a batch.
        let alone = fresh();
        let tx = alone.start_transaction();
        let inserted = alone.insert(at, b"k", item(b"put"), None, Some(&tx), &GROVE_V6);
        inserted.value.expect("the insert");
        let batched = fresh();
        let tx = batched.start_transaction();
        assert_eq!(
            apply(
                &batched,
                vec![insert(at, b"k", item(b"put"))],
                &tx,
                &GROVE_V6
            ),
            inserted.cost,
            "an insert {} levels deep",
            at.len()
        );
        // A removal, by itself and as a batch.
        let alone = fresh();
        let tx = alone.start_transaction();
        let removed = alone.delete(at, b"i", None, Some(&tx), &GROVE_V6);
        removed.value.expect("the delete");
        let batched = fresh();
        let tx = batched.start_transaction();
        assert_eq!(
            apply(
                &batched,
                vec![QualifiedGroveDbOp::delete_op(path(at), b"i".to_vec())],
                &tx,
                &GROVE_V6
            ),
            removed.cost,
            "a removal {} levels deep",
            at.len()
        );
    }
}

#[test]
fn a_batch_that_changes_the_root_merk_is_not_charged_for_its_root() {
    let groves = Groves::built_by(build);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    let (carried, stopped) = groves.apply(&carried_tx, &stopped_tx, || {
        vec![insert(&[], b"k", item(b"at the root"))]
    });
    // The root Merk has no host that is to name its root, and no mark. A
    // batch that carries is charged the two hash calls of that root all
    // the same; one that stops is charged nothing else less.
    assert!(groves.marks(&stopped_tx).is_empty());
    assert!(groves.stopped.is_finalized(Some(&stopped_tx)).unwrap());
    assert_eq!(
        stopped,
        OperationCost {
            hash_node_calls: carried.hash_node_calls - 2,
            ..carried
        }
    );
    assert_eq!(
        groves
            .stopped
            .root_hash(Some(&stopped_tx), &GROVE_V6)
            .unwrap()
            .expect("nothing stopped"),
        groves
            .carried
            .root_hash(Some(&carried_tx), &GROVE_V5)
            .unwrap()
            .unwrap()
    );
}

#[test]
fn a_batch_that_writes_under_a_tree_it_puts_or_removes_is_refused_as_before() {
    let remove_a = || {
        QualifiedGroveDbOp::delete_tree_op(
            path(&[]),
            b"a".to_vec(),
            TreeType::NormalTree,
            SubelementsDeletionBehavior::DeleteChildren,
        )
    };
    let unchecked = || {
        Some(BatchApplyOptions {
            disable_operation_consistency_check: true,
            ..Default::default()
        })
    };
    let groves = Groves::built_by(build);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    // Each batch has an operation at the tree `a`, and writes a Merk two
    // levels under it with nothing at the tree between. The batch carries
    // that Merk towards `a`, and meets what stands in the way there.
    groves.write(&carried_tx, &stopped_tx, |db, tx, grove_version| {
        let put_over = refused(
            db,
            vec![
                insert(&[], b"a", Element::empty_tree()),
                insert(&[b"a", b"b"], b"k", item(b"under the new tree")),
            ],
            None,
            tx,
            grove_version,
        );
        assert!(
            matches!(put_over, Error::PathKeyNotFound(_)),
            "{put_over:?}"
        );
        for (under, options) in [
            (
                QualifiedGroveDbOp::delete_op(path(&[b"a", b"b"]), b"i".to_vec()),
                None,
            ),
            (insert(&[b"a", b"b"], b"k", item(b"under")), unchecked()),
        ] {
            let removed = refused(db, vec![remove_a(), under], options, tx, grove_version);
            assert!(
                matches!(removed, Error::InvalidBatchOperation(why) if why.contains("deleted")),
                "{removed:?}"
            );
        }
    });
    // Nothing of the three was staged.
    assert!(groves.marks(&stopped_tx).is_empty());
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![insert(&[b"a", b"b"], b"k", item(b"after the refusals"))]
    });
    groves.end_alike(carried_tx, stopped_tx, &[(&[], b"a"), (&[b"a"], b"b")]);
}

#[test]
fn the_emptiness_check_of_a_removal_is_charged_alike_whether_the_host_is_behind_or_not() {
    // The one element of a tree leaves and another comes: the tree has
    // another root, of a key as long.
    let first = || {
        vec![
            QualifiedGroveDbOp::delete_op(path(&[b"a", b"e"]), b"i".to_vec()),
            insert(&[b"a", b"e"], b"x", item(b"in e")),
        ]
    };
    // A removal that skips a tree that is not empty opens the tree to see.
    let second = || {
        vec![QualifiedGroveDbOp::delete_tree_op(
            path(&[b"a"]),
            b"e".to_vec(),
            TreeType::NormalTree,
            SubelementsDeletionBehavior::Skip,
        )]
    };
    let charged_for_the_second = |finalize_between: bool| {
        let db = make_empty_grovedb();
        build(&db, &GROVE_V5);
        let tx = db.start_transaction();
        apply(&db, first(), &tx, &GROVE_V6);
        if finalize_between {
            db.finalize(&tx, &GROVE_V6).unwrap().expect("the finalize");
        }
        let cost = apply(&db, second(), &tx, &GROVE_V6);
        assert_eq!(
            db.get(&[b"a".as_slice(), b"e"], b"x", Some(&tx), &GROVE_V6)
                .unwrap()
                .expect("the tree was skipped"),
            item(b"in e")
        );
        cost
    };
    assert_eq!(charged_for_the_second(true), charged_for_the_second(false));
}

#[test]
fn a_batch_with_no_transaction_finalizes_itself() {
    let groves = Groves::built_by(build);
    let ops = || {
        vec![
            insert(&[b"a", b"b", b"c"], b"k", item(b"1")),
            insert(&[b"d"], b"k", item(b"2")),
        ]
    };
    let carried = groves.carried.apply_batch(ops(), None, None, &GROVE_V5);
    carried.value.expect("the batch that carries");
    let stopped = groves.stopped.apply_batch(ops(), None, None, &GROVE_V6);
    stopped
        .value
        .expect("the batch that stops, and its finalize");
    assert_eq!(
        groves.stopped.root_hash(None, &GROVE_V6).unwrap().unwrap(),
        groves.carried.root_hash(None, &GROVE_V5).unwrap().unwrap()
    );
    // The finalize adds no bytes: the two are charged the same added
    // bytes.
    assert_eq!(
        stopped.cost.storage_cost.added_bytes,
        carried.cost.storage_cost.added_bytes
    );
    let tx = groves.stopped.start_transaction();
    assert!(groves.stopped.is_finalized(Some(&tx)).unwrap());
}
