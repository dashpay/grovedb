mod open_merk;

use grovedb_costs::{CostResult, CostsExt};
use grovedb_merk::{Error as MerkError, Merk};
use grovedb_path::SubtreePath;
use grovedb_version::version::GroveVersion;

pub(crate) use self::open_merk::open_merk;
use crate::{Engine, Error, Transaction};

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

/// The error of a read that the open of a subtree's Merk makes, of the
/// Merk's root or of the element that hosts it, as the caller of the
/// open is told it. The error of a commit is kept as it is: an engine
/// may refuse such a read as the conflict of a commit, and a caller that
/// repeats its transaction on a conflict has to be told one. Every other
/// error is told as `otherwise` tells it.
pub(crate) fn open_error(error: MerkError, otherwise: impl FnOnce(MerkError) -> Error) -> Error {
    match error {
        MerkError::StorageError(error) if error.commit_error().is_some() => {
            Error::StorageError(error)
        }
        error => otherwise(error),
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
