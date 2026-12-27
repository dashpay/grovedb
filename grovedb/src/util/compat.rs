use grovedb_costs::{
    cost_return_on_error, cost_return_on_error_no_add, CostResult, CostsExt, OperationCost,
};
use grovedb_merk::{
    element::{
        costs::ElementCostExtensions, get::ElementFetchFromStorageExtensions,
        tree_type::ElementTreeTypeExtensions,
    },
    Error as MerkError, Merk, TreeType,
};
use grovedb_path::SubtreePath;
use grovedb_storage::{
    rocksdb_storage::{PrefixedRocksDbTransactionContext, RocksDbStorage},
    Storage, StorageBatch,
};
use grovedb_version::version::GroveVersion;

use super::validate_path_segment_lengths;
#[cfg(test)]
use crate::tests::faultable_reads::FaultableReads;
use crate::{Element, Error, Transaction};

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

pub(crate) fn open_merk<'db, 'b, B, C: OpenMerkErrorsCompat>(
    db: &'db RocksDbStorage,
    path: SubtreePath<'b, B>,
    tx: &'db Transaction,
    batch: Option<&'db StorageBatch>,
    grove_version: &GroveVersion,
) -> CostResult<Merk<PrefixedRocksDbTransactionContext<'db>>, Error>
where
    B: AsRef<[u8]> + 'b,
{
    let mut cost = Default::default();

    cost_return_on_error_no_add!(cost, validate_path_segment_lengths(&path));
    let storage = db
        .get_transactional_storage_context(path.clone(), batch, tx)
        .unwrap_add_cost(&mut cost);
    if let Some((parent_path, parent_key)) = path.derive_parent() {
        let parent_storage = db
            .get_transactional_storage_context(parent_path.clone(), batch, tx)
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
pub(crate) fn merk_optional_tx<'db, 'b, B>(
    db: &'db RocksDbStorage,
    path: SubtreePath<'b, B>,
    tx: &'db Transaction,
    batch: Option<&'db StorageBatch>,
    grove_version: &GroveVersion,
) -> CostResult<Merk<PrefixedRocksDbTransactionContext<'db>>, Error>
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

    open_merk::<_, Compat>(db, path, tx, batch, grove_version)
}

/// Opens a subtree with errors returned compatible to now removed
/// `merk_optional_tx_path_not_empty!` macro.
pub(crate) fn merk_optional_tx_path_not_empty<'db, 'b, B>(
    db: &'db RocksDbStorage,
    path: SubtreePath<'b, B>,
    tx: &'db Transaction,
    batch: Option<&'db StorageBatch>,
    grove_version: &GroveVersion,
) -> CostResult<Merk<PrefixedRocksDbTransactionContext<'db>>, Error>
where
    B: AsRef<[u8]> + 'b,
{
    if path.is_root() {
        Err(Error::CorruptedData("path is empty".to_owned())).wrap_with_cost(Default::default())
    } else {
        merk_optional_tx(db, path, tx, batch, grove_version)
    }
}

pub(crate) type ReadMerk<'a> = Merk<PrefixedRocksDbTransactionContext<'a>>;

pub(crate) struct QueryMerk<'a> {
    merk: ReadMerk<'a>,
    open_cost: OperationCost,
    sequence: u64,
}

#[cfg(test)]
thread_local! {
    pub(crate) static REUSED_MERKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl<'a> QueryMerk<'a> {
    pub(crate) fn read(
        slot: &mut Option<Self>,
        tx: &Transaction,
        open: impl Fn() -> CostResult<ReadMerk<'a>, Error>,
        get: impl Fn(&ReadMerk<'a>) -> CostResult<Element, Error>,
    ) -> CostResult<Element, Error> {
        // Later commits do not change what a snapshot reads.
        let latest = || {
            if tx.is_snapshot_read() {
                0
            } else {
                tx.latest_sequence_number()
            }
        };
        let sequence = latest();
        if let Some(cached) = slot
            && cached.sequence == sequence
        {
            let result = get(&cached.merk);
            // Plain transactions read live data. Discard a hit spanning a commit
            // and repeat the original open and get, charging only that attempt.
            if sequence == latest() {
                #[cfg(test)]
                REUSED_MERKS.set(REUSED_MERKS.get() + 1);
                // Costs are fees: check that opening again would cost the same.
                #[cfg(debug_assertions)]
                {
                    let reopened = open();
                    if sequence == latest()
                        && let Ok(reopened_merk) = reopened.value
                    {
                        assert_eq!(reopened.cost, cached.open_cost);
                        assert_eq!(reopened_merk.root_key(), cached.merk.root_key());
                        assert_eq!(
                            reopened_merk.root_hash().value,
                            cached.merk.root_hash().value
                        );
                    }
                }
                return result.add_cost(cached.open_cost.clone());
            }
        }
        let mut open_cost = OperationCost::default();
        let merk = cost_return_on_error!(&mut open_cost, open());
        let result = get(&merk).add_cost(open_cost.clone());
        *slot = Some(Self {
            merk,
            open_cost,
            sequence,
        });
        result
    }
}
