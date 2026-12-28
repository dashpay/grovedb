//! Batch cost estimates: opening a tree is charged once, or not at all when the
//! batch inserts it; indexed trees pass their axes to the parent; invalid
//! batches are refused as before. And real batches still get the operations by
//! path that estimates do without.

use std::collections::HashMap;

use grovedb_costs::{
    storage_cost::{removal::StorageRemovedBytes::NoStorageRemoval, StorageCost},
    OperationCost,
};
use grovedb_merk::estimated_costs::{
    average_case_costs::{
        EstimatedLayerCount::ApproximateElements,
        EstimatedLayerInformation,
        EstimatedLayerSizes::{AllItems, AllSubtrees},
        EstimatedSumTrees::NoSumTrees,
    },
    worst_case_costs::{WorstCaseLayerInformation, WorstCaseLayerInformation::MaxElementsNumber},
};
use grovedb_merk::tree_type::TreeType;
use grovedb_version::version::v5::GROVE_V5;

use crate::batch::estimated_costs::EstimatedCostsType::{AverageCaseCostsType, WorstCaseCostsType};
use crate::{
    batch::{key_info::KeyInfo, KeyInfoPath, QualifiedGroveDbOp},
    Element, GroveDb,
};

fn avg_layers(
    entries: Vec<(Vec<&[u8]>, EstimatedLayerInformation)>,
) -> HashMap<KeyInfoPath, EstimatedLayerInformation> {
    entries
        .into_iter()
        .map(|(p, info)| {
            (
                KeyInfoPath::from_vec(
                    p.into_iter()
                        .map(|s| KeyInfo::KnownKey(s.to_vec()))
                        .collect(),
                ),
                info,
            )
        })
        .collect()
}

fn worst_layers(
    entries: Vec<(Vec<&[u8]>, WorstCaseLayerInformation)>,
) -> HashMap<KeyInfoPath, WorstCaseLayerInformation> {
    entries
        .into_iter()
        .map(|(p, info)| {
            (
                KeyInfoPath::from_vec(
                    p.into_iter()
                        .map(|s| KeyInfo::KnownKey(s.to_vec()))
                        .collect(),
                ),
                info,
            )
        })
        .collect()
}

fn normal_subtrees_layer(n: u32) -> EstimatedLayerInformation {
    EstimatedLayerInformation {
        tree_type: TreeType::NormalTree,
        estimated_layer_count: ApproximateElements(n),
        estimated_layer_sizes: AllSubtrees(8, NoSumTrees, None),
    }
}

fn normal_items_layer(n: u32) -> EstimatedLayerInformation {
    EstimatedLayerInformation {
        tree_type: TreeType::NormalTree,
        estimated_layer_count: ApproximateElements(n),
        estimated_layer_sizes: AllItems(16, 64, None),
    }
}

#[test]
fn estimate_inserted_merks_skips_get_merk_for_newly_inserted_tree() {
    let gv = &GROVE_V5;
    let avg_map = avg_layers(vec![
        (vec![], normal_subtrees_layer(16)),
        (vec![b"root"], normal_subtrees_layer(32)),
        (vec![b"root", b"sub"], normal_items_layer(10)),
    ]);
    let ops_with_insert = vec![
        QualifiedGroveDbOp::insert_only_known_to_not_already_exist_op(
            vec![b"root".to_vec()],
            b"sub".to_vec(),
            Element::empty_tree(),
        ),
        QualifiedGroveDbOp::insert_only_known_to_not_already_exist_op(
            vec![b"root".to_vec(), b"sub".to_vec()],
            b"leaf".to_vec(),
            Element::new_item(b"hello".to_vec()),
        ),
    ];
    let ops_without_insert = vec![
        QualifiedGroveDbOp::insert_only_known_to_not_already_exist_op(
            vec![b"root".to_vec(), b"sub".to_vec()],
            b"leaf".to_vec(),
            Element::new_item(b"hello".to_vec()),
        ),
    ];

    let avg_with = GroveDb::estimated_case_operations_for_batch(
        AverageCaseCostsType(avg_map.clone()),
        ops_with_insert.clone(),
        None,
        |_, _, _| Ok(false),
        |_, _, _| Ok((NoStorageRemoval, NoStorageRemoval)),
        gv,
    );
    let avg_without = GroveDb::estimated_case_operations_for_batch(
        AverageCaseCostsType(avg_map),
        ops_without_insert.clone(),
        None,
        |_, _, _| Ok(false),
        |_, _, _| Ok((NoStorageRemoval, NoStorageRemoval)),
        gv,
    );
    avg_with.value.as_ref().expect("avg_with");
    avg_without.value.as_ref().expect("avg_without");
    assert!(
        avg_with.cost.seek_count < avg_without.cost.seek_count,
        "expected inserted_merks hit to avoid get_merk_at_path seek: with={:?}, without={:?}",
        avg_with.cost,
        avg_without.cost
    );
    assert_eq!(
        avg_with.cost,
        OperationCost {
            seek_count: 53,
            storage_cost: StorageCost {
                added_bytes: 264,
                replaced_bytes: 5680,
                removed_bytes: NoStorageRemoval,
            },
            storage_loaded_bytes: 8322,
            hash_node_calls: 116,
            sinsemilla_hash_calls: 0,
        }
    );

    let worst_map = worst_layers(vec![
        (vec![], MaxElementsNumber(16)),
        (vec![b"root"], MaxElementsNumber(32)),
        (vec![b"root", b"sub"], MaxElementsNumber(10)),
    ]);
    let worst_with = GroveDb::estimated_case_operations_for_batch(
        WorstCaseCostsType(worst_map.clone()),
        ops_with_insert,
        None,
        |_, _, _| Ok(false),
        |_, _, _| Ok((NoStorageRemoval, NoStorageRemoval)),
        gv,
    );
    let worst_without = GroveDb::estimated_case_operations_for_batch(
        WorstCaseCostsType(worst_map),
        ops_without_insert,
        None,
        |_, _, _| Ok(false),
        |_, _, _| Ok((NoStorageRemoval, NoStorageRemoval)),
        gv,
    );
    worst_with.value.as_ref().expect("worst_with");
    worst_without.value.as_ref().expect("worst_without");
    assert!(
        worst_with.cost.seek_count < worst_without.cost.seek_count,
        "expected worst-case inserted_merks hit: with={:?}, without={:?}",
        worst_with.cost,
        worst_without.cost
    );
    assert_eq!(
        worst_with.cost,
        OperationCost {
            seek_count: 760348,
            storage_cost: StorageCost {
                added_bytes: 264,
                replaced_bytes: 4294967295,
                removed_bytes: NoStorageRemoval,
            },
            storage_loaded_bytes: 44532310430,
            hash_node_calls: 88210230,
            sinsemilla_hash_calls: 0,
        }
    );
}

#[test]
fn estimate_base_merk_loaded_once_across_level_zero_and_root_update() {
    let gv = &GROVE_V5;
    let ops = vec![
        QualifiedGroveDbOp::insert_only_known_to_not_already_exist_op(
            vec![],
            b"top_item".to_vec(),
            Element::new_item(b"v0".to_vec()),
        ),
        QualifiedGroveDbOp::insert_only_known_to_not_already_exist_op(
            vec![b"a".to_vec(), b"b".to_vec()],
            b"deep_item".to_vec(),
            Element::new_item(b"v2".to_vec()),
        ),
    ];

    let avg_map = avg_layers(vec![
        (vec![], normal_subtrees_layer(16)),
        (vec![b"a"], normal_subtrees_layer(32)),
        (vec![b"a", b"b"], normal_items_layer(64)),
    ]);
    let avg = GroveDb::estimated_case_operations_for_batch(
        AverageCaseCostsType(avg_map),
        ops.clone(),
        None,
        |_, _, _| Ok(false),
        |_, _, _| Ok((NoStorageRemoval, NoStorageRemoval)),
        gv,
    );
    avg.value.as_ref().expect("avg base_merk_loaded");
    assert_eq!(
        avg.cost,
        OperationCost {
            seek_count: 98,
            storage_cost: StorageCost {
                added_bytes: 314,
                replaced_bytes: 9978,
                removed_bytes: NoStorageRemoval,
            },
            storage_loaded_bytes: 14751,
            hash_node_calls: 210,
            sinsemilla_hash_calls: 0,
        }
    );

    let worst_map = worst_layers(vec![
        (vec![], MaxElementsNumber(16)),
        (vec![b"a"], MaxElementsNumber(32)),
        (vec![b"a", b"b"], MaxElementsNumber(64)),
    ]);
    let worst = GroveDb::estimated_case_operations_for_batch(
        WorstCaseCostsType(worst_map),
        ops,
        None,
        |_, _, _| Ok(false),
        |_, _, _| Ok((NoStorageRemoval, NoStorageRemoval)),
        gv,
    );
    worst.value.as_ref().expect("worst base_merk_loaded");
    assert_eq!(
        worst.cost,
        OperationCost {
            seek_count: 1858593,
            storage_cost: StorageCost {
                added_bytes: 314,
                replaced_bytes: 4294967295,
                removed_bytes: NoStorageRemoval,
            },
            storage_loaded_bytes: 111295531330,
            hash_node_calls: 177096252,
            sinsemilla_hash_calls: 0,
        }
    );
}

#[test]
fn estimate_indexed_tree_bubbles_secondary_axes_to_parent() {
    let gv = &GROVE_V5;
    let indexed_map = avg_layers(vec![
        (vec![], normal_subtrees_layer(8)),
        (vec![b"root"], normal_subtrees_layer(16)),
        (
            vec![b"root", b"idx"],
            EstimatedLayerInformation {
                tree_type: TreeType::ProvableCountIndexedTree,
                estimated_layer_count: ApproximateElements(32),
                estimated_layer_sizes: AllItems(16, 48, None),
            },
        ),
    ]);
    let plain_map = avg_layers(vec![
        (vec![], normal_subtrees_layer(8)),
        (vec![b"root"], normal_subtrees_layer(16)),
        (
            vec![b"root", b"idx"],
            EstimatedLayerInformation {
                tree_type: TreeType::ProvableCountTree,
                estimated_layer_count: ApproximateElements(32),
                estimated_layer_sizes: AllItems(16, 48, None),
            },
        ),
    ]);
    let ops = vec![
        QualifiedGroveDbOp::insert_only_known_to_not_already_exist_op(
            vec![b"root".to_vec(), b"idx".to_vec()],
            b"entry1".to_vec(),
            Element::new_item(b"payload".to_vec()),
        ),
    ];

    let indexed = GroveDb::estimated_case_operations_for_batch(
        AverageCaseCostsType(indexed_map),
        ops.clone(),
        None,
        |_, _, _| Ok(false),
        |_, _, _| Ok((NoStorageRemoval, NoStorageRemoval)),
        gv,
    );
    let plain = GroveDb::estimated_case_operations_for_batch(
        AverageCaseCostsType(plain_map),
        ops,
        None,
        |_, _, _| Ok(false),
        |_, _, _| Ok((NoStorageRemoval, NoStorageRemoval)),
        gv,
    );
    indexed.value.as_ref().expect("indexed estimate");
    plain.value.as_ref().expect("plain estimate");
    assert!(indexed.cost.seek_count > plain.cost.seek_count);
    assert!(indexed.cost.storage_cost.replaced_bytes > plain.cost.storage_cost.replaced_bytes);
    assert_eq!(
        indexed.cost,
        OperationCost {
            seek_count: 93,
            storage_cost: StorageCost {
                added_bytes: 419,
                replaced_bytes: 9823,
                removed_bytes: NoStorageRemoval,
            },
            storage_loaded_bytes: 17422,
            hash_node_calls: 160,
            sinsemilla_hash_calls: 0,
        }
    );
}
