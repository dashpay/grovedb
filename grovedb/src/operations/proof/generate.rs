//! Generate proof operations

use std::collections::{BTreeMap, LinkedList};

use grovedb_bulk_append_tree::BulkAppendTreeProof;
use grovedb_commitment_tree::COMMITMENT_TREE_DATA_KEY;
use grovedb_costs::{
    cost_return_on_error, cost_return_on_error_default, cost_return_on_error_into,
    cost_return_on_error_no_add, CostResult, CostsExt, OperationCost,
};
use grovedb_dense_fixed_sized_merkle_tree::DenseTreeProof;
use grovedb_merk::{
    element::ElementExt,
    proofs::{
        encode_into,
        query::{AxisTraversal, QueryItem},
        Node, Op,
    },
    tree::{combine_hash, value_hash, NULL_HASH},
    Merk, ProofWithoutEncodingResult, TreeFeatureType,
};
use grovedb_merkle_mountain_range::MmrTreeProof;
use grovedb_path::SubtreePath;
use grovedb_storage::{Storage, StorageContext};
use grovedb_version::{
    check_grovedb_v0_or_v1_with_cost, check_grovedb_v0_with_cost, version::GroveVersion,
};

#[cfg(feature = "proof_debug")]
use crate::query_result_type::QueryResultType;
use crate::{
    operations::proof::{
        util::hex_to_ascii, GroveDBProof, GroveDBProofV0, GroveDBProofV1, LayerProof,
        MerkOnlyLayerProof, ProofBytes, ProveOptions,
    },
    query::{
        validated::ValidatedPathQuery, AggregateKind, HasSubquery, PathQueryShape,
        PathTrunkChunkQuery,
    },
    reference_path::path_from_reference_path_type,
    Element, Error, GroveDb, PathQuery, Transaction, TransactionArg,
};

/// A non-Merk subtree kind a V1 proof descends into, carrying the element
/// fields its layer prover needs.
enum NonMerkLowerLayer {
    Mmr {
        mmr_size: u64,
    },
    BulkAppend {
        total_count: u64,
        chunk_power: u8,
    },
    /// A `PrivateDocumentStore`'s bulk append tree, proved as a `BulkAppendTree`'s, with the
    /// proof generation's reads and hashes charged.
    PrivateDocumentStore {
        total_count: u64,
        chunk_power: u8,
    },
    Dense {
        dense_count: u16,
        dense_height: u8,
    },
    Commitment {
        total_count: u64,
        chunk_power: u8,
    },
}

/// The count and sum that the host of a reference row commits into its node
/// hash, when the host commits both or commits a 128-bit sum: the reference's
/// proof node has to carry them for the verifier to rebuild that hash.
#[derive(Clone, Copy)]
enum CountSumForRef {
    /// A `ProvableCountProvableSumTree` host: the row becomes a
    /// `KVRefValueHashCountSum`.
    Sum(u64, i64),
    /// A `ProvableCountProvableBigSumTree` host: the row becomes a
    /// `KVRefValueHashCountBigSum`.
    BigSum(u64, i128),
    /// A `ProvableBigSumTree` host, which commits a 128-bit sum and no
    /// count: the row becomes a `KVRefValueHashBigSum`.
    BigSumOnly(i128),
}

impl GroveDb {
    /// Prove one or more path queries.
    /// If we have more than one path query, we merge into a single path query
    /// before proving.
    pub fn prove_query_many(
        &self,
        query: Vec<&PathQuery>,
        prove_options: Option<ProveOptions>,
        grove_version: &GroveVersion,
    ) -> CostResult<Vec<u8>, Error> {
        check_grovedb_v0_with_cost!(
            "prove_query_many",
            grove_version
                .grovedb_versions
                .operations
                .proof
                .prove_query_many
        );
        if query.is_empty() {
            return Err(Error::InvalidInput(
                "prove_query_many called with empty query vector",
            ))
            .wrap_with_cost(OperationCost::default());
        }
        if query.len() > 1 {
            let query = cost_return_on_error_default!(PathQuery::merge(query, grove_version));
            self.prove_query(&query, prove_options, grove_version)
        } else {
            self.prove_query(query[0], prove_options, grove_version)
        }
    }

    /// Generate a minimalistic proof for a given path query.
    /// Doesn't allow for subset verification.
    /// Proofs generated with this can only be verified by the path query used
    /// to generate them.
    ///
    /// Version dispatch happens in `prove_query_non_serialized`.
    pub fn prove_query(
        &self,
        path_query: &PathQuery,
        prove_options: Option<ProveOptions>,
        grove_version: &GroveVersion,
    ) -> CostResult<Vec<u8>, Error> {
        check_grovedb_v0_with_cost!(
            "prove_query",
            grove_version.grovedb_versions.operations.proof.prove_query
        );
        let mut cost = OperationCost::default();
        let proof = cost_return_on_error!(
            &mut cost,
            self.prove_query_non_serialized(path_query, prove_options, grove_version)
        );
        #[cfg(feature = "proof_debug")]
        {
            println!("constructed proof is {}", proof);
        }
        let config = bincode::config::standard()
            .with_big_endian()
            .with_no_limit();
        let encoded_proof = cost_return_on_error_no_add!(
            cost,
            bincode::encode_to_vec(proof, config)
                .map_err(|e| Error::CorruptedData(format!("unable to encode proof {}", e)))
        );
        Ok(encoded_proof).wrap_with_cost(cost)
    }

    /// Generates a proof and does not serialize the result.
    ///
    /// Dispatches to v0 or v1 based on the version.
    pub fn prove_query_non_serialized(
        &self,
        path_query: &PathQuery,
        prove_options: Option<ProveOptions>,
        grove_version: &GroveVersion,
    ) -> CostResult<GroveDBProof, Error> {
        let validated = cost_return_on_error_default!(ValidatedPathQuery::for_proof(
            path_query,
            grove_version,
        ));
        match validated.proof_version() {
            0 => {
                self.prove_query_non_serialized_v0(validated.query(), prove_options, grove_version)
            }
            1 => self.prove_query_non_serialized_v1(&validated, prove_options, grove_version),
            _ => unreachable!("validated proof version"),
        }
    }

    /// Prove the paginated position range `[start, start + limit)` of the
    /// append-only, BulkAppendTree-backed element at `path`/`key`
    /// (`Element::BulkAppendTree`, `Element::CommitmentTree`, or, where
    /// `private_document_store.range_proof` is set, `Element::PrivateDocumentStore`).
    ///
    /// This is the scanning hot path: clients walking "all entries since my
    /// cursor" prove one page per call, passing their cursor as `start`. The
    /// proof reuses the existing V1 layering (`ProofBytes::BulkAppendTree` /
    /// `ProofBytes::CommitmentTree`) over the canonical
    /// [`PathQuery::new_bulk_position_range`] query, so it is chunk-aligned:
    /// it carries each completed chunk blob overlapping the range plus the
    /// in-range buffer entries — O(chunks touched), not O(entries). It also
    /// binds the element itself, whose authenticated `total_count` makes
    /// absence beyond the end provable (`position >= total_count`), so
    /// ranges past the end need no per-position absence proofs.
    ///
    /// Verify with [`GroveDb::verify_bulk_position_range_proof`], which
    /// derives the same canonical query from `(path, key, start, limit)`.
    pub fn prove_bulk_position_range(
        &self,
        path: Vec<Vec<u8>>,
        key: &[u8],
        start: u64,
        limit: u16,
        prove_options: Option<ProveOptions>,
        grove_version: &GroveVersion,
    ) -> CostResult<Vec<u8>, Error> {
        check_grovedb_v0_with_cost!(
            "prove_bulk_position_range",
            grove_version
                .grovedb_versions
                .operations
                .proof
                .prove_bulk_position_range
        );
        let mut cost = OperationCost::default();

        // Fail fast with a clear error when the target is not an append-only
        // store — a generic proof for some other element type would only be
        // rejected later, at verification time.
        let path_refs: Vec<&[u8]> = path.iter().map(|p| p.as_slice()).collect();
        let subtree_path = grovedb_path::SubtreePath::from(path_refs.as_slice());
        let element = cost_return_on_error!(
            &mut cost,
            self.get_raw_caching_optional(subtree_path, key, true, None, grove_version)
        );
        match element.underlying() {
            Element::BulkAppendTree(..) | Element::CommitmentTree(..) => {}
            Element::PrivateDocumentStore(..)
                if grove_version
                    .grovedb_versions
                    .operations
                    .private_document_store
                    .range_proof
                    == 1 => {}
            _ => {
                return Err(Error::InvalidInput(
                    "prove_bulk_position_range requires a BulkAppendTree, CommitmentTree or \
                     PrivateDocumentStore element",
                ))
                .wrap_with_cost(cost);
            }
        }

        let path_query = PathQuery::new_bulk_position_range(path, key.to_vec(), start, limit);
        let proof = cost_return_on_error!(
            &mut cost,
            self.prove_query(&path_query, prove_options, grove_version)
        );
        Ok(proof).wrap_with_cost(cost)
    }

    /// Helper for the top-level count-offset gate in
    /// `prove_query_non_serialized_v{0,1}`. Opens the merk at
    /// `path_query.path` and confirms its `tree_type` is one of the
    /// two count-bearing flavors. Run only when the caller has set a
    /// non-zero offset *and* the syntactic gate
    /// (`validate_count_offset_paginated`) already passed.
    ///
    /// Why this lives at the top entry rather than only at the
    /// leaf-level short-circuit: for an empty NormalTree at the
    /// target path, the descent inside `prove_subqueries_v{0,1}`
    /// hits the empty-tree arm and *doesn't* recurse into the leaf
    /// merk, so the leaf-level tree-type check never fires. Doing it
    /// here gives callers a clear up-front error in that case.
    ///
    /// Error contract: any failure to resolve `path_query.path` to an
    /// eligible merk surfaces as `Error::InvalidQuery`. We don't
    /// forward the raw `open_transactional_merk_at_path` error because
    /// it can leak storage-layer specifics (missing-path,
    /// path-not-a-tree, corrupted-link, etc.) — from the caller's
    /// point of view all of those have the same actionable meaning
    /// here: "you can't run a count-offset query against this path",
    /// and the single `InvalidQuery` covers all of them uniformly.
    /// Storage-layer or hardware-IO errors still flow through but get
    /// classified the same way; that's acceptable because the
    /// alternative — surfacing them as `MerkError` / `CorruptedData`
    /// from a purely syntactic gate — gives callers an unstable
    /// error contract that depends on whether the merk happens to
    /// exist.
    /// Build the [`SumBudgetWindowProof`] payload for the sum-budget
    /// read at `target_path` (which is `path_query.path` — classify
    /// admits the sum-budget node at the query root only).
    ///
    /// Runs the budget walk with the **provable** fold semantics (skip
    /// non-sum elements, ignore references — the two behaviors a window
    /// proof can replay deterministically; reference targets live
    /// outside the window and cannot be) to learn the scanned window
    /// size and stop condition, then emits an ordinary Merk proof over
    /// exactly that window: limited to the window size when a stop
    /// condition fired, unlimited when the walk exhausted the ranges
    /// (so the proof itself attests exhaustion).
    fn build_sum_budget_window_payload(
        &self,
        target_path: &[&[u8]],
        path_query: &PathQuery,
        transaction: &Transaction,
        grove_version: &GroveVersion,
    ) -> CostResult<crate::operations::proof::SumBudgetWindowProof, Error> {
        use grovedb_merk::proofs::query::{AggregateSumQuery, ReadMode};

        use crate::element::aggregate_sum_query::{
            AggregateSumQueryOptions, ElementAggregateSumQueryExtensions,
        };

        let mut cost = OperationCost::default();

        let node = &path_query.query.query;
        let Some(ReadMode::SumBudget(budget)) = node.read_mode.as_deref() else {
            return Err(Error::CorruptedCodeExecution(
                "sum-budget window build without a root sum-budget read",
            ))
            .wrap_with_cost(cost);
        };

        // 1. Run the budget walk with the provable fold semantics.
        let aggregate_sum_path_query = crate::AggregateSumPathQuery {
            path: target_path.iter().map(|segment| segment.to_vec()).collect(),
            aggregate_sum_query: AggregateSumQuery {
                items: node.items.clone(),
                left_to_right: node.left_to_right,
                sum_limit: budget.sum_limit,
                limit_of_items_to_check: budget.match_limit,
            },
        };
        let provable_options = AggregateSumQueryOptions {
            allow_cache: true,
            error_if_intermediate_path_tree_not_present: true,
            error_if_non_sum_item_found: false,
            ignore_references: true,
        };
        let walk = cost_return_on_error!(
            &mut cost,
            Element::get_aggregate_sum_query(
                &self.db,
                &aggregate_sum_path_query,
                provable_options,
                Some(transaction),
                grove_version,
            )
        );

        // 2. Determine the stop condition the verifier will replay.
        let mut remaining: i64 = cost_return_on_error_no_add!(
            cost,
            i64::try_from(budget.sum_limit)
                .map_err(|_| Error::InvalidQuery("sum-budget limit must fit in i64"))
        );
        for (_, value) in &walk.results {
            remaining = remaining.saturating_sub(*value);
        }
        let budget_reached = remaining <= 0;
        let match_limit_reached = budget
            .match_limit
            .is_some_and(|limit| walk.results.len() >= limit as usize);
        let exhausted = !budget_reached && !match_limit_reached && !walk.hard_limit_reached;

        // 3. Emit the Merk window proof with the query's own items.
        let target_merk = cost_return_on_error!(
            &mut cost,
            self.open_transactional_merk_at_path(
                target_path.into(),
                transaction,
                None,
                grove_version
            )
        );
        let window_limit = if exhausted {
            None
        } else {
            Some(walk.elements_scanned)
        };
        let mut window_proof = cost_return_on_error!(
            &mut cost,
            self.generate_merk_proof(
                &target_merk,
                &node.items,
                node.left_to_right,
                window_limit,
                grove_version,
            )
        );

        // 4. Bind every composite row so the verifier can authenticate
        // the bytes it classifies (#870).
        cost_return_on_error!(
            &mut cost,
            self.bind_sum_budget_window_rows(
                &mut window_proof.proof,
                target_path,
                transaction,
                grove_version,
            )
        );

        let mut merk_proof = Vec::with_capacity(1024);
        encode_into(window_proof.proof.iter(), &mut merk_proof);

        Ok(crate::operations::proof::SumBudgetWindowProof {
            exhausted,
            window_len: walk.elements_scanned,
            merk_proof,
        })
        .wrap_with_cost(cost)
    }

    /// Bind every value-bearing row of a sum-budget window proof to the
    /// element bytes the verifier classifies (#870).
    ///
    /// A raw merk proof binds an item row through `KV` (the verifier hashes
    /// the value bytes itself) but a tree or reference row through
    /// `KVValueHash`, whose bytes the merk root does not cover. The window
    /// verifier decides "fold or skip" from those bytes, so an unbound
    /// composite row let a prover disguise a genuine sum item as a tree and
    /// drop its contribution under a genuine root hash. Every composite row
    /// is rewritten to a node the merk verifier checks end to end:
    ///
    /// - Merk trees: `KVValueHashFeatureTypeWithChildHash` carrying the
    ///   child root (`NULL_HASH` for an empty tree), verified as
    ///   `combine_hash(H(value), child_root) == value_hash` — the
    ///   composition `insert` commits.
    /// - References: the same node carrying the referenced element's value
    ///   hash, which is the reference's committed composition.
    /// - Non-Merk trees: [`Self::bind_terminal_non_merk_tree`] (their own
    ///   state root).
    /// - Indexed trees commit a three-input hash no proof node carries, so
    ///   the window refuses them rather than emit an unbound row.
    ///
    /// Item rows are left as the merk prover emitted them.
    fn bind_sum_budget_window_rows(
        &self,
        ops: &mut LinkedList<Op>,
        target_path: &[&[u8]],
        transaction: &Transaction,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        let mut cost = OperationCost::default();

        for op in ops.iter_mut() {
            let node = match op {
                Op::Push(node) | Op::PushInverted(node) => node,
                _ => continue,
            };
            cost_return_on_error!(
                &mut cost,
                self.bind_composite_row(
                    node,
                    target_path,
                    transaction,
                    grove_version,
                    "sum-budget window: the scanned row",
                )
            );
        }

        Ok(()).wrap_with_cost(cost)
    }

    /// Bind one value-bearing proof row to the element bytes it carries, if
    /// the row is composite (#870, #859).
    ///
    /// A `KVValueHash` / `KVValueHashFeatureType` row whose value is a tree or
    /// a reference is rewritten to `KVValueHashFeatureTypeWithChildHash`,
    /// carrying the second input of the `combine_hash` the parent committed:
    ///
    /// - Merk trees: the child root (`NULL_HASH` for an empty tree), verified
    ///   as `combine_hash(H(value), child_root) == value_hash` — the
    ///   composition `insert` commits.
    /// - References: the referenced element's value hash, which is the
    ///   reference's committed composition.
    /// - Non-Merk trees: [`Self::bind_terminal_non_merk_tree`] (their own
    ///   state root).
    /// - Indexed trees commit a three-input hash no proof node carries, so the
    ///   row is refused with `NotSupported` rather than emitted unbound;
    ///   `context` prefixes that message with the caller's name for the row.
    ///
    /// Item rows, and node shapes that carry no `value_hash`, are left as the
    /// merk prover emitted them.
    pub(crate) fn bind_composite_row(
        &self,
        node: &mut Node,
        target_path: &[&[u8]],
        transaction: &Transaction,
        grove_version: &GroveVersion,
        context: &str,
    ) -> CostResult<(), Error> {
        let mut cost = OperationCost::default();

        let (key, value, node_value_hash, feature_type) = match &*node {
            Node::KVValueHash(key, value, value_hash) => (
                key.clone(),
                value.clone(),
                *value_hash,
                TreeFeatureType::BasicMerkNode,
            ),
            Node::KVValueHashFeatureType(key, value, value_hash, feature_type) => {
                (key.clone(), value.clone(), *value_hash, *feature_type)
            }
            // Items are pushed as KV / KVCount / KVSum / KVCountSum,
            // whose value bytes the merk verifier hashes itself.
            _ => return Ok(()).wrap_with_cost(cost),
        };
        let element = cost_return_on_error_no_add!(
            cost,
            Element::deserialize(&value, grove_version).map_err(Error::from)
        )
        .into_underlying();
        if element.is_indexed_tree() {
            return Err(Error::NotSupported(format!(
                "{context} {} is an indexed tree, whose three-input binding no proof node \
                 can carry",
                hex_to_ascii(&key)
            )))
            .wrap_with_cost(cost);
        }
        match element {
            Element::Reference(reference_path, ..)
            | Element::ReferenceWithSumItem(reference_path, ..) => {
                let absolute_path = cost_return_on_error_into!(
                    &mut cost,
                    path_from_reference_path_type(
                        reference_path,
                        target_path,
                        Some(key.as_slice())
                    )
                    .wrap_with_cost(OperationCost::default())
                );
                let referenced = cost_return_on_error_into!(
                    &mut cost,
                    self.follow_reference_as_stored(
                        absolute_path.as_slice().into(),
                        true,
                        Some(transaction),
                        grove_version
                    )
                );
                // Legacy direct writes and stored-terminal commitments
                // can coexist. Select the bytes using this row's actual
                // commitment, independently of the version serving it.
                let referenced = if referenced.is_wrapped() {
                    let reference_element_hash = value_hash(&value).unwrap_add_cost(&mut cost);
                    cost_return_on_error!(
                        &mut cost,
                        Self::reference_terminal_as_committed(
                            referenced,
                            &reference_element_hash,
                            &node_value_hash,
                            grove_version,
                        )
                    )
                } else {
                    referenced
                };
                let referenced_bytes = cost_return_on_error_no_add!(
                    cost,
                    referenced.serialize(grove_version).map_err(Error::from)
                );
                let referenced_hash = value_hash(&referenced_bytes).unwrap_add_cost(&mut cost);
                *node = Node::KVValueHashFeatureTypeWithChildHash(
                    key,
                    value,
                    node_value_hash,
                    feature_type,
                    referenced_hash,
                );
            }
            non_merk @ (Element::MmrTree(..)
            | Element::BulkAppendTree(..)
            | Element::DenseAppendOnlyFixedSizeTree(..)
            | Element::CommitmentTree(..)
            | Element::PrivateDocumentStore(..)) => {
                cost_return_on_error!(
                    &mut cost,
                    self.bind_terminal_non_merk_tree(
                        node,
                        &non_merk,
                        target_path,
                        transaction,
                        grove_version,
                    )
                );
            }
            tree if tree.is_any_tree() => {
                let child_root = if tree.is_non_empty_merk_tree() {
                    let mut child_path = target_path.to_vec();
                    child_path.push(key.as_slice());
                    let child_merk = cost_return_on_error!(
                        &mut cost,
                        self.open_transactional_merk_at_path(
                            child_path.as_slice().into(),
                            transaction,
                            None,
                            grove_version
                        )
                    );
                    child_merk.root_hash().unwrap_add_cost(&mut cost)
                } else {
                    NULL_HASH
                };
                *node = Node::KVValueHashFeatureTypeWithChildHash(
                    key,
                    value,
                    node_value_hash,
                    feature_type,
                    child_root,
                );
            }
            _ => return Ok(()).wrap_with_cost(cost),
        }

        Ok(()).wrap_with_cost(cost)
    }

    fn check_count_offset_target_tree_type(
        &self,
        transaction: &Transaction,
        path_query: &PathQuery,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        use grovedb_merk::TreeType as MerkTreeType;
        let mut cost = OperationCost::default();
        let path_slices: Vec<&[u8]> = path_query.path.iter().map(|p| p.as_slice()).collect();
        let open_result = self
            .open_transactional_merk_at_path(
                path_slices.as_slice().into(),
                transaction,
                None,
                grove_version,
            )
            .unwrap_add_cost(&mut cost);
        let target = match open_result {
            Ok(t) => t,
            Err(_e) => {
                return Err(Error::InvalidQuery(
                    "count-offset paginated queries are only valid against \
                     ProvableCountTree / ProvableCountSumTree / ProvableCountProvableSumTree / \
                     ProvableCountProvableBigSumTree merks; the target path could not be resolved to an eligible merk",
                ))
                .wrap_with_cost(cost);
            }
        };
        if !matches!(
            target.tree_type,
            MerkTreeType::ProvableCountTree
                | MerkTreeType::ProvableCountSumTree
                | MerkTreeType::ProvableCountProvableSumTree
                | MerkTreeType::ProvableCountProvableBigSumTree
        ) {
            return Err(Error::InvalidQuery(
                "count-offset paginated queries are only valid against \
                 ProvableCountTree / ProvableCountSumTree / ProvableCountProvableSumTree / \
                 ProvableCountProvableBigSumTree merks",
            ))
            .wrap_with_cost(cost);
        }
        Ok(()).wrap_with_cost(cost)
    }

    /// V0: Generates a Merk-only proof without serialization.
    ///
    /// ╔══════════════════════════════════════════════════════════════════╗
    /// ║                  ⚠⚠⚠  DO NOT MODIFY V0 PROOFS  ⚠⚠⚠               ║
    /// ╠══════════════════════════════════════════════════════════════════╣
    /// ║ V0 is a **shipped wire format**. Live grove versions v1 and v2   ║
    /// ║ produce and verify V0 proofs in production (see                  ║
    /// ║ `grovedb-version` — `prove_query_non_serialized: 0` for both).   ║
    /// ║ ANY change to the bytes V0 produces — adding new accepted        ║
    /// ║ query shapes, accepting offsets that were previously rejected,   ║
    /// ║ emitting new node variants, anything — silently changes what     ║
    /// ║ deployed validators accept and is a consensus-breaking change.   ║
    /// ║                                                                   ║
    /// ║ New proof features go on V1 (`prove_query_non_serialized_v1`     ║
    /// ║ in this file, `verify_layer_proof_v1` in verify.rs) and a fresh  ║
    /// ║ `GroveVersion` that selects them. The V0 entry points must keep  ║
    /// ║ behaving exactly as they did when v1/v2 shipped, including       ║
    /// ║ rejecting every input v1/v2 rejected.                            ║
    /// ║                                                                   ║
    /// ║ If you find yourself wanting to "just adjust" something here:    ║
    /// ║ STOP. Add the feature to V1 and bump the grove version instead.  ║
    /// ╚══════════════════════════════════════════════════════════════════╝
    pub(crate) fn prove_query_non_serialized_v0(
        &self,
        path_query: &PathQuery,
        prove_options: Option<ProveOptions>,
        grove_version: &GroveVersion,
    ) -> CostResult<GroveDBProof, Error> {
        let mut cost = OperationCost::default();

        let prove_options = prove_options.unwrap_or_default();
        // ONE snapshot for the entire recursive generation — see the V1
        // entry for the rationale.
        let snapshot_transaction = self.start_snapshot_read_transaction();
        // Test-only seam: lets a regression test land a commit
        // deterministically inside the generation window — after the
        // snapshot, before any layer is generated.
        #[cfg(test)]
        super::prove_test_hooks::AFTER_PROOF_SNAPSHOT.with(|hook| {
            if let Some(hook) = hook.borrow_mut().as_mut() {
                hook();
            }
        });

        if path_query.query.offset.is_some() && path_query.query.offset != Some(0) {
            return Err(Error::InvalidQuery(
                "proved path queries can not have offsets",
            ))
            .wrap_with_cost(cost);
        }

        if path_query.query.limit == Some(0) {
            return Err(Error::InvalidQuery(
                "proved path queries can not be for limit 0",
            ))
            .wrap_with_cost(cost);
        }

        #[cfg(feature = "proof_debug")]
        {
            // We want to query raw because we want the references to not be
            // resolved at this point. This is purely for debugging — if
            // query_raw fails (e.g. because the path contains non-Merk tree
            // types like DenseTree, MmrTree, etc.), we just print the error
            // and continue with proof generation.
            let values_result = self.query_raw(
                path_query,
                false,
                prove_options.decrease_limit_on_empty_sub_query_result,
                false,
                QueryResultType::QueryPathKeyElementTrioResultType,
                None,
                grove_version,
            );
            match values_result.value() {
                Ok(values) => {
                    println!("values are {}", values.0);

                    let precomputed_result_map = self
                        .query_raw(
                            path_query,
                            false,
                            prove_options.decrease_limit_on_empty_sub_query_result,
                            false,
                            QueryResultType::QueryPathKeyElementTrioResultType,
                            None,
                            grove_version,
                        )
                        .unwrap()
                        .expect("query_raw should succeed if it succeeded above")
                        .0
                        .to_btree_map_level_results();
                    println!("precomputed results are {}", precomputed_result_map);
                }
                Err(e) => {
                    println!(
                        "proof_debug: query_raw failed (non-Merk tree in path?): {}",
                        e
                    );
                }
            }
        }

        let mut limit = path_query.query.limit;

        let root_layer = cost_return_on_error!(
            &mut cost,
            self.prove_subqueries(
                &snapshot_transaction,
                vec![],
                path_query,
                &mut limit,
                &prove_options,
                0,
                grove_version
            )
        );

        Ok(GroveDBProof::V0(GroveDBProofV0 {
            root_layer,
            prove_options,
        }))
        .wrap_with_cost(cost)
    }

    /// Perform a pre-order traversal of the tree based on the provided
    /// subqueries.
    ///
    /// ╔══════════════════════════════════════════════════════════════════╗
    /// ║                  ⚠⚠⚠  DO NOT MODIFY V0 PROOFS  ⚠⚠⚠               ║
    /// ╠══════════════════════════════════════════════════════════════════╣
    /// ║ This function produces V0 proof bytes that are consumed by      ║
    /// ║ grove versions v1 and v2 in production. Any change to the       ║
    /// ║ accepted query shapes, the emitted op stream, or the wrapper    ║
    /// ║ envelope is a consensus-breaking change. Add new features on    ║
    /// ║ V1 (`prove_subqueries_v1`) behind a fresh grove version         ║
    /// ║ instead. See `prove_query_non_serialized_v0` for the full       ║
    /// ║ rationale.                                                       ║
    /// ╚══════════════════════════════════════════════════════════════════╝
    pub(crate) fn prove_subqueries(
        &self,
        transaction: &Transaction,
        path: Vec<&[u8]>,
        path_query: &PathQuery,
        overall_limit: &mut Option<u16>,
        prove_options: &ProveOptions,
        current_depth: usize,
        grove_version: &GroveVersion,
    ) -> CostResult<MerkOnlyLayerProof, Error> {
        let mut cost = OperationCost::default();

        if current_depth > super::MAX_PROOF_DEPTH {
            return Err(Error::InvalidInput(
                "proof generation exceeded maximum depth limit",
            ))
            .wrap_with_cost(cost);
        }

        let query = cost_return_on_error_no_add!(
            cost,
            path_query
                .query_items_at_path(path.as_slice(), grove_version)
                .and_then(|query_items| {
                    query_items.ok_or(Error::CorruptedPath(format!(
                        "prove subqueries: path {} should be part of path_query {}",
                        path.iter()
                            .map(|a| hex_to_ascii(a))
                            .collect::<Vec<_>>()
                            .join("/"),
                        path_query
                    )))
                })
        );

        let subtree = cost_return_on_error!(
            &mut cost,
            self.open_transactional_merk_at_path(
                path.as_slice().into(),
                transaction,
                None,
                grove_version
            )
        );

        // V0 proofs are LOCKED to the wire format shipped with grove
        // v1/v2; `ProvableCountProvableSumTree` (PCPS) was added
        // later and its dual-axis node hash (`node_hash_with_count_and_sum`)
        // needs proof Node variants that the V0 post-processor doesn't
        // know how to emit/route (`KVCountSum`,
        // `KVRefValueHashCountSum`, `HashWithCountAndSum`, etc.).
        // Refuse the combination at dispatch time rather than silently
        // produce a proof that drops the dual-axis aggregates from
        // the hash chain. PCPS users must produce proofs via V1
        // (grove v3+).
        if matches!(
            subtree.tree_type,
            grovedb_merk::TreeType::ProvableCountProvableSumTree
        ) {
            return Err(Error::NotSupported(
                "ProvableCountProvableSumTree hosts require V1 proof envelopes; \
                 upgrade the grove version producing the proof to v3 or later"
                    .to_string(),
            ))
            .wrap_with_cost(cost);
        }
        // The same holds for the wide counterpart, whose proof nodes the V0
        // post-processor does not know either.
        if matches!(
            subtree.tree_type,
            grovedb_merk::TreeType::ProvableCountProvableBigSumTree
        ) {
            return Err(Error::NotSupported(
                "ProvableCountProvableBigSumTree hosts require V1 proof envelopes; \
                 upgrade the grove version producing the proof to v3 or later"
                    .to_string(),
            ))
            .wrap_with_cost(cost);
        }
        // And for a `ProvableBigSumTree`, for the same reason.
        if matches!(
            subtree.tree_type,
            grovedb_merk::TreeType::ProvableBigSumTree
        ) {
            return Err(Error::NotSupported(
                "ProvableBigSumTree hosts require V1 proof envelopes; upgrade the grove \
                 version producing the proof to v3 or later"
                    .to_string(),
            ))
            .wrap_with_cost(cost);
        }

        let limit = if path.len() < path_query.path.len() {
            // There is no need for a limit because we are only asking for a single item
            None
        } else {
            *overall_limit
        };

        // Aggregate-count short-circuit: if any item at this level is an
        // `AggregateCountOnRange`, the surrounding `PathQuery` must validate
        // as a well-formed aggregate-count query. We do **not** route on a
        // partial match (e.g. a query with extra items, subqueries, or an
        // illegal inner) — those would silently produce a count proof for
        // the wrong shape. Instead we run the same validation the verifier
        // runs and let it surface the precise error.
        if query
            .items
            .iter()
            .any(QueryItem::is_aggregate_count_on_range)
        {
            let inner_range = cost_return_on_error_no_add!(
                cost,
                path_query.validate_aggregate_count_on_range().cloned()
            );
            let (count_ops, _count) = cost_return_on_error!(
                &mut cost,
                subtree
                    .prove_aggregate_count_on_range(&inner_range, grove_version)
                    .map_err(Error::MerkError)
            );
            let mut serialized = Vec::with_capacity(128);
            encode_into(count_ops.iter(), &mut serialized);
            return Ok(MerkOnlyLayerProof {
                merk_proof: serialized,
                lower_layers: BTreeMap::new(),
            })
            .wrap_with_cost(cost);
        }

        // Aggregate-sum short-circuit (mirror of count). Same contract: any
        // `AggregateSumOnRange` at this level requires the whole `PathQuery`
        // to be well-formed; the validate call surfaces the precise error
        // otherwise.
        if query.items.iter().any(QueryItem::is_aggregate_sum_on_range) {
            let inner_range = cost_return_on_error_no_add!(
                cost,
                path_query.validate_aggregate_sum_on_range().cloned()
            );
            let (sum_ops, _sum) = cost_return_on_error!(
                &mut cost,
                subtree
                    .prove_aggregate_sum_on_range(&inner_range, grove_version)
                    .map_err(|e| Error::CorruptedData(format!(
                        "prove_aggregate_sum_on_range failed: {}",
                        e
                    )))
            );
            let mut serialized = Vec::with_capacity(128);
            encode_into(sum_ops.iter(), &mut serialized);
            return Ok(MerkOnlyLayerProof {
                merk_proof: serialized,
                lower_layers: BTreeMap::new(),
            })
            .wrap_with_cost(cost);
        }

        // NOTE: count-offset paginated proofs are intentionally NOT
        // supported on V0. The V0 envelope is a shipped wire format
        // (grove versions v1 and v2 produce it in production); adding
        // new accepted query shapes here would be a consensus-breaking
        // change for already-deployed validators. The
        // `prove_query_non_serialized_v0` entry-point rejects
        // non-zero offsets unconditionally, so this short-circuit
        // never needed to fire — leaving it out keeps the V0 proof
        // surface identical to what shipped.

        let mut merk_proof = cost_return_on_error!(
            &mut cost,
            self.generate_merk_proof(
                &subtree,
                &query.items,
                query.left_to_right,
                limit,
                grove_version
            )
        );

        #[cfg(feature = "proof_debug")]
        {
            println!(
                "generated merk proof at level path level [{}], limit is {:?}, {}",
                path.iter()
                    .map(|a| hex_to_ascii(a))
                    .collect::<Vec<_>>()
                    .join("/"),
                overall_limit,
                if query.left_to_right {
                    "left to right"
                } else {
                    "right to left"
                }
            );
        }

        let mut lower_layers = BTreeMap::new();

        let mut has_a_result_at_level = false;
        let mut done_with_results = false;

        for op in merk_proof.proof.iter_mut() {
            done_with_results |= overall_limit == &Some(0);
            // Check if node should preserve its special type before destructuring
            // We need this flag to avoid converting it to Node::KV later
            // - KVValueHashFeatureType: used by ProvableCountTree / ProvableSumTree for
            //   trees/references
            // - KVCount: used by ProvableCountTree for Items (tamper-resistant with count)
            // - KVSum: used by ProvableSumTree for Items (tamper-resistant with sum)
            //
            // NOTE: V0 proofs are LOCKED — no PCPS handling here.
            // `ProvableCountProvableSumTree` was added after the V0
            // envelope shipped; users that need to prove PCPS-host
            // queries must use V1 (grove v3+). V0 dispatch rejects
            // PCPS-rooted leaf subtrees at the entry point of
            // `prove_query_non_serialized_v0` via the
            // `reject_pcps_leaf_under_v0` guard.
            let should_preserve_node_type = matches!(
                op,
                Op::Push(Node::KVValueHashFeatureType(..))
                    | Op::PushInverted(Node::KVValueHashFeatureType(..))
                    | Op::Push(Node::KVCount(..))
                    | Op::PushInverted(Node::KVCount(..))
                    | Op::Push(Node::KVSum(..))
                    | Op::PushInverted(Node::KVSum(..))
            );
            // Extract count if present for ProvableCountTree references
            let count_for_ref = match op {
                Op::Push(Node::KVValueHashFeatureType(_, _, _, ft))
                | Op::PushInverted(Node::KVValueHashFeatureType(_, _, _, ft)) => match ft {
                    TreeFeatureType::ProvableCountedMerkNode(count) => Some(*count),
                    _ => None,
                },
                _ => None,
            };
            // Extract sum if present for ProvableSumTree references. Mirrors
            // count_for_ref — the merk layer emits `KVValueHashFeatureType`
            // with a `ProvableSummedMerkNode(sum)` feature for references;
            // the GroveDB layer rewrites that to `KVRefValueHashSum` with
            // the dereferenced value.
            let sum_for_ref = match op {
                Op::Push(Node::KVValueHashFeatureType(_, _, _, ft))
                | Op::PushInverted(Node::KVValueHashFeatureType(_, _, _, ft)) => match ft {
                    TreeFeatureType::ProvableSummedMerkNode(sum) => Some(*sum),
                    _ => None,
                },
                _ => None,
            };
            match op {
                Op::Push(node) | Op::PushInverted(node) => match node {
                    // Backward-references items activate with GROVE_V4,
                    // which proves through V1, and the frozen V0 format
                    // refuses to carry them. Merk proves them in the
                    // value-carrying nodes, so guard on the element type a
                    // node carries, at every position: the element-typed
                    // rejection below only sees rows inside the results.
                    Node::KV(_, value)
                    | Node::KVCount(_, value, _)
                    | Node::KVSum(_, value, _)
                    | Node::KVCountSum(_, value, ..)
                    | Node::KVCountBigSum(_, value, ..)
                        if grovedb_element::ElementType::from_serialized_value(value)
                            .map(|et| et.is_backward_references_item())
                            .unwrap_or(false) =>
                    {
                        return Err(Error::NotSupported(
                            "backward-references elements are not supported in V0 proofs; they \
                             require GROVE_V4+, which proves through V1"
                                .to_owned(),
                        ))
                        .wrap_with_cost(cost);
                    }
                    Node::KV(key, value)
                    | Node::KVValueHash(key, value, ..)
                    | Node::KVCount(key, value, _)
                    | Node::KVSum(key, value, _)
                    | Node::KVValueHashFeatureType(key, value, ..)
                        if !done_with_results =>
                    {
                        // Look through NonCounted: dispatch on inner type.
                        // The serialized `value` (which is what's hashed in
                        // the proof) keeps its wrapper byte either way.
                        let elem =
                            Element::deserialize(value, grove_version).map(|e| e.into_underlying());
                        match elem {
                            // `ReferenceWithSumItem` shares the proof shape
                            // with `Reference`: combined value hash, GroveDB
                            // post-processes to KVRefValueHash{,Count} with
                            // the dereferenced value. The carried sum is
                            // hashed inside the (unchanged) serialized `value`
                            // bytes; the proof verifier sees it as part of
                            // the reference's KV-value-hash and the
                            // parent's feature_type (via merk's normal flow).
                            Ok(Element::Reference(reference_path, ..))
                            | Ok(Element::ReferenceWithSumItem(reference_path, ..)) => {
                                let absolute_path = cost_return_on_error_into!(
                                    &mut cost,
                                    path_from_reference_path_type(
                                        reference_path,
                                        &path.to_vec(),
                                        Some(key.as_slice())
                                    )
                                    .wrap_with_cost(OperationCost::default())
                                );

                                let referenced_elem = cost_return_on_error_into!(
                                    &mut cost,
                                    self.follow_reference(
                                        absolute_path.as_slice().into(),
                                        true,
                                        None,
                                        grove_version
                                    )
                                );

                                let serialized_referenced_elem = referenced_elem
                                    .stripped_of_backward_references()
                                    .serialize(grove_version);
                                if serialized_referenced_elem.is_err() {
                                    return Err(Error::CorruptedData(String::from(
                                        "unable to serialize element",
                                    )))
                                    .wrap_with_cost(cost);
                                }

                                // Dispatch priority:
                                //   ProvableSumTree references -> KVRefValueHashSum
                                //   ProvableCountTree references -> KVRefValueHashCount
                                //   regular references          -> KVRefValueHash
                                //
                                // NOTE: V0 proofs are LOCKED — no
                                // `KVRefValueHashCountSum` arm here.
                                // `ProvableCountProvableSumTree`
                                // references must be proved via V1
                                // (grove v3+); V0 dispatch rejects
                                // PCPS-rooted leaf subtrees at the
                                // entry point of
                                // `prove_query_non_serialized_v0`.
                                //
                                // The two ref-aggregate flags are
                                // mutually exclusive (a ref child sees
                                // one parent tree type), but Sum takes
                                // priority if both are erroneously
                                // set — Sum-in-hash is the stricter
                                // invariant.
                                *node = if let Some(sum) = sum_for_ref {
                                    Node::KVRefValueHashSum(
                                        key.to_owned(),
                                        serialized_referenced_elem.expect("confirmed ok above"),
                                        value_hash(value).unwrap_add_cost(&mut cost),
                                        sum,
                                    )
                                } else if let Some(count) = count_for_ref {
                                    Node::KVRefValueHashCount(
                                        key.to_owned(),
                                        serialized_referenced_elem.expect("confirmed ok above"),
                                        value_hash(value).unwrap_add_cost(&mut cost),
                                        count,
                                    )
                                } else {
                                    Node::KVRefValueHash(
                                        key.to_owned(),
                                        serialized_referenced_elem.expect("confirmed ok above"),
                                        value_hash(value).unwrap_add_cost(&mut cost),
                                    )
                                };
                                if let Some(limit) = overall_limit.as_mut() {
                                    *limit -= 1;
                                }
                                has_a_result_at_level |= true;
                            }
                            Ok(Element::Item(..))
                            | Ok(Element::SumItem(..))
                            | Ok(Element::ItemWithSumItem(..))
                                if !done_with_results =>
                            {
                                #[cfg(feature = "proof_debug")]
                                {
                                    println!("found {}", hex_to_ascii(key));
                                }
                                // Only convert to Node::KV if not already a special node type
                                // - KVValueHashFeatureType: preserves feature_type for trees/refs
                                // - KVCount: preserves count for Items in ProvableCountTree
                                // - KVSum: preserves sum for Items in ProvableSumTree
                                if !should_preserve_node_type {
                                    *node = Node::KV(key.to_owned(), value.to_owned());
                                }
                                if let Some(limit) = overall_limit.as_mut() {
                                    *limit -= 1;
                                }
                                has_a_result_at_level |= true;
                            }
                            // V0 is a frozen wire format. Adding cidx
                            // descent to it would change the proof bytes,
                            // so V0 will not learn cidx subqueries. Use
                            // the V1 envelope (axis reads go through
                            // `PathQuery`'s axis constructors) for cidx
                            // queries.
                            Ok(Element::ProvableCountIndexedTree(..))
                            | Ok(
                                Element::ProvableSumIndexedTree(..)
                                | Element::ProvableBigSumIndexedTree(..),
                            )
                            | Ok(
                                Element::ProvableCountProvableSumIndexedTree(..)
                                | Element::ProvableCountProvableBigSumIndexedTree(..),
                            ) if !done_with_results
                                && query.has_subquery_or_matching_in_path_on_key(key) =>
                            {
                                return Err(Error::NotSupported(
                                    "V0 proofs do not support subqueries into \
                                     CountIndexedTree / ProvableCountIndexedTree; \
                                     use a V1 proof (axis-ordered reads go through \
                                     PathQuery::new_axis_top_k)"
                                        .to_string(),
                                ))
                                .wrap_with_cost(cost);
                            }
                            Ok(Element::Tree(Some(_), _))
                            | Ok(Element::SumTree(Some(_), ..))
                            | Ok(Element::BigSumTree(Some(_), ..))
                            | Ok(Element::CountTree(Some(_), ..))
                            | Ok(
                                Element::CountSumTree(Some(_), ..)
                                | Element::CountBigSumTree(Some(_), ..),
                            )
                            | Ok(Element::ProvableCountTree(Some(_), ..))
                            | Ok(Element::ProvableCountSumTree(Some(_), ..))
                            | Ok(
                                Element::ProvableSumTree(Some(_), ..)
                                | Element::ProvableBigSumTree(Some(_), ..),
                            )
                            | Ok(Element::ProvableCountProvableSumTree(Some(_), ..))
                            | Ok(Element::ProvableCountProvableBigSumTree(Some(_), ..))
                            | Ok(Element::CommitmentTree(..))
                                if !done_with_results
                                    && query.has_subquery_or_matching_in_path_on_key(key) =>
                            {
                                #[cfg(feature = "proof_debug")]
                                {
                                    println!(
                                        "found tree {}, query is {}",
                                        hex_to_ascii(key),
                                        query
                                    );
                                }
                                // We only want to check in sub nodes for the proof if the tree has
                                // elements
                                let mut lower_path = path.clone();
                                lower_path.push(key.as_slice());

                                let previous_limit = *overall_limit;

                                let layer_proof = cost_return_on_error!(
                                    &mut cost,
                                    self.prove_subqueries(
                                        transaction,
                                        lower_path,
                                        path_query,
                                        overall_limit,
                                        prove_options,
                                        current_depth + 1,
                                        grove_version,
                                    )
                                );

                                if previous_limit != *overall_limit {
                                    // a lower layer updated the limit, don't subtract 1 at this
                                    // level
                                    has_a_result_at_level |= true;
                                }
                                lower_layers.insert(key.clone(), layer_proof);
                            }

                            // MmrTree and BulkAppendTree don't have Merk
                            // subtrees, so V0 proofs cannot descend into
                            // them. Return an error directing the caller to
                            // use prove_query_v1 instead.
                            Ok(Element::MmrTree(..))
                            | Ok(Element::BulkAppendTree(..))
                            | Ok(Element::DenseAppendOnlyFixedSizeTree(..))
                            | Ok(Element::PrivateDocumentStore(..))
                                if !done_with_results
                                    && query.has_subquery_or_matching_in_path_on_key(key) =>
                            {
                                return Err(Error::NotSupported(
                                    "V0 proofs do not support subqueries into MmrTree, \
                                     BulkAppendTree, DenseAppendOnlyFixedSizeTree, or \
                                     PrivateDocumentStore elements; use prove_query_v1 instead"
                                        .to_string(),
                                ))
                                .wrap_with_cost(cost);
                            }

                            // V0 proofs do not inject child hashes for
                            // non-empty trees without subqueries.  The node
                            // stays as-is (KVValueHashFeatureType etc.) and
                            // counts as a result.
                            Ok(Element::Tree(_, _))
                            | Ok(Element::SumTree(..))
                            | Ok(Element::BigSumTree(..))
                            | Ok(Element::CountTree(..))
                            | Ok(Element::ProvableCountTree(..))
                            | Ok(Element::CountSumTree(..) | Element::CountBigSumTree(..))
                            | Ok(Element::ProvableCountSumTree(..))
                            | Ok(Element::ProvableSumTree(..) | Element::ProvableBigSumTree(..))
                            | Ok(Element::ProvableCountProvableSumTree(..))
                            | Ok(Element::ProvableCountProvableBigSumTree(..))
                            | Ok(Element::CommitmentTree(..))
                            | Ok(Element::MmrTree(..))
                            | Ok(Element::BulkAppendTree(..))
                            | Ok(Element::DenseAppendOnlyFixedSizeTree(..))
                            | Ok(
                                Element::ProvableSumIndexedTree(..)
                                | Element::ProvableBigSumIndexedTree(..),
                            )
                            | Ok(Element::ProvableCountIndexedTree(..))
                            | Ok(
                                Element::ProvableCountProvableSumIndexedTree(..)
                                | Element::ProvableCountProvableBigSumIndexedTree(..),
                            )
                            | Ok(Element::PrivateDocumentStore(..))
                                if !done_with_results =>
                            {
                                #[cfg(feature = "proof_debug")]
                                {
                                    println!(
                                        "found tree {}, no subquery query is {:?}",
                                        hex_to_ascii(key),
                                        query
                                    );
                                }
                                if let Some(limit) = overall_limit.as_mut() {
                                    *limit -= 1;
                                }
                                has_a_result_at_level |= true;
                            }
                            // todo: transform the unused trees into a Hash or KVHash to make proof
                            // smaller Ok(Element::Tree(..)) if
                            // done_with_results => {     *node =
                            // Node::Hash()     // we are done with the
                            // results, we can modify the proof to alter
                            // }

                            // Backward-references elements activate with
                            // GROVE_V4, which proves through V1; the V0
                            // prover (locked wire format, grove v1/v2)
                            // can never legitimately encounter them.
                            Ok(Element::BidirectionalReference(..))
                            | Ok(Element::ItemWithBackwardsReferences(..))
                            | Ok(Element::SumItemWithBackwardsReferences(..))
                            | Ok(Element::ItemWithSumItemWithBackwardsReferences(..)) => {
                                return Err(Error::NotSupported(
                                    "backward-references elements are not supported in V0 \
                                     proofs; they require GROVE_V4+, which proves through V1"
                                        .to_owned(),
                                ))
                                .wrap_with_cost(cost);
                            }
                            // Explicit: when done_with_results is true, the above guards fail
                            // and we skip. Listed explicitly so adding a new Element variant
                            // produces a compile error here instead of silently dropping it.
                            Ok(Element::Item(..))
                            | Ok(Element::SumItem(..))
                            | Ok(Element::ItemWithSumItem(..))
                            | Ok(Element::Tree(..))
                            | Ok(Element::SumTree(..))
                            | Ok(Element::BigSumTree(..))
                            | Ok(Element::CountTree(..))
                            | Ok(Element::CountSumTree(..) | Element::CountBigSumTree(..))
                            | Ok(Element::ProvableCountTree(..))
                            | Ok(Element::ProvableCountSumTree(..))
                            | Ok(Element::ProvableSumTree(..) | Element::ProvableBigSumTree(..))
                            | Ok(Element::ProvableCountProvableSumTree(..))
                            | Ok(Element::ProvableCountProvableBigSumTree(..))
                            | Ok(Element::CommitmentTree(..))
                            | Ok(Element::MmrTree(..))
                            | Ok(Element::BulkAppendTree(..))
                            | Ok(Element::DenseAppendOnlyFixedSizeTree(..))
                            | Ok(
                                Element::ProvableSumIndexedTree(..)
                                | Element::ProvableBigSumIndexedTree(..),
                            )
                            | Ok(Element::ProvableCountIndexedTree(..))
                            | Ok(
                                Element::ProvableCountProvableSumIndexedTree(..)
                                | Element::ProvableCountProvableBigSumIndexedTree(..),
                            )
                            | Ok(Element::PrivateDocumentStore(..)) => continue,
                            // NonCounted is unwrapped above via into_underlying().
                            Ok(Element::NonCounted(_))
                            | Ok(Element::NotSummed(_))
                            | Ok(Element::NotCountedOrSummed(_)) => {
                                unreachable!("unwrapped above")
                            }
                            Err(e) => {
                                return Err(Error::CorruptedData(format!(
                                    "failed to deserialize element during proof generation: {e}"
                                )))
                                .wrap_with_cost(cost);
                            }
                        }
                    }
                    _ => continue,
                },
                _ => continue,
            }
        }

        if !has_a_result_at_level
            && !done_with_results
            && prove_options.decrease_limit_on_empty_sub_query_result
            && let Some(limit) = overall_limit.as_mut()
        {
            #[cfg(feature = "proof_debug")]
            {
                println!(
                    "no results at level {}",
                    path.iter()
                        .map(|a| hex_to_ascii(a))
                        .collect::<Vec<_>>()
                        .join("/")
                );
            }
            *limit -= 1;
        }

        let mut serialized_merk_proof = Vec::with_capacity(1024);
        encode_into(merk_proof.proof.iter(), &mut serialized_merk_proof);

        Ok(MerkOnlyLayerProof {
            merk_proof: serialized_merk_proof,
            lower_layers,
        })
        .wrap_with_cost(cost)
    }

    /// Generates query proof given a subtree and appends the result to a proof
    /// list
    pub(super) fn generate_merk_proof<'a, S>(
        &self,
        subtree: &'a Merk<S>,
        query_items: &[QueryItem],
        left_to_right: bool,
        limit: Option<u16>,
        grove_version: &GroveVersion,
    ) -> CostResult<ProofWithoutEncodingResult, Error>
    where
        S: StorageContext<'a> + 'a,
    {
        subtree
            .prove_unchecked_query_items(query_items, limit, left_to_right, grove_version)
            .map_ok(|(proof, limit)| ProofWithoutEncodingResult::new(proof, limit))
            .map_err(|e| {
                Error::InternalError(format!(
                    "failed to generate proof for query_items [{}] error is : {}",
                    query_items
                        .iter()
                        .map(|e| e.to_string())
                        .collect::<Vec<_>>()
                        .join(", "),
                    e
                ))
            })
    }

    /// Generate a trunk chunk proof for a tree at the given path.
    ///
    /// This retrieves the top N levels of a count-based tree, returning a proof
    /// that can be verified to obtain a `TrunkQueryResult`.
    ///
    /// # Arguments
    /// * `query` - The path trunk chunk query containing the path and max_depth
    /// * `grove_version` - The grove version for compatibility
    ///
    /// # Returns
    /// A serialized `TrunkChunkProof` that can be verified
    pub fn prove_trunk_chunk(
        &self,
        query: &PathTrunkChunkQuery,
        grove_version: &GroveVersion,
    ) -> CostResult<Vec<u8>, Error> {
        check_grovedb_v0_or_v1_with_cost!(
            "prove_trunk_chunk",
            grove_version
                .grovedb_versions
                .operations
                .proof
                .prove_trunk_chunk
        );
        let mut cost = OperationCost::default();

        let proof = cost_return_on_error!(
            &mut cost,
            self.prove_trunk_chunk_non_serialized(query, grove_version)
        );

        let config = bincode::config::standard()
            .with_big_endian()
            .with_no_limit();
        let encoded_proof = cost_return_on_error_no_add!(
            cost,
            bincode::encode_to_vec(proof, config)
                .map_err(|e| Error::CorruptedData(format!("unable to encode proof {}", e)))
        );

        Ok(encoded_proof).wrap_with_cost(cost)
    }

    /// Generate a trunk chunk proof without serializing.
    ///
    /// Returns a `GroveDBProof` with the standard `LayerProof` hierarchy.
    /// The path is navigated layer by layer, and at the target tree the
    /// merk_proof contains the trunk chunk proof (not a query proof).
    pub fn prove_trunk_chunk_non_serialized(
        &self,
        query: &PathTrunkChunkQuery,
        grove_version: &GroveVersion,
    ) -> CostResult<GroveDBProof, Error> {
        match grove_version
            .grovedb_versions
            .operations
            .proof
            .prove_trunk_chunk_non_serialized
        {
            0 => self.prove_trunk_chunk_non_serialized_v0(query, grove_version),
            1 => self.prove_trunk_chunk_non_serialized_v1(query, grove_version),
            version => Err(Error::VersionError(
                grovedb_version::error::GroveVersionError::UnknownVersionMismatch {
                    method: "prove_trunk_chunk_non_serialized".to_string(),
                    known_versions: vec![0, 1],
                    received: version,
                },
            ))
            .wrap_with_cost(OperationCost::default()),
        }
    }

    /// V0: Generate a trunk chunk proof using MerkOnlyLayerProof.
    fn prove_trunk_chunk_non_serialized_v0(
        &self,
        query: &PathTrunkChunkQuery,
        grove_version: &GroveVersion,
    ) -> CostResult<GroveDBProof, Error> {
        let mut cost = OperationCost::default();

        let tx = self.start_transaction();

        // Build the proof from the target tree back to the root
        // We collect proofs for each layer, then nest them
        let path_slices: Vec<&[u8]> = query.path.iter().map(|p| p.as_slice()).collect();

        // First, generate the trunk proof for the target tree
        let target_tree = cost_return_on_error!(
            &mut cost,
            self.open_transactional_merk_at_path(
                path_slices.as_slice().into(),
                &tx,
                None,
                grove_version
            )
        );

        // Perform the trunk query
        let trunk_result = cost_return_on_error!(
            &mut cost,
            target_tree
                .trunk_query(query.max_depth, query.min_depth, grove_version)
                .map_err(Error::MerkError)
        );

        // Encode the trunk proof ops
        let mut trunk_proof_encoded = Vec::new();
        encode_into(trunk_result.proof.iter(), &mut trunk_proof_encoded);

        // Start with the innermost LayerProof (the trunk proof at target tree)
        let mut current_layer = MerkOnlyLayerProof {
            merk_proof: trunk_proof_encoded,
            lower_layers: BTreeMap::new(),
        };

        // Build nested LayerProofs from inside out (target -> root)
        for i in (0..query.path.len()).rev() {
            let current_path: Vec<&[u8]> = path_slices[..i].to_vec();
            let key = query.path[i].clone();

            // Open the merk at the current path
            let subtree = cost_return_on_error!(
                &mut cost,
                self.open_transactional_merk_at_path(
                    current_path.as_slice().into(),
                    &tx,
                    None,
                    grove_version
                )
            );

            // Generate a proof for the path segment key
            let query_item = QueryItem::Key(key.clone());
            let merk_proof = cost_return_on_error!(
                &mut cost,
                self.generate_merk_proof(&subtree, &[query_item], true, None, grove_version)
            );

            // Encode the merk proof
            let mut encoded_proof = Vec::new();
            encode_into(merk_proof.proof.iter(), &mut encoded_proof);

            // Create the new layer with the current layer as a lower layer
            let mut lower_layers = BTreeMap::new();
            lower_layers.insert(key, current_layer);

            current_layer = MerkOnlyLayerProof {
                merk_proof: encoded_proof,
                lower_layers,
            };
        }

        Ok(GroveDBProof::V0(GroveDBProofV0 {
            root_layer: current_layer,
            prove_options: ProveOptions::default(),
        }))
        .wrap_with_cost(cost)
    }

    /// V1: Generate a trunk chunk proof using LayerProof with ProofBytes::Merk.
    ///
    /// Nearly identical to V0 but uses the V1 proof types (LayerProof,
    /// ProofBytes::Merk, GroveDBProofV1) so the verifier can apply the
    /// stricter combine_hash check that prevents the count==0 forgery.
    fn prove_trunk_chunk_non_serialized_v1(
        &self,
        query: &PathTrunkChunkQuery,
        grove_version: &GroveVersion,
    ) -> CostResult<GroveDBProof, Error> {
        let mut cost = OperationCost::default();

        // Keep chunk rows, their child roots, and ancestor layers on one state.
        let tx = self.start_snapshot_read_transaction();

        let path_slices: Vec<&[u8]> = query.path.iter().map(|p| p.as_slice()).collect();

        // Generate the trunk proof for the target tree
        let target_tree = cost_return_on_error!(
            &mut cost,
            self.open_transactional_merk_at_path(
                path_slices.as_slice().into(),
                &tx,
                None,
                grove_version
            )
        );

        let trunk_result = cost_return_on_error!(
            &mut cost,
            target_tree
                .trunk_query(query.max_depth, query.min_depth, grove_version)
                .map_err(Error::MerkError)
        );

        // Bind every tree / reference row of the chunk to the bytes it
        // carries (#859). A no-op below GROVE_V4.
        let mut trunk_ops = trunk_result.proof;
        cost_return_on_error!(
            &mut cost,
            self.bind_chunk_proof_rows(&mut trunk_ops, path_slices.as_slice(), &tx, grove_version)
        );

        let mut trunk_proof_encoded = Vec::new();
        encode_into(trunk_ops.iter(), &mut trunk_proof_encoded);

        // Start with the innermost LayerProof using ProofBytes::Merk
        let mut current_layer = LayerProof {
            merk_proof: ProofBytes::Merk(trunk_proof_encoded),
            lower_layers: BTreeMap::new(),
        };

        // Build nested LayerProofs from inside out (target -> root)
        for i in (0..query.path.len()).rev() {
            let current_path: Vec<&[u8]> = path_slices[..i].to_vec();
            let key = query.path[i].clone();

            let subtree = cost_return_on_error!(
                &mut cost,
                self.open_transactional_merk_at_path(
                    current_path.as_slice().into(),
                    &tx,
                    None,
                    grove_version
                )
            );

            let query_item = QueryItem::Key(key.clone());
            let merk_proof = cost_return_on_error!(
                &mut cost,
                self.generate_merk_proof(&subtree, &[query_item], true, None, grove_version)
            );

            let mut encoded_proof = Vec::new();
            encode_into(merk_proof.proof.iter(), &mut encoded_proof);

            let mut lower_layers = BTreeMap::new();
            lower_layers.insert(key, current_layer);

            current_layer = LayerProof {
                merk_proof: ProofBytes::Merk(encoded_proof),
                lower_layers,
            };
        }

        Ok(GroveDBProof::V1(GroveDBProofV1 {
            root_layer: current_layer,
        }))
        .wrap_with_cost(cost)
    }

    /// Generate a serialized branch chunk proof.
    ///
    /// Navigates to the specified key in the tree at the given path,
    /// then returns a proof of the subtree rooted at that key.
    /// The proof can be verified against the `Node::Hash` from a trunk query's
    /// terminal node.
    pub fn prove_branch_chunk(
        &self,
        query: &crate::query::PathBranchChunkQuery,
        grove_version: &GroveVersion,
    ) -> CostResult<Vec<u8>, Error> {
        check_grovedb_v0_with_cost!(
            "prove_branch_chunk",
            grove_version
                .grovedb_versions
                .operations
                .proof
                .prove_branch_chunk
        );
        let mut cost = OperationCost::default();

        let branch_result = cost_return_on_error!(
            &mut cost,
            self.prove_branch_chunk_non_serialized(query, grove_version)
        );

        // Encode just the proof ops - the verifier will execute them
        let mut encoded_proof = Vec::new();
        encode_into(branch_result.proof.iter(), &mut encoded_proof);

        Ok(encoded_proof).wrap_with_cost(cost)
    }

    /// Generate a branch chunk proof without serializing.
    ///
    /// Returns a `BranchQueryResult` containing the proof ops and branch root
    /// hash. The `branch_root_hash` should match a `Node::Hash` from the
    /// trunk query's terminal nodes.
    pub fn prove_branch_chunk_non_serialized(
        &self,
        query: &crate::query::PathBranchChunkQuery,
        grove_version: &GroveVersion,
    ) -> CostResult<grovedb_merk::BranchQueryResult, Error> {
        check_grovedb_v0_with_cost!(
            "prove_branch_chunk_non_serialized",
            grove_version
                .grovedb_versions
                .operations
                .proof
                .prove_branch_chunk_non_serialized
        );
        let mut cost = OperationCost::default();

        // Row binding must read the same state as the parent chunk commitment.
        let tx = self.start_snapshot_read_transaction();

        let path_slices: Vec<&[u8]> = query.path.iter().map(|p| p.as_slice()).collect();

        // Open the target tree and perform the branch query
        let target_tree = cost_return_on_error!(
            &mut cost,
            self.open_transactional_merk_at_path(
                path_slices.as_slice().into(),
                &tx,
                None,
                grove_version
            )
        );

        // Perform the branch query - returns BranchQueryResult directly
        let mut branch_result = cost_return_on_error!(
            &mut cost,
            target_tree
                .branch_query(&query.key, query.depth, grove_version)
                .map_err(Error::MerkError)
        );

        // Bind every tree / reference row of the chunk to the bytes it
        // carries (#859). A no-op below GROVE_V4.
        cost_return_on_error!(
            &mut cost,
            self.bind_chunk_proof_rows(
                &mut branch_result.proof,
                path_slices.as_slice(),
                &tx,
                grove_version
            )
        );

        Ok(branch_result).wrap_with_cost(cost)
    }

    // ── V1 Proof Generation (MmrTree / BulkAppendTree support) ──────────

    /// V1: Generates a proof from an already validated query.
    pub(crate) fn prove_query_non_serialized_v1(
        &self,
        validated: &ValidatedPathQuery<'_>,
        prove_options: Option<ProveOptions>,
        grove_version: &GroveVersion,
    ) -> CostResult<GroveDBProof, Error> {
        let path_query = validated.query();
        let mut cost = OperationCost::default();
        let prove_options = prove_options.unwrap_or_default();
        // ONE snapshot for the entire recursive generation: every layer
        // (and the count-offset target check) reads the same committed
        // state, so a concurrent commit cannot yield a proof whose
        // layers do not hash-chain.
        let snapshot_transaction = self.start_snapshot_read_transaction();
        // Test-only seam: lets a regression test land a commit
        // deterministically inside the generation window — after the
        // snapshot, before any layer is generated.
        #[cfg(test)]
        super::prove_test_hooks::AFTER_PROOF_SNAPSHOT.with(|hook| {
            if let Some(hook) = hook.borrow_mut().as_mut() {
                hook();
            }
        });

        if matches!(
            validated.shape(),
            PathQueryShape::CountOffsetPaginated { .. }
        ) {
            // Syntax is already validated. Keep this storage-dependent gate
            // before the zero-limit check to preserve both errors and costs.
            cost_return_on_error!(
                &mut cost,
                self.check_count_offset_target_tree_type(
                    &snapshot_transaction,
                    path_query,
                    grove_version
                )
            );
        }
        if path_query.query.limit == Some(0) {
            return Err(Error::InvalidQuery(
                "proved path queries can not be for limit 0",
            ))
            .wrap_with_cost(cost);
        }

        let mut limit_state = super::V1LimitState::new(path_query.query.limit);

        let root_layer = cost_return_on_error!(
            &mut cost,
            self.prove_subqueries_v1(
                &snapshot_transaction,
                vec![],
                validated,
                &mut limit_state,
                None,
                &prove_options,
                0,
                grove_version
            )
        );

        // A single-path axis read has exactly one answer — the axis
        // descent at the queried path — or, when that path does not
        // exist, the empty answer for its traversal. The generic walk
        // produces no descent in two states that must not be confused:
        //
        //   * the path is ABSENT (a segment is missing, or an empty tree
        //     sits above one). The layers the walk did emit authenticate
        //     that — the parent of the missing segment proves its key
        //     absent through the single-key Merk proof, an empty
        //     ancestor is bound to `NULL_HASH` — and the verifier reads
        //     zero axis layers as the empty answer. "Nothing ranked at
        //     this path yet" is a legitimate answer, so the proof is
        //     handed out;
        //   * the path is PRESENT but names something other than an
        //     indexed tree carrying that axis. No proof can answer an
        //     axis read there, so generation fails rather than handing
        //     out a proof the verifier can only reject.
        //
        // Told apart against the same snapshot the proof was built
        // from. A rank-of-key read has no empty answer (the key has no
        // rank in a tree that does not exist), so it fails over an
        // absent path exactly as the trusted read does.
        //
        // Branched axis reads are deliberately excluded: an absent
        // branch key legitimately produces no descent, and its absence
        // is what the branching-level Merk proof authenticates.
        if let PathQueryShape::AxisRead { axis } = validated.shape() {
            fn count_axis_descents(layer: &LayerProof) -> usize {
                usize::from(matches!(
                    layer.merk_proof,
                    ProofBytes::IndexedTreeAxisDescent(_)
                )) + layer
                    .lower_layers
                    .values()
                    .map(count_axis_descents)
                    .sum::<usize>()
            }
            match count_axis_descents(&root_layer) {
                1 => {}
                0 => {
                    let path_present = cost_return_on_error!(
                        &mut cost,
                        self.path_is_present(
                            &path_query.path,
                            &snapshot_transaction,
                            grove_version
                        )
                    );
                    if path_present {
                        return Err(Error::InvalidPath(
                            "a single-path axis read must produce exactly one axis descent \
                             at the queried path, but the walk produced 0 — the path is \
                             present but does not lead to an indexed tree carrying that axis"
                                .to_string(),
                        ))
                        .wrap_with_cost(cost);
                    }
                    if matches!(axis.traversal, AxisTraversal::RankOfKey { .. }) {
                        return Err(Error::PathKeyNotFound(
                            "indexed-axis rank: the queried path does not exist, so the key \
                             has no rank"
                                .to_string(),
                        ))
                        .wrap_with_cost(cost);
                    }
                }
                descents => {
                    return Err(Error::InvalidPath(format!(
                        "a single-path axis read must produce exactly one axis descent at \
                         the queried path, but the walk produced {descents}"
                    )))
                    .wrap_with_cost(cost);
                }
            }
        }

        Ok(GroveDBProof::V1(GroveDBProofV1 { root_layer })).wrap_with_cost(cost)
    }

    /// Whether `path` leads to a present element, read under
    /// `transaction`. `false` as soon as a segment is missing —
    /// including below an empty tree, whose (empty) Merk holds no key —
    /// which is exactly the state whose absence the generic proof walk
    /// authenticates. A present non-tree element part-way down the path
    /// counts as present: nothing can be absent below it, and the walk
    /// surfaces it as a row the verifier refuses rather than reads as
    /// absence. Mirrors the trusted reader's chain probe, so the
    /// prover's "absent path" and the reader's agree.
    fn path_is_present(
        &self,
        path: &[Vec<u8>],
        transaction: &Transaction,
        grove_version: &GroveVersion,
    ) -> CostResult<bool, Error> {
        let mut cost = OperationCost::default();
        let mut resolved: Vec<&[u8]> = Vec::with_capacity(path.len());
        for segment in path {
            let present = cost_return_on_error!(
                &mut cost,
                self.get_raw_optional(
                    SubtreePath::from(resolved.as_slice()),
                    segment,
                    Some(transaction),
                    grove_version,
                )
            );
            match present {
                None => return Ok(false).wrap_with_cost(cost),
                Some(element) if !element.is_any_tree() => return Ok(true).wrap_with_cost(cost),
                Some(_) => resolved.push(segment.as_slice()),
            }
        }
        Ok(true).wrap_with_cost(cost)
    }

    /// Compute the 32-byte secondary attestation that an indexed-tree element
    /// commits to as the third input of its parent's `combine_hash_three`.
    ///
    /// PCIT / PSIT attest with their single secondary Merk's root hash; PCPSIT
    /// attests with the `axes_digest` over every configured axis's secondary
    /// root hash (`NULL_HASH` for an empty axis), exactly as the insert commit
    /// path composes it.
    ///
    /// `indexed_path` is the path OF the indexed primary (i.e. the parent path
    /// with the element's key already pushed).
    fn indexed_secondary_attestation(
        &self,
        element: &Element,
        indexed_path: &[&[u8]],
        transaction: &Transaction,
        grove_version: &GroveVersion,
    ) -> CostResult<grovedb_merk::CryptoHash, Error> {
        let mut cost = OperationCost::default();
        let subtree_path: grovedb_path::SubtreePath<&[u8]> = indexed_path.into();

        let single_axis = match element {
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
            _ => None,
        };

        if let Some((axis, secondary_root_key)) = single_axis {
            let secondary_merk = cost_return_on_error!(
                &mut cost,
                self.open_indexed_secondary_at_path(
                    subtree_path,
                    axis,
                    secondary_root_key,
                    transaction,
                    None,
                    grove_version,
                )
            );
            let (secondary_root, _, _) = cost_return_on_error!(
                &mut cost,
                secondary_merk
                    .root_hash_key_and_aggregate_data()
                    .map_err(Error::MerkError)
            );
            return Ok(secondary_root).wrap_with_cost(cost);
        }

        let (Element::ProvableCountProvableSumIndexedTree(_, _, _, axes, _)
        | Element::ProvableCountProvableBigSumIndexedTree(_, _, _, axes, _)) = element
        else {
            return Err(Error::CorruptedCodeExecution(
                "indexed_secondary_attestation called with a non-indexed element",
            ))
            .wrap_with_cost(cost);
        };

        let mut axis_hashes: Vec<(u8, grovedb_merk::CryptoHash)> = Vec::with_capacity(axes.len());
        for (tag, secondary_root_key) in axes.iter() {
            let axis = cost_return_on_error_no_add!(
                cost,
                grovedb_element::indexed::IndexAxis::try_from_tag(*tag).map_err(|e| {
                    Error::CorruptedData(format!("invalid axis tag in PCPSIT during proof: {e}"))
                })
            );
            let secondary_merk = cost_return_on_error!(
                &mut cost,
                self.open_indexed_secondary_at_path(
                    indexed_path.into(),
                    axis,
                    secondary_root_key.clone(),
                    transaction,
                    None,
                    grove_version,
                )
            );
            let (secondary_root, _, _) = cost_return_on_error!(
                &mut cost,
                secondary_merk
                    .root_hash_key_and_aggregate_data()
                    .map_err(Error::MerkError)
            );
            axis_hashes.push((*tag, secondary_root));
        }

        Ok(grovedb_merk::tree::axes_digest(&axis_hashes).unwrap_add_cost(&mut cost))
            .wrap_with_cost(cost)
    }

    /// V1 version of prove_subqueries that returns `LayerProof` and handles
    /// MmrTree/BulkAppendTree elements with type-specific proofs.
    ///
    /// `inherited_instance` is the remaining budget of the enclosing
    /// per-instance limit chain (`Query::limit`) — `None` above the
    /// query root and everywhere on queries without per-instance
    /// limits. Each frame `min`-combines it with its own layer query's
    /// limit; every result row this subtree charges is reported through
    /// `limit_state.consumed_rows`, from which the caller settles its
    /// own frame budget.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prove_subqueries_v1(
        &self,
        transaction: &Transaction,
        path: Vec<&[u8]>,
        validated: &ValidatedPathQuery<'_>,
        limit_state: &mut super::V1LimitState,
        inherited_instance: Option<u16>,
        prove_options: &ProveOptions,
        current_depth: usize,
        grove_version: &GroveVersion,
    ) -> CostResult<LayerProof, Error> {
        let path_query = validated.query();
        let mut cost = OperationCost::default();

        if current_depth > super::MAX_PROOF_DEPTH {
            return Err(Error::InvalidInput(
                "proof generation exceeded maximum depth limit",
            ))
            .wrap_with_cost(cost);
        }

        let query = cost_return_on_error_no_add!(
            cost,
            path_query
                .query_items_at_path(path.as_slice(), grove_version)
                .and_then(|query_items| {
                    query_items.ok_or_else(|| {
                        Error::CorruptedPath(format!(
                            "prove subqueries v1: path {} should be part of path_query {}",
                            path.iter()
                                .map(|a| hex_to_ascii(a))
                                .collect::<Vec<_>>()
                                .join("/"),
                            path_query
                        ))
                    })
                })
        );

        // This frame's per-instance budget: fresh for this subtree,
        // bounded by every enclosing cap. `None` throughout on queries
        // without per-instance limits.
        let mut frame_instance =
            super::V1LimitState::min_caps(inherited_instance, query.instance_limit);

        let subtree = cost_return_on_error!(
            &mut cost,
            self.open_transactional_merk_at_path(
                path.as_slice().into(),
                transaction,
                None,
                grove_version
            )
        );

        let limit = if path.len() < path_query.path.len() {
            None
        } else if matches!(query.has_subquery, HasSubquery::NoSubquery) {
            // Pure terminal layer: its merk rows ARE the result rows,
            // so the tighter of the global and instance budgets bounds
            // what the merk walk needs to emit.
            limit_state.effective_layer_limit(frame_instance)
        } else {
            // The layer has subquery branches: the instance chain
            // budgets descendant ROWS, not children, so it must not
            // truncate which children the merk walk emits — an empty
            // child consumes no instance budget, and a later populated
            // child may still owe rows. Only the global budget (whose
            // empty-layer charge keeps it aligned with truncation)
            // bounds this walk; instance caps bound each descent's own
            // layers and stop further descents via `done_with_results`.
            // Which keys the instance budget needed is known once the
            // descents have run: `truncate_instance_capped_layer` then
            // hides the rest (from GROVE_V5).
            limit_state.global
        };
        // Read before the walk: the budget's value changes as rows are
        // charged, whether the frame has one does not. The verifier
        // derives the same flag.
        let capped_subquery_layer =
            frame_instance.is_some() && !matches!(query.has_subquery, HasSubquery::NoSubquery);

        if let Some(offset) = query.instance_offset {
            return self
                .prove_local_count_offset_layer_v1(
                    &subtree,
                    &path,
                    offset,
                    &query.items[0],
                    query.left_to_right,
                    limit_state,
                    &mut frame_instance,
                    transaction,
                    prove_options,
                    grove_version,
                )
                .add_cost(cost);
        }
        let local_offsets_present = validated.has_local_offsets();

        // Shape validation fixed the aggregate family and terminal depth.
        // The merk primitives still enforce the actual tree's eligibility.
        if let Some((kind, inner_range)) = validated.aggregate_at_depth(path.len()) {
            let ops = match kind {
                AggregateKind::Count => {
                    let (ops, _) = cost_return_on_error!(
                        &mut cost,
                        subtree
                            .prove_aggregate_count_on_range(inner_range, grove_version)
                            .map_err(Error::MerkError)
                    );
                    ops
                }
                // The same query runs on a tree of either sum width: a
                // `ProvableCountProvableBigSumTree` or a `ProvableBigSumTree`
                // is proved by the wide primitive, with its own proof nodes,
                // and every other tree by the narrow one, which refuses the
                // tree types it cannot serve.
                AggregateKind::Sum
                    if matches!(
                        subtree.tree_type,
                        grovedb_merk::TreeType::ProvableCountProvableBigSumTree
                            | grovedb_merk::TreeType::ProvableBigSumTree
                    ) =>
                {
                    let (ops, _) = cost_return_on_error!(
                        &mut cost,
                        subtree
                            .prove_aggregate_big_sum_on_range(inner_range, grove_version)
                            .map_err(|e| Error::CorruptedData(format!(
                                "prove_aggregate_big_sum_on_range failed: {}",
                                e
                            )))
                    );
                    ops
                }
                AggregateKind::CountAndSum
                    if subtree.tree_type
                        == grovedb_merk::TreeType::ProvableCountProvableBigSumTree =>
                {
                    let (ops, _, _) = cost_return_on_error!(
                        &mut cost,
                        subtree
                            .prove_aggregate_count_and_big_sum_on_range(inner_range, grove_version)
                            .map_err(|e| Error::CorruptedData(format!(
                                "prove_aggregate_count_and_big_sum_on_range failed: {}",
                                e
                            )))
                    );
                    ops
                }
                AggregateKind::Sum => {
                    let (ops, _) = cost_return_on_error!(
                        &mut cost,
                        subtree
                            .prove_aggregate_sum_on_range(inner_range, grove_version)
                            .map_err(|e| Error::CorruptedData(format!(
                                "prove_aggregate_sum_on_range failed: {}",
                                e
                            )))
                    );
                    ops
                }
                AggregateKind::CountAndSum => {
                    let (ops, _, _) = cost_return_on_error!(
                        &mut cost,
                        subtree
                            .prove_aggregate_count_and_sum_on_range(inner_range, grove_version)
                            .map_err(|e| Error::CorruptedData(format!(
                                "prove_aggregate_count_and_sum_on_range failed: {}",
                                e
                            )))
                    );
                    ops
                }
            };
            let mut serialized = Vec::with_capacity(128);
            encode_into(ops.iter(), &mut serialized);
            return Ok(LayerProof {
                merk_proof: ProofBytes::Merk(serialized),
                lower_layers: BTreeMap::new(),
            })
            .wrap_with_cost(cost);
        }

        // Fail closed if the shape grammar and the terminal-depth
        // arithmetic above ever diverge: an aggregate item reaching the
        // ordinary walk would be proven as its inner plain range —
        // an element proof where an aggregate op stream was requested.
        // Unreachable for every shape `classify` accepts today.
        if query.items.iter().any(|item| {
            item.is_aggregate_count_on_range()
                || item.is_aggregate_sum_on_range()
                || item.is_aggregate_count_and_sum_on_range()
        }) {
            return Err(Error::CorruptedCodeExecution(
                "an aggregate query item reached a proof layer outside the validated aggregate \
                 terminal",
            ))
            .wrap_with_cost(cost);
        }

        // Count-offset paginated short-circuit (v1 path). Mirror of the
        // aggregate-count/sum branches. Only fires at the leaf level
        // (path is the full path_query.path) and only when the caller
        // requested a non-zero offset on a syntactically-eligible query.
        // The tree-type check happens here — the syntactic gate at the
        // top entry already ran, so a mismatched tree type is a
        // hard-error case (the caller asked for count-offset pagination
        // against something that isn't a count tree).
        if path.len() == path_query.path.len()
            && let PathQueryShape::CountOffsetPaginated { inner } = validated.shape()
        {
            return self
                .prove_count_offset_layer_v1(
                    &subtree,
                    &path,
                    path_query,
                    inner,
                    query.left_to_right,
                    limit_state,
                    &mut frame_instance,
                    grove_version,
                )
                .add_cost(cost);
        }

        // Aggregate terminals need a descent even when their host is empty:
        // their answer is an authenticated zero, not an empty-tree element.
        let aggregate_kind = validated.shape().aggregate_kind();
        let is_aggregate_count_query = aggregate_kind == Some(AggregateKind::Count);
        let is_aggregate_sum_query = aggregate_kind == Some(AggregateKind::Sum);
        let is_aggregate_count_and_sum_query = aggregate_kind == Some(AggregateKind::CountAndSum);
        // Whether the empty aggregate trees this layer routes through are
        // descended into: only when they are the aggregate terminal itself
        // (the children of this layer sit one level down), where the
        // aggregate short-circuit answers an empty Merk with an
        // authenticated zero. Above the terminal there is nothing below to
        // prove, and a descent would reach an ordinary layer over an empty
        // Merk, which has no Merk proof ("Cannot create proof for empty
        // tree"); such a tree is proved in its parent layer with no lower
        // layer instead, as an empty tree of any other type is, its value
        // hash binding it to the empty child root (`NULL_HASH`). Only the
        // three empty-host arms below read it.
        let descends_into_empty_aggregate_tree =
            aggregate_kind.is_some() && validated.aggregate_at_depth(path.len() + 1).is_some();

        // `query.left_to_right` is used verbatim, synthesized levels
        // included: this is the definition of the layer's op family, and
        // changing it would change proof bytes. The verifier is the side
        // that cannot reproduce this value — a subset query does not know
        // what the generating query was — so for a synthesized one-key
        // level it reads the orientation back off the op family instead.
        // See `SinglePathSubquery::synthesized_path_component`.
        let mut merk_proof = cost_return_on_error!(
            &mut cost,
            self.generate_merk_proof(
                &subtree,
                &query.items,
                query.left_to_right,
                limit,
                grove_version
            )
        );

        let mut lower_layers = BTreeMap::new();
        let mut has_a_result_at_level = false;
        let mut done_with_results = false;
        // The first op the walk reaches with a spent INSTANCE budget: every
        // row before it was processed (the budget is spent by a row, so the
        // global budget had not ended the walk earlier), and nothing from it
        // on is owed to this frame.
        let mut first_op_past_the_instance_budget = None;

        for (op_index, op) in merk_proof.proof.iter_mut().enumerate() {
            done_with_results |= limit_state.is_exhausted(frame_instance);
            if frame_instance == Some(0) && first_op_past_the_instance_budget.is_none() {
                first_op_past_the_instance_budget = Some(op_index);
            }
            // Mirror generate.rs's first ref-rewriting loop — preserve
            // ProvableSumTree special nodes too, plus the dual-axis
            // KVCountSum used by ProvableCountProvableSumTree (PCPS)
            // for Items. Without the KVCountSum arm here a PCPS Item
            // would be rewritten back to Node::KV by the Item handler
            // below, destroying the dual-axis hash binding.
            let should_preserve_node_type = matches!(
                op,
                Op::Push(Node::KVValueHashFeatureType(..))
                    | Op::PushInverted(Node::KVValueHashFeatureType(..))
                    | Op::Push(Node::KVCount(..))
                    | Op::PushInverted(Node::KVCount(..))
                    | Op::Push(Node::KVSum(..))
                    | Op::PushInverted(Node::KVSum(..))
                    | Op::Push(Node::KVBigSum(..))
                    | Op::PushInverted(Node::KVBigSum(..))
                    | Op::Push(Node::KVCountSum(..))
                    | Op::PushInverted(Node::KVCountSum(..))
                    | Op::Push(Node::KVCountBigSum(..))
                    | Op::PushInverted(Node::KVCountBigSum(..))
            );
            let count_for_ref = match op {
                Op::Push(Node::KVValueHashFeatureType(_, _, _, ft))
                | Op::PushInverted(Node::KVValueHashFeatureType(_, _, _, ft)) => match ft {
                    // `ProvableCountSumTree` hashes via `node_hash_with_count`
                    // (only PCPS binds the sum in), so its references need the
                    // COUNT just as a `ProvableCountTree`'s do. Without this
                    // arm they downgraded to the aggregateless
                    // `KVRefValueHash` and the host's node hash could not be
                    // reconstructed — the proof verified nowhere.
                    TreeFeatureType::ProvableCountedMerkNode(count)
                    | TreeFeatureType::ProvableCountedSummedMerkNode(count, _) => Some(*count),
                    _ => None,
                },
                _ => None,
            };
            let sum_for_ref = match op {
                Op::Push(Node::KVValueHashFeatureType(_, _, _, ft))
                | Op::PushInverted(Node::KVValueHashFeatureType(_, _, _, ft)) => match ft {
                    TreeFeatureType::ProvableSummedMerkNode(sum) => Some(*sum),
                    _ => None,
                },
                _ => None,
            };
            // Mirror of the v1 loop above: extract BOTH count and sum for
            // dual-axis (PCPS) references so we can emit
            // `KVRefValueHashCountSum` instead of downgrading to a
            // single-axis or aggregateless ref node.
            let count_sum_for_ref = match op {
                Op::Push(Node::KVValueHashFeatureType(_, _, _, ft))
                | Op::PushInverted(Node::KVValueHashFeatureType(_, _, _, ft)) => match ft {
                    TreeFeatureType::ProvableCountedAndProvableSummedMerkNode(count, sum) => {
                        Some(CountSumForRef::Sum(*count, *sum))
                    }
                    TreeFeatureType::ProvableCountedAndProvableBigSummedMerkNode(count, sum) => {
                        Some(CountSumForRef::BigSum(*count, *sum))
                    }
                    TreeFeatureType::ProvableBigSummedMerkNode(sum) => {
                        Some(CountSumForRef::BigSumOnly(*sum))
                    }
                    _ => None,
                },
                _ => None,
            };

            // Merk emits references with their stored combined value hash.
            // Preserve it before replacing the node with a resolved payload.
            let committed_value_hash = match op {
                Op::Push(Node::KVValueHash(_, _, hash))
                | Op::PushInverted(Node::KVValueHash(_, _, hash))
                | Op::Push(Node::KVValueHashFeatureType(_, _, hash, _))
                | Op::PushInverted(Node::KVValueHashFeatureType(_, _, hash, _)) => Some(*hash),
                _ => None,
            };

            match op {
                Op::Push(node) | Op::PushInverted(node) => match node {
                    // A FILLER bidirectional-reference row (past the limit)
                    // is still rewritten into its bound KVRefValueHash shape:
                    // the rewrite is node-hash-neutral, and the strict V1
                    // verifier rejects raw bidirectional bytes in
                    // trusted-value results — a truncated window can still
                    // count such a row as in range.
                    Node::KV(key, value)
                    | Node::KVValueHash(key, value, ..)
                    | Node::KVCount(key, value, _)
                    | Node::KVSum(key, value, _)
                    | Node::KVBigSum(key, value, _)
                    | Node::KVCountBigSum(key, value, ..)
                    | Node::KVCountSum(key, value, ..)
                    | Node::KVValueHashFeatureType(key, value, ..)
                        if done_with_results
                            && matches!(
                                grovedb_element::ElementType::from_serialized_value(value)
                                    .map(|et| et.base()),
                                Ok(grovedb_element::ElementType::BidirectionalReference)
                            ) =>
                    {
                        *node = cost_return_on_error!(
                            &mut cost,
                            self.rewrite_filler_bidirectional_row_v1(
                                key,
                                value,
                                &path,
                                count_for_ref,
                                sum_for_ref,
                                count_sum_for_ref,
                                grove_version,
                            )
                        );
                    }
                    Node::KV(key, value)
                    | Node::KVValueHash(key, value, ..)
                    | Node::KVCount(key, value, _)
                    | Node::KVSum(key, value, _)
                    | Node::KVBigSum(key, value, _)
                    | Node::KVCountBigSum(key, value, ..)
                    | Node::KVCountSum(key, value, ..)
                    | Node::KVValueHashFeatureType(key, value, ..)
                        if !done_with_results =>
                    {
                        // Look through NonCounted: dispatch on inner type.
                        // The serialized `value` (which is what's hashed in
                        // the proof) keeps its wrapper byte either way.
                        let elem =
                            Element::deserialize(value, grove_version).map(|e| e.into_underlying());
                        if let (true, Ok(element)) = (local_offsets_present, &elem) {
                            cost_return_on_error_no_add!(
                                cost,
                                path_query.validate_local_offset_host(
                                    &path,
                                    key,
                                    element,
                                    grove_version
                                )
                            );
                        }
                        // Normalize a bidirectional reference to its plain
                        // reference shape: proof-wise both resolve the same
                        // way. A bidirectional reference's self-hash slot in
                        // KVRefValueHash* nodes is the hash of its bytes
                        // with the referrer list emptied (not H(stored
                        // bytes)) — capture it here, before normalization
                        // discards the distinction.
                        let mut reference_self_hash_override = None;
                        // A bidirectional edge's declared max_hop bounds
                        // proof dereferencing exactly like reads (plain
                        // references keep their historical global budget).
                        let mut bidi_max_hop = None;
                        let elem = match elem {
                            Ok(ref e @ Element::BidirectionalReference(..)) => {
                                reference_self_hash_override = Some(cost_return_on_error!(
                                    &mut cost,
                                    e.logical_value_hash(grove_version).map_err(Error::from)
                                ));
                                let Ok(Element::BidirectionalReference(reference, reference_flags)) =
                                    elem
                                else {
                                    unreachable!("checked above");
                                };
                                bidi_max_hop = reference.max_hop;
                                Ok(Element::Reference(
                                    reference.forward_reference_path,
                                    reference.max_hop,
                                    reference_flags,
                                ))
                            }
                            other => other,
                        };
                        // Whether the query goes below this key. Every tree arm that
                        // descends is guarded on it, so a tree it does not descend
                        // into falls through to the arms that prove it as a result
                        // row (`proof.subquery_descent_on_key`).
                        let descends = match &elem {
                            Ok(element) if element.is_any_tree() => cost_return_on_error_no_add!(
                                cost,
                                Self::query_descends_on_key(
                                    path_query,
                                    &query,
                                    &path,
                                    key,
                                    grove_version
                                )
                            ),
                            _ => false,
                        };
                        match elem {
                            // `ReferenceWithSumItem` shares this proof path
                            // with `Reference` — both produce a
                            // KVRefValueHash{,Count} node with the
                            // dereferenced target's serialized bytes.
                            //
                            // Select the target bytes by the node's existing
                            // commitment, not the current GroveVersion: a V4
                            // reader may encounter V3 direct-written references
                            // that bind the unwrapped terminal.
                            Ok(Element::Reference(reference_path, ..))
                            | Ok(Element::ReferenceWithSumItem(reference_path, ..)) => {
                                *node = cost_return_on_error!(
                                    &mut cost,
                                    self.rewrite_reference_row_v1(
                                        key,
                                        value,
                                        reference_path,
                                        &path,
                                        bidi_max_hop,
                                        reference_self_hash_override,
                                        committed_value_hash,
                                        count_for_ref,
                                        sum_for_ref,
                                        count_sum_for_ref,
                                        None,
                                        false,
                                        grove_version,
                                    )
                                );
                                limit_state.charge_row_with_instance(&mut frame_instance);
                                has_a_result_at_level |= true;
                            }
                            Ok(Element::ItemWithBackwardsReferences(..))
                            | Ok(Element::SumItemWithBackwardsReferences(..))
                            | Ok(Element::ItemWithSumItemWithBackwardsReferences(..))
                                if !done_with_results =>
                            {
                                // Merk already emitted the value-carrying
                                // node holding the bytes with the referrer
                                // list emptied, which hash to the node's
                                // value hash; only result bookkeeping
                                // remains here.
                                limit_state.charge_row_with_instance(&mut frame_instance);
                                has_a_result_at_level |= true;
                            }
                            Ok(Element::Item(..))
                            | Ok(Element::SumItem(..))
                            | Ok(Element::ItemWithSumItem(..))
                                if !done_with_results =>
                            {
                                if !should_preserve_node_type {
                                    *node = Node::KV(key.to_owned(), value.to_owned());
                                }
                                limit_state.charge_row_with_instance(&mut frame_instance);
                                has_a_result_at_level |= true;
                            }

                            // Sum-budget read of a merk-backed tree: the
                            // query node governing this element carries
                            // ReadMode::SumBudget, so the layer carries a
                            // sum-budget window — an ordinary Merk proof
                            // over exactly the window the budget walk
                            // scanned — instead of a key-selection
                            // descent. Matched before every other tree arm
                            // so the shape can never be silently served as
                            // a plain descent.
                            Ok(ref elem)
                                if !done_with_results && {
                                    let mut lower_path = path.clone();
                                    lower_path.push(key.as_slice());
                                    path_query.sum_budget_read_at_path(&lower_path).is_some()
                                } =>
                            {
                                use grovedb_merk::element::tree_type::ElementTreeTypeExtensions;

                                if matches!(
                                    elem,
                                    Element::MmrTree(..)
                                        | Element::BulkAppendTree(..)
                                        | Element::DenseAppendOnlyFixedSizeTree(..)
                                        | Element::CommitmentTree(..)
                                ) || elem.tree_type().is_none()
                                {
                                    return Err(Error::NotSupported(
                                        "sum-budget reads target merk-backed trees; the query \
                                         path names a different element kind"
                                            .to_string(),
                                    ))
                                    .wrap_with_cost(cost);
                                }
                                if grove_version
                                    .grovedb_versions
                                    .operations
                                    .proof
                                    .sum_budget_in_v1_envelope
                                    != 1
                                {
                                    return Err(Error::NotSupported(
                                        "sum-budget windows in the V1 proof envelope are not \
                                         emitted at this grove version"
                                            .to_string(),
                                    ))
                                    .wrap_with_cost(cost);
                                }

                                let mut lower_path = path.clone();
                                lower_path.push(key.as_slice());
                                let payload = cost_return_on_error!(
                                    &mut cost,
                                    self.build_sum_budget_window_payload(
                                        &lower_path,
                                        path_query,
                                        transaction,
                                        grove_version,
                                    )
                                );
                                let payload_bytes =
                                    cost_return_on_error_no_add!(cost, payload.encode_canonical());
                                lower_layers.insert(
                                    key.clone(),
                                    LayerProof {
                                        merk_proof:
                                            crate::operations::proof::ProofBytes::SumBudgetWindow(
                                                payload_bytes,
                                            ),
                                        lower_layers: Default::default(),
                                    },
                                );
                                has_a_result_at_level |= true;
                            }

                            // MmrTree with subquery → generate MMR proof
                            // root_key is always None for MmrTree (no child Merk data)
                            Ok(Element::MmrTree(mmr_size, _))
                                if !done_with_results
                                    && descends =>
                            {
                                let mut lower_path = path.clone();
                                lower_path.push(key.as_slice());
                                let layer_proof = cost_return_on_error!(
                                    &mut cost,
                                    self.prove_non_merk_lower_layer_v1(
                                        NonMerkLowerLayer::Mmr { mmr_size },
                                        &lower_path,
                                        path_query,
                                        limit_state,
                                        &mut frame_instance,
                                        transaction,
                                        grove_version,
                                    )
                                );
                                has_a_result_at_level |= true;
                                lower_layers.insert(key.clone(), layer_proof);
                            }

                            // BulkAppendTree with subquery → generate BulkAppend proof
                            // root_key is always None for BulkAppendTree (no child Merk data)
                            Ok(Element::BulkAppendTree(total_count, chunk_power, _))
                                if !done_with_results
                                    && descends =>
                            {
                                let mut lower_path = path.clone();
                                lower_path.push(key.as_slice());
                                let layer_proof = cost_return_on_error!(
                                    &mut cost,
                                    self.prove_non_merk_lower_layer_v1(
                                        NonMerkLowerLayer::BulkAppend { total_count, chunk_power },
                                        &lower_path,
                                        path_query,
                                        limit_state,
                                        &mut frame_instance,
                                        transaction,
                                        grove_version,
                                    )
                                );
                                has_a_result_at_level |= true;
                                lower_layers.insert(key.clone(), layer_proof);
                            }

                            // DenseAppendOnlyFixedSizeTree with subquery → generate
                            // dense tree proof
                            Ok(Element::DenseAppendOnlyFixedSizeTree(
                                dense_count,
                                dense_height,
                                _,
                            )) if !done_with_results
                                && descends =>
                            {
                                let mut lower_path = path.clone();
                                lower_path.push(key.as_slice());
                                let layer_proof = cost_return_on_error!(
                                    &mut cost,
                                    self.prove_non_merk_lower_layer_v1(
                                        NonMerkLowerLayer::Dense { dense_count, dense_height },
                                        &lower_path,
                                        path_query,
                                        limit_state,
                                        &mut frame_instance,
                                        transaction,
                                        grove_version,
                                    )
                                );
                                has_a_result_at_level |= true;
                                lower_layers.insert(key.clone(), layer_proof);
                            }

                            // CommitmentTree with subquery → generate proof
                            // that includes sinsemilla_root for anchor binding
                            Ok(Element::CommitmentTree(total_count, chunk_power, _))
                                if !done_with_results
                                    && descends =>
                            {
                                let mut lower_path = path.clone();
                                lower_path.push(key.as_slice());
                                let layer_proof = cost_return_on_error!(
                                    &mut cost,
                                    self.prove_non_merk_lower_layer_v1(
                                        NonMerkLowerLayer::Commitment { total_count, chunk_power },
                                        &lower_path,
                                        path_query,
                                        limit_state,
                                        &mut frame_instance,
                                        transaction,
                                        grove_version,
                                    )
                                );
                                has_a_result_at_level |= true;
                                lower_layers.insert(key.clone(), layer_proof);
                            }

                            // PrivateDocumentStore with subquery: a store's
                            // data is its bulk append tree, stored exactly as a
                            // BulkAppendTree's, so the layer is the bulk proof;
                            // the verifier binds its root through the store's
                            // committed config, which the element carries.
                            // Gated (`private_document_store.range_proof`), so
                            // a version without it still refuses.
                            Ok(Element::PrivateDocumentStore(total_count, _, chunk_power, _))
                                if !done_with_results
                                    && descends =>
                            {
                                if grove_version
                                    .grovedb_versions
                                    .operations
                                    .private_document_store
                                    .range_proof
                                    != 1
                                {
                                    return Err(Error::NotSupported(
                                        "V1 proofs do not support subqueries into \
                                         PrivateDocumentStore elements at this grove version"
                                            .to_string(),
                                    ))
                                    .wrap_with_cost(cost);
                                }
                                let mut lower_path = path.clone();
                                lower_path.push(key.as_slice());
                                let layer_proof = cost_return_on_error!(
                                    &mut cost,
                                    self.prove_non_merk_lower_layer_v1(
                                        NonMerkLowerLayer::PrivateDocumentStore {
                                            total_count,
                                            chunk_power,
                                        },
                                        &lower_path,
                                        path_query,
                                        limit_state,
                                        &mut frame_instance,
                                        transaction,
                                        grove_version,
                                    )
                                );
                                has_a_result_at_level |= true;
                                lower_layers.insert(key.clone(), layer_proof);
                            }

                            // Axis-ordered read of an indexed tree: the
                            // query node governing this element carries
                            // ReadMode::Axis, so instead of descending the
                            // primary the layer carries an axis-descent
                            // payload — a proof over the queried per-axis
                            // secondary. Matched before the primary-descent
                            // arms below so an axis read can never be
                            // silently served as a primary descent; matches
                            // empty primaries too (the payload commits
                            // NULL_HASH roots naturally).
                            Ok(Element::ProvableCountIndexedTree(..))
                            | Ok(Element::ProvableSumIndexedTree(..) | Element::ProvableBigSumIndexedTree(..))
                            | Ok(Element::ProvableCountProvableSumIndexedTree(..) | Element::ProvableCountProvableBigSumIndexedTree(..))
                                if !done_with_results && {
                                    let mut lower_path = path.clone();
                                    lower_path.push(key.as_slice());
                                    path_query.axis_read_at_path(&lower_path).is_some()
                                } =>
                            {
                                let mut lower_path = path.clone();
                                lower_path.push(key.as_slice());
                                let Some(axis_query) = path_query.axis_read_at_path(&lower_path)
                                else {
                                    return Err(Error::CorruptedCodeExecution(
                                        "axis read vanished between the match guard and the arm",
                                    ))
                                    .wrap_with_cost(cost);
                                };

                                // The axis descent is a GROVE_V4 envelope
                                // capability; older versions refuse to emit
                                // it, mirroring the verifier-side gate.
                                if grove_version
                                    .grovedb_versions
                                    .operations
                                    .proof
                                    .axis_descent_in_v1_envelope
                                    != 1
                                {
                                    return Err(Error::NotSupported(
                                        "axis-ordered descents in the V1 proof envelope are \
                                         not emitted at this grove version"
                                            .to_string(),
                                    ))
                                    .wrap_with_cost(cost);
                                }

                                let payload_batch = grovedb_storage::StorageBatch::new();
                                let lower_subtree_path: grovedb_path::SubtreePath<&[u8]> =
                                    lower_path.as_slice().into();
                                let payload = cost_return_on_error!(
                                    &mut cost,
                                    self.build_axis_descent_payload(
                                        lower_subtree_path,
                                        axis_query,
                                        transaction,
                                        &payload_batch,
                                        grove_version,
                                    )
                                );
                                let payload_bytes =
                                    cost_return_on_error_no_add!(cost, payload.encode_canonical());
                                lower_layers.insert(
                                    key.clone(),
                                    LayerProof {
                                        merk_proof:
                                            crate::operations::proof::ProofBytes::IndexedTreeAxisDescent(
                                                payload_bytes,
                                            ),
                                        lower_layers: Default::default(),
                                    },
                                );
                                has_a_result_at_level |= true;
                            }

                            // Subquery into CountIndexedTree: descend into
                            // the primary like a regular tree, then wrap
                            // the resulting Merk proof bytes with a 32-byte
                            // attestation of the cidx's secondary root
                            // hash. The verifier consumes
                            // ProofBytes::CountIndexedTree(secondary ‖
                            // primary_proof) and chains via
                            // combine_hash_three at this layer. Callers who
                            // want secondary-ordered output should use an
                            // axis read (`PathQuery::new_axis_top_k`).
                            // Cidx descent only for NON-EMPTY primary
                            // (Some(_)): mirrors the regular-tree
                            // pattern above. An empty cidx primary
                            // (None) is handled by the empty-tree arm
                            // below, which decrements the limit
                            // without recursing — emitting a wrapped
                            // ProofBytes::CountIndexedTree for an
                            // empty primary would carry a degenerate
                            // (zero-secondary-hash + empty merk proof)
                            // payload that the verifier handles via
                            // the matching empty-cidx terminal arm.
                            Ok(ref cidx_elem @ Element::ProvableCountIndexedTree(Some(_), ..))
                                if !done_with_results
                                    && descends =>
                            {
                                // Aggregate carrier queries (AggregateCountOnRange /
                                // AggregateSumOnRange) are verified by
                                // `operations::proof::aggregate_common`, whose
                                // `expect_merk_bytes` accepts only
                                // `ProofBytes::Merk` and whose chain check uses the
                                // two-input `combine_hash`. Neither can consume the
                                // indexed envelope this arm is about to emit, so the
                                // proof would verify-fail at the far end. Reject here
                                // instead of shipping an unverifiable proof.
                                if is_aggregate_count_query
                                    || is_aggregate_sum_query
                                    || is_aggregate_count_and_sum_query
                                {
                                    return Err(Error::NotSupported(
                                        "aggregate-on-range carrier queries cannot descend \
                                         through an indexed tree (PCIT / PSIT / PCPSIT); use \
                                         the dedicated indexed-axis aggregate proofs \
                                         (prove_indexed_count_aggregate_over_value_range / \
                                         prove_indexed_sum_aggregate_over_value_range) instead"
                                            .to_string(),
                                    ))
                                    .wrap_with_cost(cost);
                                }

                                let mut lower_path = path.clone();
                                lower_path.push(key.as_slice());

                                let previous_consumed_rows = limit_state.consumed_rows;
                                let previous_consumed_total = limit_state.consumed_total;

                                let mut layer_proof = cost_return_on_error!(
                                    &mut cost,
                                    self.prove_subqueries_v1(transaction,
                                        lower_path.clone(),
                                        validated,
                                        limit_state,
                                        frame_instance,
                                        prove_options,
                                        current_depth + 1,
                                        grove_version,
                                    )
                                );

                                // Capture the cidx's current secondary
                                // root hash for the verifier's
                                // combine_hash_three attestation.
                                let secondary_root_key = match cidx_elem {
                                    Element::ProvableCountIndexedTree(_, s, ..) => s.clone(),
                                    _ => unreachable!(),
                                };
                                let lower_path_owned: Vec<Vec<u8>> =
                                    lower_path.iter().map(|p| p.to_vec()).collect();
                                let lower_path_refs: Vec<&[u8]> =
                                    lower_path_owned.iter().map(|v| v.as_slice()).collect();
                                let cidx_subtree_path: grovedb_path::SubtreePath<&[u8]> =
                                    lower_path_refs.as_slice().into();
                                let secondary_merk = cost_return_on_error!(
                                    &mut cost,
                                    self.open_indexed_secondary_at_path(
                                        cidx_subtree_path,
                                        grovedb_element::indexed::IndexAxis::Count,
                                        secondary_root_key,
                                        transaction,
                                        None,
                                        grove_version,
                                    )
                                );
                                let (sec_root, _, _) = cost_return_on_error!(
                                    &mut cost,
                                    secondary_merk
                                        .root_hash_key_and_aggregate_data()
                                        .map_err(Error::MerkError)
                                );

                                // Re-wrap merk_proof bytes with the
                                // 32-byte secondary attestation prefix.
                                let primary_bytes = match layer_proof.merk_proof {
                                    crate::operations::proof::ProofBytes::Merk(b) => b,
                                    _ => {
                                        return Err(Error::CorruptedCodeExecution(
                                            "expected Merk proof bytes from prove_subqueries_v1 \
                                             for cidx primary",
                                        ))
                                        .wrap_with_cost(cost);
                                    }
                                };
                                let mut wrapped = Vec::with_capacity(32 + primary_bytes.len());
                                wrapped.extend_from_slice(&sec_root);
                                wrapped.extend_from_slice(&primary_bytes);
                                layer_proof.merk_proof =
                                    crate::operations::proof::ProofBytes::CountIndexedTree(wrapped);

                                super::V1LimitState::settle_instance_after_descent(
                                    &mut frame_instance,
                                    previous_consumed_rows,
                                    limit_state.consumed_rows,
                                );
                                if previous_consumed_total != limit_state.consumed_total {
                                    has_a_result_at_level |= true;
                                }
                                lower_layers.insert(key.clone(), layer_proof);
                            }

                            // Subquery into ProvableSumIndexedTree: identical
                            // shape to the PCIT descent above. Descend into the
                            // primary Merk, then re-wrap the primary proof bytes
                            // with the 32-byte Sum-axis secondary root hash. The
                            // verifier consumes ProofBytes::CountIndexedTree
                            // (secondary ‖ primary_proof) and chains via
                            // combine_hash_three(H(value), primary_root,
                            // secondary_root). Only NON-EMPTY primaries
                            // (Some(_)) descend; an empty PSIT primary is handled
                            // by the empty-tree arm below (decrement limit, no
                            // recursion, matching the empty-cidx terminal path in
                            // the verifier).
                            Ok(ref sidx_elem @ (Element::ProvableSumIndexedTree(Some(_), ..) | Element::ProvableBigSumIndexedTree(Some(_), ..)))
                                if !done_with_results
                                    && descends =>
                            {
                                // Aggregate carrier queries (AggregateCountOnRange /
                                // AggregateSumOnRange) are verified by
                                // `operations::proof::aggregate_common`, whose
                                // `expect_merk_bytes` accepts only
                                // `ProofBytes::Merk` and whose chain check uses the
                                // two-input `combine_hash`. Neither can consume the
                                // indexed envelope this arm is about to emit, so the
                                // proof would verify-fail at the far end. Reject here
                                // instead of shipping an unverifiable proof.
                                if is_aggregate_count_query
                                    || is_aggregate_sum_query
                                    || is_aggregate_count_and_sum_query
                                {
                                    return Err(Error::NotSupported(
                                        "aggregate-on-range carrier queries cannot descend \
                                         through an indexed tree (PCIT / PSIT / PCPSIT); use \
                                         the dedicated indexed-axis aggregate proofs \
                                         (prove_indexed_count_aggregate_over_value_range / \
                                         prove_indexed_sum_aggregate_over_value_range) instead"
                                            .to_string(),
                                    ))
                                    .wrap_with_cost(cost);
                                }

                                let mut lower_path = path.clone();
                                lower_path.push(key.as_slice());

                                let previous_consumed_rows = limit_state.consumed_rows;
                                let previous_consumed_total = limit_state.consumed_total;

                                let mut layer_proof = cost_return_on_error!(
                                    &mut cost,
                                    self.prove_subqueries_v1(transaction,
                                        lower_path.clone(),
                                        validated,
                                        limit_state,
                                        frame_instance,
                                        prove_options,
                                        current_depth + 1,
                                        grove_version,
                                    )
                                );

                                // Capture the PSIT's current Sum-axis secondary
                                // root hash for the verifier's combine_hash_three
                                // attestation.
                                let (sum_axis, secondary_root_key) = match sidx_elem {
                                    Element::ProvableSumIndexedTree(_, s, ..) => {
                                        (grovedb_element::indexed::IndexAxis::Sum, s.clone())
                                    }
                                    Element::ProvableBigSumIndexedTree(_, s, ..) => {
                                        (grovedb_element::indexed::IndexAxis::BigSum, s.clone())
                                    }
                                    _ => unreachable!(),
                                };
                                let lower_path_owned: Vec<Vec<u8>> =
                                    lower_path.iter().map(|p| p.to_vec()).collect();
                                let lower_path_refs: Vec<&[u8]> =
                                    lower_path_owned.iter().map(|v| v.as_slice()).collect();
                                let sidx_subtree_path: grovedb_path::SubtreePath<&[u8]> =
                                    lower_path_refs.as_slice().into();
                                let secondary_merk = cost_return_on_error!(
                                    &mut cost,
                                    self.open_indexed_secondary_at_path(
                                        sidx_subtree_path,
                                        sum_axis,
                                        secondary_root_key,
                                        transaction,
                                        None,
                                        grove_version,
                                    )
                                );
                                let (sec_root, _, _) = cost_return_on_error!(
                                    &mut cost,
                                    secondary_merk
                                        .root_hash_key_and_aggregate_data()
                                        .map_err(Error::MerkError)
                                );

                                let primary_bytes = match layer_proof.merk_proof {
                                    crate::operations::proof::ProofBytes::Merk(b) => b,
                                    _ => {
                                        return Err(Error::CorruptedCodeExecution(
                                            "expected Merk proof bytes from prove_subqueries_v1 \
                                             for psit primary",
                                        ))
                                        .wrap_with_cost(cost);
                                    }
                                };
                                let mut wrapped = Vec::with_capacity(32 + primary_bytes.len());
                                wrapped.extend_from_slice(&sec_root);
                                wrapped.extend_from_slice(&primary_bytes);
                                layer_proof.merk_proof =
                                    crate::operations::proof::ProofBytes::CountIndexedTree(wrapped);

                                super::V1LimitState::settle_instance_after_descent(
                                    &mut frame_instance,
                                    previous_consumed_rows,
                                    limit_state.consumed_rows,
                                );
                                if previous_consumed_total != limit_state.consumed_total {
                                    has_a_result_at_level |= true;
                                }
                                lower_layers.insert(key.clone(), layer_proof);
                            }

                            // Subquery into ProvableCountProvableSumIndexedTree:
                            // same envelope as PCIT/PSIT, but the 32-byte
                            // attestation prefix is the axes_digest — the
                            // canonical digest over the element's axes list, each
                            // axis carrying its secondary Merk's current root hash
                            // (NULL_HASH for an empty axis). The verifier chains
                            // via combine_hash_three(H(value), primary_root,
                            // axes_digest), mirroring the insert commit path.
                            // Only NON-EMPTY primaries (Some(_)) descend.
                            Ok(
                                ref pcpsit_elem @ (Element::ProvableCountProvableSumIndexedTree(
                                    Some(_),
                                    ..,
                                )
                                | Element::ProvableCountProvableBigSumIndexedTree(
                                    Some(_),
                                    ..,
                                )),
                            ) if !done_with_results
                                && descends =>
                            {
                                // See the PCIT arm: the aggregate-carrier
                                // verifier cannot consume an indexed envelope.
                                if is_aggregate_count_query
                                    || is_aggregate_sum_query
                                    || is_aggregate_count_and_sum_query
                                {
                                    return Err(Error::NotSupported(
                                        "aggregate-on-range carrier queries cannot descend \
                                         through an indexed tree (PCIT / PSIT / PCPSIT); use \
                                         the dedicated indexed-axis aggregate proofs \
                                         (prove_indexed_count_aggregate_over_value_range / \
                                         prove_indexed_sum_aggregate_over_value_range) instead"
                                            .to_string(),
                                    ))
                                    .wrap_with_cost(cost);
                                }

                                let mut lower_path = path.clone();
                                lower_path.push(key.as_slice());

                                let previous_consumed_rows = limit_state.consumed_rows;
                                let previous_consumed_total = limit_state.consumed_total;

                                let mut layer_proof = cost_return_on_error!(
                                    &mut cost,
                                    self.prove_subqueries_v1(transaction,
                                        lower_path.clone(),
                                        validated,
                                        limit_state,
                                        frame_instance,
                                        prove_options,
                                        current_depth + 1,
                                        grove_version,
                                    )
                                );

                                // Recompute the axes_digest over each axis's live
                                // secondary root hash (NULL_HASH when empty),
                                // exactly as the insert commit path does.
                                let axes = match pcpsit_elem {
                                    Element::ProvableCountProvableSumIndexedTree(_, _, _, a, _) | Element::ProvableCountProvableBigSumIndexedTree(_, _, _, a, _) => {
                                        a.clone()
                                    }
                                    _ => unreachable!(),
                                };
                                let lower_path_owned: Vec<Vec<u8>> =
                                    lower_path.iter().map(|p| p.to_vec()).collect();
                                let lower_path_refs: Vec<&[u8]> =
                                    lower_path_owned.iter().map(|v| v.as_slice()).collect();
                                let mut axis_hashes: Vec<(u8, grovedb_merk::CryptoHash)> =
                                    Vec::with_capacity(axes.len());
                                for (tag, sec_root_key) in axes.iter() {
                                    let axis = cost_return_on_error_no_add!(
                                        cost,
                                        grovedb_element::indexed::IndexAxis::try_from_tag(*tag)
                                            .map_err(|e| Error::CorruptedData(format!(
                                                "invalid axis tag in PCPSIT during proof: {e}"
                                            )))
                                    );
                                    let pcpsit_subtree_path: grovedb_path::SubtreePath<&[u8]> =
                                        lower_path_refs.as_slice().into();
                                    let secondary_merk = cost_return_on_error!(
                                        &mut cost,
                                        self.open_indexed_secondary_at_path(
                                            pcpsit_subtree_path,
                                            axis,
                                            sec_root_key.clone(),
                                            transaction,
                                            None,
                                            grove_version,
                                        )
                                    );
                                    let (s_hash, _, _) = cost_return_on_error!(
                                        &mut cost,
                                        secondary_merk
                                            .root_hash_key_and_aggregate_data()
                                            .map_err(Error::MerkError)
                                    );
                                    axis_hashes.push((*tag, s_hash));
                                }
                                let digest = grovedb_merk::tree::axes_digest(&axis_hashes)
                                    .unwrap_add_cost(&mut cost);

                                let primary_bytes = match layer_proof.merk_proof {
                                    crate::operations::proof::ProofBytes::Merk(b) => b,
                                    _ => {
                                        return Err(Error::CorruptedCodeExecution(
                                            "expected Merk proof bytes from prove_subqueries_v1 \
                                             for pcpsit primary",
                                        ))
                                        .wrap_with_cost(cost);
                                    }
                                };
                                let mut wrapped = Vec::with_capacity(32 + primary_bytes.len());
                                wrapped.extend_from_slice(&digest);
                                wrapped.extend_from_slice(&primary_bytes);
                                layer_proof.merk_proof =
                                    crate::operations::proof::ProofBytes::CountIndexedTree(wrapped);

                                super::V1LimitState::settle_instance_after_descent(
                                    &mut frame_instance,
                                    previous_consumed_rows,
                                    limit_state.consumed_rows,
                                );
                                if previous_consumed_total != limit_state.consumed_total {
                                    has_a_result_at_level |= true;
                                }
                                lower_layers.insert(key.clone(), layer_proof);
                            }

                            // Other tree types with subqueries → recurse into Merk
                            Ok(Element::Tree(Some(_), _))
                            | Ok(Element::SumTree(Some(_), ..))
                            | Ok(Element::BigSumTree(Some(_), ..))
                            | Ok(Element::CountTree(Some(_), ..))
                            | Ok(Element::CountSumTree(Some(_), ..) | Element::CountBigSumTree(Some(_), ..))
                            | Ok(Element::ProvableCountTree(Some(_), ..))
                            | Ok(Element::ProvableCountSumTree(Some(_), ..))
                            | Ok(Element::ProvableSumTree(Some(_), ..) | Element::ProvableBigSumTree(Some(_), ..))
                            | Ok(Element::ProvableCountProvableSumTree(Some(_), ..))
                            | Ok(Element::ProvableCountProvableBigSumTree(Some(_), ..))
                                if !done_with_results
                                    && descends =>
                            {
                                let mut lower_path = path.clone();
                                lower_path.push(key.as_slice());

                                let previous_consumed_rows = limit_state.consumed_rows;
                                let previous_consumed_total = limit_state.consumed_total;

                                let layer_proof = cost_return_on_error!(
                                    &mut cost,
                                    self.prove_subqueries_v1(transaction,
                                        lower_path,
                                        validated,
                                        limit_state,
                                        frame_instance,
                                        prove_options,
                                        current_depth + 1,
                                        grove_version,
                                    )
                                );

                                super::V1LimitState::settle_instance_after_descent(
                                    &mut frame_instance,
                                    previous_consumed_rows,
                                    limit_state.consumed_rows,
                                );
                                if previous_consumed_total != limit_state.consumed_total {
                                    has_a_result_at_level |= true;
                                }
                                lower_layers.insert(key.clone(), layer_proof);
                            }

                            // Non-Merk tree that is itself the result, with
                            // nothing queried below it. These types have no
                            // child Merk, so there is no lower layer to bind
                            // them — a bare `KVValueHash` node hashes only
                            // (key, value_hash) and would leave the element
                            // bytes (and with them the entry count a caller
                            // reads) free for a prover to forge under a
                            // genuine root hash. Their parent commits
                            // `combine_hash(H(value), state_root)`, exactly
                            // the two-input form
                            // `KVValueHashFeatureTypeWithChildHash` is
                            // verified with, so carry the state root in the
                            // node and let the merk verifier close the loop.
                            //
                            // Version-gated on
                            // `proof.terminal_non_merk_tree_child_hash`, so the
                            // binding itself lives in
                            // `bind_terminal_non_merk_tree`: deriving the state
                            // root costs storage reads and hash calls that
                            // V1..V3 did not pay, and cost feeds fees. Under
                            // those versions the node is left as the prover has
                            // always emitted it and only the limit moves.
                            Ok(ref non_merk_elem @ Element::MmrTree(..))
                            | Ok(ref non_merk_elem @ Element::BulkAppendTree(..))
                            | Ok(
                                ref non_merk_elem @ Element::DenseAppendOnlyFixedSizeTree(..),
                            )
                            | Ok(ref non_merk_elem @ Element::CommitmentTree(..))
                            | Ok(ref non_merk_elem @ Element::PrivateDocumentStore(..))
                                if !done_with_results =>
                            {
                                cost_return_on_error!(
                                    &mut cost,
                                    self.bind_terminal_non_merk_tree(
                                        node,
                                        non_merk_elem,
                                        &path,
                                        transaction,
                                        grove_version,
                                    )
                                );

                                limit_state.charge_row_with_instance(&mut frame_instance);
                                has_a_result_at_level |= true;
                            }

                            Ok(Element::Tree(Some(_), _))
                            | Ok(Element::SumTree(Some(_), ..))
                            | Ok(Element::BigSumTree(Some(_), ..))
                            | Ok(Element::CountTree(Some(_), ..))
                            | Ok(Element::ProvableCountTree(Some(_), ..))
                            | Ok(Element::CountSumTree(Some(_), ..) | Element::CountBigSumTree(Some(_), ..))
                            | Ok(Element::ProvableCountSumTree(Some(_), ..))
                            | Ok(Element::ProvableSumTree(Some(_), ..) | Element::ProvableBigSumTree(Some(_), ..))
                            | Ok(Element::ProvableCountProvableSumTree(Some(_), ..))
                            | Ok(Element::ProvableCountProvableBigSumTree(Some(_), ..))
                                if !done_with_results =>
                            {
                                // Non-empty tree without subquery: inject child
                                // root hash for combine_hash verification
                                let mut child_path = path.clone();
                                child_path.push(key.as_slice());
                                let child_merk = cost_return_on_error!(
                                    &mut cost,
                                    self.open_transactional_merk_at_path(
                                        child_path.as_slice().into(),
                                        transaction,
                                        None,
                                        grove_version
                                    )
                                );
                                let child_root_hash =
                                    child_merk.root_hash().unwrap_add_cost(&mut cost);

                                let key_owned = key.to_owned();
                                let value_owned = value.to_owned();
                                let (vh, ft) = match node {
                                    Node::KVValueHashFeatureType(_, _, vh, ft) => (*vh, *ft),
                                    Node::KVValueHash(_, _, vh) => {
                                        (*vh, TreeFeatureType::BasicMerkNode)
                                    }
                                    _ => {
                                        let element_vh =
                                            value_hash(&value_owned).unwrap_add_cost(&mut cost);
                                        let vh = combine_hash(&element_vh, &child_root_hash)
                                            .unwrap_add_cost(&mut cost);
                                        (vh, TreeFeatureType::BasicMerkNode)
                                    }
                                };
                                *node = Node::KVValueHashFeatureTypeWithChildHash(
                                    key_owned,
                                    value_owned,
                                    vh,
                                    ft,
                                    child_root_hash,
                                );

                                limit_state.charge_row_with_instance(&mut frame_instance);
                                has_a_result_at_level |= true;
                            }
                            // Non-empty indexed tree that is itself a result,
                            // with nothing queried below it. Regular trees are
                            // handled just above by upgrading the node to
                            // `KVValueHashFeatureTypeWithChildHash`, but that
                            // node type is verified with the two-input
                            // `combine_hash(H(value), child_hash)`, which can
                            // never reproduce an indexed tree's three-input
                            // `combine_hash_three(H(value), primary_root,
                            // attestation)` binding. Emit a terminal
                            // attestation lower layer carrying both hashes
                            // instead; the verifier performs the three-input
                            // check itself. Without this the prover emitted an
                            // unbound node and every honest proof containing a
                            // populated indexed tree was rejected.
                            Ok(ref indexed_elem @ Element::ProvableCountIndexedTree(Some(_), ..))
                            | Ok(ref indexed_elem @ Element::ProvableSumIndexedTree(Some(_), ..))
                            | Ok(ref indexed_elem @ Element::ProvableBigSumIndexedTree(Some(_), ..))
                            | Ok(
                                ref indexed_elem @ Element::ProvableCountProvableSumIndexedTree(
                                    Some(_),
                                    ..,
                                ),
                            )
                            | Ok(
                                ref indexed_elem
                                @ Element::ProvableCountProvableBigSumIndexedTree(Some(_), ..),
                            ) if !done_with_results => {
                                let mut indexed_path = path.clone();
                                indexed_path.push(key.as_slice());

                                let primary_merk = cost_return_on_error!(
                                    &mut cost,
                                    self.open_transactional_merk_at_path(
                                        indexed_path.as_slice().into(),
                                        transaction,
                                        None,
                                        grove_version
                                    )
                                );
                                let primary_root_hash =
                                    primary_merk.root_hash().unwrap_add_cost(&mut cost);

                                let attestation = cost_return_on_error!(
                                    &mut cost,
                                    self.indexed_secondary_attestation(
                                        indexed_elem,
                                        indexed_path.as_slice(),
                                        transaction,
                                        grove_version,
                                    )
                                );

                                let mut terminal = Vec::with_capacity(64);
                                terminal.extend_from_slice(&attestation);
                                terminal.extend_from_slice(&primary_root_hash);
                                lower_layers.insert(
                                    key.clone(),
                                    LayerProof {
                                        merk_proof:
                                            crate::operations::proof::ProofBytes::IndexedTreeTerminal(
                                                terminal,
                                            ),
                                        lower_layers: BTreeMap::new(),
                                    },
                                );

                                // The verifier pushes this element as a result
                                // and decrements, so account for it here too.
                                limit_state.charge_row_with_instance(&mut frame_instance);
                                has_a_result_at_level |= true;
                            }

                            // Empty count trees under an aggregate-count
                            // carrier still need a lower-layer descent —
                            // the recursion hits the ACOR short-circuit on
                            // the empty merk and emits an empty count proof
                            // (verifier reads it as count = 0).
                            //
                            // This and the two arms below descend only
                            // while `descends_into_empty_aggregate_tree`
                            // says so: an empty tree ABOVE the terminal
                            // falls through to the generic empty-tree arm
                            // instead, since a descent there reaches no
                            // short-circuit and cannot prove an empty Merk.
                            Ok(Element::ProvableCountTree(None, ..))
                            | Ok(Element::ProvableCountSumTree(None, ..))
                            | Ok(Element::ProvableCountProvableSumTree(None, ..))
                            | Ok(Element::ProvableCountProvableBigSumTree(None, ..))
                                if !done_with_results
                                    && is_aggregate_count_query
                                    && descends_into_empty_aggregate_tree
                                    && descends =>
                            {
                                let mut lower_path = path.clone();
                                lower_path.push(key.as_slice());

                                let previous_consumed_rows = limit_state.consumed_rows;
                                let previous_consumed_total = limit_state.consumed_total;

                                let layer_proof = cost_return_on_error!(
                                    &mut cost,
                                    self.prove_subqueries_v1(transaction,
                                        lower_path,
                                        validated,
                                        limit_state,
                                        frame_instance,
                                        prove_options,
                                        current_depth + 1,
                                        grove_version,
                                    )
                                );

                                super::V1LimitState::settle_instance_after_descent(
                                    &mut frame_instance,
                                    previous_consumed_rows,
                                    limit_state.consumed_rows,
                                );
                                if previous_consumed_total != limit_state.consumed_total {
                                    has_a_result_at_level |= true;
                                }
                                lower_layers.insert(key.clone(), layer_proof);
                            }
                            // Same descent path for sum-bearing empty
                            // hosts (ProvableSumTree and
                            // ProvableCountProvableSumTree) when the
                            // outer query has an
                            // `AggregateSumOnRange` carrier — recurses
                            // into prove_subqueries_v1, hits the ASOR
                            // short-circuit on the empty merk, and
                            // emits an empty sum proof (verifier reads
                            // it as sum = 0).
                            Ok(Element::ProvableSumTree(None, ..))
                            | Ok(Element::ProvableBigSumTree(None, ..))
                            | Ok(Element::ProvableCountProvableSumTree(None, ..))
                            | Ok(Element::ProvableCountProvableBigSumTree(None, ..))
                                if !done_with_results
                                    && is_aggregate_sum_query
                                    && descends_into_empty_aggregate_tree
                                    && descends =>
                            {
                                let mut lower_path = path.clone();
                                lower_path.push(key.as_slice());

                                let previous_consumed_rows = limit_state.consumed_rows;
                                let previous_consumed_total = limit_state.consumed_total;

                                let layer_proof = cost_return_on_error!(
                                    &mut cost,
                                    self.prove_subqueries_v1(transaction,
                                        lower_path,
                                        validated,
                                        limit_state,
                                        frame_instance,
                                        prove_options,
                                        current_depth + 1,
                                        grove_version,
                                    )
                                );

                                super::V1LimitState::settle_instance_after_descent(
                                    &mut frame_instance,
                                    previous_consumed_rows,
                                    limit_state.consumed_rows,
                                );
                                if previous_consumed_total != limit_state.consumed_total {
                                    has_a_result_at_level |= true;
                                }
                                lower_layers.insert(key.clone(), layer_proof);
                            }
                            // Combined-aggregate carrier descent for an
                            // empty PCPS host: recurse so the
                            // combined-aggregate short-circuit at the
                            // leaf emits an empty proof (count = 0,
                            // sum = 0).
                            Ok(Element::ProvableCountProvableSumTree(None, ..))
                            | Ok(Element::ProvableCountProvableBigSumTree(None, ..))
                                if !done_with_results
                                    && is_aggregate_count_and_sum_query
                                    && descends_into_empty_aggregate_tree
                                    && descends =>
                            {
                                let mut lower_path = path.clone();
                                lower_path.push(key.as_slice());

                                let previous_consumed_rows = limit_state.consumed_rows;
                                let previous_consumed_total = limit_state.consumed_total;

                                let layer_proof = cost_return_on_error!(
                                    &mut cost,
                                    self.prove_subqueries_v1(transaction,
                                        lower_path,
                                        validated,
                                        limit_state,
                                        frame_instance,
                                        prove_options,
                                        current_depth + 1,
                                        grove_version,
                                    )
                                );

                                super::V1LimitState::settle_instance_after_descent(
                                    &mut frame_instance,
                                    previous_consumed_rows,
                                    limit_state.consumed_rows,
                                );
                                if previous_consumed_total != limit_state.consumed_total {
                                    has_a_result_at_level |= true;
                                }
                                lower_layers.insert(key.clone(), layer_proof);
                            }
                            // Empty trees without subquery. CommitmentTree is
                            // NOT here — like the other non-Merk trees it is
                            // bound by the child-hash arm above, which applies
                            // whether or not it holds any notes.
                            Ok(Element::Tree(None, _))
                            | Ok(Element::SumTree(None, ..))
                            | Ok(Element::BigSumTree(None, ..))
                            | Ok(Element::CountTree(None, ..))
                            | Ok(Element::ProvableCountTree(None, ..))
                            | Ok(Element::CountSumTree(None, ..) | Element::CountBigSumTree(None, ..))
                            | Ok(Element::ProvableCountSumTree(None, ..))
                            | Ok(Element::ProvableSumTree(None, ..) | Element::ProvableBigSumTree(None, ..))
                            | Ok(Element::ProvableCountProvableSumTree(None, ..))
                            | Ok(Element::ProvableCountProvableBigSumTree(None, ..))
                            | Ok(Element::ProvableSumIndexedTree(None, ..) | Element::ProvableBigSumIndexedTree(None, ..))
                            | Ok(Element::ProvableCountIndexedTree(None, ..))
                            // PCPSIT empty form: primary root key is None AND the axes TLV is
                            // empty of secondary keys. We still treat any None-primary PCPSIT
                            // as "empty" for the purposes of the limit decrement — even if
                            // some axes have populated secondaries, we don't recurse here.
                            | Ok(Element::ProvableCountProvableSumIndexedTree(None, ..) | Element::ProvableCountProvableBigSumIndexedTree(None, ..))
                            | Ok(Element::CommitmentTree(..))
                                if !done_with_results =>
                            {
                                if descends {
                                    // A subquery matches but the tree is
                                    // empty: an empty CHILD, not a result
                                    // row. The charge bounds walks across
                                    // many empty children (the trusted
                                    // read's empty-subquery charge is its
                                    // twin) and so hits the global budget
                                    // only — per-instance budgets count
                                    // result rows. The verifier mirrors
                                    // this exactly. An empty aggregate
                                    // terminal never reaches this arm (its
                                    // descent arm matches first); an empty
                                    // aggregate tree above the terminal
                                    // does, and is proved here with no
                                    // lower layer.
                                    limit_state.charge_empty_layer();
                                } else {
                                    // The empty tree itself is the queried
                                    // result row.
                                    limit_state.charge_row_with_instance(&mut frame_instance);
                                }
                                has_a_result_at_level |= true;
                            }

                            // Explicit: when done_with_results is true, the above guards fail
                            // and we skip. Listed explicitly so adding a new Element variant
                            // produces a compile error here instead of silently dropping it.
                            Ok(Element::BidirectionalReference(..)) => {
                                unreachable!("normalized to Element::Reference above")
                            }
                            Ok(Element::Item(..))
                            | Ok(Element::SumItem(..))
                            | Ok(Element::ItemWithSumItem(..))
                            | Ok(Element::ItemWithBackwardsReferences(..))
                            | Ok(Element::SumItemWithBackwardsReferences(..))
                            | Ok(Element::ItemWithSumItemWithBackwardsReferences(..))
                            | Ok(Element::Tree(..))
                            | Ok(Element::SumTree(..))
                            | Ok(Element::BigSumTree(..))
                            | Ok(Element::CountTree(..))
                            | Ok(Element::CountSumTree(..) | Element::CountBigSumTree(..))
                            | Ok(Element::ProvableCountTree(..))
                            | Ok(Element::ProvableCountSumTree(..))
                            | Ok(Element::ProvableSumTree(..) | Element::ProvableBigSumTree(..))
                            | Ok(Element::ProvableCountProvableSumTree(..))
                            | Ok(Element::ProvableCountProvableBigSumTree(..))
                            | Ok(Element::CommitmentTree(..))
                            | Ok(Element::MmrTree(..))
                            | Ok(Element::BulkAppendTree(..))
                            | Ok(Element::DenseAppendOnlyFixedSizeTree(..))
                            | Ok(Element::ProvableSumIndexedTree(..) | Element::ProvableBigSumIndexedTree(..))
                            | Ok(Element::ProvableCountIndexedTree(..))
                            | Ok(Element::ProvableCountProvableSumIndexedTree(..) | Element::ProvableCountProvableBigSumIndexedTree(..))
                            | Ok(Element::PrivateDocumentStore(..)) => continue,
                            // NonCounted is unwrapped above via into_underlying().
                            Ok(Element::NonCounted(_))
                            | Ok(Element::NotSummed(_))
                            | Ok(Element::NotCountedOrSummed(_)) => {
                                unreachable!("unwrapped above")
                            }
                            Err(e) => {
                                return Err(Error::CorruptedData(format!(
                                    "failed to deserialize element during proof generation: {e}"
                                )))
                                .wrap_with_cost(cost);
                            }
                        }
                    }
                    _ => continue,
                },
                _ => continue,
            }
        }

        if !has_a_result_at_level
            && !done_with_results
            && prove_options.decrease_limit_on_empty_sub_query_result
        {
            // Empty-layer charges hit the global budget only — they
            // bound traversal work across many empty subtrees, while
            // per-instance budgets bound result rows.
            limit_state.charge_empty_layer();
        }

        if capped_subquery_layer {
            cost_return_on_error!(
                &mut cost,
                self.truncate_instance_capped_layer(
                    &subtree,
                    &query.items,
                    query.left_to_right,
                    &mut merk_proof,
                    first_op_past_the_instance_budget,
                    grove_version,
                )
            );
        }

        let mut serialized_merk_proof = Vec::with_capacity(1024);
        encode_into(merk_proof.proof.iter(), &mut serialized_merk_proof);

        if lower_layers.len() > super::MAX_PROOF_CHILDREN {
            return Err(Error::InvalidInput(
                "proof generation exceeded maximum child layer limit",
            ))
            .wrap_with_cost(cost);
        }

        Ok(LayerProof {
            merk_proof: ProofBytes::Merk(serialized_merk_proof),
            lower_layers,
        })
        .wrap_with_cost(cost)
    }

    /// Count-offset paginated short-circuit of [`Self::prove_subqueries_v1`].
    ///
    /// Kept out of line: the V1 prover recurses once per subtree level and
    /// every local of every arm of its (very large) body is reserved in the
    /// recursive frame, so self-contained sections live in their own frames
    /// (see `proof_generation_succeeds_at_reasonable_depth`).
    #[inline(never)]
    fn prove_count_offset_layer_v1<'a, S>(
        &self,
        subtree: &'a Merk<S>,
        path: &[&[u8]],
        path_query: &PathQuery,
        inner_range: &QueryItem,
        left_to_right: bool,
        limit_state: &mut super::V1LimitState,
        frame_instance: &mut Option<u16>,
        grove_version: &GroveVersion,
    ) -> CostResult<LayerProof, Error>
    where
        S: StorageContext<'a> + 'a,
    {
        let mut cost = OperationCost::default();
        use grovedb_merk::TreeType as MerkTreeType;
        if !matches!(
            subtree.tree_type,
            MerkTreeType::ProvableCountTree
                | MerkTreeType::ProvableCountSumTree
                | MerkTreeType::ProvableCountProvableSumTree
                | MerkTreeType::ProvableCountProvableBigSumTree
        ) {
            return Err(Error::InvalidQuery(
                "count-offset paginated queries are only valid against \
                 ProvableCountTree / ProvableCountSumTree / ProvableCountProvableSumTree / \
                 ProvableCountProvableBigSumTree merks",
            ))
            .wrap_with_cost(cost);
        }
        let offset = path_query.query.offset.map(|o| o as u64).unwrap_or(0);
        // Carry the SizedQuery::limit into the merk-level proof so
        // the prover stops emitting value nodes once the requested
        // page is full. After the merk prover returns, decrement
        // the outer overall_limit accordingly so the upstream
        // multi-layer accounting (if any) reflects the consumed
        // slots.
        let limit_u64 = path_query.query.limit.map(|l| l as u64);
        let mut prove_result = cost_return_on_error!(
            &mut cost,
            subtree
                .prove_count_offset_on_range(
                    inner_range,
                    offset,
                    limit_u64,
                    left_to_right,
                    grove_version,
                )
                // Wrap with operational context so a downstream
                // proof failure (corrupted merk, invariant
                // violation in the prover, etc.) is identifiable
                // as a count-offset-specific failure rather than
                // an opaque `MerkError`. Mirrors the
                // `prove_aggregate_sum_on_range` wrapping a few
                // hundred lines up.
                .map_err(|e| Error::CorruptedData(format!(
                    "prove_count_offset_on_range failed: {}",
                    e
                )))
        );
        // Dereference reference rows before encoding. This short-circuit
        // returns without reaching the main ref-rewriting loop, which is why
        // the count-offset flow used to reject reference entries outright.
        cost_return_on_error!(
            &mut cost,
            self.rewrite_count_page_reference_rows(
                &mut prove_result.ops,
                path,
                None,
                false,
                grove_version
            )
        );
        let mut serialized = Vec::with_capacity(128);
        encode_into(prove_result.ops.iter(), &mut serialized);
        // Apply consumed limit slots to the outer accounting.
        // (Count-offset queries reject per-instance limits, so
        // `frame_instance` is always `None` here — charged anyway
        // for uniformity.)
        let returned_u16: u16 = prove_result.returned.min(u16::MAX as u64) as u16;
        limit_state.charge_rows(returned_u16);
        if let Some(instance) = frame_instance.as_mut() {
            *instance = instance.saturating_sub(returned_u16);
        }
        Ok(LayerProof {
            merk_proof: ProofBytes::Merk(serialized),
            lower_layers: BTreeMap::new(),
        })
        .wrap_with_cost(cost)
    }

    /// Emit a branch-local count-unit page with this instance's effective budget.
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn prove_local_count_offset_layer_v1<'a, S>(
        &self,
        subtree: &'a Merk<S>,
        path: &[&[u8]],
        offset: u16,
        inner_range: &QueryItem,
        left_to_right: bool,
        limit_state: &mut super::V1LimitState,
        frame_instance: &mut Option<u16>,
        transaction: &Transaction,
        prove_options: &ProveOptions,
        grove_version: &GroveVersion,
    ) -> CostResult<LayerProof, Error>
    where
        S: StorageContext<'a> + 'a,
    {
        let mut cost = OperationCost::default();
        use grovedb_merk::TreeType as MerkTreeType;
        if !matches!(
            subtree.tree_type,
            MerkTreeType::ProvableCountTree
                | MerkTreeType::ProvableCountSumTree
                | MerkTreeType::ProvableCountProvableSumTree
                | MerkTreeType::ProvableCountProvableBigSumTree
        ) {
            return Err(Error::InvalidQuery(
                "count-offset paginated queries are only valid against \
                 ProvableCountTree / ProvableCountSumTree / ProvableCountProvableSumTree / \
                 ProvableCountProvableBigSumTree merks",
            ))
            .wrap_with_cost(cost);
        }
        let offset = u64::from(offset);
        let limit_u64 = limit_state
            .effective_layer_limit(*frame_instance)
            .map(u64::from);
        let mut prove_result = cost_return_on_error!(
            &mut cost,
            subtree
                .prove_local_count_offset_on_range(
                    inner_range,
                    offset,
                    limit_u64,
                    left_to_right,
                    grove_version,
                )
                // A page the emitter refuses is a query the data cannot
                // serve, reported as the trusted read reports it.
                .map_err(Error::MerkError)
        );
        // The verifier refuses a populated tree in a page, which legacy writes
        // could reference, so don't emit a proof it would reject.
        cost_return_on_error!(
            &mut cost,
            self.rewrite_count_page_reference_rows(
                &mut prove_result.ops,
                path,
                Some(transaction),
                true,
                grove_version
            )
        );
        let mut serialized = Vec::with_capacity(128);
        encode_into(prove_result.ops.iter(), &mut serialized);
        let returned_u16: u16 = prove_result.returned.min(u16::MAX as u64) as u16;
        limit_state.charge_rows(returned_u16);
        if returned_u16 == 0 && prove_options.decrease_limit_on_empty_sub_query_result {
            limit_state.charge_empty_layer();
        }
        if let Some(instance) = frame_instance.as_mut() {
            *instance = instance.saturating_sub(returned_u16);
        }
        Ok(LayerProof {
            merk_proof: ProofBytes::Merk(serialized),
            lower_layers: BTreeMap::new(),
        })
        .wrap_with_cost(cost)
    }

    /// Dereference the reference rows a count page proof returns, for global
    /// and branch-local pages alike. These are ordinary user references, so
    /// they follow ordinary terminal-reference semantics, unlike an indexed
    /// secondary row, which binds its immediate primary node and is resolved
    /// by `indexed_axis::reference_resolution`. With
    /// `refuse_populated_targets`, a reference that resolves to a populated
    /// tree is refused. Out of line for the frame-size reason documented on
    /// [`Self::prove_count_offset_layer_v1`].
    #[inline(never)]
    fn rewrite_count_page_reference_rows(
        &self,
        ops: &mut LinkedList<Op>,
        path: &[&[u8]],
        transaction: TransactionArg,
        refuse_populated_targets: bool,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        let mut cost = OperationCost::default();
        for op in ops.iter_mut() {
            let node = match op {
                Op::Push(node) | Op::PushInverted(node) => node,
                _ => continue,
            };
            let Node::KVValueHashFeatureType(key, value, committed_value_hash, feature_type) = node
            else {
                continue;
            };
            let elem = match Element::deserialize(value, grove_version) {
                Ok(e) => e.into_underlying(),
                Err(_) => continue,
            };
            // Normalize a bidirectional reference to its plain-reference
            // shape: proof-wise both resolve identically, and the node's
            // `value` bytes (which feed value_hash) are left untouched. Its
            // self-hash slot is the hash of its bytes with the referrer
            // list emptied, captured here, and
            // its declared max_hop bounds dereferencing exactly like reads
            // (plain references keep their historical global budget).
            let mut reference_self_hash_override = None;
            let mut bidi_max_hop = None;
            let elem = match elem {
                ref e @ Element::BidirectionalReference(..) => {
                    reference_self_hash_override = Some(cost_return_on_error!(
                        &mut cost,
                        e.logical_value_hash(grove_version).map_err(Error::from)
                    ));
                    let Element::BidirectionalReference(reference, reference_flags) = elem else {
                        unreachable!("checked above");
                    };
                    bidi_max_hop = reference.max_hop;
                    Element::Reference(
                        reference.forward_reference_path,
                        reference.max_hop,
                        reference_flags,
                    )
                }
                other => other,
            };
            let (Element::Reference(reference_path, ..)
            | Element::ReferenceWithSumItem(reference_path, ..)) = elem
            else {
                continue;
            };
            // `ProvableCountSumTree` commits only the count into its node hash
            // (`binds_sum_into_hash` is true for PCPS alone), so its rows take
            // the count-only node, as `emit_returned_node` picks for its
            // directly valued rows.
            let (count_for_ref, count_sum_for_ref) = match feature_type {
                TreeFeatureType::ProvableCountedAndProvableSummedMerkNode(count, sum) => {
                    (None, Some(CountSumForRef::Sum(*count, *sum)))
                }
                TreeFeatureType::ProvableCountedAndProvableBigSummedMerkNode(count, sum) => {
                    (None, Some(CountSumForRef::BigSum(*count, *sum)))
                }
                TreeFeatureType::ProvableCountedMerkNode(count)
                | TreeFeatureType::ProvableCountedSummedMerkNode(count, _) => (Some(*count), None),
                other => {
                    return Err(Error::CorruptedData(format!(
                        "count-offset proof: reference row {} carries non-count feature type \
                         {other:?}",
                        hex::encode(key)
                    )))
                    .wrap_with_cost(cost);
                }
            };
            *node = cost_return_on_error!(
                &mut cost,
                self.rewrite_reference_row_v1(
                    key,
                    value,
                    reference_path,
                    path,
                    bidi_max_hop,
                    reference_self_hash_override,
                    Some(*committed_value_hash),
                    count_for_ref,
                    None,
                    count_sum_for_ref,
                    transaction,
                    refuse_populated_targets,
                    grove_version,
                )
            );
        }
        Ok(()).wrap_with_cost(cost)
    }

    /// The `KVRefValueHash*` node a dereferenced reference row takes,
    /// dispatched in priority order — dual-axis PCPS first (strictest
    /// invariant), then single-axis Sum, then single-axis Count, then the
    /// plain reference node.
    fn dereferenced_reference_node(
        key: &[u8],
        serialized_referenced_elem: Vec<u8>,
        reference_element_hash: grovedb_merk::CryptoHash,
        count_for_ref: Option<u64>,
        sum_for_ref: Option<i64>,
        count_sum_for_ref: Option<CountSumForRef>,
    ) -> Node {
        if let Some(count_sum) = count_sum_for_ref {
            match count_sum {
                CountSumForRef::Sum(count, sum) => Node::KVRefValueHashCountSum(
                    key.to_owned(),
                    serialized_referenced_elem,
                    reference_element_hash,
                    count,
                    sum,
                ),
                CountSumForRef::BigSum(count, sum) => Node::KVRefValueHashCountBigSum(
                    key.to_owned(),
                    serialized_referenced_elem,
                    reference_element_hash,
                    count,
                    sum,
                ),
                CountSumForRef::BigSumOnly(sum) => Node::KVRefValueHashBigSum(
                    key.to_owned(),
                    serialized_referenced_elem,
                    reference_element_hash,
                    sum,
                ),
            }
        } else if let Some(sum) = sum_for_ref {
            Node::KVRefValueHashSum(
                key.to_owned(),
                serialized_referenced_elem,
                reference_element_hash,
                sum,
            )
        } else if let Some(count) = count_for_ref {
            Node::KVRefValueHashCount(
                key.to_owned(),
                serialized_referenced_elem,
                reference_element_hash,
                count,
            )
        } else {
            Node::KVRefValueHash(
                key.to_owned(),
                serialized_referenced_elem,
                reference_element_hash,
            )
        }
    }

    /// Rewrite a FILLER bidirectional-reference row (past the limit) of a V1
    /// layer proof into its bound `KVRefValueHash*` shape: the rewrite is
    /// node-hash-neutral, and the strict V1 verifier rejects raw
    /// bidirectional bytes in trusted-value results — a truncated window can
    /// still count such a row as in range. Out of line for the frame-size
    /// reason documented on [`Self::prove_count_offset_layer_v1`].
    #[inline(never)]
    fn rewrite_filler_bidirectional_row_v1(
        &self,
        key: &[u8],
        value: &[u8],
        path: &[&[u8]],
        count_for_ref: Option<u64>,
        sum_for_ref: Option<i64>,
        count_sum_for_ref: Option<CountSumForRef>,
        grove_version: &GroveVersion,
    ) -> CostResult<Node, Error> {
        let mut cost = OperationCost::default();
        let elem = cost_return_on_error_into!(
            &mut cost,
            Element::deserialize(value, grove_version).wrap_with_cost(OperationCost::default())
        );
        let reference_self_hash = cost_return_on_error!(
            &mut cost,
            elem.logical_value_hash(grove_version).map_err(Error::from)
        );
        let Element::BidirectionalReference(reference, _) = elem.into_underlying() else {
            return Err(Error::CorruptedCodeExecution(
                "filler bidirectional-reference rewrite reached a non-bidirectional element",
            ))
            .wrap_with_cost(cost);
        };
        let absolute_path = cost_return_on_error_into!(
            &mut cost,
            path_from_reference_path_type(reference.forward_reference_path, path, Some(key))
                .wrap_with_cost(OperationCost::default())
        );
        let referenced_elem = cost_return_on_error_into!(
            &mut cost,
            self.follow_reference_with_max_hop(
                absolute_path.as_slice().into(),
                reference.max_hop,
                true,
                None,
                grove_version
            )
        );
        let serialized_referenced_elem = cost_return_on_error_into!(
            &mut cost,
            referenced_elem
                .stripped_of_backward_references()
                .serialize(grove_version)
                .wrap_with_cost(OperationCost::default())
        );
        Ok(Self::dereferenced_reference_node(
            key,
            serialized_referenced_elem,
            reference_self_hash,
            count_for_ref,
            sum_for_ref,
            count_sum_for_ref,
        ))
        .wrap_with_cost(cost)
    }

    /// Rewrite a result reference row (`Reference` / `ReferenceWithSumItem`,
    /// or a bidirectional reference normalized to that shape) of a V1 layer
    /// proof into its dereferenced `KVRefValueHash*` node.
    ///
    /// The target bytes are selected by the node's existing commitment, not
    /// the current GroveVersion: a V4 reader may encounter V3 direct-written
    /// references that bind the unwrapped terminal. A bidirectional
    /// reference's self-hash slot is the hash of its bytes with the referrer
    /// list emptied, captured by the caller before normalization. With `refuse_populated_target`, a
    /// reference that resolves to a populated tree is refused. Out of line for
    /// the frame-size reason documented on [`Self::prove_count_offset_layer_v1`].
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn rewrite_reference_row_v1(
        &self,
        key: &[u8],
        value: &[u8],
        reference_path: grovedb_element::reference_path::ReferencePathType,
        path: &[&[u8]],
        bidi_max_hop: Option<u8>,
        reference_self_hash_override: Option<grovedb_merk::CryptoHash>,
        committed_value_hash: Option<grovedb_merk::CryptoHash>,
        count_for_ref: Option<u64>,
        sum_for_ref: Option<i64>,
        count_sum_for_ref: Option<CountSumForRef>,
        transaction: TransactionArg,
        refuse_populated_target: bool,
        grove_version: &GroveVersion,
    ) -> CostResult<Node, Error> {
        let mut cost = OperationCost::default();
        let absolute_path = cost_return_on_error_into!(
            &mut cost,
            path_from_reference_path_type(reference_path, path, Some(key))
                .wrap_with_cost(OperationCost::default())
        );
        let referenced_elem = cost_return_on_error_into!(
            &mut cost,
            self.follow_reference_with_max_hop(
                absolute_path.as_slice().into(),
                bidi_max_hop,
                true,
                transaction,
                grove_version
            )
        );
        let reference_element_hash = match reference_self_hash_override {
            Some(hash) => hash,
            None => value_hash(value).unwrap_add_cost(&mut cost),
        };
        let committed_value_hash = cost_return_on_error_no_add!(
            cost,
            committed_value_hash.ok_or_else(|| Error::CorruptedData(
                "reference proof node is missing its committed value hash".to_string()
            ))
        );
        let referenced_elem = cost_return_on_error!(
            &mut cost,
            Self::reference_terminal_as_committed(
                referenced_elem,
                &reference_element_hash,
                &committed_value_hash,
                grove_version,
            )
        );
        if refuse_populated_target && referenced_elem.underlying().is_non_empty_tree() {
            return Err(Error::NotSupported(format!(
                "count-offset paginated proofs do not yet support non-empty tree return values \
                 (key {})",
                hex::encode(key)
            )))
            .wrap_with_cost(cost);
        }
        let serialized_referenced_elem = match referenced_elem
            .stripped_of_backward_references()
            .serialize(grove_version)
        {
            Ok(bytes) => bytes,
            Err(_) => {
                return Err(Error::CorruptedData(String::from(
                    "unable to serialize element",
                )))
                .wrap_with_cost(cost);
            }
        };
        Ok(Self::dereferenced_reference_node(
            key,
            serialized_referenced_elem,
            reference_element_hash,
            count_for_ref,
            sum_for_ref,
            count_sum_for_ref,
        ))
        .wrap_with_cost(cost)
    }

    /// One non-Merk lower layer of a V1 proof (MMR / bulk-append / dense /
    /// commitment tree), with the per-instance limit composition and row
    /// charging the recursive frame used to do inline. Out of line for the
    /// same frame-size reason as [`Self::prove_count_offset_layer_v1`].
    #[inline(never)]
    fn prove_non_merk_lower_layer_v1(
        &self,
        layer: NonMerkLowerLayer,
        lower_path: &[&[u8]],
        path_query: &PathQuery,
        limit_state: &mut super::V1LimitState,
        frame_instance: &mut Option<u16>,
        transaction: &Transaction,
        grove_version: &GroveVersion,
    ) -> CostResult<LayerProof, Error> {
        let mut cost = OperationCost::default();

        // The non-Merk adapters bypass the recursive frame creation, so the
        // lower query's own per-instance cap must be min-composed here — the
        // verifier derives the identical value.
        let mut non_merk_effective = limit_state.effective_lower_layer_limit(
            *frame_instance,
            cost_return_on_error_no_add!(
                cost,
                path_query.query_items_at_path(lower_path, grove_version)
            )
            .and_then(|lower_query| lower_query.instance_limit),
        );
        let non_merk_before = non_merk_effective;
        let layer_proof = cost_return_on_error!(
            &mut cost,
            match layer {
                NonMerkLowerLayer::Mmr { mmr_size } => self.generate_mmr_layer_proof(
                    lower_path,
                    path_query,
                    mmr_size,
                    &mut non_merk_effective,
                    transaction,
                    grove_version,
                ),
                NonMerkLowerLayer::BulkAppend {
                    total_count,
                    chunk_power,
                } => self.generate_bulk_append_layer_proof(
                    lower_path,
                    path_query,
                    [0u8; 32], // unused parameter
                    total_count,
                    chunk_power,
                    false,
                    &mut non_merk_effective,
                    transaction,
                    grove_version,
                ),
                NonMerkLowerLayer::PrivateDocumentStore {
                    total_count,
                    chunk_power,
                } => self.generate_bulk_append_layer_proof(
                    lower_path,
                    path_query,
                    [0u8; 32], // unused parameter
                    total_count,
                    chunk_power,
                    true,
                    &mut non_merk_effective,
                    transaction,
                    grove_version,
                ),
                NonMerkLowerLayer::Dense {
                    dense_count,
                    dense_height,
                } => self.generate_dense_tree_layer_proof(
                    lower_path,
                    path_query,
                    dense_count,
                    dense_height,
                    &mut non_merk_effective,
                    transaction,
                    grove_version,
                ),
                NonMerkLowerLayer::Commitment {
                    total_count,
                    chunk_power,
                } => self.generate_commitment_tree_layer_proof(
                    lower_path,
                    path_query,
                    total_count,
                    chunk_power,
                    &mut non_merk_effective,
                    transaction,
                    grove_version,
                ),
            }
        );

        let non_merk_rows = non_merk_before
            .unwrap_or(0)
            .saturating_sub(non_merk_effective.unwrap_or(0));
        limit_state.charge_rows(non_merk_rows);
        if let Some(instance) = frame_instance.as_mut() {
            *instance = instance.saturating_sub(non_merk_rows);
        }
        Ok(layer_proof).wrap_with_cost(cost)
    }

    /// Generate an MMR tree layer proof for a subquery.
    fn generate_mmr_layer_proof(
        &self,
        subtree_path: &[&[u8]],
        path_query: &PathQuery,
        mmr_size: u64,
        overall_limit: &mut Option<u16>,
        tx: &crate::Transaction,
        grove_version: &GroveVersion,
    ) -> CostResult<LayerProof, Error> {
        let mut cost = OperationCost::default();

        // Get the subquery items for this path to determine which leaf indices to prove
        let sub_query = cost_return_on_error_no_add!(
            cost,
            path_query
                .query_items_at_path(subtree_path, grove_version)
                .and_then(|q| {
                    q.ok_or_else(|| {
                        Error::CorruptedPath("MMR subtree path not in path_query".into())
                    })
                })
        );

        // Convert query items to leaf indices (keys are BE u64 bytes)
        let leaf_indices = cost_return_on_error_no_add!(
            cost,
            Self::query_items_to_leaf_indices(&sub_query.items, mmr_size)
        );

        // An empty MMR (mmr_size == 0) has no nodes to prove. Return an empty
        // proof directly instead of calling MmrTreeProof::generate which
        // rejects empty leaf_indices.
        if mmr_size == 0 {
            let empty_proof = MmrTreeProof::new(mmr_size, vec![], vec![]);
            let proof_bytes = cost_return_on_error_no_add!(
                cost,
                empty_proof
                    .encode_to_vec()
                    .map_err(|e| Error::CorruptedData(format!(
                        "failed to encode MmrTreeProof: {}",
                        e
                    )))
            );
            return Ok(LayerProof {
                merk_proof: ProofBytes::MMR(proof_bytes),
                lower_layers: BTreeMap::new(),
            })
            .wrap_with_cost(cost);
        }

        // Open aux storage at the subtree path
        let path_vec: Vec<Vec<u8>> = subtree_path.iter().map(|s| s.to_vec()).collect();
        let path_refs: Vec<&[u8]> = path_vec.iter().map(|v| v.as_slice()).collect();
        let storage_path = grovedb_path::SubtreePath::from(path_refs.as_slice());

        let storage_ctx = self
            .db
            .get_transactional_storage_context(storage_path, None, tx)
            .unwrap_add_cost(&mut cost);

        // Generate the MMR proof using MmrStore for correct key format
        let store = grovedb_merkle_mountain_range::MmrStore::new(&storage_ctx);
        let mmr_proof = cost_return_on_error_no_add!(
            cost,
            MmrTreeProof::generate(mmr_size, &leaf_indices, |pos| {
                use grovedb_merkle_mountain_range::MMRStoreReadOps;
                let store_ref: &grovedb_merkle_mountain_range::MmrStore<_> = &store;
                let result = store_ref.element_at_position(pos);
                result.value.map_err(|e| {
                    grovedb_merkle_mountain_range::Error::OperationFailed(format!(
                        "storage error: {}",
                        e
                    ))
                })
            })
            .map_err(|e| Error::CorruptedData(format!("{}", e)))
        );

        // Update limit
        if let Some(limit) = overall_limit.as_mut() {
            let count = mmr_proof.leaves().len().min(u16::MAX as usize) as u16;
            *limit = limit.saturating_sub(count);
        }

        let proof_bytes = cost_return_on_error_no_add!(
            cost,
            mmr_proof
                .encode_to_vec()
                .map_err(|e| Error::CorruptedData(format!("{}", e)))
        );

        Ok(LayerProof {
            merk_proof: ProofBytes::MMR(proof_bytes),
            lower_layers: BTreeMap::new(),
        })
        .wrap_with_cost(cost)
    }

    /// Generate a BulkAppendTree layer proof for a subquery.
    ///
    /// `charge_proof_generation` charges the bulk proof generator's own reads and hashes
    /// (the proved chunk blobs, the buffer's dense proof), as a `PrivateDocumentStore`'s layer
    /// does; the `BulkAppendTree` and `CommitmentTree` layers keep the charges they always had.
    #[allow(clippy::too_many_arguments)]
    fn generate_bulk_append_layer_proof(
        &self,
        subtree_path: &[&[u8]],
        path_query: &PathQuery,
        _state_root: [u8; 32],
        total_count: u64,
        chunk_power: u8,
        charge_proof_generation: bool,
        overall_limit: &mut Option<u16>,
        tx: &crate::Transaction,
        grove_version: &GroveVersion,
    ) -> CostResult<LayerProof, Error> {
        let mut cost = OperationCost::default();

        // Get the subquery items for this path
        let sub_query = cost_return_on_error_no_add!(
            cost,
            path_query
                .query_items_at_path(subtree_path, grove_version)
                .and_then(|q| {
                    q.ok_or_else(|| {
                        Error::CorruptedPath("BulkAppendTree subtree path not in path_query".into())
                    })
                })
        );

        // Validate that the items convert to a position range. The
        // bounding span itself is no longer used here: the proof
        // generator derives its own range from the query, and the row
        // charge below counts semantic matches rather than the span.
        let (_start, _end) = cost_return_on_error_no_add!(
            cost,
            Self::query_items_to_range(&sub_query.items, total_count)
        );

        // Open aux storage
        let path_vec: Vec<Vec<u8>> = subtree_path.iter().map(|s| s.to_vec()).collect();
        let path_refs: Vec<&[u8]> = path_vec.iter().map(|v| v.as_slice()).collect();
        let storage_path = grovedb_path::SubtreePath::from(path_refs.as_slice());

        let storage_ctx = self
            .db
            .get_transactional_storage_context(storage_path, None, tx)
            .unwrap_add_cost(&mut cost);

        // Create BulkAppendTree from state with embedded storage
        let tree = cost_return_on_error_no_add!(
            cost,
            grovedb_bulk_append_tree::BulkAppendTree::from_state(
                total_count,
                chunk_power,
                storage_ctx,
            )
            .map_err(|e| Error::CorruptedData(format!("failed to create BulkAppendTree: {}", e)))
        );

        // Build a Query from the subquery items for the proof generator
        let bulk_query = grovedb_query::Query {
            items: sub_query.items.to_vec(),
            left_to_right: sub_query.left_to_right,
            ..grovedb_query::Query::default()
        };

        // Generate the BulkAppendTree proof
        let bulk_proof = if charge_proof_generation {
            cost_return_on_error!(
                &mut cost,
                BulkAppendTreeProof::generate_with_cost(&bulk_query, &tree, grove_version)
                    .map_err(|e| Error::CorruptedData(format!("{}", e)))
            )
        } else {
            cost_return_on_error_no_add!(
                cost,
                BulkAppendTreeProof::generate(&bulk_query, &tree)
                    .map_err(|e| Error::CorruptedData(format!("{}", e)))
            )
        };

        // Update limit: charge the rows the query semantically matches,
        // exactly as the verifier does — NOT the width of the bounding
        // proof range. A sparse query (say positions 0 and 100) proves
        // a wide range but returns two rows; charging the span
        // desynchronizes the shared budget and makes the verifier
        // reject honest proofs for later layers. This also charges
        // zero for a range that is empty relative to the stored
        // entries (a plain span subtraction underflowed there).
        if let Some(limit) = overall_limit.as_mut() {
            let matched = cost_return_on_error_no_add!(
                cost,
                super::position_intervals::PositionIntervals::from_query_items(
                    &sub_query.items,
                    total_count
                )
            );
            let count = matched.len().min(u16::MAX as u64) as u16;
            *limit = limit.saturating_sub(count);
        }

        let proof_bytes = cost_return_on_error_no_add!(
            cost,
            bulk_proof
                .encode_to_vec()
                .map_err(|e| Error::CorruptedData(format!("{}", e)))
        );

        Ok(LayerProof {
            merk_proof: ProofBytes::BulkAppendTree(proof_bytes),
            lower_layers: BTreeMap::new(),
        })
        .wrap_with_cost(cost)
    }

    /// Generate a CommitmentTree layer proof that includes the Sinsemilla root.
    ///
    /// The proof bytes are: `sinsemilla_root (32 bytes) || bulk_append_proof`.
    /// This binds the Orchard anchor to the GroveDB root hash, allowing the
    /// verifier to reconstruct the combined state root.
    fn generate_commitment_tree_layer_proof(
        &self,
        subtree_path: &[&[u8]],
        path_query: &PathQuery,
        total_count: u64,
        chunk_power: u8,
        overall_limit: &mut Option<u16>,
        tx: &crate::Transaction,
        grove_version: &GroveVersion,
    ) -> CostResult<LayerProof, Error> {
        let mut cost = OperationCost::default();

        // 1. Read the Sinsemilla frontier from storage to get the current root
        let path_vec: Vec<Vec<u8>> = subtree_path.iter().map(|s| s.to_vec()).collect();
        let path_refs: Vec<&[u8]> = path_vec.iter().map(|v| v.as_slice()).collect();
        let storage_path = grovedb_path::SubtreePath::from(path_refs.as_slice());

        let storage_ctx = self
            .db
            .get_transactional_storage_context(storage_path, None, tx)
            .unwrap_add_cost(&mut cost);

        let sinsemilla_root = match storage_ctx.get(COMMITMENT_TREE_DATA_KEY).value {
            Ok(Some(frontier_bytes)) => {
                match grovedb_commitment_tree::CommitmentFrontier::deserialize(
                    frontier_bytes.as_ref(),
                ) {
                    Ok(frontier) => frontier.root_hash(),
                    Err(_) => grovedb_commitment_tree::EMPTY_SINSEMILLA_ROOT,
                }
            }
            _ => grovedb_commitment_tree::EMPTY_SINSEMILLA_ROOT,
        };
        drop(storage_ctx);

        // 2. Generate the BulkAppendTree proof (reuse existing method)
        let bulk_layer_proof = cost_return_on_error!(
            &mut cost,
            self.generate_bulk_append_layer_proof(
                subtree_path,
                path_query,
                [0u8; 32],
                total_count,
                chunk_power,
                false,
                overall_limit,
                tx,
                grove_version,
            )
        );

        // 3. Extract bulk proof bytes and prepend sinsemilla_root
        let bulk_bytes = match bulk_layer_proof.merk_proof {
            ProofBytes::BulkAppendTree(bytes) => bytes,
            _ => {
                return Err(Error::InternalError(
                    "expected BulkAppendTree proof bytes from generate_bulk_append_layer_proof"
                        .to_string(),
                ))
                .wrap_with_cost(cost);
            }
        };

        let mut combined_bytes = Vec::with_capacity(32 + bulk_bytes.len());
        combined_bytes.extend_from_slice(&sinsemilla_root);
        combined_bytes.extend_from_slice(&bulk_bytes);

        Ok(LayerProof {
            merk_proof: ProofBytes::CommitmentTree(combined_bytes),
            lower_layers: BTreeMap::new(),
        })
        .wrap_with_cost(cost)
    }

    /// Generate a DenseAppendOnlyFixedSizeTree layer proof for a subquery.
    fn generate_dense_tree_layer_proof(
        &self,
        subtree_path: &[&[u8]],
        path_query: &PathQuery,
        dense_count: u16,
        dense_height: u8,
        overall_limit: &mut Option<u16>,
        tx: &crate::Transaction,
        grove_version: &GroveVersion,
    ) -> CostResult<LayerProof, Error> {
        let mut cost = OperationCost::default();

        // Get the subquery items for this path to determine which positions to prove
        let sub_query = cost_return_on_error_no_add!(
            cost,
            path_query
                .query_items_at_path(subtree_path, grove_version)
                .and_then(|q| {
                    q.ok_or_else(|| {
                        Error::CorruptedPath("DenseTree subtree path not in path_query".into())
                    })
                })
        );

        // Convert query items to positions (same as MMR but capped by dense_count)
        let positions = cost_return_on_error_no_add!(
            cost,
            Self::query_items_to_positions(&sub_query.items, dense_count)
        );

        // Open storage at the subtree path
        let path_vec: Vec<Vec<u8>> = subtree_path.iter().map(|s| s.to_vec()).collect();
        let path_refs: Vec<&[u8]> = path_vec.iter().map(|v| v.as_slice()).collect();
        let storage_path = grovedb_path::SubtreePath::from(path_refs.as_slice());

        let storage_ctx = self
            .db
            .get_transactional_storage_context(storage_path, None, tx)
            .unwrap_add_cost(&mut cost);

        // Create dense tree with embedded storage
        let tree = cost_return_on_error_no_add!(
            cost,
            grovedb_dense_fixed_sized_merkle_tree::DenseFixedSizedMerkleTree::from_state(
                dense_height,
                dense_count,
                storage_ctx,
            )
            .map_err(|e| Error::CorruptedData(format!("{}", e)))
        );

        // Generate the proof
        let dense_proof = cost_return_on_error!(
            &mut cost,
            DenseTreeProof::generate(&tree, &positions)
                .map_err(|e| Error::CorruptedData(format!("{}", e)))
        );

        // Update limit
        if let Some(limit) = overall_limit.as_mut() {
            let count = dense_proof.entries.len().min(u16::MAX as usize) as u16;
            *limit = limit.saturating_sub(count);
        }

        let proof_bytes = cost_return_on_error_no_add!(
            cost,
            dense_proof
                .encode_to_vec()
                .map_err(|e| Error::CorruptedData(format!("{}", e)))
        );

        Ok(LayerProof {
            merk_proof: ProofBytes::DenseTree(proof_bytes),
            lower_layers: BTreeMap::new(),
        })
        .wrap_with_cost(cost)
    }

    /// Convert query items to position indices for dense tree proofs.
    ///
    /// Query keys are interpreted as BE u16 bytes representing positions.
    fn query_items_to_positions(items: &[QueryItem], count: u16) -> Result<Vec<u16>, Error> {
        if count == 0 {
            return Ok(Vec::new());
        }

        const MAX_INDICES: usize = 65_535;
        let max_idx = count - 1;
        let mut indices = Vec::new();

        for item in items {
            match item {
                QueryItem::Key(key) => {
                    let idx = Self::decode_be_u16(key)?;
                    if idx < count {
                        indices.push(idx);
                    }
                }
                QueryItem::RangeInclusive(range) => {
                    let start = Self::decode_be_u16(range.start())?;
                    let end = Self::decode_be_u16(range.end())?;
                    for idx in start..=end.min(max_idx) {
                        indices.push(idx);
                        if indices.len() > MAX_INDICES {
                            return Err(Error::InvalidInput(
                                "query range too large for dense tree proof",
                            ));
                        }
                    }
                }
                QueryItem::Range(range) => {
                    let start = Self::decode_be_u16(&range.start)?;
                    let end = Self::decode_be_u16(&range.end)?;
                    for idx in start..end.min(count) {
                        indices.push(idx);
                        if indices.len() > MAX_INDICES {
                            return Err(Error::InvalidInput(
                                "query range too large for dense tree proof",
                            ));
                        }
                    }
                }
                QueryItem::RangeFrom(range) => {
                    let start = Self::decode_be_u16(&range.start)?;
                    for idx in start..count {
                        indices.push(idx);
                        if indices.len() > MAX_INDICES {
                            return Err(Error::InvalidInput(
                                "query range too large for dense tree proof",
                            ));
                        }
                    }
                }
                QueryItem::RangeTo(range) => {
                    let end = Self::decode_be_u16(&range.end)?;
                    for idx in 0..end.min(count) {
                        indices.push(idx);
                        if indices.len() > MAX_INDICES {
                            return Err(Error::InvalidInput(
                                "query range too large for dense tree proof",
                            ));
                        }
                    }
                }
                QueryItem::RangeToInclusive(range) => {
                    let end = Self::decode_be_u16(&range.end)?;
                    for idx in 0..=end.min(max_idx) {
                        indices.push(idx);
                        if indices.len() > MAX_INDICES {
                            return Err(Error::InvalidInput(
                                "query range too large for dense tree proof",
                            ));
                        }
                    }
                }
                QueryItem::RangeFull(..) => {
                    for idx in 0..count {
                        indices.push(idx);
                        if indices.len() > MAX_INDICES {
                            return Err(Error::InvalidInput(
                                "query range too large for dense tree proof",
                            ));
                        }
                    }
                }
                QueryItem::RangeAfter(range) => {
                    let start = Self::decode_be_u16(&range.start)?;
                    for idx in start.saturating_add(1)..count {
                        indices.push(idx);
                        if indices.len() > MAX_INDICES {
                            return Err(Error::InvalidInput(
                                "query range too large for dense tree proof",
                            ));
                        }
                    }
                }
                QueryItem::RangeAfterTo(range) => {
                    let start = Self::decode_be_u16(&range.start)?;
                    let end = Self::decode_be_u16(&range.end)?;
                    for idx in start.saturating_add(1)..end.min(count) {
                        indices.push(idx);
                        if indices.len() > MAX_INDICES {
                            return Err(Error::InvalidInput(
                                "query range too large for dense tree proof",
                            ));
                        }
                    }
                }
                QueryItem::RangeAfterToInclusive(range) => {
                    let start = Self::decode_be_u16(range.start())?;
                    let end = Self::decode_be_u16(range.end())?;
                    for idx in start.saturating_add(1)..=end.min(max_idx) {
                        indices.push(idx);
                        if indices.len() > MAX_INDICES {
                            return Err(Error::InvalidInput(
                                "query range too large for dense tree proof",
                            ));
                        }
                    }
                }
                QueryItem::AggregateCountOnRange(_) => {
                    return Err(Error::InvalidInput(
                        "AggregateCountOnRange is only supported on provable count trees, \
                         not on dense fixed-size merkle trees",
                    ));
                }
                QueryItem::AggregateSumOnRange(_) => {
                    return Err(Error::InvalidInput(
                        "AggregateSumOnRange is only supported on provable sum trees, \
                         not on dense fixed-size merkle trees",
                    ));
                }
                QueryItem::AggregateCountAndSumOnRange(_) => {
                    return Err(Error::InvalidInput(
                        "AggregateCountAndSumOnRange is only supported on \
                         ProvableCountProvableSumTree, not on dense fixed-size merkle trees",
                    ));
                }
            }
        }

        indices.sort_unstable();
        indices.dedup();
        Ok(indices)
    }

    /// Convert query items to leaf indices for MMR proofs.
    ///
    /// Query keys are interpreted as BE u64 bytes representing leaf indices.
    fn query_items_to_leaf_indices(items: &[QueryItem], mmr_size: u64) -> Result<Vec<u64>, Error> {
        let leaf_count = grovedb_merkle_mountain_range::mmr_size_to_leaf_count(mmr_size);

        // Nothing to prove when MMR is empty
        if leaf_count == 0 {
            return Ok(Vec::new());
        }

        // Cap total expansion to avoid allocating billions of indices
        // for unbounded ranges. 10 million is generous for any real query.
        const MAX_INDICES: usize = 10_000_000;

        let max_idx = leaf_count - 1; // safe: leaf_count > 0
        let mut indices = Vec::new();

        for item in items {
            match item {
                QueryItem::Key(key) => {
                    let idx = Self::decode_be_u64(key)?;
                    if idx < leaf_count {
                        indices.push(idx);
                    }
                }
                QueryItem::RangeInclusive(range) => {
                    let start = Self::decode_be_u64(range.start())?;
                    let end = Self::decode_be_u64(range.end())?;
                    for idx in start..=end.min(max_idx) {
                        indices.push(idx);
                        if indices.len() > MAX_INDICES {
                            return Err(Error::InvalidInput("query range too large for MMR proof"));
                        }
                    }
                }
                QueryItem::Range(range) => {
                    let start = Self::decode_be_u64(&range.start)?;
                    let end = Self::decode_be_u64(&range.end)?;
                    for idx in start..end.min(leaf_count) {
                        indices.push(idx);
                        if indices.len() > MAX_INDICES {
                            return Err(Error::InvalidInput("query range too large for MMR proof"));
                        }
                    }
                }
                QueryItem::RangeFrom(range) => {
                    let start = Self::decode_be_u64(&range.start)?;
                    for idx in start..leaf_count {
                        indices.push(idx);
                        if indices.len() > MAX_INDICES {
                            return Err(Error::InvalidInput("query range too large for MMR proof"));
                        }
                    }
                }
                QueryItem::RangeTo(range) => {
                    let end = Self::decode_be_u64(&range.end)?;
                    for idx in 0..end.min(leaf_count) {
                        indices.push(idx);
                        if indices.len() > MAX_INDICES {
                            return Err(Error::InvalidInput("query range too large for MMR proof"));
                        }
                    }
                }
                QueryItem::RangeToInclusive(range) => {
                    let end = Self::decode_be_u64(&range.end)?;
                    for idx in 0..=end.min(max_idx) {
                        indices.push(idx);
                        if indices.len() > MAX_INDICES {
                            return Err(Error::InvalidInput("query range too large for MMR proof"));
                        }
                    }
                }
                QueryItem::RangeFull(..) => {
                    for idx in 0..leaf_count {
                        indices.push(idx);
                        if indices.len() > MAX_INDICES {
                            return Err(Error::InvalidInput("query range too large for MMR proof"));
                        }
                    }
                }
                QueryItem::RangeAfter(range) => {
                    let start = Self::decode_be_u64(&range.start)?;
                    for idx in start.saturating_add(1)..leaf_count {
                        indices.push(idx);
                        if indices.len() > MAX_INDICES {
                            return Err(Error::InvalidInput("query range too large for MMR proof"));
                        }
                    }
                }
                QueryItem::RangeAfterTo(range) => {
                    let start = Self::decode_be_u64(&range.start)?;
                    let end = Self::decode_be_u64(&range.end)?;
                    for idx in start.saturating_add(1)..end.min(leaf_count) {
                        indices.push(idx);
                        if indices.len() > MAX_INDICES {
                            return Err(Error::InvalidInput("query range too large for MMR proof"));
                        }
                    }
                }
                QueryItem::RangeAfterToInclusive(range) => {
                    let start = Self::decode_be_u64(range.start())?;
                    let end = Self::decode_be_u64(range.end())?;
                    for idx in start.saturating_add(1)..=end.min(max_idx) {
                        indices.push(idx);
                        if indices.len() > MAX_INDICES {
                            return Err(Error::InvalidInput("query range too large for MMR proof"));
                        }
                    }
                }
                QueryItem::AggregateCountOnRange(_) => {
                    return Err(Error::InvalidInput(
                        "AggregateCountOnRange is only supported on provable count trees, \
                         not on MMR trees",
                    ));
                }
                QueryItem::AggregateSumOnRange(_) => {
                    return Err(Error::InvalidInput(
                        "AggregateSumOnRange is only supported on provable sum trees, \
                         not on MMR trees",
                    ));
                }
                QueryItem::AggregateCountAndSumOnRange(_) => {
                    return Err(Error::InvalidInput(
                        "AggregateCountAndSumOnRange is only supported on \
                         ProvableCountProvableSumTree, not on MMR trees",
                    ));
                }
            }
        }

        indices.sort_unstable();
        indices.dedup();
        Ok(indices)
    }

    /// Convert query items to a position range [start, end) for BulkAppendTree.
    fn query_items_to_range(items: &[QueryItem], total_count: u64) -> Result<(u64, u64), Error> {
        let mut min_start = total_count;
        let mut max_end = 0u64;

        for item in items {
            match item {
                QueryItem::Key(key) => {
                    let pos = Self::decode_be_u64(key)?;
                    min_start = min_start.min(pos);
                    max_end = max_end.max(pos.saturating_add(1));
                }
                QueryItem::RangeInclusive(range) => {
                    let s = Self::decode_be_u64(range.start())?;
                    let e = Self::decode_be_u64(range.end())?;
                    min_start = min_start.min(s);
                    max_end = max_end.max(e.saturating_add(1));
                }
                QueryItem::Range(range) => {
                    let s = Self::decode_be_u64(&range.start)?;
                    let e = Self::decode_be_u64(&range.end)?;
                    min_start = min_start.min(s);
                    max_end = max_end.max(e);
                }
                QueryItem::RangeFrom(range) => {
                    let s = Self::decode_be_u64(&range.start)?;
                    min_start = min_start.min(s);
                    max_end = total_count;
                }
                QueryItem::RangeTo(range) => {
                    min_start = 0;
                    let e = Self::decode_be_u64(&range.end)?;
                    max_end = max_end.max(e);
                }
                QueryItem::RangeToInclusive(range) => {
                    min_start = 0;
                    let e = Self::decode_be_u64(&range.end)?;
                    max_end = max_end.max(e.saturating_add(1));
                }
                QueryItem::RangeFull(..) => {
                    min_start = 0;
                    max_end = total_count;
                }
                QueryItem::RangeAfter(range) => {
                    let s = Self::decode_be_u64(&range.start)?;
                    min_start = min_start.min(s.saturating_add(1));
                    max_end = total_count;
                }
                QueryItem::RangeAfterTo(range) => {
                    let s = Self::decode_be_u64(&range.start)?;
                    let e = Self::decode_be_u64(&range.end)?;
                    min_start = min_start.min(s.saturating_add(1));
                    max_end = max_end.max(e);
                }
                QueryItem::RangeAfterToInclusive(range) => {
                    let s = Self::decode_be_u64(range.start())?;
                    let e = Self::decode_be_u64(range.end())?;
                    min_start = min_start.min(s.saturating_add(1));
                    max_end = max_end.max(e.saturating_add(1));
                }
                QueryItem::AggregateCountOnRange(_) => {
                    return Err(Error::InvalidInput(
                        "AggregateCountOnRange is only supported on provable count trees, \
                         not on BulkAppendTree",
                    ));
                }
                QueryItem::AggregateSumOnRange(_) => {
                    return Err(Error::InvalidInput(
                        "AggregateSumOnRange is only supported on provable sum trees, \
                         not on BulkAppendTree",
                    ));
                }
                QueryItem::AggregateCountAndSumOnRange(_) => {
                    return Err(Error::InvalidInput(
                        "AggregateCountAndSumOnRange is only supported on \
                         ProvableCountProvableSumTree, not on BulkAppendTree",
                    ));
                }
            }
        }

        // Clamp to total_count
        max_end = max_end.min(total_count);
        Ok((min_start, max_end))
    }

    /// Decode a big-endian u64 from key bytes.
    fn decode_be_u64(key: &[u8]) -> Result<u64, Error> {
        if key.len() != 8 {
            return Err(Error::InvalidInput(
                "position key must be exactly 8 bytes (BE u64)",
            ));
        }
        let arr: [u8; 8] = key
            .try_into()
            .map_err(|_| Error::InvalidInput("invalid u64 key bytes"))?;
        Ok(u64::from_be_bytes(arr))
    }

    /// Decode a big-endian u16 from key bytes.
    fn decode_be_u16(key: &[u8]) -> Result<u16, Error> {
        if key.len() != 2 {
            return Err(Error::InvalidInput(
                "position key must be exactly 2 bytes (BE u16)",
            ));
        }
        let arr: [u8; 2] = key
            .try_into()
            .map_err(|_| Error::InvalidInput("invalid u16 key bytes"))?;
        Ok(u16::from_be_bytes(arr))
    }
}

#[cfg(test)]
mod tests {
    use grovedb_merk::proofs::query::QueryItem;

    use crate::{Error, GroveDb};

    /// Helper: encode a u16 as big-endian bytes.
    fn be_u16(v: u16) -> Vec<u8> {
        v.to_be_bytes().to_vec()
    }

    /// Helper: encode a u64 as big-endian bytes.
    fn be_u64(v: u64) -> Vec<u8> {
        v.to_be_bytes().to_vec()
    }

    // -----------------------------------------------------------------------
    // query_items_to_positions (u16, dense tree)
    // -----------------------------------------------------------------------

    #[test]
    fn range_after_u16_max_returns_empty() {
        // RangeAfter(u16::MAX) should produce empty: no index after 65535
        let items = vec![QueryItem::RangeAfter(be_u16(u16::MAX)..)];
        let result = GroveDb::query_items_to_positions(&items, 100).unwrap();
        assert!(result.is_empty(), "expected empty, got {:?}", result);
    }

    #[test]
    fn range_after_to_u16_max_returns_empty() {
        // RangeAfterTo(u16::MAX..100): saturated start >= end, so empty
        let items = vec![QueryItem::RangeAfterTo(be_u16(u16::MAX)..be_u16(100))];
        let result = GroveDb::query_items_to_positions(&items, 200).unwrap();
        assert!(result.is_empty(), "expected empty, got {:?}", result);
    }

    #[test]
    fn range_after_to_inclusive_u16_max_returns_empty() {
        // RangeAfterToInclusive(u16::MAX..=u16::MAX) with count=100:
        // saturated start (u16::MAX) > end.min(99), so empty
        let items = vec![QueryItem::RangeAfterToInclusive(
            be_u16(u16::MAX)..=be_u16(u16::MAX),
        )];
        let result = GroveDb::query_items_to_positions(&items, 100).unwrap();
        assert!(result.is_empty(), "expected empty, got {:?}", result);
    }

    #[test]
    fn range_after_normal_u16_works() {
        // RangeAfter(5) with count=10 should yield [6, 7, 8, 9]
        let items = vec![QueryItem::RangeAfter(be_u16(5)..)];
        let result = GroveDb::query_items_to_positions(&items, 10).unwrap();
        assert_eq!(result, vec![6, 7, 8, 9]);
    }

    // -----------------------------------------------------------------------
    // query_items_to_leaf_indices (u64, MMR)
    // -----------------------------------------------------------------------

    #[test]
    fn range_after_u64_max_returns_empty() {
        // RangeAfter(u64::MAX) should produce empty indices
        let items = vec![QueryItem::RangeAfter(be_u64(u64::MAX)..)];
        // mmr_size=7 -> leaf_count=4
        let result = GroveDb::query_items_to_leaf_indices(&items, 7).unwrap();
        assert!(result.is_empty(), "expected empty, got {:?}", result);
    }

    #[test]
    fn range_after_to_u64_max_returns_empty() {
        let items = vec![QueryItem::RangeAfterTo(be_u64(u64::MAX)..be_u64(100))];
        let result = GroveDb::query_items_to_leaf_indices(&items, 7).unwrap();
        assert!(result.is_empty(), "expected empty, got {:?}", result);
    }

    #[test]
    fn range_after_to_inclusive_u64_max_returns_empty() {
        let items = vec![QueryItem::RangeAfterToInclusive(
            be_u64(u64::MAX)..=be_u64(u64::MAX),
        )];
        // leaf_count=4, max_idx=3; saturated u64::MAX..=3 is empty
        let result = GroveDb::query_items_to_leaf_indices(&items, 7).unwrap();
        assert!(result.is_empty(), "expected empty, got {:?}", result);
    }

    // -----------------------------------------------------------------------
    // query_items_to_range (u64, BulkAppendTree)
    // -----------------------------------------------------------------------

    #[test]
    fn range_after_u64_max_range_no_overflow() {
        let items = vec![QueryItem::RangeAfter(be_u64(u64::MAX)..)];
        let (start, end) = GroveDb::query_items_to_range(&items, 100).unwrap();
        assert!(
            start >= end,
            "expected empty range, got ({}, {})",
            start,
            end
        );
    }

    #[test]
    fn key_u64_max_range_no_overflow() {
        let items = vec![QueryItem::Key(be_u64(u64::MAX))];
        let (start, end) = GroveDb::query_items_to_range(&items, 100).unwrap();
        assert!(
            start >= end,
            "expected empty range, got ({}, {})",
            start,
            end
        );
    }

    #[test]
    fn range_inclusive_u64_max_end_no_overflow() {
        let items = vec![QueryItem::RangeInclusive(be_u64(0)..=be_u64(u64::MAX))];
        let (start, end) = GroveDb::query_items_to_range(&items, 100).unwrap();
        assert_eq!(start, 0);
        assert_eq!(end, 100); // clamped to total_count
    }

    #[test]
    fn range_to_inclusive_u64_max_no_overflow() {
        let items = vec![QueryItem::RangeToInclusive(..=be_u64(u64::MAX))];
        let (start, end) = GroveDb::query_items_to_range(&items, 50).unwrap();
        assert_eq!(start, 0);
        assert_eq!(end, 50); // clamped
    }

    #[test]
    fn range_after_to_inclusive_u64_max_no_overflow() {
        let items = vec![QueryItem::RangeAfterToInclusive(
            be_u64(u64::MAX)..=be_u64(u64::MAX),
        )];
        let (start, end) = GroveDb::query_items_to_range(&items, 100).unwrap();
        assert!(
            start >= end,
            "expected empty range, got ({}, {})",
            start,
            end
        );
    }

    // -----------------------------------------------------------------------
    // AggregateCountOnRange rejection on non-provable-count tree types.
    //
    // `AggregateCountOnRange` is only meaningful against `ProvableCountTree`
    // and `ProvableCountSumTree` (their nodes commit a count via
    // `node_hash_with_count`). Dense, MMR, and BulkAppendTree have no such
    // commitment, so the index-resolution helpers must reject the variant
    // outright rather than silently fall through.
    // -----------------------------------------------------------------------

    #[test]
    fn dense_tree_rejects_aggregate_count_on_range() {
        let inner = QueryItem::RangeInclusive(be_u16(0)..=be_u16(5));
        let items = vec![QueryItem::AggregateCountOnRange(Box::new(inner))];
        let err = GroveDb::query_items_to_positions(&items, 100)
            .expect_err("dense tree must reject AggregateCountOnRange");
        match err {
            Error::InvalidInput(msg) => assert!(
                msg.contains("dense fixed-size") || msg.contains("provable count"),
                "unexpected message: {msg}"
            ),
            other => panic!("expected InvalidInput, got {:?}", other),
        }
    }

    #[test]
    fn mmr_tree_rejects_aggregate_count_on_range() {
        let inner = QueryItem::RangeInclusive(be_u64(0)..=be_u64(5));
        let items = vec![QueryItem::AggregateCountOnRange(Box::new(inner))];
        let err = GroveDb::query_items_to_leaf_indices(&items, 7)
            .expect_err("MMR must reject AggregateCountOnRange");
        match err {
            Error::InvalidInput(msg) => assert!(
                msg.contains("MMR") || msg.contains("provable count"),
                "unexpected message: {msg}"
            ),
            other => panic!("expected InvalidInput, got {:?}", other),
        }
    }

    #[test]
    fn bulk_append_tree_rejects_aggregate_count_on_range() {
        let inner = QueryItem::RangeInclusive(be_u64(0)..=be_u64(5));
        let items = vec![QueryItem::AggregateCountOnRange(Box::new(inner))];
        let err = GroveDb::query_items_to_range(&items, 100)
            .expect_err("BulkAppendTree must reject AggregateCountOnRange");
        match err {
            Error::InvalidInput(msg) => assert!(
                msg.contains("BulkAppendTree") || msg.contains("provable count"),
                "unexpected message: {msg}"
            ),
            other => panic!("expected InvalidInput, got {:?}", other),
        }
    }

    // -----------------------------------------------------------------------
    // AggregateSumOnRange rejection on non-provable-sum tree types.
    //
    // Same rationale as the count side: `AggregateSumOnRange` is only valid
    // against `ProvableSumTree` (binds sum into the node hash via
    // `node_hash_with_sum`). Dense / MMR / BulkAppend trees must reject.
    // -----------------------------------------------------------------------

    #[test]
    fn dense_tree_rejects_aggregate_sum_on_range() {
        let inner = QueryItem::RangeInclusive(be_u16(0)..=be_u16(5));
        let items = vec![QueryItem::AggregateSumOnRange(Box::new(inner))];
        let err = GroveDb::query_items_to_positions(&items, 100)
            .expect_err("dense tree must reject AggregateSumOnRange");
        match err {
            Error::InvalidInput(msg) => assert!(
                msg.contains("dense fixed-size") || msg.contains("provable sum"),
                "unexpected message: {msg}"
            ),
            other => panic!("expected InvalidInput, got {:?}", other),
        }
    }

    #[test]
    fn mmr_tree_rejects_aggregate_sum_on_range() {
        let inner = QueryItem::RangeInclusive(be_u64(0)..=be_u64(5));
        let items = vec![QueryItem::AggregateSumOnRange(Box::new(inner))];
        let err = GroveDb::query_items_to_leaf_indices(&items, 7)
            .expect_err("MMR must reject AggregateSumOnRange");
        match err {
            Error::InvalidInput(msg) => assert!(
                msg.contains("MMR") || msg.contains("provable sum"),
                "unexpected message: {msg}"
            ),
            other => panic!("expected InvalidInput, got {:?}", other),
        }
    }

    #[test]
    fn bulk_append_tree_rejects_aggregate_sum_on_range() {
        let inner = QueryItem::RangeInclusive(be_u64(0)..=be_u64(5));
        let items = vec![QueryItem::AggregateSumOnRange(Box::new(inner))];
        let err = GroveDb::query_items_to_range(&items, 100)
            .expect_err("BulkAppendTree must reject AggregateSumOnRange");
        match err {
            Error::InvalidInput(msg) => assert!(
                msg.contains("BulkAppendTree") || msg.contains("provable sum"),
                "unexpected message: {msg}"
            ),
            other => panic!("expected InvalidInput, got {:?}", other),
        }
    }

    // -----------------------------------------------------------------------
    // AggregateCountAndSumOnRange rejection on non-PCPS tree types.
    //
    // `AggregateCountAndSumOnRange` is only meaningful against
    // `ProvableCountProvableSumTree` — its nodes commit BOTH a count AND
    // a sum via `node_hash_with_count_and_sum`. Dense fixed-size merkle
    // trees, MMR trees, and BulkAppendTree have no such dual-axis
    // commitment, so the index-resolution helpers must reject the
    // variant outright rather than silently fall through.
    //
    // Mirrors `dense_tree_rejects_aggregate_count_on_range` /
    // `dense_tree_rejects_aggregate_sum_on_range` (and the MMR /
    // BulkAppendTree siblings). Each test pins exactly one of the three
    // helper functions' `AggregateCountAndSumOnRange` arms.
    // -----------------------------------------------------------------------

    #[test]
    fn dense_tree_rejects_aggregate_count_and_sum_on_range() {
        // Pins the `QueryItem::AggregateCountAndSumOnRange(_)` arm in
        // `query_items_to_positions` (the dense fixed-size merkle tree
        // index resolver). Same rationale as the ACOR / ASOR siblings:
        // dense trees have no per-node aggregate commitment, so the
        // combined-aggregate variant must be rejected up front.
        let inner = QueryItem::RangeInclusive(be_u16(0)..=be_u16(5));
        let items = vec![QueryItem::AggregateCountAndSumOnRange(Box::new(inner))];
        let err = GroveDb::query_items_to_positions(&items, 100)
            .expect_err("dense tree must reject AggregateCountAndSumOnRange");
        match err {
            Error::InvalidInput(msg) => assert!(
                msg.contains("dense fixed-size") || msg.contains("ProvableCountProvableSumTree"),
                "unexpected message: {msg}"
            ),
            other => panic!("expected InvalidInput, got {:?}", other),
        }
    }

    #[test]
    fn mmr_tree_rejects_aggregate_count_and_sum_on_range() {
        // Pins the `QueryItem::AggregateCountAndSumOnRange(_)` arm in
        // `query_items_to_leaf_indices` (the MMR tree leaf-index
        // resolver). MMR leaves carry only an opaque hash; there is no
        // per-leaf count or sum bound in the tree shape, so any
        // aggregate variant must be rejected at index resolution time.
        let inner = QueryItem::RangeInclusive(be_u64(0)..=be_u64(5));
        let items = vec![QueryItem::AggregateCountAndSumOnRange(Box::new(inner))];
        let err = GroveDb::query_items_to_leaf_indices(&items, 7)
            .expect_err("MMR must reject AggregateCountAndSumOnRange");
        match err {
            Error::InvalidInput(msg) => assert!(
                msg.contains("MMR") || msg.contains("ProvableCountProvableSumTree"),
                "unexpected message: {msg}"
            ),
            other => panic!("expected InvalidInput, got {:?}", other),
        }
    }

    #[test]
    fn bulk_append_tree_rejects_aggregate_count_and_sum_on_range() {
        // Pins the `QueryItem::AggregateCountAndSumOnRange(_)` arm in
        // `query_items_to_range` (the BulkAppendTree position-range
        // resolver). BulkAppendTree elements are append-only
        // positional items with no per-position aggregate commitment;
        // the combined-aggregate variant has no meaningful semantics
        // against them.
        let inner = QueryItem::RangeInclusive(be_u64(0)..=be_u64(5));
        let items = vec![QueryItem::AggregateCountAndSumOnRange(Box::new(inner))];
        let err = GroveDb::query_items_to_range(&items, 100)
            .expect_err("BulkAppendTree must reject AggregateCountAndSumOnRange");
        match err {
            Error::InvalidInput(msg) => assert!(
                msg.contains("BulkAppendTree") || msg.contains("ProvableCountProvableSumTree"),
                "unexpected message: {msg}"
            ),
            other => panic!("expected InvalidInput, got {:?}", other),
        }
    }

    #[test]
    fn prove_v1_missing_path_errors_preserve_exact_text() {
        use grovedb_version::version::GroveVersion;

        use crate::{
            operations::proof::{util::hex_to_ascii, ProveOptions},
            PathQuery, Query, SizedQuery,
        };

        let grove_version = GroveVersion::latest();
        let dir = tempfile::TempDir::new().unwrap();
        let db = GroveDb::open(dir.path()).unwrap();
        let tx = db.start_transaction();

        let mut q = Query::new();
        q.insert_key(b"k".to_vec());
        let path_query = PathQuery::new(vec![b"expected".to_vec()], SizedQuery::new(q, None, None));
        let validated =
            crate::query::validated::ValidatedPathQuery::for_proof(&path_query, grove_version)
                .unwrap();

        let missing: Vec<&[u8]> = vec![b"other".as_slice()];
        let mut limit_state = crate::operations::proof::V1LimitState::new(None);
        let err = match db
            .prove_subqueries_v1(
                &tx,
                missing.clone(),
                &validated,
                &mut limit_state,
                None,
                &ProveOptions::default(),
                0,
                grove_version,
            )
            .value
        {
            Err(err) => err,
            Ok(_) => panic!("missing path must error"),
        };
        let expected_msg = format!(
            "prove subqueries v1: path {} should be part of path_query {}",
            missing
                .iter()
                .map(|a| hex_to_ascii(a))
                .collect::<Vec<_>>()
                .join("/"),
            path_query
        );
        match err {
            Error::CorruptedPath(msg) => assert_eq!(msg, expected_msg),
            other => panic!("expected CorruptedPath, got {other:?}"),
        }

        let mut limit = None;
        let err = match db
            .generate_mmr_layer_proof(&missing, &path_query, 0, &mut limit, &tx, grove_version)
            .value
        {
            Err(err) => err,
            Ok(_) => panic!("missing MMR path must error"),
        };
        assert!(matches!(
            err,
            Error::CorruptedPath(ref msg) if msg == "MMR subtree path not in path_query"
        ));

        let err = match db
            .generate_bulk_append_layer_proof(
                &missing,
                &path_query,
                [0u8; 32],
                0,
                4,
                false,
                &mut limit,
                &tx,
                grove_version,
            )
            .value
        {
            Err(err) => err,
            Ok(_) => panic!("missing BulkAppendTree path must error"),
        };
        assert!(matches!(
            err,
            Error::CorruptedPath(ref msg) if msg == "BulkAppendTree subtree path not in path_query"
        ));

        let err = match db
            .generate_dense_tree_layer_proof(
                &missing,
                &path_query,
                0,
                4,
                &mut limit,
                &tx,
                grove_version,
            )
            .value
        {
            Err(err) => err,
            Ok(_) => panic!("missing DenseTree path must error"),
        };
        assert!(matches!(
            err,
            Error::CorruptedPath(ref msg) if msg == "DenseTree subtree path not in path_query"
        ));
    }
}
