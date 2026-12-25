//! The upper half of the reader for the proof of a path query: the layers
//! of the proof, the limit across them, and what a row of each kind puts
//! into its layer.
//!
//! It follows `GroveDb::prove_subqueries` and `GroveDb::prove_subqueries_v1`
//! of `grovedb/src/operations/proof/generate.rs`, each of which a function
//! here names. Where they open a Merk this opens it as they do and charges
//! what they are charged, and where they have a Merk prove its layer the
//! reader's part for one Merk makes the same operations from the records
//! of the lower half (`grovedb_merk::store::lignin::reader::prove`). What
//! is pure in them is called as it is: the query of a layer, whether a
//! query goes below a key, the state of the limits, and the element that a
//! reference is shown with.
//!
//! A reference is followed by the caller's own function, which reads the
//! grove as it is when the reference is followed and not in the snapshot
//! of the proof, as both functions follow one.
//!
//! A layer with subqueries under a limit of its own is proved a second
//! time where the grove version cuts it short, by the same Merk, which is
//! charged for a node once (`truncate_instance_capped_layer`).
//!
//! A proof of version 1 takes an aggregate over a range. The layer that
//! the aggregate ends in holds the proof of the aggregate in its Merk
//! and no row, and the layers above it are those of a selection of keys.
//! The proof goes into a tree with no node where that layer is the next,
//! and its proof there has no operation. A query for an aggregate is
//! refused before a proof of version 0 is begun.
//!
//! What it leaves to Merk's path, each by a rule: a proof of a query
//! along an axis, by a budget or with an offset; a layer of rows whose
//! Merk has no node, whose answer is Merk's error; an aggregate that the
//! reader's part for one Merk passes on; in a proof of version 0 a layer
//! in a tree that such a proof refuses; and a row that the reader does
//! not show, of the kinds and in the places that the rules for rows say
//! below.

use std::collections::BTreeMap;

use grovedb_costs::{CostResult, OperationCost};
use grovedb_element::ElementType;
use grovedb_merk::{
    element::tree_type::ElementTreeTypeExtensions,
    proofs::{encode_into, Node, Op},
    store::lignin::reader::{prove, prove_aggregate, root_hash, Lower, Over, Paid, Proof, Rule},
    tree::{value_hash, NULL_HASH},
    CryptoHash, TreeFeatureType, TreeType,
};

use super::{
    query::AGGREGATE,
    walk::{Halt, Near, OpenFor, OpenMerk, Walk, Walked, FAILED, VERSION},
};
use crate::{
    operations::proof::{
        util::hex_to_ascii, GroveDBProof, GroveDBProofV0, GroveDBProofV1, LayerProof,
        MerkOnlyLayerProof, ProofBytes, ProveOptions, V1LimitState, MAX_PROOF_CHILDREN,
        MAX_PROOF_DEPTH,
    },
    query::{
        validated::ValidatedPathQuery, AggregateKind, HasSubquery, PathQueryShape,
        SinglePathSubquery,
    },
    reference_path::path_from_reference_path_type,
    Element, Error, GroveDb, PathQuery,
};

/// A proof of a query that is neither a selection of keys nor an
/// aggregate over a range: a read along an axis or by a budget, a count
/// with an offset, or a query with an offset of its own.
pub(super) const NO_SELECTION: Rule =
    Rule("a proof of a query along an axis, by a budget or with an offset");
/// A layer of rows in a proof whose Merk has no node.
pub(super) const NO_NODE: Rule = Rule("a layer of a proof in a Merk with no node");
/// A row that the reader does not show for its backward references. In
/// a proof of version 0: an item that takes them, wherever it lies in its
/// layer, and a reference both ways within the limit. In a proof of
/// version 1: a reference both ways, wherever it lies in its layer.
pub(super) const BACKWARD: Rule = Rule("an element with backward references in a proof");
/// A row within the limit that is a tree which keeps flat records: in a
/// proof of version 0 where the query goes below it, in a proof of
/// version 1 wherever the query goes.
pub(super) const FLAT_ROW: Rule = Rule("a tree that keeps flat records in a proof");
/// A row within the limit that is an indexed tree: in a proof of version
/// 0 where the query goes below it, in a proof of version 1 where its
/// primary Merk has a node.
pub(super) const INDEXED_ROW: Rule = Rule("an indexed tree in a proof");
/// A layer of a proof of version 0 in a tree that such a proof refuses.
pub(super) const REFUSED_BY_VERSION_0: Rule = Rule("a tree that a proof of version 0 refuses");
/// How a reference is followed to the element it leads to: by its
/// absolute path, as the function that makes the proof follows it.
pub(crate) type Follow<'f> = &'f dyn Fn(&[Vec<u8>]) -> CostResult<Element, Error>;

/// What a proof is made with, down all its layers.
pub(super) struct Proving<'p> {
    pub(super) path_query: &'p PathQuery,
    pub(super) prove_options: &'p ProveOptions,
    pub(super) follow: Follow<'p>,
}

fn shown(path: &[&[u8]]) -> String {
    let segments = path.iter().map(|segment| hex_to_ascii(segment));
    segments.collect::<Vec<_>>().join("/")
}

/// A node of a layer that the query found, as its operation shows it.
struct Row {
    key: Vec<u8>,
    value: Vec<u8>,
    /// The value hash that the operation holds, which the operation of a
    /// tree and of a reference does.
    value_hash: Option<CryptoHash>,
    /// The feature that the operation holds, which that of a tree and of
    /// a reference does in a tree whose hashes hold an aggregate.
    feature: Option<TreeFeatureType>,
}

/// The row of an operation that shows a node the query found, in a
/// proof of version 1. One of version 0 shows none in three of these
/// ways, whose trees it refuses ([`refused_by_version_0`]).
fn found_node(op: &Op) -> Option<Row> {
    let (Op::Push(node) | Op::PushInverted(node)) = op else {
        return None;
    };
    let (key, value, value_hash, feature) = match node {
        Node::KV(key, value)
        | Node::KVCount(key, value, _)
        | Node::KVSum(key, value, _)
        | Node::KVBigSum(key, value, _)
        | Node::KVCountSum(key, value, ..)
        | Node::KVCountBigSum(key, value, ..) => (key, value, None, None),
        Node::KVValueHash(key, value, hash) => (key, value, Some(*hash), None),
        Node::KVValueHashFeatureType(key, value, hash, feature) => {
            (key, value, Some(*hash), Some(*feature))
        }
        _ => return None,
    };
    Some(Row {
        key: key.clone(),
        value: value.clone(),
        value_hash,
        feature,
    })
}

/// Whether `ops` are of a tree that a proof of version 0 refuses: one
/// whose hashes hold a count with a sum, or a big sum. The proof of such
/// a Merk shows its root with that aggregate, and every proof of a Merk
/// shows the root.
fn refused_by_version_0(ops: &[Op]) -> bool {
    let wide = |feature: &TreeFeatureType| {
        matches!(
            feature,
            TreeFeatureType::ProvableCountedAndProvableSummedMerkNode(..)
                | TreeFeatureType::ProvableCountedAndProvableBigSummedMerkNode(..)
                | TreeFeatureType::ProvableBigSummedMerkNode(_)
        )
    };
    ops.iter().any(|op| match op {
        Op::Push(node) | Op::PushInverted(node) => match node {
            Node::KVCountSum(..)
            | Node::KVHashCountSum(..)
            | Node::KVDigestCountSum(..)
            | Node::KVCountBigSum(..)
            | Node::KVHashCountBigSum(..)
            | Node::KVDigestCountBigSum(..)
            | Node::KVBigSum(..)
            | Node::KVHashBigSum(..)
            | Node::KVDigestBigSum(..) => true,
            Node::KVValueHashFeatureType(.., feature) => wide(feature),
            _ => false,
        },
        Op::Parent | Op::Child | Op::ParentInverted | Op::ChildInverted => false,
    })
}

/// The node that shows a reference with the element it leads to
/// (`dereferenced_reference_node`), by the feature that the reference's
/// own operation held. A proof of version 0 knows a count and a sum.
fn reference_node(
    version_0: bool,
    key: Vec<u8>,
    referenced: Vec<u8>,
    reference_hash: CryptoHash,
    feature: Option<TreeFeatureType>,
) -> Node {
    use TreeFeatureType::{
        ProvableBigSummedMerkNode, ProvableCountedAndProvableBigSummedMerkNode,
        ProvableCountedAndProvableSummedMerkNode, ProvableCountedMerkNode,
        ProvableCountedSummedMerkNode, ProvableSummedMerkNode,
    };
    match (feature, version_0) {
        (Some(ProvableCountedAndProvableSummedMerkNode(count, sum)), false) => {
            Node::KVRefValueHashCountSum(key, referenced, reference_hash, count, sum)
        }
        (Some(ProvableCountedAndProvableBigSummedMerkNode(count, sum)), false) => {
            Node::KVRefValueHashCountBigSum(key, referenced, reference_hash, count, sum)
        }
        (Some(ProvableBigSummedMerkNode(sum)), false) => {
            Node::KVRefValueHashBigSum(key, referenced, reference_hash, sum)
        }
        (Some(ProvableSummedMerkNode(sum)), _) => {
            Node::KVRefValueHashSum(key, referenced, reference_hash, sum)
        }
        (Some(ProvableCountedMerkNode(count)), _)
        | (Some(ProvableCountedSummedMerkNode(count, _)), false) => {
            Node::KVRefValueHashCount(key, referenced, reference_hash, count)
        }
        _ => Node::KVRefValueHash(key, referenced, reference_hash),
    }
}

fn replace(op: &mut Op, with: Node) {
    match op {
        Op::Push(node) | Op::PushInverted(node) => *node = with,
        Op::Parent | Op::Child | Op::ParentInverted | Op::ChildInverted => {}
    }
}

fn is_aggregate(query: &SinglePathSubquery<'_>) -> bool {
    query.items.iter().any(|item| {
        item.is_aggregate_count_on_range()
            || item.is_aggregate_sum_on_range()
            || item.is_aggregate_count_and_sum_on_range()
    })
}

/// Whether a proof of version 1 goes into `element`, a tree with no
/// node, where the layer below it is the one that an aggregate of `kind`
/// ends in: a tree of a type that bears the aggregate.
const fn bears_with_no_node(kind: AggregateKind, element: &Element) -> bool {
    match kind {
        AggregateKind::Count => matches!(
            element,
            Element::ProvableCountTree(None, ..)
                | Element::ProvableCountSumTree(None, ..)
                | Element::ProvableCountProvableSumTree(None, ..)
                | Element::ProvableCountProvableBigSumTree(None, ..)
        ),
        AggregateKind::Sum => matches!(
            element,
            Element::ProvableSumTree(None, ..)
                | Element::ProvableBigSumTree(None, ..)
                | Element::ProvableCountProvableSumTree(None, ..)
                | Element::ProvableCountProvableBigSumTree(None, ..)
        ),
        AggregateKind::CountAndSum => matches!(
            element,
            Element::ProvableCountProvableSumTree(None, ..)
                | Element::ProvableCountProvableBigSumTree(None, ..)
        ),
    }
}

/// What a row that is a tree is, for a proof.
enum TreeRow {
    /// A tree that keeps its data in a Merk, with whether the Merk has a
    /// node.
    Merk { has_node: bool },
    /// A tree that keeps flat records.
    Flat,
    /// An indexed tree.
    Indexed,
}

/// What `element`, an element with no wrapper, is as a row of a proof:
/// `None` for an element that is no tree.
fn tree_row(element: &Element) -> Option<TreeRow> {
    Some(match element {
        Element::Tree(root, ..)
        | Element::SumTree(root, ..)
        | Element::BigSumTree(root, ..)
        | Element::CountTree(root, ..)
        | Element::CountSumTree(root, ..)
        | Element::CountBigSumTree(root, ..)
        | Element::ProvableCountTree(root, ..)
        | Element::ProvableCountSumTree(root, ..)
        | Element::ProvableSumTree(root, ..)
        | Element::ProvableBigSumTree(root, ..)
        | Element::ProvableCountProvableSumTree(root, ..)
        | Element::ProvableCountProvableBigSumTree(root, ..) => TreeRow::Merk {
            has_node: root.is_some(),
        },
        Element::CommitmentTree(..)
        | Element::MmrTree(..)
        | Element::BulkAppendTree(..)
        | Element::DenseAppendOnlyFixedSizeTree(..)
        | Element::PrivateDocumentStore(..) => TreeRow::Flat,
        Element::ProvableCountIndexedTree(..)
        | Element::ProvableSumIndexedTree(..)
        | Element::ProvableBigSumIndexedTree(..)
        | Element::ProvableCountProvableSumIndexedTree(..)
        | Element::ProvableCountProvableBigSumIndexedTree(..) => TreeRow::Indexed,
        Element::Item(..)
        | Element::SumItem(..)
        | Element::ItemWithSumItem(..)
        | Element::Reference(..)
        | Element::ReferenceWithSumItem(..)
        | Element::BidirectionalReference(..)
        | Element::ItemWithBackwardsReferences(..)
        | Element::SumItemWithBackwardsReferences(..)
        | Element::ItemWithSumItemWithBackwardsReferences(..)
        | Element::NonCounted(_)
        | Element::NotSummed(_)
        | Element::NotCountedOrSummed(_) => return None,
    })
}

impl<'v, L: Lower> Walk<'v, L> {
    /// Passes a proof on that a function of another version than the
    /// reader says would make.
    fn proof_is_said(&self) -> Walked<u16> {
        self.point_read_is_said()?;
        let proof = &self.grove_version.grovedb_versions.operations.proof;
        match proof.prove_query_non_serialized {
            version @ (0 | 1) => Ok(version),
            _ => Err(Halt::Passed(VERSION)),
        }
    }

    /// The proof of `path_query`, as `GroveDb::prove_query_non_serialized_v0`
    /// or `_v1` makes it once the query is validated and its limit is
    /// known to be none or more than nothing.
    pub(super) fn proof(
        &mut self,
        proving: &Proving<'_>,
        cost: &mut OperationCost,
    ) -> Walked<GroveDBProof> {
        let path_query = proving.path_query;
        match self.proof_is_said()? {
            0 => {
                let mut limit = path_query.query.limit;
                let root_layer = self.layer_v0(proving, &[], None, &mut limit, 0, cost)?;
                Ok(GroveDBProof::V0(GroveDBProofV0 {
                    root_layer,
                    prove_options: *proving.prove_options,
                }))
            }
            _ => {
                // The caller validated the query, so this says its shape.
                let validated = ValidatedPathQuery::for_proof(path_query, self.grove_version);
                let validated = validated.map_err(|_| Halt::Passed(FAILED))?;
                let said = matches!(
                    validated.shape(),
                    PathQueryShape::KeySelection
                        | PathQueryShape::AggregateLeaf { .. }
                        | PathQueryShape::AggregateCarrier { .. }
                );
                if !said || validated.has_local_offsets() {
                    return Err(Halt::Passed(NO_SELECTION));
                }
                let mut limits = V1LimitState::new(path_query.query.limit);
                let root_layer =
                    self.layer_v1(proving, &validated, &[], None, &mut limits, None, 0, cost)?;
                Ok(GroveDBProof::V1(GroveDBProofV1 { root_layer }))
            }
        }
    }

    /// The node that a reference is shown by in its layer: the element it
    /// leads to, under the hash of the reference's own value. A proof of
    /// version 1 shows the element as the value hash that the node holds
    /// was made with (`rewrite_reference_row_v1`).
    fn reference_row(
        &mut self,
        proving: &Proving<'_>,
        path: &[&[u8]],
        row: Row,
        reference_path: crate::reference_path::ReferencePathType,
        version_0: bool,
        cost: &mut OperationCost,
    ) -> Walked<Node> {
        let absolute = path_from_reference_path_type(reference_path, path, Some(&row.key));
        let absolute = absolute.map_err(|error| Halt::Failed(error.into()))?;
        let referenced = (proving.follow)(&absolute).unwrap_add_cost(cost)?;
        let (referenced, reference_hash) = match version_0 {
            // A proof of version 0 hashes the reference after the
            // element is serialized.
            true => (referenced, None),
            false => {
                let reference_hash = value_hash(&row.value).unwrap_add_cost(cost);
                let committed = row.value_hash.ok_or_else(|| {
                    Halt::Failed(Error::CorruptedData(
                        "reference proof node is missing its committed value hash".to_string(),
                    ))
                })?;
                let as_committed = GroveDb::reference_terminal_as_committed(
                    referenced,
                    &reference_hash,
                    &committed,
                    self.grove_version,
                );
                (as_committed.unwrap_add_cost(cost)?, Some(reference_hash))
            }
        };
        // `Element::stripped_of_backward_references`, on the element itself.
        let mut referenced = referenced;
        if let Some(backward) = referenced.backward_references_mut() {
            backward.clear();
        }
        let serialized = referenced.serialize(self.grove_version);
        let serialized = serialized.map_err(|_| {
            Halt::Failed(Error::CorruptedData(String::from(
                "unable to serialize element",
            )))
        })?;
        let reference_hash = match reference_hash {
            Some(hash) => hash,
            None => value_hash(&row.value).unwrap_add_cost(cost),
        };
        Ok(reference_node(
            version_0,
            row.key,
            serialized,
            reference_hash,
            row.feature,
        ))
    }

    /// The proof of the aggregate `over` the keys of `range` in the Merk
    /// `at`, as the layer that the aggregate ends in holds it in a proof
    /// of version 1.
    fn aggregate_proof(
        &mut self,
        at: &OpenMerk<L>,
        range: &grovedb_merk::proofs::query::QueryItem,
        over: Over,
        cost: &mut OperationCost,
    ) -> Walked<Vec<u8>> {
        let root = at.root.as_ref();
        let ops = prove_aggregate(
            &mut self.lower,
            &at.merk,
            root,
            range,
            over,
            at.tree_type,
            cost,
        )?;
        let mut merk_proof = Vec::with_capacity(128);
        encode_into(ops.iter(), &mut merk_proof);
        Ok(merk_proof)
    }

    /// The proof of the layer's own Merk, the Merk at `path`: the open of
    /// the Merk and `generate_merk_proof`. It answers the Merk as it was
    /// opened, and the proof.
    fn merk_layer(
        &mut self,
        path: &[&[u8]],
        near: Option<&Near<L>>,
        query: &SinglePathSubquery<'_>,
        limit: Option<u16>,
        paid: Option<&mut Paid>,
        cost: &mut OperationCost,
    ) -> Walked<(OpenMerk<L>, Proof)> {
        let at = self.open_for(path, OpenFor::AtPath, near, cost)?;
        if is_aggregate(query) {
            return Err(Halt::Passed(AGGREGATE));
        }
        // A Merk with no node makes no proof, and the error is Merk's.
        let Some(root) = &at.root else {
            return Err(Halt::Passed(NO_NODE));
        };
        let proof = prove(
            &mut self.lower,
            &at.merk,
            root,
            &query.items,
            limit,
            query.left_to_right,
            paid,
            self.grove_version,
            cost,
        )?;
        Ok((at, proof))
    }

    /// `truncate_instance_capped_layer`: what is left of a layer with
    /// subqueries under a limit of its own once the layers below it took
    /// of that limit. From its version 1 the layer is proved again, with as
    /// many results as it had rows before the limit was spent, and the
    /// rows that the layer's walk rewrote are put into the shorter proof.
    #[allow(clippy::too_many_arguments)]
    fn capped_layer(
        &mut self,
        at: &OpenMerk<L>,
        query: &SinglePathSubquery<'_>,
        proof: Proof,
        first_op_past_the_limit: Option<usize>,
        paid: &mut Paid,
        cost: &mut OperationCost,
    ) -> Walked<Proof> {
        let versions = &self.grove_version.grovedb_versions.operations.proof;
        match versions.instance_cap_layer_truncation {
            0 => return Ok(proof),
            1 => {}
            _ => return Err(Halt::Passed(VERSION)),
        }
        // The limit outlasted the layer, or the limit of the whole query
        // ended the walk first.
        let Some(first_op_past_the_limit) = first_op_past_the_limit else {
            return Ok(proof);
        };
        let node_of = |op: &Op| match op {
            Op::Push(node) | Op::PushInverted(node) => Some(node.clone()),
            Op::Parent | Op::Child | Op::ParentInverted | Op::ChildInverted => None,
        };
        let within: Vec<Node> = (proof.ops[..first_op_past_the_limit].iter())
            .filter_map(node_of)
            .filter(|node| node.key_and_value().is_some())
            .collect();
        let shows_a_key_past_the_limit = (proof.ops[first_op_past_the_limit..].iter())
            .filter_map(node_of)
            .any(|node| node.key().is_some());
        if !shows_a_key_past_the_limit {
            return Ok(proof);
        }
        // A limit of Merk is a number above nothing that sixteen bits
        // hold: a layer with more rows than that stays whole.
        let walk_limit = match u16::try_from(within.len()) {
            Ok(walk_limit) if walk_limit > 0 => walk_limit,
            _ => return Ok(proof),
        };
        let Some(root) = &at.root else {
            return Err(Halt::Passed(NO_NODE));
        };
        let mut shorter = prove(
            &mut self.lower,
            &at.merk,
            root,
            &query.items,
            Some(walk_limit),
            query.left_to_right,
            Some(paid),
            self.grove_version,
            cost,
        )?;
        let mut within = within.into_iter();
        for op in &mut shorter.ops {
            let (Op::Push(node) | Op::PushInverted(node)) = op else {
                continue;
            };
            if node.key_and_value().is_none() {
                continue;
            }
            match within.next() {
                Some(row) if row.key() == node.key() => *node = row,
                _ => {
                    return Err(Halt::Failed(Error::CorruptedCodeExecution(
                        "a truncated layer proof reveals a row the layer walk did not process",
                    )));
                }
            }
        }
        if within.next().is_some() {
            return Err(Halt::Failed(Error::CorruptedCodeExecution(
                "a truncated layer proof hides a row the layer walk processed",
            )));
        }
        Ok(shorter)
    }

    /// `GroveDb::prove_subqueries`: the layer at `path` of a proof of
    /// version 0.
    fn layer_v0(
        &mut self,
        proving: &Proving<'_>,
        path: &[&[u8]],
        near: Option<&Near<L>>,
        overall_limit: &mut Option<u16>,
        depth: usize,
        cost: &mut OperationCost,
    ) -> Walked<MerkOnlyLayerProof> {
        if depth > MAX_PROOF_DEPTH {
            return Err(Halt::Failed(Error::InvalidInput(
                "proof generation exceeded maximum depth limit",
            )));
        }
        let path_query = proving.path_query;
        let query = path_query
            .query_items_at_path(path, self.grove_version)
            .and_then(|query| {
                query.ok_or(Error::CorruptedPath(format!(
                    "prove subqueries: path {} should be part of path_query {}",
                    shown(path),
                    path_query
                )))
            })?;
        let limit = match path.len() < path_query.path.len() {
            // A layer above the query's own asks for one key.
            true => None,
            false => *overall_limit,
        };
        let (at, mut proof) = self.merk_layer(path, near, &query, limit, None, cost)?;
        let here = Near {
            merk: at.merk,
            depth: path.len(),
        };

        let mut lower_layers = BTreeMap::new();
        let (mut has_a_result, mut done) = (false, false);
        if refused_by_version_0(&proof.ops) {
            return Err(Halt::Passed(REFUSED_BY_VERSION_0));
        }
        for op in &mut proof.ops {
            done |= *overall_limit == Some(0);
            let Some(row) = found_node(op) else {
                continue;
            };
            // The format of version 0 carries no element with backward
            // references, at any place of a layer.
            let element_type = ElementType::from_serialized_value(&row.value);
            if element_type.is_ok_and(|kind| kind.is_backward_references_item()) {
                return Err(Halt::Passed(BACKWARD));
            }
            if done {
                continue;
            }
            let element = Element::deserialize(&row.value, self.grove_version);
            let element = element.map_err(|_| Halt::Passed(FAILED))?;
            let element = element.into_underlying();
            let goes_below = query.has_subquery_or_matching_in_path_on_key(&row.key);
            match (tree_row(&element), element) {
                (
                    None,
                    Element::Reference(reference_path, ..)
                    | Element::ReferenceWithSumItem(reference_path, ..),
                ) => {
                    let shown = self.reference_row(proving, path, row, reference_path, true, cost);
                    replace(op, shown?);
                    if let Some(limit) = overall_limit.as_mut() {
                        *limit -= 1;
                    }
                    has_a_result = true;
                }
                (None, Element::Item(..) | Element::SumItem(..) | Element::ItemWithSumItem(..)) => {
                    if let Some(limit) = overall_limit.as_mut() {
                        *limit -= 1;
                    }
                    has_a_result = true;
                }
                (
                    None,
                    Element::BidirectionalReference(..)
                    | Element::ItemWithBackwardsReferences(..)
                    | Element::SumItemWithBackwardsReferences(..)
                    | Element::ItemWithSumItemWithBackwardsReferences(..),
                ) => return Err(Halt::Passed(BACKWARD)),
                (Some(TreeRow::Indexed), _) if goes_below => {
                    return Err(Halt::Passed(INDEXED_ROW));
                }
                (Some(TreeRow::Flat), _) if goes_below => return Err(Halt::Passed(FLAT_ROW)),
                (Some(TreeRow::Merk { has_node: true }), _) if goes_below => {
                    let mut lower_path = path.to_vec();
                    lower_path.push(&row.key);
                    let previous_limit = *overall_limit;
                    let layer = self.layer_v0(
                        proving,
                        &lower_path,
                        Some(&here),
                        overall_limit,
                        depth + 1,
                        cost,
                    )?;
                    // A layer below that took of the limit has a result.
                    if previous_limit != *overall_limit {
                        has_a_result = true;
                    }
                    lower_layers.insert(row.key, layer);
                }
                // A tree that the query does not go below, and one with
                // no node, is a result as it is.
                (Some(_), _) => {
                    if let Some(limit) = overall_limit.as_mut() {
                        *limit -= 1;
                    }
                    has_a_result = true;
                }
                // The wrappers were taken off.
                (
                    None,
                    Element::NonCounted(_) | Element::NotSummed(_) | Element::NotCountedOrSummed(_),
                ) => return Err(Halt::Passed(FAILED)),
                (None, _) => return Err(Halt::Passed(FAILED)),
            }
        }
        if !has_a_result
            && !done
            && proving
                .prove_options
                .decrease_limit_on_empty_sub_query_result
            && let Some(limit) = overall_limit.as_mut()
        {
            *limit -= 1;
        }
        let mut merk_proof = Vec::with_capacity(1024);
        encode_into(proof.ops.iter(), &mut merk_proof);
        Ok(MerkOnlyLayerProof {
            merk_proof,
            lower_layers,
        })
    }

    /// `GroveDb::prove_subqueries_v1`: the layer at `path` of a proof of
    /// version 1, for a query that selects keys or asks for an aggregate
    /// over a range.
    #[allow(clippy::too_many_arguments)]
    fn layer_v1(
        &mut self,
        proving: &Proving<'_>,
        validated: &ValidatedPathQuery<'_>,
        path: &[&[u8]],
        near: Option<&Near<L>>,
        limits: &mut V1LimitState,
        inherited_instance: Option<u16>,
        depth: usize,
        cost: &mut OperationCost,
    ) -> Walked<LayerProof> {
        if depth > MAX_PROOF_DEPTH {
            return Err(Halt::Failed(Error::InvalidInput(
                "proof generation exceeded maximum depth limit",
            )));
        }
        let path_query = proving.path_query;
        let query = path_query
            .query_items_at_path(path, self.grove_version)
            .and_then(|query| {
                query.ok_or_else(|| {
                    Error::CorruptedPath(format!(
                        "prove subqueries v1: path {} should be part of path_query {}",
                        shown(path),
                        path_query
                    ))
                })
            })?;
        if let Some((kind, range)) = validated.aggregate_at_depth(path.len()) {
            // The layer that the aggregate ends in. A tree with a sum
            // of 128 bits proves it by the function for such a sum.
            let at = self.open_for(path, OpenFor::AtPath, near, cost)?;
            let over = match (kind, at.tree_type) {
                (AggregateKind::Count, _) => Over::Count,
                (
                    AggregateKind::Sum,
                    TreeType::ProvableCountProvableBigSumTree | TreeType::ProvableBigSumTree,
                ) => Over::BigSum,
                (AggregateKind::Sum, _) => Over::Sum,
                (AggregateKind::CountAndSum, TreeType::ProvableCountProvableBigSumTree) => {
                    Over::CountAndBigSum
                }
                (AggregateKind::CountAndSum, _) => Over::CountAndSum,
            };
            let merk_proof = self.aggregate_proof(&at, range, over, cost)?;
            return Ok(LayerProof {
                merk_proof: ProofBytes::Merk(merk_proof),
                lower_layers: BTreeMap::new(),
            });
        }
        // The aggregate that the layer below this one ends in, where it
        // does: a tree of this layer that bears it is gone into with no
        // node too.
        let aggregate_below = validated.aggregate_at_depth(path.len() + 1);
        let aggregate_below = aggregate_below.map(|(kind, _)| kind);
        // The limit of this layer's own: new for its subtree, and under
        // every limit of a layer above.
        let mut frame_instance = V1LimitState::min_caps(inherited_instance, query.instance_limit);
        let terminal = matches!(query.has_subquery, HasSubquery::NoSubquery);
        let limit = match (path.len() < path_query.path.len(), terminal) {
            (true, _) => None,
            (false, true) => limits.effective_layer_limit(frame_instance),
            (false, false) => limits.global,
        };
        // Whether the layer has subqueries under a limit of its own: said
        // before the walk, which takes of the limit.
        let capped = frame_instance.is_some() && !terminal;
        let mut paid = Paid::default();
        let paid_for = capped.then_some(&mut paid);
        let (at, mut proof) = self.merk_layer(path, near, &query, limit, paid_for, cost)?;
        let here = Near {
            merk: at.merk.clone(),
            depth: path.len(),
        };
        // The first operation that the walk comes to with the layer's own
        // limit spent.
        let mut first_op_past_the_limit = None;

        let mut lower_layers = BTreeMap::new();
        let (mut has_a_result, mut done) = (false, false);
        for (index, op) in proof.ops.iter_mut().enumerate() {
            done |= limits.is_exhausted(frame_instance);
            if frame_instance == Some(0) && first_op_past_the_limit.is_none() {
                first_op_past_the_limit = Some(index);
            }
            let Some(row) = found_node(op) else {
                continue;
            };
            let element_type = ElementType::from_serialized_value(&row.value);
            let two_way =
                element_type.is_ok_and(|kind| kind.base() == ElementType::BidirectionalReference);
            if two_way {
                // Such a row is shown otherwise, past the limit too.
                return Err(Halt::Passed(BACKWARD));
            }
            if done {
                continue;
            }
            let element = Element::deserialize(&row.value, self.grove_version);
            let element = element.map_err(|_| Halt::Passed(FAILED))?;
            let element = element.into_underlying();
            let kind = tree_row(&element);
            let descends = match kind {
                Some(_) => GroveDb::query_descends_on_key(
                    path_query,
                    &query,
                    path,
                    &row.key,
                    self.grove_version,
                )?,
                None => false,
            };
            let into_no_node =
                descends && aggregate_below.is_some_and(|kind| bears_with_no_node(kind, &element));
            match (kind, element) {
                (Some(TreeRow::Merk { has_node }), _) if descends && (has_node || into_no_node) => {
                    let mut lower_path = path.to_vec();
                    lower_path.push(&row.key);
                    let rows_before = limits.consumed_rows;
                    let total_before = limits.consumed_total;
                    let layer = self.layer_v1(
                        proving,
                        validated,
                        &lower_path,
                        Some(&here),
                        limits,
                        frame_instance,
                        depth + 1,
                        cost,
                    )?;
                    V1LimitState::settle_instance_after_descent(
                        &mut frame_instance,
                        rows_before,
                        limits.consumed_rows,
                    );
                    if total_before != limits.consumed_total {
                        has_a_result = true;
                    }
                    lower_layers.insert(row.key, layer);
                }
                (
                    None,
                    Element::Reference(reference_path, ..)
                    | Element::ReferenceWithSumItem(reference_path, ..),
                ) => {
                    let shown = self.reference_row(proving, path, row, reference_path, false, cost);
                    replace(op, shown?);
                    limits.charge_row_with_instance(&mut frame_instance);
                    has_a_result = true;
                }
                (
                    None,
                    Element::Item(..)
                    | Element::SumItem(..)
                    | Element::ItemWithSumItem(..)
                    | Element::ItemWithBackwardsReferences(..)
                    | Element::SumItemWithBackwardsReferences(..)
                    | Element::ItemWithSumItemWithBackwardsReferences(..),
                ) => {
                    limits.charge_row_with_instance(&mut frame_instance);
                    has_a_result = true;
                }
                (None, Element::BidirectionalReference(..)) => {
                    return Err(Halt::Passed(BACKWARD));
                }
                (Some(TreeRow::Flat), _) => return Err(Halt::Passed(FLAT_ROW)),
                (Some(TreeRow::Indexed), Element::ProvableCountIndexedTree(None, ..))
                | (Some(TreeRow::Indexed), Element::ProvableSumIndexedTree(None, ..))
                | (Some(TreeRow::Indexed), Element::ProvableBigSumIndexedTree(None, ..))
                | (
                    Some(TreeRow::Indexed),
                    Element::ProvableCountProvableSumIndexedTree(None, ..),
                )
                | (
                    Some(TreeRow::Indexed),
                    Element::ProvableCountProvableBigSumIndexedTree(None, ..),
                )
                | (Some(TreeRow::Merk { has_node: false }), _) => {
                    match descends {
                        // A tree with no node that the query goes below
                        // is a layer with nothing in it, and no row.
                        true => limits.charge_empty_layer(),
                        false => limits.charge_row_with_instance(&mut frame_instance),
                    }
                    has_a_result = true;
                }
                (Some(TreeRow::Indexed), _) => return Err(Halt::Passed(INDEXED_ROW)),
                // A tree with nodes that the query does not go below is
                // shown with the root hash of its Merk, which the value
                // hash of its node was made with.
                (Some(TreeRow::Merk { has_node: true }), tree) => {
                    let Some(value_hash) = row.value_hash else {
                        return Err(Halt::Passed(FAILED));
                    };
                    let Some(tree_type) = tree.tree_type() else {
                        return Err(Halt::Passed(FAILED));
                    };
                    let child_root_hash = {
                        let mut child_path = path.to_vec();
                        child_path.push(&row.key);
                        let child =
                            self.open_for(&child_path, OpenFor::AtPath, Some(&here), cost)?;
                        match &child.root {
                            Some(root) => {
                                root_hash(&mut self.lower, &child.merk, root, tree_type, cost)?
                            }
                            None => NULL_HASH,
                        }
                    };
                    let feature = row.feature.unwrap_or(TreeFeatureType::BasicMerkNode);
                    let shown = Node::KVValueHashFeatureTypeWithChildHash(
                        row.key,
                        row.value,
                        value_hash,
                        feature,
                        child_root_hash,
                    );
                    replace(op, shown);
                    limits.charge_row_with_instance(&mut frame_instance);
                    has_a_result = true;
                }
                // The wrappers were taken off.
                (
                    None,
                    Element::NonCounted(_) | Element::NotSummed(_) | Element::NotCountedOrSummed(_),
                ) => return Err(Halt::Passed(FAILED)),
                (None, _) => return Err(Halt::Passed(FAILED)),
            }
        }
        if !has_a_result
            && !done
            && proving
                .prove_options
                .decrease_limit_on_empty_sub_query_result
        {
            limits.charge_empty_layer();
        }
        if capped {
            let whole = proof;
            proof =
                self.capped_layer(&at, &query, whole, first_op_past_the_limit, &mut paid, cost)?;
        }
        let mut merk_proof = Vec::with_capacity(1024);
        encode_into(proof.ops.iter(), &mut merk_proof);
        if lower_layers.len() > MAX_PROOF_CHILDREN {
            return Err(Halt::Failed(Error::InvalidInput(
                "proof generation exceeded maximum child layer limit",
            )));
        }
        Ok(LayerProof {
            merk_proof: ProofBytes::Merk(merk_proof),
            lower_layers,
        })
    }
}
