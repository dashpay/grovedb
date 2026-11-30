use crate::error::GroveVersionError;
use crate::version::grovedb_versions::*;
use crate::version::merk_versions::*;
use crate::version::v1::GROVE_V1;
use crate::version::v2::GROVE_V2;
use crate::version::v3::GROVE_V3;
use crate::version::v4::GROVE_V4;
use crate::version::v5::GROVE_V5;
use crate::version::v6::GROVE_V6;
use crate::version::{GroveVersion, GROVE_VERSIONS};
use crate::{TryFromVersioned, TryIntoVersioned};

// ── GroveVersionError tests ──────────────────────────────────────────

#[test]
fn error_unknown_version_mismatch_display() {
    let err = GroveVersionError::UnknownVersionMismatch {
        method: "test_method".to_string(),
        known_versions: vec![0, 1],
        received: 5,
    };
    let msg = format!("{}", err);
    assert!(msg.contains("test_method"));
    assert!(msg.contains("5"));
}

#[test]
fn error_version_not_active_display() {
    let err = GroveVersionError::VersionNotActive {
        method: "inactive_method".to_string(),
        known_versions: vec![0],
    };
    let msg = format!("{}", err);
    assert!(msg.contains("inactive_method"));
    assert!(msg.contains("not active"));
}

#[test]
fn error_debug_formatting() {
    let err = GroveVersionError::UnknownVersionMismatch {
        method: "debug_test".to_string(),
        known_versions: vec![0],
        received: 99,
    };
    let debug = format!("{:?}", err);
    assert!(debug.contains("UnknownVersionMismatch"));
    assert!(debug.contains("debug_test"));
}

#[test]
fn error_version_not_active_debug() {
    let err = GroveVersionError::VersionNotActive {
        method: "my_method".to_string(),
        known_versions: vec![0, 1, 2],
    };
    let debug = format!("{:?}", err);
    assert!(debug.contains("VersionNotActive"));
    assert!(debug.contains("my_method"));
}

/// The grove versions that are listed before the sixth: those whose writes
/// carry to the root of the grove.
fn before_v6() -> &'static [GroveVersion] {
    let listed = GROVE_VERSIONS.len();
    &GROVE_VERSIONS[..listed - 1]
}

// ── GroveVersion::first() and latest() ───────────────────────────────

#[test]
fn grove_version_first_returns_v1() {
    let first = GroveVersion::first();
    assert_eq!(first.protocol_version, GROVE_V1.protocol_version);
}

#[test]
fn grove_version_latest_returns_v6() {
    let latest = GroveVersion::latest();
    assert_eq!(latest.protocol_version, GROVE_V6.protocol_version);
}

#[test]
fn grove_versions_count() {
    assert_eq!(GROVE_VERSIONS.len(), 6);
}

#[test]
fn v6_matches_v5_apart_from_its_gates() {
    // GROVE_V6 starts as GROVE_V5. A gate added to V6 flips its slot back
    // here, so this test lists every slot V6 changes: the cost rules of
    // stop points and finalize, and the estimates that follow them.
    let mut v6_as_v5 = GROVE_V6.clone();
    v6_as_v5.protocol_version = GROVE_V5.protocol_version;
    v6_as_v5.merk_versions.cost_model.propagation = 0;
    v6_as_v5.grovedb_versions.apply_batch.indexed_mirror_row_key = 0;
    let average = &mut v6_as_v5.merk_versions.average_case_costs;
    average.add_average_case_merk_propagate = GROVE_V5
        .merk_versions
        .average_case_costs
        .add_average_case_merk_propagate;
    average.sum_tree_estimated_size = GROVE_V5
        .merk_versions
        .average_case_costs
        .sum_tree_estimated_size;
    average.value_with_feature_and_flags_size = GROVE_V5
        .merk_versions
        .average_case_costs
        .value_with_feature_and_flags_size;
    average.subtree_with_feature_and_flags_size = 0;
    v6_as_v5
        .merk_versions
        .worst_case_costs
        .add_worst_case_merk_propagate = 0;
    let operations = &mut v6_as_v5.grovedb_versions.operations;
    operations.average_case.add_average_case_get_merk_at_path = 0;
    operations.average_case.average_case_merk_insert_element = GROVE_V5
        .grovedb_versions
        .operations
        .average_case
        .average_case_merk_insert_element;
    operations.average_case.average_case_merk_replace_element = 0;
    operations.average_case.average_case_merk_patch_element = 0;
    operations.average_case.average_case_merk_delete_tree = 0;
    operations
        .average_case
        .average_case_indexed_secondary_mirror = 0;
    operations.average_case.average_case_layer_key_size = 0;
    operations
        .average_case
        .average_case_backward_references_fan_out = GROVE_V5
        .grovedb_versions
        .operations
        .average_case
        .average_case_backward_references_fan_out;
    operations.worst_case.add_worst_case_get_merk_at_path = 0;
    operations.worst_case.worst_case_merk_insert_element = GROVE_V5
        .grovedb_versions
        .operations
        .worst_case
        .worst_case_merk_insert_element;
    operations.worst_case.worst_case_merk_replace_element = 0;
    operations.worst_case.worst_case_merk_patch_element = 0;
    assert_eq!(format!("{v6_as_v5:?}"), format!("{GROVE_V5:?}"));
}

#[test]
fn v6_is_looked_up_by_its_protocol_version_alone() {
    // A grove version is looked up through the list: its first, its last,
    // and the one of a given protocol version. GROVE_V6 is the last, and
    // the one of protocol version 6 and of no other.
    let v6 = format!("{GROVE_V6:?}");
    for protocol_version in 0..=GROVE_V6.protocol_version + 10 {
        let found = GROVE_VERSIONS
            .iter()
            .find(|v| v.protocol_version == protocol_version);
        match found {
            Some(found) if protocol_version == GROVE_V6.protocol_version => {
                assert_eq!(format!("{found:?}"), v6);
            }
            Some(found) => assert_ne!(format!("{found:?}"), v6, "{protocol_version}"),
            None => assert_ne!(protocol_version, GROVE_V6.protocol_version),
        }
    }
    assert_eq!(format!("{:?}", GroveVersion::latest()), v6);
    assert_ne!(format!("{:?}", GroveVersion::first()), v6);
}

#[test]
fn stop_point_cost_rules_are_gated_to_v6() {
    // Every grove version before the sixth charges a write every level up
    // to the root of the grove: a change of this slot there changes a
    // tracked cost of a released version.
    for v in before_v6() {
        assert_eq!(
            v.merk_versions.cost_model.propagation, 0,
            "{}",
            v.protocol_version
        );
    }
    assert_eq!(GROVE_V6.merk_versions.cost_model.propagation, 1);
    assert_eq!(GROVE_V6.protocol_version, 6);
}

#[test]
fn the_estimates_of_one_level_are_gated_to_v6() {
    // A write that stops at a stop point is estimated by its own level
    // alone, so that level's estimate has to hold by itself. The released
    // versions keep the estimates they were admitted with.
    for v in [&GROVE_V3, &GROVE_V4, &GROVE_V5] {
        let average = &v.merk_versions.average_case_costs;
        assert_eq!(average.add_average_case_merk_propagate, 2);
        assert_eq!(average.sum_tree_estimated_size, 2);
        assert_eq!(average.value_with_feature_and_flags_size, 1);
        assert_eq!(average.subtree_with_feature_and_flags_size, 0);
    }
    for v in before_v6() {
        assert_eq!(
            v.merk_versions
                .worst_case_costs
                .add_worst_case_merk_propagate,
            0
        );
    }
    let merk = &GROVE_V6.merk_versions;
    assert_eq!(merk.average_case_costs.add_average_case_merk_propagate, 3);
    assert_eq!(merk.average_case_costs.sum_tree_estimated_size, 3);
    assert_eq!(merk.average_case_costs.value_with_feature_and_flags_size, 2);
    assert_eq!(
        merk.average_case_costs.subtree_with_feature_and_flags_size,
        1
    );
    assert_eq!(merk.worst_case_costs.add_worst_case_merk_propagate, 1);
    // The rest of the average-case slots are those of version 5.
    let mut average = merk.average_case_costs.clone();
    average.add_average_case_merk_propagate = 2;
    average.sum_tree_estimated_size = 2;
    average.value_with_feature_and_flags_size = 1;
    average.subtree_with_feature_and_flags_size = 0;
    assert_eq!(
        format!("{average:?}"),
        format!("{:?}", GROVE_V5.merk_versions.average_case_costs)
    );
}

#[test]
fn v6_is_listed_last() {
    // Listing it makes it `GroveVersion::latest()`, which every caller that
    // names no version runs on: a write of it stops at a stop point, and a
    // root hash, a proof and a commit are of a finalized transaction.
    let listed: Vec<u32> = GROVE_VERSIONS.iter().map(|v| v.protocol_version).collect();
    assert_eq!(listed, [1, 2, 3, 4, 5, 6]);
    assert_eq!(
        GroveVersion::latest().protocol_version,
        GROVE_V6.protocol_version
    );
    assert_eq!(before_v6().len(), 5);
}

#[test]
fn the_open_estimates_follow_the_propagation_slot() {
    // The estimate of an open has the read of the host exactly where the
    // open makes it.
    for v in GROVE_VERSIONS.iter().chain([&GROVE_V6]) {
        let propagation = v.merk_versions.cost_model.propagation;
        let operations = &v.grovedb_versions.operations;
        assert_eq!(
            operations.average_case.add_average_case_get_merk_at_path, propagation,
            "{}",
            v.protocol_version
        );
        assert_eq!(
            operations.worst_case.add_worst_case_get_merk_at_path, propagation,
            "{}",
            v.protocol_version
        );
    }
}

#[test]
fn the_finalize_estimates_are_at_their_first_version() {
    for v in GROVE_VERSIONS.iter().chain([&GROVE_V6]) {
        let operations = &v.grovedb_versions.operations;
        assert_eq!(operations.average_case.average_case_finalize, 0);
        assert_eq!(operations.worst_case.worst_case_finalize, 0);
        assert_eq!(
            v.merk_versions
                .average_case_costs
                .add_average_case_merk_finalize,
            0
        );
        assert_eq!(
            v.merk_versions
                .worst_case_costs
                .add_worst_case_merk_finalize,
            0
        );
    }
}

#[test]
fn v5_matches_v4_apart_from_its_gates() {
    // GROVE_V5 starts as GROVE_V4. A gate added to V5 flips its slot back
    // here, so this test lists every slot V5 changes.
    let mut v5_as_v4 = GROVE_V5.clone();
    v5_as_v4.protocol_version = GROVE_V4.protocol_version;
    let operations = &mut v5_as_v4.grovedb_versions.operations;
    operations.private_document_store.get_range = 0;
    operations.private_document_store.range_proof = 0;
    operations.average_case.average_case_merk_insert_element = 0;
    operations.worst_case.worst_case_merk_insert_element = 0;
    operations.proof.count_offset_reference_empty_tree_rows = 0;
    operations.proof.instance_cap_layer_truncation = 0;
    operations.proof.unreported_empty_tree_row_charge = 0;
    operations.proof.subquery_descent_on_key = 0;
    operations
        .insert
        .provable_count_provable_big_sum_tree_creation = 0;
    operations.insert.big_sum_tree_twins_creation = 0;
    operations.insert.convert_to_big_sum_tree = 0;
    operations.indexed_axis.big_sum_axis = 0;
    operations.indexed_axis.reconcile_secondaries = 0;
    v5_as_v4.grovedb_versions.element.path_query_push =
        GROVE_V4.grovedb_versions.element.path_query_push;
    v5_as_v4.grovedb_versions.element.delete = 0;
    v5_as_v4
        .grovedb_versions
        .element
        .delete_with_sectioned_removal_bytes = 0;
    v5_as_v4
        .grovedb_versions
        .element
        .delete_into_batch_operations = 0;
    let path_query_methods = &mut v5_as_v4.grovedb_versions.path_query_methods;
    path_query_methods.merge = GROVE_V4.grovedb_versions.path_query_methods.merge;
    path_query_methods.per_instance_query_offsets = 0;
    v5_as_v4.grovedb_versions.apply_batch.keyless_append_repeats = 0;
    v5_as_v4
        .grovedb_versions
        .apply_batch
        .same_key_tree_type_conflict = 0;
    v5_as_v4
        .grovedb_versions
        .apply_batch
        .tree_insert_above_emptied_level = 0;
    v5_as_v4
        .grovedb_versions
        .apply_batch
        .indexed_mirror_entry_read = 0;
    v5_as_v4
        .grovedb_versions
        .apply_batch
        .filled_tree_insert_checks = 0;
    v5_as_v4.merk_versions.tree.just_in_time_value_update =
        GROVE_V4.merk_versions.tree.just_in_time_value_update;
    assert_eq!(format!("{v5_as_v4:?}"), format!("{GROVE_V4:?}"));
}

#[test]
fn provable_count_provable_big_sum_tree_creation_is_gated_to_v5() {
    // GROVE_V1..GROVE_V4 as released do not know the element: creating it
    // there would write a value a node on a released build cannot read.
    for v in [&GROVE_V1, &GROVE_V2, &GROVE_V3, &GROVE_V4] {
        assert_eq!(
            v.grovedb_versions
                .operations
                .insert
                .provable_count_provable_big_sum_tree_creation,
            0,
            "v{}",
            v.protocol_version
        );
    }
    assert_eq!(
        GROVE_V5
            .grovedb_versions
            .operations
            .insert
            .provable_count_provable_big_sum_tree_creation,
        1
    );
}

#[test]
fn instance_cap_layer_truncation_is_gated_to_v5() {
    // GROVE_V4 as GroveDB 6.1.1 shipped it proves a layer with subquery
    // branches under a per-instance cap in full, and its verifier refuses a
    // truncated one: turning the truncation on there would change the proofs
    // a live protocol version emits and accepts.
    for v in [&GROVE_V1, &GROVE_V2, &GROVE_V3, &GROVE_V4] {
        assert_eq!(
            v.grovedb_versions
                .operations
                .proof
                .instance_cap_layer_truncation,
            0,
            "v{}",
            v.protocol_version
        );
    }
    assert_eq!(
        GROVE_V5
            .grovedb_versions
            .operations
            .proof
            .instance_cap_layer_truncation,
        1
    );
}

#[test]
fn same_key_tree_type_conflict_is_gated_to_v5() {
    // GROVE_V4 as GroveDB 6.1.1 shipped it applies a batch inserting trees of
    // different tree types at one key (consistency check disabled), and Dash
    // Platform 5.0 runs it: refusing the batch there would change what a
    // live protocol version accepts.
    for v in [&GROVE_V1, &GROVE_V2, &GROVE_V3, &GROVE_V4] {
        assert_eq!(
            v.grovedb_versions.apply_batch.same_key_tree_type_conflict, 0,
            "v{}",
            v.protocol_version
        );
    }
    assert_eq!(
        GROVE_V5
            .grovedb_versions
            .apply_batch
            .same_key_tree_type_conflict,
        1
    );
}

#[test]
fn filled_tree_insert_checks_are_gated_to_v5() {
    // GROVE_V4 as GroveDB 6.1.1 shipped it applies a batch that creates a
    // tree and writes into it without the checks the insert alone meets, and
    // Dash Platform 5.0 runs it: refusing the batch there would change what
    // a live protocol version accepts.
    for v in [&GROVE_V1, &GROVE_V2, &GROVE_V3, &GROVE_V4] {
        assert_eq!(
            v.grovedb_versions.apply_batch.filled_tree_insert_checks, 0,
            "v{}",
            v.protocol_version
        );
    }
    assert_eq!(
        GROVE_V5
            .grovedb_versions
            .apply_batch
            .filled_tree_insert_checks,
        1
    );
}

#[test]
fn private_document_store_range_slots_are_gated_to_v5() {
    // GroveDB 6.1.1 shipped GROVE_V4 without a store's range read or range
    // proofs, and Dash Platform 5.0 runs it: turning either on in V4 would
    // change what a live protocol version accepts.
    for v in [&GROVE_V1, &GROVE_V2, &GROVE_V3, &GROVE_V4] {
        let pds = &v.grovedb_versions.operations.private_document_store;
        assert_eq!(pds.get_range, 0, "v{}", v.protocol_version);
        assert_eq!(pds.range_proof, 0, "v{}", v.protocol_version);
    }
    let pds = &GROVE_V5.grovedb_versions.operations.private_document_store;
    assert_eq!(pds.get_range, 1);
    assert_eq!(pds.range_proof, 1);
}

#[test]
fn store_creation_estimates_are_gated_to_v5() {
    // The insert estimators price a store's creation as its apply does from
    // GROVE_V5; V1..V4 keep the estimates they shipped with, which are the
    // admission bound historical blocks replay against.
    for v in [&GROVE_V1, &GROVE_V2, &GROVE_V3, &GROVE_V4] {
        let operations = &v.grovedb_versions.operations;
        assert_eq!(
            operations.average_case.average_case_merk_insert_element, 0,
            "v{}",
            v.protocol_version
        );
        assert_eq!(
            operations.worst_case.worst_case_merk_insert_element, 0,
            "v{}",
            v.protocol_version
        );
    }
    let operations = &GROVE_V5.grovedb_versions.operations;
    assert_eq!(operations.average_case.average_case_merk_insert_element, 1);
    assert_eq!(operations.worst_case.worst_case_merk_insert_element, 1);
}

#[test]
fn private_document_store_slots_are_gated_to_v4() {
    // The PrivateDocumentStore family fails closed on every released
    // version: all slots must be 0 on V1..V3 and 1 on V4. Changing a V1..V3
    // value would retroactively enable (or a V4 value disable) the element
    // type on a live protocol version — a consensus break.
    for v in [&GROVE_V1, &GROVE_V2, &GROVE_V3] {
        let pds = &v.grovedb_versions.operations.private_document_store;
        assert_eq!(pds.element_creation, 0, "v{}", v.protocol_version);
        assert_eq!(pds.insert, 0, "v{}", v.protocol_version);
        assert_eq!(pds.get_value, 0, "v{}", v.protocol_version);
        assert_eq!(pds.count, 0, "v{}", v.protocol_version);
    }
    let pds = &GROVE_V4.grovedb_versions.operations.private_document_store;
    assert_eq!(pds.element_creation, 1);
    assert_eq!(pds.insert, 1);
    assert_eq!(pds.get_value, 1);
    assert_eq!(pds.count, 1);
}

#[test]
fn flat_drop_slots_are_gated_to_v4() {
    // The flat-subtree drop family (issue #848) fails closed on every
    // released version: all slots must be 0 on V1..V3 and 1 on V4.
    // Changing a V1..V3 value would retroactively enable an O(1) drop of
    // populated subtrees on a live protocol version — a consensus break.
    for v in [&GROVE_V1, &GROVE_V2, &GROVE_V3] {
        let flat_drop = &v.grovedb_versions.operations.flat_drop;
        assert_eq!(flat_drop.drop_flat_subtree, 0, "v{}", v.protocol_version);
        assert_eq!(
            flat_drop.batch_delete_tree_drop_flat, 0,
            "v{}",
            v.protocol_version
        );
    }
    let flat_drop = &GROVE_V4.grovedb_versions.operations.flat_drop;
    assert_eq!(flat_drop.drop_flat_subtree, 1);
    assert_eq!(flat_drop.batch_delete_tree_drop_flat, 1);
}

#[test]
fn grove_versions_ordered_by_protocol_version() {
    for window in GROVE_VERSIONS.windows(2) {
        assert!(window[0].protocol_version < window[1].protocol_version);
    }
}

// ── Version constant field differences (V1 vs V2) ────────────────────

#[test]
fn v1_protocol_version_is_one() {
    assert_eq!(GROVE_V1.protocol_version, 1);
}

#[test]
fn v2_protocol_version_is_two() {
    assert_eq!(GROVE_V2.protocol_version, 2);
}

#[test]
fn v2_has_updated_get_optional_from_storage() {
    assert_eq!(
        GROVE_V1.grovedb_versions.element.get_optional_from_storage,
        0
    );
    assert_eq!(
        GROVE_V2.grovedb_versions.element.get_optional_from_storage,
        1
    );
}

#[test]
fn v2_has_updated_average_case_merk_replace_tree() {
    assert_eq!(
        GROVE_V1
            .grovedb_versions
            .operations
            .average_case
            .average_case_merk_replace_tree,
        0
    );
    assert_eq!(
        GROVE_V2
            .grovedb_versions
            .operations
            .average_case
            .average_case_merk_replace_tree,
        1
    );
}

#[test]
fn v2_has_updated_merk_average_case_costs() {
    assert_eq!(
        GROVE_V1
            .merk_versions
            .average_case_costs
            .add_average_case_merk_propagate,
        0
    );
    assert_eq!(
        GROVE_V2
            .merk_versions
            .average_case_costs
            .add_average_case_merk_propagate,
        1
    );
    assert_eq!(
        GROVE_V1
            .merk_versions
            .average_case_costs
            .sum_tree_estimated_size,
        0
    );
    assert_eq!(
        GROVE_V2
            .merk_versions
            .average_case_costs
            .sum_tree_estimated_size,
        1
    );
}

#[test]
fn v4_uses_fixed_basic_to_sectioned_storage_removal_addition() {
    // v1..v3 are live on mainnet with the legacy (default-section-dropping)
    // removal arithmetic; only v4+ activates the fix. A `1` on any earlier
    // version would change replayed historical costs.
    assert_eq!(
        GROVE_V1
            .grovedb_versions
            .storage_costs
            .add_basic_storage_removal_to_sectioned_storage_removal,
        0
    );
    assert_eq!(
        GROVE_V2
            .grovedb_versions
            .storage_costs
            .add_basic_storage_removal_to_sectioned_storage_removal,
        0
    );
    assert_eq!(
        GROVE_V3
            .grovedb_versions
            .storage_costs
            .add_basic_storage_removal_to_sectioned_storage_removal,
        0
    );
    assert_eq!(
        GROVE_V4
            .grovedb_versions
            .storage_costs
            .add_basic_storage_removal_to_sectioned_storage_removal,
        1
    );
}

// ── Default trait for version structs ─────────────────────────────────

#[test]
fn grove_version_default() {
    let v = GroveVersion::default();
    assert_eq!(v.protocol_version, 0);
}

#[test]
fn grovedb_versions_default() {
    let v = GroveDBVersions::default();
    assert_eq!(v.apply_batch.apply_batch, 0);
    assert_eq!(v.element.get, 0);
    assert_eq!(v.operations.get.get, 0);
}

#[test]
fn merk_versions_default() {
    let v = MerkVersions::default();
    assert_eq!(v.average_case_costs.add_average_case_merk_propagate, 0);
    assert_eq!(v.average_case_costs.sum_tree_estimated_size, 0);
}

#[test]
fn grovedb_operations_all_sub_structs_default() {
    let _ = GroveDBOperationsGetVersions::default();
    let _ = GroveDBOperationsInsertVersions::default();
    let _ = GroveDBOperationsDeleteVersions::default();
    let _ = GroveDBOperationsDeleteUpTreeVersions::default();
    let _ = GroveDBOperationsQueryVersions::default();
    let _ = GroveDBOperationsProofVersions::default();
    let _ = GroveDBOperationsAverageCaseVersions::default();
    let _ = GroveDBOperationsWorstCaseVersions::default();
    let _ = GroveDBPathQueryMethodVersions::default();
    let _ = GroveDBReplicationVersions::default();
    let _ = GroveDBApplyBatchVersions::default();
    let _ = GroveDBElementMethodVersions::default();
    let _ = MerkAverageCaseCostsVersions::default();
}

// ── Clone trait for version structs ───────────────────────────────────

#[test]
fn grove_version_clone() {
    let v = GroveVersion::latest();
    let cloned = v.clone();
    assert_eq!(cloned.protocol_version, v.protocol_version);
}

#[test]
fn grovedb_versions_clone() {
    let v = GroveDBVersions::default();
    let cloned = v.clone();
    assert_eq!(cloned.element.get, v.element.get);
}

#[test]
fn merk_versions_clone() {
    let v = MerkVersions::default();
    let cloned = v.clone();
    assert_eq!(
        cloned.average_case_costs.sum_tree_estimated_size,
        v.average_case_costs.sum_tree_estimated_size
    );
}

// ── Debug trait for version structs ───────────────────────────────────

#[test]
fn grove_version_debug() {
    let debug = format!("{:?}", GroveVersion::latest());
    assert!(debug.contains("GroveVersion"));
    assert!(debug.contains("protocol_version"));
}

#[test]
fn grovedb_versions_debug() {
    let debug = format!("{:?}", GroveDBVersions::default());
    assert!(debug.contains("GroveDBVersions"));
}

// ── TryFromVersioned / TryIntoVersioned blanket impls ────────────────

#[test]
fn try_from_versioned_delegates_to_try_from() {
    let grove_version = GroveVersion::latest();
    let result: Result<u32, _> = TryFromVersioned::try_from_versioned(42u64, grove_version);
    assert_eq!(result.unwrap(), 42u32);
}

#[test]
fn try_from_versioned_error_on_overflow() {
    let grove_version = GroveVersion::latest();
    let result: Result<u32, _> = TryFromVersioned::try_from_versioned(u64::MAX, grove_version);
    assert!(result.is_err());
}

#[test]
fn try_into_versioned_delegates_to_try_from_versioned() {
    let grove_version = GroveVersion::latest();
    let result: Result<u32, _> = 100u64.try_into_versioned(grove_version);
    assert_eq!(result.unwrap(), 100u32);
}

#[test]
fn try_into_versioned_error_on_overflow() {
    let grove_version = GroveVersion::latest();
    let result: Result<u32, _> = u64::MAX.try_into_versioned(grove_version);
    assert!(result.is_err());
}

// ── Macro tests: check_grovedb_v0 ────────────────────────────────────

fn grovedb_v0_check(version: u16) -> Result<(), GroveVersionError> {
    check_grovedb_v0!("test_grovedb_v0", version);
    Ok(())
}

#[test]
fn check_grovedb_v0_passes_on_zero() {
    assert!(grovedb_v0_check(0).is_ok());
}

#[test]
fn check_grovedb_v0_fails_on_nonzero() {
    let err = grovedb_v0_check(1).unwrap_err();
    match err {
        GroveVersionError::UnknownVersionMismatch {
            method,
            known_versions,
            received,
        } => {
            assert_eq!(method, "test_grovedb_v0");
            assert_eq!(known_versions, vec![0]);
            assert_eq!(received, 1);
        }
        _ => panic!("Expected UnknownVersionMismatch"),
    }
}

#[test]
fn check_grovedb_v0_fails_on_large_version() {
    assert!(grovedb_v0_check(u16::MAX).is_err());
}

// ── Macro tests: check_merk_v0 ──────────────────────────────────────

fn merk_v0_check(version: u16) -> Result<(), GroveVersionError> {
    check_merk_v0!("test_merk_v0", version);
    Ok(())
}

#[test]
fn check_merk_v0_passes_on_zero() {
    assert!(merk_v0_check(0).is_ok());
}

#[test]
fn check_merk_v0_fails_on_nonzero() {
    let err = merk_v0_check(2).unwrap_err();
    match err {
        GroveVersionError::UnknownVersionMismatch {
            method,
            known_versions,
            received,
        } => {
            assert_eq!(method, "test_merk_v0");
            assert_eq!(known_versions, vec![0]);
            assert_eq!(received, 2);
        }
        _ => panic!("Expected UnknownVersionMismatch"),
    }
}

// ── Macro tests: check_grovedb_v0_or_v1 ─────────────────────────────

fn grovedb_v0_or_v1_check(version: u16) -> Result<u16, GroveVersionError> {
    let v = check_grovedb_v0_or_v1!("test_v0_or_v1", version);
    Ok(v)
}

#[test]
fn check_grovedb_v0_or_v1_passes_on_zero() {
    assert_eq!(grovedb_v0_or_v1_check(0).unwrap(), 0);
}

#[test]
fn check_grovedb_v0_or_v1_passes_on_one() {
    assert_eq!(grovedb_v0_or_v1_check(1).unwrap(), 1);
}

#[test]
fn check_grovedb_v0_or_v1_fails_on_two() {
    let err = grovedb_v0_or_v1_check(2).unwrap_err();
    match err {
        GroveVersionError::UnknownVersionMismatch {
            method,
            known_versions,
            received,
        } => {
            assert_eq!(method, "test_v0_or_v1");
            assert_eq!(known_versions, vec![0, 1]);
            assert_eq!(received, 2);
        }
        _ => panic!("Expected UnknownVersionMismatch"),
    }
}

#[test]
fn check_grovedb_v0_or_v1_fails_on_max() {
    assert!(grovedb_v0_or_v1_check(u16::MAX).is_err());
}

// ── Macro tests: check_grovedb_v0_with_cost ──────────────────────────

fn grovedb_v0_with_cost_check(version: u16) -> grovedb_costs::CostResult<(), GroveVersionError> {
    check_grovedb_v0_with_cost!("test_grovedb_v0_cost", version);
    grovedb_costs::CostContext {
        value: Ok(()),
        cost: Default::default(),
    }
}

#[test]
fn check_grovedb_v0_with_cost_passes_on_zero() {
    let result = grovedb_v0_with_cost_check(0);
    assert!(result.value.is_ok());
}

#[test]
fn check_grovedb_v0_with_cost_fails_on_nonzero() {
    let result = grovedb_v0_with_cost_check(3);
    assert!(result.value.is_err());
}

// ── Macro tests: check_merk_v0_with_cost ─────────────────────────────

fn merk_v0_with_cost_check(version: u16) -> grovedb_costs::CostResult<(), GroveVersionError> {
    check_merk_v0_with_cost!("test_merk_v0_cost", version);
    grovedb_costs::CostContext {
        value: Ok(()),
        cost: Default::default(),
    }
}

#[test]
fn check_merk_v0_with_cost_passes_on_zero() {
    let result = merk_v0_with_cost_check(0);
    assert!(result.value.is_ok());
}

#[test]
fn check_merk_v0_with_cost_fails_on_nonzero() {
    let result = merk_v0_with_cost_check(7);
    assert!(result.value.is_err());
}

// ── Comprehensive version field verification ─────────────────────────

#[test]
fn v1_all_grovedb_operation_versions_are_zero() {
    let ops = &GROVE_V1.grovedb_versions.operations;
    assert_eq!(ops.get.get, 0);
    assert_eq!(ops.get.follow_reference, 0);
    assert_eq!(ops.get.is_empty_tree, 0);
    assert_eq!(ops.insert.insert, 0);
    assert_eq!(ops.insert.insert_if_changed_value, 0);
    assert_eq!(ops.delete.delete, 0);
    assert_eq!(ops.delete.clear_subtree, 0);
    assert_eq!(ops.delete_up_tree.delete_up_tree_while_empty, 0);
    assert_eq!(ops.query.query, 0);
    assert_eq!(ops.query.query_sums, 0);
    assert_eq!(ops.proof.prove_query, 0);
    assert_eq!(ops.proof.verify_query, 0);
    assert_eq!(ops.average_case.add_average_case_get_merk_at_path, 0);
    assert_eq!(ops.worst_case.add_worst_case_get_merk_at_path, 0);
}

#[test]
fn v1_all_element_versions_are_zero() {
    let elem = &GROVE_V1.grovedb_versions.element;
    assert_eq!(elem.delete, 0);
    assert_eq!(elem.get, 0);
    assert_eq!(elem.insert, 0);
    assert_eq!(elem.serialize, 0);
    assert_eq!(elem.deserialize, 0);
    assert_eq!(elem.get_optional_from_storage, 0);
    assert_eq!(elem.insert_reference, 0);
    assert_eq!(elem.insert_subtree, 0);
}

#[test]
fn v1_path_query_methods_all_zero() {
    let pq = &GROVE_V1.grovedb_versions.path_query_methods;
    assert_eq!(pq.terminal_keys, 0);
    assert_eq!(pq.merge, 0);
    assert_eq!(pq.query_items_at_path, 0);
    assert_eq!(pq.should_add_parent_tree_at_path, 0);
}

#[test]
fn terminal_keys_is_legacy_until_v4() {
    // Per-item conditional resolution (issue #689) activates at GROVE_V4;
    // v1-v3 are live in production and must keep the legacy walk.
    for v in [&GROVE_V1, &GROVE_V2, &GROVE_V3] {
        assert_eq!(v.grovedb_versions.path_query_methods.terminal_keys, 0);
    }
    assert_eq!(
        GROVE_V4.grovedb_versions.path_query_methods.terminal_keys,
        1
    );
}

#[test]
fn delete_internal_on_transaction_is_legacy_until_v4() {
    // Reusing the already-open parent Merk for non-empty child tree deletes
    // (issue #686) activates at GROVE_V4; v1-v3 are live in production and
    // must keep the legacy reopen labeled with the child's tree type.
    // GROVE_V4 selects v2: automatic backward-reference maintenance. Explicit
    // Skip calls run the v1 parent-reuse body.
    for v in [&GROVE_V1, &GROVE_V2, &GROVE_V3] {
        assert_eq!(
            v.grovedb_versions
                .operations
                .delete
                .delete_internal_on_transaction,
            0
        );
    }
    assert_eq!(
        GROVE_V4
            .grovedb_versions
            .operations
            .delete
            .delete_internal_on_transaction,
        2
    );
}

#[test]
fn backward_references_flows_activate_at_v4() {
    // The backward-references feature (PR #345) gates on GROVE_V4: the
    // insert router (v1), the delete router (v2, above), the batch
    // maintenance slot (v1), and the element-level insert_if_changed_value
    // Merk-read variant (v1). All shipped versions stay at 0.
    for v in [&GROVE_V1, &GROVE_V2, &GROVE_V3] {
        assert_eq!(
            v.grovedb_versions.operations.insert.insert_on_transaction,
            0
        );
        assert_eq!(
            v.grovedb_versions
                .apply_batch
                .backward_references_maintenance,
            0
        );
        assert_eq!(v.grovedb_versions.element.insert_if_changed_value, 0);
    }
    assert_eq!(
        GROVE_V4
            .grovedb_versions
            .apply_batch
            .backward_references_maintenance,
        1
    );
    assert_eq!(
        GROVE_V4
            .grovedb_versions
            .operations
            .insert
            .insert_on_transaction,
        1
    );
    assert_eq!(GROVE_V4.grovedb_versions.element.insert_if_changed_value, 1);
}

#[test]
fn v1_replication_all_zero() {
    let rep = &GROVE_V1.grovedb_versions.replication;
    assert_eq!(rep.get_subtrees_metadata, 0);
    assert_eq!(rep.fetch_chunk, 0);
    assert_eq!(rep.start_snapshot_syncing, 0);
    assert_eq!(rep.apply_chunk, 0);
}

#[test]
fn v1_apply_batch_all_zero() {
    let ab = &GROVE_V1.grovedb_versions.apply_batch;
    assert_eq!(ab.apply_batch_structure, 0);
    assert_eq!(ab.apply_body, 0);
    assert_eq!(ab.continue_partial_apply_body, 0);
    assert_eq!(ab.apply_operations_without_batching, 0);
    assert_eq!(ab.apply_batch, 0);
    assert_eq!(ab.apply_partial_batch, 0);
    assert_eq!(ab.open_batch_transactional_merk_at_path, 0);
    assert_eq!(ab.open_batch_merk_at_path, 0);
    assert_eq!(ab.apply_batch_with_element_flags_update, 0);
    assert_eq!(ab.apply_partial_batch_with_element_flags_update, 0);
    assert_eq!(ab.estimated_case_operations_for_batch, 0);
}

#[test]
fn v2_unchanged_fields_remain_zero() {
    let v2 = &GROVE_V2;
    assert_eq!(v2.grovedb_versions.element.get, 0);
    assert_eq!(v2.grovedb_versions.element.insert, 0);
    assert_eq!(v2.grovedb_versions.element.delete, 0);
    assert_eq!(v2.grovedb_versions.operations.get.get, 0);
    assert_eq!(v2.grovedb_versions.operations.insert.insert, 0);
    assert_eq!(v2.grovedb_versions.operations.delete.delete, 0);
    assert_eq!(v2.grovedb_versions.operations.query.query, 0);
    assert_eq!(v2.grovedb_versions.operations.proof.prove_query, 0);
    assert_eq!(
        v2.grovedb_versions
            .operations
            .worst_case
            .add_worst_case_get_merk_at_path,
        0
    );
}

// ── Re-exported versioned_feature_core types ─────────────────────────

#[test]
fn feature_version_bounds_check_version() {
    use crate::version::FeatureVersionBounds;
    let bounds = FeatureVersionBounds {
        min_version: 0,
        max_version: 2,
        default_current_version: 1,
    };
    assert!(bounds.check_version(0));
    assert!(bounds.check_version(1));
    assert!(bounds.check_version(2));
    assert!(!bounds.check_version(3));
}

#[test]
fn feature_version_bounds_default() {
    use crate::version::FeatureVersionBounds;
    let bounds = FeatureVersionBounds::default();
    assert_eq!(bounds.min_version, 0);
    assert_eq!(bounds.max_version, 0);
    assert_eq!(bounds.default_current_version, 0);
    assert!(bounds.check_version(0));
    assert!(!bounds.check_version(1));
}

// ── MMR cost version table ───────────────────────────────────────────

/// The MMR hash charges are consensus-visible through fees, so which version
/// each protocol version selects is pinned here rather than left to whoever
/// edits a version constant next. V1..V3 are released and must stay on the
/// shipped accounting; the corrected charges arrive with V4.
#[test]
fn mmr_cost_versions_are_pinned_per_protocol_version() {
    for (name, version) in [
        ("GROVE_V1", &GROVE_V1),
        ("GROVE_V2", &GROVE_V2),
        ("GROVE_V3", &GROVE_V3),
    ] {
        let cost = &version.mmr_versions.cost;
        assert_eq!(cost.push, 0, "{name} must keep the shipped push charge");
        assert_eq!(
            cost.get_root, 0,
            "{name} must keep the shipped get_root charge"
        );
        assert_eq!(
            cost.gen_proof, 0,
            "{name} must keep the shipped gen_proof charge"
        );
    }

    let cost = &GROVE_V4.mmr_versions.cost;
    assert_eq!(cost.push, 1, "GROVE_V4 charges push merges");
    assert_eq!(cost.get_root, 1, "GROVE_V4 charges get_root bagging");
    assert_eq!(cost.gen_proof, 1, "GROVE_V4 charges gen_proof bagging");
}

/// `GroveVersion::first()` is what the unversioned MMR entry points delegate
/// to, so it has to be the shipped accounting — otherwise every caller that
/// predates the gate would silently pick up the new charges.
#[test]
fn grove_version_first_selects_shipped_mmr_costs() {
    let cost = &GroveVersion::first().mmr_versions.cost;
    assert_eq!(cost.push, 0);
    assert_eq!(cost.get_root, 0);
    assert_eq!(cost.gen_proof, 0);
}

// ── Bulk-append cost version table ───────────────────────────────────

/// The compaction hash count reaches a live fee through CommitmentTree, so
/// which version each protocol version selects is pinned here.
#[test]
fn bulk_append_cost_versions_are_pinned_per_protocol_version() {
    for (name, version) in [
        ("GROVE_V1", &GROVE_V1),
        ("GROVE_V2", &GROVE_V2),
        ("GROVE_V3", &GROVE_V3),
    ] {
        assert_eq!(
            version.bulk_append_tree_versions.cost.compaction_hash_count, 0,
            "{name} must keep the shipped compaction hash count"
        );
    }
    assert_eq!(
        GROVE_V4
            .bulk_append_tree_versions
            .cost
            .compaction_hash_count,
        1,
        "GROVE_V4 adds the peak-bagging term"
    );
    assert_eq!(
        GroveVersion::first()
            .bulk_append_tree_versions
            .cost
            .compaction_hash_count,
        0,
        "the unversioned entry points delegate here and must stay on the \
         shipped figure"
    );
}

#[test]
fn local_offsets_only_change_the_v5_query_slots() {
    for old in &GROVE_VERSIONS[..4] {
        assert_eq!(
            old.grovedb_versions
                .path_query_methods
                .per_instance_query_offsets,
            0
        );
    }
    assert_eq!(
        GROVE_V5
            .grovedb_versions
            .path_query_methods
            .per_instance_query_offsets,
        1
    );
    assert_eq!(GROVE_V5.grovedb_versions.path_query_methods.merge, 2);
    assert_eq!(GROVE_V5.grovedb_versions.element.path_query_push, 2);
}

#[test]
fn big_sum_axis_is_gated_to_v5() {
    // No tree has the axis before GROVE_V5, and a released build cannot
    // decode a query that names it.
    for v in [&GROVE_V1, &GROVE_V2, &GROVE_V3, &GROVE_V4] {
        assert_eq!(
            v.grovedb_versions.operations.indexed_axis.big_sum_axis, 0,
            "v{}",
            v.protocol_version
        );
    }
    assert_eq!(
        GROVE_V5
            .grovedb_versions
            .operations
            .indexed_axis
            .big_sum_axis,
        1
    );
}

#[test]
fn reconcile_secondaries_is_gated_to_v5() {
    // GROVE_V1..GROVE_V4 keep the writes and the cost a repair has there.
    for v in [&GROVE_V1, &GROVE_V2, &GROVE_V3, &GROVE_V4] {
        assert_eq!(
            v.grovedb_versions
                .operations
                .indexed_axis
                .reconcile_secondaries,
            0,
            "v{}",
            v.protocol_version
        );
    }
    assert_eq!(
        GROVE_V5
            .grovedb_versions
            .operations
            .indexed_axis
            .reconcile_secondaries,
        1
    );
}

#[test]
fn convert_to_big_sum_tree_is_gated_to_v5() {
    // GROVE_V1..GROVE_V4 as released have no such operation, and know only
    // one of the trees it produces.
    for v in [&GROVE_V1, &GROVE_V2, &GROVE_V3, &GROVE_V4] {
        assert_eq!(
            v.grovedb_versions.operations.insert.convert_to_big_sum_tree, 0,
            "v{}",
            v.protocol_version
        );
    }
    assert_eq!(
        GROVE_V5
            .grovedb_versions
            .operations
            .insert
            .convert_to_big_sum_tree,
        1
    );
}

#[test]
fn big_sum_tree_twins_creation_is_gated_to_v5() {
    // GROVE_V1..GROVE_V4 as released do not know the elements: creating
    // them there would write a value a node on a released build cannot read.
    for v in [&GROVE_V1, &GROVE_V2, &GROVE_V3, &GROVE_V4] {
        assert_eq!(
            v.grovedb_versions
                .operations
                .insert
                .big_sum_tree_twins_creation,
            0,
            "v{}",
            v.protocol_version
        );
    }
    assert_eq!(
        GROVE_V5
            .grovedb_versions
            .operations
            .insert
            .big_sum_tree_twins_creation,
        1
    );
}

#[test]
fn the_estimates_of_an_operation_are_gated_to_v6() {
    // The estimates of an open, of the put of an element, of the removal of
    // a tree and of the rows of an indexed tree are the slots of the
    // operations that grove version 6 changes, and no other. The released
    // versions keep the estimates they were admitted with.
    for v in before_v6() {
        let operations = &v.grovedb_versions.operations;
        assert!(operations.average_case.average_case_merk_insert_element <= 1);
        assert_eq!(operations.average_case.average_case_merk_replace_element, 0);
        assert_eq!(operations.average_case.average_case_merk_patch_element, 0);
        assert_eq!(operations.average_case.average_case_merk_delete_tree, 0);
        assert_eq!(
            operations
                .average_case
                .average_case_indexed_secondary_mirror,
            0
        );
        assert_eq!(operations.average_case.average_case_layer_key_size, 0);
        assert!(
            operations
                .average_case
                .average_case_backward_references_fan_out
                <= 1
        );
        assert_eq!(v.grovedb_versions.apply_batch.indexed_mirror_row_key, 0);
        assert!(operations.worst_case.worst_case_merk_insert_element <= 1);
        assert_eq!(operations.worst_case.worst_case_merk_replace_element, 0);
        assert_eq!(operations.worst_case.worst_case_merk_patch_element, 0);
        // A new function, with one version on every grove version.
        assert_eq!(operations.worst_case.worst_case_indexed_secondary_mirror, 0);
    }
    let (v5, v6) = (
        &GROVE_V5.grovedb_versions.operations,
        &GROVE_V6.grovedb_versions.operations,
    );
    let mut average = v6.average_case.clone();
    assert_eq!(average.add_average_case_get_merk_at_path, 1);
    assert_eq!(average.average_case_merk_insert_element, 2);
    assert_eq!(average.average_case_merk_replace_element, 1);
    assert_eq!(average.average_case_merk_patch_element, 1);
    assert_eq!(average.average_case_merk_delete_tree, 1);
    assert_eq!(average.average_case_indexed_secondary_mirror, 1);
    assert_eq!(average.average_case_layer_key_size, 1);
    assert_eq!(average.average_case_backward_references_fan_out, 2);
    assert_eq!(
        GROVE_V6.grovedb_versions.apply_batch.indexed_mirror_row_key,
        1
    );
    assert_eq!(
        GROVE_V5.grovedb_versions.apply_batch.indexed_mirror_row_key,
        0
    );
    average.add_average_case_get_merk_at_path = 0;
    average.average_case_merk_insert_element = 1;
    average.average_case_merk_replace_element = 0;
    average.average_case_merk_patch_element = 0;
    average.average_case_merk_delete_tree = 0;
    average.average_case_indexed_secondary_mirror = 0;
    average.average_case_layer_key_size = 0;
    average.average_case_backward_references_fan_out = 1;
    assert_eq!(format!("{average:?}"), format!("{:?}", v5.average_case));
    let mut worst = v6.worst_case.clone();
    assert_eq!(worst.add_worst_case_get_merk_at_path, 1);
    assert_eq!(worst.worst_case_merk_insert_element, 2);
    assert_eq!(worst.worst_case_merk_replace_element, 1);
    assert_eq!(worst.worst_case_merk_patch_element, 1);
    worst.add_worst_case_get_merk_at_path = 0;
    worst.worst_case_merk_insert_element = 1;
    worst.worst_case_merk_replace_element = 0;
    worst.worst_case_merk_patch_element = 0;
    assert_eq!(format!("{worst:?}"), format!("{:?}", v5.worst_case));
}
