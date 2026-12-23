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
use grovedb_version::{
    error::GroveVersionError,
    version::{v4::GROVE_V4, v5::GROVE_V5, v6::GROVE_V6, GroveVersion},
};

use super::{
    chain, child, element,
    estimates::{known, layers, sum_trees_of_any, worst_layers, write_estimates},
    grove::Change,
    key, path, put, tree_type_of, trees, Shape, Write,
};
use crate::{
    batch::{
        estimated_costs::EstimatedCostsType::{
            AverageCaseCostsType, WorstCaseCostsType, WorstCaseCostsTypeWithTreeTypes,
        },
        KeyInfoPath, QualifiedGroveDbOp,
    },
    tests::{
        stop_point_batch_tree_kinds_tests::{append, flat_trees, Indexed, INDEXED},
        TempGroveDb,
    },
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

/// The worst case of the batch of `ops`, told the tree type of each Merk:
/// those of `layers`, each with `elements` elements at the most.
fn worst_with_tree_types_of(
    ops: Vec<QualifiedGroveDbOp>,
    layers: &HashMap<KeyInfoPath, EstimatedLayerInformation>,
    elements: u32,
    version: &GroveVersion,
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

/// Holds that `refused` is the refusal of a version that `method` does not
/// know, and of no other: a refusal that is taken for any version error
/// would pass where another function refused first.
fn refused_by(method: &str, refused: Error) {
    match &refused {
        Error::VersionError(GroveVersionError::UnknownVersionMismatch {
            method: named, ..
        }) => {
            assert_eq!(named, method, "{refused:?}")
        }
        _ => panic!("{refused:?}, where {method} refuses a version it does not know"),
    }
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
                let average = average_of(
                    batch_of(std::slice::from_ref(&write)),
                    layers(&shape),
                    &GROVE_V6,
                )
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
    // Eight levels deep the estimate is what it is one level deep: eight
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
    let root = average_of(
        batch_of(std::slice::from_ref(&at_the_root)),
        layers(&shape),
        &GROVE_V6,
    )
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
            batch_of(std::slice::from_ref(&write)),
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
}

/// The trees beside which a tree that keeps its data flat stands in the
/// groves of these tests: plain ones, so that a node above the tree is one a
/// layer has a word for.
const BESIDE: [&[u8]; 5] = [b"a", b"c", b"g", b"x", b"z"];

/// A grove with the tree `tree` under `key` in the root Merk and under a
/// tree `f`, in each beside plain trees, and the layers of its Merks.
fn grove_of_a_flat_tree(
    key: &[u8],
    tree: &Element,
) -> (TempGroveDb, HashMap<KeyInfoPath, EstimatedLayerInformation>) {
    use grovedb_merk::estimated_costs::average_case_costs::{
        EstimatedLayerCount::{ApproximateElements, EstimatedLevel},
        EstimatedLayerSizes::{AllItems, AllSubtrees},
        EstimatedSumTrees::NoSumTrees,
    };
    let db = crate::tests::make_empty_grovedb();
    let insert = |at: &[&[u8]], key: &[u8], element: Element| {
        db.insert(at, key, element, None, None, &GROVE_V5)
            .unwrap()
            .expect("a tree of the grove");
    };
    insert(&[], b"f", Element::empty_tree());
    for at in [&[][..], &[b"f".as_slice()][..]] {
        for beside in BESIDE {
            insert(at, beside, Element::empty_tree());
        }
        insert(at, key, tree.clone());
    }
    let mut layers = HashMap::new();
    for at in [path(&[]), path(&[b"f"])] {
        layers.insert(
            known(&at),
            EstimatedLayerInformation {
                tree_type: TreeType::NormalTree,
                // Seven elements are four levels at the most, where their
                // count alone says three.
                estimated_layer_count: EstimatedLevel(4, false),
                // Every key at the length of the longest, which is the
                // key of the tree.
                estimated_layer_sizes: AllSubtrees(key.len() as u8, NoSumTrees, None),
            },
        );
    }
    for at in [path(&[key]), path(&[b"f", key])] {
        layers.insert(
            known(&at),
            EstimatedLayerInformation {
                tree_type: tree_type_of(tree),
                estimated_layer_count: ApproximateElements(1),
                estimated_layer_sizes: AllItems(8, 64, None),
            },
        );
    }
    (db, layers)
}

/// How many internal nodes the push of the leaf after `leaves` writes, and
/// how many peaks the MMR has then.
fn merges_and_peaks(leaves: u64) -> (u32, u32) {
    (leaves.trailing_ones(), (leaves + 1).count_ones())
}

#[test]
fn es2_an_append_that_stops_and_the_finalize_after_it_are_each_estimated_by_itself() {
    let mut compared = 0;
    for (key, tree) in flat_trees() {
        let (db, layers) = grove_of_a_flat_tree(key, &tree);
        let worst_layers: HashMap<KeyInfoPath, WorstCaseLayerInformation> = layers
            .keys()
            .map(|at| (at.clone(), WorstCaseLayerInformation::MaxElementsNumber(7)))
            .collect();
        // A dense tree of three levels holds seven values.
        let appends: u64 = if key == b"dense" { 7 } else { 40 };
        let mut estimates_of_the_kind = Vec::new();
        for at in [&[][..], &[b"f".as_slice()][..]] {
            let tx = db.start_transaction();
            let mut tree_path = path(at);
            tree_path.push(key.to_vec());
            let mut short_of_an_append = Vec::new();
            for position in 0..appends {
                let ops = || vec![append(at, key, position as u8 + 1)];
                let average =
                    average_of(ops(), layers.clone(), &GROVE_V6).expect("the append is estimated");
                let worst = worst_with_tree_types_of(ops(), &layers, 7, &GROVE_V6)
                    .expect("the append is estimated");
                // Told no tree type, the worst case carries to the root of
                // the grove, with the element of the tree: a bound for the
                // append all the same.
                let carried_to_the_root = worst_of(ops(), worst_layers.clone(), &GROVE_V6)
                    .expect("the append is estimated");
                let written = db.apply_batch(ops(), None, Some(&tx), &GROVE_V6);
                written.value.expect("the append");
                let charged = written.cost;
                let case = format!(
                    "{} under {at:?}, append {position}: charged {charged:?}, average \
                     {average:?}, worst {worst:?}",
                    String::from_utf8_lossy(key)
                );
                // The write by itself: the append's own work, and nothing
                // of the element of its tree.
                assert!(worst.worse_or_eq_than(&charged), "{case}");
                assert!(
                    carried_to_the_root.worse_or_eq_than(&charged),
                    "{case}: told no tree type {carried_to_the_root:?}"
                );
                if !average.worse_or_eq_than(&charged) {
                    short_of_an_append.push(position);
                }
                match key {
                    // The models of these are of every position.
                    b"bulk" => assert_eq!(average, charged, "{case}"),
                    b"dense" | b"commitments" | b"documents" => {
                        assert!(average.worse_or_eq_than(&charged), "{case}");
                        assert_eq!(average.seek_count, charged.seek_count, "{case}");
                        assert_eq!(
                            average.storage_loaded_bytes, charged.storage_loaded_bytes,
                            "{case}"
                        );
                    }
                    // The average case of an MMR is of a push that merges
                    // once into an MMR of two peaks: it holds for one that
                    // does no more. That it is short of some push that
                    // does more is held where the kinds are told apart,
                    // after the appends of each.
                    _ => {
                        let (merges, peaks) = merges_and_peaks(position);
                        if merges <= 1 && peaks <= 2 {
                            assert!(average.worse_or_eq_than(&charged), "{case}");
                        }
                    }
                }
                if position == 0 {
                    estimates_of_the_kind.push((average.clone(), worst.clone()));
                }
                if position == 0 && key == b"mmr" {
                    // A leaf of nine bytes into an empty MMR adds 88 bytes:
                    // its 37 and nine, and 42 for the key it is put under
                    // with the lengths. The model of grove versions 4 and 5
                    // has the 46 and an internal node of 33 at the length
                    // of its value alone, 79, and nothing for a key.
                    assert_eq!(charged.storage_cost.added_bytes, 88, "{case}");
                    let before = average_of(ops(), layers.clone(), &GROVE_V5)
                        .expect("the append is estimated");
                    assert_eq!(before.storage_cost.added_bytes, 37 + 9 + 33, "{case}");
                    assert!(average.storage_cost.added_bytes >= 88, "{case}");
                }

                // The finalize by itself: the element of the tree, and the
                // nodes above it.
                let finalized = db.finalize(&tx, &GROVE_V6);
                finalized.value.expect("the finalize");
                let carried = finalized.cost;
                // The worst case that is told no tree type is a bound for
                // the append and the finalize after it together.
                let together = charged.clone() + carried.clone();
                assert!(
                    carried_to_the_root.worse_or_eq_than(&together),
                    "{case}: with its finalize {together:?}, told no tree type \
                     {carried_to_the_root:?}"
                );
                let average = GroveDb::average_case_finalize(
                    &[known(&tree_path)],
                    &std::collections::HashSet::new(),
                    &layers,
                    &GROVE_V6,
                )
                .cost_as_result()
                .expect("the finalize is estimated");
                let worst = GroveDb::worst_case_finalize(
                    &[known(&tree_path)],
                    &worst_layers,
                    grovedb_merk::estimated_costs::worst_case_costs::MERK_BIGGEST_VALUE_SIZE,
                    &GROVE_V6,
                )
                .cost_as_result()
                .expect("the finalize is estimated");
                let case = format!(
                    "{} under {at:?}, the finalize after append {position}: charged \
                     {carried:?}, average {average:?}, worst {worst:?}",
                    String::from_utf8_lossy(key)
                );
                assert!(average.worse_or_eq_than(&carried), "{case}");
                assert!(worst.worse_or_eq_than(&carried), "{case}");
                assert_eq!(carried.storage_cost.added_bytes, 0, "{case}");
                compared += 1;
            }
            assert_eq!(key == b"mmr", !short_of_an_append.is_empty());
        }
        // The estimate of an append has no level of a Merk: it is the same
        // in the root Merk and a level below it, where the prefix of a path
        // of one segment more takes no block more.
        assert_eq!(estimates_of_the_kind[0], estimates_of_the_kind[1]);
    }
    assert_eq!(compared, 2 * (4 * 40 + 7));
}

#[test]
fn es3_a_finalize_in_the_root_merk_puts_its_root_key_record_below_the_root() {
    let hosted: Vec<Vec<u8>> = (0..6).map(key).collect();
    let mut at_the_root = 0;
    let mut below_it = 0;
    for under in [super::Path::new(), path(&[b"f"])] {
        for marked in &hosted {
            let mut shape = Shape::default();
            if !under.is_empty() {
                shape.tree(under.clone(), &Element::empty_tree());
            }
            for name in &hosted {
                shape.filled(child(&under, name), &Element::empty_tree(), 1, 1);
            }
            let leaf = child(&under, marked);
            let write = put(&leaf, key(200), element(TreeType::NormalTree, 2));
            let db = shape.build();
            let tx = db.start_transaction();
            let mut grove = super::grove::Grove::new(&db, &tx, &GROVE_V6);
            grove.write(&write.path, &write.changes);
            let applied = grove.finalize();
            let found = shape.after(&[write]);
            let average = GroveDb::average_case_finalize(
                &[known(&leaf)],
                &std::collections::HashSet::new(),
                &layers(&found),
                &GROVE_V6,
            )
            .cost_as_result()
            .expect("the finalize is estimated");
            let worst = GroveDb::worst_case_finalize(
                &[known(&leaf)],
                &worst_layers(&found),
                grovedb_merk::estimated_costs::worst_case_costs::MERK_BIGGEST_VALUE_SIZE,
                &GROVE_V6,
            )
            .cost_as_result()
            .expect("the finalize is estimated");
            let case = format!(
                "under {under:?}, marked {marked:?}: applied {applied:?}, average {average:?}"
            );
            // The bytes a finalize loads are an estimate in every shape
            // (ES3): a node is sized with one link and loaded with those to
            // its children.
            assert!(average.seek_count >= applied.seek_count, "{case}");
            assert!(
                average.storage_cost.replaced_bytes >= applied.storage_cost.replaced_bytes,
                "{case}"
            );
            assert!(average.hash_node_calls >= applied.hash_node_calls, "{case}");
            assert!(worst.worse_or_eq_than(&applied), "{case}");
            // A Merk of six elements has three levels. Its root is opened
            // and put: the root Merk reads its root key record for that,
            // and a Merk below it does not.
            let open_and_put = if under.is_empty() { 3 } else { 3 + 2 };
            if applied.seek_count == open_and_put {
                at_the_root += 1;
            } else {
                below_it += 1;
            }
            // The estimate takes the marked element to be at the last
            // level: the fetches and the puts of two levels below the
            // root, the read of the element by its key, and in the root
            // Merk the put of its root key record, which the node at the
            // root being written again brings.
            let estimated = open_and_put + 2 * 2 + 1 + u32::from(under.is_empty());
            assert_eq!(average.seek_count, estimated, "{case}");
            assert!(applied.seek_count <= estimated, "{case}");
        }
    }
    // One of six is the root of its Merk, in the root Merk and below it.
    assert_eq!((at_the_root, below_it), (2, 10));

    // The worst case: a root Merk of two levels against one of one level
    // has the nodes of a level more, as Merk counts them, and one seek
    // beyond those, which is the put of the root key record.
    let biggest_element = grovedb_merk::estimated_costs::worst_case_costs::MERK_BIGGEST_VALUE_SIZE;
    let stop_point = known(&path(&[b"t"]));
    let (in_grovedb, in_merk): (Vec<u32>, Vec<u32>) = [1u32, 2]
        .into_iter()
        .map(|levels| {
            let layer = WorstCaseLayerInformation::NumberOfLevels(levels);
            let worst = GroveDb::worst_case_finalize(
                std::slice::from_ref(&stop_point),
                &HashMap::from([(known(&[]), layer.clone())]),
                biggest_element,
                &GROVE_V6,
            )
            .cost_as_result()
            .expect("the finalize is estimated");
            let mut merk = OperationCost::default();
            grovedb_merk::estimated_costs::worst_case_costs::add_worst_case_merk_finalize(
                &mut merk,
                &layer,
                1,
                biggest_element + crate::estimated_costs::MOST_BYTES_OF_A_COST_OVER_ITS_ELEMENT,
                &GROVE_V6,
            )
            .expect("the nodes of the finalize are estimated");
            (worst.seek_count, merk.seek_count)
        })
        .unzip();
    assert_eq!(in_grovedb[1] - in_grovedb[0], in_merk[1] - in_merk[0] + 1);
}

/// A grove with an indexed tree of `kind` under a tree `x`, beside plain
/// trees, with two entries and an entry `tree` that is a tree; and the
/// layers of its Merks.
fn grove_of_an_indexed_tree(
    kind: Indexed,
) -> (TempGroveDb, HashMap<KeyInfoPath, EstimatedLayerInformation>) {
    use grovedb_merk::estimated_costs::average_case_costs::{
        EstimatedLayerCount::{ApproximateElements, EstimatedLevel},
        EstimatedLayerSizes::{AllItems, AllSubtrees, Mix},
        EstimatedSumTrees::NoSumTrees,
    };
    let db = crate::tests::make_empty_grovedb();
    let insert = |at: &[&[u8]], key: &[u8], element: Element| {
        db.insert(at, key, element, None, None, &GROVE_V5)
            .unwrap()
            .expect("a tree of the grove");
    };
    insert(&[], b"x", Element::empty_tree());
    for beside in BESIDE {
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
            // Six trees are three levels.
            estimated_layer_count: EstimatedLevel(3, false),
            // Every key at the length of the longest, the indexed tree's.
            estimated_layer_sizes: AllSubtrees(kind.key().len() as u8, NoSumTrees, None),
        },
    );
    layers.insert(
        known(&primary),
        EstimatedLayerInformation {
            tree_type: tree_type_of(&kind.empty()),
            // Three entries, and those the tests add: three levels.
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

#[test]
fn es2_a_write_under_an_indexed_tree_and_the_finalize_after_it_are_each_estimated_by_itself() {
    use grovedb_merk::estimated_costs::average_case_costs::EstimatedLayerCount::EstimatedLevel;
    let mut compared = 0;
    for kind in INDEXED {
        let (db, layers) = grove_of_an_indexed_tree(kind);
        let primary = path(&[b"x", kind.key()]);
        let (_, under) = kind.tree_entry();
        let put_at = |at: &[Vec<u8>], key: &[u8], element: Element| {
            vec![
                QualifiedGroveDbOp::insert_or_replace_op(at.to_vec(), key.to_vec(), element)
                    .dont_check_for_backwards_references(),
            ]
        };
        let below = child(&primary, b"tree");
        let cases = [
            ("a new entry", put_at(&primary, b"e3", kind.entry(20))),
            // In each axis a row goes and a row comes.
            (
                "an entry whose rows move",
                put_at(&primary, b"e2", kind.entry(50)),
            ),
            // It is carried into the entry, and the rows of the entry
            // follow.
            (
                "a write below an entry",
                put_at(&below, b"k", under.clone()),
            ),
            // A row is keyed by the key of its entry and names it.
            (
                "an entry under a longer key than the layer gives",
                put_at(&primary, &[7; 80], kind.entry(20)),
            ),
        ];
        let tx = db.start_transaction();
        for (name, ops) in cases {
            let average =
                average_of(ops.clone(), layers.clone(), &GROVE_V6).expect("the batch is estimated");
            let written = db.apply_batch(ops.clone(), None, Some(&tx), &GROVE_V6);
            written.value.expect("the batch");
            let charged = written.cost;
            let case = format!(
                "{}, {name}: charged {charged:?}, average {average:?}",
                String::from_utf8_lossy(kind.key())
            );
            // The write by itself: every level up to the primary, with the
            // rows, and nothing above the primary.
            assert!(average.worse_or_eq_than(&charged), "{case}");
            // The worst case that is told the tree types has the rows too:
            // for each touched entry two walks of the primary, and in
            // every axis the tree can have the open of the secondary, the
            // row that goes and the row that comes.
            let worst = worst_with_tree_types_of(ops.clone(), &layers, 7, &GROVE_V6)
                .expect("the batch is estimated");
            assert!(worst.worse_or_eq_than(&charged), "{case}: worst {worst:?}");
            assert!(worst.worse_or_eq_than(&average), "{case}: worst {worst:?}");
            // In each case one entry of the primary is touched, by the
            // write itself or by what is carried into it: the worst case
            // has its rows.
            let rows = GroveDb::worst_case_indexed_secondary_mirror(
                &known(&primary),
                tree_type_of(&kind.empty()),
                &WorstCaseLayerInformation::MaxElementsNumber(7),
                &GROVE_V6,
            )
            .cost_as_result()
            .expect("the rows are estimated");
            assert!(worst.worse_or_eq_than(&rows), "{case}: rows {rows:?}");
            if name == "a new entry" {
                // Against the same batch with the primary declared as the
                // tree of its kind with no secondaries, the worst case has
                // the rows of the one entry and its two reads, each a walk
                // of the four levels seven elements can have: eight seeks.
                let mut with_no_secondaries = layers.clone();
                let primary_layer = with_no_secondaries
                    .get_mut(&known(&primary))
                    .expect("the layer of the primary");
                assert!(primary_layer.tree_type.is_indexed_primary());
                primary_layer.tree_type = TreeType::NormalTree;
                let plain =
                    worst_with_tree_types_of(ops.clone(), &with_no_secondaries, 7, &GROVE_V6)
                        .expect("the batch is estimated");
                assert_eq!(
                    worst.seek_count,
                    plain.seek_count + rows.seek_count + 2 * 4,
                    "{case}"
                );
            }
            // Told no tree type it has no row: it is short of the bytes
            // the rows add, where the batch adds an entry.
            let no_rows: HashMap<KeyInfoPath, WorstCaseLayerInformation> = layers
                .keys()
                .map(|at| (at.clone(), WorstCaseLayerInformation::MaxElementsNumber(7)))
                .collect();
            let no_rows =
                worst_of(ops.clone(), no_rows, &GROVE_V6).expect("the batch is estimated");
            assert!(
                worst.storage_cost.added_bytes > no_rows.storage_cost.added_bytes,
                "{case}"
            );
            let mut far_above = layers.clone();
            for at in [known(&[]), known(&path(&[b"x"]))] {
                let layer = far_above.get_mut(&at).expect("a layer above the primary");
                layer.estimated_layer_count = EstimatedLevel(30, false);
            }
            assert_eq!(
                average_of(ops.clone(), far_above, &GROVE_V6).expect("the batch is estimated"),
                average,
                "{case}"
            );
            // So it is in the worst case that is told the tree types: the
            // Merks above the primary are given 30 levels, and it is what
            // it was.
            let mut far_above = typed(&layers, 7);
            for at in [known(&[]), known(&path(&[b"x"]))] {
                let layer = far_above.get_mut(&at).expect("a layer above the primary");
                layer.1 = WorstCaseLayerInformation::NumberOfLevels(30);
            }
            assert_eq!(
                worst_of_typed(ops.clone(), far_above, &GROVE_V6).expect("the batch is estimated"),
                worst,
                "{case}"
            );
            if name.starts_with("an entry under a longer key") {
                // By the keys of the layer alone, as on the grove versions
                // before, the rows are estimated shorter than they are
                // written.
                let mut by_the_layer_alone = GROVE_V6.clone();
                by_the_layer_alone
                    .grovedb_versions
                    .apply_batch
                    .indexed_mirror_row_key = 0;
                let short = average_of(ops.clone(), layers.clone(), &by_the_layer_alone)
                    .expect("the batch is estimated");
                assert!(
                    short.storage_cost.added_bytes < charged.storage_cost.added_bytes,
                    "{case}: by the layer alone {short:?}"
                );
            }

            // The finalize by itself: the element of the indexed tree with
            // the roots its write left, and the nodes above it.
            let finalized = db.finalize(&tx, &GROVE_V6);
            finalized.value.expect("the finalize");
            let carried = finalized.cost;
            let average = GroveDb::average_case_finalize(
                &[known(&primary)],
                &std::collections::HashSet::new(),
                &layers,
                &GROVE_V6,
            )
            .cost_as_result()
            .expect("the finalize is estimated");
            let case = format!(
                "{}, the finalize after {name}: charged {carried:?}, average {average:?}",
                String::from_utf8_lossy(kind.key())
            );
            // The bytes a finalize loads are an estimate in every shape
            // (ES3).
            assert!(average.seek_count >= carried.seek_count, "{case}");
            assert!(
                average.storage_cost.replaced_bytes >= carried.storage_cost.replaced_bytes,
                "{case}"
            );
            assert!(average.hash_node_calls >= carried.hash_node_calls, "{case}");
            assert_eq!(carried.storage_cost.added_bytes, 0, "{case}");
            // The worst case of the finalize, told the count of each Merk
            // above the primary and the longest element a node has.
            let counts: HashMap<KeyInfoPath, WorstCaseLayerInformation> = layers
                .keys()
                .map(|at| (at.clone(), WorstCaseLayerInformation::MaxElementsNumber(7)))
                .collect();
            let worst = GroveDb::worst_case_finalize(
                &[known(&primary)],
                &counts,
                grovedb_merk::estimated_costs::worst_case_costs::MERK_BIGGEST_VALUE_SIZE,
                &GROVE_V6,
            )
            .cost_as_result()
            .expect("the finalize is estimated");
            let case = format!("{case}, worst {worst:?}");
            assert!(worst.worse_or_eq_than(&carried), "{case}");
            // A finalize adds no byte and removes none.
            assert_eq!(
                carried.storage_cost.removed_bytes.total_removed_bytes(),
                0,
                "{case}"
            );
            compared += 1;
        }
    }
    assert_eq!(compared, 5 * 4);
}

#[test]
fn es2_the_worst_case_of_a_batch_that_is_told_the_tree_types_is_that_of_the_write_of_its_own_level()
{
    let tree = Element::empty_tree();
    let added = element(TreeType::NormalTree, 3);
    let mut compared = 0;
    for depth in [1, 3, 8] {
        for elements in [0u8, 1, 7, 30] {
            let (shape, leaf) = chain(&tree, depth, 1, elements);
            let write = put(&leaf, key(200), added.clone());
            let ops = || batch_of(std::slice::from_ref(&write));
            let (_, worst_of_the_write) = write_estimates(
                &leaf,
                TreeType::NormalTree,
                elements,
                &element(TreeType::NormalTree, 2),
                &added,
                &GROVE_V6,
            );
            let layers = layers(&shape);
            let worst = worst_with_tree_types_of(ops(), &layers, u32::from(elements), &GROVE_V6)
                .expect("the batch is estimated");
            let case = format!("{depth} deep, {elements} elements");
            // The open of the Merk, the insert and the worst of its level,
            // as the grove version estimates a level: nothing of a level
            // above it.
            assert_eq!(worst, worst_of_the_write, "{case}");
            let db = shape.build();
            let charged = applied(&db, ops(), &GROVE_V6);
            assert!(
                worst.worse_or_eq_than(&charged),
                "{case}: applied {charged:?}, worst {worst:?}"
            );

            // Told no tree type, the worst case cannot tell where a batch
            // stops, and carries to the root of the grove on every grove
            // version: no less in any field, and more by the levels above.
            // Each Merk at the count it has, the Merks above the write
            // among them: this estimate rewrites a node in each.
            let carried =
                worst_of(ops(), worst_layers(&shape), &GROVE_V6).expect("the batch is estimated");
            assert!(carried.worse_or_eq_than(&worst), "{case}");
            assert!(carried.seek_count > worst.seek_count, "{case}");
            // It is a bound for the write that stops and the finalize after
            // it together: the levels it has above the write are those the
            // finalize rewrites.
            let with_its_finalize = {
                let tx = db.start_transaction();
                let written = db.apply_batch(ops(), None, Some(&tx), &GROVE_V6);
                written.value.expect("the batch is applied");
                let finalized = db.finalize(&tx, &GROVE_V6);
                finalized.value.expect("the finalize");
                written.cost + finalized.cost
            };
            assert!(
                carried.worse_or_eq_than(&with_its_finalize),
                "{case}: the write and its finalize {with_its_finalize:?}, told no tree type \
                 {carried:?}"
            );

            // A layer above the write says whether it is the primary of an
            // indexed tree: without one the estimate is refused.
            let mut with_a_gap = layers.clone();
            with_a_gap.remove(&known(&leaf[..leaf.len() - 1]));
            if leaf.len() > 1 {
                assert!(matches!(
                    worst_with_tree_types_of(ops(), &with_a_gap, 7, &GROVE_V6),
                    Err(Error::PathNotFoundInCacheForEstimatedCosts(_))
                ));
            }
            // A grove version whose writes carry to the root has no
            // estimate that stops.
            assert!(matches!(
                worst_with_tree_types_of(ops(), &layers, 7, &GROVE_V5),
                Err(Error::NotSupported(_))
            ));
            compared += 1;
        }
    }
    assert_eq!(compared, 12);
}

#[test]
fn es2_the_upkeep_of_backward_references_has_no_level_above_the_merks_it_writes() {
    let tree = Element::empty_tree();
    // A put that says the element it displaces may keep referrers: its
    // estimate has the upkeep of their references, in the average shape.
    let estimate_at = |depth: usize, version: &GroveVersion| {
        let (shape, leaf) = chain(&tree, depth, 0, 9);
        let op = QualifiedGroveDbOp::insert_or_replace_op(
            leaf,
            key(200),
            element(TreeType::NormalTree, 3),
        );
        average_of(vec![op], layers(&shape), version).expect("the batch is estimated")
    };
    let plain_at = |depth: usize, version: &GroveVersion| {
        let (shape, leaf) = chain(&tree, depth, 0, 9);
        let write = put(&leaf, key(200), element(TreeType::NormalTree, 3));
        average_of(batch_of(&[write]), layers(&shape), version).expect("the batch is estimated")
    };
    // The upkeep is estimated, and no deeper for a path that is: a write
    // it makes in another subtree stops at that subtree.
    let with_upkeep = estimate_at(1, &GROVE_V6);
    assert!(with_upkeep.seek_count > plain_at(1, &GROVE_V6).seek_count);
    assert_eq!(estimate_at(8, &GROVE_V6), with_upkeep);
    // By the model of grove versions 4 and 5 it has two levels above each
    // subtree the upkeep writes: for each a load of two nodes, the put of
    // a tree and the nodes of a level.
    let mut carrying = GROVE_V6.clone();
    carrying
        .grovedb_versions
        .operations
        .average_case
        .average_case_backward_references_fan_out = 1;
    let carried = estimate_at(1, &carrying);
    // One level above a derived write, as that model has it: the open of
    // the Merk above, the load and the put of the element of the tree, and
    // the nodes of that Merk's level, each sized by the layer of the write.
    let one_level = {
        use grovedb_merk::estimated_costs::{
            add_cost_case_merk_replace_layered,
            average_case_costs::{add_average_case_get_merk_node, average_case_merk_propagate},
        };
        let (shape, leaf) = chain(&tree, 1, 0, 9);
        let layers = layers(&shape);
        let layer = layers.get(&known(&leaf)).expect("the layer of the write");
        let key = crate::estimated_costs::layer_key_size_of_a_batch(
            &layer.estimated_layer_sizes,
            &GROVE_V6,
        )
        .expect("the keys of the layer");
        let value = layer
            .estimated_layer_sizes
            .value_with_feature_and_flags_size(&GROVE_V6)
            .expect("the values of the layer");
        let mut level = OperationCost::default();
        for _ in 0..2 {
            add_average_case_get_merk_node(
                &mut level,
                key,
                value,
                layer.tree_type.inner_node_type(),
            )
            .expect("a node is sized");
        }
        add_cost_case_merk_replace_layered(&mut level, key, value, layer.tree_type);
        level += average_case_merk_propagate(layer, &GROVE_V6)
            .cost_as_result()
            .expect("the level is estimated");
        level
    };
    assert!(one_level.seek_count > 0);
    // The average shape writes one other subtree, and the model of grove
    // versions 4 and 5 has two levels above it: exactly those are gone.
    assert_eq!(carried, with_upkeep.clone() + one_level.clone() + one_level);
    // A version of the model that is not known is refused.
    let mut unknown = GROVE_V6.clone();
    unknown
        .grovedb_versions
        .operations
        .average_case
        .average_case_backward_references_fan_out = 3;
    let (shape, leaf) = chain(&tree, 1, 0, 9);
    let op =
        QualifiedGroveDbOp::insert_or_replace_op(leaf, key(200), element(TreeType::NormalTree, 3));
    let fan_out = "average_case_backward_references_fan_out";
    refused_by(
        fan_out,
        average_of(vec![op.clone()], layers(&shape), &unknown).expect_err("an unknown model"),
    );
    // Also for a batch whose one operation is an append that stops, which
    // is estimated with no look at an operation of a Merk.
    let (_db, flat_layers) = grove_of_a_flat_tree(b"mmr", &Element::empty_mmr_tree());
    refused_by(
        fan_out,
        average_of(vec![append(&[], b"mmr", 1)], flat_layers, &unknown)
            .expect_err("an unknown model"),
    );
    // Also for an operation that owes no upkeep, and so never asks the
    // model.
    refused_by(
        fan_out,
        average_of(
            vec![op.dont_check_for_backwards_references()],
            layers(&shape),
            &unknown,
        )
        .expect_err("an unknown model"),
    );
}

#[test]
fn es2_an_append_under_an_indexed_tree_is_estimated_with_the_carry_into_its_entry() {
    use grovedb_merk::estimated_costs::average_case_costs::{
        EstimatedLayerCount::ApproximateElements, EstimatedLayerSizes::AllItems,
    };
    let kind = Indexed::Count;
    let (db, mut layers) = grove_of_an_indexed_tree(kind);
    let primary: [&[u8]; 2] = [b"x", kind.key()];
    kind.insert_entry_at(
        &db,
        &primary,
        b"mmr",
        Element::empty_mmr_tree(),
        None,
        &GROVE_V5,
    )
    .unwrap()
    .expect("an entry that keeps its data flat");
    layers.insert(
        known(&path(&[b"x", kind.key(), b"mmr"])),
        EstimatedLayerInformation {
            tree_type: TreeType::MmrTree,
            estimated_layer_count: ApproximateElements(1),
            estimated_layer_sizes: AllItems(8, 64, None),
        },
    );
    let ops = || vec![append(&primary, b"mmr", 1)];
    let average = average_of(ops(), layers.clone(), &GROVE_V6).expect("the append is estimated");
    let worst =
        worst_with_tree_types_of(ops(), &layers, 7, &GROVE_V6).expect("the append is estimated");
    let tx = db.start_transaction();
    let written = db.apply_batch(ops(), None, Some(&tx), &GROVE_V6);
    written.value.expect("the append");
    let charged = written.cost;
    // The tree is an entry of the primary: the batch carries it into its
    // element, with the rows of the entry, and stops at the primary. The
    // estimate has the carry, where an append that stops at its tree
    // replaces no byte.
    assert!(charged.storage_cost.replaced_bytes > 0);
    assert!(
        average.worse_or_eq_than(&charged),
        "charged {charged:?}, average {average:?}"
    );
    assert!(
        worst.worse_or_eq_than(&charged),
        "charged {charged:?}, worst {worst:?}"
    );
    let (flat, flat_layers) = grove_of_a_flat_tree(b"mmr", &Element::empty_mmr_tree());
    let stops = average_of(vec![append(&[], b"mmr", 1)], flat_layers, &GROVE_V6)
        .expect("the append is estimated");
    drop(flat);
    assert_eq!(stops.storage_cost.replaced_bytes, 0);
    assert!(average.storage_cost.replaced_bytes > 0);
    assert!(worst.storage_cost.replaced_bytes > 0);
    // The rows of the entry, by themselves: the estimate adds their bytes
    // to those of the append, which are the same wherever the tree is.
    let rows = GroveDb::average_case_indexed_secondary_mirror(
        &known(&path(&primary)),
        layers
            .get(&known(&path(&primary)))
            .expect("the layer of the primary"),
        &[grovedb_element::indexed::IndexAxis::Count],
        &GROVE_V6,
    )
    .cost_as_result()
    .expect("the rows are estimated");
    assert!(rows.storage_cost.added_bytes > 0);
    assert!(
        average.storage_cost.added_bytes
            >= stops.storage_cost.added_bytes + rows.storage_cost.added_bytes
    );
    assert!(average.seek_count >= stops.seek_count + rows.seek_count);
}

#[test]
fn es2_an_append_in_a_level_that_the_batch_carries_has_the_rows_of_its_entry() {
    use grovedb_merk::estimated_costs::average_case_costs::{
        EstimatedLayerCount::ApproximateElements, EstimatedLayerSizes::AllItems,
    };
    // The batch has an operation at the element of a tree above the
    // primary, so it carries every Merk under that element itself, and
    // an append under it is not taken out of its level: it is estimated
    // there with the replacement of the element of its tree, as grove
    // version 5 estimates it. Here that element is an entry of the primary
    // of an indexed tree, and the batch writes the rows of the entry
    // again.
    let kind = Indexed::Count;
    let (db, mut layers) = grove_of_an_indexed_tree(kind);
    let primary: [&[u8]; 2] = [b"x", kind.key()];
    kind.insert_entry_at(
        &db,
        &primary,
        b"mmr",
        Element::empty_mmr_tree(),
        None,
        &GROVE_V5,
    )
    .unwrap()
    .expect("an entry that keeps its data flat");
    layers.insert(
        known(&path(&[b"x", kind.key(), b"mmr"])),
        EstimatedLayerInformation {
            tree_type: TreeType::MmrTree,
            estimated_layer_count: ApproximateElements(1),
            estimated_layer_sizes: AllItems(8, 64, None),
        },
    );
    let ops = |appends: u8| -> Vec<QualifiedGroveDbOp> {
        let above = QualifiedGroveDbOp::insert_if_not_exists_op(
            Vec::new(),
            b"x".to_vec(),
            Element::empty_tree(),
        );
        std::iter::once(above)
            .chain((1..=appends).map(|index| append(&primary, b"mmr", index)))
            .collect()
    };
    // The same layers with the primary described as a tree of the plain
    // kind: a level that has no rows.
    let mut with_no_rows = layers.clone();
    with_no_rows
        .get_mut(&known(&path(&primary)))
        .expect("the layer of the primary")
        .tree_type = TreeType::NormalTree;
    let rows = GroveDb::average_case_indexed_secondary_mirror(
        &known(&path(&primary)),
        layers
            .get(&known(&path(&primary)))
            .expect("the layer of the primary"),
        &[grovedb_element::indexed::IndexAxis::Count],
        &GROVE_V6,
    )
    .cost_as_result()
    .expect("the rows are estimated");
    let worst_rows = GroveDb::worst_case_indexed_secondary_mirror(
        &known(&path(&primary)),
        tree_type_of(&kind.empty()),
        &WorstCaseLayerInformation::MaxElementsNumber(7),
        &GROVE_V6,
    )
    .cost_as_result()
    .expect("the rows are estimated");
    // The rows are seeks, loaded bytes, hash calls and bytes that are
    // written: each is held, and none is nothing.
    let fields = |cost: &OperationCost| {
        [
            u64::from(cost.seek_count),
            cost.storage_loaded_bytes,
            u64::from(cost.hash_node_calls),
            u64::from(cost.storage_cost.added_bytes) + u64::from(cost.storage_cost.replaced_bytes),
        ]
    };
    let names = ["seeks", "loaded bytes", "hash calls", "bytes written"];
    for rows in [&rows, &worst_rows] {
        assert!(fields(rows).iter().all(|field| *field > 0), "{rows:?}");
    }
    let mut beyond = Vec::new();
    for appends in [1u8, 3] {
        let average =
            average_of(ops(appends), layers.clone(), &GROVE_V6).expect("the batch is estimated");
        let plain = average_of(ops(appends), with_no_rows.clone(), &GROVE_V6)
            .expect("the batch is estimated");
        let worst = worst_with_tree_types_of(ops(appends), &layers, 7, &GROVE_V6)
            .expect("the batch is estimated");
        let worst_plain = worst_with_tree_types_of(ops(appends), &with_no_rows, 7, &GROVE_V6)
            .expect("the batch is estimated");
        let mut over = Vec::new();
        for (case, with_rows, without, rows) in [
            ("the average case", &average, &plain, &rows),
            ("the worst case", &worst, &worst_plain, &worst_rows),
        ] {
            let (with_rows, without, rows) = (fields(with_rows), fields(without), fields(rows));
            for field in 0..names.len() {
                assert!(
                    with_rows[field] >= without[field] + rows[field],
                    "{appends} appends, {case}, {}: {} against {} and the rows' {}",
                    names[field],
                    with_rows[field],
                    without[field],
                    rows[field]
                );
                over.push(with_rows[field] - without[field]);
            }
        }
        beyond.push(over);
    }
    // The rows are those of one entry however many appends the tree has:
    // the seeks, the loaded bytes and the hash calls beyond the level with
    // no rows are the same for one append and for three. The bytes written
    // beyond it are not the rows' alone. Each append in a level the batch
    // carries is estimated with the replacement of the element of its
    // tree, as grove version 5 estimates it, and a node of a primary that
    // counts is longer than a node of a plain tree, in its feature and in
    // the link to it: that much for each of the two further appends.
    let node = |tree_type: TreeType| {
        grovedb_merk::tree::kv::KV::layered_node_byte_cost_size_for_key_and_value_lengths(
            3,
            3,
            tree_type.inner_node_type(),
        )
    };
    let primary_type = layers
        .get(&known(&path(&primary)))
        .expect("the layer of the primary")
        .tree_type;
    let longer = u64::from(node(primary_type) - node(TreeType::NormalTree));
    assert_eq!(longer, 16);
    for case in [0, names.len()] {
        let (one, three) = (&beyond[0][case..case + 4], &beyond[1][case..case + 4]);
        assert_eq!(one[..3], three[..3]);
        assert_eq!(three[3], one[3] + 2 * longer);
    }
    // No batch that an apply takes was found to have an append in a level
    // it carries itself, so the estimate is compared with no charge. This
    // one is refused, as each of these is, by grove version 5 too: the
    // tree above put if it is not there, or put again; the indexed tree
    // put again or replaced; the tree above removed; and a new indexed
    // tree with a new MMR in it and an append to that, whose element the
    // append reads from the store.
    let put = QualifiedGroveDbOp::insert_or_replace_op;
    let above: Vec<Vec<u8>> = Vec::new();
    let refused: [Vec<QualifiedGroveDbOp>; 6] = [
        ops(1),
        vec![
            put(above.clone(), b"x".to_vec(), Element::empty_tree()),
            append(&primary, b"mmr", 1),
        ],
        vec![
            put(path(&[b"x"]), kind.key().to_vec(), kind.empty()),
            append(&primary, b"mmr", 1),
        ],
        vec![
            QualifiedGroveDbOp::replace_op(path(&[b"x"]), kind.key().to_vec(), kind.empty()),
            append(&primary, b"mmr", 1),
        ],
        vec![
            QualifiedGroveDbOp::delete_tree_op(
                above,
                b"x".to_vec(),
                TreeType::NormalTree,
                crate::batch::SubelementsDeletionBehavior::DeleteChildren,
            ),
            append(&primary, b"mmr", 1),
        ],
        vec![
            put(path(&[b"x"]), b"new".to_vec(), kind.empty()),
            put(
                path(&[b"x", b"new"]),
                b"mmr".to_vec(),
                Element::empty_mmr_tree(),
            ),
            append(&[b"x", b"new"], b"mmr", 1),
        ],
    ];
    for (number, batch) in refused.into_iter().enumerate() {
        for version in [&GROVE_V5, &GROVE_V6] {
            let tx = db.start_transaction();
            let applied = db.apply_batch(batch.clone(), None, Some(&tx), version);
            assert!(applied.value.is_err(), "batch {number}");
        }
    }
}

#[test]
fn es2_a_carried_append_has_the_open_of_the_merk_its_element_is_read_in() {
    use grovedb_merk::estimated_costs::average_case_costs::{
        EstimatedLayerCount::ApproximateElements,
        EstimatedLayerSizes::{AllItems, AllSubtrees},
        EstimatedSumTrees::NoSumTrees,
    };
    // An MMR that is an entry of a tree indexed by count, 30 trees deep
    // under keys of 200 bytes: the prefix of the path of the primary is 95
    // blocks of the hash. The element of the MMR is read before the
    // append, in the primary, which is opened for that read; the batch
    // opens it again for the carry.
    let db = crate::tests::make_empty_grovedb();
    let mut layers = HashMap::new();
    let mut at: super::Path = Vec::new();
    for depth in 0..30u8 {
        let refs: Vec<&[u8]> = at.iter().map(Vec::as_slice).collect();
        let key = vec![depth; 200];
        db.insert(
            refs.as_slice(),
            &key,
            Element::empty_tree(),
            None,
            None,
            &GROVE_V5,
        )
        .unwrap()
        .expect("a tree on the way");
        layers.insert(
            known(&at),
            EstimatedLayerInformation {
                tree_type: TreeType::NormalTree,
                estimated_layer_count: ApproximateElements(1),
                estimated_layer_sizes: AllSubtrees(200, NoSumTrees, None),
            },
        );
        at.push(key);
    }
    let refs: Vec<&[u8]> = at.iter().map(Vec::as_slice).collect();
    let kind = Indexed::Count;
    db.insert(refs.as_slice(), b"ix", kind.empty(), None, None, &GROVE_V5)
        .unwrap()
        .expect("the indexed tree");
    layers.insert(
        known(&at),
        EstimatedLayerInformation {
            tree_type: TreeType::NormalTree,
            estimated_layer_count: ApproximateElements(1),
            estimated_layer_sizes: AllSubtrees(2, NoSumTrees, None),
        },
    );
    let primary = child(&at, b"ix");
    let primary_refs: Vec<&[u8]> = primary.iter().map(Vec::as_slice).collect();
    kind.insert_entry_at(
        &db,
        &primary_refs,
        b"mmr",
        Element::empty_mmr_tree(),
        None,
        &GROVE_V5,
    )
    .unwrap()
    .expect("an entry that keeps its data flat");
    layers.insert(
        known(&primary),
        EstimatedLayerInformation {
            tree_type: tree_type_of(&kind.empty()),
            estimated_layer_count: ApproximateElements(1),
            estimated_layer_sizes: AllSubtrees(3, NoSumTrees, None),
        },
    );
    let tree = child(&primary, b"mmr");
    layers.insert(
        known(&tree),
        EstimatedLayerInformation {
            tree_type: TreeType::MmrTree,
            estimated_layer_count: ApproximateElements(1),
            estimated_layer_sizes: AllItems(8, 64, None),
        },
    );
    let ops = || {
        vec![QualifiedGroveDbOp::mmr_tree_append_op(
            tree.clone(),
            vec![1; 9],
        )]
    };
    let average = average_of(ops(), layers.clone(), &GROVE_V6).expect("the append is estimated");
    let worst =
        worst_with_tree_types_of(ops(), &layers, 1, &GROVE_V6).expect("the append is estimated");
    let tx = db.start_transaction();
    let written = db.apply_batch(ops(), None, Some(&tx), &GROVE_V6);
    written.value.expect("the append");
    let charged = written.cost;
    // Three handles of a path of 30 keys of 200 bytes and more, 95 blocks
    // of the hash each: the open for the read, the open of the batch, and
    // the tree's own.
    assert!(charged.hash_node_calls > 3 * 95);
    // A layer gives the size of its flags in 32 bits, and the carry of
    // the tree adds the bytes of a node to them: flags that leave no room
    // for those are refused. At five bytes under the most, the flags fit
    // with the bytes of their length and the node does not.
    let with_flags_of = |flags: u32| {
        let mut layers = layers.clone();
        layers
            .get_mut(&known(&primary))
            .expect("the layer of the primary")
            .estimated_layer_sizes = AllSubtrees(3, NoSumTrees, Some(flags));
        average_of(ops(), layers, &GROVE_V6)
    };
    for flags in [u32::MAX, u32::MAX - 5, u32::MAX - 65_535] {
        let refused = with_flags_of(flags).expect_err("flags too long to count");
        assert!(
            matches!(refused, Error::MerkError(grovedb_merk::Error::Overflow(_))),
            "{flags}: {refused:?}"
        );
    }
    with_flags_of(70_000).expect("flags an estimate can count");
    // So it is one level on: a tree of the plain kind that is an entry of
    // the primary and holds an MMR. The append stops at its tree, the
    // batch carries the tree that holds it into its entry, and that carry
    // is sized by the flags of the primary.
    let entry = child(&primary, b"tree");
    let below = child(&entry, b"mmr");
    let one_level_on = |flags: Option<u32>| {
        let mut layers = layers.clone();
        layers
            .get_mut(&known(&primary))
            .expect("the layer of the primary")
            .estimated_layer_sizes = AllSubtrees(4, NoSumTrees, flags);
        layers.insert(
            known(&entry),
            EstimatedLayerInformation {
                tree_type: TreeType::NormalTree,
                estimated_layer_count: ApproximateElements(1),
                estimated_layer_sizes: AllSubtrees(3, NoSumTrees, None),
            },
        );
        let append = QualifiedGroveDbOp::mmr_tree_append_op(below.clone(), vec![1]);
        average_of(vec![append], layers, &GROVE_V6)
    };
    one_level_on(None).expect("the append is estimated");
    let refused = one_level_on(Some(u32::MAX - 5)).expect_err("flags too long to count");
    assert!(
        matches!(refused, Error::MerkError(grovedb_merk::Error::Overflow(_))),
        "{refused:?}"
    );
    assert!(
        average.hash_node_calls >= charged.hash_node_calls,
        "charged {charged:?}, average {average:?}"
    );
    assert!(
        worst.worse_or_eq_than(&charged),
        "charged {charged:?}, worst {worst:?}"
    );
}

#[test]
fn es2_the_carry_of_an_appended_tree_is_filed_under_the_key_of_the_tree() {
    use grovedb_merk::estimated_costs::average_case_costs::{
        EstimatedLayerCount::ApproximateElements,
        EstimatedLayerSizes::{AllItems, AllSubtrees},
        EstimatedSumTrees::NoSumTrees,
    };

    use crate::batch::key_info::KeyInfo;
    // Two trees that keep their data flat, entries of one tree indexed by
    // count, each with an append in one batch. An append is filed under a
    // key made of its place in the batch and the key of its tree: the
    // first tree is named by the bytes the second append is filed under.
    // Each tree is carried into its entry all the same.
    let primary = path(&[b"x", b"ix"]);
    let named_like_the_other_append: Vec<u8> = [1u64.to_be_bytes().as_slice(), b"b"].concat();
    let named_otherwise: Vec<u8> = [9u64.to_be_bytes().as_slice(), b"b"].concat();
    let estimate = |first_tree: &[u8], first_as: Option<u8>| {
        let mut layers = HashMap::new();
        for (at, tree_type, key_len) in [
            (path(&[]), TreeType::NormalTree, 1),
            (path(&[b"x"]), TreeType::NormalTree, 2),
            (primary.clone(), TreeType::ProvableCountIndexedTree, 9),
        ] {
            layers.insert(
                known(&at),
                EstimatedLayerInformation {
                    tree_type,
                    estimated_layer_count: ApproximateElements(2),
                    estimated_layer_sizes: AllSubtrees(key_len, NoSumTrees, None),
                },
            );
        }
        let mmr = EstimatedLayerInformation {
            tree_type: TreeType::MmrTree,
            estimated_layer_count: ApproximateElements(1),
            estimated_layer_sizes: AllItems(8, 64, None),
        };
        // The first tree by its key, or by a key that is described by its
        // longest length alone.
        let first_key = match first_as {
            None => KeyInfo::KnownKey(first_tree.to_vec()),
            Some(max_size) => KeyInfo::MaxKeySize {
                unique_id: first_tree.to_vec(),
                max_size,
            },
        };
        let mut first = known(&primary);
        first.push(first_key);
        // The second tree is named by one byte and described as nine
        // long: its append, the second of the batch, is filed under the
        // nine bytes that are its place in the batch and that byte, at a
        // length of nine.
        let mut second = known(&primary);
        second.push(KeyInfo::MaxKeySize {
            unique_id: b"b".to_vec(),
            max_size: 9,
        });
        layers.insert(first.clone(), mmr);
        layers.insert(second.clone(), mmr);
        let append_to = |tree: &KeyInfoPath| QualifiedGroveDbOp {
            path: tree.clone(),
            key: None,
            op: crate::batch::GroveOp::MmrTreeAppend { value: vec![1; 9] },
        };
        let both = average_of(
            vec![append_to(&first), append_to(&second)],
            layers.clone(),
            &GROVE_V6,
        )
        .expect("the batch is estimated");
        let one = average_of(vec![append_to(&second)], layers.clone(), &GROVE_V6)
            .expect("the batch is estimated");
        // The worst case that is told the tree types, of the same two.
        let worst = |ops| {
            worst_of_typed(ops, typed(&layers, 2), &GROVE_V6).expect("the batch is estimated")
        };
        let worst_of_both = worst(vec![append_to(&first), append_to(&second)]);
        let worst_of_one = worst(vec![append_to(&second)]);
        assert!(
            worst_of_both.storage_cost.replaced_bytes > worst_of_one.storage_cost.replaced_bytes
        );
        (both, one, worst_of_both)
    };
    let (both, one, worst) = estimate(&named_like_the_other_append, None);
    let (both_otherwise, one_otherwise, worst_otherwise) = estimate(&named_otherwise, None);
    assert_eq!(one, one_otherwise);
    assert_eq!(worst, worst_otherwise);
    // Two carries, with the rows of two entries: what one tree adds to the
    // other does not follow how it is named.
    assert_eq!(both, both_otherwise);
    assert!(both.storage_cost.replaced_bytes > one.storage_cost.replaced_bytes);
    assert!(both.seek_count > one.seek_count);
    // A tree whose key is described by its longest length is carried under
    // a key of that length: nine bytes named by one are estimated as nine
    // bytes that are known.
    let (described, _, worst_described) = estimate(&[7], Some(9));
    let (known_key, _, worst_known) = estimate(&[7; 9], None);
    assert_eq!(described, known_key);
    assert_eq!(worst_described, worst_known);
}

#[test]
fn es2_the_reads_of_a_touched_entry_are_sized_by_the_keys_of_any_kind_its_layer_names() {
    use grovedb_merk::estimated_costs::average_case_costs::{
        EstimatedLayerCount::{ApproximateElements, EstimatedLevel},
        EstimatedLayerSizes::{AllSubtrees, Mix},
        EstimatedSumTrees::NoSumTrees,
    };
    // A primary whose entries are items with a sum, under keys of 80
    // bytes, described as a layer of several kinds with that kind alone.
    let kind = Indexed::CountSum;
    let primary = path(&[b"x", kind.key()]);
    let entry = Element::new_item_with_sum_item(vec![1; 8], 5);
    let entry_size = entry.serialized_size(&GROVE_V6).expect("a size") as u32;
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
            estimated_layer_count: ApproximateElements(1),
            estimated_layer_sizes: AllSubtrees(kind.key().len() as u8, NoSumTrees, None),
        },
    );
    layers.insert(
        known(&primary),
        EstimatedLayerInformation {
            tree_type: tree_type_of(&kind.empty()),
            estimated_layer_count: EstimatedLevel(3, false),
            estimated_layer_sizes: Mix {
                subtrees_size: None,
                items_size: None,
                references_size: None,
                items_with_sum_item_size: Some((80, entry_size, None, 1)),
                references_with_sum_item_size: None,
            },
        },
    );
    let ops = || {
        vec![
            QualifiedGroveDbOp::insert_or_replace_op(primary.clone(), vec![7; 80], entry.clone())
                .dont_check_for_backwards_references(),
        ]
    };
    let by_any_kind = average_of(ops(), layers.clone(), &GROVE_V6).expect("the batch is estimated");
    // By the rule of grove versions 1 to 5 the keys of such a layer have no
    // length: the nodes that the reads of the entry load are sized with no
    // key. Nothing else of the estimate follows that rule.
    let mut by_three_kinds = GROVE_V6.clone();
    by_three_kinds
        .grovedb_versions
        .operations
        .average_case
        .average_case_layer_key_size = 0;
    let before =
        average_of(ops(), layers.clone(), &by_three_kinds).expect("the batch is estimated");
    assert!(by_any_kind.storage_loaded_bytes > before.storage_loaded_bytes);
    assert_eq!(by_any_kind.seek_count, before.seek_count);
    assert_eq!(by_any_kind.storage_cost, before.storage_cost);
    assert_eq!(by_any_kind.hash_node_calls, before.hash_node_calls);
    // A version of the rule that is not known is refused.
    let mut unknown = GROVE_V6.clone();
    unknown
        .grovedb_versions
        .operations
        .average_case
        .average_case_layer_key_size = 2;
    refused_by(
        "average_case_layer_key_size",
        average_of(ops(), layers, &unknown).expect_err("an unknown rule"),
    );
}

#[test]
fn es2_the_worst_case_of_the_rows_of_an_indexed_tree_has_every_axis_the_tree_can_have() {
    use grovedb_merk::estimated_costs::average_case_costs::{
        EstimatedLayerCount::EstimatedLevel, EstimatedLayerSizes::AllItems,
    };
    let primary = known(&path(&[b"x", b"ix"]));
    let count = WorstCaseLayerInformation::MaxElementsNumber(7);
    let rows = |tree_type| {
        GroveDb::worst_case_indexed_secondary_mirror(&primary, tree_type, &count, &GROVE_V6)
            .cost_as_result()
            .expect("the rows are estimated")
    };
    let of_one_axis = rows(TreeType::ProvableCountIndexedTree);
    assert!(of_one_axis.seek_count > 0);
    for kind in INDEXED {
        let tree_type = tree_type_of(&kind.empty());
        let worst = rows(tree_type);
        // One axis for a tree of one, and three for a tree that names its
        // axes, however many it names: the open of the secondary, the row
        // that goes and the row that comes seek alike in every axis.
        let axes = match kind {
            Indexed::CountSum | Indexed::CountBigSum => 3,
            _ => 1,
        };
        assert_eq!(
            worst.seek_count,
            axes * of_one_axis.seek_count,
            "{tree_type}"
        );
        // It is no less than the average case of the same rows, in a
        // primary of the longest keys and as deep as seven elements can be.
        let layer = EstimatedLayerInformation {
            tree_type,
            estimated_layer_count: EstimatedLevel(4, false),
            estimated_layer_sizes: AllItems(u8::MAX, 0, None),
        };
        let axes_of_the_kind = crate::estimated_costs::axes_of_an_indexed_tree(tree_type);
        let average = GroveDb::average_case_indexed_secondary_mirror(
            &primary,
            &layer,
            axes_of_the_kind,
            &GROVE_V6,
        )
        .cost_as_result()
        .expect("the rows are estimated");
        assert!(
            worst.worse_or_eq_than(&average),
            "{tree_type}: worst {worst:?}, average {average:?}"
        );
    }
    // A height no Merk can have is refused, on a grove version in force
    // too, whose estimate of a level multiplies by the height it is given.
    for version in [&GROVE_V5, &GROVE_V6] {
        let refused = GroveDb::worst_case_indexed_secondary_mirror(
            &primary,
            TreeType::ProvableCountIndexedTree,
            &WorstCaseLayerInformation::NumberOfLevels(65_536),
            version,
        );
        assert!(refused.value.is_err());
        assert_eq!(refused.cost, OperationCost::default());
    }
    // A tree that is no primary of an indexed tree has no row.
    assert_eq!(rows(TreeType::NormalTree), OperationCost::default());
    assert_eq!(rows(TreeType::MmrTree), OperationCost::default());
}

/// The typed layers of a worst case: those of `layers`, each with
/// `elements` elements at the most.
fn typed(
    layers: &HashMap<KeyInfoPath, EstimatedLayerInformation>,
    elements: u32,
) -> HashMap<KeyInfoPath, (TreeType, WorstCaseLayerInformation)> {
    layers
        .iter()
        .map(|(at, layer)| {
            let count = WorstCaseLayerInformation::MaxElementsNumber(elements);
            (at.clone(), (layer.tree_type, count))
        })
        .collect()
}

fn worst_of_typed(
    ops: Vec<QualifiedGroveDbOp>,
    layers: HashMap<KeyInfoPath, (TreeType, WorstCaseLayerInformation)>,
    version: &GroveVersion,
) -> Result<OperationCost, Error> {
    GroveDb::estimated_case_operations_for_batch(
        WorstCaseCostsTypeWithTreeTypes(layers),
        ops,
        None,
        |_cost, _old_flags, _new_flags| Ok(false),
        |_flags, _removed_key_bytes, _removed_value_bytes| Ok((NoStorageRemoval, NoStorageRemoval)),
        version,
    )
    .cost_as_result()
}

#[test]
fn es2_the_worst_case_of_a_batch_has_the_nodes_that_all_its_operations_rewrite() {
    // A Merk of 255 items, and a batch that replaces every other one: the
    // ways of the operations to the root share only their top, and the
    // batch rewrites every node of the Merk.
    let mut shape = Shape::default();
    let at = shape.tree(path(&[b"t"]), &Element::empty_tree());
    for number in 0..255u8 {
        shape
            .elements
            .push((at.clone(), vec![number], Element::new_item(vec![1])));
    }
    let db = shape.build();
    let ops = |count: u8| -> Vec<QualifiedGroveDbOp> {
        (0..count)
            .map(|number| {
                QualifiedGroveDbOp::insert_or_replace_op(
                    at.clone(),
                    vec![number * 2],
                    Element::new_item(vec![2]),
                )
                .dont_check_for_backwards_references()
            })
            .collect()
    };
    let layers = typed(&layers(&shape), 255);
    let mut seeks_of_one = 0;
    for count in [1u8, 2, 16, 128] {
        let worst =
            worst_of_typed(ops(count), layers.clone(), &GROVE_V6).expect("the batch is estimated");
        let charged = applied(&db, ops(count), &GROVE_V6);
        assert!(
            worst.worse_or_eq_than(&charged),
            "{count} operations: applied {charged:?}, worst {worst:?}"
        );
        if count == 1 {
            seeks_of_one = worst.seek_count;
        }
        // The nodes of one way to the root for each operation, and never
        // more nodes than the Merk has with them: 255 and one for each.
        let most_nodes = 255 + u32::from(count);
        assert!(worst.seek_count <= seeks_of_one + 2 * most_nodes + u32::from(count));
        if count == 128 {
            // By the nodes of one way alone the estimate would be short.
            assert!(charged.seek_count > seeks_of_one + 128);
        }
    }
}

#[test]
fn es2_the_worst_case_of_many_puts_into_a_merk_that_is_declared_empty_holds() {
    // 64 puts into a tree of the plain kind that holds nothing, declared
    // with no element, and into one that holds one element, declared with
    // one: the batch builds a Merk of 64 nodes, and of 65.
    for held in [0u8, 1] {
        let mut shape = Shape::default();
        let at = shape.tree(path(&[b"t"]), &Element::empty_tree());
        for number in 0..held {
            shape
                .elements
                .push((at.clone(), vec![200 + number], Element::new_item(vec![1])));
        }
        let db = shape.build();
        let ops = |count: u8| -> Vec<QualifiedGroveDbOp> {
            (0..count)
                .map(|number| {
                    QualifiedGroveDbOp::insert_or_replace_op(
                        at.clone(),
                        vec![number],
                        Element::new_item(vec![2]),
                    )
                    .dont_check_for_backwards_references()
                })
                .collect()
        };
        let mut layers = typed(&layers(&shape), 1);
        layers
            .get_mut(&known(&at))
            .expect("the layer of the tree")
            .1 = WorstCaseLayerInformation::MaxElementsNumber(u32::from(held));
        for count in [1u8, 2, 64] {
            let worst = worst_of_typed(ops(count), layers.clone(), &GROVE_V6)
                .expect("the batch is estimated");
            let charged = applied(&db, ops(count), &GROVE_V6);
            // In a Merk with no node the nodes the batch builds are those
            // of its puts, which the estimate of each put has: its seek,
            // its bytes and its hashes.
            assert!(
                worst.worse_or_eq_than(&charged),
                "{held} held, {count} puts: applied {charged:?}, worst {worst:?}"
            );
        }
    }
}

#[test]
fn es2_the_worst_case_of_an_append_holds_at_the_smallest_epoch_and_for_a_long_value() {
    // The share of a compaction is at its most at the smallest epoch, and
    // the model of the buffer at the longest: the worst case takes each
    // at its own worst.
    let small: [(&[u8], Element); 3] = [
        (
            b"commitments",
            Element::empty_commitment_tree(1).expect("a chunk power"),
        ),
        (
            b"documents",
            Element::empty_private_document_store(48, 1).expect("an entry size and a chunk power"),
        ),
        (
            b"bulk",
            Element::empty_bulk_append_tree(1).expect("a chunk power"),
        ),
    ];
    for (key, tree) in small {
        let (db, layers) = grove_of_a_flat_tree(key, &tree);
        let tx = db.start_transaction();
        for position in 0..9u8 {
            let ops = || vec![append(&[], key, position + 1)];
            let average =
                average_of(ops(), layers.clone(), &GROVE_V6).expect("the append is estimated");
            let worst = worst_of_typed(ops(), typed(&layers, 7), &GROVE_V6)
                .expect("the append is estimated");
            let written = db.apply_batch(ops(), None, Some(&tx), &GROVE_V6);
            written.value.expect("the append");
            let case = format!(
                "{} of chunk power 1, append {position}: charged {:?}, average {average:?}, \
                 worst {worst:?}",
                String::from_utf8_lossy(key),
                written.cost
            );
            assert!(worst.worse_or_eq_than(&written.cost), "{case}");
            assert!(average.worse_or_eq_than(&written.cost), "{case}");
        }
    }
    // An MMR reads the leaf it appended back for its root: a value longer
    // than a worst case takes a value to be is loaded at its own length.
    let (db, layers) = grove_of_a_flat_tree(b"mmr", &Element::empty_mmr_tree());
    let tx = db.start_transaction();
    for len in [9usize, 70_000, 262_144] {
        let ops = || {
            vec![QualifiedGroveDbOp::mmr_tree_append_op(
                path(&[b"mmr"]),
                vec![7; len],
            )]
        };
        let worst =
            worst_of_typed(ops(), typed(&layers, 7), &GROVE_V6).expect("the append is estimated");
        let written = db.apply_batch(ops(), None, Some(&tx), &GROVE_V6);
        written.value.expect("the append");
        assert!(
            worst.worse_or_eq_than(&written.cost),
            "a value of {len} bytes: charged {:?}, worst {worst:?}",
            written.cost
        );
    }
    // A leaf that is there already is another matter: the worst case is not
    // told how long it is, and takes it at the longest value a worst case
    // takes a node to have, as the worst case of a Merk takes its values.
    // A short append beside a leaf of 262,144 bytes reads that leaf, and
    // loads more than the estimate has: in loaded bytes alone.
    let (db, layers) = grove_of_a_flat_tree(b"mmr", &Element::empty_mmr_tree());
    let tx = db.start_transaction();
    let append_of = |len: usize| {
        vec![QualifiedGroveDbOp::mmr_tree_append_op(
            path(&[b"mmr"]),
            vec![7; len],
        )]
    };
    (db.apply_batch(append_of(262_144), None, Some(&tx), &GROVE_V6)
        .value)
        .expect("the long leaf");
    let worst = worst_of_typed(append_of(1), typed(&layers, 7), &GROVE_V6)
        .expect("the append is estimated");
    let written = db.apply_batch(append_of(1), None, Some(&tx), &GROVE_V6);
    written.value.expect("the append beside it");
    let charged = written.cost;
    assert!(charged.storage_loaded_bytes > worst.storage_loaded_bytes);
    // In loaded bytes alone: with those of the append in their place, the
    // estimate is no less in any field.
    let mut but_for_the_loaded_bytes = worst.clone();
    but_for_the_loaded_bytes.storage_loaded_bytes = charged.storage_loaded_bytes;
    assert!(
        but_for_the_loaded_bytes.worse_or_eq_than(&charged),
        "charged {charged:?}, worst {worst:?}"
    );

    // The worst case that is told no tree type has, for an append, the
    // model of grove versions 4 and 5, which has no read of a leaf back
    // for the root: a value of 1 MiB appended to an empty MMR, the one
    // element of the root Merk, loads more than it has. So that estimate
    // is no bound of an append in general, on grove versions 4, 5 and 6.
    // On grove versions 4 and 5 the batch carries the tree to the root
    // and the estimate has the levels of that, and still the append loads
    // more than fifteen times what the estimate has.
    for (version, loaded, estimated) in [
        (&GROVE_V4, 1_048_759, 67_903),
        (&GROVE_V5, 1_048_759, 67_903),
        (&GROVE_V6, (1 << 20) + 37, 397_114),
    ] {
        let db = crate::tests::make_empty_grovedb();
        (db.insert(
            &[] as &[&[u8]],
            b"mmr",
            Element::empty_mmr_tree(),
            None,
            None,
            &GROVE_V5,
        )
        .unwrap())
        .expect("the tree");
        let ops = || {
            vec![QualifiedGroveDbOp::mmr_tree_append_op(
                path(&[b"mmr"]),
                vec![7; 1 << 20],
            )]
        };
        let told_no_tree_type = worst_of(
            ops(),
            HashMap::from([(known(&[]), WorstCaseLayerInformation::MaxElementsNumber(1))]),
            version,
        )
        .expect("the append is estimated");
        let tx = db.start_transaction();
        let written = db.apply_batch(ops(), None, Some(&tx), version);
        written.value.expect("the append");
        assert_eq!(written.cost.storage_loaded_bytes, loaded);
        assert_eq!(told_no_tree_type.storage_loaded_bytes, estimated);
    }
}

#[test]
fn es2_several_appends_to_one_tree_are_estimated_with_what_the_batch_does_once() {
    // A batch opens the handle of a tree once however many appends it has,
    // and a bulk append tree works out one state root more when the batch
    // has appended: the average case of the batch is what it is charged.
    let tree = Element::empty_bulk_append_tree(4).expect("a chunk power");
    let (db, layers) = grove_of_a_flat_tree(b"bulk", &tree);
    let tx = db.start_transaction();
    let mut next = 1u8;
    for appends in [1u8, 2, 3, 5] {
        let ops: Vec<QualifiedGroveDbOp> = (0..appends)
            .map(|offset| append(&[], b"bulk", next + offset))
            .collect();
        next += appends;
        let average =
            average_of(ops.clone(), layers.clone(), &GROVE_V6).expect("the batch is estimated");
        let written = db.apply_batch(ops, None, Some(&tx), &GROVE_V6);
        written.value.expect("the appends");
        assert_eq!(average, written.cost, "{appends} appends in one batch");
    }
    // An MMR is asked for its root once when the batch has pushed: three
    // seeks and two hash calls for each push of the average shape, and two
    // seeks and a hash call for the root, with the hash of the handle.
    let (_db, mut layers) = grove_of_a_flat_tree(b"mmr", &Element::empty_mmr_tree());
    // The tree stops at itself, and the Merk that holds its element is no
    // part of the estimate: it is made with no layer of the root Merk.
    layers
        .remove(&known(&[]))
        .expect("the layer of the root Merk");
    for appends in [1u8, 2, 5] {
        let ops: Vec<QualifiedGroveDbOp> = (0..appends).map(|n| append(&[], b"mmr", n)).collect();
        let average = average_of(ops, layers.clone(), &GROVE_V6).expect("the batch is estimated");
        assert_eq!(average.seek_count, 3 * u32::from(appends) + 2);
        assert_eq!(average.hash_node_calls, 2 * u32::from(appends) + 1 + 1);
    }
}

#[test]
fn es2_a_worst_case_too_long_to_count_is_refused_and_does_not_overflow() {
    use crate::batch::key_info::KeyInfo;
    // 600 puts into the primary of an indexed tree of ten levels, each of
    // which may displace an element with referrers: the upkeep of their
    // references is more seeks than a cost counts, and the reads of the
    // entries come on top. The estimate is refused.
    let primary = path(&[b"x", b"ix"]);
    let mut layers = HashMap::new();
    for (at, tree_type) in [
        (path(&[]), TreeType::NormalTree),
        (path(&[b"x"]), TreeType::NormalTree),
        (primary.clone(), TreeType::ProvableCountIndexedTree),
    ] {
        let levels = WorstCaseLayerInformation::NumberOfLevels(10);
        layers.insert(known(&at), (tree_type, levels));
    }
    let ops: Vec<QualifiedGroveDbOp> = (0..600u16)
        .map(|number| {
            QualifiedGroveDbOp::insert_or_replace_op(
                primary.clone(),
                number.to_be_bytes().to_vec(),
                Element::new_item(vec![1]),
            )
        })
        .collect();
    assert!(worst_of_typed(ops.clone(), layers.clone(), &GROVE_V6).is_err());
    // With the removal of a tree that keeps its data flat behind them,
    // whose record is added to what they come to: refused as they are.
    let mut with_a_flat_drop = ops;
    with_a_flat_drop.push(QualifiedGroveDbOp {
        path: known(&primary),
        key: Some(KeyInfo::KnownKey(vec![0xFF; 3])),
        op: crate::batch::GroveOp::DeleteTreeDontCheckForBackwardsReferences(
            TreeType::MmrTree,
            crate::batch::SubelementsDeletionBehavior::DropFlat,
        ),
    });
    // The record is added in full to a cost that is at its most when the
    // removal is come to, and does not fit.
    assert!(matches!(
        worst_of_typed(with_a_flat_drop, layers.clone(), &GROVE_V6),
        Err(Error::MerkError(grovedb_merk::Error::Overflow(_)))
    ));
    // Told no tree type, the record counts on in the cost of the level
    // itself from the most a field holds, as on the grove versions in
    // force: with overflow checks that is a panic, and without them the
    // seeks start again from none, and the batch ends at the seek of the
    // removal, the 15 of one way through 13 levels and that of the root
    // key record.
    let root_alone: HashMap<_, _> = [(
        known(&path(&[])),
        WorstCaseLayerInformation::NumberOfLevels(13),
    )]
    .into();
    let at_the_root: Vec<QualifiedGroveDbOp> = (0..4096u16)
        .map(|number| {
            QualifiedGroveDbOp::insert_or_replace_op(
                Vec::new(),
                number.to_be_bytes().to_vec(),
                Element::new_item(vec![1]),
            )
        })
        .chain(std::iter::once(QualifiedGroveDbOp {
            path: known(&path(&[])),
            key: Some(KeyInfo::KnownKey(vec![0xFF; 3])),
            op: crate::batch::GroveOp::DeleteTreeDontCheckForBackwardsReferences(
                TreeType::MmrTree,
                crate::batch::SubelementsDeletionBehavior::DropFlat,
            ),
        }))
        .collect();
    for grove_version in [&GROVE_V4, &GROVE_V5] {
        let ops = at_the_root.clone();
        let layers = root_alone.clone();
        let counted_on = std::panic::catch_unwind(move || worst_of(ops, layers, grove_version));
        match counted_on {
            Err(panic) => {
                let said = panic.downcast_ref::<&str>().copied();
                assert!(
                    said.is_some_and(|said| said.contains("overflow")),
                    "{said:?}"
                );
            }
            Ok(estimate) => {
                let estimate = estimate.expect("the batch is estimated");
                assert_eq!(estimate.seek_count, 17);
            }
        }
    }
    // An item that declares more referrers than an element may is refused
    // as it is where it is written, before its upkeep is worked out: the
    // upkeep is a sum over what it declares.
    let declares_too_many = Element::ItemWithBackwardsReferences(
        vec![1],
        grovedb_element::BackwardReferences::with_max_incoming(u16::MAX),
        None,
    );
    let refused = worst_of_typed(
        vec![QualifiedGroveDbOp::insert_or_replace_op(
            primary.clone(),
            b"it".to_vec(),
            declares_too_many,
        )],
        layers.clone(),
        &GROVE_V6,
    )
    .expect_err("more referrers than an element may declare");
    assert!(matches!(refused, Error::ElementError(_)), "{refused:?}");
    // 700 puts that owe no upkeep: the rows of their entries replace more
    // bytes than a cost counts, and nothing else of the estimate is at its
    // most. Refused all the same.
    let ops: Vec<QualifiedGroveDbOp> = (0..700u16)
        .map(|number| {
            QualifiedGroveDbOp::insert_or_replace_op(
                primary.clone(),
                number.to_be_bytes().to_vec(),
                Element::new_item(vec![1]),
            )
            .dont_check_for_backwards_references()
        })
        .collect();
    assert!(matches!(
        worst_of_typed(ops.clone(), layers.clone(), &GROVE_V6),
        Err(Error::Overflow(_))
    ));
    // 70 of them fit.
    worst_of_typed(ops[..70].to_vec(), layers.clone(), &GROVE_V6).expect("the batch is estimated");
    // A batch of no operation is refused on a grove version whose writes
    // carry to the root as any other is.
    assert!(matches!(
        worst_of_typed(Vec::new(), layers.clone(), &GROVE_V5),
        Err(Error::NotSupported(_))
    ));
    assert_eq!(
        worst_of_typed(Vec::new(), layers.clone(), &GROVE_V6).expect("nothing to estimate"),
        OperationCost::default()
    );

    // An indexed tree inside an entry of another, with the inner one
    // declared under a key that is known and under one that is described
    // by its longest length: the carry of the inner primary into its entry
    // is sized as an indexed tree either way.
    let inner_known = known(&path(&[b"x", b"ix", b"inner"]));
    let mut inner_described = known(&primary);
    inner_described.push(KeyInfo::MaxKeySize {
        unique_id: b"inner".to_vec(),
        max_size: 5,
    });
    let estimate_under = |inner: &KeyInfoPath| {
        let mut layers = layers.clone();
        let levels = WorstCaseLayerInformation::NumberOfLevels(3);
        layers.insert(inner.clone(), (TreeType::ProvableCountIndexedTree, levels));
        let op = QualifiedGroveDbOp {
            path: inner.clone(),
            key: Some(KeyInfo::KnownKey(b"k".to_vec())),
            op: crate::batch::GroveOp::InsertOrReplaceDontCheckForBackwardsReferences {
                element: Element::new_item(vec![1]),
            },
        };
        worst_of_typed(vec![op], layers, &GROVE_V6).expect("the batch is estimated")
    };
    assert_eq!(
        estimate_under(&inner_described),
        estimate_under(&inner_known)
    );
}

/// The layers of [`grove_of_an_indexed_tree`] with a tree of `tree`'s kind
/// as the entry `key` of the primary, and the path of that tree.
fn layers_with_a_flat_entry(
    kind: Indexed,
    key: &[u8],
    tree: &Element,
) -> (HashMap<KeyInfoPath, EstimatedLayerInformation>, super::Path) {
    use grovedb_merk::estimated_costs::average_case_costs::{
        EstimatedLayerCount::ApproximateElements, EstimatedLayerSizes::AllItems,
    };
    let (_db, mut layers) = grove_of_an_indexed_tree(kind);
    let at = path(&[b"x", kind.key(), key]);
    layers.insert(
        known(&at),
        EstimatedLayerInformation {
            tree_type: tree_type_of(tree),
            estimated_layer_count: ApproximateElements(1),
            estimated_layer_sizes: AllItems(8, 64, None),
        },
    );
    (layers, at)
}

#[test]
fn es2_an_append_to_each_kind_of_flat_tree_under_an_indexed_tree_has_its_carry_once() {
    // The five kinds that keep their data flat, each as an entry of the
    // primary of a tree indexed by count, with one append and with three.
    // The batch carries the tree into its entry: the estimate replaces
    // bytes, where an append that stops replaces none of the tree's
    // element. What three appends have beyond one is their own work, which
    // is what it is for a tree that is no entry: the carry, the rows, the
    // read of the element and its open are once for a tree.
    let kind = Indexed::Count;
    let primary: [&[u8]; 2] = [b"x", kind.key()];
    for (key, tree) in flat_trees() {
        let name = String::from_utf8_lossy(key).into_owned();
        let (layers, _) = layers_with_a_flat_entry(kind, key, &tree);
        let (_flat, flat_layers) = grove_of_a_flat_tree(key, &tree);
        let under = |appends: u8| -> Vec<QualifiedGroveDbOp> {
            (1..=appends)
                .map(|index| append(&primary, key, index))
                .collect()
        };
        let alone = |appends: u8| -> Vec<QualifiedGroveDbOp> {
            (1..=appends).map(|index| append(&[], key, index)).collect()
        };
        let average = |ops, layers: &HashMap<_, _>| {
            average_of(ops, layers.clone(), &GROVE_V6).expect("the appends are estimated")
        };
        let worst = |ops, layers: &HashMap<_, _>| {
            worst_with_tree_types_of(ops, layers, 7, &GROVE_V6).expect("the appends are estimated")
        };
        let (one, three) = (average(under(1), &layers), average(under(3), &layers));
        let (stops_one, stops_three) = (
            average(alone(1), &flat_layers),
            average(alone(3), &flat_layers),
        );
        assert!(
            one.storage_cost.replaced_bytes > stops_one.storage_cost.replaced_bytes,
            "{name}"
        );
        assert!(one.seek_count > stops_one.seek_count, "{name}");
        assert_eq!(
            three.seek_count - one.seek_count,
            stops_three.seek_count - stops_one.seek_count,
            "{name}"
        );
        assert_eq!(
            three.storage_cost.replaced_bytes - one.storage_cost.replaced_bytes,
            stops_three.storage_cost.replaced_bytes - stops_one.storage_cost.replaced_bytes,
            "{name}"
        );
        let (one, three) = (worst(under(1), &layers), worst(under(3), &layers));
        let (stops_one, stops_three) =
            (worst(alone(1), &flat_layers), worst(alone(3), &flat_layers));
        assert!(
            one.storage_cost.replaced_bytes > stops_one.storage_cost.replaced_bytes,
            "{name}"
        );
        assert!(one.seek_count > stops_one.seek_count, "{name}");
        assert_eq!(
            three.seek_count - one.seek_count,
            stops_three.seek_count - stops_one.seek_count,
            "{name}"
        );
    }
}

#[test]
fn es2_an_append_whose_tree_is_given_no_epoch_is_refused_or_taken_at_the_smallest() {
    // The estimate of an append to a commitment tree and to a private
    // document store is sized by the epoch of the tree, which the layer of
    // the tree declares: with no such layer it is refused, where the
    // append stops at its tree and where the batch carries the tree, as
    // grove version 5 refuses it.
    let kind = Indexed::Count;
    let primary: [&[u8]; 2] = [b"x", kind.key()];
    let no_epoch = |refused: Error| {
        assert!(
            matches!(refused, Error::PathNotFoundInCacheForEstimatedCosts(_)),
            "{refused:?}"
        );
    };
    for (key, tree) in flat_trees() {
        if !matches!(key, b"commitments" | b"documents") {
            continue;
        }
        let (_flat, mut flat_layers) = grove_of_a_flat_tree(key, &tree);
        flat_layers.remove(&known(&path(&[key])));
        for version in [&GROVE_V5, &GROVE_V6] {
            let stops = average_of(vec![append(&[], key, 1)], flat_layers.clone(), version);
            no_epoch(stops.expect_err("no epoch"));
        }
        let (mut layers, tree_path) = layers_with_a_flat_entry(kind, key, &tree);
        layers.remove(&known(&tree_path));
        let carried = average_of(vec![append(&primary, key, 1)], layers, &GROVE_V6);
        no_epoch(carried.expect_err("no epoch"));
    }
    // A bulk append tree whose layer is not declared, or is declared as
    // another kind of tree, is taken at the smallest epoch, where the
    // share of a compaction is at its most.
    let (key, tree) = flat_trees()
        .into_iter()
        .find(|(key, _)| *key == b"bulk")
        .expect("a bulk append tree");
    let (_flat, declared) = grove_of_a_flat_tree(key, &tree);
    let at = known(&path(&[key]));
    let mut undeclared = declared.clone();
    undeclared.remove(&at);
    let mut as_another = declared.clone();
    as_another
        .get_mut(&at)
        .expect("the layer of the tree")
        .tree_type = TreeType::MmrTree;
    let estimate = |layers: HashMap<_, _>| {
        average_of(vec![append(&[], key, 1)], layers, &GROVE_V6).expect("the append is estimated")
    };
    let (declared, undeclared, as_another) = (
        estimate(declared),
        estimate(undeclared),
        estimate(as_another),
    );
    assert_eq!(undeclared, as_another);
    assert!(undeclared.worse_or_eq_than(&declared));
    assert!(undeclared.hash_node_calls > declared.hash_node_calls);
}

#[test]
fn es2_a_version_of_a_model_that_is_not_known_is_refused_where_an_estimate_stops() {
    // The model of an append to a commitment tree, in both estimates.
    let (key, tree) = flat_trees()
        .into_iter()
        .find(|(key, _)| *key == b"commitments")
        .expect("a commitment tree");
    let (_flat, flat_layers) = grove_of_a_flat_tree(key, &tree);
    let ops = || vec![append(&[], key, 1)];
    let mut version = GROVE_V6.clone();
    version
        .grovedb_versions
        .operations
        .average_case
        .average_case_commitment_tree_insert = 9;
    refused_by(
        "average_case_commitment_tree_insert",
        average_of(ops(), flat_layers.clone(), &version).expect_err("an unknown model"),
    );
    let mut version = GROVE_V6.clone();
    version
        .grovedb_versions
        .operations
        .worst_case
        .worst_case_commitment_tree_insert = 9;
    refused_by(
        "worst_case_commitment_tree_insert",
        worst_with_tree_types_of(ops(), &flat_layers, 7, &version).expect_err("an unknown model"),
    );
    // The keys the rows of an entry are sized by, and the worst case of
    // the rows.
    let kind = Indexed::Count;
    let (_db, layers) = grove_of_an_indexed_tree(kind);
    let entry = || {
        vec![QualifiedGroveDbOp::insert_or_replace_op(
            path(&[b"x", kind.key()]),
            b"e9".to_vec(),
            kind.entry(7),
        )
        .dont_check_for_backwards_references()]
    };
    let mut version = GROVE_V6.clone();
    version.grovedb_versions.apply_batch.indexed_mirror_row_key = 9;
    refused_by(
        "indexed_mirror_row_key",
        average_of(entry(), layers.clone(), &version).expect_err("an unknown rule"),
    );
    let mut version = GROVE_V6.clone();
    version
        .grovedb_versions
        .operations
        .worst_case
        .worst_case_indexed_secondary_mirror = 9;
    refused_by(
        "worst_case_indexed_secondary_mirror",
        worst_with_tree_types_of(entry(), &layers, 7, &version).expect_err("unknown rows"),
    );
    let rows = GroveDb::worst_case_indexed_secondary_mirror(
        &known(&path(&[b"x", kind.key()])),
        tree_type_of(&kind.empty()),
        &WorstCaseLayerInformation::MaxElementsNumber(7),
        &version,
    );
    refused_by(
        "worst_case_indexed_secondary_mirror",
        rows.cost_as_result().expect_err("unknown rows"),
    );
}

#[test]
fn es2_the_worst_case_with_tree_types_takes_every_operation_that_writes_an_element() {
    use crate::batch::GroveOp;
    // Each operation that hands an element to the upkeep of backward
    // references is held to what an element may declare first: one that
    // declares too many referrers is refused, and one that declares what
    // it may is estimated.
    let at = known(&path(&[b"a"]));
    let layers_of = |levels: WorstCaseLayerInformation| -> HashMap<_, _> {
        [
            (known(&path(&[])), TreeType::NormalTree),
            (at.clone(), TreeType::NormalTree),
        ]
        .into_iter()
        .map(|(path, tree_type)| (path, (tree_type, levels.clone())))
        .collect()
    };
    let layers = layers_of(WorstCaseLayerInformation::MaxElementsNumber(7));
    let item = |referrers: u16| {
        Element::ItemWithBackwardsReferences(
            vec![1],
            grovedb_element::BackwardReferences::with_max_incoming(referrers),
            None,
        )
    };
    let operations = |element: Element| -> Vec<GroveOp> {
        vec![
            GroveOp::InsertOrReplace {
                element: element.clone(),
            },
            GroveOp::InsertOrReplaceDontCheckForBackwardsReferences {
                element: element.clone(),
            },
            GroveOp::InsertWithKnownToNotAlreadyExist {
                element: element.clone(),
            },
            QualifiedGroveDbOp::insert_if_not_exists_op(Vec::new(), Vec::new(), element.clone()).op,
            GroveOp::Replace {
                element: element.clone(),
            },
            GroveOp::ReplaceDontCheckForBackwardsReferences {
                element: element.clone(),
            },
            GroveOp::Patch {
                element: element.clone(),
                change_in_bytes: 0,
            },
            GroveOp::PatchDontCheckForBackwardsReferences {
                element,
                change_in_bytes: 0,
            },
        ]
    };
    let estimate = |op: GroveOp| {
        let op = QualifiedGroveDbOp {
            path: at.clone(),
            key: Some(crate::batch::key_info::KeyInfo::KnownKey(b"k".to_vec())),
            op,
        };
        worst_of_typed(vec![op], layers.clone(), &GROVE_V6)
    };
    for op in operations(item(4)) {
        estimate(op).expect("an element that declares what it may");
    }
    for op in operations(item(u16::MAX)) {
        let refused = estimate(op).expect_err("more referrers than an element may declare");
        assert!(matches!(refused, Error::ElementError(_)), "{refused:?}");
    }
    // A Merk that is given a height no count of 64 bits has nodes for: the
    // nodes its operations rewrite are those of one way for each of them,
    // whatever their number.
    let puts = |number: u8| -> Vec<QualifiedGroveDbOp> {
        (0..number)
            .map(|key| {
                QualifiedGroveDbOp::insert_or_replace_op(
                    path(&[b"a"]),
                    vec![key],
                    Element::new_item(vec![1]),
                )
                .dont_check_for_backwards_references()
            })
            .collect()
    };
    let under = |levels: u32, number: u8| {
        let layers = layers_of(WorstCaseLayerInformation::NumberOfLevels(levels));
        worst_of_typed(puts(number), layers, &GROVE_V6).expect("the puts are estimated")
    };
    let (one, two, three) = (under(70, 1), under(70, 2), under(70, 3));
    assert!(two.seek_count > one.seek_count);
    assert_eq!(
        three.seek_count - two.seek_count,
        two.seek_count - one.seek_count
    );
    assert!(one.seek_count > under(62, 1).seek_count);
}

#[test]
fn es2_a_carry_of_a_flat_tree_that_a_caller_writes_is_taken_as_the_batch_would_make_it() {
    use crate::batch::{key_info::KeyInfo, GroveOp, NonMerkTreeMeta};
    // An estimate may be handed the operation that a batch makes of an
    // append when it is applied, the new root of a tree that keeps its
    // data flat at the key of the tree. Where the tree stops at itself,
    // that root is the finalize's to write, and the estimate has nothing
    // for it. Under an indexed tree the batch writes it, with the rows of
    // the entry.
    let (key, tree) = flat_trees()
        .into_iter()
        .find(|(key, _)| *key == b"mmr")
        .expect("an MMR");
    let carry = |at: &[Vec<u8>]| QualifiedGroveDbOp {
        path: known(at),
        key: Some(KeyInfo::KnownKey(key.to_vec())),
        op: GroveOp::ReplaceNonMerkTreeRoot {
            hash: [7; 32],
            meta: NonMerkTreeMeta::MmrTree { mmr_size: 1 },
        },
    };
    let (_flat, flat_layers) = grove_of_a_flat_tree(key, &tree);
    let under_a_plain_tree = path(&[b"f"]);
    let stops = average_of(
        vec![carry(&under_a_plain_tree)],
        flat_layers.clone(),
        &GROVE_V6,
    )
    .expect("the carry is estimated");
    assert_eq!(stops, OperationCost::default());
    let stops =
        worst_with_tree_types_of(vec![carry(&under_a_plain_tree)], &flat_layers, 7, &GROVE_V6)
            .expect("the carry is estimated");
    assert_eq!(stops, OperationCost::default());
    // A grove version whose writes carry has it, with the levels above.
    let carries = average_of(vec![carry(&under_a_plain_tree)], flat_layers, &GROVE_V5)
        .expect("the carry is estimated");
    assert!(carries.seek_count > 0 && carries.storage_cost.replaced_bytes > 0);

    let kind = Indexed::Count;
    let (layers, _) = layers_with_a_flat_entry(kind, key, &tree);
    let primary = path(&[b"x", kind.key()]);
    let rows = GroveDb::average_case_indexed_secondary_mirror(
        &known(&primary),
        layers
            .get(&known(&primary))
            .expect("the layer of the primary"),
        &[grovedb_element::indexed::IndexAxis::Count],
        &GROVE_V6,
    )
    .cost_as_result()
    .expect("the rows are estimated");
    let carried = average_of(vec![carry(&primary)], layers.clone(), &GROVE_V6)
        .expect("the carry is estimated");
    assert!(carried.storage_cost.replaced_bytes > 0);
    assert!(carried.seek_count > rows.seek_count);
    let carried = worst_with_tree_types_of(vec![carry(&primary)], &layers, 7, &GROVE_V6)
        .expect("the carry is estimated");
    assert!(carried.storage_cost.replaced_bytes > 0);
    assert!(carried.seek_count > rows.seek_count);
}

#[test]
fn es2_the_worst_case_that_is_told_no_tree_type_has_the_models_of_its_grove_version() {
    // Told no tree type the worst case carries to the root on every grove
    // version, with the models of a level of the grove version it is asked
    // for. So on grove version 6 it does not give the numbers of grove
    // version 5 for the same batch and the same layers.
    let ops = || {
        vec![QualifiedGroveDbOp::insert_or_replace_op(
            path(&[b"a"]),
            b"k".to_vec(),
            Element::new_item(vec![1]),
        )
        .dont_check_for_backwards_references()]
    };
    let under = |levels: u32, version: &GroveVersion| {
        let layers: HashMap<_, _> = [known(&path(&[])), known(&path(&[b"a"]))]
            .into_iter()
            .map(|at| (at, WorstCaseLayerInformation::NumberOfLevels(levels)))
            .collect();
        worst_of(ops(), layers, version)
    };
    let on_5 = under(10, &GROVE_V5).expect("the put is estimated");
    let on_6 = under(10, &GROVE_V6).expect("the put is estimated");
    // The nodes of a level are one for each level and one beside it on
    // grove version 5, and five for each level and one on grove version 6.
    assert_eq!((on_5.seek_count, on_6.seek_count), (30, 209));
    assert_eq!(on_5.storage_cost.added_bytes, on_6.storage_cost.added_bytes);
    // A height that no Merk can have is a number on grove version 5, and
    // refused on grove version 6.
    assert!(under(91, &GROVE_V5).is_ok() && under(91, &GROVE_V6).is_ok());
    for levels in [92, 200] {
        assert!(under(levels, &GROVE_V5).is_ok());
        let refused = under(levels, &GROVE_V6).expect_err("more levels than a Merk can have");
        assert!(
            matches!(refused, Error::MerkError(grovedb_merk::Error::Overflow(_))),
            "{refused:?}"
        );
    }
    // Told the tree types, the nodes that several operations rewrite are
    // counted by what the estimate of a level has for one way: another
    // version of that estimate than the one the count is of is refused.
    let mut another = GROVE_V6.clone();
    another
        .merk_versions
        .worst_case_costs
        .add_worst_case_merk_propagate = 0;
    let typed_layers: HashMap<_, _> = [known(&path(&[])), known(&path(&[b"a"]))]
        .into_iter()
        .map(|at| {
            let count = WorstCaseLayerInformation::MaxElementsNumber(7);
            (at, (TreeType::NormalTree, count))
        })
        .collect();
    worst_of_typed(ops(), typed_layers.clone(), &GROVE_V6).expect("the put is estimated");
    let refused =
        worst_of_typed(ops(), typed_layers, &another).expect_err("another count of nodes");
    refused_by("worst_case_propagate_of_operations", refused);
}
