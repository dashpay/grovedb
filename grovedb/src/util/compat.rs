use grovedb_costs::{cost_return_on_error_no_add, CostResult, CostsExt, OperationCost};
use grovedb_merk::{
    cost_model::Carrier,
    element::{
        costs::ElementCostExtensions, get::ElementFetchFromStorageExtensions,
        tree_type::ElementTreeTypeExtensions,
    },
    Error as MerkError, Merk, TreeType,
};
use grovedb_path::SubtreePath;
use grovedb_version::version::GroveVersion;

use super::validate_path_segment_lengths;
#[cfg(test)]
use crate::tests::faultable_reads::FaultableReads;
use crate::{propagation, Element, Engine, Error, Transaction};

pub(crate) trait OpenMerkErrorsCompat {
    /// The error for a parent element that could not be found or decoded. A
    /// failed storage read never reaches this: [`open_merk`] returns it as
    /// [`Error::StorageError`].
    fn parent_key_not_found<B: AsRef<[u8]>>(
        e: Error,
        parent_path: SubtreePath<B>,
        parent_key: &[u8],
    ) -> Error;

    fn open_base_error() -> Error;

    fn parent_must_be_tree() -> Error;
}

pub(crate) fn open_merk<'a, 'db: 'a, 'b, B, C: OpenMerkErrorsCompat, E: Engine>(
    db: &'db E,
    path: SubtreePath<'b, B>,
    tx: &'a Transaction<'db, E>,
    batch: Option<&'a E::Batch>,
    grove_version: &GroveVersion,
) -> CostResult<Merk<E::Subtree<'a>>, Error>
where
    B: AsRef<[u8]> + 'b,
{
    #[cfg(test)]
    let at = path.to_vec();
    let opened = open_merk_at::<_, C, E>(db, path, tx, batch, grove_version);
    #[cfg(test)]
    propagation::observed::opened(at, &opened.cost);
    opened
}

fn open_merk_at<'a, 'db: 'a, 'b, B, C: OpenMerkErrorsCompat, E: Engine>(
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
    let model = cost_return_on_error_no_add!(cost, propagation::rules(grove_version));
    let storage = db
        .subtree(path.clone(), batch, tx)
        .unwrap_add_cost(&mut cost);
    if let Some((parent_path, parent_key)) = path.derive_parent() {
        // While the host of a subtree is behind, and where a subtree was
        // given its boundary, the subtree is opened by what its own
        // boundary names (`cost-model.md`, SP2).
        if model.carrier() == Carrier::Finalize {
            let boundary = cost_return_on_error_no_add!(
                cost,
                propagation::boundary_at(db, &path.to_vec(), tx)
            );
            if let Some(left) = boundary.and_then(|boundary| boundary.left) {
                return Merk::open_layered_with_root_key(
                    storage,
                    left.root_key,
                    left.tree_type,
                    Some(&Element::value_defined_cost_for_serialized_value),
                    grove_version,
                )
                .map_err(|_| C::parent_must_be_tree())
                .add_cost(cost);
            }
        }
        // The read of the host is charged what the rules of the grove
        // version say: as it is made, or nothing (SP2).
        let mut host_read = OperationCost::default();
        let parent_storage = db
            .subtree(parent_path.clone(), batch, tx)
            .unwrap_add_cost(&mut host_read);
        #[cfg(test)]
        let parent_storage = FaultableReads(parent_storage);
        let element = Element::get_from_storage(&parent_storage, parent_key, grove_version)
            .map_err(|e| {
                match e {
                    // A read that failed says nothing about whether the
                    // parent is there, so it is never reported as "parent
                    // not found": callers answer that with absence.
                    MerkError::StorageError(e) => Error::StorageError(e),
                    e => C::parent_key_not_found(e.into(), parent_path, parent_key),
                }
            })
            .unwrap_add_cost(&mut host_read);
        cost += model.host_read_at_open(host_read);
        let element = cost_return_on_error_no_add!(cost, element);
        if let Some((root_key, tree_type)) = element.root_key_and_tree_type_owned() {
            Merk::open_layered_with_root_key(
                storage,
                root_key,
                tree_type,
                Some(&Element::value_defined_cost_for_serialized_value),
                grove_version,
            )
            .map_err(|_| C::parent_must_be_tree())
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

/// Opens a subtree with errors returned compatible to now removed
/// `merk_optional_tx!` macro.
pub(crate) fn merk_optional_tx<'a, 'db: 'a, 'b, B, E: Engine>(
    db: &'db E,
    path: SubtreePath<'b, B>,
    tx: &'a Transaction<'db, E>,
    batch: Option<&'a E::Batch>,
    grove_version: &GroveVersion,
) -> CostResult<Merk<E::Subtree<'a>>, Error>
where
    B: AsRef<[u8]> + 'b,
{
    struct Compat;

    impl OpenMerkErrorsCompat for Compat {
        fn parent_key_not_found<B: AsRef<[u8]>>(
            e: Error,
            _parent_path: SubtreePath<B>,
            _parent_key: &[u8],
        ) -> Error {
            Error::PathParentLayerNotFound(format!(
                "could not get key for parent of subtree optional on tx: {}",
                e
            ))
        }

        fn open_base_error() -> Error {
            Error::CorruptedData("cannot open a subtree".to_owned())
        }

        fn parent_must_be_tree() -> Error {
            Error::CorruptedData("parent is not a tree".to_owned())
        }
    }

    open_merk::<_, Compat, E>(db, path, tx, batch, grove_version)
}

/// Opens a subtree with errors returned compatible to now removed
/// `merk_optional_tx_path_not_empty!` macro.
pub(crate) fn merk_optional_tx_path_not_empty<'a, 'db: 'a, 'b, B, E: Engine>(
    db: &'db E,
    path: SubtreePath<'b, B>,
    tx: &'a Transaction<'db, E>,
    batch: Option<&'a E::Batch>,
    grove_version: &GroveVersion,
) -> CostResult<Merk<E::Subtree<'a>>, Error>
where
    B: AsRef<[u8]> + 'b,
{
    if path.is_root() {
        Err(Error::CorruptedData("path is empty".to_owned())).wrap_with_cost(Default::default())
    } else {
        merk_optional_tx(db, path, tx, batch, grove_version)
    }
}
