//! Automatic deletion with cached old-value observation on GROVE_V4.

use crate::engine::node_store_error;
use crate::engine::EngineBatch;
use crate::operations::indexed_tree::reject_generic_write_into_indexed_primary;
use crate::BackwardsReferences;
use grovedb_costs::{
    cost_return_on_error, cost_return_on_error_no_add, storage_cost::removal::StorageRemovedBytes,
    CostResult, CostsExt,
};
use grovedb_merk::store::{NodeChangeSet, NodeStore};
use grovedb_merk::{
    element::{costs::ElementCostExtensions, delete::ElementDeleteFromStorageExtensions},
    Error as MerkError,
};
use grovedb_path::{SubtreePath, SubtreePathBuilder};
use grovedb_version::version::GroveVersion;

use super::{DeleteOptions, Deleted};
use crate::{
    bidirectional_references,
    merk_cache::MerkCache,
    propagation,
    util::visitor::{GroveVisitor, Visit, WalkResult},
    Element, Engine, Error, GroveDb, Transaction,
};

impl<E: Engine> GroveDb<E> {
    /// Automatic V4 delete dispatcher.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn delete_internal_on_transaction_v2<'db, B: AsRef<[u8]>>(
        &'db self,
        path: SubtreePath<B>,
        key: &[u8],
        options: &DeleteOptions,
        transaction: &Transaction<'db, E>,
        sectioned_removal: &mut impl FnMut(
            &Vec<u8>,
            u32,
            u32,
        ) -> Result<
            (StorageRemovedBytes, StorageRemovedBytes),
            MerkError,
        >,
        batch: &E::Batch,
        grove_version: &GroveVersion,
    ) -> CostResult<Deleted, Error> {
        self.delete_with_backward_references_v2(
            path,
            key,
            options,
            transaction,
            sectioned_removal,
            batch,
            grove_version,
        )
    }

    /// The `MerkCache`-based delete flow with backward-references cascade.
    #[allow(clippy::too_many_arguments)]
    fn delete_with_backward_references_v2<'db, B: AsRef<[u8]>>(
        &'db self,
        path: SubtreePath<B>,
        key: &[u8],
        options: &DeleteOptions,
        transaction: &Transaction<'db, E>,
        sectioned_removal: &mut impl FnMut(
            &Vec<u8>,
            u32,
            u32,
        ) -> Result<
            (StorageRemovedBytes, StorageRemovedBytes),
            MerkError,
        >,
        batch: &E::Batch,
        grove_version: &GroveVersion,
    ) -> CostResult<Deleted, Error> {
        let mut cost = Default::default();

        let merk = cost_return_on_error!(
            &mut cost,
            self.open_transactional_merk_at_path(
                path.clone(),
                transaction,
                Some(batch),
                grove_version
            )
        );
        let subtree_to_delete_from_type = merk.tree_type;
        cost_return_on_error_no_add!(
            cost,
            reject_generic_write_into_indexed_primary(merk.tree_type, "delete")
        );
        let mut observed = None;
        cost_return_on_error!(
            &mut cost,
            merk.observe_old_value(
                key,
                Some(&Element::value_defined_cost_for_serialized_value),
                &mut |_, bytes| {
                    observed = Some(Element::deserialize(bytes, grove_version));
                },
                grove_version,
            )
            .map_err(Error::MerkError)
        );
        let element =
            cost_return_on_error_no_add!(cost, observed.transpose().map_err(Error::from)
            .and_then(|value| value.ok_or_else(|| Error::PathKeyNotFound(hex::encode(key)))));
        // The displaced value is in hand, so a `DontCheck` claim costs
        // nothing to check and fails closed.
        if !options.backwards_references.should_check() && element.supports_backward_references() {
            return Err(Error::NotSupported(
                "delete declared BackwardsReferences::DontCheck but the stored value takes part in \
                 backward references"
                    .to_owned(),
            ))
            .wrap_with_cost(cost);
        }
        // A populated subtree is scanned for participants to maintain only
        // when the caller says there may be some; a `DontCheck` removal
        // takes the ordinary route, whose cleanup walk checks the claim on
        // the elements it decodes anyway. Whether the subtree is populated
        // is asked of its boundary while its host is behind.
        let descendants_need_maintenance = if options.backwards_references.should_check()
            && element.is_any_tree()
            && !element.uses_non_merk_data_storage()
            && cost_return_on_error_no_add!(
                cost,
                propagation::operations::hosted_merk_has_a_node(
                    &self.db,
                    &path.derive_owned_with_child(key).to_vec(),
                    &element,
                    transaction,
                    grove_version,
                )
            ) {
            !cost_return_on_error!(
                &mut cost,
                self.backward_reference_participants(
                    path.derive_owned_with_child(key).to_vec().as_slice(),
                    transaction,
                    grove_version,
                )
            )
            .is_empty()
        } else {
            false
        };
        if !element.supports_backward_references() && !descendants_need_maintenance {
            return self
                .delete_prepared_ordinary_v1(
                    element,
                    merk,
                    path,
                    key,
                    options,
                    transaction,
                    sectioned_removal,
                    batch,
                    grove_version,
                )
                .add_cost(cost);
        }
        let cache = MerkCache::with_prepared_merk(
            self,
            transaction,
            grove_version,
            path.derive_owned(),
            merk,
            batch,
        );
        let mut subtree_to_delete_from =
            cost_return_on_error!(&mut cost, cache.get_merk(path.derive_owned()));

        if element.is_any_tree() {
            // A subtree deletion was requested.

            // The visitor-based sweep below iterates Merk elements; the
            // specialized data trees don't store their contents as Merk
            // elements, and clearing an indexed primary would strand its
            // secondary Merks. None of their contents can be targeted by
            // bidirectional references — delete them without the flag.
            if element.underlying().uses_non_merk_data_storage()
                || element.underlying().is_indexed_tree()
            {
                return Err(Error::NotSupported(
                    "specialized data trees and indexed trees cannot be deleted with \
                     automatic reference maintenance; remove specialized descendants first"
                        .to_owned(),
                ))
                .wrap_with_cost(cost);
            }

            let merk_to_delete_path = path.derive_owned_with_child(key);
            let mut merk_to_delete =
                cost_return_on_error!(&mut cost, cache.get_merk(merk_to_delete_path.clone()));
            let is_empty = cost_return_on_error!(
                &mut cost,
                merk_to_delete.read_merk(|m| m.is_empty_tree().map(Ok))
            );

            if !options.allow_deleting_non_empty_trees && !is_empty {
                return if options.deleting_non_empty_trees_returns_error {
                    Err(Error::DeletingNonEmptyTree(
                        "trying to do a delete operation for a non empty tree, but options not \
                         allowing this",
                    ))
                    .wrap_with_cost(cost)
                } else {
                    Ok(Deleted::Nothing).wrap_with_cost(cost)
                };
            }

            let deletion_batch = if !is_empty {
                // Perform recursive deletion of everything below the element
                // we're deleting. During traversal bidirectional references
                // are also cleaned up with all required procedures, altering
                // the cache state. The rest of the deletion is done outside
                // of the cache and is accumulated into a different batch
                // that is merged in afterwards.
                let visitor = GroveVisitor::new(
                    &self.db,
                    transaction,
                    DeletionVisitor::new(
                        &cache,
                        options.backwards_references,
                        true,
                        sectioned_removal,
                    ),
                    true,
                    grove_version,
                );

                let WalkResult {
                    batch: deletion_batch,
                    ..
                } = cost_return_on_error!(
                    &mut cost,
                    visitor.walk_from(merk_to_delete_path.clone())
                );

                Some(deletion_batch)
            } else {
                None
            };

            // The tree element deletion itself:
            cost_return_on_error!(
                &mut cost,
                subtree_to_delete_from.for_merk(|m| {
                    Element::delete_with_sectioned_removal_bytes(
                        m,
                        key,
                        Some(options.as_merk_options()),
                        true,
                        subtree_to_delete_from_type,
                        sectioned_removal,
                        grove_version,
                    )
                    .map_err(Error::MerkError)
                })
            );
            // And marking the subtree as deleted in the cache:
            cache.mark_deleted(merk_to_delete_path);

            // Processing the given batch:
            // 1. add deferred operations from the cache, such as reference and
            //    regular propagations, ensuring that the "root" of this
            //    deletion operation is removed beforehand,
            // 2. append the batch of recursive deletions. Since the previous
            //    operations (from the cache) have already removed all
            //    connections to this data, no special handling is needed —
            //    just cleanup.
            cost_return_on_error!(&mut cost, cache.finish_prepared());
            deletion_batch
                .into_iter()
                .for_each(|b| batch.merge_overwriting(b));
            Ok(Deleted::Host).wrap_with_cost(cost)
        } else {
            // A non-tree element deletion was requested. The removed element
            // must be loaded for possible references propagation:
            let old = cost_return_on_error!(
                &mut cost,
                subtree_to_delete_from.for_merk(|m| {
                    let mut inner_cost = Default::default();

                    cost_return_on_error!(
                        &mut inner_cost,
                        Element::delete_with_sectioned_removal_bytes(
                            m,
                            key,
                            Some(options.as_merk_options()),
                            false,
                            subtree_to_delete_from_type,
                            sectioned_removal,
                            grove_version,
                        )
                        .map_err(Error::MerkError)
                    );

                    Ok(Some(element)).wrap_with_cost(inner_cost)
                })
            );

            cost_return_on_error!(
                &mut cost,
                bidirectional_references::process_update_element_with_backward_references(
                    &cache,
                    subtree_to_delete_from,
                    path.derive_owned(),
                    key,
                    grovedb_merk::element::insert::Delta { new: None, old },
                    sectioned_removal,
                )
            );

            // Fill the provided batch with what we ended up with after
            // deletion using the cache:
            cost_return_on_error!(&mut cost, cache.finish_prepared());
            Ok(Deleted::Element).wrap_with_cost(cost)
        }
    }
}

/// We perform recursive deletions by traversing GroveDB.
/// For performance reasons the visitor uses raw iterators and doesn't build
/// Merks, and at first glance it doesn't play well with the caching we have
/// to use for bidirectional references. However, since we're in control of
/// when and how we do modifications inside of the deletion implementation,
/// we're good as long as we do nothing outside of the cache, then finalize
/// it, and only then merge with the final deletion batches.
struct DeletionVisitor<'c, 'db, 'tx: 'db, 'b, 's, B: AsRef<[u8]>, E: Engine> {
    backwards_references: BackwardsReferences,
    allow_deleting_subtrees: bool,
    cache: &'c MerkCache<'db, 'tx, 'b, B, E>,
    /// The caller's removal-accounting policy, applied to every referrer a
    /// cascade deletes on the way.
    sectioned_removal: bidirectional_references::SectionedRemovalFn<'s>,
}

impl<'c, 'db, 'tx: 'db, 'b, 's, B: AsRef<[u8]>, E: Engine>
    DeletionVisitor<'c, 'db, 'tx, 'b, 's, B, E>
{
    fn new(
        cache: &'c MerkCache<'db, 'tx, 'b, B, E>,
        backwards_references: BackwardsReferences,
        allow_deleting_subtrees: bool,
        sectioned_removal: bidirectional_references::SectionedRemovalFn<'s>,
    ) -> Self {
        Self {
            backwards_references,
            allow_deleting_subtrees,
            cache,
            sectioned_removal,
        }
    }
}

impl<'b, B: AsRef<[u8]>, E: Engine> Visit<'b, B, E> for DeletionVisitor<'_, '_, '_, 'b, '_, B, E> {
    fn visit_merk(&mut self, _path: SubtreePathBuilder<'b, B>) -> CostResult<bool, Error> {
        Ok(false).wrap_with_cost(Default::default())
    }

    fn visit_element(
        &mut self,
        path: SubtreePathBuilder<'b, B>,
        key: &[u8],
        storage: &E::Subtree<'_>,
        element: Element,
    ) -> CostResult<bool, Error> {
        // The process involves two main tasks during traversal: cleaning up
        // elements and optionally propagating backward references, possibly
        // outside the deletion area. To achieve this efficiently within a
        // single traversal, we use both a cache and an internal batch for
        // traversal. These can then be merged in the correct order
        // afterwards.
        let mut cost = Default::default();

        // Step 1: Delete visited element; the deletion is deferred and stays
        // inside of the batch that will be returned after traversal:
        if element.is_any_tree() && !self.allow_deleting_subtrees {
            // If we're not allowing subtrees deletion, then quick way out
            // with a report.
            return Ok(true).wrap_with_cost(cost);
        } else {
            // The same fail-closed rule the directly selected element gets:
            // a specialized data tree's contents are not Merk elements (the
            // recursive sweep cannot even decode them), and clearing an
            // indexed primary here would strand its secondary namespaces.
            // Refuse the whole flagged deletion; the caller deletes those
            // subtrees without the flag first.
            if element.underlying().uses_non_merk_data_storage()
                || element.underlying().is_indexed_tree()
            {
                return Err(Error::NotSupported(
                    "a descendant specialized data tree or indexed tree blocks deletion with \
                     automatic reference maintenance; remove it separately first"
                        .to_owned(),
                ))
                .wrap_with_cost(cost);
            }
            let mut removal = NodeStore::change_set(storage);
            removal.delete_node(key, None);
            cost_return_on_error!(
                &mut cost,
                NodeStore::commit(storage, removal).map_err(node_store_error)
            );
        }

        // Step 2: perform backward references' deletion on top of cached
        // data:
        if self.backwards_references.should_check()
            && matches!(
                element,
                Element::ItemWithBackwardsReferences(..)
                    | Element::SumItemWithBackwardsReferences(..)
                    | Element::ItemWithSumItemWithBackwardsReferences(..)
                    | Element::BidirectionalReference(..)
            )
        {
            let cached_subtree =
                cost_return_on_error!(&mut cost, self.cache.get_merk(path.clone()));
            cost_return_on_error!(
                &mut cost,
                bidirectional_references::process_update_element_with_backward_references(
                    self.cache,
                    cached_subtree,
                    path,
                    key,
                    grovedb_merk::element::insert::Delta {
                        new: None,
                        old: Some(element)
                    },
                    &mut *self.sectioned_removal,
                )
            );
        }

        Ok(false).wrap_with_cost(cost)
    }
}
