//! The proof of a list of query items in one Merk, made from the records
//! of a lower half: the upper half's part for one Merk.
//!
//! `RefWalker::create_proof` (`merk/src/proofs/query/mod.rs`) walks the
//! nodes of a Merk, each fetched through the Merk's handle as a node, and
//! makes the proof's operations. [`prove`] makes the same operations in
//! the same order and charges what that walk is charged. It follows
//! `create_proof_internal` and `create_child_proof` step by step, reads
//! each node the walk goes to as a record, and asks the lower half for a
//! hash where an operation holds one.
//!
//! What is pure in the walk is called as it is: how the items of the
//! query are split at a key (`ProofItems::process_key`), the state of the
//! limit (`ProofStatus`), and the kind of operation that shows an element
//! (`ElementType::proof_node_type`).
//!
//! A node of a tree whose hashes hold an aggregate is shown with the
//! aggregate of the node, its own with those of its children, which
//! Merk's own function makes of the node's feature and of the aggregates
//! that its links hold.
//!
//! What it leaves to Merk's path, by a rule: a node that the view no
//! longer holds when the walk comes to it.

use grovedb_costs::OperationCost;
use grovedb_element::{Element, ElementType, ProofNodeType};
use grovedb_query::{ProofItems, ProofParams, ProofStatus, QueryItem};
use grovedb_version::{error::GroveVersionError, version::GroveVersion};

use super::{
    super::MODEL,
    seam::{Answer, HashOf, Lower, Record, Rule, Stop},
    too_deep, DEEPEST,
};
use crate::{
    proofs::{Node, Op},
    tree::{AggregateData, TreeNode},
    CryptoHash, Error, Link, TreeFeatureType, TreeType,
};

/// A node that the view holds no longer when a proof's walk comes to it.
pub const GONE: Rule = Rule("a node that is gone when a proof comes to it");

/// What [`prove`] made.
#[derive(Debug)]
pub struct Proof {
    /// The operations of the proof, in its order. A node that the query
    /// found is shown with its key and its value.
    pub ops: Vec<Op>,
    /// What is left of the limit.
    pub limit: Option<u16>,
}

/// Which keys of a child's side the walk found no node for: below every
/// key of the side, and above every key (`ProofAbsenceLimit`).
type Absence = (bool, bool);

/// The version of a Merk's proof that the grove version makes
/// (`merk_proof_version`).
fn proof_version(grove_version: &GroveVersion) -> Result<u16, Error> {
    let version = &grove_version.grovedb_versions.operations.proof;
    match version.prove_query_non_serialized {
        version @ (0 | 1) => Ok(version),
        version => Err(Error::VersionError(
            GroveVersionError::UnknownVersionMismatch {
                method: "create_proof".to_string(),
                known_versions: vec![0, 1],
                received: version,
            },
        )),
    }
}

/// What the hash of a node holds of the aggregate of its tree, by which
/// a proof shows the node (`create_proof_internal`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hashed {
    Nothing,
    Count,
    Sum,
    CountAndSum,
    CountAndBigSum,
    BigSum,
}

const fn hashed(feature: &TreeFeatureType) -> Hashed {
    match feature {
        TreeFeatureType::BasicMerkNode
        | TreeFeatureType::SummedMerkNode(_)
        | TreeFeatureType::BigSummedMerkNode(_)
        | TreeFeatureType::CountedMerkNode(_)
        | TreeFeatureType::CountedSummedMerkNode(..)
        | TreeFeatureType::CountedBigSummedMerkNode(..) => Hashed::Nothing,
        // The sum of such a tree is kept and not hashed.
        TreeFeatureType::ProvableCountedMerkNode(_)
        | TreeFeatureType::ProvableCountedSummedMerkNode(..) => Hashed::Count,
        TreeFeatureType::ProvableSummedMerkNode(_) => Hashed::Sum,
        TreeFeatureType::ProvableCountedAndProvableSummedMerkNode(..) => Hashed::CountAndSum,
        TreeFeatureType::ProvableCountedAndProvableBigSummedMerkNode(..) => Hashed::CountAndBigSum,
        TreeFeatureType::ProvableBigSummedMerkNode(_) => Hashed::BigSum,
    }
}

/// The node of `record` as Merk holds one that it fetched with no value,
/// with the aggregate of each link and with `hashes` where they are
/// given: the hash of the key and value, and the hash of each child. It is
/// made for what Merk's own functions say of a node: its aggregate
/// (`TreeNode::aggregate_data`), and its hash as the root of a tree.
pub(super) fn as_node<R: Record>(
    record: &R,
    feature: TreeFeatureType,
    hashes: Option<(CryptoHash, [CryptoHash; 2])>,
) -> Result<TreeNode, Error> {
    let (kv_hash, child_hashes) = hashes.unwrap_or_default();
    let link = |left: bool, hash: CryptoHash| -> Result<Option<Link>, Error> {
        let aggregate = record.child_aggregate(left)?;
        Ok(aggregate.map(|aggregate_data| Link::Reference {
            hash,
            child_heights: (0, 0),
            key: Vec::new(),
            aggregate_data,
        }))
    };
    let (left, right) = (link(true, child_hashes[0])?, link(false, child_hashes[1])?);
    let no_value_hash = [0; 32];
    Ok(TreeNode::new_without_value(
        Vec::new(),
        kv_hash,
        no_value_hash,
        feature,
        left,
        right,
    ))
}

/// How a proof shows one node: by what its hash holds of an aggregate,
/// and with the aggregate of the node, its own with that of its children,
/// where an operation holds one. The aggregate is what Merk says of the
/// node, an error included, which each operation reads as Merk's does.
struct Shown {
    hashed: Hashed,
    feature: TreeFeatureType,
    aggregate: Option<Result<AggregateData, Error>>,
}

impl Shown {
    fn of<R: Record>(record: &R) -> Result<Self, Error> {
        let feature = record.feature()?;
        let hashed = hashed(&feature);
        let aggregate = match hashed {
            Hashed::Nothing => None,
            _ => Some(as_node(record, feature, None)?.aggregate_data()),
        };
        Ok(Self {
            hashed,
            feature,
            aggregate,
        })
    }

    /// The tree type by which an element of the node's tree chooses the
    /// kind of its operation.
    const fn parent(&self) -> Option<ElementType> {
        match self.hashed {
            Hashed::Nothing => None,
            Hashed::Count => Some(ElementType::ProvableCountTree),
            Hashed::Sum => Some(ElementType::ProvableSumTree),
            Hashed::CountAndSum => Some(ElementType::ProvableCountProvableSumTree),
            Hashed::CountAndBigSum => Some(ElementType::ProvableCountProvableBigSumTree),
            Hashed::BigSum => Some(ElementType::ProvableBigSumTree),
        }
    }

    /// The count that the operation of a found item holds
    /// (`to_kv_count_node`).
    fn count_of_an_item(&self) -> u64 {
        match self.aggregate {
            Some(Ok(AggregateData::ProvableCount(count)))
            | Some(Ok(AggregateData::ProvableCountAndSum(count, _)))
            | Some(Ok(AggregateData::ProvableCountAndProvableSum(count, _))) => count,
            _ => 0,
        }
    }

    /// The count that the operation of a node which is not found holds
    /// (`to_kvdigest_count_node`, `to_kvhash_count_node`).
    fn count(&self) -> u64 {
        match self.aggregate {
            Some(Ok(AggregateData::ProvableCount(count)))
            | Some(Ok(AggregateData::ProvableCountAndSum(count, _))) => count,
            _ => 0,
        }
    }

    fn sum(&self) -> i64 {
        match self.aggregate {
            Some(Ok(AggregateData::ProvableSum(sum))) => sum,
            _ => 0,
        }
    }

    fn big_sum(&self) -> i128 {
        match self.aggregate {
            Some(Ok(AggregateData::ProvableBigSum(sum))) => sum,
            _ => 0,
        }
    }

    fn count_and_sum(&self) -> (u64, i64) {
        match self.aggregate {
            Some(Ok(AggregateData::ProvableCountAndProvableSum(count, sum))) => (count, sum),
            _ => (0, 0),
        }
    }

    fn count_and_big_sum(&self) -> (u64, i128) {
        match self.aggregate {
            Some(Ok(AggregateData::ProvableCountAndProvableBigSum(count, sum))) => (count, sum),
            _ => (0, 0),
        }
    }

    /// The feature that the operation of a found tree or reference holds:
    /// the node's own with the aggregate in place of what the node adds
    /// (`to_kv_value_hash_feature_type_node`).
    fn feature(&self) -> TreeFeatureType {
        match self.aggregate {
            Some(Ok(AggregateData::ProvableCount(count))) => {
                TreeFeatureType::ProvableCountedMerkNode(count)
            }
            Some(Ok(AggregateData::ProvableCountAndSum(count, sum))) => {
                TreeFeatureType::ProvableCountedSummedMerkNode(count, sum)
            }
            Some(Ok(AggregateData::ProvableCountAndProvableSum(count, sum))) => {
                TreeFeatureType::ProvableCountedAndProvableSummedMerkNode(count, sum)
            }
            Some(Ok(AggregateData::ProvableSum(sum))) => {
                TreeFeatureType::ProvableSummedMerkNode(sum)
            }
            Some(Ok(AggregateData::ProvableCountAndProvableBigSum(count, sum))) => {
                TreeFeatureType::ProvableCountedAndProvableBigSummedMerkNode(count, sum)
            }
            Some(Ok(AggregateData::ProvableBigSum(sum))) => {
                TreeFeatureType::ProvableBigSummedMerkNode(sum)
            }
            _ => self.feature,
        }
    }

    /// The node of a key that the query does not find and that bounds an
    /// absent key: it is shown with its key.
    fn bound(&self, key: Vec<u8>, value_hash: CryptoHash) -> Node {
        match self.hashed {
            Hashed::Nothing => Node::KVDigest(key, value_hash),
            Hashed::Count => Node::KVDigestCount(key, value_hash, self.count()),
            Hashed::Sum => Node::KVDigestSum(key, value_hash, self.sum()),
            Hashed::CountAndSum => {
                let (count, sum) = self.count_and_sum();
                Node::KVDigestCountSum(key, value_hash, count, sum)
            }
            Hashed::CountAndBigSum => {
                let (count, sum) = self.count_and_big_sum();
                Node::KVDigestCountBigSum(key, value_hash, count, sum)
            }
            Hashed::BigSum => Node::KVDigestBigSum(key, value_hash, self.big_sum()),
        }
    }

    /// The node of a key on the way that the query neither finds nor is
    /// bounded by.
    fn on_the_way(&self, kv_hash: CryptoHash) -> Node {
        match self.hashed {
            Hashed::Nothing => Node::KVHash(kv_hash),
            Hashed::Count => Node::KVHashCount(kv_hash, self.count()),
            Hashed::Sum => Node::KVHashSum(kv_hash, self.sum()),
            Hashed::CountAndSum => {
                let (count, sum) = self.count_and_sum();
                Node::KVHashCountSum(kv_hash, count, sum)
            }
            Hashed::CountAndBigSum => {
                let (count, sum) = self.count_and_big_sum();
                Node::KVHashCountBigSum(kv_hash, count, sum)
            }
            Hashed::BigSum => Node::KVHashBigSum(kv_hash, self.big_sum()),
        }
    }
}

/// The bytes that an operation with a value holds for a node with the
/// stored value `stored`: the bytes the node's value hash is taken over
/// (`RefWalker::hashed_value_bytes`). They are the stored bytes, but for
/// an item with backward references, which is shown with its list of
/// referrers emptied.
fn hashed_value_bytes(stored: &[u8], grove_version: &GroveVersion) -> Vec<u8> {
    let is_backward_references_item = ElementType::from_serialized_value(stored)
        .map(|element_type| element_type.is_backward_references_item())
        .unwrap_or(false);
    if is_backward_references_item {
        let stripped = Element::deserialize(stored, grove_version).and_then(|element| {
            element
                .stripped_of_backward_references()
                .serialize(grove_version)
        });
        if let Ok(stripped) = stripped {
            return stripped;
        }
    }
    stored.to_vec()
}

/// The keys of the nodes that a Merk has fetched with no value, each of
/// which it is charged for once: a proof that the same Merk makes again
/// walks them at no charge (`PaidNodes`).
#[derive(Debug, Default)]
pub struct Paid(std::collections::BTreeSet<Vec<u8>>);

struct Prover<'p, L: Lower> {
    lower: &'p mut L,
    merk: &'p L::Merk,
    paid: Option<&'p mut Paid>,
    params: ProofParams,
    proof_version: u16,
    grove_version: &'p GroveVersion,
    ops: Vec<Op>,
    cost: OperationCost,
    /// The records on the way from the root to the node the walk is at,
    /// the root's being one.
    depth: usize,
}

impl<L: Lower> Prover<'_, L> {
    fn push(&self, node: Node) -> Op {
        match self.params.left_to_right {
            true => Op::Push(node),
            false => Op::PushInverted(node),
        }
    }

    /// The operation of a node that the query found, with its value.
    fn found_node(&mut self, record: &L::Record, shown: &Shown, key: Vec<u8>) -> Result<Op, Stop> {
        let value = self.lower.value(self.merk, record)?;
        // An element is shown by the kind of its type in a tree of this
        // kind, and a value that is no element as an item is.
        let kind = ElementType::from_serialized_value(value)
            .map(|element_type| element_type.proof_node_type(shown.parent()))
            .unwrap_or(ProofNodeType::Kv);
        let node = match kind {
            // An item, with the bytes its value hash is taken over.
            ProofNodeType::Kv
            | ProofNodeType::KvCount
            | ProofNodeType::KvSum
            | ProofNodeType::KvCountSum
            | ProofNodeType::KvCountBigSum
            | ProofNodeType::KvBigSum => {
                let value = hashed_value_bytes(value, self.grove_version);
                match kind {
                    ProofNodeType::KvCount => Node::KVCount(key, value, shown.count_of_an_item()),
                    ProofNodeType::KvSum => Node::KVSum(key, value, shown.sum()),
                    ProofNodeType::KvCountSum => {
                        let (count, sum) = shown.count_and_sum();
                        Node::KVCountSum(key, value, count, sum)
                    }
                    ProofNodeType::KvCountBigSum => {
                        let (count, sum) = shown.count_and_big_sum();
                        Node::KVCountBigSum(key, value, count, sum)
                    }
                    ProofNodeType::KvBigSum => Node::KVBigSum(key, value, shown.big_sum()),
                    _ => Node::KV(key, value),
                }
            }
            // A tree, and a reference, which is shown as a tree is.
            // GroveDB puts the element it leads to in its place.
            ProofNodeType::KvValueHash | ProofNodeType::KvRefValueHash => {
                let value = value.to_vec();
                let value_hash = self.lower.hash(self.merk, record, HashOf::Value)?;
                Node::KVValueHash(key, value, value_hash)
            }
            // The same in a tree whose hashes hold an aggregate: with the
            // feature that holds it.
            ProofNodeType::KvValueHashFeatureType
            | ProofNodeType::KvRefValueHashCount
            | ProofNodeType::KvRefValueHashSum
            | ProofNodeType::KvRefValueHashCountSum
            | ProofNodeType::KvRefValueHashCountBigSum
            | ProofNodeType::KvRefValueHashBigSum => {
                let value = value.to_vec();
                let value_hash = self.lower.hash(self.merk, record, HashOf::Value)?;
                Node::KVValueHashFeatureType(key, value, value_hash, shown.feature())
            }
        };
        Ok(self.push(node))
    }

    /// `create_proof_internal`, of the node of `record`.
    fn node(
        &mut self,
        record: &L::Record,
        items: &ProofItems<'_>,
        status: ProofStatus,
    ) -> Result<(Absence, ProofStatus), Stop> {
        let shown_by = Shown::of(record)?;
        let key = record.key().to_vec();
        let (mut found_item, mut on_boundary_not_found, mut left_items, mut right_items) =
            items.process_key(&key);
        if status.limit == Some(0) {
            left_items = ProofItems::default();
            found_item = false;
            right_items = ProofItems::default();
            // From version 1 a node past the limit is not shown as the
            // bound of a range either.
            if self.proof_version >= 1 {
                on_boundary_not_found = false;
            }
        }
        let left_to_right = self.params.left_to_right;

        // The child that comes first in the proof's order.
        let start = self.ops.len();
        let (first_absence, status) = {
            let first_items = match left_to_right {
                true => &left_items,
                false => &right_items,
            };
            self.child(record, left_to_right, first_items, status)?
        };
        let has_first = self.ops.len() > start;

        let mut new_limit = None;
        if let Some(current_limit) = status.limit {
            if current_limit == 0 {
                // The limit ran out in the first child: this node and the
                // second child are past it.
                match left_to_right {
                    true => right_items = ProofItems::default(),
                    false => left_items = ProofItems::default(),
                }
                found_item = false;
                if self.proof_version >= 1 {
                    on_boundary_not_found = false;
                }
            } else if found_item && !on_boundary_not_found {
                // The node takes one of the limit before the second child.
                new_limit = Some(current_limit - 1);
                if current_limit - 1 == 0 {
                    match left_to_right {
                        true => right_items = ProofItems::default(),
                        false => left_items = ProofItems::default(),
                    }
                }
            }
        }

        // The node's own operation comes before those of the second
        // child. Where the query found the node it is known now. Where it
        // did not, what the second child's side lacks decides with which
        // hash the node is shown, so its place is kept and filled once
        // the second child is through, and one hash of it is asked for.
        let own_at = self.ops.len();
        let own = match found_item {
            true => self.found_node(record, &shown_by, key.clone())?,
            false => self.push(Node::Hash([0; 32])),
        };
        self.ops.push(own);
        if has_first {
            self.ops.push(match left_to_right {
                true => Op::Parent,
                false => Op::ParentInverted,
            });
        }

        let own_end = self.ops.len();
        let (second_absence, status) = {
            let second_items = match left_to_right {
                true => &right_items,
                false => &left_items,
            };
            let status = status.update_limit(new_limit);
            self.child(record, !left_to_right, second_items, status)?
        };
        let has_second = self.ops.len() > own_end;
        if !found_item {
            // A node that bounds an absent key is shown with its key.
            let bounds = on_boundary_not_found || first_absence.1 || second_absence.0;
            let node = match bounds {
                true => {
                    let value_hash = self.lower.hash(self.merk, record, HashOf::Value)?;
                    shown_by.bound(key, value_hash)
                }
                false => {
                    let kv_hash = self.lower.hash(self.merk, record, HashOf::KeyValue)?;
                    shown_by.on_the_way(kv_hash)
                }
            };
            self.ops[own_at] = self.push(node);
        }
        if has_second {
            self.ops.push(match left_to_right {
                true => Op::Child,
                false => Op::ChildInverted,
            });
        }
        Ok(((first_absence.0, second_absence.1), status))
    }

    /// `create_child_proof`, of the child of `record` on the left, or on
    /// the right: the proof of the child for `items`, or with none of
    /// them the child's hash.
    fn child(
        &mut self,
        record: &L::Record,
        left: bool,
        items: &ProofItems<'_>,
        status: ProofStatus,
    ) -> Result<(Absence, ProofStatus), Stop> {
        if !items.has_no_query_items() {
            let Some(link) = record.child(left) else {
                return Ok(((true, true), status));
            };
            // A way of more records than a Merk is deep goes round.
            if self.depth == DEEPEST {
                return Err(too_deep());
            }
            // The walk fetches the child, and is charged its record, once
            // for a Merk that proves more than once.
            let Answer::Record(child) = self.lower.record(self.merk, &link)? else {
                return Err(Stop::Passed(GONE));
            };
            let charged = match self.paid.as_mut() {
                Some(paid) => paid.0.insert(child.key().to_vec()),
                None => true,
            };
            if charged {
                self.cost += MODEL.read(Some(child.record_len()?));
            }
            self.depth += 1;
            let proved = self.node(&child, items, status);
            self.depth -= 1;
            proved
        } else if record.has_child(left) {
            let hash = self.lower.hash(self.merk, record, HashOf::Child { left })?;
            let op = self.push(Node::Hash(hash));
            self.ops.push(op);
            Ok(((false, false), status))
        } else {
            Ok(((false, false), status))
        }
    }
}

/// The proof of `items` in `merk`, whose root has the record `root`, with
/// at most `limit` results in the order `left_to_right`, as
/// `Merk::prove_unchecked_query_items` makes it. `cost` is charged what
/// that proof is charged after the Merk was opened: the fetch of every
/// node below the root that the walk goes to. With `paid`, the Merk makes
/// more than one proof, and a node is charged in the first that goes to
/// it.
#[allow(clippy::too_many_arguments)]
pub fn prove<L: Lower>(
    lower: &mut L,
    merk: &L::Merk,
    root: &L::Record,
    items: &[QueryItem],
    limit: Option<u16>,
    left_to_right: bool,
    paid: Option<&mut Paid>,
    grove_version: &GroveVersion,
    cost: &mut OperationCost,
) -> Result<Proof, Stop> {
    let proof_version = proof_version(grove_version)?;
    let (proof_items, params) = ProofItems::new_with_query_items(items, left_to_right);
    let status = ProofStatus::new_with_limit(limit);
    let mut prover = Prover {
        lower,
        merk,
        paid,
        params,
        proof_version,
        grove_version,
        ops: Vec::new(),
        cost: OperationCost::default(),
        depth: 1,
    };
    let proved = prover.node(root, &proof_items, status);
    // A walk that ends early is charged what it read until then.
    *cost += prover.cost;
    let (_, status) = proved?;
    Ok(Proof {
        ops: prover.ops,
        limit: status.limit,
    })
}

/// The root hash of `merk`, a Merk of the tree type `tree_type` whose
/// root has the record `root`, as `Merk::root_hash` makes it, with what
/// it is charged.
pub fn root_hash<L: Lower>(
    lower: &mut L,
    merk: &L::Merk,
    root: &L::Record,
    tree_type: TreeType,
    cost: &mut OperationCost,
) -> Result<CryptoHash, Stop> {
    let kv_hash = lower.hash(merk, root, HashOf::KeyValue)?;
    let mut child = |left: bool| match root.has_child(left) {
        true => lower.hash(merk, root, HashOf::Child { left }),
        false => Ok([0; 32]),
    };
    let child_hashes = [child(true)?, child(false)?];
    let node = as_node(root, root.feature()?, Some((kv_hash, child_hashes)))?;
    // A node that is not of its tree's type has no hash as its root, and
    // what Merk's path does with it is Merk's to say.
    Ok(node.try_hash_for_link(tree_type).unwrap_add_cost(cost)?)
}
