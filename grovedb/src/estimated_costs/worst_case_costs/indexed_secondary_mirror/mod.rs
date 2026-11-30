//! `worst_case_indexed_secondary_mirror`: versioned dispatch.
//!
//! The worst-case cost of the rows an indexed tree keeps in its
//! secondaries for one entry of its primary. It is the bound that
//! [`GroveDb::average_case_indexed_secondary_mirror`] is the average of.
//!
//! * **[v0]**: the first, made with grove version 6
//!   (`docs/lignindb/cost-model.md`, section 16.9, item 10). Every grove
//!   version selects it. A batch's worst case asks it where it is told the
//!   tree types of its layers, which is from grove version 6 on.
//!
//! [v0]: self::v0

mod v0;

pub(crate) use v0::axes_of_an_indexed_tree;

use grovedb_costs::{CostResult, CostsExt, OperationCost};
use grovedb_merk::{estimated_costs::worst_case_costs::WorstCaseLayerInformation, TreeType};
use grovedb_version::{error::GroveVersionError, version::GroveVersion};

use crate::{batch::KeyInfoPath, estimated_costs::in_full_or_refused, Error, GroveDb};

impl GroveDb {
    /// Worst-case cost of the rows of one entry of the primary of an
    /// indexed tree, in the secondary of every axis the tree can have.
    ///
    /// `primary_path` is the path of the primary, `primary_tree_type` its
    /// tree type, which says its axes, and `primary_layer` its layer: a
    /// secondary has a row for each entry of the primary, so it is as deep.
    ///
    /// For each axis: the open of the secondary, the row that goes and the
    /// row that comes, each with the nodes on its way to the root of the
    /// secondary. A row is keyed by the key of its entry behind the sort
    /// key of the axis, and names the key: both are taken at the longest a
    /// key can be. A tree that names its axes is taken to name the three it
    /// may.
    ///
    /// The reads of the entry before and after are no part of it: a batch's
    /// estimate adds them beside, once for an entry and not for each axis.
    /// A tree type that is no primary of an indexed tree has no row, and
    /// the estimate is of no cost.
    pub fn worst_case_indexed_secondary_mirror(
        primary_path: &KeyInfoPath,
        primary_tree_type: TreeType,
        primary_layer: &WorstCaseLayerInformation,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        match grove_version
            .grovedb_versions
            .operations
            .worst_case
            .worst_case_indexed_secondary_mirror
        {
            0 => in_full_or_refused(Self::worst_case_indexed_secondary_mirror_v0(
                primary_path,
                primary_tree_type,
                primary_layer,
                grove_version,
            )),
            version => Err(Error::VersionError(
                GroveVersionError::UnknownVersionMismatch {
                    method: "worst_case_indexed_secondary_mirror".to_string(),
                    known_versions: vec![0],
                    received: version,
                },
            ))
            .wrap_with_cost(OperationCost::default()),
        }
    }
}
