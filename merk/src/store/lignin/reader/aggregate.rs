//! The proof of an aggregate over a range of one Merk, made from the
//! records of a lower half: the upper half's part for one Merk.
//!
//! Merk makes such a proof by one of three walks, `emit_count_proof`,
//! `emit_sum_proof` and `emit_count_and_sum_proof` of
//! `merk/src/proofs/query`, each over the nodes of the Merk as its handle
//! fetches them. A walk sorts the keys that the subtree of a node can
//! hold against the range (`classify_subtree`). A node whose subtree lies
//! all in the range, or all outside it, is shown by its hashes with the
//! aggregate of its subtree. A node whose subtree lies across an end of
//! the range is shown by its key and the hash of its value with that
//! aggregate, between the proofs of its children. [`prove_aggregate`]
//! makes the same operations in the same order and charges what the walk
//! is charged: the fetch of every node below the root that it goes to.
//!
//! It answers where Merk's walk makes a proof. Where that walk ends in an
//! error the proof is left to Merk's path, by a rule, and the error is
//! Merk's to say: a tree that is not of a type which bears the aggregate,
//! a node whose aggregate is not of its tree's type, and a sum that
//! leaves its width.

use grovedb_costs::OperationCost;
use grovedb_query::QueryItem;

use super::{
    super::MODEL,
    prove::{as_node, GONE},
    seam::{Answer, HashOf, Lower, Record, Rule, Stop},
    too_deep, DEEPEST,
};
use crate::{
    proofs::{Node, Op},
    tree::{AggregateData, NULL_HASH},
    CryptoHash, TreeType,
};

/// An aggregate over a range of which Merk's walk makes no proof and
/// ends in an error.
pub const NO_PROOF: Rule = Rule("an aggregate over a range that Merk makes no proof of");

/// Which of Merk's proofs of an aggregate over a range is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Over {
    /// `Merk::prove_aggregate_count_on_range`.
    Count,
    /// `Merk::prove_aggregate_sum_on_range`.
    Sum,
    /// `Merk::prove_aggregate_big_sum_on_range`.
    BigSum,
    /// `Merk::prove_aggregate_count_and_sum_on_range`.
    CountAndSum,
    /// `Merk::prove_aggregate_count_and_big_sum_on_range`.
    CountAndBigSum,
}

impl Over {
    /// Whether a Merk of `tree_type` makes this proof: the tree types
    /// that the function of `Merk` which makes it takes.
    const fn is_borne_by(self, tree_type: TreeType) -> bool {
        match self {
            Self::Count => matches!(
                tree_type,
                TreeType::ProvableCountTree
                    | TreeType::ProvableCountSumTree
                    | TreeType::ProvableCountProvableSumTree
                    | TreeType::ProvableCountProvableBigSumTree
            ),
            Self::Sum => matches!(
                tree_type,
                TreeType::ProvableSumTree | TreeType::ProvableCountProvableSumTree
            ),
            Self::BigSum => matches!(
                tree_type,
                TreeType::ProvableCountProvableBigSumTree | TreeType::ProvableBigSumTree
            ),
            Self::CountAndSum => matches!(tree_type, TreeType::ProvableCountProvableSumTree),
            Self::CountAndBigSum => matches!(tree_type, TreeType::ProvableCountProvableBigSumTree),
        }
    }

    /// Whether the walk adds up a sum, which a walk for a count does not.
    const fn sums(self) -> bool {
        !matches!(self, Self::Count)
    }

    /// Whether the sum of the range has to fit 64 bits for a proof to be
    /// made.
    const fn narrows(self) -> bool {
        matches!(self, Self::Sum | Self::CountAndSum)
    }
}

/// Where the keys that a subtree can hold lie against the range
/// (`SubtreeClassification`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lies {
    Outside,
    Inside,
    Across,
}

/// Where the keys after `after` and before `before` lie against `range`.
/// A subtree with no key above it has no `after`, and one with none
/// below it no `before`.
///
/// It follows `classify_subtree` of
/// `merk/src/proofs/query/aggregate_common.rs`.
fn lies(after: Option<&[u8]>, before: Option<&[u8]>, range: &QueryItem) -> Lies {
    let (from, _) = range.lower_bound();
    let (to, _) = range.upper_bound();
    if let (Some(before), Some(from)) = (before, from)
        && before <= from
    {
        return Lies::Outside;
    }
    if let (Some(after), Some(to)) = (after, to)
        && after >= to
    {
        return Lies::Outside;
    }
    let begins_inside = match (from, after) {
        (None, _) => true,
        (Some(from), Some(after)) => after >= from,
        (Some(_), None) => false,
    };
    let ends_inside = match (to, before) {
        (None, _) => true,
        (Some(to), Some(before)) => before <= to,
        (Some(_), None) => false,
    };
    match begins_inside && ends_inside {
        true => Lies::Inside,
        false => Lies::Across,
    }
}

/// The aggregate of a node's subtree in the form that the node's
/// operation holds it.
#[derive(Debug, Clone, Copy)]
enum With {
    Count(u64),
    Sum(i64),
    BigSum(i128),
    CountAndSum(u64, i64),
    CountAndBigSum(u64, i128),
}

impl With {
    /// The form for a node whose subtree has `aggregate`, in the walk of
    /// `over` through a Merk of `tree_type`, or `None` where that walk
    /// ends in an error.
    ///
    /// A walk for a count follows `emit_count_proof`, one for a sum
    /// `emit_sum_proof`, and one for both `emit_count_and_sum_proof`. Each
    /// of them chooses the form for a node that it shows by its key as it
    /// chooses the form for one that it shows by its hashes.
    const fn of(over: Over, tree_type: TreeType, aggregate: AggregateData) -> Option<Self> {
        // The hashes of such a tree hold a count and a sum of 64 bits.
        let holds_both = matches!(tree_type, TreeType::ProvableCountProvableSumTree);
        match over {
            Over::Count => match aggregate {
                AggregateData::ProvableCountAndProvableBigSum(count, sum) => {
                    Some(Self::CountAndBigSum(count, sum))
                }
                AggregateData::ProvableCountAndProvableSum(count, sum) if holds_both => {
                    Some(Self::CountAndSum(count, sum))
                }
                AggregateData::ProvableCount(count)
                | AggregateData::ProvableCountAndSum(count, _)
                | AggregateData::ProvableCountAndProvableSum(count, _)
                    if !holds_both =>
                {
                    Some(Self::Count(count))
                }
                _ => None,
            },
            Over::Sum | Over::BigSum => match aggregate {
                AggregateData::ProvableCountAndProvableBigSum(count, sum) => {
                    Some(Self::CountAndBigSum(count, sum))
                }
                AggregateData::ProvableBigSum(sum) => Some(Self::BigSum(sum)),
                AggregateData::ProvableCountAndProvableSum(count, sum) if holds_both => {
                    Some(Self::CountAndSum(count, sum))
                }
                AggregateData::ProvableSum(sum)
                | AggregateData::ProvableCountAndProvableSum(_, sum)
                    if !holds_both =>
                {
                    Some(Self::Sum(sum))
                }
                _ => None,
            },
            Over::CountAndSum | Over::CountAndBigSum => match aggregate {
                AggregateData::ProvableCountAndProvableSum(count, sum) => {
                    Some(Self::CountAndSum(count, sum))
                }
                AggregateData::ProvableCountAndProvableBigSum(count, sum) => {
                    Some(Self::CountAndBigSum(count, sum))
                }
                _ => None,
            },
        }
    }

    /// The sum of the subtree.
    const fn sum(self) -> i128 {
        match self {
            Self::Count(_) => 0,
            Self::Sum(sum) | Self::CountAndSum(_, sum) => sum as i128,
            Self::BigSum(sum) | Self::CountAndBigSum(_, sum) => sum,
        }
    }

    /// The operation of a node whose subtree lies all in the range or
    /// all outside it: its hashes.
    const fn by_hashes(self, kv_hash: CryptoHash, left: CryptoHash, right: CryptoHash) -> Node {
        match self {
            Self::Count(count) => Node::HashWithCount(kv_hash, left, right, count),
            Self::Sum(sum) => Node::HashWithSum(kv_hash, left, right, sum),
            Self::BigSum(sum) => Node::HashWithBigSum(kv_hash, left, right, sum),
            Self::CountAndSum(count, sum) => {
                Node::HashWithCountAndSum(kv_hash, left, right, count, sum)
            }
            Self::CountAndBigSum(count, sum) => {
                Node::HashWithCountAndBigSum(kv_hash, left, right, count, sum)
            }
        }
    }

    /// The operation of a node whose subtree lies across an end of the
    /// range: its key and the hash of its value.
    fn by_key(self, key: Vec<u8>, value_hash: CryptoHash) -> Node {
        match self {
            Self::Count(count) => Node::KVDigestCount(key, value_hash, count),
            Self::Sum(sum) => Node::KVDigestSum(key, value_hash, sum),
            Self::BigSum(sum) => Node::KVDigestBigSum(key, value_hash, sum),
            Self::CountAndSum(count, sum) => Node::KVDigestCountSum(key, value_hash, count, sum),
            Self::CountAndBigSum(count, sum) => {
                Node::KVDigestCountBigSum(key, value_hash, count, sum)
            }
        }
    }
}

/// What the walk found at a node it came to.
enum Arrived {
    /// The node's subtree lies whole inside the range or whole outside
    /// it: the walk showed its hashes, and this is what the subtree adds
    /// to the sum.
    Whole(i128),
    /// The subtree lies across an end of the range: the form the node
    /// answers in, and what its subtree has.
    Across(With, i128),
}

struct Walk<'p, L: Lower> {
    lower: &'p mut L,
    merk: &'p L::Merk,
    range: &'p QueryItem,
    over: Over,
    tree_type: TreeType,
    ops: Vec<Op>,
    cost: OperationCost,
    /// The records on the way from the root to the node the walk is at,
    /// the root's being one.
    depth: usize,
}

impl<L: Lower> Walk<'_, L> {
    /// The sum of `more` and what the walk added up before, or the rule
    /// where it leaves 128 bits, which ends Merk's walk in an error.
    fn added(total: i128, more: i128) -> Result<i128, Stop> {
        total.checked_add(more).ok_or(Stop::Passed(NO_PROOF))
    }

    /// The walk at the node of `record`, whose subtree holds keys after
    /// `after` and before `before` and no others: its operations, and the
    /// sum of the keys of the subtree that are in the range, for a walk
    /// that adds one up.
    ///
    /// The walk is in this function for as long as it is below the node,
    /// so what it does at the node before and between the node's children
    /// are functions of their own ([`Self::arrive`], [`Self::own`]): the
    /// frame that stays on the stack holds what the walk keeps of the
    /// node, and a walk as deep as a Merk is fits the stack of a thread.
    fn node(
        &mut self,
        record: &L::Record,
        after: Option<&[u8]>,
        before: Option<&[u8]>,
    ) -> Result<i128, Stop> {
        let (with, sum) = match self.arrive(record, after, before)? {
            Arrived::Whole(sum) => return Ok(sum),
            Arrived::Across(with, sum) => (with, sum),
        };
        let key = record.key().to_vec();
        let on_the_left = self.child(record, true, after, Some(&key))?;
        let total = self.own(record, &key, with, sum, on_the_left)?;
        let Some(below) = self.child(record, false, Some(&key), before)? else {
            return Ok(total);
        };
        let total = Self::added(total, below)?;
        self.ops.push(Op::Child);
        Ok(total)
    }

    /// What the walk does when it comes to the node of `record`: a node
    /// whose subtree lies across an end of the range is walked, in the
    /// form it answers with what its subtree has; of any other the walk
    /// shows the hashes, and it is through with the subtree.
    fn arrive(
        &mut self,
        record: &L::Record,
        after: Option<&[u8]>,
        before: Option<&[u8]>,
    ) -> Result<Arrived, Stop> {
        let aggregate = as_node(record, record.feature()?, None)?.aggregate_data();
        let with = aggregate
            .ok()
            .and_then(|aggregate| With::of(self.over, self.tree_type, aggregate));
        let Some(with) = with else {
            return Err(Stop::Passed(NO_PROOF));
        };
        let sum = match self.over.sums() {
            true => with.sum(),
            false => 0,
        };
        let lies = lies(after, before, self.range);
        if lies == Lies::Across {
            return Ok(Arrived::Across(with, sum));
        }
        let kv_hash = self.lower.hash(self.merk, record, HashOf::KeyValue)?;
        let mut child = |left: bool| match record.has_child(left) {
            true => self.lower.hash(self.merk, record, HashOf::Child { left }),
            false => Ok(NULL_HASH),
        };
        let (left, right) = (child(true)?, child(false)?);
        self.ops
            .push(Op::Push(with.by_hashes(kv_hash, left, right)));
        Ok(Arrived::Whole(match lies {
            Lies::Inside => sum,
            Lies::Outside | Lies::Across => 0,
        }))
    }

    /// The node's own operation, which comes between those of its
    /// children, and the sum so far: what the child on the left gave,
    /// `on_the_left`, and the node's own where its key is in the range.
    /// `sum` is what the node's subtree has.
    fn own(
        &mut self,
        record: &L::Record,
        key: &[u8],
        with: With,
        sum: i128,
        on_the_left: Option<i128>,
    ) -> Result<i128, Stop> {
        let mut total = 0;
        if let Some(below) = on_the_left {
            total = Self::added(total, below)?;
        }
        let value_hash = self.lower.hash(self.merk, record, HashOf::Value)?;
        self.ops
            .push(Op::Push(with.by_key(key.to_vec(), value_hash)));
        if on_the_left.is_some() {
            self.ops.push(Op::Parent);
        }
        if self.over.sums() && self.range.contains(key) {
            // The node's own: what its subtree has less what its
            // children's have.
            let below = |left: bool| -> Result<i128, Stop> {
                let aggregate = record.child_aggregate(left)?;
                Ok(aggregate.map_or(0, |aggregate| aggregate.as_summed_i128()))
            };
            let own = sum.wrapping_sub(below(true)?).wrapping_sub(below(false)?);
            total = Self::added(total, own)?;
        }
        Ok(total)
    }

    /// The walk at the child of `record` on the left, or on the right,
    /// where it has one: the walk fetches the child, and is charged its
    /// record.
    fn child(
        &mut self,
        record: &L::Record,
        left: bool,
        after: Option<&[u8]>,
        before: Option<&[u8]>,
    ) -> Result<Option<i128>, Stop> {
        let Some(link) = record.child(left) else {
            return Ok(None);
        };
        // A way of more records than a Merk is deep goes round.
        if self.depth == DEEPEST {
            return Err(too_deep());
        }
        let Answer::Record(child) = self.lower.record(self.merk, &link)? else {
            return Err(Stop::Passed(GONE));
        };
        self.cost += MODEL.read(Some(child.record_len()?));
        self.depth += 1;
        let below = self.node(&child, after, before);
        self.depth -= 1;
        below.map(Some)
    }
}

/// The proof of the aggregate `over` the keys of `range` in `merk`, a
/// Merk of the tree type `tree_type` whose root has the record `root`,
/// or no node: the operations that the function of `Merk` which `over`
/// names makes. `cost` is charged what that proof is charged after the
/// Merk was opened: the fetch of every node below the root that the walk
/// goes to. A Merk with no node has a proof of no operation.
pub fn prove_aggregate<L: Lower>(
    lower: &mut L,
    merk: &L::Merk,
    root: Option<&L::Record>,
    range: &QueryItem,
    over: Over,
    tree_type: TreeType,
    cost: &mut OperationCost,
) -> Result<Vec<Op>, Stop> {
    if !over.is_borne_by(tree_type) {
        return Err(Stop::Passed(NO_PROOF));
    }
    let Some(root) = root else {
        return Ok(Vec::new());
    };
    let mut walk = Walk {
        lower,
        merk,
        range,
        over,
        tree_type,
        ops: Vec::new(),
        cost: OperationCost::default(),
        depth: 1,
    };
    let walked = walk.node(root, None, None);
    // A walk that ends early is charged what it read until then.
    *cost += walk.cost;
    let sum = walked?;
    if over.narrows() && i64::try_from(sum).is_err() {
        return Err(Stop::Passed(NO_PROOF));
    }
    Ok(walk.ops)
}
