//! `add_element_on_transaction` — **v2** (current behaviour, `GROVE_V4`+).
//!
//! Identical to [`super::v1`] except for how a `Reference` /
//! `ReferenceWithSumItem` computes the value hash it binds: the terminal of
//! the chain is resolved with `follow_reference_as_stored`, so the hash is
//! taken over the terminal's **stored** bytes — wrapper included when the
//! terminal is a `NonCounted`-wrapped item. That is the representation the
//! batch reference resolver has always committed to (it reads the terminal's
//! merk value hash, or hashes the outer element), so from v2 on a reference
//! written directly and the same reference written through `apply_batch`
//! produce the same root, pass `verify_grovedb`, and verify in V1 proofs.
//!
//! v1 resolved the terminal with the presentation-oriented `follow_reference`,
//! which looks through the wrapper before hashing; for a wrapped terminal that
//! bakes `H(inner)` instead of `H(NonCounted(inner))` into the reference node.
//! `GROVE_V3` is live, so v1 keeps that behaviour (issue #858).
//!
//! v2 also refuses a reference whose chain runs back through the position
//! being written. v1 resolved the chain from the target alone, and the
//! written position still holds its previous element in storage, so
//! overwriting the item `B` of `A -> B` with a reference back to `A` read the
//! stale item, looked acyclic, and committed the cycle `A -> B -> A`; every
//! later `get`, proof and `verify_grovedb` on either key then failed with
//! `CyclicReference`. The batch resolver has always refused this, because the
//! overwriting op is in `ops_by_qualified_paths`. Refusing it here flips an
//! accepted/rejected outcome, hence the gate.
//!
//! v2 further refuses a reference whose chain terminates at a tree element (any
//! `is_any_tree()` terminal, empty or populated). The batch reference resolver
//! has always rejected that shape (`"references can not point to trees being
//! updated"`), but v0/v1 accepted it and committed only `H(tree element
//! bytes)` — a commitment that does not bind the subtree's contents and whose
//! row cannot be proved. v1 keeps accepting it for the same consensus reason.
//!
//! v2 also binds a non-empty indexed-tree element's claimed secondary root
//! keys (PCIT / PSIT secondary, PCPSIT per-axis roots) to the **stored**
//! element's values before opening the secondaries (issue #897). v0/v1 opened
//! each secondary Merk with the incoming key and compared the returned root
//! key against that same input — circular, since every row of a secondary
//! Merk is a node key in its storage and any of them opens successfully as a
//! "root". A caller supplying the canonical primary root key and aggregates
//! but a non-root node key as a secondary root committed the hash of an
//! interior/leaf node, authenticating a strict subtree of the index as the
//! whole index. The stored element's bytes are hash-committed by the parent
//! Merk, so they are the canonical authority; v1 keeps the circular check for
//! the same consensus reason.

use grovedb_costs::{
    cost_return_on_error, cost_return_on_error_into, cost_return_on_error_no_add, CostResult,
    CostsExt, OperationCost,
};
use grovedb_element::reference_path::path_from_reference_path_type;
use grovedb_merk::{
    element::{
        costs::ElementCostExtensions, exists::ElementExistsInStorageExtensions,
        get::ElementFetchFromStorageExtensions, insert::ElementInsertToStorageExtensions,
        ElementExt,
    },
    tree::NULL_HASH,
    tree_type::TreeType,
    Merk,
};
use grovedb_path::SubtreePath;
use grovedb_version::version::GroveVersion;

use super::super::{check_wide_sum_tree_creation, InsertOptions};
use crate::{propagation, Element, Engine, Error, GroveDb, Transaction};

impl<E: Engine> GroveDb<E> {
    /// Refuses the insert of an indexed tree element that names roots, over
    /// the indexed tree at `tree_path`, while a mark stands at or under it.
    /// What such an element names is held to the element that is stored,
    /// and that one is behind until a finalize.
    fn refuse_indexed_claim_while_marked<B: AsRef<[u8]>>(
        &self,
        tree_path: &SubtreePath<B>,
        transaction: &Transaction<'_, E>,
        grove_version: &GroveVersion,
    ) -> Result<(), Error> {
        propagation::operations::refuse_while_marked(
            &self.db,
            &tree_path.to_vec(),
            "the insert of an indexed tree element that names its roots",
            transaction,
            grove_version,
        )
    }

    /// `add_element_on_transaction` v2 — see the module documentation.
    pub(crate) fn add_element_on_transaction_v2<'a, 'db: 'a, B: AsRef<[u8]>>(
        &'db self,
        path: SubtreePath<B>,
        key: &[u8],
        element: Element,
        options: InsertOptions,
        transaction: &'a Transaction<'db, E>,
        batch: &'a E::Batch,
        grove_version: &GroveVersion,
    ) -> CostResult<Merk<E::Subtree<'a>>, Error> {
        let mut cost = OperationCost::default();

        let mut subtree_to_insert_into = cost_return_on_error!(
            &mut cost,
            self.open_transactional_merk_at_path(
                path.clone(),
                transaction,
                Some(batch),
                grove_version
            )
        );
        cost_return_on_error!(
            &mut cost,
            self.add_element_to_cached_merk_v2(
                &mut subtree_to_insert_into,
                path,
                key,
                element,
                options,
                transaction,
                batch,
                grove_version,
            )
        );
        Ok(subtree_to_insert_into).wrap_with_cost(cost)
    }

    /// V4 insertion mechanics applied to an already prepared Merk.
    pub(crate) fn add_element_to_cached_merk_v2<'a, 'db: 'a, B: AsRef<[u8]>>(
        &'db self,
        subtree_to_insert_into: &mut Merk<E::Subtree<'a>>,
        path: SubtreePath<B>,
        key: &[u8],
        element: Element,
        options: InsertOptions,
        transaction: &'a Transaction<'db, E>,
        batch: &'a E::Batch,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        let mut cost = OperationCost::default();

        // if we don't allow a tree override then we should check

        if options.checks_for_override() {
            let maybe_element_bytes = cost_return_on_error!(
                &mut cost,
                subtree_to_insert_into
                    .get(
                        key,
                        true,
                        Some(&Element::value_defined_cost_for_serialized_value),
                        grove_version,
                    )
                    .map_err(|e| Error::CorruptedData(e.to_string()))
            );
            if let Some(element_bytes) = maybe_element_bytes {
                if options.validate_insertion_does_not_override {
                    return Err(Error::OverrideNotAllowed(
                        "insertion not allowed to override",
                    ))
                    .wrap_with_cost(cost);
                }
                if options.validate_insertion_does_not_override_tree {
                    let element = cost_return_on_error_no_add!(
                        cost,
                        Element::deserialize(element_bytes.as_slice(), grove_version).map_err(
                            |_| {
                                Error::CorruptedData(String::from("unable to deserialize element"))
                            }
                        )
                    );
                    if element.is_any_tree() {
                        return Err(Error::OverrideNotAllowed(
                            "insertion not allowed to override tree",
                        ))
                        .wrap_with_cost(cost);
                    }
                }
            }
        }

        // A grove version that predates a tree with a 128-bit provable or
        // counted sum refuses to create one.
        cost_return_on_error_no_add!(
            cost,
            check_wide_sum_tree_creation(&element, "insert", grove_version,)
        );

        // Dispatch via the underlying element so a NonCounted wrapper takes
        // the same path as its inner element. The actual `element.insert*`
        // calls operate on the outer wrapper, which is what we want — the
        // serialized wrapper bytes go to storage.
        match element.underlying() {
            // `ReferenceWithSumItem` shares the reference resolution + proof
            // shape with `Reference`. The merk feature_type derived from the
            // element's `sum_value_or_default()` already routes the sum into
            // any sum-bearing parent; the call site is otherwise identical.
            Element::Reference(reference_path, ..)
            | Element::ReferenceWithSumItem(reference_path, ..) => {
                let path = path.to_vec(); // TODO: need for support for references in path library
                let reference_path = cost_return_on_error_into!(
                    &mut cost,
                    path_from_reference_path_type(reference_path.clone(), &path, Some(key))
                        .wrap_with_cost(OperationCost::default())
                );
                // The position this reference is written to. Storage still
                // holds whatever was there before (an item, an older
                // reference), so a chain resolved from the target alone would
                // read that stale element and miss that it runs back here:
                // an overwrite could close a cycle every later read fails on.
                let mut referrer_qualified_path = path;
                referrer_qualified_path.push(key.to_vec());

                // Commitment-preserving resolution: the reference binds the
                // terminal's stored bytes, wrapper included. This is what
                // the batch path commits to as well — see the module docs.
                // The walk is seeded with the referrer's own position and
                // refuses the chain as cyclic if it reaches it.
                let referenced_item = cost_return_on_error!(
                    &mut cost,
                    self.follow_reference_as_stored_for_write(
                        referrer_qualified_path,
                        reference_path.as_slice().into(),
                        false,
                        Some(transaction),
                        grove_version
                    )
                );

                // A reference must terminate at a value. A tree terminal
                // would only bind `H(tree element bytes)`: the subtree
                // behind it is not part of the commitment, so mutating
                // the subtree leaves the reference (and `verify_grovedb`)
                // untouched, a subquery through the reference errors, and
                // the row cannot be proved (the V1 verifier expects a lower
                // layer for a non-empty tree). The batch reference resolver
                // has always refused this; refuse it on the direct path too.
                // `is_any_tree` looks through a `NonCounted` wrapper.
                if referenced_item.is_any_tree() {
                    return Err(Error::InvalidInput("references can not point to trees"))
                        .wrap_with_cost(cost);
                }

                let referenced_element_value_hash = cost_return_on_error_into!(
                    &mut cost,
                    referenced_item.logical_value_hash(grove_version)
                );

                cost_return_on_error_into!(
                    &mut cost,
                    element.insert_reference(
                        subtree_to_insert_into,
                        key,
                        referenced_element_value_hash,
                        Some(options.as_merk_options()),
                        grove_version,
                    )
                );
            }
            // v1: all tree types — including `CountSumTree` / `ProvableCountTree`
            // / `ProvableCountSumTree` — are written as layered subtrees. This is
            // the behaviour selected by `GROVE_V3`+; for `GROVE_V1` / `GROVE_V2`
            // those three types take the plain-value `Op::Put` arm in
            // [`super::v0`] instead, to preserve the protocol-v11 consensus root.
            Element::Tree(value, _)
            | Element::SumTree(value, ..)
            | Element::BigSumTree(value, ..)
            | Element::CountTree(value, ..)
            | Element::CountSumTree(value, ..)
            | Element::CountBigSumTree(value, ..)
            | Element::ProvableCountTree(value, ..)
            | Element::ProvableCountSumTree(value, ..)
            | Element::ProvableSumTree(value, ..)
            | Element::ProvableBigSumTree(value, ..)
            | Element::ProvableCountProvableSumTree(value, ..)
            | Element::ProvableCountProvableBigSumTree(value, ..) => {
                if value.is_some() {
                    return Err(Error::InvalidCodeExecution(
                        "a tree should be empty at the moment of insertion when not using batches",
                    ))
                    .wrap_with_cost(cost);
                } else {
                    cost_return_on_error_into!(
                        &mut cost,
                        element.insert_subtree(
                            subtree_to_insert_into,
                            key,
                            NULL_HASH,
                            Some(options.as_merk_options()),
                            grove_version
                        )
                    );
                }
            }
            // CommitmentTree uses BulkAppendTree internally; the initial child
            // hash must include the empty sinsemilla root so V1 proof
            // verification works even before the first append.
            Element::CommitmentTree(..) => {
                cost_return_on_error_into!(
                    &mut cost,
                    element.insert_subtree(
                        subtree_to_insert_into,
                        key,
                        grovedb_commitment_tree::EMPTY_COMMITMENT_TREE_STATE_ROOT,
                        Some(options.as_merk_options()),
                        grove_version
                    )
                );
            }
            // PrivateDocumentStore: the initial child hash is the empty
            // state root for the element's committed config (the state root
            // binds {entry_size, chunk_power}), so V1 proof verification and
            // verify_grovedb agree even before the first append. Creation is
            // version-gated and only an empty store may be inserted; entries
            // are appended via the typed private_document_store_insert path.
            Element::PrivateDocumentStore(total_count, entry_size, chunk_power, _) => {
                cost_return_on_error_no_add!(
                    cost,
                    crate::operations::private_document_store::validate_private_document_store_creation(
                        *total_count,
                        *entry_size,
                        *chunk_power,
                        grove_version,
                    )
                );
                // Write-once: creating a store over an existing element is
                // rejected on the direct path too, matching the batch arm.
                // A silent overwrite would reset the element to empty while
                // leaving the old chunk blobs and MMR nodes in the data
                // namespace.
                let already_exists = cost_return_on_error_into!(
                    &mut cost,
                    element.element_at_key_already_exists(
                        subtree_to_insert_into,
                        key,
                        grove_version,
                    )
                );
                if already_exists {
                    return Err(Error::InvalidInput(
                        "a private document store already exists at this key; it is append-only \
                         and cannot be overwritten",
                    ))
                    .wrap_with_cost(cost);
                }
                // Deriving the empty root performs two blake3 calls — the
                // committed-config hash and the composite `pds_state` hash —
                // neither of which the helper can bill, since it returns a
                // bare array. Charge them here so creating a store is not
                // two hashes cheaper than it really is.
                cost.hash_node_calls = cost.hash_node_calls.saturating_add(2);
                cost_return_on_error_into!(
                    &mut cost,
                    element.insert_subtree(
                        subtree_to_insert_into,
                        key,
                        grovedb_private_document_store::empty_private_document_store_state_root(
                            *entry_size,
                            *chunk_power,
                        ),
                        Some(options.as_merk_options()),
                        grove_version
                    )
                );
            }
            // MmrTree, BulkAppendTree, DenseAppendOnlyFixedSizeTree: initial
            // insert uses NULL_HASH since these trees start empty.
            Element::MmrTree(..)
            | Element::BulkAppendTree(..)
            | Element::DenseAppendOnlyFixedSizeTree(..) => {
                cost_return_on_error_into!(
                    &mut cost,
                    element.insert_subtree(
                        subtree_to_insert_into,
                        key,
                        NULL_HASH,
                        Some(options.as_merk_options()),
                        grove_version
                    )
                );
            }
            Element::Item(..)
            | Element::SumItem(..)
            | Element::ItemWithSumItem(..)
            | Element::ItemWithBackwardsReferences(..)
            | Element::SumItemWithBackwardsReferences(..)
            | Element::ItemWithSumItemWithBackwardsReferences(..) => {
                // The backward-references item variants store exactly like
                // their plain counterparts; the backward-reference
                // bookkeeping only runs when the caller opts in via
                // `backwards_references` (routed before this call).
                //
                // DELIBERATE TRADEOFF (see adr/bidirectional_references.md):
                // without the flag, overwriting a key that carries backward
                // references performs NO cascade/propagation — any
                // bidirectional references pointing at it keep their old
                // hashes and `verify_grovedb(..., verify_references, ..)`
                // will then report them. Detecting that case would require
                // fetching the previous element on EVERY insert, a cost the
                // flag exists to avoid; consistency is the caller's promise
                // once they've mixed flagged and unflagged writes.
                cost_return_on_error_into!(
                    &mut cost,
                    element.insert(
                        subtree_to_insert_into,
                        key,
                        Some(options.as_merk_options()),
                        grove_version
                    )
                );
            }
            Element::BidirectionalReference(..) => {
                // Inserting a bidirectional reference must register its
                // backward reference on the target element, which only the
                // `MerkCache`-based flow performs (`insert_on_transaction`
                // v1 routes it there before ever reaching this function).
                // Fail closed.
                return Err(Error::NotSupported(
                    "bidirectional references can only be inserted through the \
                     backward-references insertion flow (GROVE_V4+)"
                        .to_owned(),
                ))
                .wrap_with_cost(cost);
            }
            Element::ProvableCountIndexedTree(primary, secondary, count_value, _) => {
                let (primary_root_hash, secondary_root_hash) =
                    if primary.is_none() && secondary.is_none() && *count_value == 0 {
                        // Empty cidx: both root keys absent AND count
                        // is zero. NULL_HASH for both Merks.
                        (NULL_HASH, NULL_HASH)
                    } else {
                        // Non-empty cidx: REQUIRE both root_keys to be
                        // Some(_) AND validate them against on-disk
                        // state. Reject partially-initialized claims
                        // explicitly:
                        //   - (None, None, count > 0): a cidx claiming
                        //     entries but with no roots — would persist
                        //     a count_value disconnected from any real
                        //     index content.
                        //   - (Some, None, _) / (None, Some, _): only
                        //     one of the two Merks claimed; would
                        //     persist asymmetric roots that fail H1-A
                        //     reconstruction.
                        if primary.is_none() || secondary.is_none() {
                            return Err(Error::InvalidInput(
                                "CountIndexedTree direct insertion: non-empty cidx must \
                                 have BOTH primary_root_key and secondary_root_key set \
                                 to Some(_); partial state (one None, one Some, or \
                                 count>0 with no roots) is not permitted",
                            ))
                            .wrap_with_cost(cost);
                        }
                        // Both roots are Some(_); open and verify they
                        // match the on-disk state. Mismatch ⇒ the
                        // element bytes would diverge from on-disk
                        // state; refuse rather than persist an
                        // inconsistent root_hash chain.
                        let child_path_owned = path.derive_owned_with_child(key.to_vec());
                        let child_path = SubtreePath::from(&child_path_owned);
                        cost_return_on_error_no_add!(
                            cost,
                            self.refuse_indexed_claim_while_marked(
                                &child_path,
                                transaction,
                                grove_version
                            )
                        );
                        let primary_merk = cost_return_on_error!(
                            &mut cost,
                            self.open_transactional_merk_at_path(
                                child_path.clone(),
                                transaction,
                                Some(batch),
                                grove_version,
                            )
                        );
                        let (p_hash, p_root_key, p_aggregate) = cost_return_on_error!(
                            &mut cost,
                            primary_merk
                                .root_hash_key_and_aggregate_data()
                                .map_err(Error::MerkError)
                        );
                        if &p_root_key != primary {
                            return Err(Error::InvalidInput(
                                "CountIndexedTree direct insertion: provided \
                                 primary_root_key does not match the existing \
                                 primary Merk's root key",
                            ))
                            .wrap_with_cost(cost);
                        }
                        // The aggregate SHAPE must match the variant too:
                        // `as_count_u64` reads a count out of both
                        // `ProvableCount` and `ProvableCountAndProvableSum`, so
                        // without this a PCIT element could be written over a
                        // populated PCPSIT primary whose count happens to
                        // match. The element and the on-disk primary would then
                        // disagree on arity, and the next `verify_grovedb`
                        // panics rather than erroring.
                        if p_aggregate.parent_tree_type() != TreeType::ProvableCountTree {
                            return Err(Error::InvalidInput(
                                "CountIndexedTree direct insertion: the existing \
                                 primary Merk is not a provable-count tree; the \
                                 element variant does not match the stored subtree",
                            ))
                            .wrap_with_cost(cost);
                        }
                        // Fetch the STORED element once — it serves two guards.
                        //
                        // In-place conversion guard: a DIFFERENT tree element
                        // already stored at this key can pass every check above
                        // (a plain ProvableCountTree's subtree is byte-compatible
                        // with this variant's primary, so the claimed roots and
                        // aggregates all match), but the per-axis secondaries
                        // would start EMPTY over a populated primary — the same
                        // no-reindex hazard as an axes schema change. Refuse
                        // the conversion.
                        //
                        // Canonical secondary binding (issue #897): the claimed
                        // secondary_root_key must equal the STORED element's.
                        // The primary is bound canonically already — its Merk is
                        // opened with the root key read from the stored parent
                        // element — but the secondary Merk is opened WITH the
                        // incoming key, so comparing the returned root key
                        // against that same input is circular: every row of the
                        // secondary Merk is a node key in its storage, any of
                        // them opens successfully as a "root", and the caller
                        // would commit the hash of an interior/leaf node,
                        // authenticating a strict subtree of the index as the
                        // whole index. The stored element's bytes are
                        // hash-committed by the parent Merk, so its
                        // secondary_root_key is the canonical authority.
                        let stored_underlying = cost_return_on_error!(
                            &mut cost,
                            Element::get_optional(subtree_to_insert_into, key, true, grove_version)
                                .map_err(Error::MerkError)
                        )
                        .map(|existing| existing.into_underlying());
                        match stored_underlying {
                            Some(Element::ProvableCountIndexedTree(_, stored_secondary, _, _)) => {
                                if &stored_secondary != secondary {
                                    return Err(Error::InvalidInput(
                                        "CountIndexedTree direct insertion: provided \
                                     secondary_root_key does not match the stored element's \
                                     canonical secondary root key",
                                    ))
                                    .wrap_with_cost(cost);
                                }
                            }
                            Some(other) if other.is_any_tree() => {
                                return Err(Error::InvalidInput(
                                    "CountIndexedTree direct insertion: an existing tree of a \
                                 different type is stored at this key; converting it in place \
                                 would leave the secondary index empty over a populated \
                                 primary (no reindex path)",
                                ))
                                .wrap_with_cost(cost);
                            }
                            // No stored element / stored non-tree cannot occur:
                            // `open_transactional_merk_at_path` above only
                            // succeeds when a stored TREE element exists at this
                            // key. Fail closed anyway — with no stored
                            // same-variant element there is no canonical
                            // authority to bind the claimed secondary to.
                            _ => {
                                return Err(Error::InvalidInput(
                                    "CountIndexedTree direct insertion: a non-empty claim \
                                 requires an existing stored indexed element to validate \
                                 the secondary root key against",
                                ))
                                .wrap_with_cost(cost);
                            }
                        }
                        // Also bind the claimed count_value to the primary's
                        // actual aggregate. Without this, a caller could
                        // supply correct root keys but a forged count that
                        // then gets hash-committed and propagated into
                        // ancestor aggregates.
                        if p_aggregate.as_count_u64() != *count_value {
                            return Err(Error::InvalidInput(
                                "CountIndexedTree direct insertion: provided \
                                 count_value does not match the existing \
                                 primary Merk's aggregate count",
                            ))
                            .wrap_with_cost(cost);
                        }
                        let secondary_merk = cost_return_on_error!(
                            &mut cost,
                            self.open_indexed_secondary_at_path(
                                child_path,
                                grovedb_element::indexed::IndexAxis::Count,
                                secondary.clone(),
                                transaction,
                                Some(batch),
                                grove_version,
                            )
                        );
                        let (s_hash, s_root_key, _) = cost_return_on_error!(
                            &mut cost,
                            secondary_merk
                                .root_hash_key_and_aggregate_data()
                                .map_err(Error::MerkError)
                        );
                        if &s_root_key != secondary {
                            return Err(Error::InvalidInput(
                                "CountIndexedTree direct insertion: provided \
                                 secondary_root_key does not match the existing \
                                 secondary Merk's root key",
                            ))
                            .wrap_with_cost(cost);
                        }
                        (p_hash, s_hash)
                    };
                cost_return_on_error_into!(
                    &mut cost,
                    element.insert_count_indexed_subtree(
                        subtree_to_insert_into,
                        key,
                        primary_root_hash,
                        secondary_root_hash,
                        Some(options.as_merk_options()),
                        grove_version,
                    )
                );
            }
            Element::ProvableSumIndexedTree(primary, secondary, sum_value, _) => {
                let (primary_root_hash, secondary_root_hash) =
                    if primary.is_none() && secondary.is_none() && *sum_value == 0 {
                        (NULL_HASH, NULL_HASH)
                    } else {
                        if primary.is_none() || secondary.is_none() {
                            return Err(Error::InvalidInput(
                                "ProvableSumIndexedTree direct insertion: non-empty PSIT must \
                                 have BOTH primary_root_key and secondary_root_key set to \
                                 Some(_); partial state is not permitted",
                            ))
                            .wrap_with_cost(cost);
                        }
                        let child_path_owned = path.derive_owned_with_child(key.to_vec());
                        let child_path = SubtreePath::from(&child_path_owned);
                        cost_return_on_error_no_add!(
                            cost,
                            self.refuse_indexed_claim_while_marked(
                                &child_path,
                                transaction,
                                grove_version
                            )
                        );
                        let primary_merk = cost_return_on_error!(
                            &mut cost,
                            self.open_transactional_merk_at_path(
                                child_path.clone(),
                                transaction,
                                Some(batch),
                                grove_version,
                            )
                        );
                        let (p_hash, p_root_key, p_aggregate) = cost_return_on_error!(
                            &mut cost,
                            primary_merk
                                .root_hash_key_and_aggregate_data()
                                .map_err(Error::MerkError)
                        );
                        if &p_root_key != primary {
                            return Err(Error::InvalidInput(
                                "ProvableSumIndexedTree direct insertion: provided \
                                 primary_root_key does not match the existing primary Merk's \
                                 root key",
                            ))
                            .wrap_with_cost(cost);
                        }
                        // Bind the claimed sum_value to the primary's actual
                        // aggregate so a forged sum cannot be hash-committed
                        // and propagated into ancestor aggregates.
                        if p_aggregate.parent_tree_type() != TreeType::ProvableSumTree {
                            return Err(Error::InvalidInput(
                                "ProvableSumIndexedTree direct insertion: the \
                                 existing primary Merk is not a provable-sum \
                                 tree; the element variant does not match the \
                                 stored subtree",
                            ))
                            .wrap_with_cost(cost);
                        }
                        // Fetch the STORED element once — it serves two guards.
                        //
                        // In-place conversion guard: a DIFFERENT tree element
                        // already stored at this key can pass every check above
                        // (a plain ProvableSumTree's subtree is byte-compatible
                        // with this variant's primary, so the claimed roots and
                        // aggregates all match), but the per-axis secondaries
                        // would start EMPTY over a populated primary — the same
                        // no-reindex hazard as an axes schema change. Refuse
                        // the conversion.
                        //
                        // Canonical secondary binding (issue #897): the claimed
                        // secondary_root_key must equal the STORED element's —
                        // the secondary Merk below is opened WITH the incoming
                        // key, so comparing the returned root key against that
                        // same input is circular (any row node key of the
                        // secondary opens successfully as a "root"). See the
                        // PCIT arm above for the full rationale.
                        let stored_underlying = cost_return_on_error!(
                            &mut cost,
                            Element::get_optional(subtree_to_insert_into, key, true, grove_version)
                                .map_err(Error::MerkError)
                        )
                        .map(|existing| existing.into_underlying());
                        match stored_underlying {
                            Some(Element::ProvableSumIndexedTree(_, stored_secondary, _, _)) => {
                                if &stored_secondary != secondary {
                                    return Err(Error::InvalidInput(
                                        "ProvableSumIndexedTree direct insertion: provided \
                                     secondary_root_key does not match the stored element's \
                                     canonical secondary root key",
                                    ))
                                    .wrap_with_cost(cost);
                                }
                            }
                            Some(other) if other.is_any_tree() => {
                                return Err(Error::InvalidInput(
                                "ProvableSumIndexedTree direct insertion: an existing tree of a \
                                 different type is stored at this key; converting it in place \
                                 would leave the secondary index empty over a populated \
                                 primary (no reindex path)",
                            ))
                            .wrap_with_cost(cost);
                            }
                            // No stored element / stored non-tree cannot occur:
                            // `open_transactional_merk_at_path` above only
                            // succeeds when a stored TREE element exists at this
                            // key. Fail closed anyway.
                            _ => {
                                return Err(Error::InvalidInput(
                                    "ProvableSumIndexedTree direct insertion: a non-empty claim \
                                 requires an existing stored indexed element to validate the \
                                 secondary root key against",
                                ))
                                .wrap_with_cost(cost);
                            }
                        }
                        if p_aggregate.as_sum_i64() != *sum_value {
                            return Err(Error::InvalidInput(
                                "ProvableSumIndexedTree direct insertion: provided \
                                 sum_value does not match the existing primary Merk's \
                                 aggregate sum",
                            ))
                            .wrap_with_cost(cost);
                        }
                        let secondary_merk = cost_return_on_error!(
                            &mut cost,
                            self.open_indexed_secondary_at_path(
                                child_path,
                                grovedb_element::indexed::IndexAxis::Sum,
                                secondary.clone(),
                                transaction,
                                Some(batch),
                                grove_version,
                            )
                        );
                        let (s_hash, s_root_key, _) = cost_return_on_error!(
                            &mut cost,
                            secondary_merk
                                .root_hash_key_and_aggregate_data()
                                .map_err(Error::MerkError)
                        );
                        if &s_root_key != secondary {
                            return Err(Error::InvalidInput(
                                "ProvableSumIndexedTree direct insertion: provided \
                                 secondary_root_key does not match the existing secondary \
                                 Merk's root key",
                            ))
                            .wrap_with_cost(cost);
                        }
                        (p_hash, s_hash)
                    };
                cost_return_on_error_into!(
                    &mut cost,
                    element.insert_count_indexed_subtree(
                        subtree_to_insert_into,
                        key,
                        primary_root_hash,
                        secondary_root_hash,
                        Some(options.as_merk_options()),
                        grove_version,
                    )
                );
            }
            Element::ProvableBigSumIndexedTree(primary, secondary, sum_value, _) => {
                let (primary_root_hash, secondary_root_hash) =
                    if primary.is_none() && secondary.is_none() && *sum_value == 0 {
                        (NULL_HASH, NULL_HASH)
                    } else {
                        if primary.is_none() || secondary.is_none() {
                            return Err(Error::InvalidInput(
                                "ProvableBigSumIndexedTree direct insertion: a non-empty tree \
                                 must have BOTH primary_root_key and secondary_root_key set to \
                                 Some(_); partial state is not permitted",
                            ))
                            .wrap_with_cost(cost);
                        }
                        let child_path_owned = path.derive_owned_with_child(key.to_vec());
                        let child_path = SubtreePath::from(&child_path_owned);
                        cost_return_on_error_no_add!(
                            cost,
                            self.refuse_indexed_claim_while_marked(
                                &child_path,
                                transaction,
                                grove_version
                            )
                        );
                        let primary_merk = cost_return_on_error!(
                            &mut cost,
                            self.open_transactional_merk_at_path(
                                child_path.clone(),
                                transaction,
                                Some(batch),
                                grove_version,
                            )
                        );
                        let (p_hash, p_root_key, p_aggregate) = cost_return_on_error!(
                            &mut cost,
                            primary_merk
                                .root_hash_key_and_aggregate_data()
                                .map_err(Error::MerkError)
                        );
                        if &p_root_key != primary {
                            return Err(Error::InvalidInput(
                                "ProvableBigSumIndexedTree direct insertion: provided \
                                 primary_root_key does not match the existing primary Merk's \
                                 root key",
                            ))
                            .wrap_with_cost(cost);
                        }
                        // Bind the claimed sum_value to the primary's actual
                        // aggregate so a forged sum cannot be hash-committed
                        // and propagated into ancestor aggregates.
                        if p_aggregate.parent_tree_type() != TreeType::ProvableBigSumTree {
                            return Err(Error::InvalidInput(
                                "ProvableBigSumIndexedTree direct insertion: the \
                                 existing primary Merk is not a provable-big-sum \
                                 tree; the element variant does not match the \
                                 stored subtree",
                            ))
                            .wrap_with_cost(cost);
                        }
                        // Fetch the STORED element once — it serves two guards.
                        //
                        // In-place conversion guard: a DIFFERENT tree element
                        // already stored at this key can pass every check above
                        // (a plain ProvableBigSumTree's subtree is byte-compatible
                        // with this variant's primary, so the claimed roots and
                        // aggregates all match), but the per-axis secondaries
                        // would start EMPTY over a populated primary — the same
                        // no-reindex hazard as an axes schema change. Refuse
                        // the conversion.
                        //
                        // Canonical secondary binding (issue #897): the claimed
                        // secondary_root_key must equal the STORED element's —
                        // the secondary Merk below is opened WITH the incoming
                        // key, so comparing the returned root key against that
                        // same input is circular (any row node key of the
                        // secondary opens successfully as a "root"). See the
                        // PCIT arm above for the full rationale.
                        let stored_underlying = cost_return_on_error!(
                            &mut cost,
                            Element::get_optional(subtree_to_insert_into, key, true, grove_version)
                                .map_err(Error::MerkError)
                        )
                        .map(|existing| existing.into_underlying());
                        match stored_underlying {
                            Some(Element::ProvableBigSumIndexedTree(_, stored_secondary, _, _)) => {
                                if &stored_secondary != secondary {
                                    return Err(Error::InvalidInput(
                                        "ProvableBigSumIndexedTree direct insertion: provided \
                                     secondary_root_key does not match the stored element's \
                                     canonical secondary root key",
                                    ))
                                    .wrap_with_cost(cost);
                                }
                            }
                            Some(other) if other.is_any_tree() => {
                                return Err(Error::InvalidInput(
                                "ProvableBigSumIndexedTree direct insertion: an existing tree of a \
                                 different type is stored at this key; converting it in place \
                                 would leave the secondary index empty over a populated \
                                 primary (no reindex path)",
                            ))
                            .wrap_with_cost(cost);
                            }
                            // No stored element / stored non-tree cannot occur:
                            // `open_transactional_merk_at_path` above only
                            // succeeds when a stored TREE element exists at this
                            // key. Fail closed anyway.
                            _ => {
                                return Err(Error::InvalidInput(
                                    "ProvableBigSumIndexedTree direct insertion: a non-empty claim \
                                 requires an existing stored indexed element to validate the \
                                 secondary root key against",
                                ))
                                .wrap_with_cost(cost);
                            }
                        }
                        if p_aggregate.as_summed_i128() != *sum_value {
                            return Err(Error::InvalidInput(
                                "ProvableBigSumIndexedTree direct insertion: provided \
                                 sum_value does not match the existing primary Merk's \
                                 aggregate sum",
                            ))
                            .wrap_with_cost(cost);
                        }
                        let secondary_merk = cost_return_on_error!(
                            &mut cost,
                            self.open_indexed_secondary_at_path(
                                child_path,
                                grovedb_element::indexed::IndexAxis::BigSum,
                                secondary.clone(),
                                transaction,
                                Some(batch),
                                grove_version,
                            )
                        );
                        let (s_hash, s_root_key, _) = cost_return_on_error!(
                            &mut cost,
                            secondary_merk
                                .root_hash_key_and_aggregate_data()
                                .map_err(Error::MerkError)
                        );
                        if &s_root_key != secondary {
                            return Err(Error::InvalidInput(
                                "ProvableBigSumIndexedTree direct insertion: provided \
                                 secondary_root_key does not match the existing secondary \
                                 Merk's root key",
                            ))
                            .wrap_with_cost(cost);
                        }
                        (p_hash, s_hash)
                    };
                cost_return_on_error_into!(
                    &mut cost,
                    element.insert_count_indexed_subtree(
                        subtree_to_insert_into,
                        key,
                        primary_root_hash,
                        secondary_root_hash,
                        Some(options.as_merk_options()),
                        grove_version,
                    )
                );
            }
            Element::ProvableCountProvableSumIndexedTree(
                primary,
                count_value,
                sum_value,
                axes,
                _,
            ) => {
                // Validate the axes TLV is canonical (sorted by tag, no
                // duplicates, 1..=3 entries, known tags) for BOTH the
                // empty and non-empty cases. The `Element` enum is public
                // and `axes_digest` does not validate, so without this an
                // empty PCPSIT with invalid/duplicate/unsorted axes could
                // be persisted (its digest would be computed over the
                // malformed TLV). Reuses the same check the constructors
                // run.
                cost_return_on_error_no_add!(
                    cost,
                    Element::validate_pcpsit_axes(axes).map_err(|_| Error::InvalidInput(
                        "ProvableCountProvableSumIndexedTree direct insertion: axes must be \
                         canonical (1..=3 entries, sorted ascending by tag, no duplicates, \
                         tags in 0..=2)"
                    ))
                );
                let axes_all_empty = axes.iter().all(|(_, sk)| sk.is_none());
                let (primary_root_hash, second_hash) = if primary.is_none()
                    && axes_all_empty
                    && *count_value == 0
                    && *sum_value == 0
                {
                    // Every axis slot is NULL_HASH for the empty case.
                    let zero_axes: Vec<(u8, grovedb_merk::CryptoHash)> =
                        axes.iter().map(|(t, _)| (*t, NULL_HASH)).collect();
                    let digest =
                        grovedb_merk::tree::axes_digest(&zero_axes).unwrap_add_cost(&mut cost);
                    (NULL_HASH, digest)
                } else {
                    if primary.is_none() {
                        return Err(Error::InvalidInput(
                            "ProvableCountProvableSumIndexedTree direct insertion: non-empty \
                             PCPSIT must have primary_root_key = Some(_); partial state is not \
                             permitted",
                        ))
                        .wrap_with_cost(cost);
                    }
                    // (Axes canonical form already validated above.)
                    let child_path_owned = path.derive_owned_with_child(key.to_vec());
                    let child_path = SubtreePath::from(&child_path_owned);
                    cost_return_on_error_no_add!(
                        cost,
                        self.refuse_indexed_claim_while_marked(
                            &child_path,
                            transaction,
                            grove_version
                        )
                    );
                    let primary_merk = cost_return_on_error!(
                        &mut cost,
                        self.open_transactional_merk_at_path(
                            child_path.clone(),
                            transaction,
                            Some(batch),
                            grove_version,
                        )
                    );
                    let (p_hash, p_root_key, p_aggregate) = cost_return_on_error!(
                        &mut cost,
                        primary_merk
                            .root_hash_key_and_aggregate_data()
                            .map_err(Error::MerkError)
                    );
                    if &p_root_key != primary {
                        return Err(Error::InvalidInput(
                            "ProvableCountProvableSumIndexedTree direct insertion: provided \
                             primary_root_key does not match the existing primary Merk's root \
                             key",
                        ))
                        .wrap_with_cost(cost);
                    }
                    // Bind BOTH the claimed count_value and sum_value to the
                    // primary's actual aggregate so forged count/sum cannot be
                    // hash-committed and propagated into ancestor aggregates.
                    if p_aggregate.parent_tree_type() != TreeType::ProvableCountProvableSumTree {
                        return Err(Error::InvalidInput(
                            "ProvableCountProvableSumIndexedTree direct insertion: the existing \
                             primary Merk is not a provable-count-provable-sum tree; the element \
                             variant does not match the stored subtree",
                        ))
                        .wrap_with_cost(cost);
                    }
                    if p_aggregate.as_count_u64() != *count_value {
                        return Err(Error::InvalidInput(
                            "ProvableCountProvableSumIndexedTree direct insertion: provided \
                             count_value does not match the existing primary Merk's aggregate \
                             count",
                        ))
                        .wrap_with_cost(cost);
                    }
                    if p_aggregate.as_sum_i64() != *sum_value {
                        return Err(Error::InvalidInput(
                            "ProvableCountProvableSumIndexedTree direct insertion: provided \
                             sum_value does not match the existing primary Merk's aggregate \
                             sum",
                        ))
                        .wrap_with_cost(cost);
                    }
                    // The axes SCHEMA must match what is already stored.
                    // `axes_digest` is recomputed from the element's own
                    // claimed axes, so adding an axis to a populated PCPSIT
                    // was accepted and produced a consistent-looking element
                    // whose new axis indexes NONE of the existing rows
                    // (`indexed_avg_top_k` then returns an empty set for a
                    // populated tree, and `verify_grovedb` reports nothing
                    // because it re-derives the digest from the same claimed
                    // axes). Dropping an axis likewise orphans a populated
                    // secondary Merk. There is no backfill/reindex API, so
                    // the only safe answer is to refuse the schema change.
                    // Canonical axis-root binding (issue #897) rides the same
                    // stored-element fetch: each claimed per-axis
                    // secondary_root_key must equal the STORED element's —
                    // the per-axis Merks below are opened WITH the incoming
                    // keys, so comparing the returned root key against that
                    // same input is circular (any row node key of an axis
                    // secondary opens successfully as a "root"). See the
                    // PCIT arm above for the full rationale.
                    let stored_underlying = cost_return_on_error!(
                        &mut cost,
                        Element::get_optional(subtree_to_insert_into, key, true, grove_version)
                            .map_err(Error::MerkError)
                    )
                    .map(|existing| existing.into_underlying());
                    match stored_underlying {
                        Some(Element::ProvableCountProvableSumIndexedTree(
                            _,
                            _,
                            _,
                            stored_axes,
                            _,
                        )) => {
                            let stored_tags: Vec<u8> =
                                stored_axes.iter().map(|(t, _)| *t).collect();
                            let incoming_tags: Vec<u8> = axes.iter().map(|(t, _)| *t).collect();
                            if stored_tags != incoming_tags {
                                return Err(Error::InvalidInput(
                                    "ProvableCountProvableSumIndexedTree direct insertion: the \
                                     axes schema does not match the stored element; axes cannot \
                                     be added or removed on an existing indexed tree (no reindex \
                                     path exists)",
                                ))
                                .wrap_with_cost(cost);
                            }
                            if &stored_axes != axes {
                                return Err(Error::InvalidInput(
                                    "ProvableCountProvableSumIndexedTree direct insertion: a \
                                     provided axis secondary_root_key does not match the stored \
                                     element's canonical axis root key",
                                ))
                                .wrap_with_cost(cost);
                            }
                        }
                        // In-place conversion guard: a stored tree of a
                        // DIFFERENT type (e.g. a plain
                        // ProvableCountProvableSumTree, whose subtree is
                        // byte-compatible with a PCPSIT primary) would pass the
                        // aggregate checks above while the axis secondaries
                        // start EMPTY over a populated primary — the same
                        // no-reindex hazard as an axes schema change. Refuse
                        // the conversion.
                        Some(other) if other.is_any_tree() => {
                            return Err(Error::InvalidInput(
                                "ProvableCountProvableSumIndexedTree direct insertion: an \
                                 existing tree of a different type is stored at this key; \
                                 converting it in place would leave the axis secondaries empty \
                                 over a populated primary (no reindex path)",
                            ))
                            .wrap_with_cost(cost);
                        }
                        // No stored element / stored non-tree cannot occur:
                        // `open_transactional_merk_at_path` above only
                        // succeeds when a stored TREE element exists at this
                        // key. Fail closed anyway.
                        _ => {
                            return Err(Error::InvalidInput(
                                "ProvableCountProvableSumIndexedTree direct insertion: a \
                                 non-empty claim requires an existing stored indexed element to \
                                 validate the axis secondary root keys against",
                            ))
                            .wrap_with_cost(cost);
                        }
                    }
                    // For each axis, open + verify and collect its root hash.
                    let mut axis_hashes: Vec<(u8, grovedb_merk::CryptoHash)> =
                        Vec::with_capacity(axes.len());
                    for (tag, sec_root_key) in axes.iter() {
                        let axis = cost_return_on_error_no_add!(
                            cost,
                            grovedb_element::indexed::IndexAxis::try_from_tag(*tag).map_err(|e| {
                                Error::CorruptedData(format!("invalid axis tag in PCPSIT: {e}"))
                            })
                        );
                        let secondary_merk = cost_return_on_error!(
                            &mut cost,
                            self.open_indexed_secondary_at_path(
                                child_path.clone(),
                                axis,
                                sec_root_key.clone(),
                                transaction,
                                Some(batch),
                                grove_version,
                            )
                        );
                        let (s_hash, s_root_key, _) = cost_return_on_error!(
                            &mut cost,
                            secondary_merk
                                .root_hash_key_and_aggregate_data()
                                .map_err(Error::MerkError)
                        );
                        if &s_root_key != sec_root_key {
                            return Err(Error::InvalidInput(
                                "ProvableCountProvableSumIndexedTree direct insertion: provided \
                                 axis secondary_root_key does not match the existing secondary \
                                 Merk's root key",
                            ))
                            .wrap_with_cost(cost);
                        }
                        axis_hashes.push((*tag, s_hash));
                    }
                    let digest =
                        grovedb_merk::tree::axes_digest(&axis_hashes).unwrap_add_cost(&mut cost);
                    (p_hash, digest)
                };
                cost_return_on_error_into!(
                    &mut cost,
                    element.insert_count_indexed_subtree(
                        subtree_to_insert_into,
                        key,
                        primary_root_hash,
                        second_hash,
                        Some(options.as_merk_options()),
                        grove_version,
                    )
                );
            }
            Element::ProvableCountProvableBigSumIndexedTree(
                primary,
                count_value,
                sum_value,
                axes,
                _,
            ) => {
                // Validate the axes TLV is canonical (sorted by tag, no
                // duplicates, 1..=3 entries, known tags) for BOTH the
                // empty and non-empty cases. The `Element` enum is public
                // and `axes_digest` does not validate, so without this an
                // empty PCPSIT with invalid/duplicate/unsorted axes could
                // be persisted (its digest would be computed over the
                // malformed TLV). Reuses the same check the constructors
                // run.
                cost_return_on_error_no_add!(
                    cost,
                    Element::validate_pcpbsit_axes(axes).map_err(|_| Error::InvalidInput(
                        "ProvableCountProvableBigSumIndexedTree direct insertion: axes must be \
                         canonical (1..=3 entries, sorted ascending by tag, no duplicates, \
                         each of the count, avg and big sum axes)"
                    ))
                );
                let axes_all_empty = axes.iter().all(|(_, sk)| sk.is_none());
                let (primary_root_hash, second_hash) = if primary.is_none()
                    && axes_all_empty
                    && *count_value == 0
                    && *sum_value == 0
                {
                    // Every axis slot is NULL_HASH for the empty case.
                    let zero_axes: Vec<(u8, grovedb_merk::CryptoHash)> =
                        axes.iter().map(|(t, _)| (*t, NULL_HASH)).collect();
                    let digest =
                        grovedb_merk::tree::axes_digest(&zero_axes).unwrap_add_cost(&mut cost);
                    (NULL_HASH, digest)
                } else {
                    if primary.is_none() {
                        return Err(Error::InvalidInput(
                            "ProvableCountProvableBigSumIndexedTree direct insertion: a \
                             non-empty tree must have primary_root_key = Some(_); partial state \
                             is not permitted",
                        ))
                        .wrap_with_cost(cost);
                    }
                    // (Axes canonical form already validated above.)
                    let child_path_owned = path.derive_owned_with_child(key.to_vec());
                    let child_path = SubtreePath::from(&child_path_owned);
                    cost_return_on_error_no_add!(
                        cost,
                        self.refuse_indexed_claim_while_marked(
                            &child_path,
                            transaction,
                            grove_version
                        )
                    );
                    let primary_merk = cost_return_on_error!(
                        &mut cost,
                        self.open_transactional_merk_at_path(
                            child_path.clone(),
                            transaction,
                            Some(batch),
                            grove_version,
                        )
                    );
                    let (p_hash, p_root_key, p_aggregate) = cost_return_on_error!(
                        &mut cost,
                        primary_merk
                            .root_hash_key_and_aggregate_data()
                            .map_err(Error::MerkError)
                    );
                    if &p_root_key != primary {
                        return Err(Error::InvalidInput(
                            "ProvableCountProvableBigSumIndexedTree direct insertion: provided \
                             primary_root_key does not match the existing primary Merk's root \
                             key",
                        ))
                        .wrap_with_cost(cost);
                    }
                    // Bind BOTH the claimed count_value and sum_value to the
                    // primary's actual aggregate so forged count/sum cannot be
                    // hash-committed and propagated into ancestor aggregates.
                    if p_aggregate.parent_tree_type() != TreeType::ProvableCountProvableBigSumTree {
                        return Err(Error::InvalidInput(
                            "ProvableCountProvableBigSumIndexedTree direct insertion: the existing \
                             primary Merk is not a provable-count-provable-big-sum tree; the \
                             element variant does not match the stored subtree",
                        ))
                        .wrap_with_cost(cost);
                    }
                    if p_aggregate.as_count_u64() != *count_value {
                        return Err(Error::InvalidInput(
                            "ProvableCountProvableBigSumIndexedTree direct insertion: provided \
                             count_value does not match the existing primary Merk's aggregate \
                             count",
                        ))
                        .wrap_with_cost(cost);
                    }
                    if p_aggregate.as_summed_i128() != *sum_value {
                        return Err(Error::InvalidInput(
                            "ProvableCountProvableBigSumIndexedTree direct insertion: provided \
                             sum_value does not match the existing primary Merk's aggregate \
                             sum",
                        ))
                        .wrap_with_cost(cost);
                    }
                    // The axes SCHEMA must match what is already stored.
                    // `axes_digest` is recomputed from the element's own
                    // claimed axes, so adding an axis to a populated PCPSIT
                    // was accepted and produced a consistent-looking element
                    // whose new axis indexes NONE of the existing rows
                    // (`indexed_avg_top_k` then returns an empty set for a
                    // populated tree, and `verify_grovedb` reports nothing
                    // because it re-derives the digest from the same claimed
                    // axes). Dropping an axis likewise orphans a populated
                    // secondary Merk. There is no backfill/reindex API, so
                    // the only safe answer is to refuse the schema change.
                    // Canonical axis-root binding (issue #897) rides the same
                    // stored-element fetch: each claimed per-axis
                    // secondary_root_key must equal the STORED element's —
                    // the per-axis Merks below are opened WITH the incoming
                    // keys, so comparing the returned root key against that
                    // same input is circular (any row node key of an axis
                    // secondary opens successfully as a "root"). See the
                    // PCIT arm above for the full rationale.
                    let stored_underlying = cost_return_on_error!(
                        &mut cost,
                        Element::get_optional(subtree_to_insert_into, key, true, grove_version)
                            .map_err(Error::MerkError)
                    )
                    .map(|existing| existing.into_underlying());
                    match stored_underlying {
                        Some(Element::ProvableCountProvableBigSumIndexedTree(
                            _,
                            _,
                            _,
                            stored_axes,
                            _,
                        )) => {
                            let stored_tags: Vec<u8> =
                                stored_axes.iter().map(|(t, _)| *t).collect();
                            let incoming_tags: Vec<u8> = axes.iter().map(|(t, _)| *t).collect();
                            if stored_tags != incoming_tags {
                                return Err(Error::InvalidInput(
                                    "ProvableCountProvableBigSumIndexedTree direct insertion: the \
                                     axes schema does not match the stored element; axes cannot \
                                     be added or removed on an existing indexed tree (no reindex \
                                     path exists)",
                                ))
                                .wrap_with_cost(cost);
                            }
                            if &stored_axes != axes {
                                return Err(Error::InvalidInput(
                                    "ProvableCountProvableBigSumIndexedTree direct insertion: a \
                                     provided axis secondary_root_key does not match the stored \
                                     element's canonical axis root key",
                                ))
                                .wrap_with_cost(cost);
                            }
                        }
                        // In-place conversion guard: a stored tree of a
                        // DIFFERENT type (e.g. a plain
                        // ProvableCountProvableBigSumTree, whose subtree is
                        // byte-compatible with a PCPSIT primary) would pass the
                        // aggregate checks above while the axis secondaries
                        // start EMPTY over a populated primary — the same
                        // no-reindex hazard as an axes schema change. Refuse
                        // the conversion.
                        Some(other) if other.is_any_tree() => {
                            return Err(Error::InvalidInput(
                                "ProvableCountProvableBigSumIndexedTree direct insertion: an \
                                 existing tree of a different type is stored at this key; \
                                 converting it in place would leave the axis secondaries empty \
                                 over a populated primary (no reindex path)",
                            ))
                            .wrap_with_cost(cost);
                        }
                        // No stored element / stored non-tree cannot occur:
                        // `open_transactional_merk_at_path` above only
                        // succeeds when a stored TREE element exists at this
                        // key. Fail closed anyway.
                        _ => {
                            return Err(Error::InvalidInput(
                                "ProvableCountProvableBigSumIndexedTree direct insertion: a \
                                 non-empty claim requires an existing stored indexed element to \
                                 validate the axis secondary root keys against",
                            ))
                            .wrap_with_cost(cost);
                        }
                    }
                    // For each axis, open + verify and collect its root hash.
                    let mut axis_hashes: Vec<(u8, grovedb_merk::CryptoHash)> =
                        Vec::with_capacity(axes.len());
                    for (tag, sec_root_key) in axes.iter() {
                        let axis = cost_return_on_error_no_add!(
                            cost,
                            grovedb_element::indexed::IndexAxis::try_from_tag(*tag).map_err(|e| {
                                Error::CorruptedData(format!("invalid axis tag in PCPSIT: {e}"))
                            })
                        );
                        let secondary_merk = cost_return_on_error!(
                            &mut cost,
                            self.open_indexed_secondary_at_path(
                                child_path.clone(),
                                axis,
                                sec_root_key.clone(),
                                transaction,
                                Some(batch),
                                grove_version,
                            )
                        );
                        let (s_hash, s_root_key, _) = cost_return_on_error!(
                            &mut cost,
                            secondary_merk
                                .root_hash_key_and_aggregate_data()
                                .map_err(Error::MerkError)
                        );
                        if &s_root_key != sec_root_key {
                            return Err(Error::InvalidInput(
                                "ProvableCountProvableBigSumIndexedTree direct insertion: provided \
                                 axis secondary_root_key does not match the existing secondary \
                                 Merk's root key",
                            ))
                            .wrap_with_cost(cost);
                        }
                        axis_hashes.push((*tag, s_hash));
                    }
                    let digest =
                        grovedb_merk::tree::axes_digest(&axis_hashes).unwrap_add_cost(&mut cost);
                    (p_hash, digest)
                };
                cost_return_on_error_into!(
                    &mut cost,
                    element.insert_count_indexed_subtree(
                        subtree_to_insert_into,
                        key,
                        primary_root_hash,
                        second_hash,
                        Some(options.as_merk_options()),
                        grove_version,
                    )
                );
            }
            // `underlying()` only unwraps one level; nested wrappers are
            // forbidden by the constructor and (de)serializer, but the public
            // insert path can still receive a hand-built nested wrapper —
            // return a typed error rather than panic.
            Element::NonCounted(_) | Element::NotSummed(_) | Element::NotCountedOrSummed(_) => {
                return Err(Error::InvalidInput(
                    "nested element wrappers are not allowed",
                ))
                .wrap_with_cost(cost);
            }
        }

        Ok(()).wrap_with_cost(cost)
    }
}
