use std::collections::{BTreeMap, BTreeSet};

use grovedb_merk::{
    calculate_chunk_depths, calculate_max_tree_depth_from_count,
    element::tree_type::ElementTreeTypeExtensions,
    proofs::{
        execute,
        query::{PathKey, ProofLimitMode, QueryProofVerify, VerifyOptions, PROOF_VERSION_LATEST},
        Decoder, Node, Op, Query,
    },
    tree::{axes_digest, combine_hash, combine_hash_three, value_hash, NULL_HASH},
    CryptoHash, TreeFeatureType,
};
use grovedb_version::{
    check_grovedb_v0, error::GroveVersionError, version::GroveVersion, TryFromVersioned,
    TryIntoVersioned,
};

use super::position_intervals::PositionIntervals;
#[cfg(feature = "proof_debug")]
use crate::operations::proof::util::{
    hex_to_ascii, path_as_slices_hex_to_ascii, path_hex_to_ascii,
};
use crate::{
    operations::proof::{
        indexed_axis::AxisEntries,
        util::{ProvedPathKeyOptionalValue, ProvedPathKeyValues},
        AxisDescentProof, GroveDBProof, GroveDBProofV0, GroveDBProofV1, LayerProof,
        MerkOnlyLayerProof, ProofBytes, ProveOptions,
    },
    query::{GroveTrunkQueryResult, HasSubquery, PathTrunkChunkQuery},
    query_result_type::PathKeyOptionalElementTrio,
    Element, Error, GroveDb, PathQuery,
};

/// One axis-ordered layer verified during a V1 walk: the full path to
/// the indexed tree whose axis was read, plus the traversal's verified
/// answer. Collected into a side channel because axis entries are
/// `(aggregate_value, original_key)` pairs, not elements — they do not
/// belong in the trio result set.
#[derive(Debug)]
pub(crate) struct AxisWalkOutcome {
    /// Full path (from the GroveDB root) of the indexed tree.
    pub(crate) path: Vec<Vec<u8>>,
    /// The traversal's verified answer.
    pub(crate) result: AxisWalkResult,
}

/// The verified answer of one read-mode layer, by shape family.
#[derive(Debug)]
pub(crate) enum AxisWalkResult {
    /// `TopK` / `Bounded`: the entries in walk order. `skipped` is the
    /// count-commitment-attested skip for paginated traversals, `None`
    /// for bounded ones (which do not skip).
    Entries {
        entries: AxisEntries,
        skipped: Option<u64>,
    },
    /// `RankOfKey`: the attested 0-based rank of the queried key.
    Rank { rank: u64 },
    /// `AggregateOverValueRange`: the attested aggregate over the value range.
    Aggregate { value: i128 },
    /// Sum-budget window: the matched `(key, value)` pairs, their net
    /// total, and the replay-attested stop condition.
    SumBudget {
        matches: Vec<(Vec<u8>, i64)>,
        total: i64,
        stop: SumBudgetStop,
    },
}

/// Why a verified sum-budget walk stopped — attested by the verifier's
/// fold replay over the proved window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SumBudgetStop {
    /// The running net sum reached the budget.
    BudgetReached,
    /// The match cap fired first.
    MatchLimitReached,
    /// The grove-version global scan cap fired first; more elements may
    /// exist beyond the window.
    HardScanCapReached,
    /// The query's ranges were exhausted before any stop condition.
    Exhausted,
}

/// The parent Merk row a lower layer hangs off: the element bytes the proof
/// carries, and the value hash the parent Merk commits for them.
///
/// A lower layer is bound to its parent when
/// `combine_hash(H(value_bytes), lower_root) == value_hash`. The append-only
/// (non-Merk) lower layers check this as soon as they have computed their
/// root, before they report any row, as the standalone
/// `BulkAppendTreeProof::verify_against_query` does. The MMR and dense
/// layers decode their leaves and entries while computing that root, which
/// the proof bytes bound; the bulk and commitment-tree layers decode chunk
/// blobs only after binding. This is defense in depth, not a resource
/// bound. The parent row is itself unauthenticated until the caller compares
/// the returned root with a trusted one, so a forger can make it consistent
/// with any lower root. Each extraction must bound its own work.
#[derive(Clone, Copy)]
struct ParentCommitment<'a> {
    value_bytes: &'a [u8],
    value_hash: &'a CryptoHash,
}

impl ParentCommitment<'_> {
    /// `Ok` when the parent commits to `lower_hash`; otherwise the value hash
    /// it would have to commit, `combine_hash(H(value_bytes), lower_hash)`.
    fn check(&self, lower_hash: &CryptoHash) -> Result<(), CryptoHash> {
        let combined_root_hash = combine_hash(value_hash(self.value_bytes).value(), lower_hash)
            .value()
            .to_owned();
        if self.value_hash != &combined_root_hash {
            return Err(combined_root_hash);
        }
        Ok(())
    }

    fn bind(&self, query: &PathQuery, lower_hash: &CryptoHash) -> Result<(), Error> {
        self.check(lower_hash).map_err(|combined_root_hash| {
            Error::InvalidProof(
                query.clone(),
                format!(
                    "V1 mismatch in lower layer hash, expected {}, got {}",
                    hex::encode(self.value_hash),
                    hex::encode(combined_root_hash)
                ),
            )
        })
    }
}

impl GroveDb {
    /// Verifies a proof against a path query with the given options, returning
    /// the root hash and deserialized results.
    pub fn verify_query_with_options(
        proof: &[u8],
        query: &PathQuery,
        options: VerifyOptions,
        grove_version: &GroveVersion,
    ) -> Result<(CryptoHash, Vec<PathKeyOptionalElementTrio>), Error> {
        check_grovedb_v0!(
            "verify_query_with_options",
            grove_version
                .grovedb_versions
                .operations
                .proof
                .verify_query_with_options
        );
        if options.absence_proofs_for_non_existing_searched_keys {
            // must have a limit
            query.query.limit.ok_or(Error::NotSupported(
                "limits must be set in verify_query_with_absence_proof".to_string(),
            ))?;
        }

        // Offset gate is centralized in `verify_proof_internal` — it
        // sees the envelope version and applies V0-rejects /
        // V1-relaxes uniformly across all entry points
        // (verify_query_with_options, verify_query_raw,
        // verify_query_get_parent_tree_info_with_options). Absence
        // assembly is the one consumer that can never serve an offset,
        // whatever the envelope — see
        // `PathQuery::reject_absence_proofs_with_offset`.

        // Query-shape gates run BEFORE the proof bytes are decoded: the
        // canonical decoder admits envelopes up to 256 MiB, and a query
        // this verifier cannot serve should refuse without paying for
        // (or error-shadowing) that parse. `verify_proof_internal`
        // re-checks as defense in depth.
        query.reject_unserved_per_instance_limits(grove_version)?;
        if options.absence_proofs_for_non_existing_searched_keys {
            query.reject_per_instance_limits("absence-proof verification")?;
            query.reject_absence_proofs_with_offset()?;
        }

        let grovedb_proof = super::decode_grovedb_proof_canonical(proof)?;

        let (root_hash, _, result) =
            Self::verify_proof_internal(&grovedb_proof, query, options, grove_version)?;

        Ok((root_hash, result))
    }

    /// The point of this query is to get the parent tree information which will
    /// be present because we are querying in a subtree
    pub fn verify_query_get_parent_tree_info_with_options(
        proof: &[u8],
        query: &PathQuery,
        options: VerifyOptions,
        grove_version: &GroveVersion,
    ) -> Result<(CryptoHash, TreeFeatureType, Vec<PathKeyOptionalElementTrio>), Error> {
        check_grovedb_v0!(
            "verify_query_get_parent_tree_info_with_options",
            grove_version
                .grovedb_versions
                .operations
                .proof
                .verify_query_get_parent_tree_info_with_options
        );

        if query.query.query.has_subquery() {
            return Err(Error::NotSupported(
                "getting the parent tree info is not available when using subqueries".to_string(),
            ));
        }
        if options.absence_proofs_for_non_existing_searched_keys {
            // must have a limit
            query.query.limit.ok_or(Error::NotSupported(
                "limits must be set in verify_query_with_absence_proof".to_string(),
            ))?;
        }

        // No offset gate here: like `verify_query_with_options`, this
        // entry defers to the envelope-aware gate in
        // `verify_proof_internal` (V0 rejects, V1 serves the
        // count-offset shape), so an offset-paginated V1 proof over a
        // provable count tree verifies here too (issue #707).

        // Pre-decode query-shape gate — see `verify_query_with_options`.
        query.reject_unserved_per_instance_limits(grove_version)?;
        if options.absence_proofs_for_non_existing_searched_keys {
            query.reject_per_instance_limits("absence-proof verification")?;
            query.reject_absence_proofs_with_offset()?;
        }

        let grovedb_proof = super::decode_grovedb_proof_canonical(proof)?;

        let (root_hash, tree_feature_type, result) =
            Self::verify_proof_internal(&grovedb_proof, query, options, grove_version)?;

        let tree_feature_type = tree_feature_type.ok_or(Error::InvalidProof(
            query.clone(),
            "query had no parent tree info, maybe it was for for root tree".to_string(),
        ))?;

        Ok((root_hash, tree_feature_type, result))
    }

    /// Verifies a proof against a path query and returns the root hash
    /// with raw (not deserialized) proved key-value results.
    pub fn verify_query_raw(
        proof: &[u8],
        query: &PathQuery,
        grove_version: &GroveVersion,
    ) -> Result<(CryptoHash, ProvedPathKeyValues), Error> {
        check_grovedb_v0!(
            "verify_query_raw",
            grove_version
                .grovedb_versions
                .operations
                .proof
                .verify_query_raw
        );
        // Pre-decode query-shape gate — see `verify_query_with_options`.
        query.reject_unserved_per_instance_limits(grove_version)?;

        let grovedb_proof = super::decode_grovedb_proof_canonical(proof)?;

        let (root_hash, _, result) = Self::verify_proof_raw_internal(
            &grovedb_proof,
            query,
            VerifyOptions {
                absence_proofs_for_non_existing_searched_keys: false,
                verify_proof_succinctness: false,
                include_empty_trees_in_result: true,
            },
            grove_version,
        )?;

        Ok((root_hash, result))
    }

    pub(crate) fn verify_proof_internal(
        proof: &GroveDBProof,
        query: &PathQuery,
        options: VerifyOptions,
        grove_version: &GroveVersion,
    ) -> Result<
        (
            CryptoHash,
            Option<TreeFeatureType>,
            Vec<PathKeyOptionalElementTrio>,
        ),
        Error,
    > {
        // Read-mode gate: axis / sum-budget reads are not verified by
        // this verifier. Fail closed rather than misreading such a
        // query as key selection and accepting a proof about the wrong
        // thing.
        query.reject_unserved_read_mode()?;

        // Per-instance limit gate: served by the V1 verifier from
        // GROVE_V4; older grove versions fail closed, and zero caps are
        // rejected as malformed. Absence-proof assembly stays rejected
        // regardless: its terminal-keys projection reports every
        // expected key the proof did not carry as absent, and which
        // keys an instance-capped walk carries is data-dependent — keys
        // beyond a cap would masquerade as proven-absent.
        query.reject_unserved_per_instance_limits(grove_version)?;
        if options.absence_proofs_for_non_existing_searched_keys {
            query.reject_per_instance_limits("absence-proof verification")?;
            // Same fail-closed reasoning for pagination: a count-offset
            // proof does not reveal which rows the offset skipped, so
            // the terminal-keys projection would report them as
            // absent. Envelope-independent, so it runs before the
            // V0/V1 offset gate below.
            query.reject_absence_proofs_with_offset()?;
        }

        // Offset gate centralized in `apply_count_offset_envelope_gate`:
        // V0 envelopes reject any non-zero offset (V0 is a shipped
        // wire format that never supported `SizedQuery::offset`);
        // V1 envelopes honor a non-zero offset if and only if the query
        // validates as offset-paginated. The tree-type check
        // (ProvableCountTree / ProvableCountSumTree /
        // ProvableCountProvableSumTree) happens in the V1 walk, on the
        // proved row of the tree the page reads: see
        // `validate_count_offset_host`.
        Self::apply_count_offset_envelope_gate(proof, query)?;

        match proof {
            GroveDBProof::V0(proof_v0) => {
                // The V0 verifier is a frozen wire format whose limit
                // accounting predates per-instance caps.
                query.reject_per_instance_limits("the V0 verifier")?;
                Self::verify_proof_v0_internal(proof_v0, query, options, grove_version)
            }
            GroveDBProof::V1(proof_v1) => {
                Self::verify_proof_v1_internal(proof_v1, query, options, grove_version)
            }
        }
    }

    /// Shared offset-envelope gate used by both `verify_proof_internal`
    /// and `verify_proof_raw_internal`. Returns `Ok(())` when the query
    /// has no non-zero offset (regular flow) or when the envelope is
    /// V1 and the query validates as offset-paginated. Returns
    /// `Error::NotSupported` when an offset is paired with a V0
    /// envelope (V0 never supported offsets and widening it would be a
    /// consensus-breaking change for shipped grove v1/v2), or whatever
    /// `validate_count_offset_paginated` returns for malformed V1
    /// offset queries. Factoring this out keeps the V0-rejects /
    /// V1-relaxes contract identical across every public entry point.
    fn apply_count_offset_envelope_gate(
        proof: &GroveDBProof,
        query: &PathQuery,
    ) -> Result<(), Error> {
        if !query.has_non_zero_offset() {
            return Ok(());
        }
        match proof {
            GroveDBProof::V0(_) => Err(Error::NotSupported(
                "offsets in path queries are not supported for proofs".to_string(),
            )),
            GroveDBProof::V1(_) => {
                query.validate_count_offset_paginated()?;
                Ok(())
            }
        }
    }

    fn verify_proof_v0_internal(
        proof: &GroveDBProofV0,
        query: &PathQuery,
        options: VerifyOptions,
        grove_version: &GroveVersion,
    ) -> Result<
        (
            CryptoHash,
            Option<TreeFeatureType>,
            Vec<PathKeyOptionalElementTrio>,
        ),
        Error,
    > {
        let mut result = Vec::new();
        let mut limit = query.query.limit;
        let mut last_tree_feature_type = None;
        let root_hash = Self::verify_layer_proof(
            &proof.root_layer,
            &proof.prove_options,
            query,
            &mut limit,
            &[],
            &mut result,
            &mut last_tree_feature_type,
            &options,
            0,
            grove_version,
        )?;

        if options.absence_proofs_for_non_existing_searched_keys {
            // must have a limit
            let max_results = query.query.limit.ok_or(Error::NotSupported(
                "limits must be set in verify_query_with_absence_proof".to_string(),
            ))? as usize;

            let terminal_keys = query.terminal_keys(max_results, grove_version)?;

            // convert the result set to a btree map
            let mut result_set_as_map: BTreeMap<PathKey, Option<Element>> = result
                .into_iter()
                .map(|(path, key, element)| ((path, key), element))
                .collect();
            #[cfg(feature = "proof_debug")]
            {
                println!(
                    "terminal keys are [{}] \n result set is [{}]",
                    terminal_keys
                        .iter()
                        .map(|(path, key)| format!(
                            "path: {} key: {}",
                            path_hex_to_ascii(path),
                            hex_to_ascii(key)
                        ))
                        .collect::<Vec<_>>()
                        .join(", "),
                    result_set_as_map
                        .iter()
                        .map(|((path, key), e)| {
                            let element_string = if let Some(e) = e {
                                e.to_string()
                            } else {
                                "None".to_string()
                            };
                            format!(
                                "path: {} key: {} element: {}",
                                path_hex_to_ascii(path),
                                hex_to_ascii(key),
                                element_string,
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }

            result = terminal_keys
                .into_iter()
                .map(|terminal_key| {
                    let element = result_set_as_map.remove(&terminal_key).flatten();
                    (terminal_key.0, terminal_key.1, element)
                })
                .collect();
        }

        Ok((root_hash, last_tree_feature_type, result))
    }

    pub(crate) fn verify_proof_raw_internal(
        proof: &GroveDBProof,
        query: &PathQuery,
        options: VerifyOptions,
        grove_version: &GroveVersion,
    ) -> Result<(CryptoHash, Option<TreeFeatureType>, ProvedPathKeyValues), Error> {
        // Same fail-closed read-mode and per-instance-limit gates as
        // `verify_proof_internal`.
        query.reject_unserved_read_mode()?;
        query.reject_unserved_per_instance_limits(grove_version)?;
        if options.absence_proofs_for_non_existing_searched_keys {
            query.reject_per_instance_limits("absence-proof verification")?;
            query.reject_absence_proofs_with_offset()?;
        }

        // Same V0-rejects / V1-relaxes envelope gate as
        // `verify_proof_internal` — see `apply_count_offset_envelope_gate`.
        Self::apply_count_offset_envelope_gate(proof, query)?;

        match proof {
            GroveDBProof::V0(proof_v0) => {
                // See `verify_proof_internal`: V0 predates per-instance
                // caps.
                query.reject_per_instance_limits("the V0 verifier")?;
                Self::verify_proof_raw_internal_v0(proof_v0, query, options, grove_version)
            }
            GroveDBProof::V1(proof_v1) => {
                Self::verify_proof_v1_raw_internal(proof_v1, query, options, grove_version)
            }
        }
    }

    fn verify_proof_raw_internal_v0(
        proof: &GroveDBProofV0,
        query: &PathQuery,
        options: VerifyOptions,
        grove_version: &GroveVersion,
    ) -> Result<(CryptoHash, Option<TreeFeatureType>, ProvedPathKeyValues), Error> {
        let mut result = Vec::new();
        let mut limit = query.query.limit;
        let mut last_tree_feature_type = None;
        let root_hash = Self::verify_layer_proof(
            &proof.root_layer,
            &proof.prove_options,
            query,
            &mut limit,
            &[],
            &mut result,
            &mut last_tree_feature_type,
            &options,
            0,
            grove_version,
        )?;
        Ok((root_hash, last_tree_feature_type, result))
    }

    fn verify_proof_v1_internal(
        proof: &GroveDBProofV1,
        query: &PathQuery,
        options: VerifyOptions,
        grove_version: &GroveVersion,
    ) -> Result<
        (
            CryptoHash,
            Option<TreeFeatureType>,
            Vec<PathKeyOptionalElementTrio>,
        ),
        Error,
    > {
        // V1 proofs do not embed ProveOptions — the verifier uses the default,
        // which closes the result-truncation attack where a malicious prover
        // could set decrease_limit_on_empty_sub_query_result to manipulate
        // how many results the verifier returns.
        let prove_options = ProveOptions::default();

        let mut result = Vec::new();
        let mut limit_state = super::V1LimitState::new(query.query.limit);
        let mut last_tree_feature_type = None;
        // This entry point serves key-selection queries only (read-mode
        // queries are gated out before reaching it), so axis outcomes
        // cannot occur; the collector exists to satisfy the walk.
        let mut axis_outcomes = Vec::new();
        let root_hash = Self::verify_layer_proof_v1(
            Self::merk_bytes_of_layer(&proof.root_layer, query)?,
            &proof.root_layer.lower_layers,
            &prove_options,
            query,
            query.query.query.has_instance_offset_anywhere(),
            &mut limit_state,
            None,
            &[],
            &mut result,
            &mut axis_outcomes,
            &mut last_tree_feature_type,
            &options,
            0,
            grove_version,
        )?;

        if options.absence_proofs_for_non_existing_searched_keys {
            let max_results = query.query.limit.ok_or(Error::NotSupported(
                "limits must be set in verify_query_with_absence_proof".to_string(),
            ))? as usize;

            let terminal_keys = query.terminal_keys(max_results, grove_version)?;

            let mut result_set_as_map: BTreeMap<PathKey, Option<Element>> = result
                .into_iter()
                .map(|(path, key, element)| ((path, key), element))
                .collect();

            result = terminal_keys
                .into_iter()
                .map(|terminal_key| {
                    let element = result_set_as_map.remove(&terminal_key).flatten();
                    (terminal_key.0, terminal_key.1, element)
                })
                .collect();
        }

        Ok((root_hash, last_tree_feature_type, result))
    }

    /// Run the V1 walk for a read-mode (axis-shaped) query, returning
    /// the reconstructed root hash, the trio result set (which for axis
    /// shapes carries only absence records and any incidental
    /// key-selection rows), and the collected axis outcomes.
    ///
    /// This is the one V1 entry that does NOT gate read-mode queries
    /// out — `verify_path_query` is its only caller and applies the
    /// shape grammar (`classify`) plus the envelope gate first.
    pub(crate) fn verify_proof_v1_with_axis_outcomes(
        proof: &GroveDBProofV1,
        query: &PathQuery,
        grove_version: &GroveVersion,
    ) -> Result<
        (
            CryptoHash,
            Vec<PathKeyOptionalElementTrio>,
            Vec<AxisWalkOutcome>,
        ),
        Error,
    > {
        let prove_options = ProveOptions::default();
        let options = VerifyOptions {
            absence_proofs_for_non_existing_searched_keys: false,
            verify_proof_succinctness: true,
            include_empty_trees_in_result: false,
        };
        let mut result = Vec::new();
        let mut limit_state = super::V1LimitState::new(query.query.limit);
        let mut last_tree_feature_type = None;
        let mut axis_outcomes = Vec::new();
        let root_hash = Self::verify_layer_proof_v1(
            Self::merk_bytes_of_layer(&proof.root_layer, query)?,
            &proof.root_layer.lower_layers,
            &prove_options,
            query,
            query.query.query.has_instance_offset_anywhere(),
            &mut limit_state,
            None,
            &[],
            &mut result,
            &mut axis_outcomes,
            &mut last_tree_feature_type,
            &options,
            0,
            grove_version,
        )?;
        Ok((root_hash, result, axis_outcomes))
    }

    fn verify_proof_v1_raw_internal(
        proof: &GroveDBProofV1,
        query: &PathQuery,
        options: VerifyOptions,
        grove_version: &GroveVersion,
    ) -> Result<(CryptoHash, Option<TreeFeatureType>, ProvedPathKeyValues), Error> {
        let prove_options = ProveOptions::default();

        let mut result = Vec::new();
        let mut limit_state = super::V1LimitState::new(query.query.limit);
        let mut last_tree_feature_type = None;
        // Key-selection-only entry point; see verify_proof_v1_internal.
        let mut axis_outcomes = Vec::new();
        let root_hash = Self::verify_layer_proof_v1(
            Self::merk_bytes_of_layer(&proof.root_layer, query)?,
            &proof.root_layer.lower_layers,
            &prove_options,
            query,
            query.query.query.has_instance_offset_anywhere(),
            &mut limit_state,
            None,
            &[],
            &mut result,
            &mut axis_outcomes,
            &mut last_tree_feature_type,
            &options,
            0,
            grove_version,
        )?;
        Ok((root_hash, last_tree_feature_type, result))
    }

    /// Checks one proved row of a query with a non-zero offset: the row of
    /// the tree the page reads (the last segment of `query.path`) must be a
    /// `ProvableCountTree`, a `ProvableCountSumTree` or a
    /// `ProvableCountProvableSumTree`, the hosts the prover serves
    /// (`check_count_offset_target_tree_type`).
    ///
    /// A page is a statement about counts: it skips `offset` rows by reading
    /// the aggregate each node commits as a number of rows. Only those three
    /// trees commit a count per node. The page's proof carries no trace of
    /// which tree it was built over, so the type has to come from here, the
    /// parent layer, where the row's bytes are bound to the root. An empty
    /// host has no layer to dispatch on and is refused here too, as the
    /// prover refuses it.
    ///
    /// `element` is the row with its wrappers removed.
    fn validate_count_offset_host(
        query: &PathQuery,
        parent: &[&[u8]],
        key: &[u8],
        element: &Element,
    ) -> Result<(), Error> {
        let Some((host_key, host_parent)) = query.path.split_last() else {
            return Ok(());
        };
        let is_host = host_key.as_slice() == key
            && host_parent.len() == parent.len()
            && host_parent
                .iter()
                .zip(parent)
                .all(|(expected, segment)| expected.as_slice() == *segment);
        if is_host
            && !matches!(
                element,
                Element::ProvableCountTree(..)
                    | Element::ProvableCountSumTree(..)
                    | Element::ProvableCountProvableSumTree(..)
                    | Element::ProvableCountProvableBigSumTree(..)
            )
        {
            return Err(Error::InvalidQuery(
                "count-offset paginated queries are only valid against \
                 ProvableCountTree / ProvableCountSumTree / ProvableCountProvableSumTree / \
                 ProvableCountProvableBigSumTree merks",
            ));
        }
        Ok(())
    }

    /// Count-offset leaf dispatch for `verify_layer_proof_v1`, its only
    /// caller. V0 envelopes never reach it: `apply_count_offset_envelope_gate`
    /// rejects any non-zero offset on a V0 envelope. The caller passes the
    /// unwrapped `merk_proof_bytes` and the `lower_layers_empty` flag; this
    /// helper runs `validate_count_offset_paginated`, the
    /// `verify_count_offset_on_range_proof` call, the item translation and
    /// the V1 strict-mode rejections of shapes an honest proof never
    /// surfaces.
    fn run_count_offset_layer_dispatch<T>(
        query: &PathQuery,
        merk_proof_bytes: &[u8],
        lower_layers_empty: bool,
        current_path: &[&[u8]],
        limit_left: &mut Option<u16>,
        result: &mut Vec<T>,
        grove_version: &GroveVersion,
    ) -> Result<CryptoHash, Error>
    where
        T: TryFromVersioned<ProvedPathKeyOptionalValue>,
        Error: From<<T as TryFromVersioned<ProvedPathKeyOptionalValue>>::Error>,
    {
        let inner_range = query.validate_count_offset_paginated()?.clone();
        let offset = query.query.offset.map(|o| o as u64).unwrap_or(0);
        let limit_u64 = query.query.limit.map(|l| l as u64);
        // Whether rows resolved through a reference skip the empty-tree check
        // below: not in V1..V4, as 6.1.1 shipped; from V5 they do.
        let exempt_resolved_references = match grove_version
            .grovedb_versions
            .operations
            .proof
            .count_offset_reference_empty_tree_rows
        {
            0 => false,
            1 => true,
            received => {
                return Err(Error::VersionError(
                    GroveVersionError::UnknownVersionMismatch {
                        method: "count_offset_reference_empty_tree_rows".to_string(),
                        known_versions: vec![0, 1],
                        received,
                    },
                ))
            }
        };
        let internal_query_for_dir = query
            .query_items_at_path(current_path, grove_version)?
            .ok_or_else(|| {
                Error::CorruptedPath(format!(
                    "count-offset verify: path {} should be part of path_query {}",
                    current_path
                        .iter()
                        .map(hex::encode)
                        .collect::<Vec<_>>()
                        .join("/"),
                    query
                ))
            })?;

        // The validator rejects subqueries, so an honest count-offset
        // leaf proof always has empty `lower_layers`. A non-empty
        // map here means the prover attached arbitrary child layers
        // that we would otherwise silently ignore (and which the V1
        // succinctness post-pass would not catch because we
        // short-circuit before it runs).
        if !lower_layers_empty {
            return Err(Error::InvalidProof(
                query.clone(),
                "count-offset leaf proof has unexpected lower_layers — \
                 validate_count_offset_paginated disallows subqueries, so \
                 no child layers should be present"
                    .to_string(),
            ));
        }

        let count_offset_result = grovedb_merk::proofs::query::verify_count_offset_on_range_proof(
            merk_proof_bytes,
            &inner_range,
            offset,
            limit_u64,
            internal_query_for_dir.left_to_right,
        )
        .unwrap()
        .map_err(|e| {
            Error::InvalidProof(
                query.clone(),
                format!("count-offset merk proof failed to verify: {}", e),
            )
        })?;

        // Translate each returned item into a `ProvedPathKeyOptionalValue`.
        // Use the merk-surfaced `value_hash` and `child_hash_verified`
        // verbatim rather than recomputing `value_hash(value)` — the
        // latter is wrong for tree-flavored entries (whose committed
        // value-hash is `combine_hash(H(value), child_root)`).
        //
        // Defense-in-depth: reject any returned value whose deserialized
        // element type is one of the four shapes an honest count-offset
        // proof never surfaces. The prover-side checks in
        // `emit_count_offset_proof` already block these, so an honest
        // proof will never reach this loop with them — but a forged
        // proof might, and we don't want to silently pass tampered
        // values through. The four rejected shapes are:
        //
        //   • **NonCounted-wrapped** entries — silently dropped in
        //     normal traversal (own_count = 0) and not surfaced via
        //     the merk's `returned_items`. If one appears here, the
        //     proof was forged.
        //   • **Raw Reference / ReferenceWithSumItem** — the prover now
        //     runs a reference post-pass on this short-circuit, so an
        //     honest proof surfaces the dereferenced TARGET here, never
        //     the reference itself. An unresolved one is malformed.
        //   • **Non-empty tree** — V1 strict-mode would require a
        //     `KVValueHashFeatureTypeWithChildHash` proof node here;
        //     accepting one without that would silently bypass the
        //     child-hash invariant the regular flow enforces.
        //   • **Any other unresolved row that is not a simple item or
        //     tree** — today the backward-references items. See the
        //     allowlist in the loop below.
        for item in count_offset_result.returned_items.iter() {
            let (path_key_optional_value, _) = Self::authenticate_count_offset_row(
                query,
                item,
                exempt_resolved_references,
                current_path,
                grove_version,
            )?;
            result.push(path_key_optional_value.try_into_versioned(grove_version)?);
            limit_left
                .iter_mut()
                .for_each(|limit| *limit = limit.saturating_sub(1));
        }
        Ok(count_offset_result.root_hash)
    }

    /// Authenticates one row a count-offset page returned, with the
    /// GroveDB-owned checks the global and local dispatchers share, and
    /// converts it to a proved row. Range selection, budget charging and
    /// result reporting stay in the dispatchers.
    ///
    /// `exempt_resolved_references` skips the empty-tree check for a row
    /// resolved through a reference; see
    /// `proof.count_offset_reference_empty_tree_rows`. Returns the proved row
    /// and the row's underlying element.
    fn authenticate_count_offset_row(
        query: &PathQuery,
        item: &grovedb_merk::proofs::query::CountOffsetReturnedItem,
        exempt_resolved_references: bool,
        current_path: &[&[u8]],
        grove_version: &GroveVersion,
    ) -> Result<(ProvedPathKeyOptionalValue, Element), Error> {
        // Reject non-Element bytes — a forged proof might surface raw
        // bytes that don't deserialize as any known Element type. The
        // count-offset prover only emits real Element bytes, so a
        // deserialization failure here means a malformed or forged
        // payload. Previously this branch silently fell through to the
        // `result.push` below, surfacing the unparsed bytes to the
        // caller.
        let elem = Element::deserialize(item.value.as_slice(), grove_version).map_err(|e| {
            Error::InvalidProof(
                query.clone(),
                format!(
                    "count-offset paginated proof returned non-Element bytes at \
                     key {}: {e}",
                    hex::encode(&item.key)
                ),
            )
        })?;
        // NonCounted-wrapped values are checked **before**
        // unwrapping via `into_underlying`, since the wrapper
        // itself is the rejected shape. The merk-level prover
        // already refuses to emit NonCounted entries of the proved
        // tree as value-bearing nodes, so an honest proof can never
        // surface one of the tree's OWN entries wrapped. Reject as
        // `InvalidProof` (forgery) rather than `NotSupported` to
        // make the distinction visible.
        //
        // A row resolved through a reference is the exception: a
        // reference commits to its terminal's stored bytes verbatim
        // (wrapper included — see `follow_reference_as_stored`), so
        // a target that lives wrapped in a count-bearing tree
        // legitimately surfaces here wrapped. The merk verifier
        // flags those rows, and the wrapper is looked through below
        // like everywhere else.
        if elem.is_non_counted() && !item.resolved_from_reference {
            return Err(Error::InvalidProof(
                query.clone(),
                format!(
                    "count-offset paginated proofs do not surface \
                     NonCounted-wrapped entries in returned items — proof at \
                     key {} appears forged",
                    hex::encode(&item.key)
                ),
            ));
        }
        let inner = elem.into_underlying();
        if inner.is_non_empty_tree() {
            return Err(Error::NotSupported(format!(
                "count-offset paginated proofs do not yet support \
                 non-empty tree return values (key {})",
                hex::encode(&item.key)
            )));
        }
        // A RAW reference must not reach the caller: the prover's
        // post-pass rewrites reference rows into resolved-value nodes,
        // so by this point `item.value` is the dereferenced TARGET and
        // `item.reference_element_hash` records that a reference was
        // resolved. Seeing an unresolved reference here means the proof
        // skipped the post-pass — reject rather than surface it.
        if inner.is_reference() {
            return Err(Error::InvalidProof(
                query.clone(),
                format!(
                    "count-offset paginated proof surfaced a raw \
                     Reference / ReferenceWithSumItem at key {} — the prover's \
                     reference post-pass rewrites these into resolved-value \
                     nodes, so an unresolved reference here is malformed",
                    hex::encode(&item.key)
                ),
            ));
        }
        // Allowlist the element types an unresolved row may hold
        // (defense in depth behind the merk-level allowlist in
        // `classify_self`). A row not resolved through a reference
        // is one of the count tree's own entries. An honest proof
        // surfaces only two kinds of entry here: simple items, on
        // `KVCount` / `KVCountSum`, which recompute `H(value)`, and
        // empty subtrees, checked against their committed hash
        // below. Any other type is a forgery. On a
        // `KVValueHashFeatureType` node the hash does not bind the
        // value bytes; on a `KVCount` / `KVCountSum` node the bytes
        // cannot match the committed root, because the tree never
        // stores that type. A backward-references item is a simple
        // item here: it arrives with its referrer list emptied, the
        // bytes `KVCount` / `KVCountSum` rehash. Rows resolved
        // through a reference are exempt: their value is the target,
        // which the `KVRefValueHash*` combine binds.
        if !item.resolved_from_reference {
            let element_type = inner.element_type();
            if !(element_type.has_simple_value_hash()
                || element_type.is_backward_references_item()
                || element_type.is_tree())
            {
                return Err(Error::InvalidProof(
                    query.clone(),
                    format!(
                        "count-offset paginated proof surfaced an element of type '{}' at key {}; \
                         a count tree's own rows are simple items or empty trees, and \
                         any other type rides on a node whose hash does not bind its \
                         value bytes, so the row is forged",
                        element_type.as_str(),
                        hex::encode(&item.key)
                    ),
                ));
            }
        }
        // Empty-tree value-hash equality check (defense-in-depth on
        // top of the merk-level KV→KVValueHash forgery guard).
        //
        // For an empty Merk subtree (`Tree(None, _)`, `SumTree(None,
        // ..)`, etc.), the committed value-hash is
        // `combine_hash(value_hash(value), NULL_HASH)`. The
        // proof-carried `item.value_hash` is structurally trusted by
        // the merk-level chain check (it's what the reconstruction
        // hashes); if it doesn't actually equal the expected
        // composition, the bytes were swapped without the proof
        // catching it. Recompute and compare.
        //
        // Skipped for non-tree elements (Items / SumItems) — their
        // value-hash IS `value_hash(value)` and is already enforced
        // by the merk-level KVCount path, which recomputes it via
        // `compute_value_hash` rather than trusting the proof.
        //
        // Resolved references already bind the target bytes through
        // combine_hash(reference_element_hash, H(target)), rather than
        // the direct tree's child-root commitment. V1..V4 still apply the
        // check to them, refusing the page as 6.1.1 did
        // (`proof.count_offset_reference_empty_tree_rows`).
        let reference_exempt = exempt_resolved_references && item.resolved_from_reference;
        if !reference_exempt && inner.is_any_tree() && !inner.is_non_empty_tree() {
            use grovedb_merk::tree::{
                axes_digest, combine_hash, combine_hash_three, value_hash, NULL_HASH,
            };
            let value_h = value_hash(item.value.as_slice()).unwrap();
            // Indexed trees (PCIT / PSIT / PCPSIT) commit a three-input
            // combine_hash_three(H(value), NULL_HASH, second) even when
            // empty — `second` is NULL_HASH for PCIT/PSIT and
            // axes_digest(zero_axes) for PCPSIT. The two-input
            // combine_hash form applies to every other empty tree. Mirror
            // the terminal-path fix so honest empty-indexed returns pass.
            let expected = match &inner {
                Element::ProvableCountIndexedTree(None, None, 0, _)
                | Element::ProvableSumIndexedTree(None, None, 0, _)
                | Element::ProvableBigSumIndexedTree(None, None, 0, _) => {
                    combine_hash_three(&value_h, &NULL_HASH, &NULL_HASH).unwrap()
                }
                Element::ProvableCountProvableSumIndexedTree(None, 0, 0, axes, _)
                | Element::ProvableCountProvableBigSumIndexedTree(None, 0, 0, axes, _)
                    if axes.iter().all(|(_, sk)| sk.is_none()) =>
                {
                    let zero_axes: Vec<(u8, grovedb_merk::CryptoHash)> =
                        axes.iter().map(|(t, _)| (*t, NULL_HASH)).collect();
                    let digest = axes_digest(&zero_axes).unwrap();
                    combine_hash_three(&value_h, &NULL_HASH, &digest).unwrap()
                }
                _ => combine_hash(&value_h, &NULL_HASH).unwrap(),
            };
            if expected != item.value_hash {
                return Err(Error::InvalidProof(
                    query.clone(),
                    format!(
                        "count-offset paginated proof: empty-tree return at key {} \
                         has value_hash {} but expected {} — possible KV→KVValueHash \
                         forgery",
                        hex::encode(&item.key),
                        hex::encode(item.value_hash),
                        hex::encode(expected),
                    ),
                ));
            }
        }
        let proved_key_optional_value = grovedb_merk::proofs::query::ProvedKeyOptionalValue {
            key: item.key.clone(),
            value: Some(item.value.clone()),
            proof: item.value_hash,
            child_hash_verified: item.child_hash_verified,
        };
        let path_key_optional_value = ProvedPathKeyOptionalValue::from_proved_key_value(
            current_path.iter().map(|p| p.to_vec()).collect(),
            proved_key_optional_value,
        );
        Ok((path_key_optional_value, inner))
    }

    /// Verify one local count-unit page using the query node's own skip.
    ///
    /// Returns the root hash and the number of rows the page returned. Every
    /// returned row counts against the budgets, as the prover counts it, but
    /// a direct empty plain `Tree` row is reported only with
    /// `include_empty_trees_in_result`, as on the ordinary V1 terminal path.
    #[allow(clippy::too_many_arguments)]
    fn run_local_count_offset_layer_dispatch<T>(
        query: &PathQuery,
        inner_range: &grovedb_merk::proofs::query::QueryItem,
        offset: u16,
        left_to_right: bool,
        merk_proof_bytes: &[u8],
        lower_layers_empty: bool,
        current_path: &[&[u8]],
        limit_left: &mut Option<u16>,
        include_empty_trees_in_result: bool,
        result: &mut Vec<T>,
        grove_version: &GroveVersion,
    ) -> Result<(CryptoHash, u16), Error>
    where
        T: TryFromVersioned<ProvedPathKeyOptionalValue>,
        Error: From<<T as TryFromVersioned<ProvedPathKeyOptionalValue>>::Error>,
    {
        let offset = u64::from(offset);
        let limit_u64 = limit_left.map(u64::from);

        if !lower_layers_empty {
            return Err(Error::InvalidProof(
                query.clone(),
                "local count-offset page has unexpected lower_layers — a local \
                 offset's node has no subqueries, so no child layers should be \
                 present"
                    .to_string(),
            ));
        }

        let count_offset_result = grovedb_merk::proofs::query::verify_count_offset_on_range_proof(
            merk_proof_bytes,
            inner_range,
            offset,
            limit_u64,
            left_to_right,
        )
        .unwrap()
        .map_err(|e| {
            Error::InvalidProof(
                query.clone(),
                format!("count-offset merk proof failed to verify: {}", e),
            )
        })?;

        let mut returned: u16 = 0;
        for item in count_offset_result.returned_items.iter() {
            // A local page exempts resolved references at every version that
            // serves one.
            let (path_key_optional_value, inner) = Self::authenticate_count_offset_row(
                query,
                item,
                true,
                current_path,
                grove_version,
            )?;
            let reported = include_empty_trees_in_result
                || item.resolved_from_reference
                || !matches!(inner, Element::Tree(None, _));
            returned = returned.saturating_add(1);
            if reported {
                result.push(path_key_optional_value.try_into_versioned(grove_version)?);
            }
            limit_left
                .iter_mut()
                .for_each(|limit| *limit = limit.saturating_sub(1));
        }
        Ok((count_offset_result.root_hash, returned))
    }

    /// The path a verified parent-tree echo is reported under. From
    /// `GROVE_V5` (`element.path_query_push` 2, the engine whose trusted
    /// reads echo parents) it is the parent's own path, as those reads report
    /// it; GROVE_V1..V4 verifiers keep reporting the descended path.
    fn parent_echo_path(
        current_path: &[&[u8]],
        descended_path: &[&[u8]],
        grove_version: &GroveVersion,
    ) -> Vec<Vec<u8>> {
        let reported = if grove_version.grovedb_versions.element.path_query_push >= 2 {
            current_path
        } else {
            descended_path
        };
        reported.iter().map(|p| p.to_vec()).collect()
    }

    /// Destructure a layer's proof body, rejecting non-Merk shapes. Callers
    /// pass the resulting slice to `verify_layer_proof_v1`.
    fn merk_bytes_of_layer<'a>(
        layer: &'a LayerProof,
        query: &PathQuery,
    ) -> Result<&'a [u8], Error> {
        match &layer.merk_proof {
            ProofBytes::Merk(bytes) => Ok(bytes.as_slice()),
            ProofBytes::MMR(_)
            | ProofBytes::BulkAppendTree(_)
            | ProofBytes::DenseTree(_)
            | ProofBytes::CommitmentTree(_)
            | ProofBytes::CountIndexedTree(_)
            | ProofBytes::IndexedTreeTerminal(_)
            | ProofBytes::IndexedTreeAxisDescent(_)
            | ProofBytes::SumBudgetWindow(_) => Err(Error::InvalidProof(
                query.clone(),
                "Expected Merk proof at this layer, got non-Merk proof type".to_string(),
            )),
        }
    }

    /// Verify one axis-ordered descent layer: the embedded
    /// (V1-envelope) counterpart of the standalone indexed-axis
    /// envelopes.
    ///
    /// Trust chain, strictly downward:
    /// 1. The secondary proof is verified for the query's traversal,
    ///    yielding the entries/aggregate AND the secondary's
    ///    reconstructed root hash — the attestation is **recomputed**,
    ///    never accepted as raw bytes.
    /// 2. The proved element's family is checked against the queried
    ///    axis, and the third `combine_hash_three` input is derived
    ///    (recomputed secondary root for PCIT/PSIT; `axes_digest` over
    ///    the payload's other-axes list plus the recomputed root for
    ///    PCPSIT). Forged `primary_root_hash` / `other_axes` fail the
    ///    binding below because they are part of its preimage.
    /// 3. `combine_hash_three(H(value), primary_root, digest)` must
    ///    equal the parent-committed `value_hash` the surrounding walk
    ///    already verified.
    ///
    /// On success the traversal's verified answer is pushed into
    /// `axis_outcomes` keyed by the indexed tree's full path.
    #[allow(clippy::too_many_arguments)]
    fn verify_axis_descent_layer(
        lower_layer: &LayerProof,
        axis_query: &grovedb_merk::proofs::query::AxisQuery,
        element_value_bytes: &[u8],
        parent_committed_hash: &CryptoHash,
        path: &[&[u8]],
        axis_outcomes: &mut Vec<AxisWalkOutcome>,
        query: &PathQuery,
        grove_version: &GroveVersion,
    ) -> Result<(), Error> {
        use grovedb_merk::proofs::query::{
            verify_aggregate_count_on_range_proof, verify_aggregate_sum_on_range_proof,
            verify_count_offset_on_range_proof, AxisTraversal, QueryItem as MerkQueryItemForRange,
        };

        use crate::operations::proof::indexed_axis::{
            canonical_row::is_wide_indexed_element_bytes,
            verify::{
                big_sum_aggregate_inner_range, count_aggregate_inner_range,
                decode_axis_entries_from_count_offset_items, decode_axis_entries_from_result_set,
                recompute_axis_binding_digest, sum_aggregate_inner_range,
            },
        };

        // Envelope gate: the axis descent is a V4 acceptance rule.
        if grove_version
            .grovedb_versions
            .operations
            .proof
            .axis_descent_in_v1_envelope
            != 1
        {
            return Err(Error::NotSupported(
                "axis-ordered descents in the V1 proof envelope are not accepted at this \
                 grove version"
                    .to_string(),
            ));
        }

        let ProofBytes::IndexedTreeAxisDescent(payload_bytes) = &lower_layer.merk_proof else {
            return Err(Error::InvalidProof(
                query.clone(),
                "the query node at this indexed tree is an axis read; its lower layer must \
                 carry ProofBytes::IndexedTreeAxisDescent"
                    .to_string(),
            ));
        };
        if !lower_layer.lower_layers.is_empty() {
            return Err(Error::InvalidProof(
                query.clone(),
                "an axis descent is terminal and must not carry further lower layers".to_string(),
            ));
        }
        let payload = AxisDescentProof::decode_canonical(payload_bytes)?;
        let axis = axis_query.axis;
        // The width of the proved tree's sum, which a row's key and carried
        // sum are rebuilt at. Read off `element_value_bytes`, which step 3
        // binds to the parent-committed hash: a width taken from bytes that
        // are not the tree's fails there.
        let wide_primary = is_wide_indexed_element_bytes(element_value_bytes)?;
        if payload.axis_tag != axis.tag() {
            return Err(Error::InvalidProof(
                query.clone(),
                format!(
                    "axis descent payload claims axis tag {} but the query reads axis {:?}",
                    payload.axis_tag, axis
                ),
            ));
        }
        if payload.rank.is_some()
            && !matches!(axis_query.traversal, AxisTraversal::RankOfKey { .. })
        {
            return Err(Error::InvalidProof(
                query.clone(),
                "axis descent payload carries a rank but the traversal is not RankOfKey"
                    .to_string(),
            ));
        }

        // 1. Verify the secondary proof for the query's traversal,
        //    recomputing the secondary root hash.
        let (secondary_root_hash, walk_result) = match &axis_query.traversal {
            AxisTraversal::RankedPage { k, offset } => {
                let inner_range = MerkQueryItemForRange::RangeFull(std::ops::RangeFull);
                let res = verify_count_offset_on_range_proof(
                    &payload.secondary_proof,
                    &inner_range,
                    *offset,
                    Some(*k as u64),
                    !axis_query.descending,
                )
                .unwrap()
                .map_err(|e| {
                    Error::InvalidProof(
                        query.clone(),
                        format!("axis descent: secondary count-offset proof failed: {e}"),
                    )
                })?;
                let entries = decode_axis_entries_from_count_offset_items(
                    axis,
                    wide_primary,
                    &res.returned_items,
                    &payload.target_chains,
                    grove_version,
                )?;
                (
                    res.root_hash,
                    AxisWalkResult::Entries {
                        entries,
                        skipped: Some(res.skipped),
                    },
                )
            }
            AxisTraversal::RankOfKey { key } => {
                let Some(rank) = payload.rank else {
                    return Err(Error::InvalidProof(
                        query.clone(),
                        "axis descent for a rank-of-key traversal must carry the rank".to_string(),
                    ));
                };
                let inner_range = MerkQueryItemForRange::RangeFull(std::ops::RangeFull);
                let res = verify_count_offset_on_range_proof(
                    &payload.secondary_proof,
                    &inner_range,
                    rank,
                    Some(1),
                    !axis_query.descending,
                )
                .unwrap()
                .map_err(|e| {
                    Error::InvalidProof(
                        query.clone(),
                        format!("axis descent: rank count-offset proof failed: {e}"),
                    )
                })?;
                // The count commitments attest the skip; the claimed
                // rank must be fully realized (not merely "walk ran
                // out"), and the single yielded entry must be the
                // queried key.
                if res.skipped != rank {
                    return Err(Error::InvalidProof(
                        query.clone(),
                        format!(
                            "axis descent: claimed rank {rank} but the count commitments \
                             attest {} skipped entries",
                            res.skipped
                        ),
                    ));
                }
                let entries = decode_axis_entries_from_count_offset_items(
                    axis,
                    wide_primary,
                    &res.returned_items,
                    &payload.target_chains,
                    grove_version,
                )?;
                let yielded_key = entries.first_original_key().map(|k| k.to_vec());
                if yielded_key.as_deref() != Some(key.as_slice()) {
                    return Err(Error::InvalidProof(
                        query.clone(),
                        format!(
                            "axis descent: the entry at rank {rank} is {:?}, not the queried \
                             key {}",
                            yielded_key.map(hex::encode),
                            hex::encode(key),
                        ),
                    ));
                }
                (res.root_hash, AxisWalkResult::Rank { rank })
            }
            AxisTraversal::Bounded { limit, .. } => {
                if payload.secondary_proof.is_empty() {
                    // Empty-secondary convention (mirrors the
                    // count-offset and aggregate-on-range verifiers):
                    // empty proof bytes resolve to a NULL_HASH secondary
                    // root and no entries. Sound because the binding
                    // below only passes when the element genuinely
                    // commits an empty secondary — claiming emptiness
                    // for a populated one needs a Blake3 second
                    // preimage.
                    (
                        NULL_HASH,
                        AxisWalkResult::Entries {
                            entries: AxisEntries::empty_for_axis(axis),
                            skipped: None,
                        },
                    )
                } else {
                    let secondary_query =
                        crate::query::axis_lowering::axis_bounded_merk_query(axis_query)?;
                    let left_to_right = secondary_query.left_to_right;
                    // Strict mode (#863): the secondary stream must be
                    // encoded in the family of the direction it is
                    // walked in, or an upright stream handed to a
                    // descending axis read would fill the page from the
                    // wrong end of the range. The strict value checks
                    // that come with it are moot here — the axis
                    // decoders consume only `proved.key`, bound into the
                    // recomputed secondary root — but harmless.
                    let (root, res) = secondary_query
                        .execute_proof(
                            &payload.secondary_proof,
                            Some(*limit),
                            left_to_right,
                            PROOF_VERSION_LATEST,
                        )
                        .unwrap()
                        .map_err(|e| {
                            Error::InvalidProof(
                                query.clone(),
                                format!("axis descent: secondary range proof failed: {e}"),
                            )
                        })?;
                    let entries = decode_axis_entries_from_result_set(
                        axis,
                        wide_primary,
                        &res.result_set,
                        &payload.target_chains,
                        grove_version,
                    )?;
                    (
                        root,
                        AxisWalkResult::Entries {
                            entries,
                            skipped: None,
                        },
                    )
                }
            }
            AxisTraversal::AggregateOverValueRange { lo, hi, fold } => {
                // The byte range follows the AXIS; the walker follows
                // the FOLD — the same split the prover makes, through
                // the same range reconstructors, so the two sides
                // cannot drift on clamping, degenerate, or
                // out-of-domain shapes.
                let inner_range = match axis {
                    grovedb_merk::proofs::query::IndexAxis::Count => {
                        count_aggregate_inner_range(*lo, *hi)
                    }
                    grovedb_merk::proofs::query::IndexAxis::Sum => {
                        sum_aggregate_inner_range(*lo, *hi)
                    }
                    grovedb_merk::proofs::query::IndexAxis::BigSum => match fold {
                        grovedb_merk::proofs::query::AggregateFold::Population => {
                            big_sum_aggregate_inner_range(*lo, *hi)
                        }
                        grovedb_merk::proofs::query::AggregateFold::Total => {
                            return Err(Error::InvalidProof(
                                query.clone(),
                                "axis descent: the BigSum axis has no value-range total"
                                    .to_string(),
                            ));
                        }
                    },
                    grovedb_merk::proofs::query::IndexAxis::Avg => {
                        return Err(Error::InvalidProof(
                            query.clone(),
                            "axis descent: value-range aggregates are not defined for the \
                             Avg axis"
                                .to_string(),
                        ));
                    }
                };
                match fold {
                    grovedb_merk::proofs::query::AggregateFold::Population => {
                        let (root, count) = verify_aggregate_count_on_range_proof(
                            &payload.secondary_proof,
                            &inner_range,
                        )
                        .unwrap()
                        .map_err(|e| {
                            Error::InvalidProof(
                                query.clone(),
                                format!("axis descent: population proof failed: {e}"),
                            )
                        })?;
                        (
                            root,
                            AxisWalkResult::Aggregate {
                                value: count as i128,
                            },
                        )
                    }
                    grovedb_merk::proofs::query::AggregateFold::Total => {
                        let (root, sum) = verify_aggregate_sum_on_range_proof(
                            &payload.secondary_proof,
                            &inner_range,
                        )
                        .unwrap()
                        .map_err(|e| {
                            Error::InvalidProof(
                                query.clone(),
                                format!("axis descent: total proof failed: {e}"),
                            )
                        })?;
                        (root, AxisWalkResult::Aggregate { value: sum as i128 })
                    }
                }
            }
        };

        // 2. Family check + third-input digest, with the RECOMPUTED
        //    secondary root.
        let digest = recompute_axis_binding_digest(
            element_value_bytes,
            axis,
            &secondary_root_hash,
            &payload.other_axes_root_hashes,
            payload.target_is_pcpsit,
            "axis descent",
        )?;

        // 3. Parent binding.
        let combined = combine_hash_three(
            value_hash(element_value_bytes).value(),
            &payload.primary_root_hash,
            &digest,
        )
        .value()
        .to_owned();
        if parent_committed_hash != &combined {
            return Err(Error::InvalidProof(
                query.clone(),
                format!(
                    "axis descent binding mismatch: parent committed {}, recomputed {}",
                    hex::encode(parent_committed_hash),
                    hex::encode(combined),
                ),
            ));
        }

        axis_outcomes.push(AxisWalkOutcome {
            path: path.iter().map(|segment| segment.to_vec()).collect(),
            result: walk_result,
        });
        Ok(())
    }

    /// Verify one sum-budget window layer: execute the carried Merk
    /// proof with the query's own items and **replay the budget fold**
    /// — the exact per-element arithmetic of the trusted read engine,
    /// with the provable semantics (skip non-sum elements, skip
    /// references) — over the proved elements in walk order.
    ///
    /// The replay attests the stop condition: a window that continues
    /// past a fired stop, claims exhaustion while a stop fired, or
    /// claims a stop that never fired is rejected. Returns the window
    /// proof's reconstructed root hash, which the surrounding walk
    /// binds through the ordinary `combine_hash(H(value), child_root)`
    /// parent check.
    fn verify_sum_budget_window_layer(
        payload_bytes: &[u8],
        path: &[&[u8]],
        axis_outcomes: &mut Vec<AxisWalkOutcome>,
        query: &PathQuery,
        grove_version: &GroveVersion,
    ) -> Result<CryptoHash, Error> {
        use crate::operations::proof::SumBudgetWindowProof;

        // Envelope gate: sum-budget windows are a V4 acceptance rule.
        if grove_version
            .grovedb_versions
            .operations
            .proof
            .sum_budget_in_v1_envelope
            != 1
        {
            return Err(Error::NotSupported(
                "sum-budget windows in the V1 proof envelope are not accepted at this grove \
                 version"
                    .to_string(),
            ));
        }
        let Some(budget) = query.sum_budget_read_at_path(path).copied() else {
            return Err(Error::InvalidProof(
                query.clone(),
                "the proof carries a sum-budget window at a path whose query node is not a \
                 sum-budget read"
                    .to_string(),
            ));
        };
        let node = &query.query.query;

        let payload = SumBudgetWindowProof::decode_canonical(payload_bytes)?;

        // Execute the window proof with the query's own items and
        // direction. When the prover claims exhaustion the proof must
        // stand WITHOUT a limit (the range end is proven); otherwise it
        // is limited to the claimed window.
        let mut window_query = Query::new_with_direction(node.left_to_right);
        window_query.items = node.items.clone();
        let execute_limit = if payload.exhausted {
            None
        } else {
            Some(payload.window_len)
        };
        let (window_root, window_result) = window_query
            .execute_proof(
                &payload.merk_proof,
                execute_limit,
                node.left_to_right,
                PROOF_VERSION_LATEST,
            )
            .unwrap()
            .map_err(|e| {
                Error::InvalidProof(
                    query.clone(),
                    format!("sum-budget window proof failed to execute: {e}"),
                )
            })?;

        // Present rows only, in walk order, each kept WITH its binding
        // evidence (the merk-surfaced value hash and whether a child hash
        // was verified); absent keys (value None) are covered by the
        // proof but never scanned by the engine.
        let window: Vec<(&Vec<u8>, &Vec<u8>, &CryptoHash, bool)> = window_result
            .result_set
            .iter()
            .filter_map(|row| {
                row.value
                    .as_ref()
                    .map(|value| (&row.key, value, &row.proof, row.child_hash_verified))
            })
            .collect();
        if window.len() != payload.window_len as usize {
            return Err(Error::InvalidProof(
                query.clone(),
                format!(
                    "sum-budget window claims {} scanned elements but the proof yields {}",
                    payload.window_len,
                    window.len()
                ),
            ));
        }

        // Replay the budget fold with the engine's exact arithmetic.
        let mut remaining: i64 = i64::try_from(budget.sum_limit)
            .map_err(|_| Error::InvalidQuery("sum-budget limit must fit in i64"))?;
        let mut matches_left = budget.match_limit;
        let global_cap = grove_version
            .grovedb_versions
            .query_limits
            .max_aggregate_sum_query_elements_scanned;
        let mut scanned: u16 = 0;
        let mut matches: Vec<(Vec<u8>, i64)> = Vec::new();
        let mut hard_cap_tripped = false;

        for (key, value_bytes, row_value_hash, child_hash_verified) in &window {
            // Pre-element conditions (the engine's loop guards): a
            // window that continues past a fired stop hides where the
            // walk really ended.
            if remaining <= 0 || matches_left == Some(0) || hard_cap_tripped {
                return Err(Error::InvalidProof(
                    query.clone(),
                    "sum-budget window continues past its stop condition".to_string(),
                ));
            }
            // Binding evidence (#870): the fold/skip decision below reads
            // the element bytes, so they must be the bytes the root
            // commits. An item row is bound when the merk verifier hashed
            // its value itself (`H(value) == value_hash`); a composite row
            // (tree, reference) is bound only when the merk verifier
            // checked `combine_hash(H(value), child_hash) == value_hash`
            // on a node carrying the child hash. A backward-references
            // item row is an item row: it arrives with its referrer list
            // emptied, the bytes its value hash is taken over.
            // A bare `KVValueHash` row satisfies neither: its bytes are
            // free for a prover to rewrite under a genuine root, which is
            // exactly how a sum item could be disguised as a tree and
            // dropped.
            let simply_bound = value_hash(value_bytes).value() == *row_value_hash;
            if !simply_bound && !*child_hash_verified {
                return Err(Error::InvalidProof(
                    query.clone(),
                    format!(
                        "sum-budget window row {} presents element bytes the proof does not \
                         bind: a composite row must carry its child hash",
                        hex::encode(key)
                    ),
                ));
            }
            scanned = scanned.saturating_add(1);
            if scanned > global_cap {
                // The engine counts the tripping element but does not
                // process it.
                hard_cap_tripped = true;
                continue;
            }
            let element = Element::deserialize(value_bytes, grove_version)?;
            // Provable fold semantics: references and non-sum elements
            // are skipped (they cannot be replayed / do not contribute).
            // Their bytes are authenticated above, so the skip is too.
            if element.is_reference() || !element.is_sum_item() {
                continue;
            }
            // A plain sum item commits the plain hash of its bytes, and
            // the merk verifier refuses item elements on child-hash nodes
            // at proof version 1, so a row that reaches the fold is either
            // simply bound or — for the backward-references sum items —
            // bound through the recomputed referrer-list combination.
            debug_assert!(
                simply_bound || *child_hash_verified,
                "a folded sum item row must be bound by its own hash or a recomputed \
                 combined hash"
            );
            let value = match element.into_underlying() {
                Element::SumItem(value, _)
                | Element::ItemWithSumItem(_, value, _)
                | Element::SumItemWithBackwardsReferences(value, _, _)
                | Element::ItemWithSumItemWithBackwardsReferences(_, value, _, _) => value,
                _ => {
                    return Err(Error::InvalidProof(
                        query.clone(),
                        "sum-budget window element passed the sum-item check but carries no \
                         sum value"
                            .to_string(),
                    ));
                }
            };
            matches.push(((*key).clone(), value));
            if let Some(limit) = matches_left.as_mut() {
                *limit = limit.saturating_sub(1);
            }
            remaining = remaining.saturating_sub(value);
        }

        let stop_fired = remaining <= 0 || matches_left == Some(0) || hard_cap_tripped;
        if payload.exhausted && stop_fired {
            return Err(Error::InvalidProof(
                query.clone(),
                "sum-budget window claims exhaustion but a stop condition fired within it"
                    .to_string(),
            ));
        }
        if !payload.exhausted && !stop_fired {
            return Err(Error::InvalidProof(
                query.clone(),
                "sum-budget window claims a stop condition but none fired within it — the \
                 window is short of the real stop"
                    .to_string(),
            ));
        }

        let stop = if payload.exhausted {
            SumBudgetStop::Exhausted
        } else if remaining <= 0 {
            SumBudgetStop::BudgetReached
        } else if matches_left == Some(0) {
            SumBudgetStop::MatchLimitReached
        } else {
            SumBudgetStop::HardScanCapReached
        };
        let total = matches
            .iter()
            .map(|(_, value)| *value)
            .fold(0i64, |acc, v| acc.saturating_add(v));

        axis_outcomes.push(AxisWalkOutcome {
            path: path.iter().map(|segment| segment.to_vec()).collect(),
            result: AxisWalkResult::SumBudget {
                matches,
                total,
                stop,
            },
        });
        Ok(window_root)
    }

    /// Derive a Merk layer's root hash without reporting any of its rows.
    ///
    /// Used when a subset verification stops at a tree ELEMENT that the proof
    /// descended into: the parent still has to bind the element bytes with
    /// `combine_hash(H(value), child_root)`, but none of the child layer's rows
    /// belong in this query's result set. An empty query walks the proof for
    /// its root and matches nothing, so no row is produced and no limit is
    /// consumed.
    ///
    /// The layer's own `lower_layers` are deliberately not descended into. The
    /// root returned here is computed from this layer's nodes alone, whose
    /// value hashes already commit to everything beneath them; the deeper
    /// layers exist only to authenticate rows that are not being reported.
    fn merk_layer_root_hash(
        merk_proof_bytes: &[u8],
        query: &PathQuery,
    ) -> Result<CryptoHash, Error> {
        // The layer was emitted in the direction of the query that
        // generated the proof, which this (subset) query does not know.
        // No row is reported, so the direction carries no semantics
        // here; it only has to match the stream's own family for the
        // #863 orientation check, which still refuses a mixed stream.
        let left_to_right = grovedb_merk::proofs::query::proof_stream_direction(merk_proof_bytes)
            .map_err(|e| {
                Error::InvalidProof(
                    query.clone(),
                    format!("Invalid V1 lower layer proof (root derivation): {}", e),
                )
            })?
            .unwrap_or(true);
        let (root_hash, _) = Query::new_with_direction(left_to_right)
            .execute_proof(merk_proof_bytes, None, left_to_right, PROOF_VERSION_LATEST)
            .unwrap()
            .map_err(|e| {
                Error::InvalidProof(
                    query.clone(),
                    format!("Invalid V1 lower layer proof (root derivation): {}", e),
                )
            })?;
        Ok(root_hash)
    }

    /// Takes the layer's Merk proof BYTES and its lower layers separately
    /// rather than a `&LayerProof`.
    ///
    /// The indexed-tree descent needs to recurse with a different proof body
    /// (the primary proof carved out of the indexed envelope) but the SAME
    /// descendant layers. Passing a `&LayerProof` forced it to synthesize one,
    /// which meant deep-copying the whole `lower_layers` map at every nesting
    /// level — O(depth x payload) memory on a proof whose depth and payload an
    /// untrusted peer chooses. Splitting the parameters lets that descent pass
    /// a borrowed slice and a borrowed map, so nothing is copied.
    ///
    /// `local_offsets_present` is `has_instance_offset_anywhere` of `query`.
    /// Every layer shares the query, so the entry point scans it once.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn verify_layer_proof_v1<T>(
        merk_proof_bytes: &[u8],
        lower_layers: &BTreeMap<Vec<u8>, LayerProof>,
        prove_options: &ProveOptions,
        query: &PathQuery,
        local_offsets_present: bool,
        limit_state: &mut super::V1LimitState,
        inherited_instance: Option<u16>,
        current_path: &[&[u8]],
        result: &mut Vec<T>,
        axis_outcomes: &mut Vec<AxisWalkOutcome>,
        last_parent_tree_type: &mut Option<TreeFeatureType>,
        options: &VerifyOptions,
        current_depth: usize,
        grove_version: &GroveVersion,
    ) -> Result<CryptoHash, Error>
    where
        T: TryFromVersioned<ProvedPathKeyOptionalValue>,
        Error: From<<T as TryFromVersioned<ProvedPathKeyOptionalValue>>::Error>,
    {
        if current_depth > super::MAX_PROOF_DEPTH {
            return Err(Error::InvalidProof(
                query.clone(),
                "proof verification exceeded maximum depth limit".to_string(),
            ));
        }
        // Count-offset paginated dispatch (v1 verify). Fires when:
        //   - we're at the leaf level (current_path == query.path), and
        //   - the path query has a non-zero offset, and
        //   - it validates as count-offset-paginated (syntactic gate
        //     already passed at the top entry, so this should
        //     always succeed for honest callers but we double-check
        //     to surface invariant violations cleanly).
        //
        // On match: route to the merk-level
        // `verify_count_offset_on_range_proof`, convert the returned
        // items into `ProvedPathKeyOptionalValue`s the rest of the
        // verifier pipeline expects, and return the leaf merk's root
        // hash so the parent layer's `combine_hash(H(value),
        // lower_hash)` chain check matches.
        if current_path.len() == query.path.len() && query.has_non_zero_offset() {
            // Count-offset queries reject per-instance limits, so the
            // effective budget here is just the global one; the temp
            // keeps the dispatch's own accounting and reports the
            // consumed slots back through the shared state.
            let mut count_offset_limit = limit_state.effective_layer_limit(inherited_instance);
            let count_offset_before = count_offset_limit;
            let dispatch_result = Self::run_count_offset_layer_dispatch(
                query,
                merk_proof_bytes,
                lower_layers.is_empty(),
                current_path,
                &mut count_offset_limit,
                result,
                grove_version,
            );
            let consumed = count_offset_before
                .unwrap_or(0)
                .saturating_sub(count_offset_limit.unwrap_or(0));
            limit_state.charge_rows(consumed);
            return dispatch_result;
        }

        let internal_query = query
            .query_items_at_path(current_path, grove_version)?
            .ok_or_else(|| {
                Error::CorruptedPath(format!(
                    "verify v1: path {} should be part of path_query {}",
                    current_path
                        .iter()
                        .map(hex::encode)
                        .collect::<Vec<_>>()
                        .join("/"),
                    query
                ))
            })?;

        // This frame's per-instance budget — fresh for this subtree,
        // bounded by every enclosing cap; `None` throughout on queries
        // without per-instance limits. Mirrors `prove_subqueries_v1`.
        let mut frame_instance =
            super::V1LimitState::min_caps(inherited_instance, internal_query.instance_limit);

        if let Some(offset) = internal_query.instance_offset {
            let mut effective = limit_state.effective_layer_limit(frame_instance);
            let (hash, returned) = Self::run_local_count_offset_layer_dispatch(
                query,
                &internal_query.items[0],
                offset,
                internal_query.left_to_right,
                merk_proof_bytes,
                lower_layers.is_empty(),
                current_path,
                &mut effective,
                options.include_empty_trees_in_result,
                result,
                grove_version,
            )?;
            limit_state.charge_rows(returned);
            if returned == 0 && prove_options.decrease_limit_on_empty_sub_query_result {
                limit_state.charge_empty_layer();
            }
            return Ok(hash);
        }

        // Which direction this layer's op stream is encoded in.
        //
        // For a real query node the direction is query semantics — it
        // decides which end of a range fills a limit — so it comes from
        // the query and nothing else. A *synthesized* path-component
        // level is different: `query_items_at_path` manufactures it for
        // every path component above the query's own path (and for
        // positions inside a `subquery_path`), its item list is exactly
        // one `QueryItem::Key`, and its `left_to_right` is a fixed
        // placeholder. The generating query — which is what chose the
        // op family the prover emitted at this path — is not
        // recoverable from a subset query, so no fixed value is right:
        // a merged descending query emits this layer inverted, and
        // running the ascending bound-witness machinery over an
        // inverted stream is wrong in both directions (it rejects
        // honest proofs, and worse, it can read an absence out of a
        // stream that proves presence).
        //
        // So for a one-key synthesized level, read the orientation off
        // the proof's own op family. That is not trusting an
        // attacker-chosen parameter: `execute` checks, per op, that
        // upright pushes ascend and inverted pushes descend, so a
        // stream cannot claim an orientation it does not have — and
        // with a single `Key` item the direction cannot reorder,
        // truncate or extend the answer either way. Everything that
        // binds the result stays where it was: the reconstructed root
        // hash still has to match what the parent layer committed, and
        // `QueryItem::contains` still gates every returned key.
        //
        // For every other level the direction is the query's, and
        // `execute_proof` itself (#863) refuses a stream that is not
        // homogeneous in that direction's op family — an upright
        // stream walked descending, or a mixed stream that rebuilds
        // the honest tree in a non-monotonic visit order, would
        // otherwise read an absence, or a page from the wrong end of
        // the range, out of an authentic root hash. The same check
        // runs on a synthesized level, where the direction read off
        // the stream trivially matches it (`proof_stream_direction`
        // already refuses a mixed stream).
        let single_key_synthesized_level = internal_query.synthesized_path_component
            && matches!(
                internal_query.items.as_slice(),
                [grovedb_merk::proofs::query::QueryItem::Key(_)]
            );
        let left_to_right = if single_key_synthesized_level {
            grovedb_merk::proofs::query::proof_stream_direction(merk_proof_bytes)
                .map_err(|e| {
                    Error::InvalidProof(
                        query.clone(),
                        format!("Invalid V1 proof op stream at path component layer: {}", e),
                    )
                })?
                // An op-less stream carries no orientation; `execute`
                // rejects it a moment later for having no root.
                .unwrap_or(internal_query.left_to_right)
        } else {
            internal_query.left_to_right
        };

        let level_query = Query {
            items: internal_query.items.to_vec(),
            left_to_right,
            ..Default::default()
        };

        // Mirror of the prover's per-layer limit rule: a pure terminal
        // layer (no subquery branches) runs under the tighter of the
        // global and instance budgets — its merk rows ARE result rows.
        // A layer with subquery branches runs under the global budget
        // only: the instance chain budgets descendant ROWS, not
        // children, and must not truncate which children appear (an
        // empty child consumes no instance budget, so a later populated
        // child may still owe rows). Prover and verifier must derive
        // the identical value here or honest proofs fail the
        // more-data-than-limit check.
        let has_subquery_branches = !matches!(internal_query.has_subquery, HasSubquery::NoSubquery);
        let layer_limit = if has_subquery_branches {
            limit_state.global
        } else {
            limit_state.effective_layer_limit(frame_instance)
        };
        // A layer with subquery branches under an instance cap: how many
        // of its keys the budget needs is known only once the descents
        // have run, so from GROVE_V5 the prover may stop the layer before
        // `layer_limit` and the layer is read as a gap-free prefix of its
        // query. Whether the stop was allowed is decided after the rows
        // below, from this verifier's own budget
        // (`check_instance_capped_layer_stop`). Read before the walk: the
        // budget's value changes as rows are charged, whether the frame
        // has one does not.
        let capped_subquery_layer = has_subquery_branches && frame_instance.is_some();
        let layer_limit_mode = if capped_subquery_layer {
            Self::instance_capped_layer_limit_mode(grove_version)?
        } else {
            ProofLimitMode::Exact
        };

        let (root_hash, merk_result) = level_query
            .execute_proof_with_limit_mode(
                merk_proof_bytes,
                layer_limit,
                layer_limit_mode,
                left_to_right,
                PROOF_VERSION_LATEST, // V1 proof: strict mode rejects items in value hash nodes
            )
            .unwrap()
            .map_err(|e| {
                Error::InvalidProof(
                    query.clone(),
                    format!("Invalid V1 proof verification parameters: {}", e),
                )
            })?;
        // The layer stopped revealing its query with limit to spare. An
        // exact read refuses that outright, so this is only ever true for
        // a prefix read.
        let layer_stopped_before_its_limit = !merk_result.exhausted && merk_result.limit != Some(0);

        let mut verified_keys = BTreeSet::new();

        if merk_result.result_set.is_empty() {
            if prove_options.decrease_limit_on_empty_sub_query_result {
                // Global budget only — empty-layer charges bound
                // traversal work, per-instance budgets bound rows.
                limit_state.charge_empty_layer();
            }
        } else {
            for proved_key_value in merk_result.result_set {
                let mut path = current_path.to_vec();
                let key = &proved_key_value.key;
                let hash = &proved_key_value.proof;
                if let Some(value_bytes) = &proved_key_value.value {
                    // Look through NonCounted: dispatch on inner element. The
                    // serialized value bytes used for hashing keep their
                    // wrapper byte, so cryptographic verification still works.
                    let element =
                        Element::deserialize(value_bytes, grove_version)?.into_underlying();
                    if local_offsets_present {
                        query.validate_local_offset_host(
                            current_path,
                            key,
                            &element,
                            grove_version,
                        )?;
                    }
                    if query.has_non_zero_offset() {
                        Self::validate_count_offset_host(query, current_path, key, &element)?;
                    }

                    // A raw reference can never be an honest V1 row. The
                    // prover rewrites every reference the verifier will
                    // consume into a `KVRefValueHash*` node carrying the
                    // dereferenced TARGET bytes, so the bytes surfaced
                    // here are the target's — never the reference's own.
                    // A `KVValueHash` / `KVValueHashFeatureType` node
                    // hashes only `(key, value_hash)`, and the merk-level
                    // V1 guard refuses only *items* on those forms (it
                    // cannot refuse references: a reference row past the
                    // query limit legitimately stays bare there, and this
                    // loop stops before reading it). So a forged proof can
                    // pair genuine `value_hash` with arbitrary reference
                    // bytes and still reconstruct the root. This is the
                    // check that binds the row: refuse before the element
                    // type can be returned as unauthenticated reference
                    // metadata, or make "a reference has no lower layer"
                    // silently skip a descent the query asked for
                    // (issue #862).
                    if element.is_reference() {
                        return Err(Error::InvalidProof(
                            query.clone(),
                            format!(
                                "V1 proof surfaces a raw {} at key {}: the prover serves \
                                 references as KVRefValueHash nodes carrying the dereferenced \
                                 target, so an unresolved reference row is unbound and \
                                 malformed",
                                element.type_str(),
                                hex::encode(key),
                            ),
                        ));
                    }

                    verified_keys.insert(key.clone());

                    // Axis-ordered read: resolved from the QUERY first —
                    // before the element type is consulted and before
                    // the lower-layer lookup — so that neither a
                    // wrong-typed element nor a missing layer can
                    // fabricate an absence. If the query node governing
                    // this key carries ReadMode::Axis then this key is
                    // an axis read, and the only proof that answers it
                    // is an axis descent over an indexed tree:
                    //
                    //   * a non-indexed element here is a hard error. It
                    //     used to fall through to the ordinary descent,
                    //     which yields no trio for a present normal tree
                    //     — so the branched shape saw neither an axis
                    //     layer nor a present element and endorsed the
                    //     branch as `None`, i.e. proven absent, while the
                    //     trusted read rejects the same state as
                    //     unindexed.
                    //   * a missing layer is a hard error, not a silent
                    //     skip (which the branched shape would likewise
                    //     endorse as a proven-absent slot).
                    //
                    // An empty indexed tree still reports an EMPTY axis
                    // result (verify_axis_descent_layer proves it against
                    // a NULL-hash secondary), matching the honest prover
                    // and the trusted read rather than reporting the
                    // branch absent.
                    let mut axis_path = current_path.to_vec();
                    axis_path.push(key);
                    if let Some(axis_query) = query.axis_read_at_path(&axis_path) {
                        if !element.is_indexed_tree() {
                            return Err(Error::InvalidProof(
                                query.clone(),
                                format!(
                                    "V1 axis read at key {} resolves to a non-indexed \
                                     element ({}); an axis-ordered read has no meaning \
                                     there, so the proof cannot answer this query — and \
                                     the key must not be reported as absent",
                                    hex::encode(key),
                                    element.type_str(),
                                ),
                            ));
                        }
                        let Some(lower_layer) = lower_layers.get(key) else {
                            return Err(Error::InvalidProof(
                                query.clone(),
                                format!(
                                    "V1 axis read at key {} has no axis-descent lower \
                                     layer; the element cannot be reported as absent",
                                    hex::encode(key),
                                ),
                            ));
                        };
                        path.push(key);
                        *last_parent_tree_type = element.tree_feature_type();
                        Self::verify_axis_descent_layer(
                            lower_layer,
                            axis_query,
                            value_bytes,
                            hash,
                            &path,
                            axis_outcomes,
                            query,
                            grove_version,
                        )?;
                        continue;
                    }

                    // Whether the query goes below this key, which decides
                    // if a tree without a lower layer is an empty child or
                    // a result row. The prover classifies it through the
                    // same function (`proof.subquery_descent_on_key`).
                    let descends = element.is_any_tree()
                        && Self::query_descends_on_key(
                            query,
                            &internal_query,
                            current_path,
                            key,
                            grove_version,
                        )?;

                    if let Some(lower_layer) = lower_layers.get(key) {
                        // MmrTree/BulkAppendTree have root_key=None (no child Merk data),
                        // so they match on (..) rather than (Some(_), ..)
                        match element {
                            // Indexed-tree descent (PCIT / PSIT / PCPSIT):
                            // descend into the primary as if it were a
                            // standard Merk subtree, then chain via
                            // combine_hash_three(value_hash, primary_root,
                            // attestation) where `attestation` is the 32-byte
                            // prefix on the ProofBytes::CountIndexedTree
                            // envelope. For PCIT/PSIT the prefix is the single
                            // secondary Merk root hash; for PCPSIT it is the
                            // axes_digest over every axis's secondary root
                            // hash. The verifier treats the prefix opaquely as
                            // the third combine input, so the same descent
                            // logic serves all three variants — matching the
                            // shared prover envelope in generate.rs.
                            Element::ProvableCountIndexedTree(..)
                            | Element::ProvableSumIndexedTree(..)
                            | Element::ProvableBigSumIndexedTree(..)
                            | Element::ProvableCountProvableSumIndexedTree(..)
                            | Element::ProvableCountProvableBigSumIndexedTree(..) => {
                                // An axis-read indexed tree was already
                                // handled (and `continue`d) above, before
                                // this lower-layer lookup, so here the
                                // query descends the primary as usual.
                                path.push(key);
                                if query.query_items_at_path(&path, grove_version)?.is_none() {
                                    // The indexed tree is itself a result and
                                    // nothing is queried below it. The element
                                    // bytes still have to be bound to the
                                    // parent-committed `value_hash`: a
                                    // `KVValueHash` node hashes only
                                    // (key, value_hash), so pushing the value
                                    // unchecked would let a prover swap in a
                                    // forged element (any count/sum it likes)
                                    // under a genuine root hash. Only the
                                    // terminal envelope can bind it here —
                                    // a descent envelope is unusable because
                                    // there is no query at the lower path to
                                    // verify it against.
                                    let ProofBytes::IndexedTreeTerminal(terminal_bytes) =
                                        &lower_layer.merk_proof
                                    else {
                                        return Err(Error::InvalidProof(
                                            query.clone(),
                                            format!(
                                                "V1 proof supplies a non-terminal lower layer for \
                                                 indexed tree at key {} with no query below it; \
                                                 the element bytes would be unbound",
                                                hex::encode(key),
                                            ),
                                        ));
                                    };
                                    if !lower_layer.lower_layers.is_empty() {
                                        return Err(Error::InvalidProof(
                                            query.clone(),
                                            format!(
                                                "V1 indexed terminal attestation at key {} must \
                                                 not carry further lower layers",
                                                hex::encode(key),
                                            ),
                                        ));
                                    }
                                    if terminal_bytes.len() != 64 {
                                        return Err(Error::InvalidProof(
                                            query.clone(),
                                            format!(
                                                "V1 indexed terminal attestation at key {} must \
                                                 be exactly 64 bytes (attestation || \
                                                 primary_root), got {}",
                                                hex::encode(key),
                                                terminal_bytes.len(),
                                            ),
                                        ));
                                    }
                                    let mut attestation = [0u8; 32];
                                    attestation.copy_from_slice(&terminal_bytes[..32]);
                                    let mut primary_root = [0u8; 32];
                                    primary_root.copy_from_slice(&terminal_bytes[32..]);

                                    let combined_root_hash = combine_hash_three(
                                        value_hash(value_bytes).value(),
                                        &primary_root,
                                        &attestation,
                                    )
                                    .value()
                                    .to_owned();
                                    if hash != &combined_root_hash {
                                        return Err(Error::InvalidProof(
                                            query.clone(),
                                            format!(
                                                "V1 mismatch in indexed terminal attestation at \
                                                 key {}, expected {}, got {}",
                                                hex::encode(key),
                                                hex::encode(hash),
                                                hex::encode(combined_root_hash)
                                            ),
                                        ));
                                    }

                                    // Report under the PARENT path (path
                                    // without the trailing key we pushed for
                                    // descent), matching query_raw and the
                                    // regular-tree terminal arm. Including the
                                    // key made `(path, key)` lookups miss —
                                    // absence-proof verification would report
                                    // an EXISTING indexed tree as absent.
                                    let parent_path: Vec<Vec<u8>> = path
                                        [..path.len().saturating_sub(1)]
                                        .iter()
                                        .map(|p| p.to_vec())
                                        .collect();
                                    let path_key_optional_value =
                                        ProvedPathKeyOptionalValue::from_proved_key_value(
                                            parent_path,
                                            proved_key_value,
                                        );
                                    result.push(
                                        path_key_optional_value
                                            .try_into_versioned(grove_version)?,
                                    );
                                    limit_state.charge_row_with_instance(&mut frame_instance);
                                    if limit_state.is_exhausted(frame_instance) {
                                        break;
                                    }
                                } else {
                                    // The walk steps into this tree, so it is
                                    // the parent of whatever is reported below.
                                    // A tree that is itself the result (the
                                    // branch above) must not record its own
                                    // aggregate as the parent's.
                                    *last_parent_tree_type = element.tree_feature_type();
                                    if query.should_add_parent_tree_at_path(
                                        current_path,
                                        grove_version,
                                    )? {
                                        let path_key_optional_value =
                                            ProvedPathKeyOptionalValue::from_proved_key_value(
                                                Self::parent_echo_path(
                                                    current_path,
                                                    &path,
                                                    grove_version,
                                                ),
                                                proved_key_value.clone(),
                                            );
                                        result.push(
                                            path_key_optional_value
                                                .try_into_versioned(grove_version)?,
                                        );
                                    }

                                    // Lower layer must carry cidx-shaped
                                    // proof bytes: secondary_root_hash (32)
                                    // followed by a standard Merk proof
                                    // against the primary.
                                    let cidx_bytes = match &lower_layer.merk_proof {
                                        ProofBytes::CountIndexedTree(b) => b,
                                        _ => {
                                            return Err(Error::InvalidProof(
                                                query.clone(),
                                                "V1 lower layer for CountIndexedTree element \
                                                 must use ProofBytes::CountIndexedTree"
                                                    .to_string(),
                                            ));
                                        }
                                    };
                                    if cidx_bytes.len() < 32 {
                                        return Err(Error::InvalidProof(
                                            query.clone(),
                                            "cidx proof bytes shorter than 32-byte secondary \
                                             root attestation prefix"
                                                .to_string(),
                                        ));
                                    }
                                    let mut secondary_root: [u8; 32] = [0u8; 32];
                                    secondary_root.copy_from_slice(&cidx_bytes[..32]);
                                    // Recurse straight into the primary proof
                                    // carved out of the indexed envelope,
                                    // borrowing this layer's descendants. This
                                    // used to synthesize a LayerProof, which
                                    // deep-copied `lower_layers` at every
                                    // nesting level — memory an untrusted peer
                                    // could multiply by nesting depth.
                                    let rows_before_descent = limit_state.consumed_rows;
                                    let primary_root_hash = Self::verify_layer_proof_v1(
                                        &cidx_bytes[32..],
                                        &lower_layer.lower_layers,
                                        prove_options,
                                        query,
                                        local_offsets_present,
                                        limit_state,
                                        frame_instance,
                                        &path,
                                        result,
                                        axis_outcomes,
                                        last_parent_tree_type,
                                        options,
                                        current_depth + 1,
                                        grove_version,
                                    )?;
                                    super::V1LimitState::settle_instance_after_descent(
                                        &mut frame_instance,
                                        rows_before_descent,
                                        limit_state.consumed_rows,
                                    );

                                    let combined_root_hash = combine_hash_three(
                                        value_hash(value_bytes).value(),
                                        &primary_root_hash,
                                        &secondary_root,
                                    )
                                    .value()
                                    .to_owned();

                                    if hash != &combined_root_hash {
                                        return Err(Error::InvalidProof(
                                            query.clone(),
                                            format!(
                                                "V1 mismatch in cidx lower-layer hash, \
                                                 expected {}, got {}",
                                                hex::encode(hash),
                                                hex::encode(combined_root_hash)
                                            ),
                                        ));
                                    }
                                    if limit_state.is_exhausted(frame_instance) {
                                        break;
                                    }
                                }
                            }
                            Element::Tree(Some(_), _)
                            | Element::SumTree(Some(_), ..)
                            | Element::BigSumTree(Some(_), ..)
                            | Element::CountTree(Some(_), ..)
                            | Element::CountSumTree(Some(_), ..)
                            | Element::CountBigSumTree(Some(_), ..)
                            | Element::ProvableCountTree(Some(_), ..)
                            | Element::ProvableCountSumTree(Some(_), ..)
                            | Element::ProvableSumTree(Some(_), ..)
                            | Element::ProvableBigSumTree(Some(_), ..)
                            | Element::ProvableCountProvableSumTree(Some(_), ..)
                            | Element::ProvableCountProvableBigSumTree(Some(_), ..)
                            | Element::CommitmentTree(..)
                            | Element::MmrTree(..)
                            | Element::BulkAppendTree(..)
                            | Element::DenseAppendOnlyFixedSizeTree(..)
                            | Element::PrivateDocumentStore(..) => {
                                // A store's layer is its bulk append tree's proof, which the
                                // store's range proofs must be active to carry: checked before
                                // the layer is dispatched, so no envelope can step past it.
                                if matches!(element, Element::PrivateDocumentStore(..)) {
                                    Self::check_private_document_store_lower_layer(
                                        &lower_layer.merk_proof,
                                        query,
                                        grove_version,
                                    )?;
                                }
                                path.push(key);
                                // Does the current query ask for anything BELOW
                                // this tree, or only for the tree element
                                // itself?
                                //
                                // "Only the element itself" while the proof
                                // still carries a lower layer is the ordinary
                                // shape of a SUBSET verification: the proof was
                                // generated for a wider query that descended
                                // here, and is now being re-verified against a
                                // narrower one that stops at the tree. Dash
                                // Platform does exactly this to read a
                                // CommitmentTree's total note count out of the
                                // note-fetch proof it already has.
                                //
                                // Either way the element bytes must stay bound
                                // to the parent-committed `value_hash`: a
                                // `KVValueHash`-family node hashes only
                                // (key, value_hash), so reporting `value`
                                // unchecked would let a prover attach a dummy
                                // lower layer and substitute forged element
                                // bytes under a genuine root hash. The
                                // `combine_hash` chain check below is what binds
                                // it, and it needs the lower layer's root — so
                                // the lower layer is consumed for its root hash
                                // in BOTH cases. Only the reporting differs:
                                // with no query below, none of the lower layer's
                                // rows belong in this query's result set, so the
                                // tree element itself is reported instead.
                                let has_query_below =
                                    query.query_items_at_path(&path, grove_version)?.is_some();
                                // Only a tree the walk steps into is the
                                // parent of the rows reported below it. With
                                // no query below, this tree is a result row of
                                // the layer it sits in, and that layer's own
                                // tree stays the parent.
                                if has_query_below {
                                    *last_parent_tree_type = element.tree_feature_type();
                                }

                                if !has_query_below && options.verify_proof_succinctness {
                                    // Succinct mode demands the proof carry
                                    // nothing beyond what the query needs, and
                                    // an honest prover never emits this layer
                                    // for this query (every `lower_layers.insert`
                                    // site is gated on there being a subquery
                                    // for the key). Reject as extra data.
                                    return Err(Error::InvalidProof(
                                        query.clone(),
                                        format!(
                                            "V1 proof supplies a lower layer for tree at key {} \
                                             with no query below it; the element bytes would be \
                                             unbound",
                                            hex::encode(key),
                                        ),
                                    ));
                                }

                                {
                                    // Known limitation: this parent tree result
                                    // is pushed without decrementing limit_left.
                                    // Will be addressed by per-level limits
                                    // redesign.
                                    if has_query_below
                                        && query.should_add_parent_tree_at_path(
                                            current_path,
                                            grove_version,
                                        )?
                                    {
                                        let path_key_optional_value =
                                            ProvedPathKeyOptionalValue::from_proved_key_value(
                                                Self::parent_echo_path(
                                                    current_path,
                                                    &path,
                                                    grove_version,
                                                ),
                                                proved_key_value.clone(),
                                            );
                                        result.push(
                                            path_key_optional_value
                                                .try_into_versioned(grove_version)?,
                                        );
                                    }

                                    // Dispatch based on lower layer proof type.
                                    // `has_query_below == false` derives the
                                    // layer's root WITHOUT reporting any of its
                                    // contents — every lower-layer flavour
                                    // computes its root independently of the
                                    // query, which only ever selects rows.
                                    let rows_before_descent = limit_state.consumed_rows;
                                    let parent = ParentCommitment {
                                        value_bytes,
                                        value_hash: hash,
                                    };
                                    // Every arm binds the root it derives to
                                    // `parent`; the append-only ones do it
                                    // before reporting any row.
                                    match &lower_layer.merk_proof {
                                        ProofBytes::Merk(_) => {
                                            // A sum-budget layer must carry
                                            // the window envelope; a plain
                                            // Merk descent here would let a
                                            // prover serve a read-mode query
                                            // as key selection.
                                            if query.sum_budget_read_at_path(&path).is_some() {
                                                return Err(Error::InvalidProof(
                                                    query.clone(),
                                                    "the query node at this tree is a \
                                                     sum-budget read; its lower layer must \
                                                     carry ProofBytes::SumBudgetWindow"
                                                        .to_string(),
                                                ));
                                            }
                                            // Standard Merk subtree - recurse
                                            let merk_bytes =
                                                Self::merk_bytes_of_layer(lower_layer, query)?;
                                            let lower_hash = if has_query_below {
                                                Self::verify_layer_proof_v1(
                                                    merk_bytes,
                                                    &lower_layer.lower_layers,
                                                    prove_options,
                                                    query,
                                                    local_offsets_present,
                                                    limit_state,
                                                    frame_instance,
                                                    &path,
                                                    result,
                                                    axis_outcomes,
                                                    last_parent_tree_type,
                                                    options,
                                                    current_depth + 1,
                                                    grove_version,
                                                )?
                                            } else {
                                                Self::merk_layer_root_hash(merk_bytes, query)?
                                            };
                                            parent.bind(query, &lower_hash)?;
                                        }
                                        ProofBytes::SumBudgetWindow(payload_bytes) => {
                                            if !lower_layer.lower_layers.is_empty() {
                                                return Err(Error::InvalidProof(
                                                    query.clone(),
                                                    "a sum-budget window is terminal and must \
                                                     not carry further lower layers"
                                                        .to_string(),
                                                ));
                                            }
                                            let lower_hash = Self::verify_sum_budget_window_layer(
                                                payload_bytes,
                                                &path,
                                                axis_outcomes,
                                                query,
                                                grove_version,
                                            )?;
                                            parent.bind(query, &lower_hash)?;
                                        }
                                        ProofBytes::MMR(mmr_bytes) => {
                                            // Mirror of the prover: min-compose
                                            // the lower query's own per-instance
                                            // cap — these adapters bypass the
                                            // recursive frame creation.
                                            let mut non_merk_effective = limit_state
                                                .effective_lower_layer_limit(
                                                    frame_instance,
                                                    query
                                                        .query_items_at_path(&path, grove_version)?
                                                        .and_then(|lower_query| {
                                                            lower_query.instance_limit
                                                        }),
                                                );
                                            let non_merk_before = non_merk_effective;
                                            Self::verify_mmr_lower_layer(
                                                mmr_bytes,
                                                &element,
                                                parent,
                                                &path,
                                                &mut non_merk_effective,
                                                result,
                                                query,
                                                has_query_below,
                                                grove_version,
                                            )?;
                                            limit_state.charge_rows(
                                                non_merk_before.unwrap_or(0).saturating_sub(
                                                    non_merk_effective.unwrap_or(0),
                                                ),
                                            );
                                        }
                                        ProofBytes::BulkAppendTree(bulk_bytes) => {
                                            // Mirror of the prover: min-compose
                                            // the lower query's own per-instance
                                            // cap — these adapters bypass the
                                            // recursive frame creation.
                                            let mut non_merk_effective = limit_state
                                                .effective_lower_layer_limit(
                                                    frame_instance,
                                                    query
                                                        .query_items_at_path(&path, grove_version)?
                                                        .and_then(|lower_query| {
                                                            lower_query.instance_limit
                                                        }),
                                                );
                                            let non_merk_before = non_merk_effective;
                                            Self::verify_bulk_append_lower_layer(
                                                bulk_bytes,
                                                &element,
                                                parent,
                                                &path,
                                                &mut non_merk_effective,
                                                result,
                                                query,
                                                has_query_below,
                                                grove_version,
                                            )?;
                                            limit_state.charge_rows(
                                                non_merk_before.unwrap_or(0).saturating_sub(
                                                    non_merk_effective.unwrap_or(0),
                                                ),
                                            );
                                        }
                                        ProofBytes::DenseTree(dense_bytes) => {
                                            // Mirror of the prover: min-compose
                                            // the lower query's own per-instance
                                            // cap — these adapters bypass the
                                            // recursive frame creation.
                                            let mut non_merk_effective = limit_state
                                                .effective_lower_layer_limit(
                                                    frame_instance,
                                                    query
                                                        .query_items_at_path(&path, grove_version)?
                                                        .and_then(|lower_query| {
                                                            lower_query.instance_limit
                                                        }),
                                                );
                                            let non_merk_before = non_merk_effective;
                                            Self::verify_dense_tree_lower_layer(
                                                dense_bytes,
                                                &element,
                                                parent,
                                                &path,
                                                &mut non_merk_effective,
                                                result,
                                                query,
                                                has_query_below,
                                                grove_version,
                                            )?;
                                            limit_state.charge_rows(
                                                non_merk_before.unwrap_or(0).saturating_sub(
                                                    non_merk_effective.unwrap_or(0),
                                                ),
                                            );
                                        }
                                        ProofBytes::CommitmentTree(ct_bytes) => {
                                            // Mirror of the prover: min-compose
                                            // the lower query's own per-instance
                                            // cap — these adapters bypass the
                                            // recursive frame creation.
                                            let mut non_merk_effective = limit_state
                                                .effective_lower_layer_limit(
                                                    frame_instance,
                                                    query
                                                        .query_items_at_path(&path, grove_version)?
                                                        .and_then(|lower_query| {
                                                            lower_query.instance_limit
                                                        }),
                                                );
                                            let non_merk_before = non_merk_effective;
                                            Self::verify_commitment_tree_lower_layer(
                                                ct_bytes,
                                                &element,
                                                parent,
                                                &path,
                                                &mut non_merk_effective,
                                                result,
                                                query,
                                                has_query_below,
                                                grove_version,
                                            )?;
                                            limit_state.charge_rows(
                                                non_merk_before.unwrap_or(0).saturating_sub(
                                                    non_merk_effective.unwrap_or(0),
                                                ),
                                            );
                                        }
                                        ProofBytes::CountIndexedTree(_)
                                        | ProofBytes::IndexedTreeTerminal(_)
                                        | ProofBytes::IndexedTreeAxisDescent(_) => {
                                            // Indexed-tree envelopes are
                                            // dispatched in the dedicated
                                            // arm above; reaching this point
                                            // means the proof envelope put
                                            // a cidx-shaped lower layer on
                                            // a non-cidx parent element,
                                            // which is malformed.
                                            return Err(Error::InvalidProof(
                                                query.clone(),
                                                "indexed-tree proof envelope under a non-indexed \
                                                 parent element"
                                                    .to_string(),
                                            ));
                                        }
                                    };

                                    super::V1LimitState::settle_instance_after_descent(
                                        &mut frame_instance,
                                        rows_before_descent,
                                        limit_state.consumed_rows,
                                    );

                                    if !has_query_below {
                                        // The tree element itself is the
                                        // result, now bound by the
                                        // `combine_hash` check above. Report it
                                        // under the PARENT path (not the path
                                        // we pushed the key onto for the root
                                        // derivation), matching query_raw and
                                        // the no-lower-layer terminal arm —
                                        // including the key would make
                                        // `(path, key)` lookups miss.
                                        let parent_path: Vec<Vec<u8>> =
                                            current_path.iter().map(|p| p.to_vec()).collect();
                                        let path_key_optional_value =
                                            ProvedPathKeyOptionalValue::from_proved_key_value(
                                                parent_path,
                                                proved_key_value,
                                            );
                                        result.push(
                                            path_key_optional_value
                                                .try_into_versioned(grove_version)?,
                                        );
                                        limit_state.charge_row_with_instance(&mut frame_instance);
                                    }

                                    if limit_state.is_exhausted(frame_instance) {
                                        break;
                                    }
                                }
                            }
                            // MmrTree/BulkAppendTree/CommitmentTree handled above
                            Element::Tree(None, _)
                            | Element::SumTree(None, ..)
                            | Element::BigSumTree(None, ..)
                            | Element::CountTree(None, ..)
                            | Element::CountSumTree(None, ..)
                            | Element::CountBigSumTree(None, ..)
                            | Element::ProvableCountTree(None, ..)
                            | Element::ProvableCountSumTree(None, ..)
                            | Element::ProvableSumTree(None, ..)
                            | Element::ProvableBigSumTree(None, ..)
                            | Element::ProvableCountProvableSumTree(None, ..)
                            | Element::ProvableCountProvableBigSumTree(None, ..)
                            | Element::SumItem(..)
                            | Element::Item(..)
                            | Element::ItemWithSumItem(..)
                            | Element::Reference(..)
                            | Element::ReferenceWithSumItem(..)
                            | Element::BidirectionalReference(..)
                            | Element::ItemWithBackwardsReferences(..)
                            | Element::SumItemWithBackwardsReferences(..)
                            | Element::ItemWithSumItemWithBackwardsReferences(..) => {
                                return Err(Error::InvalidProof(
                                    query.clone(),
                                    "V1 proof has lower layer for a non-tree element.".to_string(),
                                ));
                            }
                            // PSIT / PCPSIT descent is handled together with
                            // PCIT in the shared indexed-tree arm above.
                            Element::NonCounted(_)
                            | Element::NotSummed(_)
                            | Element::NotCountedOrSummed(_) => {
                                unreachable!("unwrapped above")
                            }
                        }
                    } else if element.is_any_item()
                        || !descends
                            && (options.include_empty_trees_in_result
                                || !matches!(element, Element::Tree(None, _)))
                    {
                        // For empty trees in the result set (no lower layer
                        // proof), bind the element bytes to the proof's
                        // value_hash before trusting anything decoded from
                        // them (see `verify_empty_tree_binding`).
                        Self::verify_empty_tree_binding(query, key, &element, value_bytes, hash)?;

                        // For trees reported without a subquery (no lower layer
                        // proof), the prover must use
                        // KVValueHashFeatureTypeWithChildHash so the merk
                        // verifier can confirm combine_hash(H(value),
                        // child_hash) == value_hash. If child_hash_verified is
                        // false, an attacker may have downgraded the node type
                        // to hide child hash verification.
                        //
                        // Non-empty Merk trees (child_hash = child Merk root)
                        // have required this since V3 and are checked at every
                        // version.
                        //
                        // The four non-Merk trees — CommitmentTree, MmrTree,
                        // BulkAppendTree, DenseAppendOnlyFixedSizeTree
                        // (child_hash = the tree's own state root, which their
                        // parent commits through the same two-input
                        // combine_hash) — are checked only from V4, under
                        // `proof.terminal_non_merk_tree_child_hash`. V1..V3
                        // provers emit a bare KVValueHash here, so demanding
                        // the child hash from them would reject honest
                        // released proofs; the gate moves prover and verifier
                        // together at the protocol boundary. Until it
                        // activates, the element bytes of a terminally-reported
                        // non-Merk tree stay unbound and a prover can forge the
                        // entry count callers read from them.
                        //
                        // `is_non_empty_tree` is true unconditionally for those
                        // four, so an empty one is bound too — its committed
                        // child hash is NULL_HASH, or
                        // EMPTY_COMMITMENT_TREE_STATE_ROOT for a
                        // CommitmentTree.
                        let requires_child_hash = element.is_non_empty_merk_tree()
                            || (grove_version
                                .grovedb_versions
                                .operations
                                .proof
                                .terminal_non_merk_tree_child_hash
                                >= 1
                                && element.is_non_empty_tree());
                        if requires_child_hash && !proved_key_value.child_hash_verified {
                            return Err(Error::InvalidProof(
                                query.clone(),
                                format!(
                                    "V1 non-empty tree at key {} without subquery must use \
                                     KVValueHashFeatureTypeWithChildHash proof node",
                                    hex::encode(key),
                                ),
                            ));
                        }

                        let path_key_optional_value =
                            ProvedPathKeyOptionalValue::from_proved_key_value(
                                path.iter().map(|p| p.to_vec()).collect(),
                                proved_key_value,
                            );
                        result.push(path_key_optional_value.try_into_versioned(grove_version)?);
                        limit_state.charge_row_with_instance(&mut frame_instance);
                        if limit_state.is_exhausted(frame_instance) {
                            break;
                        }
                    } else if element.is_any_tree() && !element.is_non_empty_tree() && descends {
                        // An EMPTY tree a subquery matches: an empty
                        // child, not a result row. "Empty" is so far
                        // only what the element bytes CLAIM, and a
                        // `KVValueHash*` node does not hash those bytes
                        // — a prover can rewrite a populated tree into
                        // its empty form, omit the lower layer, and the
                        // root still verifies. Bind the claim to the
                        // proof's value_hash before acting on it; the
                        // real tree's child hash is NULL_HASH only if it
                        // really is empty (issue #869).
                        Self::verify_empty_tree_binding(query, key, &element, value_bytes, hash)?;
                        // There is no lower layer to descend into, but this
                        // verified empty tree still supplies the parent-info
                        // result. Do not leave a populated ancestor's metadata
                        // behind (or None when the target is a root child).
                        *last_parent_tree_type = element.tree_feature_type();
                        // When the governing query asks for parent-tree
                        // inclusion, the matched parent is still
                        // reported — empty and non-empty parents must
                        // behave alike — and, like every parent-tree
                        // row, it does not consume a budget slot (the
                        // documented known limitation on the flag).
                        if query.should_add_parent_tree_at_path(current_path, grove_version)? {
                            let path_key_optional_value =
                                ProvedPathKeyOptionalValue::from_proved_key_value(
                                    path.iter().map(|p| p.to_vec()).collect(),
                                    proved_key_value.clone(),
                                );
                            result.push(path_key_optional_value.try_into_versioned(grove_version)?);
                        }
                        // Mirror the prover's charge exactly — global
                        // budget only (it bounds walks across many
                        // empty children), per-instance budgets count
                        // result rows.
                        limit_state.charge_empty_layer();
                        if limit_state.is_exhausted(frame_instance) {
                            break;
                        }
                    } else if element.is_non_empty_tree() && descends {
                        return Err(Error::InvalidProof(
                            query.clone(),
                            format!(
                                "V1 proof is missing lower layer for non-empty tree at key {}",
                                hex::encode(key),
                            ),
                        ));
                    } else if element.is_any_tree() && !element.is_non_empty_tree() {
                        // A claimed-empty plain `Tree` at a terminal
                        // position while the caller excludes empty trees
                        // from results (`include_empty_trees_in_result`
                        // is false). It is not reported, but the claim
                        // still decides that a key the trusted read
                        // returns is absent from the result set — so it
                        // must be bound exactly like a reported empty
                        // tree (issue #869).
                        Self::verify_empty_tree_binding(query, key, &element, value_bytes, hash)?;
                        // The prover charged this row, as the trusted
                        // read counts it. From `GROVE_V5` the verifier
                        // charges it too and stops where the budget is
                        // spent; earlier versions charge nothing
                        // (`proof.unreported_empty_tree_row_charge`).
                        if Self::charge_unreported_empty_tree_row(
                            limit_state,
                            &mut frame_instance,
                            grove_version,
                        )? {
                            break;
                        }
                    } else {
                        // Every classification the verifier can act on
                        // is either descended into (bound through its
                        // lower layer), reported (bound above), or a
                        // bound empty tree. Nothing else may be
                        // silently skipped: the element bytes of a
                        // `KVValueHash*` node are unauthenticated until
                        // one of those paths binds them.
                        return Err(Error::InvalidProof(
                            query.clone(),
                            format!(
                                "V1 proof reports an element at key {} that is neither \
                                 descended into nor bound to the proof",
                                hex::encode(key),
                            ),
                        ));
                    }
                }
            }
        }

        // Every row the layer reveals has been verified, descents
        // included, so the budget below is what those rows really spent.
        // A layer that hid the rest of its query is accepted only if
        // they spent it all.
        if capped_subquery_layer {
            Self::check_instance_capped_layer_stop(
                query,
                layer_stopped_before_its_limit,
                limit_state.is_exhausted(frame_instance),
                grove_version,
            )?;
        }

        // Succinctness check: reject proof if it contains lower layers
        // for keys that the query did not require
        if options.verify_proof_succinctness {
            for key in lower_layers.keys() {
                if !verified_keys.contains(key) {
                    return Err(Error::InvalidProof(
                        query.clone(),
                        format!(
                            "V1 proof contains extra lower layer for key {} not required by query",
                            hex::encode(key),
                        ),
                    ));
                }
            }
        }

        Ok(root_hash)
    }

    /// Bind a claimed-empty tree's element bytes to the proof's
    /// authenticated `value_hash`.
    ///
    /// A merk `KVValueHash*` node hashes `(key, value_hash)`; the element
    /// bytes it carries are NOT part of the merk root, so everything the
    /// verifier decodes from them — tree type, emptiness — is a claim
    /// until it is tied to `value_hash`. A non-empty tree is tied through
    /// the lower layer it descends into (`combine_hash(H(value), lower
    /// root)`) or the child hash it must carry when reported terminally.
    /// An empty tree has no lower layer, so the tie is that its committed
    /// child hash is NULL_HASH: `value_hash == combine_hash(H(value),
    /// NULL_HASH)`. Without this a prover could swap tree types
    /// (SumTree→Tree) or rewrite a populated tree into its empty form —
    /// omitting the descent — without breaking the merk proof.
    ///
    /// Indexed-tree elements (PCIT / PSIT / PCPSIT) have TWO (or more)
    /// child Merks — a primary and one-or-more secondaries — so their
    /// empty form commits `combine_hash_three(H(value), NULL_HASH,
    /// second)` rather than the two-input `combine_hash`:
    ///   - Empty PCIT / PSIT: `second = NULL_HASH` (the lone secondary's
    ///     root hash while empty).
    ///   - Empty PCPSIT: `second = axes_digest(zero_axes)`, the digest
    ///     over the element's own axes list with every axis's secondary
    ///     root hash = NULL_HASH.
    ///
    /// These mirror the insert commit path in
    /// add_element_on_transaction/v1.rs.
    ///
    /// GROVE_V1/V2 direct inserts committed empty `CountSumTree`,
    /// `ProvableCountTree`, and `ProvableCountSumTree` as `H(value)`.
    /// Those rows can coexist with layered commitments after an upgrade,
    /// so accept that form for these types only when it authenticates the
    /// exact serialized bytes, independently of the reader's version.
    ///
    /// Non-tree elements and non-empty trees pass through untouched:
    /// their binding is the caller's responsibility.
    fn verify_empty_tree_binding(
        query: &PathQuery,
        key: &[u8],
        element: &Element,
        value_bytes: &[u8],
        hash: &CryptoHash,
    ) -> Result<(), Error> {
        let empty_indexed_expected: Option<CryptoHash> = match element {
            Element::ProvableCountIndexedTree(None, None, 0, _)
            | Element::ProvableSumIndexedTree(None, None, 0, _)
            | Element::ProvableBigSumIndexedTree(None, None, 0, _) => Some(
                combine_hash_three(value_hash(value_bytes).value(), &NULL_HASH, &NULL_HASH)
                    .value()
                    .to_owned(),
            ),
            Element::ProvableCountProvableSumIndexedTree(None, 0, 0, axes, _)
            | Element::ProvableCountProvableBigSumIndexedTree(None, 0, 0, axes, _)
                if axes.iter().all(|(_, sk)| sk.is_none()) =>
            {
                let zero_axes: Vec<(u8, CryptoHash)> =
                    axes.iter().map(|(t, _)| (*t, NULL_HASH)).collect();
                let digest = axes_digest(&zero_axes).value().to_owned();
                Some(
                    combine_hash_three(value_hash(value_bytes).value(), &NULL_HASH, &digest)
                        .value()
                        .to_owned(),
                )
            }
            _ => None,
        };
        if let Some(expected_value_hash) = empty_indexed_expected {
            if hash != &expected_value_hash {
                return Err(Error::InvalidProof(
                    query.clone(),
                    format!(
                        "V1 empty indexed-tree value hash mismatch at key {}: expected {}, got {}",
                        hex::encode(key),
                        hex::encode(hash),
                        hex::encode(expected_value_hash)
                    ),
                ));
            }
        } else if element.is_any_tree() && !element.is_non_empty_tree() {
            let element_hash = value_hash(value_bytes).value().to_owned();
            if matches!(
                element,
                Element::CountSumTree(None, ..)
                    | Element::CountBigSumTree(None, ..)
                    | Element::ProvableCountTree(None, ..)
                    | Element::ProvableCountSumTree(None, ..)
            ) && hash == &element_hash
            {
                return Ok(());
            }
            let expected_value_hash = combine_hash(&element_hash, &NULL_HASH).value().to_owned();
            if hash != &expected_value_hash {
                return Err(Error::InvalidProof(
                    query.clone(),
                    format!(
                        "V1 empty tree value hash mismatch at key {}: expected {}, got {}",
                        hex::encode(key),
                        hex::encode(hash),
                        hex::encode(expected_value_hash)
                    ),
                ));
            }
        }
        Ok(())
    }

    /// Verify an MMR lower layer proof and add results.
    /// The computed MMR root is the child hash of the parent Merk row
    /// (`combine_hash(value_hash || mmr_root)`) and is bound to `parent`
    /// before any leaf is reported.
    #[allow(clippy::too_many_arguments)]
    fn verify_mmr_lower_layer<T>(
        mmr_bytes: &[u8],
        element: &Element,
        parent: ParentCommitment<'_>,
        path: &[&[u8]],
        limit_left: &mut Option<u16>,
        result: &mut Vec<T>,
        query: &PathQuery,
        report_contents: bool,
        grove_version: &GroveVersion,
    ) -> Result<(), Error>
    where
        T: TryFromVersioned<ProvedPathKeyOptionalValue>,
        Error: From<<T as TryFromVersioned<ProvedPathKeyOptionalValue>>::Error>,
    {
        // Extract the MMR size from the element
        let element_mmr_size = match element {
            Element::MmrTree(mmr_size, ..) => *mmr_size,
            _ => {
                return Err(Error::InvalidProof(
                    query.clone(),
                    "MMR proof attached to non-MmrTree element".to_string(),
                ));
            }
        };

        let mmr_proof = grovedb_merkle_mountain_range::MmrTreeProof::decode_from_slice(mmr_bytes)
            .map_err(|e| Error::CorruptedData(format!("{}", e)))?;

        // Cross-validate: proof's mmr_size must match the element's mmr_size
        if mmr_proof.mmr_size() != element_mmr_size {
            return Err(Error::InvalidProof(
                query.clone(),
                format!(
                    "MMR proof mmr_size {} does not match element mmr_size {}",
                    mmr_proof.mmr_size(),
                    element_mmr_size
                ),
            ));
        }

        // An empty MMR (mmr_size == 0) has no leaves to verify: its root is
        // the empty-MMR root hash ([0u8; 32]).
        if mmr_proof.leaves().is_empty() {
            if element_mmr_size == 0 {
                return parent.bind(query, &[0u8; 32]);
            }
            return Err(Error::InvalidProof(
                query.clone(),
                format!(
                    "MMR proof contains no leaves but element mmr_size is {} (expected 0)",
                    element_mmr_size
                ),
            ));
        }

        // Compute root from the proof and bind it to the parent row
        // (combine_hash(value_hash || mmr_root)) before reporting any leaf.
        let (mmr_root, verified_leaves) = mmr_proof
            .verify_and_get_root()
            .map_err(|e| Error::InvalidProof(query.clone(), format!("{}", e)))?;
        parent.bind(query, &mmr_root)?;

        // Root only: the parent element is bound and this layer's leaves
        // are not reported, so there is no query at this path to check
        // completeness/succinctness against.
        if !report_contents {
            return Ok(());
        }

        // Get the sub-query items for this path to enforce succinctness.
        let sub_query = query
            .query_items_at_path(path, grove_version)?
            .ok_or_else(|| {
                Error::InvalidProof(query.clone(), "MMR path not found in query".to_string())
            })?;

        // Completeness + soundness over position INTERVALS, never an
        // enumerated set. `element_mmr_size` is read from the parent
        // element bytes carried by the proof, which are only bound to the
        // trusted root when the caller checks the returned root, so nothing
        // below may cost work proportional to it: the interval build is
        // O(query items), and both checks are O(proved leaves). Each leaf
        // carries its value in the proof, and `verify_and_get_root` yields
        // one leaf per index, so the proof bytes bound that (issue #856).
        let leaf_count = grovedb_merkle_mountain_range::mmr_size_to_leaf_count(element_mmr_size);
        let expected_indices = PositionIntervals::from_query_items(&sub_query.items, leaf_count)?;
        let proved_indices: BTreeSet<u64> = verified_leaves.iter().map(|(idx, _)| *idx).collect();

        // Soundness: no unrequested leaves in the proof.
        let extra = expected_indices.extra_in(proved_indices.iter());
        if !extra.is_empty() {
            return Err(Error::InvalidProof(
                query.clone(),
                format!(
                    "MMR proof contains unrequested leaf indices ({})",
                    extra.describe()
                ),
            ));
        }

        // Completeness: every requested leaf must be in the proof.
        let missing = expected_indices.missing_from(&proved_indices);
        if !missing.is_empty() {
            return Err(Error::InvalidProof(
                query.clone(),
                format!(
                    "MMR proof missing requested leaf indices ({})",
                    missing.describe()
                ),
            ));
        }

        // Add each verified leaf to the result set, following the query
        // direction so a cap keeps the intended end of the range.
        let mut verified_leaves = verified_leaves;
        verified_leaves.sort_by_key(|(leaf_index, _)| *leaf_index);
        if !sub_query.left_to_right {
            verified_leaves.reverse();
        }
        for (leaf_index, value) in verified_leaves {
            let key = leaf_index.to_be_bytes().to_vec();
            let element = Element::new_item(value);
            let serialized = element.serialize(grove_version).map_err(|e| {
                Error::CorruptedData(format!("failed to serialize MMR leaf element: {}", e))
            })?;

            let path_key_optional_value = ProvedPathKeyOptionalValue {
                path: path.iter().map(|p| p.to_vec()).collect(),
                key,
                value: Some(serialized),
                proof: [0u8; 32],
            };
            result.push(path_key_optional_value.try_into_versioned(grove_version)?);

            limit_left
                .iter_mut()
                .for_each(|limit| *limit = limit.saturating_sub(1));
            if limit_left == &Some(0) {
                break;
            }
        }

        Ok(())
    }

    /// Verify a BulkAppendTree lower layer proof and add results.
    ///
    /// Verifies the proof's internal consistency, binds the computed child
    /// hash to `parent`, and only then reports the queried entries.
    #[allow(clippy::too_many_arguments)]
    fn verify_bulk_append_lower_layer<T>(
        bulk_bytes: &[u8],
        element: &Element,
        parent: ParentCommitment<'_>,
        path: &[&[u8]],
        limit_left: &mut Option<u16>,
        result: &mut Vec<T>,
        query: &PathQuery,
        report_contents: bool,
        grove_version: &GroveVersion,
    ) -> Result<(), Error>
    where
        T: TryFromVersioned<ProvedPathKeyOptionalValue>,
        Error: From<<T as TryFromVersioned<ProvedPathKeyOptionalValue>>::Error>,
    {
        let (child_hash, proof_result) =
            Self::decode_bulk_append_lower_layer(bulk_bytes, element, query)?;
        parent.bind(query, &child_hash)?;
        if report_contents {
            Self::report_bulk_append_entries(
                &proof_result,
                path,
                limit_left,
                result,
                query,
                grove_version,
            )?;
        }
        Ok(())
    }

    /// Refuses the lower layer of a `PrivateDocumentStore` element unless the store's range
    /// proofs are active (`private_document_store.range_proof` is exactly 1) and the layer is
    /// the store's bulk append tree proof: a store has no Merk or other layer to descend.
    fn check_private_document_store_lower_layer(
        lower_layer: &ProofBytes,
        query: &PathQuery,
        grove_version: &GroveVersion,
    ) -> Result<(), Error> {
        if grove_version
            .grovedb_versions
            .operations
            .private_document_store
            .range_proof
            != 1
        {
            return Err(Error::NotSupported(
                "V1 proofs do not support lower layers for PrivateDocumentStore elements at \
                 this grove version"
                    .to_string(),
            ));
        }
        if !matches!(lower_layer, ProofBytes::BulkAppendTree(_)) {
            return Err(Error::InvalidProof(
                query.clone(),
                "a PrivateDocumentStore's lower layer must carry ProofBytes::BulkAppendTree"
                    .to_string(),
            ));
        }
        Ok(())
    }

    /// Decode a `BulkAppendTree` / `CommitmentTree` / `PrivateDocumentStore`
    /// bulk proof and check its internal consistency against the element's
    /// `total_count` and `height`. Returns the child hash (the bulk root, or
    /// for a store the root binding it to the store's committed config) and
    /// the verified proof result, from which nothing has been extracted yet.
    fn decode_bulk_append_lower_layer(
        bulk_bytes: &[u8],
        element: &Element,
        query: &PathQuery,
    ) -> Result<
        (
            CryptoHash,
            grovedb_bulk_append_tree::BulkAppendTreeProofResult,
        ),
        Error,
    > {
        let (element_total_count, element_height) = match element {
            Element::BulkAppendTree(total_count, height, _) => (*total_count, *height),
            Element::CommitmentTree(total_count, height, _) => (*total_count, *height),
            // The store's capability and layer type were checked before this layer was
            // dispatched (`check_private_document_store_lower_layer`).
            Element::PrivateDocumentStore(total_count, _, chunk_power, _) => {
                (*total_count, *chunk_power)
            }
            _ => {
                return Err(Error::InvalidProof(
                    query.clone(),
                    "BulkAppendTree proof attached to incompatible element".to_string(),
                ));
            }
        };

        let bulk_proof =
            grovedb_bulk_append_tree::BulkAppendTreeProof::decode_from_slice(bulk_bytes)
                .map_err(|e| Error::CorruptedData(format!("{}", e)))?;

        let (bulk_state_root, proof_result) = bulk_proof
            .verify_and_compute_root(element_height, element_total_count)
            .map_err(|e| Error::InvalidProof(query.clone(), format!("{}", e)))?;

        // An empty `BulkAppendTree` element chains through NULL_HASH, not the
        // domain-tagged empty state root: insert commits the element with a
        // NULL_HASH child hash (there is no bulk state until the first
        // append), and `verify_grovedb`'s integrity walk mirrors that. This
        // is sound because `verify_and_compute_root` above already rejected
        // any proof carrying data for a zero-count tree. `CommitmentTree` is
        // different — its insert commits `EMPTY_COMMITMENT_TREE_STATE_ROOT`,
        // which folds in the *computed* empty bulk root, so the CT wrapper
        // keeps the computed value.
        //
        // A `PrivateDocumentStore` commits `blake3("pds_state" || config_hash
        // || bulk_state_root)`, binding its `{entry_size, chunk_power}`, which
        // the authenticated element carries; empty, that is
        // `empty_private_document_store_state_root`, built on the computed
        // empty bulk root as well.
        let child_hash = match element {
            Element::BulkAppendTree(..) if element_total_count == 0 => NULL_HASH,
            Element::PrivateDocumentStore(_, entry_size, chunk_power, _) => {
                grovedb_private_document_store::compute_private_document_store_state_root(
                    &grovedb_private_document_store::private_document_store_config_hash(
                        *entry_size,
                        *chunk_power,
                    ),
                    &bulk_state_root,
                )
            }
            _ => bulk_state_root,
        };
        Ok((child_hash, proof_result))
    }

    /// Report the entries of a verified bulk proof that the query selects
    /// at `path`, in the query's direction, charging `limit_left`.
    ///
    /// `proof_result.total_count` and `height` come from the parent element
    /// bytes carried by the proof. They are bound to the trusted root only
    /// when the caller checks the returned root, so nothing here may cost
    /// work proportional to them, or to what a chunk blob declares about
    /// itself:
    ///
    /// - completeness is checked first, against the positions the proof's
    ///   chunk indices and buffer entries cover, without decoding anything;
    /// - extraction then walks the query's intervals in its direction and
    ///   stops at the row limit, decoding only the entries it returns, from
    ///   chunks that must hold exactly `2^height` entries
    ///   (`BulkAppendTreeProofResult::values_in_ranges_directed`).
    ///
    /// So every extracted value is a distinct queried position, and a
    /// limited query decodes no more entries than it reports.
    fn report_bulk_append_entries<T>(
        proof_result: &grovedb_bulk_append_tree::BulkAppendTreeProofResult,
        path: &[&[u8]],
        limit_left: &mut Option<u16>,
        result: &mut Vec<T>,
        query: &PathQuery,
        grove_version: &GroveVersion,
    ) -> Result<(), Error>
    where
        T: TryFromVersioned<ProvedPathKeyOptionalValue>,
        Error: From<<T as TryFromVersioned<ProvedPathKeyOptionalValue>>::Error>,
    {
        let sub_query = query
            .query_items_at_path(path, grove_version)?
            .ok_or_else(|| {
                Error::InvalidProof(
                    query.clone(),
                    "BulkAppendTree path not found in query".to_string(),
                )
            })?;

        // The positions the query selects, as intervals clipped to
        // `total_count` — never enumerated (issue #856).
        let expected_positions =
            PositionIntervals::from_query_items(&sub_query.items, proof_result.total_count)?;

        // Completeness: every position the query expects must be covered by
        // a proved chunk or buffer entry. Checked on spans, before anything
        // is decoded: O(intervals + proved chunks + buffer entries).
        let proved_spans = proof_result
            .proved_position_spans()
            .map_err(|e| Error::InvalidProof(query.clone(), format!("{}", e)))?;
        let missing = expected_positions.missing_from_spans(&proved_spans);
        if !missing.is_empty() {
            return Err(Error::InvalidProof(
                query.clone(),
                format!(
                    "BulkAppendTree proof missing requested positions ({})",
                    missing.describe()
                ),
            ));
        }

        // Only positions inside `expected_positions`, in the query direction,
        // so the cap keeps the LAST positions for a descending query.
        // Chunk-aligned proofs legitimately carry a superset of the queried
        // positions; the ones outside the query are never extracted. The row
        // loop below emits a row before it checks the limit, so the cap is
        // at least one.
        let values = proof_result
            .values_in_ranges_directed(
                expected_positions.ranges(),
                sub_query.left_to_right,
                limit_left.map(|limit| usize::from(limit.max(1))),
            )
            .map_err(|e| Error::InvalidProof(query.clone(), format!("{}", e)))?;

        for (position, value) in values {
            let key = position.to_be_bytes().to_vec();
            let element = Element::new_item(value);
            let serialized = element.serialize(grove_version).map_err(|e| {
                Error::CorruptedData(format!(
                    "failed to serialize BulkAppendTree entry element: {}",
                    e
                ))
            })?;

            let path_key_optional_value = ProvedPathKeyOptionalValue {
                path: path.iter().map(|p| p.to_vec()).collect(),
                key,
                value: Some(serialized),
                proof: [0u8; 32],
            };
            result.push(path_key_optional_value.try_into_versioned(grove_version)?);

            limit_left
                .iter_mut()
                .for_each(|limit| *limit = limit.saturating_sub(1));
            if limit_left == &Some(0) {
                break;
            }
        }
        Ok(())
    }

    /// Verify a CommitmentTree lower layer proof and add results.
    ///
    /// The proof bytes are `sinsemilla_root (32 bytes) || bulk_append_proof`.
    /// Verifies the BulkAppendTree proof to get `bulk_state_root`, binds
    /// `blake3("ct_state" || sinsemilla_root || bulk_state_root)`, the child
    /// hash, to `parent`, and only then reports the queried entries.
    #[allow(clippy::too_many_arguments)]
    fn verify_commitment_tree_lower_layer<T>(
        ct_bytes: &[u8],
        element: &Element,
        parent: ParentCommitment<'_>,
        path: &[&[u8]],
        limit_left: &mut Option<u16>,
        result: &mut Vec<T>,
        query: &PathQuery,
        report_contents: bool,
        grove_version: &GroveVersion,
    ) -> Result<(), Error>
    where
        T: TryFromVersioned<ProvedPathKeyOptionalValue>,
        Error: From<<T as TryFromVersioned<ProvedPathKeyOptionalValue>>::Error>,
    {
        if ct_bytes.len() < 32 {
            return Err(Error::InvalidProof(
                query.clone(),
                "CommitmentTree proof too short (missing sinsemilla_root)".to_string(),
            ));
        }

        if !matches!(element, Element::CommitmentTree(..)) {
            return Err(Error::InvalidProof(
                query.clone(),
                "CommitmentTree proof attached to non-CommitmentTree element".to_string(),
            ));
        }

        let sinsemilla_root: [u8; 32] = ct_bytes[..32]
            .try_into()
            .expect("sinsemilla_root is exactly 32 bytes");
        let bulk_proof_bytes = &ct_bytes[32..];

        // Verify the bulk append proof to get bulk_state_root
        let (bulk_state_root, proof_result) =
            Self::decode_bulk_append_lower_layer(bulk_proof_bytes, element, query)?;

        // Combine sinsemilla_root with bulk_state_root to produce the
        // child hash the parent row commits to.
        // Inlined from grovedb_commitment_tree::compute_commitment_tree_state_root
        // to avoid pulling the heavy orchard crate into the verify feature.
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"ct_state");
        hasher.update(&sinsemilla_root);
        hasher.update(&bulk_state_root);
        let child_hash = *hasher.finalize().as_bytes();
        parent.bind(query, &child_hash)?;

        if report_contents {
            Self::report_bulk_append_entries(
                &proof_result,
                path,
                limit_left,
                result,
                query,
                grove_version,
            )?;
        }
        Ok(())
    }

    /// Verify a DenseAppendOnlyFixedSizeTree lower layer proof and add results.
    /// The computed dense root is the child hash of the parent Merk row and
    /// is bound to `parent` before any entry is reported.
    #[allow(clippy::too_many_arguments)]
    fn verify_dense_tree_lower_layer<T>(
        dense_bytes: &[u8],
        element: &Element,
        parent: ParentCommitment<'_>,
        path: &[&[u8]],
        limit_left: &mut Option<u16>,
        result: &mut Vec<T>,
        query: &PathQuery,
        report_contents: bool,
        grove_version: &GroveVersion,
    ) -> Result<(), Error>
    where
        T: TryFromVersioned<ProvedPathKeyOptionalValue>,
        Error: From<<T as TryFromVersioned<ProvedPathKeyOptionalValue>>::Error>,
    {
        // Extract the count and height from the authenticated element
        let (element_count, element_height) = match element {
            Element::DenseAppendOnlyFixedSizeTree(count, height, _) => (*count, *height),
            _ => {
                return Err(Error::InvalidProof(
                    query.clone(),
                    "DenseTree proof attached to non-DenseTree element".to_string(),
                ));
            }
        };

        let dense_proof =
            grovedb_dense_fixed_sized_merkle_tree::DenseTreeProof::decode_from_slice(dense_bytes)
                .map_err(|e| Error::CorruptedData(format!("{}", e)))?;

        // Root only: the parent element is bound and this layer's entries
        // are not reported, so there is no query at this path to check
        // completeness/soundness against.
        if !report_contents {
            let (computed_root, _entries): ([u8; 32], Vec<(u16, Vec<u8>)>) = dense_proof
                .verify_and_get_root(element_height, element_count)
                .map_err(|e| Error::InvalidProof(query.clone(), format!("{}", e)))?;
            return parent.bind(query, &computed_root);
        }

        // Get the sub-query items for this path to build a query for
        // verify_for_query, which enforces both completeness and soundness.
        let sub_query = query
            .query_items_at_path(path, grove_version)?
            .ok_or_else(|| {
                Error::InvalidProof(
                    query.clone(),
                    "DenseTree path not found in query".to_string(),
                )
            })?;
        let level_query = Query {
            items: sub_query.items.to_vec(),
            left_to_right: sub_query.left_to_right,
            ..Default::default()
        };

        // verify_for_query validates height+count from the authenticated Element,
        // checks completeness (all queried positions present) and soundness
        // (no unrequested positions), then returns only matching entries.
        // The entries it returns are bounded by the proof: each carries its
        // value, and duplicate or out-of-range positions are refused.
        let (computed_root, verified_entries): ([u8; 32], Vec<(u16, Vec<u8>)>) = dense_proof
            .verify_for_query(&level_query, element_height, element_count)
            .map_err(|e| Error::InvalidProof(query.clone(), format!("{}", e)))?;
        parent.bind(query, &computed_root)?;

        // Add each verified entry to the result set
        // Follow the query direction so a cap keeps the intended end of
        // the range.
        let mut verified_entries = verified_entries;
        verified_entries.sort_by_key(|(position, _)| *position);
        if !sub_query.left_to_right {
            verified_entries.reverse();
        }
        for (position, value) in verified_entries {
            let key = position.to_be_bytes().to_vec();
            let elem = Element::new_item(value);
            let serialized = elem.serialize(grove_version).map_err(|e| {
                Error::CorruptedData(format!(
                    "failed to serialize DenseTree entry element: {}",
                    e
                ))
            })?;

            let path_key_optional_value = ProvedPathKeyOptionalValue {
                path: path.iter().map(|p| p.to_vec()).collect(),
                key,
                value: Some(serialized),
                proof: [0u8; 32],
            };
            result.push(path_key_optional_value.try_into_versioned(grove_version)?);

            limit_left
                .iter_mut()
                .for_each(|limit| *limit = limit.saturating_sub(1));
            if limit_left == &Some(0) {
                break;
            }
        }

        Ok(())
    }

    /// ╔══════════════════════════════════════════════════════════════════╗
    /// ║                  ⚠⚠⚠  DO NOT MODIFY V0 PROOFS  ⚠⚠⚠               ║
    /// ╠══════════════════════════════════════════════════════════════════╣
    /// ║ This is the V0 layer verifier. Grove versions v1 and v2 emit    ║
    /// ║ V0 proofs in production; the bytes they accept are part of      ║
    /// ║ those versions' wire format. Changing what V0 accepts (e.g.     ║
    /// ║ widening to count-offset paginated proofs, accepting new node   ║
    /// ║ kinds, relaxing rejection conditions) is consensus-breaking     ║
    /// ║ for already-deployed validators. Put new verifier features on   ║
    /// ║ V1 (`verify_layer_proof_v1`) behind a fresh grove version       ║
    /// ║ instead. See `prove_query_non_serialized_v0` in generate.rs     ║
    /// ║ for the full rationale.                                          ║
    /// ╚══════════════════════════════════════════════════════════════════╝
    pub(crate) fn verify_layer_proof<T>(
        layer_proof: &MerkOnlyLayerProof,
        prove_options: &ProveOptions,
        query: &PathQuery,
        limit_left: &mut Option<u16>,
        current_path: &[&[u8]],
        result: &mut Vec<T>,
        last_parent_tree_type: &mut Option<TreeFeatureType>,
        options: &VerifyOptions,
        current_depth: usize,
        grove_version: &GroveVersion,
    ) -> Result<CryptoHash, Error>
    where
        T: TryFromVersioned<ProvedPathKeyOptionalValue>,
        Error: From<<T as TryFromVersioned<ProvedPathKeyOptionalValue>>::Error>,
    {
        if current_depth > super::MAX_PROOF_DEPTH {
            return Err(Error::InvalidProof(
                query.clone(),
                "proof verification exceeded maximum depth limit".to_string(),
            ));
        }
        check_grovedb_v0!(
            "verify_layer_proof",
            grove_version
                .grovedb_versions
                .operations
                .proof
                .verify_layer_proof
        );

        let internal_query = query
            .query_items_at_path(current_path, grove_version)?
            .ok_or(Error::CorruptedPath(format!(
                "verify raw: path {} should be part of path_query {}",
                current_path
                    .iter()
                    .map(hex::encode)
                    .collect::<Vec<_>>()
                    .join("/"),
                query
            )))?;

        let level_query = Query {
            items: internal_query.items.to_vec(),
            left_to_right: internal_query.left_to_right,
            ..Default::default()
        };

        let (root_hash, merk_result) = level_query
            .execute_proof(
                &layer_proof.merk_proof,
                *limit_left,
                internal_query.left_to_right,
                0, // V0 proofs: allow items in value hash nodes for backwards compatibility
            )
            .unwrap()
            .map_err(|e| {
                Error::InvalidProof(
                    query.clone(),
                    format!("Invalid proof verification parameters: {}", e),
                )
            })?;

        #[cfg(feature = "proof_debug")]
        {
            println!(
                "\nDEBUG: Layer proof verification at path {:?}",
                current_path.iter().map(hex::encode).collect::<Vec<_>>()
            );
            println!("  Calculated root hash: {}", hex::encode(root_hash));
            if let Some(parent_type) = last_parent_tree_type {
                println!("  Parent tree type: {:?}", parent_type);
            }
        }
        #[cfg(feature = "proof_debug")]
        {
            println!(
                "current path {} \n merk result is {}",
                path_as_slices_hex_to_ascii(current_path),
                merk_result
            );
        }

        let mut verified_keys = BTreeSet::new();

        if merk_result.result_set.is_empty() {
            if prove_options.decrease_limit_on_empty_sub_query_result {
                limit_left
                    .iter_mut()
                    .for_each(|limit| *limit = limit.saturating_sub(1));
            }
        } else {
            for proved_key_value in merk_result.result_set {
                let mut path = current_path.to_vec();
                let key = &proved_key_value.key;
                let hash = &proved_key_value.proof;
                if let Some(value_bytes) = &proved_key_value.value {
                    // Look through NonCounted: dispatch on inner element. The
                    // serialized value bytes still hash to the on-disk value.
                    let element =
                        Element::deserialize(value_bytes, grove_version)?.into_underlying();

                    verified_keys.insert(key.clone());

                    if let Some(lower_layer) = layer_proof.lower_layers.get(key) {
                        #[cfg(feature = "proof_debug")]
                        {
                            println!("lower layer had key {}", hex_to_ascii(key));
                        }
                        match element {
                            // V0 is a frozen wire format and does not
                            // describe cidx descent (the prover rejects
                            // it for the same reason). The verifier
                            // refuses to fabricate a chain for an
                            // envelope shape V0 cannot produce.
                            Element::ProvableSumIndexedTree(..)
                            | Element::ProvableBigSumIndexedTree(..)
                            | Element::ProvableCountIndexedTree(..)
                            | Element::ProvableCountProvableSumIndexedTree(..)
                            | Element::ProvableCountProvableBigSumIndexedTree(..) => {
                                return Err(Error::NotSupported(
                                    "V0 proofs do not support descent into any indexed-tree \
                                     element (ProvableSumIndexedTree / \
                                     ProvableCountIndexedTree / \
                                     ProvableCountProvableSumIndexedTree); use V1 or the \
                                     dedicated verify_indexed_count_top_k API"
                                        .to_string(),
                                ));
                            }
                            Element::Tree(Some(_), _)
                            | Element::SumTree(Some(_), ..)
                            | Element::BigSumTree(Some(_), ..)
                            | Element::CountTree(Some(_), ..)
                            | Element::CountSumTree(Some(_), ..)
                            | Element::CountBigSumTree(Some(_), ..)
                            | Element::ProvableCountTree(Some(_), ..)
                            | Element::ProvableCountSumTree(Some(_), ..)
                            | Element::ProvableSumTree(Some(_), ..)
                            | Element::ProvableBigSumTree(Some(_), ..)
                            | Element::ProvableCountProvableSumTree(Some(_), ..)
                            | Element::ProvableCountProvableBigSumTree(Some(_), ..) => {
                                path.push(key);
                                *last_parent_tree_type = element.tree_feature_type();
                                if query.query_items_at_path(&path, grove_version)?.is_none() {
                                    // We are actually looking for the tree
                                    let path_key_optional_value =
                                        ProvedPathKeyOptionalValue::from_proved_key_value(
                                            path.iter().map(|p| p.to_vec()).collect(),
                                            proved_key_value,
                                        );
                                    #[cfg(feature = "proof_debug")]
                                    {
                                        println!(
                                            "pushing {} limit left after is {:?}",
                                            path_key_optional_value, limit_left
                                        );
                                    }
                                    result.push(
                                        path_key_optional_value
                                            .try_into_versioned(grove_version)?,
                                    );

                                    limit_left
                                        .iter_mut()
                                        .for_each(|limit| *limit = limit.saturating_sub(1));
                                    if limit_left == &Some(0) {
                                        break;
                                    }
                                } else {
                                    // Known limitation: this parent tree result
                                    // is pushed without decrementing limit_left.
                                    // Will be addressed by per-level limits
                                    // redesign.
                                    if query.should_add_parent_tree_at_path(
                                        current_path,
                                        grove_version,
                                    )? {
                                        let path_key_optional_value =
                                            ProvedPathKeyOptionalValue::from_proved_key_value(
                                                path.iter().map(|p| p.to_vec()).collect(),
                                                proved_key_value.clone(),
                                            );

                                        result.push(
                                            path_key_optional_value
                                                .try_into_versioned(grove_version)?,
                                        );
                                    }
                                    let lower_hash = Self::verify_layer_proof(
                                        lower_layer,
                                        prove_options,
                                        query,
                                        limit_left,
                                        &path,
                                        result,
                                        last_parent_tree_type,
                                        options,
                                        current_depth + 1,
                                        grove_version,
                                    )?;

                                    #[cfg(feature = "proof_debug")]
                                    {
                                        println!("\nDEBUG: Lower layer verification completed");
                                        println!(
                                            "  Path: {:?}",
                                            path.iter()
                                                .map(|p| hex_to_ascii(p))
                                                .collect::<Vec<_>>()
                                        );
                                        println!(
                                            "  Lower layer root hash: {}",
                                            hex::encode(lower_hash)
                                        );
                                        println!("  Parent tree type: {:?}", last_parent_tree_type);
                                    }
                                    let combined_root_hash =
                                        combine_hash(value_hash(value_bytes).value(), &lower_hash)
                                            .value()
                                            .to_owned();

                                    #[cfg(feature = "proof_debug")]
                                    {
                                        println!("\nDEBUG: Tree element verification");
                                        println!("  Key: {}", hex_to_ascii(key));
                                        println!(
                                            "  Element type: {:?}",
                                            element.tree_feature_type()
                                        );
                                        println!("  Value bytes: {}", hex::encode(value_bytes));
                                        println!(
                                            "  Value bytes hash: {}",
                                            hex::encode(value_hash(value_bytes).value())
                                        );
                                        println!("  Lower layer hash: {}", hex::encode(lower_hash));
                                        println!(
                                            "  Combined hash: {}",
                                            hex::encode(combined_root_hash)
                                        );
                                        println!("  Expected hash: {}", hex::encode(hash));
                                    }
                                    if hash != &combined_root_hash {
                                        return Err(Error::InvalidProof(
                                            query.clone(),
                                            format!(
                                                "Mismatch in lower layer hash, expected {}, got {}",
                                                hex::encode(hash),
                                                hex::encode(combined_root_hash)
                                            ),
                                        ));
                                    }
                                    if limit_left == &Some(0) {
                                        break;
                                    }
                                }
                            }
                            Element::Tree(None, _)
                            | Element::SumTree(None, ..)
                            | Element::BigSumTree(None, ..)
                            | Element::CountTree(None, ..)
                            | Element::CountSumTree(None, ..)
                            | Element::CountBigSumTree(None, ..)
                            | Element::ProvableCountTree(None, ..)
                            | Element::ProvableCountSumTree(None, ..)
                            | Element::ProvableSumTree(None, ..)
                            | Element::ProvableBigSumTree(None, ..)
                            | Element::ProvableCountProvableSumTree(None, ..)
                            | Element::ProvableCountProvableBigSumTree(None, ..)
                            | Element::CommitmentTree(..)
                            | Element::MmrTree(..)
                            | Element::BulkAppendTree(..)
                            | Element::DenseAppendOnlyFixedSizeTree(..)
                            | Element::PrivateDocumentStore(..)
                            | Element::SumItem(..)
                            | Element::Item(..)
                            | Element::ItemWithSumItem(..)
                            | Element::Reference(..)
                            | Element::ReferenceWithSumItem(..)
                            | Element::BidirectionalReference(..)
                            | Element::ItemWithBackwardsReferences(..)
                            | Element::SumItemWithBackwardsReferences(..)
                            | Element::ItemWithSumItemWithBackwardsReferences(..) => {
                                return Err(Error::InvalidProof(
                                    query.clone(),
                                    "Proof has lower layer for a non Tree.".to_string(),
                                ));
                            }
                            Element::NonCounted(_)
                            | Element::NotSummed(_)
                            | Element::NotCountedOrSummed(_) => {
                                unreachable!("unwrapped above")
                            }
                        }
                    } else if element.is_any_item()
                        || !internal_query.has_subquery_or_matching_in_path_on_key(key)
                            && (options.include_empty_trees_in_result
                                || !matches!(element, Element::Tree(None, _)))
                    {
                        // For empty trees in the result set (no lower layer
                        // proof), verify that the value_hash matches
                        // combine_hash(H(value), NULL_HASH). Without this
                        // check, an attacker could swap tree types (e.g.
                        // SumTree→Tree) in KVValueHash nodes without breaking
                        // the merk proof, since the value bytes are not part of
                        // the KVValueHash tree hash computation.
                        if element.is_any_tree() && !element.is_non_empty_tree() {
                            let expected_value_hash =
                                combine_hash(value_hash(value_bytes).value(), &NULL_HASH)
                                    .value()
                                    .to_owned();
                            if hash != &expected_value_hash {
                                return Err(Error::InvalidProof(
                                    query.clone(),
                                    format!(
                                        "empty tree value hash mismatch at key {}: expected \
                                         {}, got {}",
                                        hex::encode(key),
                                        hex::encode(hash),
                                        hex::encode(expected_value_hash)
                                    ),
                                ));
                            }
                        }

                        // V0 proofs do not require
                        // KVValueHashFeatureTypeWithChildHash for non-empty
                        // trees without subqueries — that check is V1-only.

                        let path_key_optional_value =
                            ProvedPathKeyOptionalValue::from_proved_key_value(
                                path.iter().map(|p| p.to_vec()).collect(),
                                proved_key_value,
                            );
                        #[cfg(feature = "proof_debug")]
                        {
                            println!(
                                "pushing {} limit left after is {:?}",
                                path_key_optional_value, limit_left
                            );
                        }
                        result.push(path_key_optional_value.try_into_versioned(grove_version)?);

                        limit_left
                            .iter_mut()
                            .for_each(|limit| *limit = limit.saturating_sub(1));
                        if limit_left == &Some(0) {
                            break;
                        }
                    } else if element.is_non_empty_tree()
                        && internal_query.has_subquery_or_matching_in_path_on_key(key)
                    {
                        return Err(Error::InvalidProof(
                            query.clone(),
                            format!(
                                "Proof is missing lower layer for non-empty tree at key {}",
                                hex::encode(key),
                            ),
                        ));
                    }
                }
            }
        }

        // Succinctness check: reject proof if it contains lower layers
        // for keys that the query did not require
        if options.verify_proof_succinctness {
            for key in layer_proof.lower_layers.keys() {
                if !verified_keys.contains(key) {
                    return Err(Error::InvalidProof(
                        query.clone(),
                        format!(
                            "Proof contains extra lower layer for key {} not required by query",
                            hex::encode(key),
                        ),
                    ));
                }
            }
        }

        Ok(root_hash)
    }

    /// Verifies a proof against a path query with succinctness checks,
    /// returning the root hash and deserialized results.
    pub fn verify_query(
        proof: &[u8],
        query: &PathQuery,
        grove_version: &GroveVersion,
    ) -> Result<(CryptoHash, Vec<PathKeyOptionalElementTrio>), Error> {
        check_grovedb_v0!(
            "verify_query",
            grove_version.grovedb_versions.operations.proof.verify_query
        );
        Self::verify_query_with_options(
            proof,
            query,
            VerifyOptions {
                absence_proofs_for_non_existing_searched_keys: false,
                verify_proof_succinctness: true,
                include_empty_trees_in_result: false,
            },
            grove_version,
        )
    }

    /// Verifies a proof against a path query without succinctness checks,
    /// allowing the proof to contain extra data beyond what the query requires.
    pub fn verify_subset_query(
        proof: &[u8],
        query: &PathQuery,
        grove_version: &GroveVersion,
    ) -> Result<(CryptoHash, Vec<PathKeyOptionalElementTrio>), Error> {
        check_grovedb_v0!(
            "verify_subset_query",
            grove_version
                .grovedb_versions
                .operations
                .proof
                .verify_subset_query
        );
        Self::verify_query_with_options(
            proof,
            query,
            VerifyOptions {
                absence_proofs_for_non_existing_searched_keys: false,
                verify_proof_succinctness: false,
                include_empty_trees_in_result: false,
            },
            grove_version,
        )
    }

    /// Verify a proof produced by [`GroveDb::prove_bulk_position_range`],
    /// returning `(root_hash, page)` for the position range
    /// `[start, start + limit)` of the append-only, BulkAppendTree-backed
    /// element at `path`/`key` (`Element::BulkAppendTree`,
    /// `Element::CommitmentTree`, or, where `private_document_store.range_proof`
    /// is set, `Element::PrivateDocumentStore`, whose lower layer is refused
    /// otherwise).
    ///
    /// The page's entries are the `(position, value)` pairs, ascending and
    /// contiguous from `start`, clamped to the element's authenticated
    /// `total_count` (returned in
    /// [`RangePage::total_count`](grovedb_bulk_append_tree::RangePage::total_count)).
    /// Completeness is enforced: a proof missing any requested position below
    /// `total_count` is rejected. Absence beyond the end falls out of the
    /// provable count — positions `>= total_count` do not exist — so a page
    /// shorter than `limit` means the scan caught up with the tip; no
    /// per-position absence proofs are involved.
    ///
    /// Both the entries and `total_count` are extracted from the same proof
    /// bytes: the entries by verifying the canonical
    /// [`PathQuery::new_bulk_position_range`] query, and `total_count` by
    /// subset-verifying the element itself, whose serialized bytes are bound
    /// to the parent Merk (and through it to `root_hash`).
    pub fn verify_bulk_position_range_proof(
        proof: &[u8],
        path: Vec<Vec<u8>>,
        key: &[u8],
        start: u64,
        limit: u16,
        grove_version: &GroveVersion,
    ) -> Result<(CryptoHash, grovedb_bulk_append_tree::RangePage), Error> {
        check_grovedb_v0!(
            "verify_bulk_position_range_proof",
            grove_version
                .grovedb_versions
                .operations
                .proof
                .verify_bulk_position_range_proof
        );
        // 1. Verify the range entries against the canonical range query.
        //    Succinctness cannot be required: range proofs are chunk-aligned
        //    and intentionally carry whole chunk blobs — a superset of the
        //    queried positions.
        let range_query =
            PathQuery::new_bulk_position_range(path.clone(), key.to_vec(), start, limit);
        let (root_hash, results) = Self::verify_query_with_options(
            proof,
            &range_query,
            VerifyOptions {
                absence_proofs_for_non_existing_searched_keys: false,
                verify_proof_succinctness: false,
                include_empty_trees_in_result: false,
            },
            grove_version,
        )?;

        // 2. Extract the element's authenticated total_count from the same
        //    proof bytes via a single-key subset query on the element itself.
        let element_query = PathQuery::new_single_key(path, key.to_vec());
        let (element_root_hash, element_results) =
            Self::verify_subset_query(proof, &element_query, grove_version)?;
        if element_root_hash != root_hash {
            return Err(Error::InvalidProof(
                range_query,
                "range and element sub-proofs derived different root hashes".to_string(),
            ));
        }
        let total_count = match element_results.as_slice() {
            [(_, element_key, Some(element))] if element_key.as_slice() == key => {
                match element.underlying() {
                    Element::BulkAppendTree(total_count, _, _)
                    | Element::CommitmentTree(total_count, _, _)
                    | Element::PrivateDocumentStore(total_count, ..) => *total_count,
                    _ => {
                        return Err(Error::InvalidProof(
                            range_query,
                            "element at path/key is not a BulkAppendTree, CommitmentTree or \
                             PrivateDocumentStore"
                                .to_string(),
                        ));
                    }
                }
            }
            _ => {
                return Err(Error::InvalidProof(
                    range_query,
                    "proof does not bind the append-only element at path/key".to_string(),
                ));
            }
        };

        // 3. Map the results to (position, value) entries and require the
        //    page to be exactly [start, min(start + limit, total_count)) —
        //    ascending, contiguous, complete. The lower-layer verification
        //    already enforces completeness; this re-check keeps the helper's
        //    guarantee independent of that layer's internals.
        let end = start
            .saturating_add(limit as u64)
            .min(total_count)
            .max(start);
        let mut entries = Vec::with_capacity((end - start) as usize);
        let mut expected_position = start;
        for (_, position_key, element) in results {
            let position_bytes: [u8; 8] = position_key.as_slice().try_into().map_err(|_| {
                Error::InvalidProof(
                    range_query.clone(),
                    "range entry key is not an 8-byte big-endian position".to_string(),
                )
            })?;
            let position = u64::from_be_bytes(position_bytes);
            let value = match element {
                Some(Element::Item(value, _)) => value,
                _ => {
                    return Err(Error::InvalidProof(
                        range_query,
                        format!("range entry at position {} is not an item", position),
                    ));
                }
            };
            if position != expected_position {
                return Err(Error::InvalidProof(
                    range_query,
                    format!(
                        "range entries not contiguous: expected position {}, got {}",
                        expected_position, position
                    ),
                ));
            }
            expected_position += 1;
            entries.push((position, value));
        }
        if expected_position != end {
            return Err(Error::InvalidProof(
                range_query,
                format!(
                    "range proof incomplete: expected positions [{}, {}), got up to {}",
                    start, end, expected_position
                ),
            ));
        }

        Ok((
            root_hash,
            grovedb_bulk_append_tree::RangePage {
                entries,
                total_count,
            },
        ))
    }

    /// The point of this query is to get the parent tree information which will
    /// be present because we are querying in a subtree
    pub fn verify_query_get_parent_tree_info(
        proof: &[u8],
        query: &PathQuery,
        grove_version: &GroveVersion,
    ) -> Result<(CryptoHash, TreeFeatureType, Vec<PathKeyOptionalElementTrio>), Error> {
        check_grovedb_v0!(
            "verify_query_get_parent_tree_info",
            grove_version.grovedb_versions.operations.proof.verify_query
        );
        Self::verify_query_get_parent_tree_info_with_options(
            proof,
            query,
            VerifyOptions {
                absence_proofs_for_non_existing_searched_keys: false,
                verify_proof_succinctness: true,
                include_empty_trees_in_result: false,
            },
            grove_version,
        )
    }

    /// The point of this query is to get the parent tree information which will
    /// be present because we are querying in a subtree
    pub fn verify_subset_query_get_parent_tree_info(
        proof: &[u8],
        query: &PathQuery,
        grove_version: &GroveVersion,
    ) -> Result<(CryptoHash, TreeFeatureType, Vec<PathKeyOptionalElementTrio>), Error> {
        check_grovedb_v0!(
            "verify_subset_query_get_parent_tree_info",
            grove_version.grovedb_versions.operations.proof.verify_query
        );
        Self::verify_query_get_parent_tree_info_with_options(
            proof,
            query,
            VerifyOptions {
                absence_proofs_for_non_existing_searched_keys: false,
                verify_proof_succinctness: false,
                include_empty_trees_in_result: false,
            },
            grove_version,
        )
    }

    /// Verifies a proof that includes absence proofs for non-existing searched
    /// keys, returning the root hash and deserialized results.
    pub fn verify_query_with_absence_proof(
        proof: &[u8],
        query: &PathQuery,
        grove_version: &GroveVersion,
    ) -> Result<(CryptoHash, Vec<PathKeyOptionalElementTrio>), Error> {
        check_grovedb_v0!(
            "verify_query_with_absence_proof",
            grove_version
                .grovedb_versions
                .operations
                .proof
                .verify_query_with_absence_proof
        );
        Self::verify_query_with_options(
            proof,
            query,
            VerifyOptions {
                absence_proofs_for_non_existing_searched_keys: true,
                verify_proof_succinctness: true,
                include_empty_trees_in_result: false,
            },
            grove_version,
        )
    }

    /// Verifies a subset proof that includes absence proofs for non-existing
    /// searched keys, without succinctness checks.
    pub fn verify_subset_query_with_absence_proof(
        proof: &[u8],
        query: &PathQuery,
        grove_version: &GroveVersion,
    ) -> Result<(CryptoHash, Vec<PathKeyOptionalElementTrio>), Error> {
        check_grovedb_v0!(
            "verify_subset_query_with_absence_proof",
            grove_version
                .grovedb_versions
                .operations
                .proof
                .verify_subset_query_with_absence_proof
        );
        Self::verify_query_with_options(
            proof,
            query,
            VerifyOptions {
                absence_proofs_for_non_existing_searched_keys: true,
                verify_proof_succinctness: false,
                include_empty_trees_in_result: false,
            },
            grove_version,
        )
    }

    /// Verify subset proof with a chain of path query functions.
    /// After subset verification with the first path query, the result if
    /// passed to the next path query generation function which generates a
    /// new path query Apply the new path query, and pass the result to the
    /// next ... This is useful for verifying proofs with multiple path
    /// queries that depend on one another.
    pub fn verify_query_with_chained_path_queries<C>(
        proof: &[u8],
        first_query: &PathQuery,
        chained_path_queries: Vec<C>,
        grove_version: &GroveVersion,
    ) -> Result<(CryptoHash, Vec<Vec<PathKeyOptionalElementTrio>>), Error>
    where
        C: Fn(Vec<PathKeyOptionalElementTrio>) -> Option<PathQuery>,
    {
        check_grovedb_v0!(
            "verify_query_with_chained_path_queries",
            grove_version
                .grovedb_versions
                .operations
                .proof
                .verify_query_with_chained_path_queries
        );
        let mut results = vec![];

        let (last_root_hash, elements) =
            Self::verify_subset_query(proof, first_query, grove_version)?;
        results.push(elements);

        // Process the chained path queries
        Self::process_chained_path_queries(
            proof,
            last_root_hash,
            chained_path_queries,
            grove_version,
            &mut results,
        )?;

        Ok((last_root_hash, results))
    }

    /// Processes each chained path query and verifies it.
    pub(in crate::operations::proof) fn process_chained_path_queries<C>(
        proof: &[u8],
        last_root_hash: CryptoHash,
        chained_path_queries: Vec<C>,
        grove_version: &GroveVersion,
        results: &mut Vec<Vec<PathKeyOptionalElementTrio>>,
    ) -> Result<(), Error>
    where
        C: Fn(Vec<PathKeyOptionalElementTrio>) -> Option<PathQuery>,
    {
        for path_query_generator in chained_path_queries {
            let new_path_query = path_query_generator(results[results.len() - 1].clone()).ok_or(
                Error::InvalidInput("one of the path query generators returns no path query"),
            )?;

            let (new_root_hash, new_elements) =
                Self::verify_subset_query(proof, &new_path_query, grove_version)?;

            if new_root_hash != last_root_hash {
                return Err(Error::InvalidProof(
                    new_path_query,
                    format!(
                        "Root hash for different path queries do not match, first is {}, this one \
                         is {}",
                        hex::encode(last_root_hash),
                        hex::encode(new_root_hash)
                    ),
                ));
            }

            results.push(new_elements);
        }

        Ok(())
    }

    /// Verifies a trunk chunk proof and returns a `GroveTrunkQueryResult`.
    ///
    /// This method verifies a proof generated by `prove_trunk_chunk`, walking
    /// through the path layers and verifying each one. At the target tree,
    /// it decodes and executes the trunk proof to extract the elements and
    /// leaf keys.
    ///
    /// # Arguments
    /// * `proof` - The serialized proof bytes
    /// * `query` - The path trunk chunk query (used to navigate the proof)
    /// * `grove_version` - The GroveDB version for element deserialization
    ///
    /// # Returns
    /// A tuple of:
    /// * `CryptoHash` - The root hash of the entire GroveDB
    /// * `GroveTrunkQueryResult` - The verified result with elements, leaf
    ///   keys, chunk depths, and tree depth
    pub fn verify_trunk_chunk_proof(
        proof: &[u8],
        query: &PathTrunkChunkQuery,
        grove_version: &GroveVersion,
    ) -> Result<(CryptoHash, GroveTrunkQueryResult), Error> {
        let grovedb_proof = super::decode_grovedb_proof_canonical(proof)?;

        match grovedb_proof {
            GroveDBProof::V0(proof_v0) => {
                Self::verify_trunk_chunk_proof_v0(&proof_v0, query, grove_version)
            }
            GroveDBProof::V1(proof_v1) => {
                Self::verify_trunk_chunk_proof_v1(&proof_v1, query, grove_version)
            }
        }
    }

    fn verify_trunk_chunk_proof_v0(
        proof: &GroveDBProofV0,
        query: &PathTrunkChunkQuery,
        grove_version: &GroveVersion,
    ) -> Result<(CryptoHash, GroveTrunkQueryResult), Error> {
        // Collect layer info as we walk down the path for later verification
        struct LayerInfo {
            value_bytes: Vec<u8>,
            expected_hash: CryptoHash,
            /// The root hash of this layer's merk tree (used as child hash for
            /// parent layer)
            layer_root_hash: CryptoHash,
        }
        let mut layer_infos: Vec<LayerInfo> = Vec::new();

        let mut current_layer = &proof.root_layer;
        let mut current_path: Vec<Vec<u8>> = Vec::new();
        let mut count: Option<u64> = None;
        let mut grovedb_root_hash: Option<CryptoHash> = None;

        // Walk through each path segment, verifying layer proofs
        for (i, path_segment) in query.path.iter().enumerate() {
            // Create a simple key query for this path segment
            let key_query = Query {
                items: vec![grovedb_merk::proofs::query::QueryItem::Key(
                    path_segment.clone(),
                )],
                ..Default::default()
            };

            // Execute the proof to verify and get the root hash
            let (layer_root_hash, result) = key_query
                .execute_proof(
                    &current_layer.merk_proof,
                    None,
                    true,
                    0, // V0 proof: allow items in value hash nodes
                )
                .unwrap()
                .map_err(|e| {
                    Error::InvalidProof(
                        PathQuery::new_unsized(current_path.clone(), key_query.clone()),
                        format!("Invalid proof at path layer {}: {}", i, e),
                    )
                })?;

            // Store the root hash of the first layer as the GroveDB root hash
            if i == 0 {
                grovedb_root_hash = Some(layer_root_hash);
            }

            // Find the element for this key in the result set
            let mut found_value_bytes: Option<Vec<u8>> = None;
            let mut found_hash: Option<CryptoHash> = None;

            for proved_key_value in &result.result_set {
                if proved_key_value.key == *path_segment {
                    found_hash = Some(proved_key_value.proof);
                    if let Some(value_bytes) = &proved_key_value.value {
                        found_value_bytes = Some(value_bytes.clone());

                        // On the last path segment, extract the count from the CountTree element
                        if i == query.path.len() - 1 {
                            let element = Element::deserialize(value_bytes, grove_version)?;
                            count = Self::extract_count_from_element(&element);
                        }
                    }
                    break;
                }
            }

            let value_bytes = found_value_bytes.ok_or_else(|| {
                Error::InvalidProof(
                    PathQuery::new_unsized(current_path.clone(), key_query.clone()),
                    format!(
                        "Path segment {} not found in proof result",
                        hex::encode(path_segment)
                    ),
                )
            })?;

            let expected_hash = found_hash.ok_or_else(|| {
                Error::InvalidProof(
                    PathQuery::new_unsized(current_path.clone(), key_query.clone()),
                    format!(
                        "No hash found for path segment {}",
                        hex::encode(path_segment)
                    ),
                )
            })?;

            // Store layer info for later verification
            layer_infos.push(LayerInfo {
                value_bytes,
                expected_hash,
                layer_root_hash,
            });

            // Move to the next layer
            current_layer = current_layer
                .lower_layers
                .get(path_segment)
                .ok_or_else(|| {
                    Error::InvalidProof(
                        PathQuery::new_unsized(current_path.clone(), key_query),
                        format!(
                            "Missing lower layer for path segment {}",
                            hex::encode(path_segment)
                        ),
                    )
                })?;

            current_path.push(path_segment.clone());
        }

        // Ensure we got a count from the element
        let count = count.ok_or_else(|| {
            Error::InvalidProof(
                PathQuery::new_unsized(current_path.clone(), Query::default()),
                "Could not extract count from path - target is not a count tree element"
                    .to_string(),
            )
        })?;

        // Empty tree — return an empty result.
        // The parent layers' merk proofs already verified the hash chain integrity,
        // including the element's value_hash. The count is authenticated by the
        // parent proof. With count==0 there is no child data to verify against.
        if count == 0 {
            let grovedb_root_hash = grovedb_root_hash.ok_or_else(|| {
                Error::InvalidProof(
                    PathQuery::new_unsized(Vec::new(), Query::default()),
                    "Empty path - no root hash computed".to_string(),
                )
            })?;

            return Ok((
                grovedb_root_hash,
                GroveTrunkQueryResult {
                    elements: BTreeMap::new(),
                    leaf_keys: BTreeMap::new(),
                    chunk_depths: vec![],
                    max_tree_depth: 0,
                    tree: grovedb_merk::proofs::tree::Tree::from(Node::Hash(NULL_HASH)),
                },
            ));
        }

        let tree_depth = calculate_max_tree_depth_from_count(count);
        let chunk_depths = calculate_chunk_depths(tree_depth, query.max_depth)
            .map_err(|e| Error::CorruptedData(format!("invalid chunk depth parameters: {}", e)))?;

        // Now we're at the target layer - decode and execute the trunk proof
        let mut decoder = Decoder::new(&current_layer.merk_proof);
        let ops: Vec<Op> = decoder
            .by_ref()
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| Error::CorruptedData(format!("Failed to decode trunk proof: {}", e)))?;
        if decoder.remaining_bytes() > 0 {
            return Err(Error::CorruptedData(format!(
                "Trunk proof has {} unconsumed trailing bytes",
                decoder.remaining_bytes()
            )));
        }

        // Execute the proof to build the tree structure and get its root hash
        // Use collapse=false to preserve the full tree structure for element extraction
        let target_tree = execute(ops.iter().map(|op| Ok(op.clone())), false, |_| Ok(()))
            .unwrap()
            .map_err(|e| {
                Error::InvalidProof(
                    PathQuery::new_unsized(current_path.clone(), Query::default()),
                    format!("Failed to execute trunk proof: {}", e),
                )
            })?;

        let mut lower_hash = target_tree.hash().unwrap();

        // Verify the cryptographic chain from trunk up through all layers
        // Walk backwards through the layer infos, verifying each step
        for (i, layer_info) in layer_infos.iter().rev().enumerate() {
            let combined_hash =
                combine_hash(value_hash(&layer_info.value_bytes).value(), &lower_hash)
                    .value()
                    .to_owned();

            if combined_hash != layer_info.expected_hash {
                return Err(Error::InvalidProof(
                    PathQuery::new_unsized(current_path.clone(), Query::default()),
                    format!(
                        "Hash mismatch at layer {} from bottom: expected {}, got {}",
                        i,
                        hex::encode(layer_info.expected_hash),
                        hex::encode(combined_hash)
                    ),
                ));
            }

            // For the next iteration, use this layer's merk tree root hash.
            // This is what the parent layer uses as the child hash for this subtree.
            lower_hash = layer_info.layer_root_hash;
        }

        // Extract elements and leaf keys from the proof tree
        // The max depth for the trunk is the first chunk depth
        let max_depth = chunk_depths.first().copied().unwrap_or(0) as usize;
        let mut elements = BTreeMap::new();
        let mut leaf_keys = BTreeMap::new();
        Self::extract_elements_and_leaf_keys(
            &target_tree,
            &mut elements,
            &mut leaf_keys,
            0,
            max_depth,
            grove_version,
        )?;

        let grovedb_root_hash = grovedb_root_hash.ok_or_else(|| {
            Error::InvalidProof(
                PathQuery::new_unsized(Vec::new(), Query::default()),
                "Empty path - no root hash computed".to_string(),
            )
        })?;

        let trunk_result = GroveTrunkQueryResult {
            elements,
            leaf_keys,
            chunk_depths,
            max_tree_depth: tree_depth,
            tree: target_tree,
        };

        Ok((grovedb_root_hash, trunk_result))
    }

    /// V1 trunk chunk proof verifier.
    ///
    /// Works like V0 but uses `LayerProof`/`ProofBytes::Merk` types and,
    /// critically, **always** runs the `combine_hash(value_hash, lower_hash)`
    /// verification chain -- even when `count == 0`. This prevents an
    /// attacker from forging the element bytes (e.g. setting count to 0)
    /// while keeping the original `value_hash` intact in a `KVValueHash` node,
    /// which would let the V0 fast-path skip the hash verification.
    fn verify_trunk_chunk_proof_v1(
        proof: &GroveDBProofV1,
        query: &PathTrunkChunkQuery,
        grove_version: &GroveVersion,
    ) -> Result<(CryptoHash, GroveTrunkQueryResult), Error> {
        if query.path.is_empty() {
            return Err(Error::InvalidProof(
                PathQuery::new_unsized(Vec::new(), Query::default()),
                "V1 trunk: empty path - no root hash computed".to_string(),
            ));
        }

        // Collect layer info as we walk down the path for later verification
        struct LayerInfo {
            value_bytes: Vec<u8>,
            expected_hash: CryptoHash,
            /// The root hash of this layer's merk tree
            layer_root_hash: CryptoHash,
        }
        let mut layer_infos: Vec<LayerInfo> = Vec::new();

        let mut current_layer = &proof.root_layer;
        let mut current_path: Vec<Vec<u8>> = Vec::new();
        let mut count: Option<u64> = None;
        let mut grovedb_root_hash: CryptoHash = [0u8; 32];

        // Walk through each path segment, verifying layer proofs
        for (i, path_segment) in query.path.iter().enumerate() {
            let key_query = Query {
                items: vec![grovedb_merk::proofs::query::QueryItem::Key(
                    path_segment.clone(),
                )],
                ..Default::default()
            };

            // Extract merk bytes from ProofBytes::Merk
            let merk_proof_bytes = match &current_layer.merk_proof {
                ProofBytes::Merk(bytes) => bytes,
                _ => {
                    return Err(Error::InvalidProof(
                        PathQuery::new_unsized(current_path.clone(), key_query),
                        "V1 trunk proof: expected Merk proof bytes at path layer".to_string(),
                    ));
                }
            };

            let (layer_root_hash, result) = key_query
                .execute_proof(merk_proof_bytes, None, true, PROOF_VERSION_LATEST)
                .unwrap()
                .map_err(|e| {
                    Error::InvalidProof(
                        PathQuery::new_unsized(current_path.clone(), key_query.clone()),
                        format!("Invalid V1 trunk proof at path layer {}: {}", i, e),
                    )
                })?;

            if i == 0 {
                grovedb_root_hash = layer_root_hash;
            }

            let mut found_value_bytes: Option<Vec<u8>> = None;
            let mut found_hash: Option<CryptoHash> = None;

            for proved_key_value in &result.result_set {
                if proved_key_value.key == *path_segment {
                    found_hash = Some(proved_key_value.proof);
                    if let Some(value_bytes) = &proved_key_value.value {
                        found_value_bytes = Some(value_bytes.clone());

                        if i == query.path.len() - 1 {
                            let element = Element::deserialize(value_bytes, grove_version)?;
                            count = Self::extract_count_from_element(&element);
                        }
                    }
                    break;
                }
            }

            let value_bytes = found_value_bytes.ok_or_else(|| {
                Error::InvalidProof(
                    PathQuery::new_unsized(current_path.clone(), key_query.clone()),
                    format!(
                        "V1 trunk: path segment {} not found in proof result",
                        hex::encode(path_segment)
                    ),
                )
            })?;

            let expected_hash = found_hash.ok_or_else(|| {
                Error::InvalidProof(
                    PathQuery::new_unsized(current_path.clone(), key_query.clone()),
                    format!(
                        "V1 trunk: no hash found for path segment {}",
                        hex::encode(path_segment)
                    ),
                )
            })?;

            layer_infos.push(LayerInfo {
                value_bytes,
                expected_hash,
                layer_root_hash,
            });

            current_layer = current_layer
                .lower_layers
                .get(path_segment)
                .ok_or_else(|| {
                    Error::InvalidProof(
                        PathQuery::new_unsized(current_path.clone(), key_query),
                        format!(
                            "V1 trunk: missing lower layer for path segment {}",
                            hex::encode(path_segment)
                        ),
                    )
                })?;

            current_path.push(path_segment.clone());
        }

        let count = count.ok_or_else(|| {
            Error::InvalidProof(
                PathQuery::new_unsized(current_path.clone(), Query::default()),
                "V1 trunk: could not extract count from path - target is not a count tree element"
                    .to_string(),
            )
        })?;

        // Extract merk bytes from the target layer
        let target_merk_bytes = match &current_layer.merk_proof {
            ProofBytes::Merk(bytes) => bytes,
            _ => {
                return Err(Error::InvalidProof(
                    PathQuery::new_unsized(current_path.clone(), Query::default()),
                    "V1 trunk proof: expected Merk proof bytes at target layer".to_string(),
                ));
            }
        };

        // Determine the lower hash -- always computed, even for empty trees.
        // This is the critical security fix: V0 skipped this for count==0.
        let (lower_hash, target_tree_opt) = if count == 0 {
            if !target_merk_bytes.is_empty() {
                return Err(Error::InvalidProof(
                    PathQuery::new_unsized(current_path.clone(), Query::default()),
                    format!(
                        "V1 trunk: target layer has {} bytes but count is 0 (expected empty)",
                        target_merk_bytes.len()
                    ),
                ));
            }
            (NULL_HASH, None)
        } else {
            let tree_depth = calculate_max_tree_depth_from_count(count);
            let _chunk_depths =
                calculate_chunk_depths(tree_depth, query.max_depth).map_err(|e| {
                    Error::CorruptedData(format!("invalid chunk depth parameters: {}", e))
                })?;

            let mut decoder = Decoder::new(target_merk_bytes);
            let ops: Vec<Op> = decoder
                .by_ref()
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| {
                    Error::CorruptedData(format!("Failed to decode V1 trunk proof: {}", e))
                })?;
            if decoder.remaining_bytes() > 0 {
                return Err(Error::CorruptedData(format!(
                    "V1 trunk proof has {} unconsumed trailing bytes",
                    decoder.remaining_bytes()
                )));
            }

            let target_tree = execute(ops.iter().map(|op| Ok(op.clone())), false, |_| Ok(()))
                .unwrap()
                .map_err(|e| {
                    Error::InvalidProof(
                        PathQuery::new_unsized(current_path.clone(), Query::default()),
                        format!("Failed to execute V1 trunk proof: {}", e),
                    )
                })?;

            let hash = target_tree.hash().unwrap();
            (hash, Some(target_tree))
        };

        // ALWAYS verify the cryptographic chain from trunk up through all layers.
        // This is the security fix: V0 skipped this when count==0, allowing
        // an attacker to forge the element bytes while keeping the original
        // value_hash in a KVValueHash node.
        let mut current_lower_hash = lower_hash;
        for (i, layer_info) in layer_infos.iter().rev().enumerate() {
            let parent = ParentCommitment {
                value_bytes: &layer_info.value_bytes,
                value_hash: &layer_info.expected_hash,
            };
            parent.check(&current_lower_hash).map_err(|combined_hash| {
                Error::InvalidProof(
                    PathQuery::new_unsized(current_path.clone(), Query::default()),
                    format!(
                        "V1 trunk hash mismatch at layer {} from bottom: expected {}, got {}",
                        i,
                        hex::encode(layer_info.expected_hash),
                        hex::encode(combined_hash)
                    ),
                )
            })?;

            current_lower_hash = layer_info.layer_root_hash;
        }

        // Handle empty tree early return (AFTER hash verification)
        if count == 0 {
            return Ok((
                grovedb_root_hash,
                GroveTrunkQueryResult {
                    elements: BTreeMap::new(),
                    leaf_keys: BTreeMap::new(),
                    chunk_depths: vec![],
                    max_tree_depth: 0,
                    tree: grovedb_merk::proofs::tree::Tree::from(Node::Hash(NULL_HASH)),
                },
            ));
        }

        // Non-empty tree: extract elements
        let target_tree = target_tree_opt.unwrap();
        let tree_depth = calculate_max_tree_depth_from_count(count);
        let chunk_depths = calculate_chunk_depths(tree_depth, query.max_depth)
            .map_err(|e| Error::CorruptedData(format!("invalid chunk depth parameters: {}", e)))?;

        let max_depth = chunk_depths.first().copied().unwrap_or(0) as usize;
        let mut elements = BTreeMap::new();
        let mut leaf_keys = BTreeMap::new();
        Self::extract_elements_and_leaf_keys(
            &target_tree,
            &mut elements,
            &mut leaf_keys,
            0,
            max_depth,
            grove_version,
        )?;

        let trunk_result = GroveTrunkQueryResult {
            elements,
            leaf_keys,
            chunk_depths,
            max_tree_depth: tree_depth,
            tree: target_tree,
        };

        Ok((grovedb_root_hash, trunk_result))
    }

    /// Recursively extract elements and leaf keys from a proof tree.
    ///
    /// Elements are nodes with key-value data that can be deserialized.
    /// Leaf keys are nodes that have at least one `Node::Hash` child, mapped
    /// to their LeafInfo (hash + optional count for branch verification).
    ///
    /// # Arguments
    /// * `tree` - The proof tree to extract from
    /// * `elements` - Output map of key -> Element
    /// * `leaf_keys` - Output map of key -> LeafInfo (hash + count)
    /// * `current_depth` - Current depth in the tree (0 = root)
    /// * `max_depth` - Maximum allowed depth (nodes beyond this should be Hash)
    /// * `grove_version` - Version for Element deserialization
    fn extract_elements_and_leaf_keys(
        tree: &grovedb_merk::proofs::tree::Tree,
        elements: &mut BTreeMap<Vec<u8>, Element>,
        leaf_keys: &mut BTreeMap<Vec<u8>, crate::query::LeafInfo>,
        current_depth: usize,
        max_depth: usize,
        grove_version: &GroveVersion,
    ) -> Result<(), Error> {
        // Check that we haven't exceeded the max depth
        if current_depth > max_depth {
            return Err(Error::InvalidProof(
                PathQuery::new_unsized(Vec::new(), Query::default()),
                format!(
                    "Trunk proof exceeds max depth: current depth {} > max depth {}",
                    current_depth, max_depth
                ),
            ));
        }

        // Check for inconsistent depth: if one child is Hash and the other exists
        // but is not Hash, the proof has inconsistent truncation depth
        let left_is_hash = tree
            .left
            .as_ref()
            .map(|c| matches!(c.tree.node, Node::Hash(_)));
        let right_is_hash = tree
            .right
            .as_ref()
            .map(|c| matches!(c.tree.node, Node::Hash(_)));

        // If both children exist, they must both be Hash or both be non-Hash
        if let (Some(left_hash), Some(right_hash)) = (left_is_hash, right_is_hash)
            && left_hash != right_hash
        {
            return Err(Error::InvalidProof(
                PathQuery::new_unsized(Vec::new(), Query::default()),
                "Inconsistent trunk proof depth: one child is Hash while the other is not"
                    .to_string(),
            ));
        }

        // Extract key and value from this node - must exist for valid trunk proofs
        let (key, value) = Self::get_key_value_from_node(&tree.node).ok_or_else(|| {
            Error::InvalidProof(
                PathQuery::new_unsized(Vec::new(), Query::default()),
                format!(
                    "Trunk proof contains node without key/value data: {:?}",
                    tree.node
                ),
            )
        })?;

        let element = Element::deserialize(&value, grove_version)?;

        // A row only reaches here under a genuine root hash, but the merk
        // root covers a tree's or reference's `value_hash`, not its bytes:
        // whether the node form binds them is version-gated (#859).
        Self::check_chunk_proof_row(&tree.node, &key, &value, &element, grove_version)?;

        elements.insert(key.clone(), element);

        // Check if this node has Hash children (making it a leaf)
        let has_hash_child = left_is_hash.unwrap_or(false) || right_is_hash.unwrap_or(false);

        if has_hash_child {
            // Store the node's hash and count as LeafInfo for branch queries.
            // When a branch query is made for this key, the branch proof's root hash
            // should match this node's hash.
            let node_hash = tree.hash().unwrap();

            // Extract count from TreeFeatureType if available
            // Note: KVHashCount is not included as it never reaches this code path
            let count = match &tree.node {
                Node::KVValueHashFeatureType(_, _, _, feature_type)
                | Node::KVValueHashFeatureTypeWithChildHash(_, _, _, feature_type, _) => {
                    feature_type.count()
                }
                Node::KVCount(_, _, count) => Some(*count),
                Node::KVRefValueHashCount(_, _, _, count) => Some(*count),
                // Dual-axis (PCPS) variants — count lives at the same
                // position as the single-axis count.
                Node::KVCountSum(_, _, count, _) => Some(*count),
                Node::KVCountBigSum(_, _, count, _) => Some(*count),
                _ => None,
            };

            leaf_keys.insert(
                key,
                crate::query::LeafInfo {
                    hash: node_hash,
                    count,
                },
            );
        }

        // Recurse into non-Hash children
        if let Some(left) = &tree.left
            && !matches!(left.tree.node, Node::Hash(_))
        {
            Self::extract_elements_and_leaf_keys(
                &left.tree,
                elements,
                leaf_keys,
                current_depth + 1,
                max_depth,
                grove_version,
            )?;
        }
        if let Some(right) = &tree.right
            && !matches!(right.tree.node, Node::Hash(_))
        {
            Self::extract_elements_and_leaf_keys(
                &right.tree,
                elements,
                leaf_keys,
                current_depth + 1,
                max_depth,
                grove_version,
            )?;
        }

        Ok(())
    }

    /// Extract key and value from a node if it has both.
    fn get_key_value_from_node(node: &Node) -> Option<(Vec<u8>, Vec<u8>)> {
        node.key_and_value()
            .map(|(key, value)| (key.to_vec(), value.to_vec()))
    }

    /// Extract the count from a CountTree, CountSumTree, ProvableCountTree,
    /// or ProvableCountSumTree element. Looks through `NonCounted` so that a
    /// trunk proof rooted at a wrapped count tree still extracts the inner
    /// tree's count.
    fn extract_count_from_element(element: &Element) -> Option<u64> {
        match element.underlying() {
            Element::CountTree(_, count, _)
            | Element::CountSumTree(_, count, ..)
            | Element::CountBigSumTree(_, count, ..)
            | Element::ProvableCountTree(_, count, _)
            | Element::ProvableCountSumTree(_, count, ..)
            | Element::ProvableCountProvableSumTree(_, count, ..)
            | Element::ProvableCountProvableBigSumTree(_, count, ..) => Some(*count),
            _ => None,
        }
    }

    /// Verify a serialized branch chunk proof.
    ///
    /// # Arguments
    /// * `proof` - The serialized proof bytes
    /// * `query` - The path branch chunk query
    /// * `expected_root_hash` - The expected root hash of the branch (from
    ///   parent trunk/branch proof)
    /// * `grove_version` - The GroveDB version for element deserialization
    ///
    /// # Returns
    /// `GroveBranchQueryResult` containing:
    /// - Deserialized GroveDB Elements
    /// - Leaf keys with their hashes for subsequent branch queries (if more
    ///   depth remains)
    /// - The verified branch root hash
    pub fn verify_branch_chunk_proof(
        proof: &[u8],
        query: &crate::query::PathBranchChunkQuery,
        expected_root_hash: CryptoHash,
        grove_version: &GroveVersion,
    ) -> Result<crate::query::GroveBranchQueryResult, Error> {
        // Decode the proof ops
        let mut decoder = Decoder::new(proof);
        let ops: Vec<Op> = decoder
            .by_ref()
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| Error::CorruptedData(format!("Failed to decode branch proof: {}", e)))?;
        if decoder.remaining_bytes() > 0 {
            return Err(Error::CorruptedData(format!(
                "Branch proof has {} unconsumed trailing bytes",
                decoder.remaining_bytes()
            )));
        }

        // Execute the proof to build the tree structure and get its root hash
        // Use collapse=false to preserve the full tree structure for element extraction
        let branch_tree = execute(ops.iter().map(|op| Ok(op.clone())), false, |_| Ok(()))
            .unwrap()
            .map_err(|e| {
                Error::InvalidProof(
                    PathQuery::new_unsized(query.path.clone(), Query::default()),
                    format!("Failed to execute branch proof: {}", e),
                )
            })?;

        let branch_root_hash = branch_tree.hash().unwrap();

        // Verify the computed hash matches the expected hash from the parent proof
        if branch_root_hash != expected_root_hash {
            return Err(Error::InvalidProof(
                PathQuery::new_unsized(query.path.clone(), Query::default()),
                format!(
                    "Branch root hash mismatch: expected {}, got {}",
                    hex::encode(expected_root_hash),
                    hex::encode(branch_root_hash)
                ),
            ));
        }

        // Extract elements and leaf keys from the proof tree
        let mut elements = BTreeMap::new();
        let mut leaf_keys = BTreeMap::new();
        Self::extract_elements_and_leaf_keys(
            &branch_tree,
            &mut elements,
            &mut leaf_keys,
            0,
            query.depth as usize,
            grove_version,
        )?;

        Ok(crate::query::GroveBranchQueryResult {
            elements,
            leaf_keys,
            branch_root_hash,
            tree: branch_tree,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SizedQuery;

    #[test]
    fn verify_v1_missing_path_errors_preserve_exact_text() {
        let grove_version = GroveVersion::latest();
        let prove_options = ProveOptions::default();
        let verify_options = VerifyOptions::default();
        let empty_lower = BTreeMap::new();
        let missing: &[&[u8]] = &[b"other"];

        let mut q = Query::new();
        q.insert_key(b"k".to_vec());
        let query = PathQuery::new(vec![b"expected".to_vec()], SizedQuery::new(q, None, None));

        let mut limit_state = crate::operations::proof::V1LimitState::new(None);
        let mut result: Vec<PathKeyOptionalElementTrio> = Vec::new();
        let mut axis_outcomes = Vec::new();
        let mut last_tree_type = None;

        let err = GroveDb::verify_layer_proof_v1(
            &[],
            &empty_lower,
            &prove_options,
            &query,
            false,
            &mut limit_state,
            None,
            missing,
            &mut result,
            &mut axis_outcomes,
            &mut last_tree_type,
            &verify_options,
            0,
            grove_version,
        )
        .expect_err("missing path must error in verify_layer_proof_v1");

        let expected_v1_msg = format!(
            "verify v1: path {} should be part of path_query {}",
            missing
                .iter()
                .map(hex::encode)
                .collect::<Vec<_>>()
                .join("/"),
            query
        );
        match err {
            Error::CorruptedPath(msg) => assert_eq!(msg, expected_v1_msg),
            other => panic!("expected CorruptedPath, got {other:?}"),
        }

        let mut range_q = Query::new();
        range_q.insert_all();
        let count_offset_query = PathQuery::new(
            vec![b"expected".to_vec()],
            SizedQuery::new(range_q, Some(5), Some(1)),
        );
        let mut limit_state = crate::operations::proof::V1LimitState::new(Some(5));
        let err = GroveDb::verify_layer_proof_v1(
            &[],
            &empty_lower,
            &prove_options,
            &count_offset_query,
            false,
            &mut limit_state,
            None,
            missing,
            &mut result,
            &mut axis_outcomes,
            &mut last_tree_type,
            &verify_options,
            0,
            grove_version,
        )
        .expect_err("missing path must error in run_count_offset_layer_dispatch");

        let expected_co_msg = format!(
            "count-offset verify: path {} should be part of path_query {}",
            missing
                .iter()
                .map(hex::encode)
                .collect::<Vec<_>>()
                .join("/"),
            count_offset_query
        );
        match err {
            Error::CorruptedPath(msg) => assert_eq!(msg, expected_co_msg),
            other => panic!("expected CorruptedPath, got {other:?}"),
        }

        let empty_dense = grovedb_dense_fixed_sized_merkle_tree::DenseTreeProof {
            entries: vec![],
            node_value_hashes: vec![],
            node_hashes: vec![],
        };
        let empty_bulk = grovedb_bulk_append_tree::BulkAppendTreeProof {
            chunk_proof: grovedb_merkle_mountain_range::MmrTreeProof::new(0, vec![], vec![]),
            buffer_proof: empty_dense.clone(),
        }
        .verify_and_compute_root(4, 0)
        .unwrap()
        .1;
        let mut limit_left = None;
        let err = GroveDb::report_bulk_append_entries(
            &empty_bulk,
            missing,
            &mut limit_left,
            &mut result,
            &query,
            grove_version,
        )
        .expect_err("missing path must error in report_bulk_append_entries");
        match err {
            Error::InvalidProof(returned_query, msg) => {
                assert_eq!(returned_query, query);
                assert_eq!(msg, "BulkAppendTree path not found in query");
            }
            other => panic!("expected InvalidProof, got {other:?}"),
        }

        let mmr_leaf_val = b"leaf".to_vec();
        let mmr_proof =
            grovedb_merkle_mountain_range::MmrTreeProof::new(1, vec![(0, mmr_leaf_val)], vec![]);
        let (mmr_root, _) = mmr_proof.verify_and_get_root().unwrap();
        let mmr_elem = Element::MmrTree(1, None);
        let mmr_elem_bytes = mmr_elem.serialize(grove_version).unwrap();
        let mmr_vh = combine_hash(value_hash(&mmr_elem_bytes).value(), &mmr_root)
            .value()
            .to_owned();
        let mmr_parent = ParentCommitment {
            value_bytes: &mmr_elem_bytes,
            value_hash: &mmr_vh,
        };
        let mmr_bytes = mmr_proof.encode_to_vec().unwrap();
        let err = GroveDb::verify_mmr_lower_layer(
            &mmr_bytes,
            &mmr_elem,
            mmr_parent,
            missing,
            &mut limit_left,
            &mut result,
            &query,
            true,
            grove_version,
        )
        .expect_err("missing path must error in verify_mmr_lower_layer");
        match err {
            Error::InvalidProof(returned_query, msg) => {
                assert_eq!(returned_query, query);
                assert_eq!(msg, "MMR path not found in query");
            }
            other => panic!("expected InvalidProof, got {other:?}"),
        }

        let dense_bytes = empty_dense.encode_to_vec().unwrap();
        let dense_elem = Element::DenseAppendOnlyFixedSizeTree(0, 4, None);
        let dense_elem_bytes = dense_elem.serialize(grove_version).unwrap();
        let dense_vh = combine_hash(value_hash(&dense_elem_bytes).value(), &NULL_HASH)
            .value()
            .to_owned();
        let dense_parent = ParentCommitment {
            value_bytes: &dense_elem_bytes,
            value_hash: &dense_vh,
        };
        let err = GroveDb::verify_dense_tree_lower_layer(
            &dense_bytes,
            &dense_elem,
            dense_parent,
            missing,
            &mut limit_left,
            &mut result,
            &query,
            true,
            grove_version,
        )
        .expect_err("missing path must error in verify_dense_tree_lower_layer");
        match err {
            Error::InvalidProof(returned_query, msg) => {
                assert_eq!(returned_query, query);
                assert_eq!(msg, "DenseTree path not found in query");
            }
            other => panic!("expected InvalidProof, got {other:?}"),
        }
    }
}
