//! Stop points for the operations of GroveDB that are not batches: what an
//! operation asks of the boundaries and the marks of its transaction, and
//! what it does with them.
//!
//! While the host of a subtree is behind, what the host names of it is
//! behind too: the key of its root, its aggregate, the roots of the
//! secondaries of an indexed tree and the counts of a tree that keeps its
//! data flat. An operation that needs one of those of a subtree takes it
//! from the subtree's boundary where there is one, through this module, and
//! from the host otherwise.

use grovedb_costs::{
    cost_return_on_error, cost_return_on_error_no_add, CostResult, CostsExt, OperationCost,
};
use grovedb_merk::{
    cost_model::Carrier, element::tree_type::ElementTreeTypeExtensions, tree::AggregateData,
    tree_type::TreeType, CryptoHash,
};
use grovedb_path::SubtreePath;
use grovedb_version::version::GroveVersion;

#[cfg(feature = "unsafe-dump-load")]
use super::record::BOUNDARY_KEY;
use super::{
    boundary_at, counts_left, finalize::left_of_host, marked_under, rules, segments, stop_at,
    stop_depth, take_marks_under, writes_stop, Left,
};
use crate::{
    batch::NonMerkTreeMeta, util::subtree_path_with_key, Element, Engine, Error, GroveDb,
    Transaction, TransactionArg,
};

/// What the last write that stopped at the subtree at `path` left, or what
/// its host named when the subtree was given its boundary. `None` where the
/// host names the subtree as it stands: on a grove version whose writes
/// carry to the root, and for a subtree with no such boundary.
fn left_at<E: Engine>(
    db: &E,
    path: &[Vec<u8>],
    transaction: &Transaction<'_, E>,
    grove_version: &GroveVersion,
) -> Result<Option<Left>, Error> {
    if !writes_stop(grove_version)? {
        return Ok(None);
    }
    Ok(boundary_at(db, path, transaction)?.and_then(|boundary| boundary.left))
}

/// What the Merk at `path` is opened by while its host is behind: the key
/// of its root and its tree type, as its boundary names them. `None` where
/// it is opened by what its host names.
pub(crate) fn opened_by<E: Engine>(
    db: &E,
    path: &[Vec<u8>],
    transaction: &Transaction<'_, E>,
    grove_version: &GroveVersion,
) -> Result<Option<(Option<Vec<u8>>, TreeType)>, Error> {
    Ok(left_at(db, path, transaction, grove_version)?.map(|left| (left.root_key, left.tree_type)))
}

/// Whether the Merk at `path`, which `host` hosts, has a node: by its
/// boundary where there is one, and by `host` otherwise.
pub(crate) fn hosted_merk_has_a_node<E: Engine>(
    db: &E,
    path: &[Vec<u8>],
    host: &Element,
    transaction: &Transaction<'_, E>,
    grove_version: &GroveVersion,
) -> Result<bool, Error> {
    Ok(match left_at(db, path, transaction, grove_version)? {
        Some(left) => left.root_key.is_some(),
        None => host
            .root_key_and_tree_type()
            .is_some_and(|(root_key, _)| root_key.is_some()),
    })
}

/// Whether `host`, the element of the tree at `path`, is a tree that is
/// not empty, as [`Element::is_non_empty_tree`] has it, on a grove version
/// whose writes stop: by the roots its boundary names where a write
/// stopped at it, and by `host` otherwise. A tree that keeps its data flat
/// is judged by `host` either way, as that call judges one by its kind
/// alone. The caller has asked the rules of its grove version.
pub(crate) fn is_non_empty_tree_where_writes_stop<E: Engine>(
    db: &E,
    path: &[Vec<u8>],
    host: &Element,
    transaction: &Transaction<'_, E>,
) -> Result<bool, Error> {
    if !host.is_any_tree() || host.uses_non_merk_data_storage() {
        return Ok(host.is_non_empty_tree());
    }
    Ok(
        match boundary_at(db, path, transaction)?.and_then(|boundary| boundary.left) {
            Some(left) => {
                left.root_key.is_some()
                    || left.axes.iter().any(|(_, _, root_key)| root_key.is_some())
            }
            None => host.is_non_empty_tree(),
        },
    )
}

/// The key of the root of the secondary of the axis with `tag` of the
/// indexed tree at `path`, as the tree's boundary names it. `None` where
/// the tree's element names it.
pub(crate) fn secondary_root_left<E: Engine>(
    db: &E,
    path: &[Vec<u8>],
    tag: u8,
    transaction: &Transaction<'_, E>,
    grove_version: &GroveVersion,
) -> Result<Option<Option<Vec<u8>>>, Error> {
    let Some(left) = left_at(db, path, transaction, grove_version)? else {
        return Ok(None);
    };
    let named = (left.axes.into_iter()).find(|(axis, ..)| *axis == tag);
    match named {
        Some((_, _, root_key)) => Ok(Some(root_key)),
        None => Err(Error::CorruptedData(
            "the boundary of an indexed tree names no root for an axis of its element".to_owned(),
        )),
    }
}

/// The counts `host` names, where it is a tree that keeps its data flat.
pub(crate) fn counts_of(host: &Element) -> Option<NonMerkTreeMeta> {
    left_of_host(host).ok().and_then(|left| left.counts)
}

/// `host`, the element of the tree that keeps its data flat at `path`, with
/// the counts the tree's boundary names in the place of its own. An element
/// of any other kind, and of a tree with no boundary, is returned as it is.
fn with_counts_left<E: Engine>(
    db: &E,
    path: &[Vec<u8>],
    host: Element,
    transaction: &Transaction<'_, E>,
    grove_version: &GroveVersion,
) -> Result<Element, Error> {
    if !host.uses_non_merk_data_storage() {
        return Ok(host);
    }
    let Some(counts) = counts_left(db, path, transaction, grove_version)? else {
        return Ok(host);
    };
    // A boundary of another kind of tree was left by a write of a host
    // that is gone, and SP6 takes those.
    if host.tree_type() != Some(counts.to_tree_type()) {
        return Err(Error::CorruptedCodeExecution(
            "the boundary of a tree that keeps its data flat names the counts of another tree",
        ));
    }
    let wrapped = host.is_non_counted();
    GroveDb::rewrap_non_merk_tree_parent_element(
        counts.to_element(host.get_flags_owned()),
        wrapped,
        grove_version,
    )
}

/// The number of entries of the tree that keeps its data flat at `path`,
/// which `host` hosts: by its boundary where there is one, and by `host`
/// otherwise. `None` for an element of any other kind.
pub(crate) fn flat_entry_count<E: Engine>(
    db: &E,
    path: &[Vec<u8>],
    host: &Element,
    transaction: &Transaction<'_, E>,
    grove_version: &GroveVersion,
) -> Result<Option<u64>, Error> {
    if !host.uses_non_merk_data_storage() {
        return Ok(None);
    }
    Ok(match counts_left(db, path, transaction, grove_version)? {
        Some(counts) => counts.to_element(None).non_merk_entry_count(),
        None => host.non_merk_entry_count(),
    })
}

/// Leaves the tree that keeps its data flat at `path` as a write that stops
/// at it does ([`stop_at`]): with `counts` and `state_root`, which the
/// write left and was charged for.
pub(crate) fn stop_at_flat_tree<'a, E: Engine>(
    db: &'a E,
    path: &[Vec<u8>],
    counts: NonMerkTreeMeta,
    state_root: CryptoHash,
    batch: &'a E::Batch,
    transaction: &'a Transaction<'_, E>,
    grove_version: &GroveVersion,
) -> CostResult<(), Error> {
    let refs = segments(path);
    // The handle is opened for the boundary alone, and the lookup of a
    // subtree's own entry is charged nothing (SP2).
    let storage = db
        .subtree(SubtreePath::from(refs.as_slice()), Some(batch), transaction)
        .unwrap();
    let left = Left {
        root_key: None,
        root_hash: state_root,
        aggregate: AggregateData::NoAggregateData,
        tree_type: counts.to_tree_type(),
        axes: Vec::new(),
        counts: Some(counts),
    };
    stop_at(db, &storage, path, left, batch, transaction, grove_version)
}

/// SP6, for a write that removed the element under `key` of the Merk at
/// `path`, a tree element, or put another element in its place: takes the
/// marks at and under the subtree it hosted. Called once the write is
/// applied to `transaction`.
pub(crate) fn take_marks_of_host<B: AsRef<[u8]>, E: Engine>(
    db: &E,
    path: &SubtreePath<B>,
    key: &[u8],
    transaction: &Transaction<'_, E>,
    grove_version: &GroveVersion,
) -> CostResult<(), Error> {
    let cost = OperationCost::default();
    if !cost_return_on_error_no_add!(cost, writes_stop(grove_version)) {
        return Ok(()).wrap_with_cost(cost);
    }
    take_marks_under(
        db,
        &subtree_path_with_key(path, key),
        transaction,
        grove_version,
    )
}

/// Refuses `asked` while a mark stands at or under `path`. The operation
/// writes the host of the subtree at `path` from what the host names, which
/// is behind until a finalize has carried the subtree into it.
pub(crate) fn refuse_while_marked<E: Engine>(
    db: &E,
    path: &[Vec<u8>],
    asked: &str,
    transaction: &Transaction<'_, E>,
    grove_version: &GroveVersion,
) -> Result<(), Error> {
    if !writes_stop(grove_version)? {
        return Ok(());
    }
    refuse_where_marked(db, path, asked, transaction)
}

/// [`refuse_while_marked`], for a caller that has asked whether the writes
/// of its grove version stop and was told that they do.
pub(crate) fn refuse_where_marked<E: Engine>(
    db: &E,
    path: &[Vec<u8>],
    asked: &str,
    transaction: &Transaction<'_, E>,
) -> Result<(), Error> {
    if marked_under(db, path, transaction)?.is_empty() {
        return Ok(());
    }
    Err(Error::NotSupported(format!(
        "{asked}: a write of the transaction stopped at or under the subtree, and a finalize is \
         needed first"
    )))
}

/// Whether one of `keys`, the keys of records of the meta column of a
/// subtree, is the key of a boundary. The key is kept for boundaries on
/// every grove version: a record under it that was written as anything
/// else would be read as one by a grove version that stops, and by an
/// engine that looks for one in what it applies.
#[cfg(feature = "unsafe-dump-load")]
pub(crate) fn holds_a_boundary<'k>(mut keys: impl Iterator<Item = &'k [u8]>) -> bool {
    keys.any(|key| key == BOUNDARY_KEY)
}

/// What a write of a tree that keeps its data flat begins with.
pub(crate) struct FlatTreeAtWrite {
    /// The element of the tree, with the counts of the tree as it stands.
    /// Where the counts are those of the tree's boundary the element was
    /// not read, and has no flags and no wrapper: a finalize reads those.
    pub element: Element,
    /// Whether the write stops at the tree itself, and so leaves the Merk
    /// above it alone.
    pub stops_here: bool,
}

impl<E: Engine> GroveDb<E> {
    /// The element under `key` of the Merk at `path`, for a read of the
    /// tree that keeps its data flat there: with the counts of the tree's
    /// boundary, where a write of `transaction` stopped at the tree since
    /// the last finalize, in the place of those of the element, which are
    /// behind then. The element is read and charged as a get of it is.
    pub(crate) fn flat_tree_at_read<'db, B: AsRef<[u8]>>(
        &'db self,
        path: SubtreePath<B>,
        key: &[u8],
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<Element, Error> {
        let Some(read_through) = transaction else {
            // The committed state has no boundary.
            return self.get_raw_caching_optional(path, key, true, transaction, grove_version);
        };
        let tree_path = subtree_path_with_key(&path, key);
        self.get_raw_caching_optional(path, key, true, transaction, grove_version)
            .flat_map_ok(|element| {
                with_counts_left(&self.db, &tree_path, element, read_through, grove_version)
                    .wrap_with_cost(OperationCost::default())
            })
    }

    /// The element under `key` of the Merk at `path`, for a write of the
    /// tree that keeps its data flat there, and whether that write stops
    /// at the tree.
    ///
    /// Where it does, the counts are those of the tree's boundary if it has
    /// one, and the element is not read. Otherwise the element is read for
    /// them, which is the open of the tree: the read is charged what the
    /// rules say of the read of a host at an open (SP2). Where the write
    /// carries the tree into its element, on grove versions 1 to 5 and
    /// under an indexed tree, the element is read and charged as a get.
    ///
    /// `transaction` is what the element is read through, and `written` the
    /// transaction of the write.
    pub(crate) fn flat_tree_at_write<'db, B: AsRef<[u8]>>(
        &'db self,
        path: SubtreePath<B>,
        key: &[u8],
        transaction: TransactionArg<'db, '_, E>,
        written: &Transaction<'db, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<FlatTreeAtWrite, Error> {
        let mut cost = OperationCost::default();
        let model = cost_return_on_error_no_add!(cost, rules(grove_version));
        if model.carrier() != Carrier::Finalize {
            return self
                .get_raw_caching_optional(path, key, true, transaction, grove_version)
                .map_ok(|element| FlatTreeAtWrite {
                    element,
                    stops_here: false,
                });
        }
        let tree_path = subtree_path_with_key(&path, key);
        let left = cost_return_on_error_no_add!(
            cost,
            counts_left(&self.db, &tree_path, written, grove_version)
        );
        if let Some(counts) = left {
            let at_write = FlatTreeAtWrite {
                element: counts.to_element(None),
                stops_here: true,
            };
            return Ok(at_write).wrap_with_cost(cost);
        }
        let mut read = OperationCost::default();
        let element = self
            .get_raw_caching_optional(path, key, true, transaction, grove_version)
            .unwrap_add_cost(&mut read);
        // Whether the write stops at the tree is asked of a tree alone: an
        // element of another kind is refused by the caller, with the read
        // it was found by.
        let stops_here = match &element {
            Ok(element) if element.uses_non_merk_data_storage() => {
                stop_depth(&self.db, &tree_path, written, grove_version)
                    .map(|depth| depth == tree_path.len())
            }
            _ => Ok(false),
        };
        cost += match stops_here {
            Ok(true) => model.host_read_at_open(read),
            _ => read,
        };
        let stops_here = cost_return_on_error_no_add!(cost, stops_here);
        let element = cost_return_on_error_no_add!(cost, element);
        Ok(FlatTreeAtWrite {
            element,
            stops_here,
        })
        .wrap_with_cost(cost)
    }

    /// Ends a write that stops at the tree that keeps its data flat at
    /// `path`: the tree's boundary takes `counts` and `state_root` in
    /// `batch`, the batch of the records the write put, and the batch is
    /// applied to `transaction`.
    pub(crate) fn leave_flat_tree<'db>(
        &'db self,
        path: &[Vec<u8>],
        counts: NonMerkTreeMeta,
        state_root: CryptoHash,
        batch: E::Batch,
        transaction: &Transaction<'db, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        let mut cost = OperationCost::default();
        cost_return_on_error!(
            &mut cost,
            stop_at_flat_tree(
                &self.db,
                path,
                counts,
                state_root,
                &batch,
                transaction,
                grove_version,
            )
        );
        self.db
            .apply_batch(batch, transaction)
            .map_ok(|_| ())
            .map_err(Into::into)
            .add_cost(cost)
    }
}
