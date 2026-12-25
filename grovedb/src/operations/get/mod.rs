//! Get operations and costs

#[cfg(feature = "estimated_costs")]
mod average_case;

mod aggregate_per_key;
mod query;
mod run_path_query;
use crate::engine::node_store_error;
pub use query::QueryItemOrSumReturnType;
pub use run_path_query::{AxisAggregateValue, PathQueryRun};
#[cfg(feature = "estimated_costs")]
mod worst_case;

use std::{cell::OnceCell, collections::HashSet};

use grovedb_costs::{
    cost_return_on_error, cost_return_on_error_into, cost_return_on_error_no_add, CostResult,
    CostsExt, OperationCost,
};
use grovedb_merk::{
    element::{get::ElementFetchFromStorageExtensions, ElementExt},
    error::MerkErrorLazyExt,
    store::NodeStore,
    tree::combine_hash,
    CryptoHash,
};
use grovedb_path::SubtreePath;
use grovedb_version::{check_grovedb_v0_with_cost, version::GroveVersion};

use crate::bidirectional_references::BidirectionalReference;
use crate::{
    engine::{KeptReads, KeptView},
    reference_path::{path_from_reference_path_type, path_from_reference_qualified_path_type},
    util::{validate_path_segment_lengths, TxRef},
    Element, Engine, Error, GroveDb, Transaction, TransactionArg,
};

/// Limit of possible indirections
pub const MAX_REFERENCE_HOPS: usize = 10;

/// Where a loop over the rows of a query holds what the engine keeps for
/// its reads ([`Engine::kept_view`]): empty until the loop follows its
/// first reference, so that a loop which follows none asks the engine
/// nothing.
pub(crate) type KeptViewCell<'v> = OnceCell<Option<Box<dyn KeptView + 'v>>>;

/// The follower of the references of one loop over the rows of a query
/// ([`GroveDb::follower`]). The loop follows its rows in their order and
/// stops at the first that fails; each row is followed as
/// `GroveDb::follow_reference_with_max_hop` follows it, by the same rules
/// (`GroveDb::follow_chain`), with the same answer and the same cost.
pub(crate) struct Follower<'f, 'v, 'db, E: Engine> {
    grove: &'db GroveDb<E>,
    /// What the engine keeps for the loop's reads, asked for when the
    /// first reference is followed.
    view: &'f KeptViewCell<'v>,
    /// The reads of `view`, made when the first reference is followed.
    reads: Option<Box<dyn KeptReads + 'f>>,
    allow_cache: bool,
    transaction: &'v Transaction<'db, E>,
    grove_version: &'f GroveVersion,
}

impl<'v, 'db: 'v, E: Engine> Follower<'_, 'v, 'db, E> {
    /// `GroveDb::follow_reference_with_max_hop` from the qualified path
    /// `path`. With nothing kept by the engine it is that function.
    pub(crate) fn follow(
        &mut self,
        path: Vec<Vec<u8>>,
        max_hop: Option<u8>,
    ) -> CostResult<Element, Error> {
        let (grove, allow_cache, grove_version) =
            (self.grove, self.allow_cache, self.grove_version);
        let transaction = self.transaction;
        let view = (self.view).get_or_init(|| (grove.db).kept_view(transaction));
        let Some(view) = view.as_deref() else {
            return grove.follow_reference_with_max_hop(
                path.as_slice().into(),
                max_hop,
                allow_cache,
                Some(transaction),
                grove_version,
            );
        };
        let reads = (self.reads).get_or_insert_with(|| view.reads(grove_version));
        GroveDb::<E>::follow_chain(path, max_hop, HashSet::new(), |path, key| {
            grove.get_raw_of_kept_reads(
                reads.as_mut(),
                path,
                key,
                allow_cache,
                transaction,
                grove_version,
            )
        })
    }
}

impl GroveDb {
    /// Select the terminal representation bound by an existing reference.
    ///
    /// Pre-V4 direct writes hashed the unwrapped terminal, while batch writes
    /// and V4 direct writes hash its stored bytes. Both can coexist, even after
    /// an upgrade, so select the legacy form only when its combined hash matches
    /// the reference's actual commitment. Otherwise retain the stored form:
    /// callers still detect a stale reference if neither representation matches.
    /// This is a read-side compatibility step and must not be used for writes.
    pub(crate) fn reference_terminal_as_committed(
        terminal: Element,
        reference_element_hash: &CryptoHash,
        committed_value_hash: &CryptoHash,
        grove_version: &GroveVersion,
    ) -> CostResult<Element, Error> {
        let mut cost = OperationCost::default();
        if terminal.is_wrapped() {
            let legacy_terminal_hash = cost_return_on_error_into!(
                &mut cost,
                terminal.underlying().value_hash(grove_version)
            );
            let legacy_commitment = combine_hash(reference_element_hash, &legacy_terminal_hash)
                .unwrap_add_cost(&mut cost);
            if &legacy_commitment == committed_value_hash {
                return Ok(terminal.into_underlying()).wrap_with_cost(cost);
            }
        }
        Ok(terminal).wrap_with_cost(cost)
    }
}

impl<E: Engine> GroveDb<E> {
    /// Get an element from the backing store
    /// Merk Caching is on by default
    /// use get_caching_optional if no caching is desired
    pub fn get<'db, 'b, B, P>(
        &'db self,
        path: P,
        key: &[u8],
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<Element, Error>
    where
        B: AsRef<[u8]> + 'b,
        P: Into<SubtreePath<'b, B>>,
    {
        check_grovedb_v0_with_cost!("get", grove_version.grovedb_versions.operations.get.get);

        self.get_caching_optional(path.into(), key, true, transaction, grove_version)
    }

    /// Get an element from the backing store
    /// Merk Caching can be set
    pub fn get_caching_optional<'db, B: AsRef<[u8]>>(
        &'db self,
        path: SubtreePath<B>,
        key: &[u8],
        allow_cache: bool,
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<Element, Error> {
        check_grovedb_v0_with_cost!(
            "get_caching_optional",
            grove_version
                .grovedb_versions
                .operations
                .get
                .get_caching_optional
        );

        let tx = TxRef::for_read(&self.db, transaction);
        let transaction = Some(tx.as_ref());

        let mut cost = OperationCost::default();

        // Look through `NonCounted` so a wrapped reference still resolves.
        // The wrapper is transparent at the get/query layer.
        // `ReferenceWithSumItem` follows the same chain as `Reference` — the
        // carried sum is a parent-aggregation property, not a per-hop value.
        match cost_return_on_error!(
            &mut cost,
            self.get_raw_caching_optional(
                path.clone(),
                key,
                allow_cache,
                transaction,
                grove_version
            )
        )
        .into_underlying()
        {
            Element::Reference(reference_path, ..)
            | Element::ReferenceWithSumItem(reference_path, ..) => {
                let path_owned = cost_return_on_error_into!(
                    &mut cost,
                    path_from_reference_path_type(reference_path, &path.to_vec(), Some(key))
                        .wrap_with_cost(OperationCost::default())
                );
                self.follow_reference(
                    path_owned.as_slice().into(),
                    allow_cache,
                    transaction,
                    grove_version,
                )
                .add_cost(cost)
            }
            // A bidirectional reference's declared `max_hop` bounds the
            // whole resolution, exactly like the query surfaces (plain
            // references keep their historical global-budget behavior).
            Element::BidirectionalReference(
                BidirectionalReference {
                    forward_reference_path: reference_path,
                    max_hop,
                    ..
                },
                _,
            ) => {
                let path_owned = cost_return_on_error_into!(
                    &mut cost,
                    path_from_reference_path_type(reference_path, &path.to_vec(), Some(key))
                        .wrap_with_cost(OperationCost::default())
                );
                self.follow_reference_with_max_hop(
                    path_owned.as_slice().into(),
                    max_hop,
                    allow_cache,
                    transaction,
                    grove_version,
                )
                .add_cost(cost)
            }
            other => Ok(other.stripped_of_backward_references()).wrap_with_cost(cost),
        }
    }

    /// Return the Element that a reference points to, **for presentation**.
    /// If the reference points to another reference, keep following until
    /// base element is reached.
    ///
    /// The terminal is returned looked-through: a `NonCounted`-wrapped
    /// terminal comes back as its inner element, which is what `get` /
    /// query callers want. Anything that must reproduce the reference's
    /// *commitment* — the hash a reference node binds — must start with
    /// [`Self::follow_reference_as_stored`] instead. GROVE_V4 writes commit to
    /// the terminal's stored bytes, wrapper included. Readers of existing nodes
    /// must also account for legacy direct writes that hashed the inner value.
    pub fn follow_reference<'db, B: AsRef<[u8]>>(
        &'db self,
        path: SubtreePath<B>,
        allow_cache: bool,
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<Element, Error> {
        self.follow_reference_as_stored(path, allow_cache, transaction, grove_version)
            .map_ok(Element::into_underlying)
    }

    /// Return the terminal Element of a reference chain **exactly as it is
    /// stored**, i.e. commitment-preserving.
    ///
    /// Wrappers are looked through only to decide whether to keep hopping
    /// (a `NonCounted(Reference)` is followed like a bare `Reference`); the
    /// terminal itself is returned with its wrapper intact. This is the
    /// element whose serialized bytes hash to the merk-stored `value_hash`
    /// of the terminal node, so `terminal.value_hash()` is the value a
    /// reference node must combine into its own hash. The batch reference
    /// resolver (`process_reference` in `batch/mod.rs`) commits to the same
    /// representation — it either reads the terminal's stored value hash
    /// directly or hashes the outer element's bytes. Direct writes on GROVE_V4
    /// use that representation too. Proof generation and integrity checks
    /// additionally select the legacy unwrapped representation when it matches
    /// an existing reference's committed hash; the current read version does
    /// not identify which write path originally produced the node.
    ///
    /// Use [`Self::follow_reference`] when the caller only needs the value
    /// the reference denotes.
    pub fn follow_reference_as_stored<'db, B: AsRef<[u8]>>(
        &'db self,
        path: SubtreePath<B>,
        allow_cache: bool,
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<Element, Error> {
        self.follow_reference_as_stored_visiting(
            path,
            HashSet::new(),
            allow_cache,
            transaction,
            grove_version,
        )
    }

    /// [`Self::follow_reference_as_stored`] for a reference that is *being
    /// written* at `referrer_qualified_path` (its parent path plus its key):
    /// the chain is refused with [`Error::CyclicReference`] the moment it
    /// reaches the referrer's own position.
    ///
    /// Resolving from the target alone cannot see that case. The position
    /// being written still holds its previous element in storage, so a chain
    /// that runs back to it reads that stale element — an item, say — and
    /// looks acyclic, while the state about to be committed is the cycle
    /// `referrer -> ... -> referrer`, which every later read of any key on it
    /// fails on. The MerkCache follower (`reference_path::follow_reference`)
    /// and the batch resolver (`follow_reference_get_value_hash`) already
    /// account for the referrer's position; this is the direct-write
    /// equivalent.
    pub(crate) fn follow_reference_as_stored_for_write<'db, B: AsRef<[u8]>>(
        &'db self,
        referrer_qualified_path: Vec<Vec<u8>>,
        path: SubtreePath<B>,
        allow_cache: bool,
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<Element, Error> {
        self.follow_reference_as_stored_visiting(
            path,
            HashSet::from([referrer_qualified_path]),
            allow_cache,
            transaction,
            grove_version,
        )
    }

    /// The walk behind both `follow_reference_as_stored*` entry points.
    /// `visited` seeds the cycle check: the chain is refused as cyclic as
    /// soon as it reaches any qualified path already in the set.
    fn follow_reference_as_stored_visiting<'db, B: AsRef<[u8]>>(
        &'db self,
        path: SubtreePath<B>,
        visited: HashSet<Vec<Vec<u8>>>,
        allow_cache: bool,
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<Element, Error> {
        check_grovedb_v0_with_cost!(
            "follow_reference",
            grove_version
                .grovedb_versions
                .operations
                .get
                .follow_reference
        );

        self.follow_reference_with_max_hop_visiting(
            path,
            None,
            visited,
            allow_cache,
            transaction,
            grove_version,
        )
    }

    /// [`Self::follow_reference`] with the FIRST edge's declared `max_hop`
    /// applied on top of the global budget. Mid-chain bidirectional edges
    /// additionally cap the remaining budget with their own declarations, so
    /// a chain never resolves through more hops than any of its
    /// bidirectional members allow.
    pub(crate) fn follow_reference_with_max_hop<'db, B: AsRef<[u8]>>(
        &'db self,
        path: SubtreePath<B>,
        max_hop: Option<u8>,
        allow_cache: bool,
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<Element, Error> {
        self.follow_reference_with_max_hop_visiting(
            path,
            max_hop,
            HashSet::new(),
            allow_cache,
            transaction,
            grove_version,
        )
    }

    /// The single walk behind every `follow_reference*` entry point:
    /// `max_hop` is the first edge's declared budget (bidirectional edges
    /// met along the way cap the remainder with their own), and `visited`
    /// seeds the cycle check so a chain is refused as cyclic as soon as it
    /// reaches any qualified path already in the set (a reference being
    /// written seeds its own position; see
    /// [`Self::follow_reference_as_stored_for_write`]).
    fn follow_reference_with_max_hop_visiting<'db, B: AsRef<[u8]>>(
        &'db self,
        path: SubtreePath<B>,
        max_hop: Option<u8>,
        visited: HashSet<Vec<Vec<u8>>>,
        allow_cache: bool,
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<Element, Error> {
        let tx = TxRef::for_read(&self.db, transaction);
        let transaction = Some(tx.as_ref());

        // TODO, still have to do because of references handling
        Self::follow_chain(path.to_vec(), max_hop, visited, |path, key| {
            self.get_raw_caching_optional(path.into(), key, allow_cache, transaction, grove_version)
        })
    }

    /// The walk of [`Self::follow_reference_with_max_hop_visiting`] from
    /// the qualified path `current_path`, over `fetch`: the read of the
    /// element under a key of the subtree at a path, as
    /// [`Self::get_raw_caching_optional`] answers it. The rules of a
    /// chain are here and nowhere else: the budget of hops with the cap
    /// of each bidirectional edge, the paths visited, the errors of a
    /// broken chain, and the end of the chain in its logical form.
    pub(crate) fn follow_chain(
        mut current_path: Vec<Vec<u8>>,
        max_hop: Option<u8>,
        mut visited: HashSet<Vec<Vec<u8>>>,
        mut fetch: impl FnMut(&[Vec<u8>], &[u8]) -> CostResult<Element, Error>,
    ) -> CostResult<Element, Error> {
        let mut cost = OperationCost::default();

        let mut hops_left = max_hop
            .map(|m| m as usize)
            .unwrap_or(MAX_REFERENCE_HOPS)
            .min(MAX_REFERENCE_HOPS);
        let mut current_element;

        while hops_left > 0 {
            if visited.contains(&current_path) {
                return Err(Error::CyclicReference).wrap_with_cost(cost);
            }
            if let Some((key, path_slice)) = current_path.split_last() {
                current_element = cost_return_on_error!(
                    &mut cost,
                    fetch(path_slice, key).map_err(|e| match e {
                        Error::PathParentLayerNotFound(p) => {
                            Error::CorruptedReferencePathParentLayerNotFound(p)
                        }
                        Error::PathKeyNotFound(p) => {
                            Error::CorruptedReferencePathKeyNotFound(p)
                        }
                        Error::PathNotFound(p) => {
                            Error::CorruptedReferencePathNotFound(p)
                        }
                        _ => e,
                    })
                )
            } else {
                return Err(Error::CorruptedPath("empty path".to_string())).wrap_with_cost(cost);
            }
            // Look through `NonCounted` so a chain that hops via a wrapped
            // reference is followed instead of being returned as a value.
            // `ReferenceWithSumItem` is also followed — the carried sum is
            // irrelevant to chain destination. The terminal is handed back
            // with its wrapper intact (it is the stored element); only its
            // referrer list is stripped, see below.
            //
            // A bidirectional edge additionally carries a per-edge budget:
            // this edge's declaration caps however much of the global
            // budget remains. The fetch of THIS node is already paid for
            // (the decrement below), and the edge's budget counts hops from
            // here on — so cap at `edge_budget + 1`, leaving exactly
            // `edge_budget` further fetches. An edge declaring `max_hop: 1`
            // may reach its direct target but no reference beyond it.
            let next_hop = match current_element.underlying() {
                Element::Reference(reference_path, ..)
                | Element::ReferenceWithSumItem(reference_path, ..) => {
                    Some((reference_path.clone(), None))
                }
                Element::BidirectionalReference(reference, _) => {
                    Some((reference.forward_reference_path.clone(), reference.max_hop))
                }
                _ => None,
            };
            match next_hop {
                Some((reference_path, edge_budget)) => {
                    if let Some(edge_budget) = edge_budget {
                        hops_left = hops_left.min(edge_budget as usize + 1);
                    }
                    let next_path = cost_return_on_error_into!(
                        &mut cost,
                        path_from_reference_qualified_path_type(reference_path, &current_path)
                            .wrap_with_cost(OperationCost::default())
                    );
                    // The path that was just read is visited once the
                    // chain goes on from it: the end of a chain is checked
                    // against no later path.
                    visited.insert(std::mem::replace(&mut current_path, next_path));
                }
                None => {
                    // The referrer list is internal bookkeeping; reads return
                    // the logical (stripped) form, matching what proofs carry
                    // and what forward references commit to. For every other
                    // element this is the stored element unchanged.
                    if let Some(referrers) = current_element.backward_references_mut() {
                        referrers.clear();
                    }
                    return Ok(current_element).wrap_with_cost(cost);
                }
            }
            hops_left -= 1;
        }
        Err(Error::ReferenceLimit).wrap_with_cost(cost)
    }

    /// Get Element at specified path and key
    /// If element is a reference return as is, don't follow
    pub fn get_raw<'db, B: AsRef<[u8]>>(
        &'db self,
        path: SubtreePath<B>,
        key: &[u8],
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<Element, Error> {
        check_grovedb_v0_with_cost!(
            "get_raw",
            grove_version.grovedb_versions.operations.get.get_raw
        );

        self.get_raw_caching_optional(path, key, true, transaction, grove_version)
    }

    /// Get tree item without following references
    pub fn get_raw_caching_optional<'db, B: AsRef<[u8]>>(
        &'db self,
        path: SubtreePath<B>,
        key: &[u8],
        allow_cache: bool,
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<Element, Error> {
        check_grovedb_v0_with_cost!(
            "get_raw_caching_optional",
            grove_version
                .grovedb_versions
                .operations
                .get
                .get_raw_caching_optional
        );

        let tx = TxRef::for_read(&self.db, transaction);

        self.get_raw_on_transaction_caching_optional(
            path,
            key,
            allow_cache,
            tx.as_ref(),
            grove_version,
        )
        .map_ok(|element| element.stripped_of_backward_references())
    }

    /// Get Element at specified path and key
    /// If element is a reference return as is, don't follow
    /// Return None if element is not found
    pub fn get_raw_optional<'db, B: AsRef<[u8]>>(
        &'db self,
        path: SubtreePath<B>,
        key: &[u8],
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<Option<Element>, Error> {
        check_grovedb_v0_with_cost!(
            "get_raw_optional",
            grove_version
                .grovedb_versions
                .operations
                .get
                .get_raw_optional
        );

        self.get_raw_optional_caching_optional(path, key, true, transaction, grove_version)
    }

    /// Get tree item without following references
    pub fn get_raw_optional_caching_optional<'db, B: AsRef<[u8]>>(
        &'db self,
        path: SubtreePath<B>,
        key: &[u8],
        allow_cache: bool,
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<Option<Element>, Error> {
        check_grovedb_v0_with_cost!(
            "get_raw_optional_caching_optional",
            grove_version
                .grovedb_versions
                .operations
                .get
                .get_raw_optional_caching_optional
        );

        let tx = TxRef::for_read(&self.db, transaction);

        self.get_raw_optional_on_transaction_caching_optional(
            path,
            key,
            allow_cache,
            tx.as_ref(),
            grove_version,
        )
        .map_ok(|element| element.map(|e| e.stripped_of_backward_references()))
    }

    /// Get tree item without following references
    pub(crate) fn get_raw_on_transaction_caching_optional<'db, B: AsRef<[u8]>>(
        &'db self,
        path: SubtreePath<B>,
        key: &[u8],
        allow_cache: bool,
        transaction: &Transaction<'db, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<Element, Error> {
        if let Some(read) =
            (self.db).read_element(&path, key, allow_cache, transaction, grove_version)
        {
            return read;
        }
        self.get_raw_through_merk(path, key, allow_cache, transaction, grove_version)
    }

    /// [`Self::get_raw_on_transaction_caching_optional`] for a read that
    /// the engine does not answer itself: the function's own way through
    /// Merk.
    fn get_raw_through_merk<'db, B: AsRef<[u8]>>(
        &'db self,
        path: SubtreePath<B>,
        key: &[u8],
        allow_cache: bool,
        transaction: &Transaction<'db, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<Element, Error> {
        let mut cost = OperationCost::default();

        let merk_to_get_from = cost_return_on_error!(
            &mut cost,
            self.open_transactional_merk_at_path(path.clone(), transaction, None, grove_version)
                .map_err(|e| match e {
                    Error::InvalidParentLayerPath(s) => {
                        Error::PathParentLayerNotFound(s)
                    }
                    _ => e,
                })
        );

        Element::get(&merk_to_get_from, key, allow_cache, grove_version)
            .add_context_with(|| format!("path is {}", path))
            .map_err(|e| e.into())
            .add_cost(cost)
    }

    /// The follower of the references of one loop over the rows of a
    /// query, in `transaction`, the one view of the loop's operation.
    /// `view` is the loop's own, empty: it takes what the engine keeps
    /// for the loop's reads ([`Engine::kept_view`]) when the first
    /// reference is followed, and the loop drops it when it ends.
    pub(crate) fn follower<'f, 'v, 'db: 'v>(
        &'db self,
        view: &'f KeptViewCell<'v>,
        allow_cache: bool,
        transaction: &'v Transaction<'db, E>,
        grove_version: &'f GroveVersion,
    ) -> Follower<'f, 'v, 'db, E> {
        Follower {
            grove: self,
            view,
            reads: None,
            allow_cache,
            transaction,
            grove_version,
        }
    }

    /// [`Self::get_raw_caching_optional`] in the view `transaction`, with
    /// the read of the element asked of `reads`, the reads that the engine
    /// keeps for the loop which asks, and made on the function's own way
    /// through Merk where they leave it.
    fn get_raw_of_kept_reads<'db>(
        &'db self,
        reads: &mut dyn KeptReads,
        path: &[Vec<u8>],
        key: &[u8],
        allow_cache: bool,
        transaction: &Transaction<'db, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<Element, Error> {
        check_grovedb_v0_with_cost!(
            "get_raw_caching_optional",
            grove_version
                .grovedb_versions
                .operations
                .get
                .get_raw_caching_optional
        );

        let read = match reads.read_element(path, key, allow_cache) {
            Some(read) => read,
            None => {
                self.get_raw_through_merk(path.into(), key, allow_cache, transaction, grove_version)
            }
        };
        read.map_ok(|mut element| {
            if let Some(referrers) = element.backward_references_mut() {
                referrers.clear();
            }
            element
        })
    }

    /// Get tree item without following references
    pub(crate) fn get_raw_optional_on_transaction_caching_optional<'db, B: AsRef<[u8]>>(
        &'db self,
        path: SubtreePath<B>,
        key: &[u8],
        allow_cache: bool,
        transaction: &Transaction<'db, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<Option<Element>, Error> {
        if let Some(read) =
            (self.db).read_optional_element(&path, key, allow_cache, transaction, grove_version)
        {
            return read;
        }
        let mut cost = OperationCost::default();
        let merk_result = self
            .open_transactional_merk_at_path(path, transaction, None, grove_version)
            .map_err(|e| match e {
                Error::InvalidParentLayerPath(s) => Error::PathParentLayerNotFound(s),
                _ => e,
            })
            .unwrap_add_cost(&mut cost);
        let merk = cost_return_on_error_no_add!(
            cost,
            match merk_result {
                Ok(result) => Ok(Some(result)),
                Err(Error::PathParentLayerNotFound(_)) | Err(Error::InvalidParentLayerPath(_)) =>
                    Ok(None),
                Err(e) => Err(e),
            }
        );

        if let Some(merk_to_get_from) = merk {
            Element::get_optional(&merk_to_get_from, key, allow_cache, grove_version)
                .map_err(|e| e.into())
                .add_cost(cost)
        } else {
            Ok(None).wrap_with_cost(cost)
        }
    }

    /// Does tree element exist without following references
    /// There is no cache for has_raw
    pub fn has_raw<'db, 'b, B, P>(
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
            "has_raw",
            grove_version.grovedb_versions.operations.get.has_raw
        );

        let cost = OperationCost::default();
        let path: SubtreePath<B> = path.into();
        cost_return_on_error_no_add!(cost, validate_path_segment_lengths(&path));
        let tx = TxRef::for_read(&self.db, transaction);

        // Merk's items should be written into data storage and checked accordingly
        self.db
            .subtree(path, None, tx.as_ref())
            .flat_map(|s| NodeStore::has_node(&s, key).map_err(node_store_error))
    }

    fn check_subtree_exists<'db, B: AsRef<[u8]>>(
        &'db self,
        path: SubtreePath<B>,
        transaction: &Transaction<'db, E>,
        error_fn: impl FnOnce() -> Error,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        let mut cost = OperationCost::default();

        if let Some((parent_path, parent_key)) = path.derive_parent() {
            let element = {
                let merk_to_get_from = cost_return_on_error!(
                    &mut cost,
                    self.open_transactional_merk_at_path(
                        parent_path,
                        transaction,
                        None,
                        grove_version
                    )
                );

                Element::get(&merk_to_get_from, parent_key, true, grove_version)
                    .add_context_with(|| format!("path is {}", path))
                    .map_err(|e| e.into())
            }
            .unwrap_add_cost(&mut cost);
            // `is_any_tree()` is the single source of truth for "this
            // element is a subtree" (every Merk and non-Merk tree variant),
            // and it looks through `NonCounted` itself, so a parent stored
            // as `NonCounted(Tree)` (or any wrapped tree variant) still
            // validates. Enumerating variants here instead has repeatedly
            // drifted behind new tree types (#710, #657, #787).
            match element {
                Ok(ref e) if e.is_any_tree() => Ok(()).wrap_with_cost(cost),
                Ok(_) | Err(Error::PathKeyNotFound(_)) => Err(error_fn()).wrap_with_cost(cost),
                Err(e) => Err(e).wrap_with_cost(cost),
            }
        } else {
            Ok(()).wrap_with_cost(cost)
        }
    }

    /// Check that subtree exists with path not found error
    pub(crate) fn check_subtree_exists_path_not_found<'db, 'b, B>(
        &'db self,
        path: SubtreePath<'b, B>,
        transaction: &Transaction<'db, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error>
    where
        B: AsRef<[u8]> + 'b,
    {
        self.check_subtree_exists(
            path.clone(),
            transaction,
            || {
                Error::PathNotFound(format!(
                    "subtree doesn't exist at path {:?}",
                    path.to_vec()
                        .into_iter()
                        .map(hex::encode)
                        .collect::<Vec<String>>()
                ))
            },
            grove_version,
        )
    }

    /// Check subtree exists with invalid path error
    pub fn check_subtree_exists_invalid_path<'db, B: AsRef<[u8]>>(
        &'db self,
        path: SubtreePath<B>,
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        check_grovedb_v0_with_cost!(
            "check_subtree_exists_invalid_path",
            grove_version
                .grovedb_versions
                .operations
                .get
                .check_subtree_exists_invalid_path
        );

        let tx = TxRef::for_read(&self.db, transaction);

        self.check_subtree_exists(
            path,
            tx.as_ref(),
            || Error::InvalidPath("subtree doesn't exist".to_owned()),
            grove_version,
        )
    }
}
