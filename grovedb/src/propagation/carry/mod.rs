//! The walk that carries a Merk an operation changed into the elements
//! above it. There is one function for each way of carrying, and the rules
//! of the grove version say which is made
//! (`PropagationCostModel::carrier`): the write carries to the root of the
//! grove itself ([`v0`]), or it stops at a stop point and a finalize
//! carries from there ([`v1`]).

mod v0;
mod v1;

use std::collections::HashMap;

use grovedb_costs::{CostResult, CostsExt, OperationCost};
use grovedb_merk::{cost_model::Carrier, Merk};
use grovedb_path::SubtreePath;
use grovedb_version::version::GroveVersion;

use crate::{
    operations::indexed_tree::IndexedEntryState, propagation, Engine, Error, GroveDb, Hash,
    Transaction,
};

impl<E: Engine> GroveDb<E> {
    /// The one propagation walk. `changed_indexed_entry` refreshes a single
    /// rewritten entry's canonical row when the walk reaches the indexed
    /// primary holding it — see
    /// [`Self::propagate_changes_with_transaction_refreshing_indexed_row`].
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn propagate_changes_inner<'a, 'db: 'a, 'b, B: AsRef<[u8]>>(
        &'db self,
        merk_cache: HashMap<SubtreePath<'b, B>, Merk<E::Subtree<'a>>>,
        path: SubtreePath<'b, B>,
        initial_deferred_secondary: Option<(Hash, Option<Vec<u8>>)>,
        initial_deferred_axes: Option<Vec<(u8, Hash, Option<Vec<u8>>)>>,
        changed_indexed_entry: Option<(&[u8], Option<IndexedEntryState>)>,
        transaction: &'a Transaction<'db, E>,
        batch: &'a E::Batch,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        let carrier = match propagation::rules(grove_version) {
            Ok(rules) => rules.carrier(),
            Err(error) => return Err(error).wrap_with_cost(OperationCost::default()),
        };
        match carrier {
            Carrier::Write => self.propagate_changes_inner_v0(
                merk_cache,
                path,
                initial_deferred_secondary,
                initial_deferred_axes,
                changed_indexed_entry,
                transaction,
                batch,
                grove_version,
            ),
            Carrier::Finalize => self.propagate_changes_inner_v1(
                merk_cache,
                path,
                initial_deferred_secondary,
                initial_deferred_axes,
                changed_indexed_entry,
                transaction,
                batch,
                grove_version,
            ),
        }
    }
}
