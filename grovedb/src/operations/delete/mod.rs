//! Delete operations and costs
//!
//! # Dangling References
//!
//! For ordinary [`Reference`](crate::Element::Reference) elements, GroveDB
//! does **not** track backward (incoming) references. When an element is
//! deleted, any existing references that point to it become *dangling*.
//! Attempting to follow a dangling reference will return
//! [`Error::CorruptedReferencePathKeyNotFound`]
//! rather than incorrect data, so the failure mode is safe.
//!
//! Callers are responsible for ensuring that all ordinary references to an
//! element are removed before (or atomically with) the deletion of that
//! element.
//!
//! The exception is the bidirectional-references machinery (`GROVE_V4`+):
//! deleting with
//! the default [`crate::BackwardsReferences::Check`] cascades any
//! [`BidirectionalReference`](crate::Element::BidirectionalReference)
//! chains that point at the deleted element (each affected reference must
//! allow `cascade_on_update`, otherwise the delete errors instead). See
//! `adr/bidirectional_references.md`.

#[cfg(feature = "estimated_costs")]
mod average_case;
/// Versioned dispatch for `clear_subtree`. Consensus-critical — see the
/// module docs (issue #893).
#[cfg(feature = "engine_generic")]
mod clear_subtree;
/// Versioned dispatch for `delete_internal_on_transaction` (the shared
/// delete path). Consensus-critical — see the module docs.
#[cfg(feature = "engine_generic")]
mod delete_internal_on_transaction;
/// Versioned dispatch for `delete_operation_for_delete_internal` (building
/// a delete into a batch). Consensus-critical — see the module docs.
#[cfg(feature = "engine_generic")]
mod delete_operation_for_delete_internal;
#[cfg(feature = "engine_generic")]
mod delete_up_tree;
/// Flat-subtree drop (issue #848): O(1) removal of a populated subtree
/// declared to contain no child subtrees, with storage reclaimed outside
/// consensus via range tombstones driven from durable redo records.
#[cfg(feature = "engine_generic")]
pub mod flat_drop;
/// The operations pending in a batch that delete operations are built into.
#[cfg(feature = "engine_generic")]
mod pending_operations;
#[cfg(feature = "estimated_costs")]
mod worst_case;

#[cfg(feature = "engine_generic")]
use crate::BackwardsReferences;
#[cfg(feature = "engine_generic")]
use crate::Engine;

#[cfg(feature = "engine_generic")]
pub use delete_up_tree::DeleteUpTreeOptions;
#[cfg(feature = "engine_generic")]
pub use flat_drop::PendingPrefixDropsReport;
#[cfg(feature = "engine_generic")]
use grovedb_costs::{
    cost_return_on_error,
    storage_cost::removal::{StorageRemovedBytes, StorageRemovedBytes::BasicStorageRemoval},
    CostResult,
};
#[cfg(feature = "engine_generic")]
use grovedb_costs::{CostsExt, OperationCost};
#[cfg(feature = "engine_generic")]
use grovedb_merk::{
    element::tree_type::ElementTreeTypeExtensions, Error as MerkError, MerkOptions,
};
use grovedb_path::SubtreePath;
use grovedb_version::{check_grovedb_v0_with_cost, version::GroveVersion};
#[cfg(feature = "engine_generic")]
pub use pending_operations::PendingOperations;

#[cfg(feature = "engine_generic")]
use crate::propagation;
use crate::util::TxRef;
#[cfg(feature = "engine_generic")]
use crate::{Element, ElementFlags, Error, GroveDb, Transaction, TransactionArg};

/// What a delete took out of the Merk it was asked to delete from.
#[cfg(feature = "engine_generic")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Deleted {
    /// Nothing: a tree that is not empty, which the options keep.
    Nothing,
    /// An element that hosts no subtree.
    Element,
    /// A tree element, with the subtree it hosted.
    Host,
}

#[cfg(feature = "engine_generic")]
impl Deleted {
    /// What a delete that took `element` took.
    pub(crate) fn of(element: &Element) -> Self {
        match element.tree_type() {
            Some(_) => Deleted::Host,
            None => Deleted::Element,
        }
    }
}

#[cfg(feature = "engine_generic")]
#[derive(Clone)]
/// Clear options
pub struct ClearOptions {
    /// Check for Subtrees
    pub check_for_subtrees: bool,
    /// Allow deleting non-empty trees if we check for subtrees
    pub allow_deleting_subtrees: bool,
    /// If we check for subtrees, and we don't allow deleting and there are
    /// some, should we error?
    pub trying_to_clear_with_subtrees_returns_error: bool,
    /// On V4, `Check` scans for participants and refuses the clear
    /// before mutation if any are found; delete those participants through the
    /// normal delete API first. `DontCheck` is trusted: a raw clear reads
    /// nothing, so a false claim strands the participants' registrations.
    pub backwards_references: BackwardsReferences,
}

#[cfg(feature = "engine_generic")]
impl Default for ClearOptions {
    fn default() -> Self {
        ClearOptions {
            check_for_subtrees: true,
            allow_deleting_subtrees: false,
            trying_to_clear_with_subtrees_returns_error: true,
            backwards_references: BackwardsReferences::Check,
        }
    }
}

#[cfg(feature = "engine_generic")]
#[derive(Clone)]
/// Delete options
pub struct DeleteOptions {
    /// Allow deleting non-empty trees
    pub allow_deleting_non_empty_trees: bool,
    /// Deleting non empty trees returns error
    pub deleting_non_empty_trees_returns_error: bool,
    /// Base root storage is free
    pub base_root_storage_is_free: bool,
    /// Validate tree at path exists
    pub validate_tree_at_path_exists: bool,
    /// What the delete declares about the value it removes. The stored value
    /// is observed in the Merk used for the deletion: under
    /// `Check` a participant cascades with each referrer's
    /// consent (or the delete fails atomically) and a populated subtree is
    /// scanned so its participants are maintained; under `DontCheck` a
    /// participant is refused, and a recursive removal trusts the claim for
    /// its contents (a batch removal checks it on the cleanup walk it makes
    /// anyway).
    pub backwards_references: BackwardsReferences,
}

#[cfg(feature = "engine_generic")]
impl DeleteOptions {
    /// Replace the declaration about the displaced value.
    pub fn with_backwards_references(mut self, backwards_references: BackwardsReferences) -> Self {
        self.backwards_references = backwards_references;
        self
    }
}

#[cfg(feature = "engine_generic")]
impl Default for DeleteOptions {
    fn default() -> Self {
        DeleteOptions {
            allow_deleting_non_empty_trees: false,
            deleting_non_empty_trees_returns_error: true,
            base_root_storage_is_free: true,
            validate_tree_at_path_exists: false,
            backwards_references: BackwardsReferences::Check,
        }
    }
}

#[cfg(feature = "engine_generic")]
impl DeleteOptions {
    fn as_merk_options(&self) -> MerkOptions {
        MerkOptions {
            base_root_storage_is_free: self.base_root_storage_is_free,
        }
    }
}

#[cfg(feature = "engine_generic")]
impl<E: Engine> GroveDb<E> {
    /// Delete an element at a specified subtree path and key.
    ///
    /// # Dangling references
    ///
    /// With [`crate::BackwardsReferences::DontCheck`], this
    /// operation does **not** check for incoming references. If other
    /// elements hold [`Reference`](crate::Element::Reference) paths that point
    /// to the deleted element, those references become dangling. Following a
    /// dangling reference will return
    /// [`Error::CorruptedReferencePathKeyNotFound`],
    /// not incorrect data. Callers must manage reference lifecycle and remove
    /// or update any ordinary references to this element before deleting it.
    ///
    /// With the default maintenance policy (`GROVE_V4`+), bidirectional references pointing at
    /// the deleted element are cascade-deleted instead — see the
    /// [module-level documentation](self).
    pub fn delete<'db, 'b, B, P>(
        &'db self,
        path: P,
        key: &[u8],
        options: Option<DeleteOptions>,
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error>
    where
        B: AsRef<[u8]> + 'b,
        P: Into<SubtreePath<'b, B>>,
    {
        check_grovedb_v0_with_cost!(
            "delete",
            grove_version.grovedb_versions.operations.delete.delete
        );

        if let Err(refused) = self.refuse_a_write(transaction, grove_version) {
            return Err(refused).wrap_with_cost(Default::default());
        }
        let tx = TxRef::new(&self.db, transaction);

        let options = options.unwrap_or_default();
        let batch = E::Batch::default();
        let path: SubtreePath<B> = path.into();

        let mut cost = Default::default();

        let deleted = cost_return_on_error!(
            &mut cost,
            self.delete_internal_on_transaction(
                path.clone(),
                key,
                &options,
                tx.as_ref(),
                &mut |_, removed_key_bytes, removed_value_bytes| {
                    Ok((
                        BasicStorageRemoval(removed_key_bytes),
                        BasicStorageRemoval(removed_value_bytes),
                    ))
                },
                &batch,
                grove_version,
            )
        );

        cost_return_on_error!(
            &mut cost,
            self.db.apply_batch(batch, tx.as_ref()).map_err(Into::into)
        );
        cost_return_on_error!(
            &mut cost,
            self.take_marks_of_deleted(deleted, &path, key, tx.as_ref(), grove_version)
        );

        tx.commit_finalized(grove_version).add_cost(cost)
    }

    /// A delete that took a tree element took the host of a subtree, and
    /// the marks at and under that subtree go with it, once the delete is
    /// applied (`docs/lignindb/cost-model.md`, SP6).
    fn take_marks_of_deleted<B: AsRef<[u8]>>(
        &self,
        deleted: Deleted,
        path: &SubtreePath<B>,
        key: &[u8],
        transaction: &Transaction<'_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        match deleted {
            Deleted::Host => propagation::operations::take_marks_of_host(
                &self.db,
                path,
                key,
                transaction,
                grove_version,
            ),
            Deleted::Nothing | Deleted::Element => Ok(()).wrap_with_cost(OperationCost::default()),
        }
    }

    /// Delete element with sectional storage function.
    ///
    /// # Dangling references
    ///
    /// Ordinary [`Reference`](crate::Element::Reference) elements are not
    /// tracked: any that point to the deleted element become dangling, and
    /// callers must manage their lifecycle. Under the default
    /// [`Check`](crate::BackwardsReferences::Check)
    /// declaration (`GROVE_V4`+), bidirectional references pointing at the
    /// deleted element are cascaded or the delete is refused, as described on
    /// [`Self::delete`]; a `DontCheck` delete of a participant is refused
    /// outright. See the
    /// [module-level documentation](self) for details.
    pub fn delete_with_sectional_storage_function<'db, B: AsRef<[u8]>>(
        &'db self,
        path: SubtreePath<B>,
        key: &[u8],
        options: Option<DeleteOptions>,
        transaction: TransactionArg<'db, '_, E>,
        split_removal_bytes_function: &mut impl FnMut(
            &mut ElementFlags,
            u32, // key removed bytes
            u32, // value removed bytes
        ) -> Result<
            (StorageRemovedBytes, StorageRemovedBytes),
            Error,
        >,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        check_grovedb_v0_with_cost!(
            "delete_with_sectional_storage_function",
            grove_version
                .grovedb_versions
                .operations
                .delete
                .delete_with_sectional_storage_function
        );
        let _storage_removal_version_guard =
            grovedb_costs::storage_cost::removal::use_basic_sectioned_removal_addition_version(
                grove_version
                    .grovedb_versions
                    .storage_costs
                    .add_basic_storage_removal_to_sectioned_storage_removal,
            );

        let mut cost = Default::default();
        if let Err(refused) = self.refuse_a_write(transaction, grove_version) {
            return Err(refused).wrap_with_cost(cost);
        }
        let calling_back_for_a_removal = match self.calling_back(transaction, grove_version) {
            Ok(calling_back) => calling_back,
            Err(error) => return Err(error).wrap_with_cost(cost),
        };
        let tx = TxRef::new(&self.db, transaction);

        let options = options.unwrap_or_default();
        let batch = E::Batch::default();

        let deleted = cost_return_on_error!(
            &mut cost,
            self.delete_internal_on_transaction(
                path.clone(),
                key,
                &options,
                tx.as_ref(),
                &mut |value, removed_key_bytes, removed_value_bytes| {
                    let mut element = Element::deserialize(value.as_slice(), grove_version)
                        .map_err(|e| MerkError::ClientCorruptionError(e.to_string()))?;
                    let maybe_flags = element.get_flags_mut();
                    match maybe_flags {
                        None => Ok((
                            BasicStorageRemoval(removed_key_bytes),
                            BasicStorageRemoval(removed_value_bytes),
                        )),
                        Some(flags) => propagation::inside(calling_back_for_a_removal, || {
                            split_removal_bytes_function(
                                flags,
                                removed_key_bytes,
                                removed_value_bytes,
                            )
                        })
                        .map_err(|e| MerkError::ClientCorruptionError(e.to_string())),
                    }
                },
                &batch,
                grove_version,
            )
        );

        // The callback has run: it may have stopped a write.
        if let Err(refused) = self.refuse_over_a_stop(transaction, grove_version) {
            return Err(refused).wrap_with_cost(cost);
        }
        cost_return_on_error!(
            &mut cost,
            self.db.apply_batch(batch, tx.as_ref()).map_err(Into::into)
        );
        cost_return_on_error!(
            &mut cost,
            self.take_marks_of_deleted(deleted, &path, key, tx.as_ref(), grove_version)
        );

        tx.commit_finalized(grove_version).add_cost(cost)
    }

    /// Delete if an empty tree.
    ///
    /// # Dangling references
    ///
    /// Ordinary [`Reference`](crate::Element::Reference) elements are not
    /// tracked: any that point to the deleted tree become dangling, and
    /// callers must manage their lifecycle. Under the default
    /// [`Check`](crate::BackwardsReferences::Check)
    /// declaration (`GROVE_V4`+), bidirectional references pointing at the
    /// deleted tree are cascaded or the delete is refused, as described on
    /// [`Self::delete`]; a `DontCheck` delete of a participant is refused
    /// outright. See the
    /// [module-level documentation](self) for details.
    pub fn delete_if_empty_tree<'db, 'b, B, P>(
        &'db self,
        path: P,
        key: &[u8],
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<bool, Error>
    where
        B: AsRef<[u8]> + 'b,
        P: Into<SubtreePath<'b, B>>,
    {
        check_grovedb_v0_with_cost!(
            "delete_if_empty_tree",
            grove_version
                .grovedb_versions
                .operations
                .delete
                .delete_if_empty_tree
        );

        let mut cost = Default::default();

        let batch = E::Batch::default();
        if let Err(refused) = self.refuse_a_write(transaction, grove_version) {
            return Err(refused).wrap_with_cost(cost);
        }
        let tx = TxRef::new(&self.db, transaction);
        let path: SubtreePath<B> = path.into();

        let deleted = cost_return_on_error!(
            &mut cost,
            self.delete_if_empty_tree_with_sectional_storage_function(
                path.clone(),
                key,
                tx.as_ref(),
                &mut |_, removed_key_bytes, removed_value_bytes| {
                    Ok((
                        BasicStorageRemoval(removed_key_bytes),
                        BasicStorageRemoval(removed_value_bytes),
                    ))
                },
                &batch,
                grove_version,
            )
        );

        cost_return_on_error!(
            &mut cost,
            self.db.apply_batch(batch, tx.as_ref()).map_err(Into::into)
        );
        cost_return_on_error!(
            &mut cost,
            self.take_marks_of_deleted(deleted, &path, key, tx.as_ref(), grove_version)
        );

        tx.commit_finalized(grove_version)
            .map_ok(|_| deleted != Deleted::Nothing)
            .add_cost(cost)
    }

    /// Delete if an empty tree with section storage function
    fn delete_if_empty_tree_with_sectional_storage_function<'db, B: AsRef<[u8]>>(
        &'db self,
        path: SubtreePath<B>,
        key: &[u8],
        transaction: &Transaction<'db, E>,
        split_removal_bytes_function: &mut impl FnMut(
            &mut ElementFlags,
            u32, // key removed bytes
            u32, // value removed bytes
        ) -> Result<
            (StorageRemovedBytes, StorageRemovedBytes),
            Error,
        >,
        batch: &E::Batch,
        grove_version: &GroveVersion,
    ) -> CostResult<Deleted, Error> {
        check_grovedb_v0_with_cost!(
            "delete_if_empty_tree_with_sectional_storage_function",
            grove_version
                .grovedb_versions
                .operations
                .delete
                .delete_if_empty_tree_with_sectional_storage_function
        );
        let _storage_removal_version_guard =
            grovedb_costs::storage_cost::removal::use_basic_sectioned_removal_addition_version(
                grove_version
                    .grovedb_versions
                    .storage_costs
                    .add_basic_storage_removal_to_sectioned_storage_removal,
            );

        let options = DeleteOptions {
            allow_deleting_non_empty_trees: false,
            deleting_non_empty_trees_returns_error: false,
            ..Default::default()
        };

        self.delete_internal_on_transaction(
            path,
            key,
            &options,
            transaction,
            &mut |value, removed_key_bytes, removed_value_bytes| {
                let mut element = Element::deserialize(value.as_slice(), grove_version)
                    .map_err(|e| MerkError::ClientCorruptionError(e.to_string()))?;
                let maybe_flags = element.get_flags_mut();
                match maybe_flags {
                    None => Ok((
                        BasicStorageRemoval(removed_key_bytes),
                        BasicStorageRemoval(removed_value_bytes),
                    )),
                    Some(flags) => {
                        split_removal_bytes_function(flags, removed_key_bytes, removed_value_bytes)
                            .map_err(|e| MerkError::ClientCorruptionError(e.to_string()))
                    }
                }
            },
            batch,
            grove_version,
        )
    }
}

#[cfg(feature = "engine_generic")]
#[cfg(all(test, grovedb_test_engine))]
mod tests {
    use crate::BackwardsReferences;
    use grovedb_costs::{
        storage_cost::{removal::StorageRemovedBytes::BasicStorageRemoval, StorageCost},
        OperationCost,
    };
    use grovedb_version::version::{v3::GROVE_V3, v5::GROVE_V5, GroveVersion};
    use pretty_assertions::assert_eq;

    use grovedb_path::SubtreePath;

    use crate::{
        operations::delete::{delete_up_tree::DeleteUpTreeOptions, ClearOptions, DeleteOptions},
        reference_path::ReferencePathType,
        tests::{
            common::{make_tree_with_bidi_references, EMPTY_PATH},
            make_empty_grovedb, make_test_grovedb, ANOTHER_TEST_LEAF, TEST_LEAF,
        },
        Element, Error,
    };

    /// Issue #686 regression: deleting a non-empty child tree must keep
    /// delete propagation on the PARENT's tree type. Under the legacy path
    /// the parent Merk was reopened labeled with the child's tree type.
    #[test]
    fn test_non_empty_tree_delete_under_count_tree_parent_updates_count() {
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);

        db.insert(
            [TEST_LEAF].as_ref(),
            b"parent",
            Element::empty_count_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful count tree insert");
        db.insert(
            [TEST_LEAF, b"parent"].as_ref(),
            b"child",
            Element::empty_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful child tree insert");
        db.insert(
            [TEST_LEAF, b"parent", b"child"].as_ref(),
            b"leaf",
            Element::new_item(b"value".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful child item insert");

        let before = db
            .get([TEST_LEAF].as_ref(), b"parent", None, grove_version)
            .unwrap()
            .expect("expected parent count tree");
        assert!(matches!(before, Element::CountTree(_, 1, _)));

        db.delete(
            [TEST_LEAF, b"parent"].as_ref(),
            b"child",
            Some(DeleteOptions {
                allow_deleting_non_empty_trees: true,
                deleting_non_empty_trees_returns_error: false,
                ..Default::default()
            }),
            None,
            grove_version,
        )
        .unwrap()
        .expect("delete non-empty child tree");

        let after = db
            .get([TEST_LEAF].as_ref(), b"parent", None, grove_version)
            .unwrap()
            .expect("expected parent count tree");
        assert!(matches!(after, Element::CountTree(_, 0, _)));
        let issues = db
            .verify_grovedb(None, false, true, grove_version)
            .expect("verify grovedb");
        assert!(issues.is_empty(), "verification issues: {:?}", issues);
    }

    /// Issue #686 regression: CountSumTree parent with a SumTree child —
    /// both count and sum must settle after deleting the populated child.
    #[test]
    fn test_non_empty_tree_delete_under_count_sum_tree_parent_updates_count_and_sum() {
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);

        db.insert(
            [TEST_LEAF].as_ref(),
            b"parent",
            Element::empty_count_sum_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful count sum tree insert");
        db.insert(
            [TEST_LEAF, b"parent"].as_ref(),
            b"child",
            Element::empty_sum_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful child sum tree insert");
        db.insert(
            [TEST_LEAF, b"parent", b"child"].as_ref(),
            b"leaf",
            Element::new_sum_item(7),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful child sum item insert");

        let before = db
            .get([TEST_LEAF].as_ref(), b"parent", None, grove_version)
            .unwrap()
            .expect("expected parent count sum tree");
        assert!(matches!(before, Element::CountSumTree(_, 1, 7, _)));

        db.delete(
            [TEST_LEAF, b"parent"].as_ref(),
            b"child",
            Some(DeleteOptions {
                allow_deleting_non_empty_trees: true,
                deleting_non_empty_trees_returns_error: false,
                ..Default::default()
            }),
            None,
            grove_version,
        )
        .unwrap()
        .expect("delete non-empty child tree");

        let after = db
            .get([TEST_LEAF].as_ref(), b"parent", None, grove_version)
            .unwrap()
            .expect("expected parent count sum tree");
        assert!(matches!(after, Element::CountSumTree(_, 0, 0, _)));
        let issues = db
            .verify_grovedb(None, false, true, grove_version)
            .expect("verify grovedb");
        assert!(issues.is_empty(), "verification issues: {:?}", issues);
    }

    /// Issue #686, the case that actually diverges on current code: a
    /// Provable* parent's link hash embeds its aggregate
    /// (`hash_for_link`), so reopening the parent labeled with the child's
    /// plain-tree type (legacy path) commits a wrong link hash into the
    /// grandparent. Under GROVE_V4 the already-open parent Merk is reused
    /// and the binding stays consistent.
    #[test]
    fn test_non_empty_tree_delete_under_provable_count_tree_parent_v4_keeps_binding() {
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);

        db.insert(
            [TEST_LEAF].as_ref(),
            b"parent",
            Element::empty_provable_count_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful provable count tree insert");
        // A sibling keeps the parent Merk non-empty after the delete so the
        // link hash is actually recomputed during propagation.
        db.insert(
            [TEST_LEAF, b"parent"].as_ref(),
            b"sibling",
            Element::new_item(b"s".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful sibling insert");
        db.insert(
            [TEST_LEAF, b"parent"].as_ref(),
            b"child",
            Element::empty_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful child tree insert");
        db.insert(
            [TEST_LEAF, b"parent", b"child"].as_ref(),
            b"leaf",
            Element::new_item(b"value".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful child item insert");

        db.delete(
            [TEST_LEAF, b"parent"].as_ref(),
            b"child",
            Some(DeleteOptions {
                allow_deleting_non_empty_trees: true,
                deleting_non_empty_trees_returns_error: false,
                ..Default::default()
            }),
            None,
            grove_version,
        )
        .unwrap()
        .expect("delete non-empty child tree");

        let issues = db
            .verify_grovedb(None, false, true, grove_version)
            .expect("verify grovedb");
        assert!(issues.is_empty(), "verification issues: {:?}", issues);
    }

    /// GROVE_V3 must keep the legacy path byte-for-byte: the same scenario
    /// as `..._v4_keeps_binding` leaves a wrong link hash in the
    /// grandparent, which `verify_grovedb` reports. Any such delete that
    /// happened on a live v3 chain committed that hash into a consensus
    /// root, so replay must reproduce it.
    #[test]
    fn test_non_empty_tree_delete_under_provable_count_tree_parent_v3_keeps_legacy() {
        let grove_version = &GROVE_V3;
        let db = make_test_grovedb(grove_version);

        db.insert(
            [TEST_LEAF].as_ref(),
            b"parent",
            Element::empty_provable_count_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful provable count tree insert");
        db.insert(
            [TEST_LEAF, b"parent"].as_ref(),
            b"sibling",
            Element::new_item(b"s".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful sibling insert");
        db.insert(
            [TEST_LEAF, b"parent"].as_ref(),
            b"child",
            Element::empty_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful child tree insert");
        db.insert(
            [TEST_LEAF, b"parent", b"child"].as_ref(),
            b"leaf",
            Element::new_item(b"value".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful child item insert");

        db.delete(
            [TEST_LEAF, b"parent"].as_ref(),
            b"child",
            Some(DeleteOptions {
                allow_deleting_non_empty_trees: true,
                deleting_non_empty_trees_returns_error: false,
                ..Default::default()
            }),
            None,
            grove_version,
        )
        .unwrap()
        .expect("legacy delete non-empty child tree");

        let issues = db
            .verify_grovedb(None, false, true, grove_version)
            .expect("verify grovedb");
        assert!(
            !issues.is_empty(),
            "legacy v3 path is expected to leave a mismatched parent link hash; if this now \
             verifies clean, the v3 behavior changed — that breaks replay compatibility"
        );
    }

    /// Issue #686, panic variant: deleting a non-empty Provable* CHILD under
    /// a plain parent made the legacy path reopen the parent labeled
    /// ProvableCountTree; `hash_for_link` then panics on the parent's basic
    /// nodes. Fixed under GROVE_V4 by reusing the correctly-labeled parent.
    #[test]
    fn test_non_empty_provable_child_delete_under_normal_parent_v4_no_panic() {
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);

        db.insert(
            [TEST_LEAF].as_ref(),
            b"child",
            Element::empty_provable_count_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful provable count child insert");
        db.insert(
            [TEST_LEAF].as_ref(),
            b"sibling",
            Element::new_item(b"s".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful sibling insert");
        db.insert(
            [TEST_LEAF, b"child"].as_ref(),
            b"leaf",
            Element::new_item(b"value".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful child item insert");

        db.delete(
            [TEST_LEAF].as_ref(),
            b"child",
            Some(DeleteOptions {
                allow_deleting_non_empty_trees: true,
                deleting_non_empty_trees_returns_error: false,
                ..Default::default()
            }),
            None,
            grove_version,
        )
        .unwrap()
        .expect("delete non-empty provable child tree");

        let issues = db
            .verify_grovedb(None, false, true, grove_version)
            .expect("verify grovedb");
        assert!(issues.is_empty(), "verification issues: {:?}", issues);
    }

    /// Pins the legacy panic on GROVE_V3 (see
    /// `..._v4_no_panic`). If this stops panicking the v3 code path
    /// changed, which would break replay compatibility.
    #[test]
    #[should_panic(expected = "ProvableCountTree::hash_for_link")]
    fn test_non_empty_provable_child_delete_under_normal_parent_v3_panics() {
        let grove_version = &GROVE_V3;
        let db = make_test_grovedb(grove_version);

        db.insert(
            [TEST_LEAF].as_ref(),
            b"child",
            Element::empty_provable_count_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful provable count child insert");
        db.insert(
            [TEST_LEAF].as_ref(),
            b"sibling",
            Element::new_item(b"s".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful sibling insert");
        db.insert(
            [TEST_LEAF, b"child"].as_ref(),
            b"leaf",
            Element::new_item(b"value".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful child item insert");

        let _ = db.delete(
            [TEST_LEAF].as_ref(),
            b"child",
            Some(DeleteOptions {
                allow_deleting_non_empty_trees: true,
                deleting_non_empty_trees_returns_error: false,
                ..Default::default()
            }),
            None,
            grove_version,
        );
    }

    /// GROVE_V3 keeps the legacy (version 0) delete path for plain aggregate
    /// parents: the delete still lands and — on current code — the count
    /// settles correctly (aggregates are read from node feature types, so
    /// the mislabeled reopen is benign for non-Provable parents).
    #[test]
    fn test_legacy_non_empty_tree_delete_keeps_version_0_path() {
        let grove_version = &GROVE_V3;
        let db = make_test_grovedb(grove_version);

        db.insert(
            [TEST_LEAF].as_ref(),
            b"parent",
            Element::empty_count_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful count tree insert");
        db.insert(
            [TEST_LEAF, b"parent"].as_ref(),
            b"child",
            Element::empty_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful child tree insert");
        db.insert(
            [TEST_LEAF, b"parent", b"child"].as_ref(),
            b"leaf",
            Element::new_item(b"value".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful child item insert");

        db.delete(
            [TEST_LEAF, b"parent"].as_ref(),
            b"child",
            Some(DeleteOptions {
                allow_deleting_non_empty_trees: true,
                deleting_non_empty_trees_returns_error: false,
                ..Default::default()
            }),
            None,
            grove_version,
        )
        .unwrap()
        .expect("legacy delete non-empty child tree");

        assert!(matches!(
            db.get(
                [TEST_LEAF, b"parent"].as_ref(),
                b"child",
                None,
                grove_version
            )
            .unwrap(),
            Err(Error::PathKeyNotFound(_))
        ));
        let after = db
            .get([TEST_LEAF].as_ref(), b"parent", None, grove_version)
            .unwrap()
            .expect("expected parent count tree");
        assert!(matches!(after, Element::CountTree(_, 0, _)));
    }

    #[test]
    fn test_empty_subtree_deletion_without_transaction() {
        let grove_version = GroveVersion::latest();
        let _element = Element::new_item(b"ayy".to_vec());
        let db = make_test_grovedb(grove_version);
        // Insert some nested subtrees
        db.insert(
            [TEST_LEAF].as_ref(),
            b"key1",
            Element::empty_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful subtree 1 insert");
        db.insert(
            [TEST_LEAF].as_ref(),
            b"key4",
            Element::empty_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful subtree 3 insert");

        let root_hash = db.root_hash(None, grove_version).unwrap().unwrap();
        db.delete([TEST_LEAF].as_ref(), b"key1", None, None, grove_version)
            .unwrap()
            .expect("unable to delete subtree");
        assert!(matches!(
            db.get(
                [TEST_LEAF, b"key1", b"key2"].as_ref(),
                b"key3",
                None,
                grove_version
            )
            .unwrap(),
            Err(Error::PathParentLayerNotFound(_))
        ));
        // assert_eq!(db.subtrees.len().unwrap(), 3); // TEST_LEAF, ANOTHER_TEST_LEAF
        // TEST_LEAF.key4 stay
        assert!(db
            .get(EMPTY_PATH, TEST_LEAF, None, grove_version)
            .unwrap()
            .is_ok());
        assert!(db
            .get(EMPTY_PATH, ANOTHER_TEST_LEAF, None, grove_version)
            .unwrap()
            .is_ok());
        assert!(db
            .get([TEST_LEAF].as_ref(), b"key4", None, grove_version)
            .unwrap()
            .is_ok());
        assert_ne!(
            root_hash,
            db.root_hash(None, grove_version).unwrap().unwrap()
        );
    }

    #[test]
    fn test_empty_subtree_deletion_with_transaction() {
        let grove_version = GroveVersion::latest();
        let _element = Element::new_item(b"ayy".to_vec());

        let db = make_test_grovedb(grove_version);
        let transaction = db.start_transaction();

        // Insert some nested subtrees
        db.insert(
            [TEST_LEAF].as_ref(),
            b"key1",
            Element::empty_tree(),
            None,
            Some(&transaction),
            grove_version,
        )
        .unwrap()
        .expect("successful subtree 1 insert");
        db.insert(
            [TEST_LEAF].as_ref(),
            b"key4",
            Element::empty_tree(),
            None,
            Some(&transaction),
            grove_version,
        )
        .unwrap()
        .expect("successful subtree 3 insert");

        db.delete(
            [TEST_LEAF].as_ref(),
            b"key1",
            None,
            Some(&transaction),
            grove_version,
        )
        .unwrap()
        .expect("unable to delete subtree");
        assert!(matches!(
            db.get(
                [TEST_LEAF, b"key1", b"key2"].as_ref(),
                b"key3",
                Some(&transaction),
                grove_version
            )
            .unwrap(),
            Err(Error::PathParentLayerNotFound(_))
        ));
        db.finalize(&transaction, grove_version)
            .unwrap()
            .expect("the finalize");
        db.commit_transaction(transaction)
            .unwrap()
            .expect("cannot commit transaction");
        assert!(matches!(
            db.get([TEST_LEAF].as_ref(), b"key1", None, grove_version)
                .unwrap(),
            Err(Error::PathKeyNotFound(_))
        ));
        assert!(db
            .get([TEST_LEAF].as_ref(), b"key4", None, grove_version)
            .unwrap()
            .is_ok());
    }

    #[test]
    fn test_subtree_deletion_if_empty_with_transaction() {
        let grove_version = GroveVersion::latest();
        let element = Element::new_item(b"value".to_vec());
        let db = make_test_grovedb(grove_version);

        let transaction = db.start_transaction();

        // Insert some nested subtrees
        db.insert(
            [TEST_LEAF].as_ref(),
            b"level1-A",
            Element::empty_tree(),
            None,
            Some(&transaction),
            grove_version,
        )
        .unwrap()
        .expect("successful subtree insert A on level 1");
        db.insert(
            [TEST_LEAF, b"level1-A"].as_ref(),
            b"level2-A",
            Element::empty_tree(),
            None,
            Some(&transaction),
            grove_version,
        )
        .unwrap()
        .expect("successful subtree insert A on level 2");
        db.insert(
            [TEST_LEAF, b"level1-A"].as_ref(),
            b"level2-B",
            Element::empty_tree(),
            None,
            Some(&transaction),
            grove_version,
        )
        .unwrap()
        .expect("successful subtree insert B on level 2");
        // Insert an element into subtree
        db.insert(
            [TEST_LEAF, b"level1-A", b"level2-A"].as_ref(),
            b"level3-A",
            element,
            None,
            Some(&transaction),
            grove_version,
        )
        .unwrap()
        .expect("successful value insert");
        db.insert(
            [TEST_LEAF].as_ref(),
            b"level1-B",
            Element::empty_tree(),
            None,
            Some(&transaction),
            grove_version,
        )
        .unwrap()
        .expect("successful subtree insert B on level 1");

        db.finalize(&transaction, grove_version)
            .unwrap()
            .expect("the finalize");
        db.commit_transaction(transaction)
            .unwrap()
            .expect("cannot commit changes");

        // Currently we have:
        // Level 1:            A
        //                    / \
        // Level 2:          A   B
        //                   |
        // Level 3:          A: value

        let transaction = db.start_transaction();

        let deleted = db
            .delete_if_empty_tree(
                [TEST_LEAF].as_ref(),
                b"level1-A",
                Some(&transaction),
                grove_version,
            )
            .unwrap()
            .expect("unable to delete subtree");
        assert!(!deleted);

        let deleted = db
            .delete_up_tree_while_empty(
                [TEST_LEAF, b"level1-A", b"level2-A"].as_ref(),
                b"level3-A",
                &DeleteUpTreeOptions {
                    stop_path_height: Some(0),
                    ..Default::default()
                },
                Some(&transaction),
                grove_version,
            )
            .unwrap()
            .expect("unable to delete subtree");
        assert_eq!(deleted, 2);

        assert!(matches!(
            db.get(
                [TEST_LEAF, b"level1-A", b"level2-A"].as_ref(),
                b"level3-A",
                Some(&transaction),
                grove_version
            )
            .unwrap(),
            Err(Error::PathParentLayerNotFound(_))
        ));

        assert!(matches!(
            db.get(
                [TEST_LEAF, b"level1-A"].as_ref(),
                b"level2-A",
                Some(&transaction),
                grove_version
            )
            .unwrap(),
            Err(Error::PathKeyNotFound(_))
        ));

        assert!(matches!(
            db.get(
                [TEST_LEAF].as_ref(),
                b"level1-A",
                Some(&transaction),
                grove_version
            )
            .unwrap(),
            Ok(Element::Tree(..)),
        ));
    }

    #[test]
    fn test_subtree_deletion_if_empty_without_transaction() {
        let grove_version = GroveVersion::latest();
        let element = Element::new_item(b"value".to_vec());
        let db = make_test_grovedb(grove_version);

        // Insert some nested subtrees
        db.insert(
            [TEST_LEAF].as_ref(),
            b"level1-A",
            Element::empty_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful subtree insert A on level 1");
        db.insert(
            [TEST_LEAF, b"level1-A"].as_ref(),
            b"level2-A",
            Element::empty_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful subtree insert A on level 2");
        db.insert(
            [TEST_LEAF, b"level1-A"].as_ref(),
            b"level2-B",
            Element::empty_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful subtree insert B on level 2");
        // Insert an element into subtree
        db.insert(
            [TEST_LEAF, b"level1-A", b"level2-A"].as_ref(),
            b"level3-A",
            element,
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful value insert");
        db.insert(
            [TEST_LEAF].as_ref(),
            b"level1-B",
            Element::empty_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful subtree insert B on level 1");

        // Currently we have:
        // Level 1:            A
        //                    / \
        // Level 2:          A   B
        //                   |
        // Level 3:          A: value

        let deleted = db
            .delete_if_empty_tree([TEST_LEAF].as_ref(), b"level1-A", None, grove_version)
            .unwrap()
            .expect("unable to delete subtree");
        assert!(!deleted);

        let deleted = db
            .delete_up_tree_while_empty(
                [TEST_LEAF, b"level1-A", b"level2-A"].as_ref(),
                b"level3-A",
                &DeleteUpTreeOptions {
                    stop_path_height: Some(0),
                    ..Default::default()
                },
                None,
                grove_version,
            )
            .unwrap()
            .expect("unable to delete subtree");
        assert_eq!(deleted, 2);

        assert!(matches!(
            db.get(
                [TEST_LEAF, b"level1-A", b"level2-A"].as_ref(),
                b"level3-A",
                None,
                grove_version
            )
            .unwrap(),
            Err(Error::PathParentLayerNotFound(_))
        ));

        assert!(matches!(
            db.get(
                [TEST_LEAF, b"level1-A"].as_ref(),
                b"level2-A",
                None,
                grove_version
            )
            .unwrap(),
            Err(Error::PathKeyNotFound(_))
        ));

        assert!(matches!(
            db.get([TEST_LEAF].as_ref(), b"level1-A", None, grove_version)
                .unwrap(),
            Ok(Element::Tree(..)),
        ));
    }

    #[test]
    fn test_recurring_deletion_through_subtrees_with_transaction() {
        let grove_version = GroveVersion::latest();
        let element = Element::new_item(b"ayy".to_vec());

        let db = make_test_grovedb(grove_version);
        let transaction = db.start_transaction();

        // Insert some nested subtrees
        db.insert(
            [TEST_LEAF].as_ref(),
            b"key1",
            Element::empty_tree(),
            None,
            Some(&transaction),
            grove_version,
        )
        .unwrap()
        .expect("successful subtree 1 insert");
        db.insert(
            [TEST_LEAF, b"key1"].as_ref(),
            b"key2",
            Element::empty_tree(),
            None,
            Some(&transaction),
            grove_version,
        )
        .unwrap()
        .expect("successful subtree 2 insert");

        // Insert an element into subtree
        db.insert(
            [TEST_LEAF, b"key1", b"key2"].as_ref(),
            b"key3",
            element,
            None,
            Some(&transaction),
            grove_version,
        )
        .unwrap()
        .expect("successful value insert");
        db.insert(
            [TEST_LEAF].as_ref(),
            b"key4",
            Element::empty_tree(),
            None,
            Some(&transaction),
            grove_version,
        )
        .unwrap()
        .expect("successful subtree 3 insert");

        db.delete(
            [TEST_LEAF].as_ref(),
            b"key1",
            Some(DeleteOptions {
                allow_deleting_non_empty_trees: true,
                deleting_non_empty_trees_returns_error: false,
                ..Default::default()
            }),
            Some(&transaction),
            grove_version,
        )
        .unwrap()
        .expect("unable to delete subtree");
        assert!(matches!(
            db.get(
                [TEST_LEAF, b"key1", b"key2"].as_ref(),
                b"key3",
                Some(&transaction),
                grove_version
            )
            .unwrap(),
            Err(Error::PathParentLayerNotFound(_))
        ));
        db.finalize(&transaction, grove_version)
            .unwrap()
            .expect("the finalize");
        db.commit_transaction(transaction)
            .unwrap()
            .expect("cannot commit transaction");
        assert!(matches!(
            db.get([TEST_LEAF].as_ref(), b"key1", None, grove_version)
                .unwrap(),
            Err(Error::PathKeyNotFound(_))
        ));
        db.get([TEST_LEAF].as_ref(), b"key4", None, grove_version)
            .unwrap()
            .expect("expected to get key4");
    }

    #[test]
    fn test_recurring_deletion_through_subtrees_without_transaction() {
        let grove_version = GroveVersion::latest();
        let element = Element::new_item(b"ayy".to_vec());

        let db = make_test_grovedb(grove_version);

        // Insert some nested subtrees
        db.insert(
            [TEST_LEAF].as_ref(),
            b"key1",
            Element::empty_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful subtree 1 insert");
        db.insert(
            [TEST_LEAF, b"key1"].as_ref(),
            b"key2",
            Element::empty_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful subtree 2 insert");

        // Insert an element into subtree
        db.insert(
            [TEST_LEAF, b"key1", b"key2"].as_ref(),
            b"key3",
            element,
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful value insert");
        db.insert(
            [TEST_LEAF].as_ref(),
            b"key4",
            Element::empty_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful subtree 3 insert");

        db.delete(
            [TEST_LEAF].as_ref(),
            b"key1",
            Some(DeleteOptions {
                allow_deleting_non_empty_trees: true,
                deleting_non_empty_trees_returns_error: false,
                ..Default::default()
            }),
            None,
            grove_version,
        )
        .unwrap()
        .expect("unable to delete subtree");
        assert!(matches!(
            db.get(
                [TEST_LEAF, b"key1", b"key2"].as_ref(),
                b"key3",
                None,
                grove_version
            )
            .unwrap(),
            Err(Error::PathParentLayerNotFound(_))
        ));
        assert!(matches!(
            db.get([TEST_LEAF].as_ref(), b"key1", None, grove_version)
                .unwrap(),
            Err(Error::PathKeyNotFound(_))
        ));
        assert!(db
            .get([TEST_LEAF].as_ref(), b"key4", None, grove_version)
            .unwrap()
            .is_ok());
    }

    #[test]
    fn test_item_deletion() {
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);
        let element = Element::new_item(b"ayy".to_vec());
        db.insert(
            [TEST_LEAF].as_ref(),
            b"key",
            element,
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful insert");
        let root_hash = db.root_hash(None, grove_version).unwrap().unwrap();
        assert!(db
            .delete([TEST_LEAF].as_ref(), b"key", None, None, grove_version)
            .unwrap()
            .is_ok());
        assert!(matches!(
            db.get([TEST_LEAF].as_ref(), b"key", None, grove_version)
                .unwrap(),
            Err(Error::PathKeyNotFound(_))
        ));
        assert_ne!(
            root_hash,
            db.root_hash(None, grove_version).unwrap().unwrap()
        );
    }

    #[test]
    fn test_delete_one_item_cost() {
        let grove_version = GroveVersion::latest();
        let db = make_empty_grovedb();
        let tx = db.start_transaction();

        let insertion_cost = db
            .insert(
                EMPTY_PATH,
                b"key1",
                Element::new_item(b"cat".to_vec()),
                None,
                Some(&tx),
                grove_version,
            )
            .cost_as_result()
            .expect("expected to insert");

        let cost = db
            .delete(EMPTY_PATH, b"key1", None, Some(&tx), grove_version)
            .cost_as_result()
            .expect("expected to delete");

        assert_eq!(
            insertion_cost.storage_cost.added_bytes,
            cost.storage_cost.removed_bytes.total_removed_bytes()
        );
        // Explanation for 147 storage removed bytes

        // Key -> 37 bytes
        // 32 bytes for the key prefix
        // 4 bytes for the key
        // 1 byte for key_size (required space for 36)

        // Value -> 72
        //   1 for the flag option (but no flags)
        //   1 for the enum type item
        //   3 for "cat"
        //   1 for cat length
        //   1 for Basic Merk
        // 32 for node hash
        // 32 for value hash (trees have this for free)
        // 1 byte for the value_size (required space for 70)

        // Parent Hook -> 40
        // Key Bytes 4
        // Hash Size 32
        // Key Length 1
        // Child Heights 2
        // Sum 1

        // Total 37 + 72 + 40 = 149

        // Hash node calls
        // everything is empty, so no need for hashes?
        assert_eq!(
            cost,
            OperationCost {
                seek_count: 4, // V4 reuses the observed node.
                storage_cost: StorageCost {
                    added_bytes: 0,
                    replaced_bytes: 0,
                    removed_bytes: BasicStorageRemoval(149)
                },
                storage_loaded_bytes: 77,
                hash_node_calls: 0,
                sinsemilla_hash_calls: 0,
            }
        );
    }

    #[test]
    fn test_delete_one_sum_item_cost() {
        let grove_version = &GROVE_V5;
        let db = make_empty_grovedb();
        let tx = db.start_transaction();

        db.insert(
            EMPTY_PATH,
            b"sum_tree",
            Element::empty_sum_tree(),
            None,
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("expected to insert");

        let insertion_cost = db
            .insert(
                [b"sum_tree".as_slice()].as_ref(),
                b"key1",
                Element::new_sum_item(15000),
                None,
                Some(&tx),
                grove_version,
            )
            .cost_as_result()
            .expect("expected to insert");

        let cost = db
            .delete(
                [b"sum_tree".as_slice()].as_ref(),
                b"key1",
                None,
                Some(&tx),
                grove_version,
            )
            .cost_as_result()
            .expect("expected to delete");

        assert_eq!(
            insertion_cost.storage_cost.added_bytes,
            cost.storage_cost.removed_bytes.total_removed_bytes()
        );
        // Explanation for 171 storage removed bytes

        // Key -> 37 bytes
        // 32 bytes for the key prefix
        // 4 bytes for the key
        // 1 byte for key_size (required space for 36)

        // Value -> 85
        //   1 for the flag option (but no flags)
        //   1 for the enum type sum item
        //   9 for the sum item
        // 32 for node hash
        // 32 for value hash (trees have this for free)
        // 9 for the feature type
        // 1 byte for the value_size (required space for 70)

        // Parent Hook -> 48
        // Key Bytes 4
        // Hash Size 32
        // Key Length 1
        // Child Heights 2
        // Summed Merk 9

        // Total 37 + 85 + 48 = 170

        // Hash node calls
        // everything is empty, so no need for hashes?
        assert_eq!(
            cost,
            OperationCost {
                seek_count: 6, // V4 reuses the observed node.
                storage_cost: StorageCost {
                    added_bytes: 0,
                    replaced_bytes: 91,
                    removed_bytes: BasicStorageRemoval(170)
                },
                storage_loaded_bytes: 252,
                hash_node_calls: 4,
                sinsemilla_hash_calls: 0,
            }
        );
    }

    #[test]
    fn test_delete_one_item_in_sum_tree_cost() {
        let grove_version = &GROVE_V5;
        let db = make_empty_grovedb();
        let tx = db.start_transaction();

        db.insert(
            EMPTY_PATH,
            b"sum_tree",
            Element::empty_sum_tree(),
            None,
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .expect("expected to insert");

        let insertion_cost = db
            .insert(
                [b"sum_tree".as_slice()].as_ref(),
                b"key1",
                Element::new_item(b"hello".to_vec()),
                None,
                Some(&tx),
                grove_version,
            )
            .cost_as_result()
            .expect("expected to insert");

        let cost = db
            .delete(
                [b"sum_tree".as_slice()].as_ref(),
                b"key1",
                None,
                Some(&tx),
                grove_version,
            )
            .cost_as_result()
            .expect("expected to delete");

        assert_eq!(
            insertion_cost.storage_cost.added_bytes,
            cost.storage_cost.removed_bytes.total_removed_bytes()
        );
        // Explanation for 171 storage removed bytes

        // Key -> 37 bytes
        // 32 bytes for the key prefix
        // 4 bytes for the key
        // 1 byte for key_size (required space for 36)

        // Value -> 82
        //   1 for the flag option (but no flags)
        //   1 for the enum type sum item
        //   5 for the item
        //   1 for the item len
        // 32 for node hash
        // 32 for value hash (trees have this for free)
        // 9 for the feature type
        // 1 byte for the value_size (required space for 70)

        // Parent Hook -> 48
        // Key Bytes 4
        // Hash Size 32
        // Key Length 1
        // Child Heights 2
        // Summed Merk 9

        // Total 37 + 82 + 48 = 167

        // Hash node calls
        // everything is empty, so no need for hashes?
        assert_eq!(
            cost,
            OperationCost {
                seek_count: 6, // V4 reuses the observed node.
                storage_cost: StorageCost {
                    added_bytes: 0,
                    replaced_bytes: 91,
                    removed_bytes: BasicStorageRemoval(167)
                },
                storage_loaded_bytes: 251,
                hash_node_calls: 4,
                sinsemilla_hash_calls: 0,
            }
        );
    }

    #[test]
    fn test_subtree_clear() {
        let grove_version = GroveVersion::latest();
        let element = Element::new_item(b"ayy".to_vec());

        let db = make_test_grovedb(grove_version);

        // Insert some nested subtrees
        db.insert(
            [TEST_LEAF].as_ref(),
            b"key1",
            Element::empty_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful subtree 1 insert");
        db.insert(
            [TEST_LEAF, b"key1"].as_ref(),
            b"key2",
            Element::empty_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful subtree 2 insert");

        // Insert an element into subtree
        db.insert(
            [TEST_LEAF, b"key1", b"key2"].as_ref(),
            b"key3",
            element,
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful value insert");
        db.insert(
            [TEST_LEAF].as_ref(),
            b"key4",
            Element::empty_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful subtree 3 insert");

        let key1_tree = db
            .get([TEST_LEAF].as_ref(), b"key1", None, grove_version)
            .unwrap()
            .unwrap();
        assert!(!matches!(key1_tree, Element::Tree(None, _)));

        let transaction = db.start_transaction();

        let key1_merk = db
            .open_transactional_merk_at_path(
                [TEST_LEAF, b"key1"].as_ref().into(),
                &transaction,
                None,
                grove_version,
            )
            .unwrap()
            .unwrap();
        assert_ne!(key1_merk.root_hash().unwrap(), [0; 32]);

        let root_hash_before_clear = db.root_hash(None, grove_version).unwrap().unwrap();
        db.clear_subtree([TEST_LEAF, b"key1"].as_ref(), None, None, grove_version)
            .expect_err("unable to delete subtree");

        let success = db
            .clear_subtree(
                [TEST_LEAF, b"key1"].as_ref(),
                Some(ClearOptions {
                    backwards_references: BackwardsReferences::Check,
                    check_for_subtrees: true,
                    allow_deleting_subtrees: false,
                    trying_to_clear_with_subtrees_returns_error: false,
                }),
                None,
                grove_version,
            )
            .expect("expected no error");
        assert!(!success);

        let success = db
            .clear_subtree(
                [TEST_LEAF, b"key1"].as_ref(),
                Some(ClearOptions {
                    backwards_references: BackwardsReferences::Check,
                    check_for_subtrees: true,
                    allow_deleting_subtrees: true,
                    trying_to_clear_with_subtrees_returns_error: false,
                }),
                None,
                grove_version,
            )
            .expect("unable to delete subtree");

        assert!(success);

        assert!(matches!(
            db.get([TEST_LEAF, b"key1"].as_ref(), b"key2", None, grove_version)
                .unwrap(),
            Err(Error::PathKeyNotFound(_))
        ));
        assert!(matches!(
            db.get(
                [TEST_LEAF, b"key1", b"key2"].as_ref(),
                b"key3",
                None,
                grove_version
            )
            .unwrap(),
            Err(Error::PathParentLayerNotFound(_))
        ));
        let key1_tree = db
            .get([TEST_LEAF].as_ref(), b"key1", None, grove_version)
            .unwrap()
            .unwrap();
        assert!(matches!(key1_tree, Element::Tree(None, _)));

        let transaction = db.start_transaction();

        let key1_merk = db
            .open_transactional_merk_at_path(
                [TEST_LEAF, b"key1"].as_ref().into(),
                &transaction,
                None,
                grove_version,
            )
            .unwrap()
            .unwrap();
        assert_eq!(key1_merk.root_hash().unwrap(), [0; 32]);

        let root_hash_after_clear = db.root_hash(None, grove_version).unwrap().unwrap();
        assert_ne!(root_hash_before_clear, root_hash_after_clear);
    }

    /// Documents known behavior: deleting a referenced element leaves a
    /// dangling reference.  Following the dangling reference must return
    /// `CorruptedReferencePathKeyNotFound` (safe failure), never wrong data.
    #[test]
    fn test_delete_referenced_element_leaves_dangling_reference() {
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);

        // Step 1: Insert an item that will be referenced.
        db.insert(
            [TEST_LEAF].as_ref(),
            b"target_item",
            Element::new_item(b"hello".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful target item insert");

        // Step 2: Insert a reference pointing to the item.
        db.insert(
            [TEST_LEAF].as_ref(),
            b"ref_to_target",
            Element::new_reference(ReferencePathType::AbsolutePathReference(vec![
                TEST_LEAF.to_vec(),
                b"target_item".to_vec(),
            ])),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful reference insert");

        // Sanity check: following the reference resolves to the target item.
        let result = db
            .get([TEST_LEAF].as_ref(), b"ref_to_target", None, grove_version)
            .unwrap()
            .expect("expected successful get through reference");
        assert_eq!(result, Element::new_item(b"hello".to_vec()));

        // Step 3: Delete the target item without removing the reference first.
        // GroveDB does not track backward references, so this succeeds.
        db.delete(
            [TEST_LEAF].as_ref(),
            b"target_item",
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("successful delete of referenced item");

        // Step 4: The reference still exists in the database.
        let raw_ref = db
            .get_raw(
                [TEST_LEAF].as_ref().into(),
                b"ref_to_target",
                None,
                grove_version,
            )
            .unwrap()
            .expect("reference element should still exist");
        assert!(
            matches!(raw_ref, Element::Reference(..)),
            "expected a Reference element, got {:?}",
            raw_ref
        );

        // Step 5: Following the now-dangling reference must return
        // CorruptedReferencePathKeyNotFound, NOT wrong data.
        let err = db
            .get([TEST_LEAF].as_ref(), b"ref_to_target", None, grove_version)
            .unwrap()
            .expect_err("expected error when following dangling reference");
        assert!(
            matches!(err, Error::CorruptedReferencePathKeyNotFound(_)),
            "expected CorruptedReferencePathKeyNotFound, got {:?}",
            err
        );
    }

    #[test]
    fn delete_item_with_backward_references() {
        // Deletion of an item with backward references shall trigger cascade
        // deletions if the flag is set
        let version = GroveVersion::latest();
        let db = make_tree_with_bidi_references(version);

        assert!(db
            .get(&[TEST_LEAF, b"innertree"], b"ref", None, version)
            .unwrap()
            .is_ok());

        db.delete(
            &[b"deep_leaf".as_ref(), b"deep_node_1", b"deeper_2"],
            b"key5",
            Some(DeleteOptions {
                allow_deleting_non_empty_trees: false,
                deleting_non_empty_trees_returns_error: true,
                base_root_storage_is_free: true,
                validate_tree_at_path_exists: true,
                backwards_references: BackwardsReferences::Check,
            }),
            None,
            version,
        )
        .unwrap()
        .unwrap();

        assert!(matches!(
            db.get(&[TEST_LEAF, b"innertree"], b"ref", None, version)
                .unwrap(),
            Err(Error::PathKeyNotFound(_))
        ));
    }

    #[test]
    fn recursive_deletion_with_bidirectional_references() {
        // The purpose of this test is to check if bidirectional references
        // chain propagation works properly when a part of it happens to be
        // under a recursive deletion effect.
        // The expected result is that references inside test_leaf and
        // another_test_leaf shall be deleted as well; those that happened
        // to be inside of deep_leaf are gone with the deleted subtree.

        let version = GroveVersion::latest();

        let db = make_tree_with_bidi_references(version);

        let transaction = db.start_transaction();

        // Perform recursive deletion:
        db.delete(
            SubtreePath::empty(),
            b"deep_leaf",
            Some(DeleteOptions {
                allow_deleting_non_empty_trees: true,
                deleting_non_empty_trees_returns_error: false,
                base_root_storage_is_free: true,
                validate_tree_at_path_exists: true,
                backwards_references: BackwardsReferences::Check,
            }),
            Some(&transaction),
            version,
        )
        .unwrap()
        .unwrap();

        // Outside of deletion area:
        assert!(matches!(
            db.get(
                &[TEST_LEAF, b"innertree"],
                b"ref",
                Some(&transaction),
                version
            )
            .unwrap(),
            Err(Error::PathKeyNotFound(_))
        ));

        // Inside:
        assert!(matches!(
            db.get(
                &[b"deep_leaf".as_ref(), b"deep_node_1", b"deeper_1"],
                b"ref3",
                Some(&transaction),
                version
            )
            .unwrap(),
            Err(Error::PathParentLayerNotFound(_))
        ));

        // Commit and re-check against persisted state: the cascade must
        // survive the transaction boundary, the whole graph must verify,
        // and proofs over surviving data must check out against the new
        // root hash.
        db.finalize(&transaction, version)
            .unwrap()
            .expect("the finalize");
        db.commit_transaction(transaction).unwrap().unwrap();

        assert!(matches!(
            db.get(&[TEST_LEAF, b"innertree"], b"ref", None, version)
                .unwrap(),
            Err(Error::PathKeyNotFound(_))
        ));
        assert!(db
            .verify_grovedb(None, true, true, version)
            .unwrap()
            .is_empty());

        let mut query = crate::Query::new();
        query.insert_all();
        let path_query =
            crate::PathQuery::new_unsized(vec![TEST_LEAF.to_vec(), b"innertree".to_vec()], query);
        let proof = db
            .prove_query(&path_query, None, version)
            .unwrap()
            .expect("should prove after cascade deletion");
        let (proved_root, results) = crate::GroveDb::verify_query(&proof, &path_query, version)
            .expect("proof should verify");
        assert_eq!(
            proved_root,
            db.root_hash(None, version).unwrap().unwrap(),
            "proved root must match the committed root"
        );
        // innertree originally held key1..key3 plus the now-cascaded `ref`.
        assert_eq!(results.len(), 3);
    }
}
