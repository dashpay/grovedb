//! The open of a Merk by its path on grove versions 1 to 5: by what the
//! element that hosts it names, and with the read of that element charged
//! to whoever opens.

use grovedb_costs::{cost_return_on_error, cost_return_on_error_no_add, CostResult, CostsExt};
use grovedb_merk::{
    element::{
        costs::ElementCostExtensions, get::ElementFetchFromStorageExtensions,
        tree_type::ElementTreeTypeExtensions,
    },
    Error as MerkError, Merk, TreeType,
};
use grovedb_path::SubtreePath;
use grovedb_version::version::GroveVersion;

use super::super::{open_error, OpenMerkErrorsCompat};
#[cfg(test)]
use crate::tests::faultable_reads::FaultableReads;
use crate::{util::validate_path_segment_lengths, Element, Engine, Error, Transaction};

pub(super) fn open_merk_v0<'a, 'db: 'a, 'b, B, C: OpenMerkErrorsCompat, E: Engine>(
    db: &'db E,
    path: SubtreePath<'b, B>,
    tx: &'a Transaction<'db, E>,
    batch: Option<&'a E::Batch>,
    grove_version: &GroveVersion,
) -> CostResult<Merk<E::Subtree<'a>>, Error>
where
    B: AsRef<[u8]> + 'b,
{
    let mut cost = Default::default();

    cost_return_on_error_no_add!(cost, validate_path_segment_lengths(&path));
    let storage = db
        .subtree(path.clone(), batch, tx)
        .unwrap_add_cost(&mut cost);
    if let Some((parent_path, parent_key)) = path.derive_parent() {
        let parent_storage = db
            .subtree(parent_path.clone(), batch, tx)
            .unwrap_add_cost(&mut cost);
        #[cfg(test)]
        let parent_storage = FaultableReads(parent_storage);
        let element = cost_return_on_error!(
            &mut cost,
            Element::get_from_storage(&parent_storage, parent_key, grove_version).map_err(|e| {
                match e {
                    // A read that failed says nothing about whether the
                    // parent is there, so it is never reported as "parent
                    // not found": callers answer that with absence.
                    MerkError::StorageError(e) => Error::StorageError(e),
                    e => C::parent_key_not_found(e.into(), parent_path, parent_key),
                }
            })
        );
        if let Some((root_key, tree_type)) = element.root_key_and_tree_type_owned() {
            Merk::open_layered_with_root_key(
                storage,
                root_key,
                tree_type,
                Some(&Element::value_defined_cost_for_serialized_value),
                grove_version,
            )
            .map_err(|error| open_error(error, |_| C::parent_must_be_tree()))
            .add_cost(cost)
        } else {
            Err(Error::CorruptedPath(
                "cannot open a subtree as parent exists but is not a tree".to_string(),
            ))
            .wrap_with_cost(cost)
        }
    } else {
        Merk::open_base(
            storage,
            TreeType::NormalTree,
            Some(&Element::value_defined_cost_for_serialized_value),
            grove_version,
        )
        .map_err(|_| C::open_base_error())
        .add_cost(cost)
    }
}
