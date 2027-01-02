//! `worst_case_indexed_secondary_mirror` **v0**, the first. See the module
//! docs in [`super`][`mod@super`].

use grovedb_costs::{
    cost_return_on_error, cost_return_on_error_no_add, CostResult, CostsExt, OperationCost,
};
use grovedb_element::indexed::IndexAxis;
use grovedb_merk::{estimated_costs::worst_case_costs::WorstCaseLayerInformation, TreeType};
use grovedb_version::version::GroveVersion;

use crate::{
    batch::{key_info::KeyInfo, KeyInfoPath},
    operations::{
        indexed_tree::axis_secondary_tree_type,
        proof::indexed_axis::canonical_row::axis_row_reference,
    },
    Error, GroveDb,
};

/// The longest key a Merk holds, which a row has where the key of its
/// entry and the sort key of its axis are that long together.
const LONGEST_KEY: u8 = u8::MAX;

/// The axes whose secondaries an indexed tree of `tree_type` can have: its
/// one axis, and for a tree that names its axes the three it may name.
pub(crate) fn axes_of_an_indexed_tree(tree_type: TreeType) -> &'static [IndexAxis] {
    match tree_type {
        TreeType::ProvableCountIndexedTree => &[IndexAxis::Count],
        TreeType::ProvableSumIndexedTree => &[IndexAxis::Sum],
        TreeType::ProvableBigSumIndexedTree => &[IndexAxis::BigSum],
        TreeType::ProvableCountProvableSumIndexedTree => {
            &[IndexAxis::Count, IndexAxis::Sum, IndexAxis::Avg]
        }
        TreeType::ProvableCountProvableBigSumIndexedTree => {
            &[IndexAxis::Count, IndexAxis::Avg, IndexAxis::BigSum]
        }
        _ => &[],
    }
}

impl GroveDb {
    /// `worst_case_indexed_secondary_mirror` v0: see the module
    /// documentation.
    pub(super) fn worst_case_indexed_secondary_mirror_v0(
        primary_path: &KeyInfoPath,
        primary_tree_type: TreeType,
        primary_layer: &WorstCaseLayerInformation,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        let mut cost = OperationCost::default();
        // A tree that is no primary of an indexed tree has no row, whatever
        // its layer says.
        let axes = axes_of_an_indexed_tree(primary_tree_type);
        if axes.is_empty() {
            return Ok(()).wrap_with_cost(cost);
        }
        // A height no Merk can have is refused before a level is counted:
        // the estimate of a level of grove versions 1 to 5 multiplies by
        // the height it is given.
        if let WorstCaseLayerInformation::NumberOfLevels(levels) = primary_layer {
            cost_return_on_error_no_add!(
                cost,
                grovedb_merk::estimated_costs::checked_levels(*levels).map_err(Error::MerkError)
            );
        }
        for axis in axes {
            let secondary_tree_type = axis_secondary_tree_type(*axis);
            // The row of the longest key, with the longest count and sum
            // it can bind, built by the function the rows are written
            // with.
            let longest_row = cost_return_on_error_no_add!(
                cost,
                axis_row_reference(
                    *axis,
                    &vec![0u8; usize::from(LONGEST_KEY)],
                    i64::MAX as u64,
                    i64::MAX,
                )
            );
            // The open of the secondary, whose prefix is one hash beyond
            // that of the primary's path.
            cost_return_on_error_no_add!(
                cost,
                Self::add_worst_case_get_merk_at_path_engine_free(
                    &mut cost,
                    primary_path,
                    secondary_tree_type,
                    grove_version,
                )
            );
            cost.hash_node_calls = cost.hash_node_calls.saturating_add(1);
            // A row is a reference that is committed with the hash of its
            // target: one hash beyond a plain put. The estimate of an insert
            // has that hash itself from grove version 6, so this is one
            // call over for each axis there, as in the average case.
            cost.hash_node_calls = cost.hash_node_calls.saturating_add(1);

            let row_key = KeyInfo::MaxKeySize {
                unique_id: primary_path.to_path().concat(),
                max_size: LONGEST_KEY,
            };
            // The row that goes and the row that comes, each with the
            // nodes on its way to the root of the secondary.
            cost_return_on_error!(
                &mut cost,
                Self::worst_case_merk_delete_element(&row_key, primary_layer, true, grove_version)
            );
            cost_return_on_error!(
                &mut cost,
                Self::worst_case_merk_insert_element(
                    &row_key,
                    &longest_row,
                    secondary_tree_type,
                    Some(primary_layer),
                    grove_version,
                )
            );
        }
        Ok(()).wrap_with_cost(cost)
    }
}
