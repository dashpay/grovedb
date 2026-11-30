pub mod bulk_append_tree_versions;
pub mod commitment_tree_versions;
pub mod dense_tree_versions;
pub mod grovedb_versions;
pub mod merk_versions;
pub mod mmr_versions;
pub mod v1;
pub mod v2;
pub mod v3;
pub mod v4;
pub mod v5;
pub mod v6;

pub use versioned_feature_core::*;

use crate::version::v3::GROVE_V3;
use crate::version::v4::GROVE_V4;
use crate::version::v5::GROVE_V5;
use crate::version::{
    bulk_append_tree_versions::BulkAppendTreeVersions,
    commitment_tree_versions::CommitmentTreeVersions, dense_tree_versions::DenseTreeVersions,
    grovedb_versions::GroveDBVersions, merk_versions::MerkVersions, mmr_versions::MmrVersions,
    v1::GROVE_V1, v2::GROVE_V2,
};

#[derive(Clone, Debug, Default)]
pub struct GroveVersion {
    pub protocol_version: u32,
    pub grovedb_versions: GroveDBVersions,
    pub merk_versions: MerkVersions,
    pub mmr_versions: MmrVersions,
    pub bulk_append_tree_versions: BulkAppendTreeVersions,
    pub commitment_tree_versions: CommitmentTreeVersions,
    pub dense_tree_versions: DenseTreeVersions,
}

impl GroveVersion {
    pub fn first<'a>() -> &'a Self {
        GROVE_VERSIONS
            .first()
            .expect("expected to have a platform version")
    }

    pub fn latest<'a>() -> &'a Self {
        GROVE_VERSIONS
            .last()
            .expect("expected to have a platform version")
    }
}

/// The grove versions that are in force somewhere, oldest first.
///
/// [`GROVE_V6`](v6::GROVE_V6) is defined and is not listed. A write of
/// it stops at a stop point and a finalize carries it. What it is listed
/// with is not there yet: the estimates of a batch that stops, the
/// recorded corpus of the version, and the look at a database that is
/// opened (`docs/lignindb/cost-model.md`, section 16.9).
pub const GROVE_VERSIONS: &[GroveVersion] = &[GROVE_V1, GROVE_V2, GROVE_V3, GROVE_V4, GROVE_V5];
