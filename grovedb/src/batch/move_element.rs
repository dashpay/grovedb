//! `GroveOp::Move` (issue #1014): rename a key within its parent and keep
//! the stored nodes of everything under it.
//!
//! A move is applied in two steps:
//!
//! - At its level, `execute_ops_on_path` hands the level's moves to
//!   [`plan_level_moves`], which reads each element and its node value hash
//!   from the parent Merk and turns the move into Merk ops: `Op::DeleteMoved`
//!   at the old key and `Op::PutMoved` at the new one (in a swap, a
//!   `PutMoved` replaces the node another move leaves). The node keeps its
//!   value hash, which commits to everything below it, so the parent's new
//!   root hash comes out right without opening the subtree, and propagation
//!   carries it up like any other change. A moved reference is followed from
//!   its new key, as a reference the batch writes is, and when the batch
//!   writes something its path reaches, commits to what it reaches there
//!   after the batch ([`PlannedMoves::into_ops`]).
//! - After the apply, [`GroveDb::move_subtree_storage`] copies every record
//!   of a moved tree from the storage prefixes under its old path to the ones
//!   under its new path and clears the old ones. It reads through the
//!   transaction, which does not see the pending storage batch, so every
//!   move reads the state from before the batch: in a swap each subtree is
//!   read before the other lands on its prefixes. Within the storage batch a
//!   put wins over a delete of the same key, so a record both left and
//!   landed on keeps what landed, whatever order the moves run in.
//!
//! [`validate_move_ops`] runs first, whether or not the batch consistency
//! check is on, because the copy depends on its rules: no other op may write
//! under a moved key or its target (the copy would overwrite it, or it would
//! be lost with the old prefixes), and no op may delete an ancestor (the
//! deletion's cleanup walks the state from before the batch and would never
//! find the copy).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use grovedb_costs::{
    cost_return_on_error, cost_return_on_error_into_no_add, cost_return_on_error_no_add,
    storage_cost::{key_value_cost::KeyValueStorageCost, StorageCost},
    CostResult, CostsExt, OperationCost,
};
use grovedb_element::{reference_path::ReferencePathType, ElementType};
use grovedb_merk::{
    element::{costs::ElementCostExtensions, tree_type::ElementTreeTypeExtensions},
    store::NodeStore,
    tree::{combine_hash, value_hash, TreeNode},
    CryptoHash, Merk, Op,
};
use grovedb_path::SubtreePath;
use grovedb_storage::prefix::{build_prefix, secondary_prefix_for};
use grovedb_version::version::GroveVersion;
use integer_encoding::VarInt;

use super::{GroveOp, KeyInfoPath, QualifiedGroveDbOp};
use crate::{
    element::MaxReferenceHop,
    engine::SubtreeMove,
    operations::indexed_tree::{axis_storage_tag, indexed_element_axes},
    propagation,
    util::{check_v1_slot_enabled, subtree_path_with_key, MAX_KEY_LENGTH},
    Element, Engine, Error, GroveDb, Transaction,
};

/// A tree a batch moved, whose storage [`GroveDb::move_subtree_storage`]
/// copies after the apply.
#[derive(Debug, Clone)]
pub(crate) struct MovedSubtree {
    /// The element's qualified path before the move.
    pub(crate) from: Vec<Vec<u8>>,
    /// The element's qualified path after the move.
    pub(crate) to: Vec<Vec<u8>>,
    /// The moved element; its type says how its storage is laid out.
    pub(crate) element: Element,
}

/// The path and keys of a move, copied out of its op.
struct MoveSpec {
    path: Vec<Vec<u8>>,
    key: Vec<u8>,
    new_key: Vec<u8>,
}

fn known_path(path: &KeyInfoPath) -> Option<Vec<Vec<u8>>> {
    path.iterator()
        .map(|key_info| match key_info {
            super::KeyInfo::KnownKey(key) => Some(key.clone()),
            super::KeyInfo::MaxKeySize { .. } => None,
        })
        .collect()
}

/// Qualified positions a batch moves elements from or to, with the path
/// lengths they sit at: a path is at or under one of them only if its prefix
/// of one of those lengths is, so a check hashes one prefix per length
/// (usually one) rather than every prefix.
#[derive(Debug, Default)]
pub(crate) struct MovedPositions {
    positions: HashSet<Vec<Vec<u8>>>,
    lengths: BTreeSet<usize>,
}

impl MovedPositions {
    fn insert(&mut self, position: Vec<Vec<u8>>) {
        self.lengths.insert(position.len());
        self.positions.insert(position);
    }

    /// Reserve the positions a move from `path`/`key` to `path`/`new_key`
    /// holds: its source and its target, which it returns. The one place
    /// that spells them, for validation and reference resolution alike.
    pub(crate) fn insert_move(
        &mut self,
        path: &[Vec<u8>],
        key: &[u8],
        new_key: &[u8],
    ) -> [Vec<Vec<u8>>; 2] {
        let path = SubtreePath::from(path);
        let positions = [
            subtree_path_with_key(&path, key),
            subtree_path_with_key(&path, new_key),
        ];
        for position in &positions {
            self.insert(position.clone());
        }
        positions
    }

    /// Whether `path` is one of the positions or lies under one.
    pub(crate) fn covers(&self, path: &[Vec<u8>]) -> bool {
        self.lengths
            .iter()
            .take_while(|&&len| len <= path.len())
            .any(|&len| self.positions.contains(&path[..len]))
    }
}

/// Check the moves in `ops` before anything is read: the grove version
/// accepts them, each names a new key, no two land on one key, a target is
/// left alone except by a move that frees it, nothing else in the batch
/// works under a moved key or a target, and nothing deletes the tree a move
/// happens in or one of its ancestors.
///
/// Runs whether or not the batch consistency check is enabled: the storage
/// copy relies on these rules (see the module docs).
pub(super) fn validate_move_ops(
    ops: &[QualifiedGroveDbOp],
    grove_version: &GroveVersion,
) -> Result<(), Error> {
    let mut moves = Vec::new();
    for op in ops {
        let GroveOp::Move { new_key } = &op.op else {
            continue;
        };
        let (Some(path), Some(super::KeyInfo::KnownKey(key))) = (known_path(&op.path), &op.key)
        else {
            return Err(Error::InvalidBatchOperation(
                "a move needs a known path and a known key",
            ));
        };
        moves.push(MoveSpec {
            path,
            key: key.clone(),
            new_key: new_key.clone(),
        });
    }
    if moves.is_empty() {
        return Ok(());
    }

    check_v1_slot_enabled(
        "apply_batch: move",
        grove_version.grovedb_versions.apply_batch.move_element,
    )?;

    // Every moved key, with the number of ops the batch files at it, and
    // every target: nothing else in the batch may work at or under them.
    let mut sources: HashMap<Vec<Vec<u8>>, usize> = HashMap::new();
    let mut targets: HashSet<Vec<Vec<u8>>> = HashSet::new();
    let mut moved_positions = MovedPositions::default();
    for spec in &moves {
        if spec.new_key == spec.key {
            return Err(Error::InvalidBatchOperation(
                "a move needs a new key different from its key",
            ));
        }
        if spec.new_key.len() > MAX_KEY_LENGTH {
            return Err(Error::InvalidInput("key length must be at most 255 bytes"));
        }
        let [source, target] = moved_positions.insert_move(&spec.path, &spec.key, &spec.new_key);
        if !targets.insert(target) {
            return Err(Error::InvalidBatchOperation(
                "two moves in one batch have the same target",
            ));
        }
        sources.insert(source, 0);
    }

    for op in ops {
        // The path an op works in (for a keyless append, the tree it appends
        // to): a moved position at or above it means it works under a moved
        // key or a target.
        let mut position = op.path.to_path();
        if moved_positions.covers(&position) {
            return Err(Error::InvalidBatchOperation(
                "a batch that moves an element cannot also change anything under its key or its \
                 target",
            ));
        }
        let Some(key) = &op.key else {
            continue;
        };
        position.push(key.get_key_clone());
        // Without the consistency check a second op at a moved key would
        // silently replace the move, or be replaced by it.
        if let Some(ops_at_source) = sources.get_mut(&position) {
            *ops_at_source += 1;
            if *ops_at_source > 1 {
                return Err(Error::InvalidBatchOperation(
                    "a moved key cannot carry another operation in the same batch",
                ));
            }
        }
        if targets.contains(&position) && !matches!(op.op, GroveOp::Move { .. }) {
            return Err(Error::InvalidBatchOperation(
                "the target of a move can only be freed by moving its element away in the same \
                 batch",
            ));
        }
    }
    let deleted_positions = super::explicitly_deleted_positions(ops);
    for spec in &moves {
        if (1..=spec.path.len()).any(|len| deleted_positions.contains(&spec.path[..len])) {
            return Err(Error::InvalidBatchOperation(
                "a batch cannot move an element inside a tree it deletes",
            ));
        }
    }
    Ok(())
}

/// Refuse `ops` if they move an element from or to a key that has a mark of
/// a stop point at or under it: the subtree there has still to be carried
/// into the element that hosts it, and a move copies the subtree as that
/// element names it. Checked before anything is staged. On a grove version
/// whose writes carry to the root there is no mark, and nothing is read.
pub(super) fn refuse_moves_beside_marks<E: Engine>(
    db: &E,
    ops: &[QualifiedGroveDbOp],
    transaction: &Transaction<'_, E>,
    grove_version: &GroveVersion,
) -> Result<(), Error> {
    if !propagation::writes_stop(grove_version)? {
        return Ok(());
    }
    for op in ops {
        let (GroveOp::Move { new_key }, Some(key)) = (&op.op, &op.key) else {
            continue;
        };
        let path = op.path.to_path();
        for moved_key in [key.as_slice(), new_key.as_slice()] {
            let position = subtree_path_with_key(&SubtreePath::from(path.as_slice()), moved_key);
            if !propagation::marked_under(db, &position, transaction)?.is_empty() {
                return Err(Error::NotSupported(
                    "an element cannot be moved from or to a key that a write stopped at or \
                     under: the transaction must be finalized first"
                        .to_owned(),
                ));
            }
        }
    }
    Ok(())
}

/// Partial batches do not carry moves: a move's storage copy runs after the
/// whole apply, which a paused batch does not reach in one piece.
pub(super) const PARTIAL_BATCH_MOVE_REFUSAL: &str =
    "partial batches cannot move elements; use a full batch";

/// Cost estimation does not carry moves: a move's cost grows with the
/// subtree it carries, which a layer estimate does not describe.
#[cfg(feature = "estimated_costs")]
pub(super) const ESTIMATED_COSTS_MOVE_REFUSAL: &str =
    "costs are not estimated for a batch that moves an element: the cost grows with the moved \
     subtree";

/// Refuse `ops` if they carry a move, for a batch path that cannot (see
/// [`PARTIAL_BATCH_MOVE_REFUSAL`] and `ESTIMATED_COSTS_MOVE_REFUSAL`).
pub(super) fn refuse_moves(ops: &[QualifiedGroveDbOp], reason: &str) -> Result<(), Error> {
    if ops.iter().any(|op| matches!(op.op, GroveOp::Move { .. })) {
        return Err(Error::NotSupported(reason.to_owned()));
    }
    Ok(())
}

/// The error of a match arm for `GroveOp::Move` that the move's own checks
/// keep unreachable (the arm exists because the match is exhaustive):
/// reaching it means one of those checks is missing.
pub(super) fn unrefused_move_error() -> Error {
    Error::CorruptedCodeExecution("a move reached a step its validation should have refused")
}

/// Refuse to resolve a reference at or under a moved key or a move's target
/// (`moved_positions`): the stored state the resolution would read is
/// leaving, or not there yet.
pub(super) fn refuse_reference_into_moved_element(
    qualified_path: &[Vec<u8>],
    moved_positions: &MovedPositions,
) -> Result<(), Error> {
    if moved_positions.covers(qualified_path) {
        return Err(Error::InvalidBatchOperation(
            "references can not point to an element this batch moves, or into its subtree",
        ));
    }
    Ok(())
}

/// A backward-reference participant cannot be moved anywhere in a move: its
/// referrers, or its own forward path, name where it is.
fn participant_refusal() -> Error {
    Error::NotSupported(
        "an element that takes part in backward references cannot be moved".to_owned(),
    )
}

/// What a move does with an element it carries, decided by [`carried`]'s
/// exhaustive match, so that a new element variant has to say.
enum Carried<'a> {
    /// A backward-reference participant: refused.
    Participant,
    /// A reference: carried if its path allows, then followed from where it
    /// lands.
    Reference(&'a ReferencePathType, MaxReferenceHop),
    /// A tree: its storage follows the move.
    Tree,
    /// Anything else: carried as stored.
    Value,
}

fn carried(element: &Element) -> Carried<'_> {
    match element {
        Element::NonCounted(inner)
        | Element::NotSummed(inner)
        | Element::NotCountedOrSummed(inner) => carried(inner),
        Element::ItemWithBackwardsReferences(..)
        | Element::SumItemWithBackwardsReferences(..)
        | Element::ItemWithSumItemWithBackwardsReferences(..)
        | Element::BidirectionalReference(..) => Carried::Participant,
        Element::Reference(reference_path, max_hop, _)
        | Element::ReferenceWithSumItem(reference_path, max_hop, ..) => {
            Carried::Reference(reference_path, *max_hop)
        }
        Element::Tree(..)
        | Element::SumTree(..)
        | Element::BigSumTree(..)
        | Element::CountTree(..)
        | Element::CountSumTree(..)
        | Element::CountBigSumTree(..)
        | Element::ProvableCountTree(..)
        | Element::ProvableCountSumTree(..)
        | Element::ProvableSumTree(..)
        | Element::ProvableBigSumTree(..)
        | Element::ProvableCountProvableSumTree(..)
        | Element::ProvableCountProvableBigSumTree(..)
        | Element::CommitmentTree(..)
        | Element::MmrTree(..)
        | Element::BulkAppendTree(..)
        | Element::DenseAppendOnlyFixedSizeTree(..)
        | Element::ProvableSumIndexedTree(..)
        | Element::ProvableBigSumIndexedTree(..)
        | Element::ProvableCountIndexedTree(..)
        | Element::ProvableCountProvableSumIndexedTree(..)
        | Element::ProvableCountProvableBigSumIndexedTree(..)
        | Element::PrivateDocumentStore(..) => Carried::Tree,
        Element::Item(..) | Element::SumItem(..) | Element::ItemWithSumItem(..) => Carried::Value,
    }
}

/// Refuse a moved element the move cannot carry, given whether its key
/// changes length:
///
/// - a backward-reference participant;
/// - a reference whose path is built from its own key (a cousin or
///   removed-cousin reference), which a rename would point at another
///   element;
/// - an element with flags moving to a key of another length: flags may
///   count an element's stored bytes per epoch, and a move keeps the
///   element's bytes, its flags with them, as they are, so the bytes it is
///   billed for would no longer match what its flags count.
///
/// What the move does to references stored below the element, or naming
/// its key from elsewhere, is described on
/// [`QualifiedGroveDbOp::move_op`]; the one the move itself would retarget
/// is refused during the copy ([`refuse_parent_key_reference`]).
fn refuse_unmovable(element: &Element, changes_key_length: bool) -> Result<(), Error> {
    match carried(element) {
        Carried::Participant => return Err(participant_refusal()),
        Carried::Tree | Carried::Value => {}
        Carried::Reference(reference_path, _) => {
            // Exhaustive so that a new path type has to say whether it reads
            // the reference's own key.
            let reads_own_key = match reference_path {
                ReferencePathType::CousinReference(_)
                | ReferencePathType::RemovedCousinReference(_) => true,
                ReferencePathType::AbsolutePathReference(_)
                | ReferencePathType::UpstreamRootHeightReference(..)
                | ReferencePathType::UpstreamRootHeightWithParentPathAdditionReference(..)
                | ReferencePathType::UpstreamFromElementHeightReference(..)
                | ReferencePathType::SiblingReference(_) => false,
            };
            if reads_own_key {
                return Err(Error::NotSupported(
                    "a cousin or removed-cousin reference resolves through its own key, so \
                     moving it would point it at another element; delete and insert it instead"
                        .to_owned(),
                ));
            }
        }
    }
    if changes_key_length && element.get_flags().is_some() {
        return Err(Error::NotSupported(
            "an element with flags can only move to a key of the same length: its flags may \
             count its stored bytes, which a move does not rewrite"
                .to_owned(),
        ));
    }
    Ok(())
}

/// Refuse a reference stored directly under a moved element whose path ends
/// with its parent's key (`UpstreamRootHeightWithParentPathAdditionReference`):
/// that key is the moved one, so the move would point it at another element.
fn refuse_parent_key_reference(element: &Element) -> Result<(), Error> {
    let reference_path = match carried(element) {
        Carried::Reference(reference_path, _) => reference_path,
        Carried::Participant | Carried::Tree | Carried::Value => return Ok(()),
    };
    // Exhaustive so that a new path type has to say whether, stored directly
    // under the moved element, it reads that element's key.
    let reads_parent_key = match reference_path {
        ReferencePathType::UpstreamRootHeightWithParentPathAdditionReference(..) => true,
        ReferencePathType::AbsolutePathReference(_)
        | ReferencePathType::UpstreamRootHeightReference(..)
        | ReferencePathType::UpstreamFromElementHeightReference(..)
        | ReferencePathType::CousinReference(_)
        | ReferencePathType::RemovedCousinReference(_)
        | ReferencePathType::SiblingReference(_) => false,
    };
    if reads_parent_key {
        return Err(Error::NotSupported(
            "a reference directly under a moved element that appends its parent's key resolves \
             through the moved key, so the move would point it at another element"
                .to_owned(),
        ));
    }
    Ok(())
}

/// A Merk read failure while planning a move: a failed storage read keeps
/// its type, anything else is reported as corrupted data with `context`.
fn merk_read_error(error: grovedb_merk::Error, context: String) -> Error {
    match error {
        grovedb_merk::Error::StorageError(_) => Error::from(error),
        error => Error::CorruptedData(format!("{context}: {error}")),
    }
}

/// A reference a level moves, which must still resolve from its new key.
pub(super) struct MovedReference {
    pub(super) new_key: Vec<u8>,
    pub(super) path: ReferencePathType,
    pub(super) max_hop: MaxReferenceHop,
}

/// What [`plan_level_moves`] derives from one level's moves. Its ops come
/// out only through [`Self::into_ops`], once every moved reference is
/// resolved.
pub(super) struct PlannedMoves {
    /// The Merk ops on the parent Merk, one per key.
    merk_ops: BTreeMap<Vec<u8>, Op>,
    /// The moved trees whose storage must follow.
    moved_subtrees: Vec<MovedSubtree>,
    /// Every moved reference, whose `PutMoved` carries its stored hash
    /// until [`Self::into_ops`] resolves it.
    moved_references: Vec<MovedReference>,
}

impl PlannedMoves {
    /// The level's Merk ops and the moved trees whose storage must follow,
    /// once `follow` has resolved every moved reference from its new key:
    /// `Some(hash)` commits the reference to `hash`, the value hash its path
    /// reaches there after the batch, as a reference the batch writes is
    /// (its node value hash becomes `combine_hash(value_hash(value), hash)`;
    /// its bytes, and what the move bills for them, do not change); `None`
    /// keeps the hash it was stored with.
    pub(super) fn into_ops(
        self,
        mut follow: impl FnMut(&MovedReference) -> CostResult<Option<CryptoHash>, Error>,
    ) -> CostResult<(BTreeMap<Vec<u8>, Op>, Vec<MovedSubtree>), Error> {
        let mut cost = OperationCost::default();
        let PlannedMoves {
            mut merk_ops,
            moved_subtrees,
            moved_references,
        } = self;
        for reference in &moved_references {
            let Some(referenced_value_hash) = cost_return_on_error!(&mut cost, follow(reference))
            else {
                continue;
            };
            let Some(Op::PutMoved(value, node_value_hash, ..)) =
                merk_ops.get_mut(&reference.new_key)
            else {
                return Err(Error::CorruptedCodeExecution(
                    "a moved reference has no moved put at its new key",
                ))
                .wrap_with_cost(cost);
            };
            let own_value_hash = value_hash(value).unwrap_add_cost(&mut cost);
            *node_value_hash =
                combine_hash(&own_value_hash, &referenced_value_hash).unwrap_add_cost(&mut cost);
        }
        Ok((merk_ops, moved_subtrees)).wrap_with_cost(cost)
    }
}

/// Turn the moves filed at one level into Merk ops on the parent Merk at
/// `path`, given as `(key, new_key)` pairs.
///
/// Each element and its node value hash are read at the old key from the
/// Merk's state before this level applies. A target must be absent unless
/// another move at this level frees it. Both reads retain the nodes they
/// fetch, which applying the moves walks again.
pub(super) fn plan_level_moves<'db, S: NodeStore<'db>>(
    merk: &Merk<S>,
    path: &[Vec<u8>],
    moves: Vec<(Vec<u8>, Vec<u8>)>,
    grove_version: &GroveVersion,
) -> CostResult<PlannedMoves, Error> {
    let mut cost = OperationCost::default();
    let in_tree_type = merk.tree_type;
    let subtree_path = SubtreePath::from(path);
    let freed: HashSet<Vec<u8>> = moves.iter().map(|(key, _)| key.clone()).collect();
    let mut merk_ops: BTreeMap<Vec<u8>, Op> = BTreeMap::new();
    let mut moved_subtrees = Vec::new();
    let mut moved_references = Vec::new();

    for (key, new_key) in moves {
        // Retains the nodes it reads: applying the move walks the same path.
        let stored = cost_return_on_error!(
            &mut cost,
            merk.observe_value_and_value_hash(
                &key,
                Some(&Element::value_defined_cost_for_serialized_value),
                grove_version,
            )
            .map_err(|e| merk_read_error(
                e,
                format!(
                    "unable to read the element to move at key {}",
                    hex::encode(&key)
                )
            ))
        );
        let Some((value, value_hash)) = stored else {
            return Err(Error::PathKeyNotFound(format!(
                "cannot move key {} at path {}: it does not exist",
                hex::encode(&key),
                path.iter().map(hex::encode).collect::<Vec<_>>().join("/"),
            )))
            .wrap_with_cost(cost);
        };
        let element =
            cost_return_on_error_into_no_add!(cost, Element::deserialize(&value, grove_version));
        cost_return_on_error_no_add!(cost, refuse_unmovable(&element, new_key.len() != key.len()));

        if !freed.contains(&new_key) {
            let occupied = cost_return_on_error!(
                &mut cost,
                merk.observe_old_value(
                    &new_key,
                    Some(&Element::value_defined_cost_for_serialized_value),
                    &mut |_, _| {},
                    grove_version,
                )
                .map_err(|e| merk_read_error(
                    e,
                    format!(
                        "unable to check whether the move target {} exists",
                        hex::encode(&new_key)
                    )
                ))
            );
            if occupied {
                return Err(Error::InvalidBatchOperation(
                    "the target of a move already exists; free it by moving its element away in \
                     the same batch, or move through a temporary key",
                ))
                .wrap_with_cost(cost);
            }
        }

        let feature_type =
            cost_return_on_error_into_no_add!(cost, element.get_feature_type(in_tree_type));
        // In a swap or a chain the old key may already hold the element
        // another move brings in; that put stands.
        merk_ops.entry(key.clone()).or_insert(Op::DeleteMoved);
        merk_ops.insert(
            new_key.clone(),
            Op::PutMoved(value, value_hash, key.len() as u32, feature_type),
        );
        let moves_storage = match carried(&element) {
            Carried::Reference(reference_path, max_hop) => {
                moved_references.push(MovedReference {
                    new_key: new_key.clone(),
                    path: reference_path.clone(),
                    max_hop,
                });
                false
            }
            Carried::Tree => true,
            Carried::Value => false,
            // `refuse_unmovable` refused it above.
            Carried::Participant => return Err(participant_refusal()).wrap_with_cost(cost),
        };
        if moves_storage {
            moved_subtrees.push(MovedSubtree {
                from: subtree_path_with_key(&subtree_path, &key),
                to: subtree_path_with_key(&subtree_path, &new_key),
                element,
            });
        }
    }

    Ok(PlannedMoves {
        merk_ops,
        moved_subtrees,
        moved_references,
    })
    .wrap_with_cost(cost)
}

/// What a record copied to a moved tree's new prefix is billed: replaced
/// bytes at its stored size, key and value with their length prefixes, as a
/// write of it would otherwise add. The storage layer checks the value half
/// against the bytes it writes, as for any put.
fn moved_record_cost(prefixed_key_len: u32, value_len: u32) -> KeyValueStorageCost {
    KeyValueStorageCost {
        key_storage_cost: StorageCost {
            replaced_bytes: prefixed_key_len + prefixed_key_len.required_space() as u32,
            ..Default::default()
        },
        value_storage_cost: StorageCost {
            replaced_bytes: value_len + value_len.required_space() as u32,
            ..Default::default()
        },
        new_node: false,
        needs_value_verification: true,
        prepaid: false,
    }
}

/// The length of the subtree prefix a stored key starts with.
const PREFIX_LENGTH: usize = std::mem::size_of::<crate::SubtreePrefix>();

/// What the record under `key` is billed where it lands, at its stored
/// size: its key behind the 32 bytes of the subtree prefix.
fn moved_record_bill(key: &[u8], value: &[u8]) -> KeyValueStorageCost {
    moved_record_cost((PREFIX_LENGTH + key.len()) as u32, value.len() as u32)
}

/// A record under a moved tree that cannot be decoded, at `key` in the
/// namespace of `path`.
fn moved_record_error(path: &[Vec<u8>], key: &[u8], error: impl std::fmt::Display) -> Error {
    Error::CorruptedData(format!(
        "unable to decode the record at key {} under {} while moving it: {error}",
        hex::encode(key),
        path.iter().map(hex::encode).collect::<Vec<_>>().join("/"),
    ))
}

/// Classify a record of a Merk tree the copy moves, at `key` in the
/// namespace of `path` (before the move), by its element's type byte:
/// refuse a backward-reference participant, and a reference stored directly
/// under the moved element that appends its parent's key; hand back a nested
/// tree, as its key and element, for the copy to descend into. The element
/// is decoded only for those two cases.
fn classify_moved_record(
    path: &[Vec<u8>],
    directly_under: bool,
    key: &[u8],
    value: &[u8],
    grove_version: &GroveVersion,
) -> Result<Option<(Vec<u8>, Element)>, Error> {
    let node =
        TreeNode::decode_raw_for_read(value).map_err(|e| moved_record_error(path, key, e))?;
    let element_type = ElementType::from_serialized_value(node.value_as_slice())
        .map_err(|e| moved_record_error(path, key, e))?;
    if element_type.supports_backward_references() {
        return Err(participant_refusal());
    }
    if element_type.is_tree() {
        let child = Element::deserialize(node.value_as_slice(), grove_version)
            .map_err(|e| moved_record_error(path, key, e))?;
        Ok(Some((key.to_vec(), child)))
    } else if directly_under && element_type.is_reference() {
        let reference = Element::deserialize(node.value_as_slice(), grove_version)
            .map_err(|e| moved_record_error(path, key, e))?;
        refuse_parent_key_reference(&reference)?;
        Ok(None)
    } else {
        Ok(None)
    }
}

/// The open scan of a tree the copy moves: whether its records are Merk
/// nodes, and the scan of its namespace. Its paths are the walk's current
/// ones (see [`GroveDb::move_subtree_storage`]).
struct TreeScan<'db, E: Engine> {
    is_merk: bool,
    records: E::SubtreeMove<'db>,
}

impl<E: Engine> GroveDb<E> {
    /// Copy every record of a tree a batch moved from the storage prefixes
    /// under its old path to the ones under its new path, and clear the old
    /// ones: its own namespace, an indexed tree's configured secondary
    /// namespaces, and the same for every tree nested in it, skipping the
    /// namespaces its element shows empty. A Merk record's element is
    /// classified by its type byte (to find nested trees and refuse
    /// backward-reference participants) and decoded only for a nested tree
    /// or a reference directly under the moved element; a non-Merk tree's
    /// records are copied without decoding.
    ///
    /// The walk is depth first: a nested tree is copied when its record is
    /// met, before the scan of its parent goes on. The open scans live on the
    /// heap, one per level of depth, so neither the call stack nor what the
    /// walk holds besides the storage batch grows with the subtree's depth
    /// or width beyond that.
    ///
    /// Reads go through the transaction and see the state from before the
    /// batch; writes stream into `batch` (see the module docs).
    pub(crate) fn move_subtree_storage<'db>(
        &'db self,
        moved: &MovedSubtree,
        transaction: &Transaction<'db, E>,
        batch: &E::Batch,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        let mut cost = OperationCost::default();
        // The paths of the deepest open scan, before and after the move:
        // descending pushes a segment, finishing a nested scan pops it, so
        // the walk holds one pair of paths whatever its depth.
        let mut from = moved.from.clone();
        let mut to = moved.to.clone();
        let mut scans = Vec::new();
        if let Some(scan) = cost_return_on_error!(
            &mut cost,
            self.start_tree_copy(&from, &to, &moved.element, transaction, batch)
        ) {
            scans.push(scan);
        }
        loop {
            // The first scan is the moved element's own namespace.
            let directly_under = scans.len() == 1;
            let Some(TreeScan { is_merk, records }) = scans.last_mut() else {
                return Ok(()).wrap_with_cost(cost);
            };
            let is_merk = *is_merk;
            let copied = cost_return_on_error!(
                &mut cost,
                records.move_next(
                    |key, value| {
                        if is_merk {
                            classify_moved_record(&from, directly_under, key, value, grove_version)
                        } else {
                            Ok(None)
                        }
                    },
                    moved_record_bill,
                )
            );
            match copied {
                // This namespace is done; the scan of its parent goes on.
                None => {
                    scans.pop();
                    if !scans.is_empty() {
                        from.pop();
                        to.pop();
                    }
                }
                Some(None) => {}
                Some(Some((key, child))) => {
                    from.push(key.clone());
                    to.push(key);
                    match cost_return_on_error!(
                        &mut cost,
                        self.start_tree_copy(&from, &to, &child, transaction, batch)
                    ) {
                        Some(scan) => scans.push(scan),
                        None => {
                            from.pop();
                            to.pop();
                        }
                    }
                }
            }
        }
    }

    /// Start copying the tree `element`, at `from` before the move and `to`
    /// after it: copy its configured secondary namespaces, and open the scan
    /// of its own namespace unless its element shows it empty.
    fn start_tree_copy<'a, 'db: 'a>(
        &'db self,
        from: &[Vec<u8>],
        to: &[Vec<u8>],
        element: &Element,
        transaction: &'a Transaction<'db, E>,
        batch: &'a E::Batch,
    ) -> CostResult<Option<TreeScan<'a, E>>, Error> {
        let mut cost = OperationCost::default();
        let is_merk = !element.uses_non_merk_data_storage();
        // A Merk without a root key holds no records; a non-Merk tree's data
        // is there whatever its element says.
        let copies_primary = !is_merk
            || element
                .root_key_and_tree_type()
                .is_some_and(|(root_key, _)| root_key.is_some());
        let secondary_axes: Vec<_> = if element.is_indexed_tree() {
            let axes = cost_return_on_error_no_add!(cost, indexed_element_axes(element));
            axes.into_iter()
                .filter(|(_, root_key)| root_key.is_some())
                .map(|(axis, _)| axis)
                .collect()
        } else {
            Vec::new()
        };
        if !copies_primary && secondary_axes.is_empty() {
            return Ok(None).wrap_with_cost(cost);
        }

        let from_prefix = build_prefix(SubtreePath::from(from)).unwrap_add_cost(&mut cost);
        let to_prefix = build_prefix(SubtreePath::from(to)).unwrap_add_cost(&mut cost);
        for axis in secondary_axes {
            let from_secondary = secondary_prefix_for(&from_prefix, axis_storage_tag(axis))
                .unwrap_add_cost(&mut cost);
            let to_secondary =
                secondary_prefix_for(&to_prefix, axis_storage_tag(axis)).unwrap_add_cost(&mut cost);
            cost_return_on_error!(
                &mut cost,
                self.move_namespace(from_secondary, to_secondary, transaction, batch)
            );
        }
        if !copies_primary {
            return Ok(None).wrap_with_cost(cost);
        }

        let records = self
            .db
            .move_subtree(from_prefix, to_prefix, batch, transaction)
            .unwrap_add_cost(&mut cost);
        Ok(Some(TreeScan { is_merk, records })).wrap_with_cost(cost)
    }

    /// Stream every record of the `from` namespace into the `to` namespace
    /// and delete it from `from`; for namespaces whose records hold nothing
    /// the copy has to look at (indexed secondaries).
    fn move_namespace<'db>(
        &'db self,
        from: crate::SubtreePrefix,
        to: crate::SubtreePrefix,
        transaction: &Transaction<'db, E>,
        batch: &E::Batch,
    ) -> CostResult<(), Error> {
        let mut cost = OperationCost::default();
        let mut records = self
            .db
            .move_subtree(from, to, batch, transaction)
            .unwrap_add_cost(&mut cost);
        loop {
            let moved = cost_return_on_error!(
                &mut cost,
                records.move_next(|_, _| Ok(()), moved_record_bill)
            );
            if moved.is_none() {
                return Ok(()).wrap_with_cost(cost);
            }
        }
    }
}

#[cfg(all(test, grovedb_test_engine))]
mod tests {
    use grovedb_costs::{
        storage_cost::{removal::StorageRemovedBytes::NoStorageRemoval, StorageCost},
        OperationCost,
    };
    use grovedb_path::SubtreePath;
    use grovedb_storage::{RawIterator, Storage, StorageBatch, StorageContext};
    use grovedb_version::version::GroveVersion;
    use integer_encoding::VarInt;

    use super::MovedSubtree;
    use crate::{
        tests::{make_test_grovedb, TEST_LEAF},
        Element,
    };

    #[test]
    fn a_fresh_target_is_checked_on_the_path_the_move_walks() {
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);
        db.insert(
            [TEST_LEAF].as_ref(),
            b"a",
            Element::new_item(vec![1]),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("item");
        let tx = db.start_transaction();
        let merk = db
            .open_transactional_merk_at_path(
                SubtreePath::from([TEST_LEAF].as_ref()),
                &tx,
                None,
                grove_version,
            )
            .unwrap()
            .expect("merk");

        // The root, "a", is loaded when the Merk opens, and "b" would hang
        // off its empty right link: neither the source nor the target needs
        // a storage read.
        let planned = super::plan_level_moves(
            &merk,
            &[TEST_LEAF.to_vec()],
            vec![(b"a".to_vec(), b"b".to_vec())],
            grove_version,
        );
        assert_eq!(planned.cost.seek_count, 0);
        planned.value.expect("plan");
    }

    #[cfg(grovedb_test_engine = "rocksdb")]
    #[test]
    fn a_moved_record_is_billed_exactly() {
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);
        db.insert(
            [TEST_LEAF].as_ref(),
            b"src",
            Element::empty_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("tree");
        for (key, size) in [(b"a".as_slice(), 3usize), (b"bb", 40), (b"ccc", 200)] {
            db.insert(
                [TEST_LEAF, b"src"].as_ref(),
                key,
                Element::new_item(vec![7; size]),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("item");
        }
        let from = vec![TEST_LEAF.to_vec(), b"src".to_vec()];
        let to = vec![TEST_LEAF.to_vec(), b"dst".to_vec()];
        let tx = db.start_transaction();

        // The stored records, as (prefixed key length, value length).
        let records: Vec<(u32, u32)> = {
            let source = db
                .db
                .storage()
                .get_transactional_storage_context(SubtreePath::from(from.as_slice()), None, &tx)
                .unwrap();
            let mut iter = source.raw_iter();
            iter.seek_to_first().unwrap();
            let mut records = Vec::new();
            while iter.valid().unwrap() {
                let key_len = iter.key().unwrap().expect("key").len() as u32;
                let value_len = iter.value().unwrap().expect("value").len() as u32;
                records.push((32 + key_len, value_len));
                iter.next().unwrap();
            }
            records
        };
        assert_eq!(records.len(), 3);
        let element = db
            .get_raw(
                [TEST_LEAF].as_ref().into(),
                b"src",
                Some(&tx),
                grove_version,
            )
            .unwrap()
            .expect("element");

        let batch = StorageBatch::new();
        let copy = db.move_subtree_storage(
            &MovedSubtree {
                from: from.clone(),
                to: to.clone(),
                element,
            },
            &tx,
            &batch,
            grove_version,
        );
        copy.value.expect("copy");
        let prefix_hashes =
            grovedb_storage::prefix::build_prefix(SubtreePath::from(from.as_slice()))
                .cost
                .hash_node_calls
                + grovedb_storage::prefix::build_prefix(SubtreePath::from(to.as_slice()))
                    .cost
                    .hash_node_calls;
        // A seek to start and one per record; the prefixed key is loaded by
        // `valid`, `key` and `value` alike, the value once, and the scan ends
        // on the fixed 288-byte boundary charge.
        assert_eq!(
            copy.cost,
            OperationCost {
                seek_count: 1 + records.len() as u32,
                storage_loaded_bytes: records
                    .iter()
                    .map(|(key, value)| (3 * key + value) as u64)
                    .sum::<u64>()
                    + 288,
                hash_node_calls: prefix_hashes,
                ..Default::default()
            }
        );

        // Each record is billed as replaced at its stored size, key and value
        // with their length prefixes; its delete from the old prefix bills
        // nothing but the write.
        let commit = db.db.storage().commit_multi_context_batch(batch, Some(&tx));
        commit.value.expect("commit");
        assert_eq!(commit.cost.seek_count, 2 * records.len() as u32);
        assert_eq!(
            commit.cost.storage_cost,
            StorageCost {
                added_bytes: 0,
                replaced_bytes: records
                    .iter()
                    .map(|(key, value)| {
                        key + key.required_space() as u32 + value + value.required_space() as u32
                    })
                    .sum(),
                removed_bytes: NoStorageRemoval,
            }
        );
    }
}

/// What a move is charged on the LigninDB engine, which does not copy a
/// moved subtree, held against what the copy is charged on RocksDB.
#[cfg(all(test, feature = "lignin_storage", feature = "rocksdb_storage"))]
mod walked_on_both_engines {
    use grovedb_costs::OperationCost;
    use grovedb_version::version::{GroveVersion, GROVE_VERSIONS};

    use super::MovedSubtree;
    use crate::{
        batch::QualifiedGroveDbOp,
        engine::{Engine, WriteGroup},
        reference_path::ReferencePathType,
        Element, GroveDb, LigninEngine, RocksDbEngine,
    };

    const TOP: &[u8] = b"top";

    fn path(segments: &[&[u8]]) -> Vec<Vec<u8>> {
        segments.iter().map(|segment| segment.to_vec()).collect()
    }

    /// Two trees under `TOP`, `a` and `b`, whose keys meet: items of many
    /// lengths, a reference, a sum tree with sum items, a tree nothing was
    /// written into, and a tree `n` in each with a tree in it.
    fn grove<E: Engine>(db: &GroveDb<E>, version: &GroveVersion) {
        let insert = |at: &[&[u8]], key: &[u8], element: Element| {
            QualifiedGroveDbOp::insert_or_replace_op(path(at), key.to_vec(), element)
        };
        let mut ops = vec![insert(&[], TOP, Element::empty_tree())];
        for (tree, first) in [(b"a".as_slice(), 0u8), (b"b", 3)] {
            ops.push(insert(&[TOP], tree, Element::empty_tree()));
            for n in first..first + 6 {
                let key = [b'k', n];
                let item = Element::new_item(vec![n; 7 + 41 * usize::from(n)]);
                ops.push(insert(&[TOP, tree], &key, item));
                ops.push(insert(
                    &[TOP, tree, b"n"],
                    &key,
                    Element::new_item(vec![n; 9]),
                ));
            }
            ops.push(insert(&[TOP, tree], b"n", Element::empty_tree()));
            ops.push(insert(&[TOP, tree], b"never", Element::empty_tree()));
            ops.push(insert(&[TOP, tree], b"sums", Element::empty_sum_tree()));
            ops.push(insert(
                &[TOP, tree, b"sums"],
                b"one",
                Element::new_sum_item(1),
            ));
            ops.push(insert(
                &[TOP, tree, b"n"],
                b"deeper",
                Element::empty_count_tree(),
            ));
            let deep = Element::new_item(vec![first; 300]);
            ops.push(insert(&[TOP, tree, b"n", b"deeper"], b"deep", deep));
            let target = path(&[TOP, tree, b"n", &[b'k', first]]);
            let reference =
                Element::new_reference(ReferencePathType::AbsolutePathReference(target));
            ops.push(insert(&[TOP, tree], b"reference", reference));
        }
        (db.apply_batch(ops, None, None, version).unwrap()).expect("a grove");
    }

    /// The costs of the storage step of each move of `moves`, staged in
    /// one batch, and of settling that batch: what is charged at once, and
    /// what is charged once the batch is applied.
    fn costs<E: Engine>(moves: &[(&[u8], &[u8])], version: &GroveVersion) -> Vec<OperationCost> {
        let dir = tempfile::tempdir().expect("a directory");
        let db = GroveDb::<E>::open_with_engine(dir.path()).expect("a database");
        grove(&db, version);
        let transaction = db.start_transaction();
        let batch = E::Batch::default();
        let mut costs = Vec::new();
        for &(from, to) in moves {
            let element = db.get_raw([TOP].as_ref().into(), from, Some(&transaction), version);
            let moved = MovedSubtree {
                from: path(&[TOP, from]),
                to: path(&[TOP, to]),
                element: element.unwrap().expect("the tree that is moved"),
            };
            let walked = db.move_subtree_storage(&moved, &transaction, &batch, version);
            costs.push(walked.cost.clone());
            walked.unwrap().expect("a walk");
        }
        let mut group = E::WriteGroup::default();
        let settled = db.engine().settle_batch(&mut group, batch);
        costs.push(settled.cost.clone());
        settled.unwrap().expect("a batch that is settled");
        costs.push(group.pending_cost().clone());
        costs
    }

    fn charged_alike(moves: &[(&[u8], &[u8])]) {
        for version in &GROVE_VERSIONS[3..] {
            let copied = costs::<RocksDbEngine>(moves, version);
            let walked = costs::<LigninEngine>(moves, version);
            assert_eq!(walked, copied, "grove version {}", version.protocol_version);
            // The walk read records, and the batch is charged for them.
            let (walk, pending) = (&copied[0], copied.last().expect("a cost"));
            assert!(walk.seek_count > 20, "{walk:?}");
            assert!(walk.storage_loaded_bytes > 3000, "{walk:?}");
            assert!(pending.storage_cost.replaced_bytes > 3000, "{pending:?}");
        }
    }

    #[test]
    fn a_moved_tree_is_charged_what_its_copy_is() {
        charged_alike(&[(b"a", b"c")]);
    }

    /// In a swap a record that one move leaves and the other lands on is
    /// charged for the put alone, as a storage batch holds one write for
    /// its key.
    #[test]
    fn a_swap_is_charged_what_its_copies_are() {
        charged_alike(&[(b"a", b"b"), (b"b", b"a")]);
        // The puts stand against the deletes of the keys that meet: the
        // swap is charged fewer seeks than its two moves alone.
        let version = &GROVE_VERSIONS[4];
        let seeks = |moves: &[(&[u8], &[u8])]| {
            let costs = costs::<LigninEngine>(moves, version);
            costs[costs.len() - 2].seek_count
        };
        let apart = seeks(&[(b"a", b"c")]) + seeks(&[(b"b", b"d")]);
        assert!(seeks(&[(b"a", b"b"), (b"b", b"a")]) < apart);
    }

    #[test]
    fn a_chain_is_charged_what_its_copies_are() {
        charged_alike(&[(b"a", b"b"), (b"b", b"c")]);
    }
}
