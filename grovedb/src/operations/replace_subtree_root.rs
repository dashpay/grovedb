//! Caller-driven subtree-root replacement.
//!
//! Replaces a subtree leaf's child hash + element data inside its parent
//! Merk with caller-provided values, **without** re-reading the subtree to
//! compute the hash. This is the tail of every `*_insert` operation
//! (commitment_tree, mmr_tree, bulk_append_tree, dense_tree) factored out as
//! a single generic helper, intended for **snapshot-based bootstrap** only.
//!
//! # Safety contract
//!
//! The caller is responsible for ensuring `new_combined_root` actually
//! matches the subtree's underlying storage state. Intended pattern:
//!
//! 1. Load the subtree's records with [`GroveDb::load_subtree`], on any
//!    engine. (On the RocksDB engine alone they can also be ingested
//!    out-of-band, with `RocksDbStorage::ingest_subtree_sst`.)
//! 2. Compute the post-load combined root with
//!    [`GroveDb::subtree_root_as`], which reads the subtree as the typed
//!    tree of the element given (a Merk, or an append-only tree:
//!    CommitmentTree / Mmr / BulkAppend / Dense / PrivateDocumentStore).
//! 3. Call [`GroveDb::replace_subtree_root`] with the verified hash and a
//!    correctly-constructed [`Element`] (e.g. `Element::new_commitment_tree`).
//!
//! Mismatches between `new_combined_root` and what re-reading the subtree
//! would compute produce an inconsistent Merk tree (the parent's recorded
//! child hash diverges from actual subtree state). This method does NOT
//! detect such mismatches at runtime; misuse is silent corruption.
//!
//! Gated behind the `unsafe-dump-load` Cargo feature.

use std::collections::HashMap;

use grovedb_costs::{
    cost_return_on_error, cost_return_on_error_into, cost_return_on_error_no_add, CostResult,
    CostsExt, OperationCost,
};
use grovedb_merk::element::{
    get::ElementFetchFromStorageExtensions, insert::ElementInsertToStorageExtensions,
    tree_type::ElementTreeTypeExtensions,
};
use grovedb_path::SubtreePath;
use grovedb_version::version::GroveVersion;

use crate::{
    propagation,
    util::{subtree_path_with_key, TxRef},
    Element, Engine, Error, GroveDb, TransactionArg,
};

impl<E: Engine> GroveDb<E> {
    /// Replace the child hash + element data of a subtree leaf in its parent
    /// Merk with caller-provided values. See the
    /// [module-level docs](self) for the safety contract.
    pub fn replace_subtree_root<'db, 'b, B, P>(
        &'db self,
        path: P,
        key: &[u8],
        new_element: Element,
        new_combined_root: [u8; 32],
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error>
    where
        B: AsRef<[u8]> + 'b,
        P: Into<SubtreePath<'b, B>>,
    {
        let mut cost = OperationCost::default();

        // Cheap sanity check: must be a tree-shaped Element (Item / Reference
        // have no child hash slot). Caller still owns hash-vs-state
        // correctness.
        if new_element.tree_type().is_none() {
            return Err(Error::InvalidInput(
                "replace_subtree_root: element is not a tree variant",
            ))
            .wrap_with_cost(cost);
        }

        let path: SubtreePath<B> = path.into();
        if let Err(refused) = self.refuse_inside_a_callback(transaction, grove_version) {
            return Err(refused).wrap_with_cost(cost);
        }
        let tx = TxRef::new(&self.db, transaction);
        let batch = E::Batch::default();

        // The caller names what the element is to hold of a subtree that no
        // write changed since. A subtree that a write stopped at or under
        // is carried into its element by a finalize, which would write over
        // what the caller gives.
        cost_return_on_error_no_add!(
            cost,
            propagation::operations::refuse_while_marked(
                &self.db,
                &subtree_path_with_key(&path, key),
                "the replacement of the root of a subtree",
                tx.as_ref(),
                grove_version,
            )
        );

        let mut parent_merk = cost_return_on_error!(
            &mut cost,
            self.open_transactional_merk_at_path(
                path.clone(),
                tx.as_ref(),
                Some(&batch),
                grove_version,
            )
        );

        // If the parent is an indexed primary, snapshot this entry BEFORE
        // the rewrite. A canonical secondary row binds the entry's committed
        // value hash, which this replaces outright — and unlike the non-Merk
        // appends, `new_element` is caller-supplied, so its aggregates (and
        // therefore the row's sort key) can differ from what is there. The
        // old state is what lets the refresh move the row rather than strand
        // it at the old key.
        let old_element = cost_return_on_error!(
            &mut cost,
            Element::get(&parent_merk, key, true, grove_version).map_err(Error::MerkError)
        );
        let old_indexed_state = cost_return_on_error!(
            &mut cost,
            crate::capture_indexed_entry_state(&parent_merk, key, &old_element, grove_version)
        );

        cost_return_on_error_into!(
            &mut cost,
            new_element.insert_subtree(
                &mut parent_merk,
                key,
                new_combined_root,
                None,
                grove_version,
            )
        );

        let mut merk_cache = HashMap::new();
        merk_cache.insert(path.clone(), parent_merk);

        cost_return_on_error!(
            &mut cost,
            self.propagate_changes_with_transaction_refreshing_indexed_row(
                merk_cache,
                path,
                key,
                old_indexed_state,
                tx.as_ref(),
                &batch,
                grove_version,
            )
        );

        cost_return_on_error!(
            &mut cost,
            self.db.apply_batch(batch, tx.as_ref()).map_err(Into::into)
        );

        tx.commit_finalized(grove_version).add_cost(cost)
    }
}
