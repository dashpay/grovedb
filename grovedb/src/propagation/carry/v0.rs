//! The walk of a grove version whose writes carry to the root of the grove.

use std::collections::HashMap;

use grovedb_costs::{
    cost_return_on_error, cost_return_on_error_no_add, CostResult, CostsExt, OperationCost,
};
use grovedb_merk::{element::costs::ElementCostExtensions, Merk};
use grovedb_path::SubtreePath;
use grovedb_version::version::GroveVersion;

use crate::{Element, Engine, Error, GroveDb, Hash, Transaction};

impl<E: Engine> GroveDb<E> {
    /// Carries the Merk at `path` into the element that hosts it, and each
    /// Merk above it into its own host, up to the root of the grove.
    /// `changed_indexed_entry` refreshes a single rewritten entry's
    /// canonical row when the walk reaches the indexed primary holding it.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn propagate_changes_inner_v0<'a, 'db: 'a, 'b, B: AsRef<[u8]>>(
        &'db self,
        mut merk_cache: HashMap<SubtreePath<'b, B>, Merk<E::Subtree<'a>>>,
        path: SubtreePath<'b, B>,
        initial_deferred_secondary: Option<(Hash, Option<Vec<u8>>)>,
        initial_deferred_axes: Option<Vec<(u8, Hash, Option<Vec<u8>>)>>,
        changed_indexed_entry: Option<(
            &[u8],
            Option<crate::operations::indexed_tree::IndexedEntryState>,
        )>,
        transaction: &'a Transaction<'db, E>,
        batch: &'a E::Batch,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        use grovedb_merk::element::{
            get::ElementFetchFromStorageExtensions, insert::ElementInsertToStorageExtensions,
            reconstruct::ElementReconstructExtensions,
        };

        use crate::operations::indexed_tree::mirror_indexed_axis_to_secondary;

        let mut cost = OperationCost::default();

        let mut child_tree = cost_return_on_error_no_add!(
            cost,
            merk_cache
                .remove(&path)
                .ok_or(Error::CorruptedCodeExecution(
                    "Merk Cache should always contain the last path",
                ))
        );

        // NOTE: generic leaf mutations against an indexed-tree primary are
        // rejected by the callers that perform them
        // (`reject_generic_write_into_indexed_primary`, called from the
        // generic insert/delete paths), NOT here. This function is shared
        // with callers whose mutation provably cannot change a child's
        // ordering value — the typed non-Merk append APIs (`mmr_tree_append`,
        // `commitment_tree_insert`, `bulk_append`, `dense_tree_insert`, whose
        // element count is a constant `1` on both sides of the append, matching
        // `GroveOp::can_mutate_child_count == false` on the batch path) and the
        // dedicated indexed-tree APIs, which mirror the secondary themselves.
        // Guarding here rejected all of those too.

        let mut current_path = path.clone();

        // Carries the secondary's new (root_hash, root_key) when the
        // previous iteration's `parent_tree` was a CountIndexedTree
        // primary and its corresponding secondary needs to be folded into
        // the next iteration's CountIndexedTree element via the H1-A
        // three-input combine. Cleared once consumed.
        //
        // Initial value is supplied by callers like the dedicated
        // count-indexed insert/delete APIs which have already mirrored to
        // the secondary at the boundary (so propagate doesn't have to
        // re-open the secondary by stale root_key).
        let mut deferred_secondary: Option<(Hash, Option<Vec<u8>>)> = initial_deferred_secondary;

        // PCPSIT's element commits a digest over EVERY axis, so one slot is
        // not enough: the mirror stages each axis's post-write (root hash,
        // root key) here and the element rewrite one level up consumes them.
        // Re-reading the axes from the element instead would open each
        // secondary by its stale pre-mirror root key and rebuild a digest
        // over the old state.
        let mut deferred_axes: Option<Vec<(u8, Hash, Option<Vec<u8>>)>> = initial_deferred_axes;

        // A typed in-place rewrite lands on an entry the walk below will
        // never look at: the mutation happened at the START path, not at a
        // level the walk climbs through. Refresh that one row here, before
        // the climb, and seed the same deferred state the walk uses so the
        // indexed element one level up is rebuilt over the NEW secondary
        // roots rather than re-read from stale root keys.
        if let Some((changed_key, old_state)) = changed_indexed_entry
            && child_tree.tree_type.is_indexed_primary()
        {
            let (container_path, indexed_key) = cost_return_on_error_no_add!(
                cost,
                current_path
                    .derive_parent()
                    .ok_or(Error::CorruptedCodeExecution(
                        "an indexed primary requires a parent holding its indexed element",
                    ))
            );
            let indexed_element = {
                let container = cost_return_on_error!(
                    &mut cost,
                    self.open_transactional_merk_at_path(
                        container_path,
                        transaction,
                        Some(batch),
                        grove_version,
                    )
                );
                cost_return_on_error!(
                    &mut cost,
                    Element::get(&container, indexed_key, true, grove_version)
                        .map_err(Error::MerkError)
                )
            };

            // Post-rewrite state, read from the primary the caller already
            // updated. `None` means the rewrite removed the entry.
            let new_state = {
                let maybe = cost_return_on_error!(
                    &mut cost,
                    Element::get_optional(&child_tree, changed_key, true, grove_version)
                        .map_err(Error::MerkError)
                );
                match maybe {
                    None => None,
                    Some(element) => {
                        let value_hash = cost_return_on_error!(
                            &mut cost,
                            child_tree
                                .get_value_hash(
                                    changed_key,
                                    true,
                                    Some(&Element::value_defined_cost_for_serialized_value),
                                    grove_version,
                                )
                                .map_err(Error::MerkError)
                        );
                        let (count, sum) = crate::operations::indexed_tree::entry_count_and_sum(
                            &element,
                            crate::operations::indexed_tree::is_wide_indexed_primary(
                                child_tree.tree_type,
                            ),
                        );
                        // Present-but-unreachable is corruption, not
                        // absence: collapsing them would delete a live row.
                        let value_hash = cost_return_on_error_no_add!(
                            cost,
                            value_hash.ok_or(Error::CorruptedCodeExecution(
                                "a rewritten indexed entry exists but its node is unreachable \
                                 from the committed root",
                            ))
                        );
                        Some(crate::operations::indexed_tree::IndexedEntryState {
                            count,
                            sum,
                            value_hash,
                        })
                    }
                }
            };

            let axes: Vec<(u8, Option<Vec<u8>>)> = match indexed_element.underlying() {
                Element::ProvableCountIndexedTree(_, secondary, ..) => vec![(
                    grovedb_element::indexed::IndexAxis::Count.tag(),
                    secondary.clone(),
                )],
                Element::ProvableSumIndexedTree(_, secondary, ..) => vec![(
                    grovedb_element::indexed::IndexAxis::Sum.tag(),
                    secondary.clone(),
                )],
                Element::ProvableBigSumIndexedTree(_, secondary, ..) => vec![(
                    grovedb_element::indexed::IndexAxis::BigSum.tag(),
                    secondary.clone(),
                )],
                Element::ProvableCountProvableSumIndexedTree(_, _, _, axes, _)
                | Element::ProvableCountProvableBigSumIndexedTree(_, _, _, axes, _) => axes.clone(),
                _ => {
                    return Err(Error::CorruptedData(
                        "an indexed primary is not held by an indexed-tree element".to_string(),
                    ))
                    .wrap_with_cost(cost);
                }
            };
            let is_multi_axis = matches!(
                indexed_element.underlying(),
                Element::ProvableCountProvableSumIndexedTree(..)
                    | Element::ProvableCountProvableBigSumIndexedTree(..)
            );

            let mut refreshed: Vec<(u8, Hash, Option<Vec<u8>>)> = Vec::with_capacity(axes.len());
            for (tag, secondary_root_key) in axes {
                let axis = cost_return_on_error_no_add!(
                    cost,
                    grovedb_element::indexed::IndexAxis::try_from_tag(tag).map_err(|e| {
                        Error::CorruptedData(format!(
                            "invalid axis tag on an indexed element during row refresh: {e}"
                        ))
                    })
                );
                let mut secondary = cost_return_on_error!(
                    &mut cost,
                    self.open_indexed_secondary_at_path(
                        current_path.clone(),
                        axis,
                        secondary_root_key,
                        transaction,
                        Some(batch),
                        grove_version,
                    )
                );
                // Full old → new transition, NOT an in-place refresh: a
                // caller-supplied element can carry different aggregates
                // (`replace_subtree_root` does), which moves the sort key.
                // Refreshing in place would strand the old row at the old
                // key.
                cost_return_on_error!(
                    &mut cost,
                    mirror_indexed_axis_to_secondary(
                        &mut secondary,
                        axis,
                        changed_key,
                        old_state,
                        new_state,
                        grove_version,
                    )
                );
                let (sec_hash, sec_key, _) = cost_return_on_error!(
                    &mut cost,
                    secondary
                        .root_hash_key_and_aggregate_data()
                        .map_err(Error::MerkError)
                );
                refreshed.push((tag, sec_hash, sec_key));
            }

            // Seed the slot this variant's element rebuild actually reads.
            // The two are not interchangeable, and seeding the wrong one
            // leaves state set for a later iteration with no indexed
            // element to apply it to.
            if is_multi_axis {
                deferred_axes = Some(refreshed);
            } else {
                deferred_secondary = refreshed.first().map(|(_, hash, key)| (*hash, key.clone()));
            }
        }

        while let Some((parent_path, parent_key)) = current_path.derive_parent() {
            let mut parent_tree: Merk<E::Subtree<'_>> = cost_return_on_error!(
                &mut cost,
                self.open_transactional_merk_at_path(
                    parent_path.clone(),
                    transaction,
                    Some(batch),
                    grove_version
                )
            );
            let (root_hash, root_key, aggregate_data) = cost_return_on_error!(
                &mut cost,
                child_tree
                    .root_hash_key_and_aggregate_data()
                    .map_err(Error::MerkError)
            );

            let parent_is_indexed_primary = parent_tree.tree_type.is_indexed_primary();

            // Snapshot the old state of the element at parent_key BEFORE we
            // mutate parent_tree. We need it later to compute the per-axis
            // delta for secondary mirroring. `count_and_sum` covers every
            // axis: Count orders on the count, Sum on the sum, and Avg on the
            // fixed-point ratio of the two. The value hash rides along
            // because a canonical secondary row binds the primary node's
            // commitment, so an unchanged `(count, sum)` no longer implies an
            // unchanged row — which is precisely the case this propagation
            // path hits, since it runs when a child subtree's root moved.
            let old_ordering_in_parent = if parent_is_indexed_primary {
                let old_element = cost_return_on_error!(
                    &mut cost,
                    Element::get(&parent_tree, parent_key, true, grove_version)
                        .map_err(Error::MerkError)
                );
                let old_value_hash = cost_return_on_error!(
                    &mut cost,
                    parent_tree
                        .get_value_hash(
                            parent_key,
                            true,
                            Some(&Element::value_defined_cost_for_serialized_value),
                            grove_version,
                        )
                        .map_err(Error::MerkError)
                );
                let (count, sum) = crate::operations::indexed_tree::entry_count_and_sum(
                    &old_element,
                    crate::operations::indexed_tree::is_wide_indexed_primary(parent_tree.tree_type),
                );
                // `Element::get` above already established the entry
                // exists, so a missing node hash is corruption. Treating it
                // as absence would skip the delete of a row that moved.
                let value_hash = cost_return_on_error_no_add!(
                    cost,
                    old_value_hash.ok_or(Error::CorruptedCodeExecution(
                        "an indexed primary entry exists but its node is unreachable from the \
                         committed root",
                    ))
                );
                Some(crate::operations::indexed_tree::IndexedEntryState {
                    count,
                    sum,
                    value_hash,
                })
            } else {
                None
            };

            // Whether the element at parent_key in parent_tree is a
            // CountIndexedTree element. True if either:
            //   - we have a `deferred_secondary` from the previous
            //     iteration (parent's child was a CountIndexedTree
            //     primary, so its parent-side element is the
            //     CountIndexedTree), OR
            //   - child_tree itself IS a CountIndexedTree primary, even
            //     without a `deferred_secondary` from below (this happens
            //     on the very first iteration after a direct write into
            //     the cidx primary that bypassed the dedicated insert
            //     API; we read the secondary state from disk).
            let child_is_indexed_primary = child_tree.tree_type.is_indexed_primary();
            if deferred_secondary.is_some() || deferred_axes.is_some() || child_is_indexed_primary {
                let cidx_element = cost_return_on_error!(
                    &mut cost,
                    Element::get(&parent_tree, parent_key, true, grove_version)
                        .map_err(Error::MerkError)
                );

                // PCPSIT commits an axes digest rather than a single
                // secondary root, and rebuilds through `reconstruct_with_axes`
                // (its `reconstruct_with_two_root_keys` arm is `None` by
                // design). Handle it on its own path; PCIT and PSIT share the
                // single-secondary shape below, differing only in which axis
                // their secondary lives on.
                let single_axis = match cidx_element.underlying() {
                    Element::ProvableCountIndexedTree(_, secondary, ..) => Some((
                        grovedb_element::indexed::IndexAxis::Count,
                        secondary.clone(),
                    )),
                    Element::ProvableSumIndexedTree(_, secondary, ..) => {
                        Some((grovedb_element::indexed::IndexAxis::Sum, secondary.clone()))
                    }
                    Element::ProvableBigSumIndexedTree(_, secondary, ..) => Some((
                        grovedb_element::indexed::IndexAxis::BigSum,
                        secondary.clone(),
                    )),
                    Element::ProvableCountProvableSumIndexedTree(..)
                    | Element::ProvableCountProvableBigSumIndexedTree(..) => None,
                    _ => {
                        return Err(Error::CorruptedData(
                            "expected an indexed-tree element when child_tree is an indexed \
                             primary"
                                .to_string(),
                        ))
                        .wrap_with_cost(cost);
                    }
                };

                let reconstructed = if let Some((axis, secondary_root_key_before)) = single_axis {
                    let (sec_hash, sec_key) = if let Some(s) = deferred_secondary.take() {
                        s
                    } else {
                        // Read secondary's current state from on-disk root.
                        let secondary_merk = cost_return_on_error!(
                            &mut cost,
                            self.open_indexed_secondary_at_path(
                                current_path.clone(),
                                axis,
                                secondary_root_key_before,
                                transaction,
                                Some(batch),
                                grove_version,
                            )
                        );
                        let (sh, sk, _) = cost_return_on_error!(
                            &mut cost,
                            secondary_merk
                                .root_hash_key_and_aggregate_data()
                                .map_err(Error::MerkError)
                        );
                        (sh, sk)
                    };
                    let rebuilt = cost_return_on_error_no_add!(
                        cost,
                        cidx_element
                            .reconstruct_with_two_root_keys(
                                root_key.clone(),
                                sec_key,
                                aggregate_data
                            )
                            .ok_or(Error::CorruptedCodeExecution(
                                "reconstruct_with_two_root_keys returned None for a \
                                 single-axis indexed element during propagation"
                            ))
                    );
                    (rebuilt, sec_hash)
                } else {
                    // PCPSIT: rebuild the axes digest over every configured
                    // axis, exactly as the dedicated insert path composes it.
                    // Prefer the post-mirror state staged below; only fall back
                    // to the element's stored root keys when this element was
                    // not itself just mirrored.
                    deferred_secondary.take();
                    let mut axis_roots: Vec<(u8, Option<Vec<u8>>)> = Vec::new();
                    let mut axis_hashes: Vec<(u8, Hash)> = Vec::new();

                    if let Some(staged) = deferred_axes.take() {
                        for (tag, sec_hash, sec_key) in staged {
                            axis_roots.push((tag, sec_key));
                            axis_hashes.push((tag, sec_hash));
                        }
                    } else {
                        let axes = match cidx_element.underlying() {
                            Element::ProvableCountProvableSumIndexedTree(_, _, _, axes, _)
                            | Element::ProvableCountProvableBigSumIndexedTree(_, _, _, axes, _) => {
                                axes.clone()
                            }
                            _ => unreachable!("single_axis is None only for PCPSIT"),
                        };
                        for (tag, secondary_root_key) in axes.iter() {
                            let axis = cost_return_on_error_no_add!(
                                cost,
                                grovedb_element::indexed::IndexAxis::try_from_tag(*tag).map_err(
                                    |e| {
                                        Error::CorruptedData(format!(
                                    "invalid axis tag on a PCPSIT element during propagation: {e}"
                                ))
                                    }
                                )
                            );
                            let secondary_merk = cost_return_on_error!(
                                &mut cost,
                                self.open_indexed_secondary_at_path(
                                    current_path.clone(),
                                    axis,
                                    secondary_root_key.clone(),
                                    transaction,
                                    Some(batch),
                                    grove_version,
                                )
                            );
                            let (sh, sk, _) = cost_return_on_error!(
                                &mut cost,
                                secondary_merk
                                    .root_hash_key_and_aggregate_data()
                                    .map_err(Error::MerkError)
                            );
                            axis_roots.push((*tag, sk));
                            axis_hashes.push((*tag, sh));
                        }
                    }
                    let digest =
                        grovedb_merk::tree::axes_digest(&axis_hashes).unwrap_add_cost(&mut cost);
                    let rebuilt = cost_return_on_error_no_add!(
                        cost,
                        cidx_element
                            .reconstruct_with_axes(root_key.clone(), aggregate_data, axis_roots)
                            .ok_or(Error::CorruptedCodeExecution(
                                "reconstruct_with_axes returned None for a PCPSIT element during \
                                 propagation"
                            ))
                    );
                    (rebuilt, digest)
                };
                let (reconstructed, sec_hash) = reconstructed;
                cost_return_on_error!(
                    &mut cost,
                    reconstructed
                        .insert_count_indexed_subtree(
                            &mut parent_tree,
                            parent_key,
                            root_hash,
                            sec_hash,
                            None,
                            grove_version,
                        )
                        .map_err(Error::MerkError)
                );
            } else {
                cost_return_on_error!(
                    &mut cost,
                    crate::update_tree_item_preserve_flag(
                        &mut parent_tree,
                        parent_key,
                        root_key,
                        root_hash,
                        aggregate_data,
                        grove_version,
                    )
                );
            }

            // If parent_tree IS a CountIndexedTree primary, mirror the
            // count delta into its secondary and stage the new secondary
            // state for the NEXT iteration (which will reach the element
            // that holds primary_root_key and secondary_root_key).
            if let Some(old_state) = old_ordering_in_parent {
                // Take the new ordering values from the element we just wrote,
                // NOT from `aggregate_data`. The batch path reads both sides
                // of the delta from the element
                // (`batch::indexed_tree::capture_indexed_pre_state` /
                // `apply_indexed_secondary_mirror_post_apply`), and the two
                // differ for children that carry no count aggregate — a plain
                // `Tree` or `SumTree` child defaults to 1 via the element, but
                // `AggregateData::as_count_u64` reports 0. Deriving it from
                // the aggregate here made `db.insert` and `apply_batch` place
                // the same child in different secondary buckets, committing
                // different root hashes for byte-identical writes.
                let new_element_in_parent = cost_return_on_error!(
                    &mut cost,
                    Element::get(&parent_tree, parent_key, true, grove_version)
                        .map_err(Error::MerkError)
                );
                let (new_count, new_sum) = crate::operations::indexed_tree::entry_count_and_sum(
                    &new_element_in_parent,
                    crate::operations::indexed_tree::is_wide_indexed_primary(parent_tree.tree_type),
                );
                // Read the POST-write commitment: this is the hash the
                // canonical row must bind, and it is exactly what moved when
                // the child subtree's root changed.
                let new_value_hash = cost_return_on_error!(
                    &mut cost,
                    parent_tree
                        .get_value_hash(
                            parent_key,
                            true,
                            Some(&Element::value_defined_cost_for_serialized_value),
                            grove_version,
                        )
                        .map_err(Error::MerkError)
                );
                let new_state = cost_return_on_error_no_add!(
                    cost,
                    new_value_hash
                        .map(|value_hash| {
                            crate::operations::indexed_tree::IndexedEntryState {
                                count: new_count,
                                sum: new_sum,
                                value_hash,
                            }
                        })
                        .ok_or(Error::CorruptedCodeExecution(
                            "indexed primary entry has element bytes but no node value hash \
                             immediately after being written during propagation",
                        ))
                );

                // The indexed element carrying the secondary root key(s) lives
                // one level up, at grandparent[indexed_key].
                let (grandparent_path, indexed_key) = match parent_path.derive_parent() {
                    Some(p) => p,
                    None => {
                        return Err(Error::CorruptedCodeExecution(
                            "an indexed primary requires a grandparent holding its indexed \
                             element",
                        ))
                        .wrap_with_cost(cost);
                    }
                };
                let grandparent_merk = cost_return_on_error!(
                    &mut cost,
                    self.open_transactional_merk_at_path(
                        grandparent_path,
                        transaction,
                        Some(batch),
                        grove_version,
                    )
                );
                let indexed_element = cost_return_on_error!(
                    &mut cost,
                    Element::get(&grandparent_merk, indexed_key, true, grove_version)
                        .map_err(Error::MerkError)
                );

                // Mirror the delta into EVERY axis the variant configures:
                // PCIT indexes on count, PSIT on sum, and PCPSIT on whichever
                // of count / sum / avg its canonical axes list names.
                let axes: Vec<(u8, Option<Vec<u8>>)> = match indexed_element.underlying() {
                    Element::ProvableCountIndexedTree(_, secondary, ..) => {
                        vec![(
                            grovedb_element::indexed::IndexAxis::Count.tag(),
                            secondary.clone(),
                        )]
                    }
                    Element::ProvableSumIndexedTree(_, secondary, ..) => {
                        vec![(
                            grovedb_element::indexed::IndexAxis::Sum.tag(),
                            secondary.clone(),
                        )]
                    }
                    Element::ProvableBigSumIndexedTree(_, secondary, ..) => {
                        vec![(
                            grovedb_element::indexed::IndexAxis::BigSum.tag(),
                            secondary.clone(),
                        )]
                    }
                    Element::ProvableCountProvableSumIndexedTree(_, _, _, axes, _)
                    | Element::ProvableCountProvableBigSumIndexedTree(_, _, _, axes, _) => {
                        axes.clone()
                    }
                    _ => {
                        return Err(Error::CorruptedData(
                            "expected an indexed-tree element in grandparent during cascading \
                             aggregation"
                                .to_string(),
                        ))
                        .wrap_with_cost(cost);
                    }
                };
                let single_axis = axes.len() == 1
                    && !matches!(
                        indexed_element.underlying(),
                        Element::ProvableCountProvableSumIndexedTree(..)
                            | Element::ProvableCountProvableBigSumIndexedTree(..)
                    );

                let mut last_axis_state: Option<(Hash, Option<Vec<u8>>)> = None;
                let mut staged_axes: Vec<(u8, Hash, Option<Vec<u8>>)> = Vec::new();
                for (tag, secondary_root_key_before) in axes {
                    let axis = cost_return_on_error_no_add!(
                        cost,
                        grovedb_element::indexed::IndexAxis::try_from_tag(tag).map_err(|e| {
                            Error::CorruptedData(format!(
                                "invalid axis tag on an indexed element during propagation: {e}"
                            ))
                        })
                    );
                    let mut secondary_merk = cost_return_on_error!(
                        &mut cost,
                        self.open_indexed_secondary_at_path(
                            parent_path.clone(),
                            axis,
                            secondary_root_key_before,
                            transaction,
                            Some(batch),
                            grove_version,
                        )
                    );

                    cost_return_on_error!(
                        &mut cost,
                        mirror_indexed_axis_to_secondary(
                            &mut secondary_merk,
                            axis,
                            parent_key,
                            Some(old_state),
                            Some(new_state),
                            grove_version,
                        )
                    );

                    let (sec_hash, sec_key, _) = cost_return_on_error!(
                        &mut cost,
                        secondary_merk
                            .root_hash_key_and_aggregate_data()
                            .map_err(Error::MerkError)
                    );
                    last_axis_state = Some((sec_hash, sec_key.clone()));
                    staged_axes.push((tag, sec_hash, sec_key));
                }

                if single_axis {
                    deferred_secondary = last_axis_state;
                    deferred_axes = None;
                } else {
                    deferred_secondary = None;
                    deferred_axes = Some(staged_axes);
                }
            }

            child_tree = parent_tree;
            current_path = parent_path;
        }

        if deferred_secondary.is_some() {
            return Err(Error::CorruptedCodeExecution(
                "deferred secondary state was set but never consumed (loop reached the root \
                 before updating the CountIndexedTree element above its primary)",
            ))
            .wrap_with_cost(cost);
        }
        // The multi-axis half of the same invariant. `deferred_secondary`
        // and `deferred_axes` are set mutually exclusively — single-axis
        // (PCIT/PSIT) sets the former, PCPSIT the latter — so checking
        // only one leaves the identical corruption undetected for the
        // other. Kept as a separate check with its own message so a
        // report says WHICH half was stranded.
        if deferred_axes.is_some() {
            return Err(Error::CorruptedCodeExecution(
                "deferred per-axis secondary state was set but never consumed (loop reached \
                 the root before updating the PCPSIT element above its primary)",
            ))
            .wrap_with_cost(cost);
        }

        Ok(()).wrap_with_cost(cost)
    }
}
