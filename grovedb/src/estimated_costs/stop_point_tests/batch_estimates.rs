//! The estimate of a batch on a grove version whose writes stop
//! (`docs/lignindb/cost-model.md`, section 16.9, items 7 and 10), against
//! the batch as GroveDB applies it and against the estimates of a write.

use std::collections::HashMap;

use grovedb_costs::{storage_cost::removal::StorageRemovedBytes::NoStorageRemoval, OperationCost};
use grovedb_merk::{
    estimated_costs::{
        average_case_costs::EstimatedLayerInformation, worst_case_costs::WorstCaseLayerInformation,
    },
    tree_type::TreeType,
};
use grovedb_version::version::{v5::GROVE_V5, v6::GROVE_V6, GroveVersion};

use super::{
    chain, child, element,
    estimates::{known, layers, worst_layers, write_estimates},
    grove::Change,
    key, put, tree_type_of, trees, Shape, Write,
};
use crate::{
    batch::{
        estimated_costs::EstimatedCostsType::{AverageCaseCostsType, WorstCaseCostsType},
        KeyInfoPath, QualifiedGroveDbOp,
    },
    tests::TempGroveDb,
    Element, Error, GroveDb,
};

/// The operations of a batch that makes `writes`. None says that the
/// element it displaces may keep referrers, so none is estimated with the
/// work of their upkeep.
fn batch_of(writes: &[Write]) -> Vec<QualifiedGroveDbOp> {
    let mut ops = Vec::new();
    for write in writes {
        for (key, change) in &write.changes {
            let op = match change {
                Change::Put(element) => QualifiedGroveDbOp::insert_or_replace_op(
                    write.path.clone(),
                    key.clone(),
                    element.clone(),
                ),
                Change::Delete => QualifiedGroveDbOp::delete_op(write.path.clone(), key.clone()),
                Change::DeleteOwnedBy(_) => panic!("a batch of these tests removes for nobody"),
            };
            ops.push(op.dont_check_for_backwards_references());
        }
    }
    ops
}

/// The average case of the batch of `ops`, given `layers`.
fn average_of(
    ops: Vec<QualifiedGroveDbOp>,
    layers: HashMap<KeyInfoPath, EstimatedLayerInformation>,
    version: &GroveVersion,
) -> Result<OperationCost, Error> {
    GroveDb::estimated_case_operations_for_batch(
        AverageCaseCostsType(layers),
        ops,
        None,
        |_cost, _old_flags, _new_flags| Ok(false),
        |_flags, _removed_key_bytes, _removed_value_bytes| Ok((NoStorageRemoval, NoStorageRemoval)),
        version,
    )
    .cost_as_result()
}

/// The worst case of the batch of `ops`, given `layers`.
fn worst_of(
    ops: Vec<QualifiedGroveDbOp>,
    layers: HashMap<KeyInfoPath, WorstCaseLayerInformation>,
    version: &GroveVersion,
) -> Result<OperationCost, Error> {
    GroveDb::estimated_case_operations_for_batch(
        WorstCaseCostsType(layers),
        ops,
        None,
        |_cost, _old_flags, _new_flags| Ok(false),
        |_flags, _removed_key_bytes, _removed_value_bytes| Ok((NoStorageRemoval, NoStorageRemoval)),
        version,
    )
    .cost_as_result()
}

/// What the batch of `ops` is charged on the grove of `db`, in a
/// transaction of its own.
fn applied(
    db: &TempGroveDb,
    ops: Vec<QualifiedGroveDbOp>,
    version: &GroveVersion,
) -> OperationCost {
    let tx = db.start_transaction();
    let applied = db.apply_batch(ops, None, Some(&tx), version);
    applied.value.expect("the batch is applied");
    applied.cost
}

#[test]
fn es2_the_estimate_of_a_batch_is_that_of_the_write_of_its_own_level() {
    let mut compared = 0;
    for tree in trees() {
        let tree_type = tree_type_of(&tree);
        for depth in [1, 3] {
            for elements in [0u8, 1, 7, 30] {
                let (shape, leaf) = chain(&tree, depth, 1, elements);
                let added = element(tree_type, 3);
                let write = put(&leaf, key(200), added.clone());
                let (average_of_the_write, _) = write_estimates(
                    &leaf,
                    tree_type,
                    elements,
                    &element(tree_type, 2),
                    &added,
                    &GROVE_V6,
                );
                let average = average_of(batch_of(&[write.clone()]), layers(&shape), &GROVE_V6)
                    .expect("the batch is estimated");
                let case = format!("{tree_type}, {depth} deep, {elements} elements");
                // The open of the Merk, the insert and the nodes on the way
                // to the root of the Merk: nothing of a level above it.
                assert_eq!(average, average_of_the_write, "{case}");

                let db = shape.build();
                let charged = applied(&db, batch_of(&[write]), &GROVE_V6);
                assert!(
                    average.worse_or_eq_than(&charged),
                    "{case}: applied {charged:?}, average {average:?}"
                );
                compared += 1;
            }
        }
    }
    assert_eq!(compared, 12 * 2 * 4);
}

#[test]
fn es2_the_estimate_of_a_batch_has_no_level_above_its_stop_points() {
    let tree = Element::empty_tree();
    let estimate_at = |depth: usize, version: &GroveVersion| {
        let (shape, leaf) = chain(&tree, depth, 0, 9);
        let write = put(&leaf, key(200), element(TreeType::NormalTree, 3));
        average_of(batch_of(&[write]), layers(&shape), version).expect("the batch is estimated")
    };
    // Eight levels deeper the estimate is what it is one level deep: eight
    // segments of two bytes take a block of the prefix as one does.
    assert_eq!(estimate_at(8, &GROVE_V6), estimate_at(1, &GROVE_V6));
    // On grove version 5 every level is a level more.
    let carried: Vec<OperationCost> = (1..=8).map(|depth| estimate_at(depth, &GROVE_V5)).collect();
    for levels in carried.windows(2) {
        assert!(levels[1].seek_count > levels[0].seek_count);
        assert!(levels[1].hash_node_calls > levels[0].hash_node_calls);
        assert!(levels[1].storage_cost.replaced_bytes > levels[0].storage_cost.replaced_bytes);
    }
    // The root Merk is no level of a batch that stops below it: the seek of
    // the put of its root key record is of a batch that writes it.
    let below = estimate_at(1, &GROVE_V6);
    let shape = Shape::default();
    let at_the_root = put(&[], key(200), element(TreeType::NormalTree, 3));
    let root = average_of(batch_of(&[at_the_root.clone()]), layers(&shape), &GROVE_V6)
        .expect("the batch is estimated");
    let (root_write, _) = write_estimates(
        &[],
        TreeType::NormalTree,
        0,
        &element(TreeType::NormalTree, 2),
        &element(TreeType::NormalTree, 3),
        &GROVE_V6,
    );
    assert_eq!(root, root_write);
    assert!(below.seek_count > 0);
}

#[test]
fn es2_an_estimate_that_stops_is_given_the_layer_of_every_subtree_above_its_writes() {
    let tree = Element::empty_tree();
    let (shape, leaf) = chain(&tree, 3, 0, 4);
    let write = put(&leaf, key(200), element(TreeType::NormalTree, 3));
    for missing in 1..leaf.len() {
        let mut given = layers(&shape);
        given
            .remove(&known(&leaf[..missing]))
            .expect("a layer of the shape");
        let refused = GroveDb::estimated_case_operations_for_batch(
            AverageCaseCostsType(given),
            batch_of(&[write.clone()]),
            None,
            |_cost, _old_flags, _new_flags| Ok(false),
            |_flags, _key_bytes, _value_bytes| Ok((NoStorageRemoval, NoStorageRemoval)),
            &GROVE_V6,
        );
        assert!(
            matches!(
                refused.value,
                Err(Error::PathNotFoundInCacheForEstimatedCosts(_))
            ),
            "with no layer {missing} deep: {:?}",
            refused.value
        );
    }
    // The root Merk is a plain tree whatever a layer says, and a batch that
    // writes nothing in it is estimated with no layer of it.
    let mut given = layers(&shape);
    given
        .remove(&known(&[]))
        .expect("the layer of the root Merk");
    average_of(batch_of(&[write]), given, &GROVE_V6).expect("the batch is estimated");
}

#[test]
fn es2_a_batch_that_puts_a_tree_and_fills_it_is_estimated_at_both_levels() {
    let tree = Element::empty_tree();
    let (mut shape, leaf) = chain(&tree, 2, 0, 4);
    let made = child(&leaf, b"made");
    let ops = || {
        batch_of(&[
            put(&leaf, b"made".to_vec(), Element::empty_tree()),
            put(&made, key(1), element(TreeType::NormalTree, 2)),
        ])
    };
    let db = shape.build();
    let charged = applied(&db, ops(), &GROVE_V6);
    // The layers as the batch leaves them: the tree it puts is one of them.
    shape.filled(made.clone(), &tree, 1, 2);
    let stopped = average_of(ops(), layers(&shape), &GROVE_V6).expect("the batch is estimated");
    let carried = average_of(ops(), layers(&shape), &GROVE_V5).expect("the batch is estimated");
    assert!(
        stopped.worse_or_eq_than(&charged),
        "applied {charged:?}, average {stopped:?}"
    );
    // The batch carries the tree it puts into its element itself, and
    // stops at the Merk that holds the element: two levels, where grove
    // version 5 has the two above them as well.
    assert!(carried.seek_count > stopped.seek_count);
    assert!(carried.hash_node_calls > stopped.hash_node_calls);
    let alone = average_of(
        batch_of(&[put(&leaf, b"made".to_vec(), Element::empty_tree())]),
        layers(&shape),
        &GROVE_V6,
    )
    .expect("the batch is estimated");
    assert!(
        stopped.seek_count > alone.seek_count,
        "stopped {stopped:?}, alone {alone:?}, carried {carried:?}, applied {charged:?}"
    );
    let _ = worst_layers(&shape);
    let _ = worst_of;
}
