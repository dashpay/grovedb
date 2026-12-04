//! The estimate of a batch on a grove version whose writes stop, held
//! against the batch as GroveDB applies it, where the two decide the same
//! thing by a predicate of their own (`docs/lignindb/cost-model.md`,
//! section 16.5, "The estimate of a batch stops where the batch stops").
//!
//! Some of the tests hold a place where the estimate decides otherwise
//! than the apply: their comments begin with "FINDING". Each asserts what
//! the code does today, and says what the finding is and what the right
//! answer would be. One finding of the read these tests were written for
//! is put right, and its test holds the answer
//! (`a_put_that_looks_whether_its_key_is_taken_is_estimated_with_that_look`).
//! The other tests hold places where the two decide alike.

use std::collections::{HashMap, HashSet};

use grovedb_costs::{storage_cost::removal::StorageRemovedBytes::NoStorageRemoval, OperationCost};
use grovedb_element::reference_path::ReferencePathType;
use grovedb_merk::{
    estimated_costs::{
        average_case_costs::{
            EstimatedLayerCount::{ApproximateElements, EstimatedLevel},
            EstimatedLayerInformation,
            EstimatedLayerSizes::{AllItems, AllSubtrees, Mix},
            EstimatedSumTrees::NoSumTrees,
        },
        worst_case_costs::{WorstCaseLayerInformation, MERK_BIGGEST_VALUE_SIZE},
    },
    tree_type::TreeType,
};
use grovedb_version::version::{v5::GROVE_V5, v6::GROVE_V6};

use super::{
    chain, child, element,
    estimates::{known, layers, sum_trees_of_any},
    key, path, tree_type_of, trees, Shape,
};
use crate::{
    batch::{
        estimated_costs::EstimatedCostsType::{
            AverageCaseCostsType, WorstCaseCostsType, WorstCaseCostsTypeWithTreeTypes,
        },
        BatchApplyOptions, KeyInfoPath, QualifiedGroveDbOp, SubelementsDeletionBehavior,
    },
    tests::{
        stop_point_batch_tree_kinds_tests::{append, flat_trees, Indexed, INDEXED},
        TempGroveDb,
    },
    Element, Error, GroveDb,
};

type Layers = HashMap<KeyInfoPath, EstimatedLayerInformation>;

/// The average case of the batch of `ops` on grove version 6.
fn average_of(
    ops: Vec<QualifiedGroveDbOp>,
    options: Option<BatchApplyOptions>,
    layers: &Layers,
) -> Result<OperationCost, Error> {
    let layers = layers
        .iter()
        .map(|(at, layer)| {
            let layer = EstimatedLayerInformation {
                tree_type: layer.tree_type,
                estimated_layer_count: layer.estimated_layer_count,
                estimated_layer_sizes: layer.estimated_layer_sizes,
            };
            (at.clone(), layer)
        })
        .collect();
    GroveDb::estimated_case_operations_for_batch(
        AverageCaseCostsType(layers),
        ops,
        options,
        |_cost, _old_flags, _new_flags| Ok(false),
        |_flags, _removed_key_bytes, _removed_value_bytes| Ok((NoStorageRemoval, NoStorageRemoval)),
        &GROVE_V6,
    )
    .cost_as_result()
}

/// The worst case of the batch of `ops` on grove version 6, told the tree
/// type of each Merk of `layers`, each with `elements` elements at the
/// most.
fn worst_of(
    ops: Vec<QualifiedGroveDbOp>,
    options: Option<BatchApplyOptions>,
    layers: &Layers,
    elements: u32,
) -> Result<OperationCost, Error> {
    let typed = layers
        .iter()
        .map(|(at, layer)| {
            let count = WorstCaseLayerInformation::MaxElementsNumber(elements);
            (at.clone(), (layer.tree_type, count))
        })
        .collect();
    GroveDb::estimated_case_operations_for_batch(
        WorstCaseCostsTypeWithTreeTypes(typed),
        ops,
        options,
        |_cost, _old_flags, _new_flags| Ok(false),
        |_flags, _removed_key_bytes, _removed_value_bytes| Ok((NoStorageRemoval, NoStorageRemoval)),
        &GROVE_V6,
    )
    .cost_as_result()
}

/// The worst case of the batch of `ops` on grove version 6, told no tree
/// type.
fn worst_told_no_tree_type(
    ops: Vec<QualifiedGroveDbOp>,
    layers: &Layers,
    elements: u32,
) -> Result<OperationCost, Error> {
    let counts = layers
        .keys()
        .map(|at| {
            let count = WorstCaseLayerInformation::MaxElementsNumber(elements);
            (at.clone(), count)
        })
        .collect();
    GroveDb::estimated_case_operations_for_batch(
        WorstCaseCostsType(counts),
        ops,
        None,
        |_cost, _old_flags, _new_flags| Ok(false),
        |_flags, _removed_key_bytes, _removed_value_bytes| Ok((NoStorageRemoval, NoStorageRemoval)),
        &GROVE_V6,
    )
    .cost_as_result()
}

/// What the batch of `ops` is charged on grove version 6, in a transaction
/// of its own that is given up.
fn applied(
    db: &TempGroveDb,
    ops: Vec<QualifiedGroveDbOp>,
    options: Option<BatchApplyOptions>,
) -> OperationCost {
    let tx = db.start_transaction();
    let applied = db.apply_batch(ops, options, Some(&tx), &GROVE_V6);
    applied.value.expect("the batch is applied");
    applied.cost
}

/// The five figures an estimate is held to.
fn figures(cost: &OperationCost) -> [(&'static str, u64); 5] {
    [
        ("seeks", u64::from(cost.seek_count)),
        ("loaded bytes", cost.storage_loaded_bytes),
        ("hash calls", u64::from(cost.hash_node_calls)),
        ("added bytes", u64::from(cost.storage_cost.added_bytes)),
        (
            "replaced bytes",
            u64::from(cost.storage_cost.replaced_bytes),
        ),
    ]
}

/// The figures in which `estimate` is under `charged`, by name.
fn short_in(estimate: &OperationCost, charged: &OperationCost) -> Vec<&'static str> {
    figures(estimate)
        .iter()
        .zip(figures(charged))
        .filter(|((_, estimated), (_, charged))| estimated < charged)
        .map(|((name, _), _)| *name)
        .collect()
}

/// Holds that both estimates of the batch of `ops` are no less than what
/// the batch is charged, in every figure.
fn both_hold(
    case: &str,
    db: &TempGroveDb,
    ops: Vec<QualifiedGroveDbOp>,
    options: Option<BatchApplyOptions>,
    layers: &Layers,
    elements: u32,
) {
    let charged = applied(db, ops.clone(), options.clone());
    let average = average_of(ops.clone(), options.clone(), layers).expect("the average case");
    let worst = worst_of(ops, options, layers, elements).expect("the worst case");
    assert!(
        short_in(&average, &charged).is_empty(),
        "{case}: applied {charged:?}, average {average:?}"
    );
    assert!(
        short_in(&worst, &charged).is_empty(),
        "{case}: applied {charged:?}, worst {worst:?}"
    );
}

/// The operation as one that says the element it displaces keeps no
/// referrers, so that it is estimated with none of their upkeep.
fn unchecked(op: QualifiedGroveDbOp) -> QualifiedGroveDbOp {
    op.dont_check_for_backwards_references()
}

fn put(at: &[Vec<u8>], key: &[u8], element: Element) -> QualifiedGroveDbOp {
    unchecked(QualifiedGroveDbOp::insert_or_replace_op(
        at.to_vec(),
        key.to_vec(),
        element,
    ))
}

fn item() -> Element {
    element(TreeType::NormalTree, 2)
}

fn is_a_sum_that_does_not_fit(refused: &Error) -> bool {
    matches!(
        refused,
        Error::Overflow(_) | Error::MerkError(grovedb_merk::Error::Overflow(_))
    )
}

/// A grove with an indexed tree of `kind` under a tree `x`, beside plain
/// trees, with two entries and an entry `tree` that is a tree; and the
/// layers of its Merks.
fn grove_of_an_indexed_tree(kind: Indexed) -> (TempGroveDb, Layers) {
    let db = crate::tests::make_empty_grovedb();
    let insert = |at: &[&[u8]], key: &[u8], element: Element| {
        db.insert(at, key, element, None, None, &GROVE_V5)
            .unwrap()
            .expect("a tree of the grove");
    };
    insert(&[], b"x", Element::empty_tree());
    for beside in [b"a", b"c", b"g", b"y", b"z"] {
        insert(&[b"x"], beside, Element::empty_tree());
    }
    insert(&[b"x"], kind.key(), kind.empty());
    let primary: [&[u8]; 2] = [b"x", kind.key()];
    for (key, number) in [(b"e1", 30), (b"e2", 10)] {
        kind.insert_entry_at(&db, &primary, key, kind.entry(number), None, &GROVE_V5)
            .unwrap()
            .expect("an entry of the indexed tree");
    }
    let (tree_entry, under) = kind.tree_entry();
    kind.insert_entry_at(&db, &primary, b"tree", tree_entry.clone(), None, &GROVE_V5)
        .unwrap()
        .expect("an entry that is a tree");
    let size = |element: &Element| element.serialized_size(&GROVE_V6).expect("a size") as u32;
    let primary = path(&primary);
    let mut layers = HashMap::new();
    layers.insert(
        known(&[]),
        EstimatedLayerInformation {
            tree_type: TreeType::NormalTree,
            estimated_layer_count: ApproximateElements(1),
            estimated_layer_sizes: AllSubtrees(1, NoSumTrees, None),
        },
    );
    layers.insert(
        known(&path(&[b"x"])),
        EstimatedLayerInformation {
            tree_type: TreeType::NormalTree,
            estimated_layer_count: EstimatedLevel(3, false),
            estimated_layer_sizes: AllSubtrees(kind.key().len() as u8, NoSumTrees, None),
        },
    );
    layers.insert(
        known(&primary),
        EstimatedLayerInformation {
            tree_type: tree_type_of(&kind.empty()),
            estimated_layer_count: EstimatedLevel(3, false),
            estimated_layer_sizes: Mix {
                subtrees_size: Some((4, sum_trees_of_any(&tree_entry), None, 1)),
                items_size: Some((4, size(&kind.entry(30)), None, 3)),
                references_size: None,
                items_with_sum_item_size: None,
                references_with_sum_item_size: None,
            },
        },
    );
    layers.insert(
        known(&child(&primary, b"tree")),
        EstimatedLayerInformation {
            tree_type: tree_type_of(&tree_entry),
            estimated_layer_count: ApproximateElements(1),
            estimated_layer_sizes: AllItems(1, size(&under), None),
        },
    );
    (db, layers)
}

/// A grove with a tree of each of the five kinds that keep their data flat
/// in the root Merk and under a tree `f`, in each beside three plain trees;
/// and the layers of its Merks.
fn grove_of_flat_trees() -> (TempGroveDb, Layers) {
    let db = crate::tests::make_empty_grovedb();
    let insert = |at: &[&[u8]], key: &[u8], element: Element| {
        db.insert(at, key, element, None, None, &GROVE_V5)
            .unwrap()
            .expect("a tree of the grove");
    };
    insert(&[], b"f", Element::empty_tree());
    let mut layers = HashMap::new();
    for at in [&[][..], &[b"f".as_slice()][..]] {
        for beside in [b"a", b"c", b"g"] {
            insert(at, beside, Element::empty_tree());
        }
        for (key, tree) in flat_trees() {
            insert(at, key, tree.clone());
            let mut tree_path = path(at);
            tree_path.push(key.to_vec());
            layers.insert(
                known(&tree_path),
                EstimatedLayerInformation {
                    tree_type: tree_type_of(&tree),
                    estimated_layer_count: ApproximateElements(1),
                    estimated_layer_sizes: AllItems(8, 64, None),
                },
            );
        }
        layers.insert(
            known(&path(at)),
            EstimatedLayerInformation {
                tree_type: TreeType::NormalTree,
                // Nine elements are five levels at the most.
                estimated_layer_count: EstimatedLevel(5, false),
                // Every key at the length of the longest.
                estimated_layer_sizes: AllSubtrees(11, NoSumTrees, None),
            },
        );
    }
    for at in [path(&[b"a"]), path(&[b"f", b"a"])] {
        layers.insert(
            known(&at),
            EstimatedLayerInformation {
                tree_type: TreeType::NormalTree,
                estimated_layer_count: ApproximateElements(0),
                estimated_layer_sizes: AllItems(2, 40, None),
            },
        );
    }
    (db, layers)
}

/// FINDING. Which operations owe the upkeep of backward references, and
/// how much of it an estimate can count.
///
/// The worst case gives every write and every removal that says the
/// element it displaces may keep referrers, and is no item that declares
/// how many, the most an element can have: 2,560 rewrites, each with the
/// levels above it (`BackwardReferencesFanOut::worst_item`). Their bytes
/// are more than a cost counts, by the model's own word a sum that no
/// batch reaches, and it is added up to the most a field holds. The
/// estimate that is told the tree types takes a field at its most for a
/// sum that did not fit, and refuses (`WorstCaseTreeCacheKnownPaths::
/// counted`, `add_in_full`).
///
/// So that estimate refuses every batch that holds one such operation,
/// whatever the batch: the put of an item as `insert_or_replace_op` makes
/// it, a replacement, a patch, a removal, each insert that looks first
/// (`InsertIfNotExists`) or is said to be new
/// (`InsertWithKnownToNotAlreadyExist`), neither of which has a form that
/// says otherwise, and every put of a reference that its target keeps.
/// The apply takes each of them. An item that may have referrers is
/// refused by the number it declares and the size of its Merk: one as
/// `new_item_allowing_bidirectional_references` makes it, which declares
/// 32, from a Merk of one element on, and one that declares four from 143
/// elements on.
///
/// The right answer is for the caller of this estimate to get a number for
/// a batch the apply takes: a bound of the upkeep that fits a cost, or the
/// bound counted in a width that holds it. Whether a batch is too long to
/// count is for its own operations to say, and not for a bound that no
/// batch reaches.
#[test]
fn one_operation_that_may_displace_an_element_with_referrers_is_refused_by_the_worst_case_told_the_tree_types(
) {
    let tree = Element::empty_tree();
    for elements in [0u8, 1] {
        let (shape, leaf) = chain(&tree, 1, 0, elements);
        let layers = layers(&shape);
        let declared = u32::from(elements);
        let to_an_item = ReferencePathType::AbsolutePathReference(child(&leaf, &key(0)));
        let refused: Vec<(&str, QualifiedGroveDbOp)> = vec![
            (
                "a put",
                QualifiedGroveDbOp::insert_or_replace_op(leaf.clone(), key(200), item()),
            ),
            (
                "an insert that looks first",
                QualifiedGroveDbOp::insert_if_not_exists_op(leaf.clone(), key(200), item()),
            ),
            (
                "an insert that looks first and may skip",
                QualifiedGroveDbOp::insert_if_not_exists_or_skip_op(leaf.clone(), key(200), item()),
            ),
            (
                "an insert that is said to be new",
                QualifiedGroveDbOp::insert_only_known_to_not_already_exist_op(
                    leaf.clone(),
                    key(200),
                    item(),
                ),
            ),
            (
                "a replacement",
                QualifiedGroveDbOp::replace_op(leaf.clone(), key(0), item()),
            ),
            (
                "a patch",
                QualifiedGroveDbOp::patch_op(leaf.clone(), key(0), item(), 0),
            ),
            (
                "a removal",
                QualifiedGroveDbOp::delete_op(leaf.clone(), key(0)),
            ),
            (
                "the removal of a tree",
                QualifiedGroveDbOp::delete_tree_op(
                    leaf.clone(),
                    key(0),
                    TreeType::NormalTree,
                    SubelementsDeletionBehavior::DontCheckWithNoCleanup,
                ),
            ),
            (
                "the put of a reference that its target keeps",
                QualifiedGroveDbOp::insert_or_replace_op(
                    leaf.clone(),
                    key(201),
                    Element::new_bidirectional_reference(to_an_item.clone()),
                ),
            ),
        ];
        for (name, op) in refused {
            let case = format!("{name}, {elements} elements");
            let worst = worst_of(vec![op.clone()], None, &layers, declared);
            assert!(
                worst.as_ref().is_err_and(is_a_sum_that_does_not_fit),
                "{case}: {worst:?}"
            );
            // The average case has a number for it. The layer of these
            // Merks describes items, and has no size for a tree that is
            // removed.
            if name != "the removal of a tree" {
                average_of(vec![op.clone()], None, &layers).expect("the average case");
            }
            // And so has the worst case that is told no tree type, on the
            // same grove version: its replaced bytes are at the most a
            // field holds.
            let no_tree_type = worst_told_no_tree_type(vec![op], &layers, declared)
                .expect("the worst case that is told no tree type");
            assert_eq!(no_tree_type.storage_cost.replaced_bytes, u32::MAX, "{case}");
        }

        // The apply takes the put, and the same put in the form that says
        // it displaces no element with referrers is estimated and holds.
        let checked = QualifiedGroveDbOp::insert_or_replace_op(leaf.clone(), key(200), item());
        let db = shape.build();
        let charged = applied(&db, vec![checked.clone()], None);
        let worst = worst_of(vec![unchecked(checked)], None, &layers, declared)
            .expect("the put that owes no upkeep");
        assert!(
            short_in(&worst, &charged).is_empty(),
            "{charged:?} {worst:?}"
        );

        // A refresh of a reference owes no upkeep in an estimate, and is
        // estimated.
        let refresh = QualifiedGroveDbOp::refresh_reference_op(
            leaf.clone(),
            key(0),
            to_an_item.clone(),
            None,
            None,
            false,
            true,
        );
        worst_of(vec![refresh], None, &layers, declared).expect("a refresh of a reference");
    }

    // An item that may have referrers, by what it declares and what its
    // Merk is declared to hold.
    let (shape, leaf) = chain(&tree, 1, 0, 1);
    let layers = layers(&shape);
    let declaring = |element: Element, elements: u32| {
        let op = QualifiedGroveDbOp::insert_or_replace_op(leaf.clone(), key(200), element);
        worst_of(vec![op], None, &layers, elements)
    };
    let as_it_is_made = || Element::new_item_allowing_bidirectional_references(vec![1; 40]);
    assert_eq!(as_it_is_made().max_incoming_references(), Some(32));
    declaring(as_it_is_made(), 0).expect("32 referrers and a Merk with no element");
    assert!(
        declaring(as_it_is_made(), 1).is_err_and(|refused| is_a_sum_that_does_not_fit(&refused))
    );
    let four = || Element::new_item_allowing_bidirectional_references_with_capacity(vec![1; 40], 4);
    declaring(four(), 142).expect("four referrers and a Merk of 142 elements");
    assert!(declaring(four(), 143).is_err_and(|refused| is_a_sum_that_does_not_fit(&refused)));
}

/// FINDING. What the removal of a tree does beside the removal of its
/// element.
///
/// The apply decides by the behaviour the operation names
/// (`SubelementsDeletionBehavior`). For `Error` and `Skip` it reads the
/// element and opens the tree before the walk, to see that it is empty
/// (`scan_delete_tree_ops`). For those two and for `DeleteChildren` it
/// clears what the tree held after the walk, with every tree under it and
/// the secondaries of each (`clear_subtree_storage_recursively`, and
/// `clear` for a tree that keeps its data flat). For
/// `DontCheckWithNoCleanup` and `DropFlat` it does neither.
///
/// Both estimates have the removal of the element and nothing that follows
/// the behaviour (`GroveOp::average_case_cost` and `worst_case_cost`, the
/// arms of `DeleteTree`): two loads of a node where the operation says the
/// tree may hold elements with referrers, and no more.
///
/// The removal of an empty tree, the one element of a Merk two levels
/// deep, by `Error`: 9 seeks, 1,875 loaded bytes and 9 hash calls, where
/// the average case has 3, 113 and 4. By `DeleteChildren`: 7, 1,510 and 7.
/// The worst case holds for an empty tree and is under one that holds
/// three items, 14 seeks to 19: what the cleanup costs grows with what the
/// tree holds, which no estimate is told.
///
/// Grove version 5 estimates the removal the same way and is short of it
/// too. Its levels above the write make up for a part.
///
/// The right answer is an estimate that follows the behaviour: the read and
/// the open for `Error` and `Skip`, and the cleanup of an empty tree for
/// the three that clean up; and for a tree that is not empty, a count of
/// what it holds from the caller, or a statement that the estimate is of
/// an empty tree alone.
#[test]
fn the_removal_of_a_tree_is_estimated_without_the_look_into_it_and_the_cleanup_after_it() {
    use SubelementsDeletionBehavior::{
        DeleteChildren, DontCheckWithNoCleanup, DropFlat, Error as Refuse, Skip,
    };
    let tree = Element::empty_tree();
    let removal_of = |held: u8, behavior: SubelementsDeletionBehavior| {
        let (mut shape, leaf) = chain(&tree, 2, 1, 0);
        shape.filled(child(&leaf, b"sub"), &tree, held, 2);
        let layers = layers(&shape);
        let op = unchecked(QualifiedGroveDbOp::delete_tree_op(
            leaf,
            b"sub".to_vec(),
            TreeType::NormalTree,
            behavior,
        ));
        let db = shape.build();
        let charged = applied(&db, vec![op.clone()], None);
        let average = average_of(vec![op.clone()], None, &layers).expect("the average case");
        let worst = worst_of(vec![op], None, &layers, 1).expect("the worst case");
        (charged, average, worst)
    };
    // An empty tree, by each behaviour that looks into it or cleans up.
    for behavior in [Refuse, Skip, DeleteChildren] {
        let (charged, average, worst) = removal_of(0, behavior);
        let case = format!("{behavior:?}: applied {charged:?}, average {average:?}");
        assert_eq!(
            short_in(&average, &charged),
            ["seeks", "loaded bytes", "hash calls"],
            "{case}"
        );
        assert_eq!(average.seek_count, 3, "{case}");
        let seeks = if matches!(behavior, DeleteChildren) {
            7
        } else {
            9
        };
        assert_eq!(charged.seek_count, seeks, "{case}");
        // The worst case of a level has room for an empty tree.
        assert!(
            short_in(&worst, &charged).is_empty(),
            "{case}: worst {worst:?}"
        );
    }
    // The two behaviours that do neither: both estimates hold.
    for behavior in [DontCheckWithNoCleanup, DropFlat] {
        for held in [0, 3] {
            let (charged, average, worst) = removal_of(held, behavior);
            let case = format!("{behavior:?}, {held} held: applied {charged:?}");
            assert!(
                short_in(&average, &charged).is_empty(),
                "{case}, {average:?}"
            );
            assert!(short_in(&worst, &charged).is_empty(), "{case}, {worst:?}");
        }
    }
    // A tree that holds three items, removed with them: the worst case is
    // under it too.
    let (charged, average, worst) = removal_of(3, DeleteChildren);
    let case = format!("three held: applied {charged:?}, average {average:?}, worst {worst:?}");
    assert_eq!(
        short_in(&average, &charged),
        ["seeks", "loaded bytes", "hash calls"],
        "{case}"
    );
    assert_eq!(short_in(&worst, &charged), ["seeks"], "{case}");
    assert_eq!((charged.seek_count, worst.seek_count), (19, 14), "{case}");

    // An indexed tree that names its axes, with three entries, removed
    // with them: its secondaries are cleared with it.
    let kind = Indexed::CountSum;
    let (db, layers) = grove_of_an_indexed_tree(kind);
    let op = unchecked(QualifiedGroveDbOp::delete_tree_op(
        path(&[b"x"]),
        kind.key().to_vec(),
        tree_type_of(&kind.empty()),
        DeleteChildren,
    ));
    let charged = applied(&db, vec![op.clone()], None);
    let average = average_of(vec![op.clone()], None, &layers).expect("the average case");
    let worst = worst_of(vec![op], None, &layers, 7).expect("the worst case");
    let case = format!("indexed: applied {charged:?}, average {average:?}, worst {worst:?}");
    assert!(average.seek_count < charged.seek_count, "{case}");
    assert_eq!(short_in(&worst, &charged), ["seeks"], "{case}");

    // A tree that keeps its data flat and holds three appends, removed
    // with them.
    let (db, layers) = grove_of_flat_trees();
    let appends = (0..3)
        .map(|index| append(&[b"f"], b"bulk", index))
        .collect();
    db.apply_batch(appends, None, None, &GROVE_V6)
        .unwrap()
        .expect("the appends");
    let bulk = flat_trees()
        .into_iter()
        .find(|(key, _)| *key == b"bulk")
        .expect("a bulk append tree")
        .1;
    let op = unchecked(QualifiedGroveDbOp::delete_tree_op(
        path(&[b"f"]),
        b"bulk".to_vec(),
        tree_type_of(&bulk),
        DeleteChildren,
    ));
    let charged = applied(&db, vec![op.clone()], None);
    let average = average_of(vec![op], None, &layers).expect("the average case");
    assert!(
        average.seek_count < charged.seek_count,
        "flat: applied {charged:?}, average {average:?}"
    );
}

/// Which element is read before a put, to see whether its key is taken.
///
/// The apply makes that read for an insert that looks first, and for
/// every put where the batch is applied with
/// `validate_insertion_does_not_override`
/// (`is_insert_if_not_exists || batch_apply_options.
/// validate_insertion_does_not_override`, in each arm of
/// `execute_ops_on_path` that puts an element). It is a read of the key by
/// itself: a seek.
///
/// This was a finding of the read these tests were written for: the
/// estimate had the look for `GroveOp::InsertIfNotExists` alone, and both
/// tree caches were handed the options and looked at none of them. One put
/// under a new key into a Merk with no element, with the option on, is 2
/// seeks, where the average case had 1; two puts into a Merk the worst
/// case is told is empty are 4 seeks, where it had 3, and eight are 16,
/// where it had 9.
///
/// On grove version 6 both estimates now decide as the apply does, by the
/// option they are handed (`batch/estimated_costs/look_before_a_put.rs`):
/// a seek for each put the option looks for, with the bytes of what can be
/// under the key. Grove versions 1 to 5 keep the estimate they have, with
/// no look: there the levels above the write have room for it.
#[test]
fn a_put_that_looks_whether_its_key_is_taken_is_estimated_with_that_look() {
    let tree = Element::empty_tree();
    let looking = || {
        Some(BatchApplyOptions {
            validate_insertion_does_not_override: true,
            ..Default::default()
        })
    };
    let not_over_a_tree = || {
        Some(BatchApplyOptions {
            validate_insertion_does_not_override_tree: true,
            ..Default::default()
        })
    };
    // The average case of a batch on grove version 5, which estimates no
    // look for the option.
    let average_on_v5 =
        |ops: Vec<QualifiedGroveDbOp>, options: Option<BatchApplyOptions>, layers: &Layers| {
            GroveDb::estimated_case_operations_for_batch(
                AverageCaseCostsType(layers.clone()),
                ops,
                options,
                |_cost, _old_flags, _new_flags| Ok(false),
                |_flags, _removed_key_bytes, _removed_value_bytes| {
                    Ok((NoStorageRemoval, NoStorageRemoval))
                },
                &GROVE_V5,
            )
            .cost_as_result()
            .expect("the average case of grove version 5")
        };
    for elements in [0u8, 1] {
        let (shape, leaf) = chain(&tree, 2, 1, elements);
        let layers = layers(&shape);
        let one = || vec![put(&leaf, &key(200), item())];
        let db = shape.build();
        let plain = applied(&db, one(), None);
        let looked = applied(&db, one(), looking());
        // The look is one seek, and nothing else.
        assert_eq!(looked.seek_count, plain.seek_count + 1);
        assert_eq!(looked.storage_loaded_bytes, plain.storage_loaded_bytes);
        assert_eq!(looked.hash_node_calls, plain.hash_node_calls);
        assert_eq!(looked.storage_cost, plain.storage_cost);
        // The estimate with the option is the estimate without it and the
        // look: a seek, and the bytes of the key and of an element like the
        // one that is put, as an insert that looks first is estimated.
        let without = average_of(one(), None, &layers).expect("the average case");
        let average = average_of(one(), looking(), &layers).expect("the average case");
        let item_len = item().serialized_size(&GROVE_V6).expect("a size") as u64;
        assert_eq!(average.seek_count, without.seek_count + 1);
        assert_eq!(
            average.storage_loaded_bytes,
            without.storage_loaded_bytes + key(200).len() as u64 + item_len
        );
        assert_eq!(average.hash_node_calls, without.hash_node_calls);
        assert_eq!(average.storage_cost, without.storage_cost);
        // Without the look the estimate was a seek under the charge.
        assert_eq!(short_in(&without, &looked), ["seeks"]);
        assert!(
            short_in(&average, &looked).is_empty(),
            "{looked:?} {average:?}"
        );
        // Grove version 5 estimates the same with the option and without.
        assert_eq!(
            average_on_v5(one(), looking(), &layers),
            average_on_v5(one(), None, &layers)
        );
        // The worst case of one put holds, with the look.
        let worst = worst_of(one(), looking(), &layers, u32::from(elements)).expect("the worst");
        assert!(short_in(&worst, &looked).is_empty(), "{looked:?} {worst:?}");
        let worst_without = worst_of(one(), None, &layers, u32::from(elements)).expect("the worst");
        assert_eq!(worst.seek_count, worst_without.seek_count + 1);
        assert_eq!(
            worst.storage_loaded_bytes,
            worst_without.storage_loaded_bytes
                + key(200).len() as u64
                + u64::from(MERK_BIGGEST_VALUE_SIZE)
        );

        // The option that keeps a put from a tree reads through the node
        // the write loads all the same: nothing more is charged, and
        // nothing more is estimated.
        assert_eq!(applied(&db, one(), not_over_a_tree()), plain);
        assert_eq!(
            average_of(one(), not_over_a_tree(), &layers).expect("the average case"),
            without
        );

        // An insert that looks first is estimated with its look, once: the
        // option adds no second look to it.
        let first = QualifiedGroveDbOp::insert_if_not_exists_op(leaf.clone(), key(200), item());
        let charged = applied(&db, vec![first.clone()], None);
        let average = average_of(vec![first.clone()], None, &layers).expect("the average case");
        assert!(
            short_in(&average, &charged).is_empty(),
            "{charged:?} {average:?}"
        );
        assert_eq!(
            average_of(vec![first], looking(), &layers).expect("the average case"),
            average
        );
    }

    // Several puts into a Merk with no element: the worst case that is told
    // the tree types has a seek for the look of each, and holds. Without
    // the look it was under them by a seek for each put but one.
    let (shape, leaf) = chain(&tree, 2, 1, 0);
    let layers = layers(&shape);
    for (puts, seeks, without_the_look) in [(2u8, 4, 3), (8, 16, 9)] {
        let ops = || -> Vec<QualifiedGroveDbOp> {
            (0..puts)
                .map(|number| put(&leaf, &key(100 + number * 13), item()))
                .collect()
        };
        let db = shape.build();
        let charged = applied(&db, ops(), looking());
        let worst = worst_of(ops(), looking(), &layers, 0).expect("the worst case");
        let case = format!("{puts} puts: applied {charged:?}, worst {worst:?}");
        assert!(short_in(&worst, &charged).is_empty(), "{case}");
        assert_eq!(charged.seek_count, seeks, "{case}");
        assert_eq!(
            worst.seek_count,
            without_the_look + u32::from(puts),
            "{case}"
        );
        // Without the option the estimate is what it was, and holds.
        let worst = worst_of(ops(), None, &layers, 0).expect("the worst case");
        assert_eq!(worst.seek_count, without_the_look, "{case}");
        let charged = applied(&db, ops(), None);
        assert!(short_in(&worst, &charged).is_empty(), "{case}");
    }
}

/// FINDING. At which levels the upkeep of backward references is
/// estimated.
///
/// A write that the upkeep makes in another subtree is carried as any
/// other write of the batch: left at that subtree where it is its own stop
/// point, and under an indexed tree carried up to the primary of the
/// outermost one, with the rows of the entry it is carried into (SP5). The
/// apply decides it for each such write (`leave_at_stop_point`).
///
/// The average case decides it once for all of them: on grove version 6 a
/// derived write has no level above it
/// (`backward_references_ancestor_levels_v2`), whatever is above it, and
/// no version of the model has the rows of an entry.
///
/// An item with one referrer is replaced. The item is in a plain tree,
/// whose layer is given to hold as much as any Merk the upkeep writes, as
/// the model asks. With the referrer in a plain tree the average case
/// holds. With the referrer in a tree that is an entry of an indexed tree
/// by its count and its sum, which names three axes, the batch seeks 26
/// times and hashes 56 times, where the average case has 22 and 44. Under
/// an indexed tree of one axis the room of the model is enough.
///
/// The worst case keeps the levels it had, and holds.
///
/// The right answer is for the average case to say what it is an average
/// of: either the upkeep under no indexed tree, said so, or a model that
/// is told whether a referrer is under one and has the carry to the
/// primary and the rows.
#[test]
fn the_upkeep_of_a_referrer_below_an_entry_of_an_indexed_tree_has_no_level_above_it_in_the_average_case(
) {
    let replaced_with_its_referrer_at = |kind: Indexed, below_an_entry: bool| {
        let (db, mut layers) = grove_of_an_indexed_tree(kind);
        let holder = match below_an_entry {
            true => path(&[b"x", kind.key(), b"tree"]),
            false => path(&[b"x", b"c"]),
        };
        // Seven elements of 60 bytes under keys of four, in three levels.
        let beside_the_item: [&[u8]; 2] = [b"x", b"a"];
        for number in 0..6u8 {
            db.insert(
                beside_the_item.as_ref(),
                &[b'k', b'k', b'k', number],
                Element::new_item(vec![9; 60]),
                None,
                None,
                &GROVE_V5,
            )
            .unwrap()
            .expect("an item beside");
        }
        let item_with = |byte: u8| {
            Element::new_item_allowing_bidirectional_references_with_capacity(vec![byte; 60], 4)
        };
        db.insert(
            beside_the_item.as_ref(),
            b"item",
            item_with(1),
            None,
            None,
            &GROVE_V5,
        )
        .unwrap()
        .expect("the item");
        let to_the_item = ReferencePathType::AbsolutePathReference(path(&[b"x", b"a", b"item"]));
        db.apply_batch(
            vec![QualifiedGroveDbOp::insert_or_replace_op(
                holder,
                b"rf".to_vec(),
                Element::new_bidirectional_reference(to_the_item),
            )],
            None,
            None,
            &GROVE_V5,
        )
        .unwrap()
        .expect("the referrer");
        // The layer of the item's Merk, which the model sizes every Merk of
        // the upkeep by: no smaller than any of them.
        layers.insert(
            known(&path(&beside_the_item)),
            EstimatedLayerInformation {
                tree_type: TreeType::NormalTree,
                estimated_layer_count: EstimatedLevel(3, false),
                estimated_layer_sizes: AllItems(4, 120, None),
            },
        );
        let replace = QualifiedGroveDbOp::insert_or_replace_op(
            path(&beside_the_item),
            b"item".to_vec(),
            item_with(2),
        );
        let charged = applied(&db, vec![replace.clone()], None);
        let average = average_of(vec![replace.clone()], None, &layers).expect("the average case");
        let worst = worst_of(vec![replace], None, &layers, 7).expect("the worst case");
        (charged, average, worst)
    };
    for kind in INDEXED {
        // The referrer in a plain tree: the estimate is the same, and
        // holds.
        let (charged, beside, worst) = replaced_with_its_referrer_at(kind, false);
        assert!(
            short_in(&beside, &charged).is_empty(),
            "{kind:?}: {charged:?}"
        );
        assert!(
            short_in(&worst, &charged).is_empty(),
            "{kind:?}: {charged:?}"
        );

        let (charged, average, worst) = replaced_with_its_referrer_at(kind, true);
        let case = format!("{kind:?}: applied {charged:?}, average {average:?}");
        // The estimate does not follow where the referrer is.
        assert_eq!(average, beside, "{case}");
        assert!(
            short_in(&worst, &charged).is_empty(),
            "{case}: worst {worst:?}"
        );
        match kind {
            Indexed::CountSum => {
                assert_eq!(
                    short_in(&average, &charged),
                    ["seeks", "hash calls"],
                    "{case}"
                );
                assert_eq!((charged.seek_count, average.seek_count), (26, 22), "{case}");
                assert_eq!(
                    (charged.hash_node_calls, average.hash_node_calls),
                    (56, 44),
                    "{case}"
                );
            }
            Indexed::CountBigSum => {
                assert_eq!(short_in(&average, &charged), ["hash calls"], "{case}")
            }
            Indexed::Count | Indexed::Sum | Indexed::BigSum => {
                assert!(short_in(&average, &charged).is_empty(), "{case}")
            }
        }
    }
}

/// Which operations are taken out of a level, and which Merk a batch
/// carries itself: an append to a tree that keeps its data flat stops at
/// the tree, beside other operations of the Merk that holds the tree and
/// of the root Merk, and a tree that the batch puts takes the root of what
/// the batch put in it. Both estimates hold for each.
#[test]
fn appends_beside_other_operations_and_trees_that_a_batch_fills_are_estimated_as_they_are_applied()
{
    for at in [&[][..], &[b"f".as_slice()][..]] {
        let here = path(at);
        let every_kind = || -> Vec<QualifiedGroveDbOp> {
            flat_trees()
                .iter()
                .map(|(key, _)| append(at, key, 1))
                .collect()
        };
        let beside = [
            ("alone", Vec::new()),
            (
                "a tree put beside",
                vec![put(&here, b"new", Element::empty_tree())],
            ),
            (
                "a put in a tree beside",
                vec![put(&child(&here, b"a"), &key(1), item())],
            ),
        ];
        for (name, others) in beside {
            let (db, layers) = grove_of_flat_trees();
            let mut ops = every_kind();
            ops.extend(others);
            let case = format!("an append to each kind, {name}, {} deep", at.len());
            both_hold(&case, &db, ops, None, &layers, 9);
        }
    }

    // A tree of each kind that is put with a tree of its kind in it, each
    // filled: two levels that the batch carries itself.
    let plain = Element::empty_tree();
    for made_tree in trees() {
        let made_type = tree_type_of(&made_tree);
        let (mut shape, leaf) = chain(&plain, 2, 0, 4);
        let made = child(&leaf, b"made");
        let inner = child(&made, b"inner");
        let ops = vec![
            put(&leaf, b"made", made_tree.clone()),
            put(&made, &key(1), element(made_type, 2)),
            put(&made, b"inner", made_tree.clone()),
            put(&inner, &key(1), element(made_type, 2)),
        ];
        let db = shape.build();
        // The layers as the batch leaves them.
        shape.filled(made, &made_tree, 1, 2);
        shape.filled(inner, &made_tree, 1, 2);
        both_hold(&format!("{made_type}"), &db, ops, None, &layers(&shape), 5);
    }
    // An indexed tree of each kind that is put and given two entries.
    for kind in INDEXED {
        let (db, mut layers) = grove_of_an_indexed_tree(kind);
        let made = path(&[b"x", b"made"]);
        let primary = layers
            .get(&known(&path(&[b"x", kind.key()])))
            .expect("the layer of a primary");
        let like_the_primary = EstimatedLayerInformation {
            tree_type: primary.tree_type,
            estimated_layer_count: primary.estimated_layer_count,
            estimated_layer_sizes: primary.estimated_layer_sizes,
        };
        layers.insert(known(&made), like_the_primary);
        let ops = vec![
            put(&path(&[b"x"]), b"made", kind.empty()),
            put(&made, b"e1", kind.entry(30)),
            put(&made, b"e2", kind.entry(10)),
        ];
        both_hold(&format!("{kind:?}"), &db, ops, None, &layers, 7);
    }
}

/// When the root key record of the root Merk is put, which element a
/// reference and a refresh of one read, and which entries of an indexed
/// tree have their rows written: both estimates hold for each.
#[test]
fn writes_of_the_root_merk_of_references_and_of_entries_are_estimated_as_they_are_applied() {
    // The root Merk, with its root storage free and paid.
    for elements in [1u8, 2, 3, 7, 30] {
        let mut shape = Shape::default();
        for number in 0..elements {
            shape.elements.push((vec![], key(number), item()));
        }
        let layers = layers(&shape);
        let paid = Some(BatchApplyOptions {
            base_root_storage_is_free: false,
            ..Default::default()
        });
        let cases: Vec<(&str, QualifiedGroveDbOp, Option<BatchApplyOptions>)> = vec![
            (
                "the first removed",
                unchecked(QualifiedGroveDbOp::delete_op(vec![], key(0))),
                None,
            ),
            (
                "the last removed",
                unchecked(QualifiedGroveDbOp::delete_op(vec![], key(elements - 1))),
                None,
            ),
            (
                "the middle removed, the root storage paid",
                unchecked(QualifiedGroveDbOp::delete_op(vec![], key(elements / 2))),
                paid.clone(),
            ),
            (
                "the first replaced",
                unchecked(QualifiedGroveDbOp::replace_op(vec![], key(0), item())),
                None,
            ),
            (
                "a new last, the root storage paid",
                put(&[], &key(200), item()),
                paid,
            ),
            ("a new first", put(&[], &[0], item()), None),
        ];
        for (name, op, options) in cases {
            let db = shape.build();
            let case = format!("{name}, {elements} in the root Merk");
            both_hold(&case, &db, vec![op], options, &layers, u32::from(elements));
        }
    }

    // A reference into its own Merk and into another, put and refreshed,
    // with the element that is there read and not.
    let tree = Element::empty_tree();
    for elements in [1u8, 7] {
        let (mut shape, leaf) = chain(&tree, 2, 1, elements);
        let other = path(&[b"m\0", b"s\0"]);
        let to_here = ReferencePathType::AbsolutePathReference(child(&leaf, &key(0)));
        let to_there = ReferencePathType::AbsolutePathReference(child(&other, &key(0)));
        for (at, to) in [(b"rh", &to_here), (b"rt", &to_there)] {
            let reference = Element::new_reference(to.clone());
            shape.elements.push((leaf.clone(), at.to_vec(), reference));
        }
        let layers = layers(&shape);
        let db = shape.build();
        let mut cases = Vec::new();
        for (at, to) in [(b"rh", &to_here), (b"rt", &to_there)] {
            cases.push(put(&leaf, b"n", Element::new_reference(to.clone())));
            for trusted in [true, false] {
                cases.push(QualifiedGroveDbOp::refresh_reference_op(
                    leaf.clone(),
                    at.to_vec(),
                    to.clone(),
                    None,
                    None,
                    false,
                    trusted,
                ));
            }
        }
        for (number, op) in cases.into_iter().enumerate() {
            let case = format!("reference {number}, {elements} elements");
            both_hold(&case, &db, vec![op], None, &layers, u32::from(elements) + 2);
        }
    }

    // Entries of an indexed tree: one removed, two put, and one put beside
    // a write below another.
    for kind in INDEXED {
        let primary = path(&[b"x", kind.key()]);
        let below = child(&primary, b"tree");
        let (_, under) = kind.tree_entry();
        let cases = vec![
            vec![unchecked(QualifiedGroveDbOp::delete_op(
                primary.clone(),
                b"e1".to_vec(),
            ))],
            vec![
                put(&primary, b"e3", kind.entry(20)),
                put(&primary, b"e4", kind.entry(25)),
            ],
            vec![
                put(&primary, b"e3", kind.entry(20)),
                put(&below, b"k", under.clone()),
            ],
        ];
        for (number, ops) in cases.into_iter().enumerate() {
            let (db, layers) = grove_of_an_indexed_tree(kind);
            both_hold(
                &format!("{kind:?}, case {number}"),
                &db,
                ops,
                None,
                &layers,
                7,
            );
        }
    }
}

/// Whether a batch carries a Merk itself is asked of its operations
/// (`has_an_op_at_a_host_above`). The apply takes the removal of a tree
/// that is skipped out of them before the walk, since the tree is not
/// empty and stays; the estimate keeps it, and carries the Merk of the
/// tree into the removal. The estimate is then of more than is applied,
/// and holds.
#[test]
fn a_removal_that_the_apply_skips_is_estimated_as_one_that_is_made() {
    let tree = Element::empty_tree();
    let (mut shape, leaf) = chain(&tree, 2, 1, 3);
    let sub = child(&leaf, b"sub");
    shape.filled(sub.clone(), &tree, 3, 2);
    let layers = layers(&shape);
    let ops = || {
        vec![
            unchecked(QualifiedGroveDbOp::delete_tree_op(
                leaf.clone(),
                b"sub".to_vec(),
                TreeType::NormalTree,
                SubelementsDeletionBehavior::Skip,
            )),
            unchecked(QualifiedGroveDbOp::delete_op(sub.clone(), key(0))),
        ]
    };
    let db = shape.build();
    both_hold("a skipped removal", &db, ops(), None, &layers, 4);
    // The estimate has the level of the removal, which the apply leaves
    // out: more seeks than the delete inside the tree by itself.
    let with_the_removal = average_of(ops(), None, &layers).expect("the average case");
    let inside = unchecked(QualifiedGroveDbOp::delete_op(sub.clone(), key(0)));
    let by_itself = average_of(vec![inside], None, &layers).expect("the average case");
    assert!(with_the_removal.seek_count > by_itself.seek_count);
    // The tree is there after the batch.
    let tx = db.start_transaction();
    db.apply_batch(ops(), None, Some(&tx), &GROVE_V6)
        .unwrap()
        .expect("the batch");
    db.finalize(&tx, &GROVE_V6).unwrap().expect("the finalize");
    let refs: Vec<&[u8]> = sub.iter().map(Vec::as_slice).collect();
    db.get(refs.as_slice(), &key(1), Some(&tx), &GROVE_V6)
        .unwrap()
        .expect("an element of the tree that stays");
}

/// Which hosts a finalize rewrites: the host of each stop point, and of
/// each Merk that holds such a host, up to the root Merk, each once. Both
/// estimates of a finalize hold for stop points one above the other and
/// side by side. The loaded bytes of the average case are an estimate in
/// every shape (ES3), and are not held here.
#[test]
fn a_finalize_is_estimated_for_the_hosts_above_its_stop_points_each_once() {
    let tree = Element::empty_tree();
    let cases: [(&str, usize, u8, &[usize]); 5] = [
        ("one stop point three deep", 3, 2, &[3]),
        ("a Merk and the Merk above it", 3, 2, &[2, 3]),
        ("three Merks one above the other", 3, 2, &[1, 2, 3]),
        ("the top one alone", 3, 2, &[1]),
        ("five deep with trees beside", 5, 3, &[5, 2]),
    ];
    for (name, depth, siblings, written) in cases {
        let (shape, leaf) = chain(&tree, depth, siblings, 3);
        let layers = layers(&shape);
        let db = shape.build();
        let tx = db.start_transaction();
        let mut stopped_at: Vec<super::Path> =
            written.iter().map(|len| leaf[..*len].to_vec()).collect();
        // A tree beside the deepest, under the same host.
        let mut beside = leaf[..leaf.len() - 1].to_vec();
        beside.push(vec![b's', 0]);
        stopped_at.push(beside);
        let ops = stopped_at
            .iter()
            .map(|at| put(at, &key(200), item()))
            .collect();
        db.apply_batch(ops, None, Some(&tx), &GROVE_V6)
            .unwrap()
            .expect("the batch");
        let finalized = db.finalize(&tx, &GROVE_V6);
        finalized.value.expect("the finalize");
        let charged = finalized.cost;
        let stop_points: Vec<KeyInfoPath> = stopped_at.iter().map(|at| known(at)).collect();
        let average =
            GroveDb::average_case_finalize(&stop_points, &HashSet::new(), &layers, &GROVE_V6)
                .cost_as_result()
                .expect("the average case of the finalize");
        let counts: HashMap<KeyInfoPath, WorstCaseLayerInformation> = layers
            .keys()
            .map(|at| {
                let count = WorstCaseLayerInformation::MaxElementsNumber(u32::from(siblings) + 2);
                (at.clone(), count)
            })
            .collect();
        let worst =
            GroveDb::worst_case_finalize(&stop_points, &counts, MERK_BIGGEST_VALUE_SIZE, &GROVE_V6)
                .cost_as_result()
                .expect("the worst case of the finalize");
        let case = format!("{name}: applied {charged:?}, average {average:?}, worst {worst:?}");
        let short: Vec<&str> = short_in(&average, &charged)
            .into_iter()
            .filter(|figure| *figure != "loaded bytes")
            .collect();
        assert!(short.is_empty(), "{case}");
        assert!(short_in(&worst, &charged).is_empty(), "{case}");
        assert_eq!(charged.storage_cost.added_bytes, 0, "{case}");
    }
}

/// FINDING, of the loaded bytes alone. Which element is read before a
/// write, where the write may displace a tree that holds elements with
/// referrers.
///
/// A put that says the element it displaces may keep referrers, over a
/// tree that holds elements, has the whole tree read for them before the
/// walk (`expand_backward_references_ops`, `removes_a_populated_merk`,
/// `backward_reference_participants`). What that reads grows with what
/// the tree holds. The estimate has the upkeep of one displaced element
/// and nothing of the tree: over a tree of three items the batch loads
/// more bytes than the average case has. In the form that says the
/// element keeps none, the tree is not read, and the estimate holds.
///
/// The right answer is the one of the removal of a tree: a count of what
/// the tree holds from the caller, or a statement that the estimate is of
/// a put over no tree.
#[test]
fn a_put_over_a_tree_that_may_hold_referrers_reads_the_tree_and_the_estimate_does_not() {
    let tree = Element::empty_tree();
    let (mut shape, leaf) = chain(&tree, 2, 1, 0);
    shape.filled(child(&leaf, b"sub"), &tree, 3, 2);
    let layers = layers(&shape);
    let over = QualifiedGroveDbOp::insert_or_replace_op(leaf, b"sub".to_vec(), item());
    let db = shape.build();
    let charged = applied(&db, vec![over.clone()], None);
    let average = average_of(vec![over.clone()], None, &layers).expect("the average case");
    assert_eq!(
        short_in(&average, &charged),
        ["loaded bytes"],
        "applied {charged:?}, average {average:?}"
    );
    let db = shape.build();
    let unread = applied(&db, vec![unchecked(over.clone())], None);
    assert!(unread.storage_loaded_bytes < charged.storage_loaded_bytes);
    let average = average_of(vec![unchecked(over)], None, &layers).expect("the average case");
    assert!(
        short_in(&average, &unread).is_empty(),
        "{unread:?} {average:?}"
    );
}

/// When an estimate is refused. A batch that the apply refuses for what
/// its operations are, with no look at the grove, is estimated all the
/// same: an estimate does not ask whether its batch can be applied.
///
/// Two such batches: the removal of a tree that leaves its data in place
/// (`DropFlat`) in the form that says the tree may hold elements with
/// referrers, which the apply refuses before it reads anything; and a
/// tree that keeps its data flat put and appended to in one batch, which
/// the apply refuses as two operations at odds. Not a finding of a cost:
/// nothing is charged that an estimate is under. It is held so that the
/// difference is known.
#[test]
fn a_batch_that_the_apply_refuses_for_its_operations_alone_is_estimated() {
    let tree = Element::empty_tree();
    let (mut shape, leaf) = chain(&tree, 2, 1, 0);
    shape.tree(child(&leaf, b"sub"), &tree);
    let layers = layers(&shape);
    let flat_drop = QualifiedGroveDbOp::delete_tree_op(
        leaf,
        b"sub".to_vec(),
        TreeType::NormalTree,
        SubelementsDeletionBehavior::DropFlat,
    );
    let db = shape.build();
    let tx = db.start_transaction();
    let refused = db
        .apply_batch(vec![flat_drop.clone()], None, Some(&tx), &GROVE_V6)
        .unwrap()
        .expect_err("a flat drop that may hold referrers");
    assert!(matches!(refused, Error::NotSupported(_)), "{refused:?}");
    average_of(vec![flat_drop], None, &layers).expect("the average case");

    let (db, mut layers) = grove_of_flat_trees();
    let at: &[&[u8]] = &[b"f", b"a"];
    let (key, mmr) = flat_trees()
        .into_iter()
        .find(|(key, _)| *key == b"mmr")
        .expect("an MMR");
    let mut tree_path = path(at);
    tree_path.push(key.to_vec());
    layers.insert(
        known(&tree_path),
        EstimatedLayerInformation {
            tree_type: tree_type_of(&mmr),
            estimated_layer_count: ApproximateElements(1),
            estimated_layer_sizes: AllItems(8, 64, None),
        },
    );
    let ops = || vec![put(&path(at), key, mmr.clone()), append(at, key, 1)];
    let tx = db.start_transaction();
    let refused = db
        .apply_batch(ops(), None, Some(&tx), &GROVE_V6)
        .unwrap()
        .expect_err("a flat tree put and appended to in one batch");
    assert!(
        matches!(refused, Error::InvalidBatchOperation(_)),
        "{refused:?}"
    );
    average_of(ops(), None, &layers).expect("the average case");
    worst_of(ops(), None, &layers, 9).expect("the worst case");
}
