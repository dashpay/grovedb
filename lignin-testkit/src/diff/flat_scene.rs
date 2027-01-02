//! A scene of trees that keep flat records and have keyed children, which
//! no workload makes: a stream of its own that a case can take beside
//! the streams of its workloads ([`Shape::flat_scenes`](super::case::Shape)).
//!
//! # What the stream makes
//!
//! Under a root key of its own ([`ROOT`]) the stream goes through rounds,
//! each with one tree under a key of its own, right under the root key
//! or, in the round that moves the tree above it, in a tree of nodes
//! there:
//!
//! - **The tree** is of a kind that keeps flat records, drawn of those
//!   the grove version has, with no record of its own or with one to
//!   three.
//! - **Its keyed children** are one of [`Children`]: none, one, several,
//!   some of them deleted again, all of them deleted again, or a child
//!   tree with an item below it. A child is put by a direct insert under
//!   a key of five bytes, which no tree writes a record of its own
//!   under, sometimes one more by a batch; the first child of a round
//!   of the switch below is under another key. It is deleted by a batch,
//!   sometimes after a direct delete, and a child tree is put with the
//!   item below it by one batch: GroveDB takes no direct delete of a
//!   child and no element below a child tree that stands, on any grove
//!   version, and on those that take no operation of a batch below
//!   such a tree a tree has no child that was deleted again and no
//!   child tree with an item.
//! - **The set-up** is left in the block, or committed, or made after a
//!   savepoint or inside an undo scope that is rolled back, and then
//!   made again ([`Standing`]).
//! - **One act** of [`Act`] follows: an append with the typed reads of
//!   the tree; a clear; a move by a batch, of the tree and of the tree
//!   above it; a flat drop;
//!   an item, a tree or a tree of its own kind written over it; a tree
//!   of another type that keeps flat records written over it, which is
//!   one of another kind or one of its own kind with another parameter;
//!   a delete by a batch; a dump; a dump that is loaded into an empty
//!   tree of its kind beside it. One time in six the act is made after
//!   a savepoint or inside an undo scope, rolled back, looked at, and
//!   made again.
//! - **Afterwards** come looks at the tree (`looks`), an append where
//!   a tree stands, and where the tree is gone, sometimes, a tree at
//!   the key again with a child and an append; then a commit and the
//!   looks again. A tree is made again at the key of a flat drop only
//!   after the drain of the drop.
//!
//! A stream has one round for every act with every state of the
//! children, in an order of its own; the rounds of a tree of another
//! type written over the tree are in a stream that is the last of its
//! case alone, and are dealt apart from the others ([`stream`]). A
//! range of the children is read as rows ([`Read::Rows`]), which
//! GroveDB proves nothing of.
//!
//! A tree of another type is written over the tree by a batch. A
//! direct insert replaces no tree as the workload applies it
//! ([`INSERT_OPTIONS`](crate::workload::apply::INSERT_OPTIONS)):
//! GroveDB refuses it on both engines, and nothing is written. In a
//! round whose tree is not cleared at the end of its set-up, one time
//! in three such an insert of the tree comes right before the batch.
//!
//! With a switch of the shape that is off by default
//! ([`Shape::flat_under_record_keys`](super::case::Shape)) a stream
//! also has rounds of a tree whose first child is under a key that the
//! tree writes a record of its own under (`zoo::record_keys`): one for
//! every act with every state in which the tree got a child, dealt
//! apart from the seed, so that a stream without the switch is the
//! stream it was. A run has them only where its candidate is the writer
//! that keeps nothing, and no family is named for them: every answer
//! has to be the reference's.
//!
//! A case that keeps the contract of a put
//! ([`Shape::keeps_the_put_contract`](super::case::Shape)) leaves out
//! a put over a tree that holds elements, and a tree that keeps flat
//! records holds elements where its element counts a record or where
//! it has a keyed child. Such a case makes the put over a tree that
//! was never written into. So each of the two acts has one more round
//! in such a stream, over a tree with no child whose records are
//! cleared as the last operation of its set-up: on grove versions 4
//! and 5 a clear resets the count in the tree's element, and the case
//! makes the put. On grove versions 1 to 3 a clear writes nothing
//! above the tree, the element keeps its count, and the put is left
//! out.
//!
//! The rounds at which a case can end come last, and only in a stream
//! that is the last of its case ([`Placing::Last`]): a flat drop, whose
//! tree answers by its drain until then; an element written over the
//! tree; a delete of it by a batch; and under a tree with children a
//! move of it and a load of its dump ([`ends_cases`]; the families of a
//! dropped tree and of an element written over a tree,
//! [`Family::AppendedOverKeptRecords`](super::families::Family),
//! [`Family::MovedFlatHost`](super::families::Family),
//! [`Family::LoadedBesideNodes`](super::families::Family)). A case
//! that ends at one comes to no round after it, so each stream has
//! them in an order of its own. Of those rounds, one in four whose
//! tree has a child tree with an item puts a second child beside it,
//! at which a case can end as well
//! ([`Family::ChildBesideAChildTree`](super::families::Family)). Of the
//! rounds whose tree has a child tree with an item and whose act leaves
//! the tree standing (an append, a clear, a dump, a tree of its own
//! kind written over it), one in two puts an item at the key of the
//! child tree after the act: what the child tree held is a place of an
//! element written over a tree.
//!
//! # The rounds one by one
//!
//! A caller that puts the rounds into an order of its own, as the
//! engine crash campaign does ([`crate::crash::engine`]), takes them
//! from [`rounds`]: one for every act with every state of the
//! children, each with where its act is among its operations. They are
//! dealt apart, from the seed, and no stream of a case has them.
//!
//! # What a run counts
//!
//! A run follows what the operations that the reference took made of
//! every tree of the scene ([`Watch`]): whether a tree stands at a key,
//! which children were put under it and which deleted again, whether a
//! child tree holds something, and how the set-up stands. At each act
//! that the reference takes it counts the act by the state of the
//! children and by the standing of the set-up ([`Counts`]). A delete of
//! a child leaves its record readable, so the state is by the
//! operations that were taken and not by a read of the tree.

use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

use grovedb::Element;
use grovedb_costs::OperationCost;
use grovedb_merk::{element::tree_type::ElementTreeTypeExtensions, TreeType};

use grovedb_version::version::GroveVersion;

use super::{
    families::Answer,
    scenes::Placing,
    state::{a_record_that_is_no_node_is_under, node_keys_below, node_keys_under},
};
use crate::{
    golden::{
        run::Runner,
        step::{Field, Outcome, Step, Value},
    },
    workload::{
        zoo::{
            append_entry, append_reads, append_tree_kinds,
            append_tree_kinds_with_another_parameter, appends_by_a_batch_alone, is_made_once,
            record_keys, AppendKind,
        },
        BatchOp, Db, Features, Fetch, Op, Path, Query, QueryItem, Read, Rng, StreamEngine,
        TransactionOp, TreeRead, Tx, Write,
    },
};

const FLAT: u64 = 0x666c_6174;

/// The root key of the scene.
pub const ROOT: &[u8] = b"flat-records-with-keyed-children";

/// What a recipe calls the stream of the scene.
pub const NAME: &str = "scene-flat-records";

/// The keys of the children of a tree. No tree writes a record of its
/// own under a key of five bytes. A round whose first child is under a
/// key of a record of its tree has that key in place of the first.
const CHILDREN: [&[u8; 5]; 4] = [b"key-0", b"key-1", b"key-2", b"key-3"];

/// The key of the item below a child tree.
const BELOW: &[u8] = b"below";

/// What is done to a tree of the scene.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Act {
    /// An append.
    Append,
    /// A clear of the tree.
    Clear,
    /// A move of the tree to another key, by a batch.
    Move,
    /// A move of the tree above the tree to another key, by a batch.
    MoveAbove,
    /// A flat drop of the tree.
    Drop,
    /// An item written over the tree.
    ItemOver,
    /// A tree of nodes written over the tree.
    TreeOver,
    /// A tree of its own kind written over the tree.
    SameKindOver,
    /// A delete of the tree by a batch.
    BatchDelete,
    /// A dump of the tree.
    Dump,
    /// A dump of the tree that is loaded into a tree beside it.
    Load,
    /// A tree of another kind that keeps flat records written over the
    /// tree.
    OtherKindOver,
    /// A tree of its own kind with another parameter written over the
    /// tree.
    OtherParameterOver,
}

impl Act {
    /// Every act.
    pub const ALL: [Act; 13] = [
        Act::Append,
        Act::Clear,
        Act::Move,
        Act::MoveAbove,
        Act::Drop,
        Act::ItemOver,
        Act::TreeOver,
        Act::SameKindOver,
        Act::BatchDelete,
        Act::Dump,
        Act::Load,
        Act::OtherKindOver,
        Act::OtherParameterOver,
    ];

    /// The acts that write a tree which keeps flat records over a tree
    /// of another type. A stream deals them apart from the others
    /// ([`stream`]).
    pub const OVER_ANOTHER_TYPE: [Act; 2] = [Act::OtherKindOver, Act::OtherParameterOver];

    /// The name of the act in a report.
    pub fn name(self) -> &'static str {
        match self {
            Act::Append => "append",
            Act::Clear => "clear",
            Act::Move => "move",
            Act::MoveAbove => "move of the tree above",
            Act::Drop => "flat drop",
            Act::ItemOver => "item over it",
            Act::TreeOver => "tree over it",
            Act::SameKindOver => "its own kind over it",
            Act::BatchDelete => "delete by a batch",
            Act::Dump => "dump",
            Act::Load => "dump and load",
            Act::OtherKindOver => "another kind that keeps flat records over it",
            Act::OtherParameterOver => "its own kind with another parameter over it",
        }
    }

    fn index(self) -> usize {
        Act::ALL
            .iter()
            .position(|act| *act == self)
            .expect("every act is listed")
    }

    /// Whether a grove version with `features` has the act.
    fn is_for(self, features: &Features) -> bool {
        match self {
            Act::Move | Act::MoveAbove => features.move_element,
            Act::Drop => features.flat_drop,
            _ => true,
        }
    }
}

/// The keyed children of a tree of the scene.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Children {
    /// None was put.
    None,
    /// One.
    One,
    /// Two or more.
    Several,
    /// Some were deleted again, and one at least was not.
    SomeDeleted,
    /// Every one was deleted again.
    AllDeleted,
    /// A child tree with an item below it.
    TreeWithAnItem,
}

impl Children {
    /// Every state.
    pub const ALL: [Children; 6] = [
        Children::None,
        Children::One,
        Children::Several,
        Children::SomeDeleted,
        Children::AllDeleted,
        Children::TreeWithAnItem,
    ];

    /// The states in which the tree got a child.
    pub const WITH_A_CHILD: [Children; 5] = [
        Children::One,
        Children::Several,
        Children::SomeDeleted,
        Children::AllDeleted,
        Children::TreeWithAnItem,
    ];

    /// The name of the state in a report.
    pub fn name(self) -> &'static str {
        match self {
            Children::None => "none",
            Children::One => "one",
            Children::Several => "several",
            Children::SomeDeleted => "some deleted",
            Children::AllDeleted => "all deleted",
            Children::TreeWithAnItem => "a tree with an item",
        }
    }

    fn index(self) -> usize {
        Children::ALL
            .iter()
            .position(|children| *children == self)
            .expect("every state is listed")
    }
}

/// How the set-up of a tree stands where an act comes to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Standing {
    /// The block holds a write of it that is not committed.
    InTheBlock,
    /// Committed.
    Committed,
    /// A rollback took the tree away, and it was made again.
    MadeAgain,
}

impl Standing {
    /// Every standing.
    pub const ALL: [Standing; 3] = [
        Standing::InTheBlock,
        Standing::Committed,
        Standing::MadeAgain,
    ];

    /// The name of the standing in a report.
    pub fn name(self) -> &'static str {
        match self {
            Standing::InTheBlock => "in the block",
            Standing::Committed => "committed",
            Standing::MadeAgain => "rolled back and made again",
        }
    }

    fn index(self) -> usize {
        Standing::ALL
            .iter()
            .position(|standing| *standing == self)
            .expect("every standing is listed")
    }
}

/// Whether a case of `seed` takes the scene, where `taken` of `out_of`
/// cases do, and where its stream goes: drawn from the seed apart from
/// everything else of the case, so a case that takes none is the case
/// it was before there was the scene. The place and the seed of the
/// stream do not depend on how many cases take it: a case that takes
/// the scene is the same case under every such share.
pub fn draw(seed: u64, taken: u64, out_of: u64) -> Option<(Placing, u64)> {
    if !Rng::derive(seed, FLAT, 0).chance(taken, out_of.max(1)) {
        return None;
    }
    let mut rng = Rng::derive(seed, FLAT, 1);
    // Last one time in two: only there a stream has its moves and
    // loads of a tree with children.
    let placing = [Placing::Last, Placing::Last, Placing::First, Placing::Dealt][rng.index(4)];
    Some((placing, rng.next_u64()))
}

fn root() -> Path {
    vec![ROOT.to_vec()]
}

fn insert(path: &Path, key: &[u8], element: Element) -> Op {
    Op::Write(Write::Insert {
        path: path.clone(),
        key: key.to_vec(),
        element,
    })
}

fn step(step: TransactionOp) -> Op {
    Op::Transaction(step)
}

/// `count` appends to the tree of `kind` at `tree`: by a batch for a
/// kind that takes an entry by a batch alone, and else one time in four.
pub(super) fn appends(ops: &mut Vec<Op>, rng: &mut Rng, kind: AppendKind, tree: &Path, count: u64) {
    for _ in 0..count {
        let entry = append_entry(kind, rng);
        let path = tree.clone();
        if appends_by_a_batch_alone(kind) || rng.chance(1, 4) {
            ops.push(Op::Batch(vec![BatchOp::Append { path, entry }]));
        } else {
            ops.push(Op::Write(Write::Append { path, entry }));
        }
    }
}

/// Every element in `path` as stored, as rows, which nothing is proved
/// of.
fn rows(path: &Path, limit: Option<u16>) -> Op {
    let query = Query {
        path: path.clone(),
        items: vec![QueryItem::RangeFull],
        subquery_path: None,
        subquery_all: false,
        limit,
        left_to_right: true,
        raw: true,
    };
    Op::Read(Read::Rows {
        query: Box::new(query.to_path_query()),
        raw: true,
    })
}

/// The looks at the tree of `kind` under `key` in `above`: its element by each way
/// of reading one key, whether it is empty, a child and the item below
/// a child tree by key, a range of its children and one of the trees
/// of the scene, and its typed reads. One of them, drawn first, is
/// taken in any case, and each of the others with one chance in two.
fn looks(
    ops: &mut Vec<Op>,
    rng: &mut Rng,
    kind: AppendKind,
    above: &Path,
    key: &[u8],
    first: &[u8],
) {
    let (above, tree) = (above.clone(), joined(above, key));
    let read = |path: &Path, key: &[u8]| (path.clone(), key.to_vec());
    let get = |(path, key)| Op::Read(Read::Get { path, key });
    let has = |(path, key)| Op::Read(Read::HasRaw { path, key });
    let fetch = |(path, key), fetch, cache| {
        Op::Read(Read::Fetch {
            path,
            key,
            fetch,
            cache,
        })
    };
    let child = joined(&tree, first);
    let mut reads = vec![
        get(read(&above, key)),
        has(read(&above, key)),
        fetch(read(&above, key), Fetch::Raw, false),
        fetch(read(&above, key), Fetch::RawOptional, true),
        Op::Read(Read::IsEmptyTree { path: tree.clone() }),
        has(read(&tree, first)),
        get(read(&tree, first)),
        fetch(read(&tree, CHILDREN[1]), Fetch::Raw, true),
        has(read(&tree, CHILDREN[3])),
        get(read(&child, BELOW)),
        rows(&tree, None),
        rows(&above, Some(16)),
    ];
    reads.extend(append_reads(kind, &tree));
    let sure = rng.index(reads.len());
    for (at, read) in reads.into_iter().enumerate() {
        if at == sure || rng.chance(1, 2) {
            ops.push(read);
        }
    }
}

fn joined(path: &Path, key: &[u8]) -> Path {
    let mut joined = path.clone();
    joined.push(key.to_vec());
    joined
}

/// The operations that put the children of `state` under the tree at
/// `tree`, the first of them under the key `first`. With `beside`, a
/// child tree with an item gets a second child beside it.
fn children(
    ops: &mut Vec<Op>,
    rng: &mut Rng,
    tree: &Path,
    state: Children,
    beside: bool,
    first: &[u8],
) {
    let keys: [&[u8]; 4] = [first, CHILDREN[1], CHILDREN[2], CHILDREN[3]];
    let item = |rng: &mut Rng| Element::new_item(rng.bytes(6));
    let put = match state {
        Children::None => 0,
        Children::One => 1,
        Children::Several | Children::SomeDeleted => rng.between(2, 3) as usize,
        Children::AllDeleted => rng.between(1, 3) as usize,
        Children::TreeWithAnItem => 1,
    };
    for (number, key) in keys.iter().take(put).enumerate() {
        match (state, number) {
            // The child tree and the item below it, by one batch.
            (Children::TreeWithAnItem, 0) => ops.push(Op::Batch(vec![
                BatchOp::InsertOrReplace {
                    path: tree.clone(),
                    key: key.to_vec(),
                    element: Element::empty_tree(),
                },
                BatchOp::InsertOrReplace {
                    path: joined(tree, key),
                    key: BELOW.to_vec(),
                    element: item(rng),
                },
            ])),
            _ => ops.push(insert(tree, key, item(rng))),
        }
    }
    if state == Children::TreeWithAnItem && beside {
        ops.push(insert(tree, CHILDREN[1], item(rng)));
    }
    // One more by a batch.
    if matches!(state, Children::Several | Children::SomeDeleted) && rng.chance(1, 4) {
        ops.push(Op::Batch(vec![BatchOp::InsertOrReplace {
            path: tree.clone(),
            key: CHILDREN[3].to_vec(),
            element: item(rng),
        }]));
    }
    let deleted = match state {
        Children::SomeDeleted => 1,
        Children::AllDeleted => put,
        _ => 0,
    };
    for key in keys.iter().take(deleted) {
        let (path, key) = (tree.clone(), key.to_vec());
        if rng.chance(1, 4) {
            ops.push(Op::Write(Write::Delete {
                path: path.clone(),
                key: key.clone(),
            }));
        }
        ops.push(Op::Batch(vec![BatchOp::Delete { path, key }]));
    }
}

/// `ops` between a mark and a rollback to it, by a savepoint or by an
/// undo scope.
fn rolled_back(ops: &[Op], rng: &mut Rng) -> Vec<Op> {
    let (mark, back) = match rng.chance(1, 2) {
        true => (
            TransactionOp::SetSavepoint,
            TransactionOp::RollbackToSavepoint,
        ),
        false => (
            TransactionOp::BeginUndoScope,
            TransactionOp::RollbackUndoScope,
        ),
    };
    let mut rolled_back = vec![step(mark)];
    rolled_back.extend(ops.iter().cloned());
    rolled_back.push(step(back));
    rolled_back
}

/// Whether a case can end at the round of `act` on a tree with the
/// children of `state`, at an answer of an open difference: a flat
/// drop; an element written over the tree, which had a record of its
/// own or a child; a delete of it by a batch, after which a tree made
/// again at its key can be refused an append; and with a child under
/// the tree a move of it and a load of its dump.
pub fn ends_cases(act: Act, state: Children) -> bool {
    match act {
        Act::Drop | Act::ItemOver | Act::TreeOver | Act::SameKindOver | Act::BatchDelete => true,
        Act::OtherKindOver | Act::OtherParameterOver => true,
        Act::Move | Act::Load => state != Children::None,
        Act::Append | Act::Clear | Act::MoveAbove | Act::Dump => false,
    }
}

/// The stream of one round alone, after the root key of the scene: a
/// tree with the children of `state` and, with `with_records`, records
/// of its own, set up as `standing` says, `act`, and what comes
/// afterwards. None for an act that a grove version with `features`
/// does not have.
pub fn round_of(
    seed: u64,
    features: &Features,
    (act, state, standing): (Act, Children, Standing),
    with_records: bool,
) -> Option<Vec<Op>> {
    let set_up = SetUp {
        act,
        state,
        standing: Some(standing),
        with_records: Some(with_records),
        beside: false,
        over: false,
        cleared: false,
        under_a_record: false,
    };
    round_alone(seed, features, set_up, None)
}

/// For each kind of tree that keeps flat records which `features` has:
/// the operations that make one under the root of the scene, append
/// `appends` entries to it by batches, remove it by a batch's plain
/// delete and make it again; and each of its typed reads, of which a
/// case takes one as its last operation.
pub fn made_again_and_read(
    seed: u64,
    features: &Features,
    appends: usize,
) -> Vec<(Vec<Op>, Vec<Op>)> {
    let mut rng = Rng::derive(seed, FLAT, 5);
    let kinds = append_tree_kinds(features.private_document_store);
    let made = |(at, (_, element, kind)): (usize, (&str, Element, AppendKind))| {
        let key = [b't', at as u8];
        let tree: Path = vec![ROOT.to_vec(), key.to_vec()];
        let mut ops = vec![
            insert(&Vec::new(), ROOT, Element::empty_tree()),
            insert(&root(), &key, element.clone()),
        ];
        for _ in 0..appends {
            let entry = append_entry(kind, &mut rng);
            let path = tree.clone();
            ops.push(Op::Batch(vec![BatchOp::Append { path, entry }]));
        }
        ops.push(Op::Batch(vec![BatchOp::Delete {
            path: root(),
            key: key.to_vec(),
        }]));
        ops.push(insert(&root(), &key, element));
        (ops, append_reads(kind, &tree))
    };
    kinds.into_iter().enumerate().map(made).collect()
}

/// The stream of one round alone, as [`round_of`] makes it for a tree
/// with a child tree that holds an item, in which a second child is put
/// beside the child tree before `act`.
pub fn round_with_a_child_beside(
    seed: u64,
    features: &Features,
    (act, standing): (Act, Standing),
    with_records: bool,
) -> Option<Vec<Op>> {
    let set_up = SetUp {
        act,
        state: Children::TreeWithAnItem,
        standing: Some(standing),
        with_records: Some(with_records),
        beside: true,
        over: false,
        cleared: false,
        under_a_record: false,
    };
    round_alone(seed, features, set_up, None)
}

/// The stream of one round alone, as [`round_of`] makes it for a tree
/// with a child tree that holds an item, in which an item is put at the
/// key of the child tree after `act`: an act that leaves the tree
/// standing ([`Act::Append`], [`Act::Clear`], [`Act::Dump`],
/// [`Act::SameKindOver`]).
pub fn round_with_an_item_over_the_child_tree(
    seed: u64,
    features: &Features,
    (act, standing): (Act, Standing),
    with_records: bool,
) -> Option<Vec<Op>> {
    let set_up = SetUp {
        act,
        state: Children::TreeWithAnItem,
        standing: Some(standing),
        with_records: Some(with_records),
        beside: false,
        over: true,
        cleared: false,
        under_a_record: false,
    };
    round_alone(seed, features, set_up, None)
}

/// The stream of one round alone, as [`round_of`] makes it for one of
/// the acts that write a tree of another type over the tree
/// ([`Act::OVER_ANOTHER_TYPE`]), on a tree with no child and with
/// records of its own that is cleared at the end of its set-up: the act
/// is made by a batch. None for another act.
pub fn round_over_a_cleared_tree(
    seed: u64,
    features: &Features,
    (act, standing): (Act, Standing),
) -> Option<Vec<Op>> {
    let set_up = SetUp {
        act,
        state: Children::None,
        standing: Some(standing),
        with_records: Some(true),
        beside: false,
        over: false,
        cleared: true,
        under_a_record: false,
    };
    match Act::OVER_ANOTHER_TYPE.contains(&act) {
        true => round_alone(seed, features, set_up, None),
        false => None,
    }
}

/// The stream of [`round_of`] for one of the acts that write a tree of
/// another type over the tree ([`Act::OVER_ANOTHER_TYPE`]), with the
/// trees of pair `pair` of the act ([`pairs_of_another_type`]) in place
/// of the pair that the seed draws. None for another act, and for a
/// pair that the act does not have.
pub fn round_of_a_pair(
    seed: u64,
    features: &Features,
    (act, state, standing): (Act, Children, Standing),
    with_records: bool,
    pair: usize,
) -> Option<Vec<Op>> {
    let set_up = SetUp {
        act,
        state,
        standing: Some(standing),
        with_records: Some(with_records),
        beside: false,
        over: false,
        cleared: false,
        under_a_record: false,
    };
    match Act::OVER_ANOTHER_TYPE.contains(&act) {
        true => round_alone(seed, features, set_up, Some(pair)),
        false => None,
    }
}

/// The stream of [`round_over_a_cleared_tree`] with the trees of pair
/// `pair` of the act ([`pairs_of_another_type`]) in place of the pair
/// that the seed draws. None for another act, and for a pair that the
/// act does not have.
pub fn round_over_a_cleared_tree_of_a_pair(
    seed: u64,
    features: &Features,
    (act, standing): (Act, Standing),
    pair: usize,
) -> Option<Vec<Op>> {
    let set_up = SetUp {
        act,
        state: Children::None,
        standing: Some(standing),
        with_records: Some(true),
        beside: false,
        over: false,
        cleared: true,
        under_a_record: false,
    };
    match Act::OVER_ANOTHER_TYPE.contains(&act) {
        true => round_alone(seed, features, set_up, Some(pair)),
        false => None,
    }
}

/// The stream of the one round of `set_up`, after the root key of the
/// scene. An act that writes a tree of another type over the tree has
/// the trees of pair `pair` of the act where one is named, and the pair
/// that the seed draws where none is. Either way the pair is drawn, so
/// the generator stands after the choice of the trees where it stands
/// with the drawn pair; what the round draws from there on goes by the
/// kinds of its trees. None for an act that a grove version with
/// `features` does not have, and for a pair that the act does not have.
fn round_alone(
    seed: u64,
    features: &Features,
    set_up: SetUp,
    pair: Option<usize>,
) -> Option<Vec<Op>> {
    if !set_up.act.is_for(features) {
        return None;
    }
    let mut rng = Rng::derive(seed, FLAT, 3);
    let (element, kind, other) = match Act::OVER_ANOTHER_TYPE.contains(&set_up.act) {
        true => {
            let drawn = of_another_type(&mut rng, features, set_up.act);
            let (element, kind, other) = match pair {
                Some(pair) => (trees_of_another_type(features, set_up.act).get(pair)).cloned()?,
                None => drawn,
            };
            (element, kind, Some(other))
        }
        false => {
            let kinds = append_tree_kinds(features.private_document_store);
            let (_, element, kind) = kinds[rng.index(kinds.len())].clone();
            (element, kind, None)
        }
    };
    let mut ops = vec![insert(&Vec::new(), ROOT, Element::empty_tree()), Op::Commit];
    round(&mut ops, &mut rng, 0, set_up, element, kind, other);
    Some(ops)
}

/// A tree that keeps flat records with its kind, and the tree that an
/// act writes over it with its kind.
type Pair = (Element, AppendKind, (Element, AppendKind));

/// The pairs of trees that an act which writes a tree of another type
/// over the tree has on a grove version with `features`
/// ([`Act::OVER_ANOTHER_TYPE`]), every one once. The tree that the act
/// writes is of another kind that keeps flat records, or of the first
/// tree's kind with another parameter; the first tree is then of a kind
/// whose type has a parameter. A tree of a kind that GroveDB makes once
/// (`zoo::is_made_once`) is written over no tree: both engines refuse
/// the batch, so it is the second tree of no pair. Another act has
/// none.
fn trees_of_another_type(features: &Features, act: Act) -> Vec<Pair> {
    let mut pairs = match act {
        Act::OtherParameterOver => {
            let kinds = append_tree_kinds_with_another_parameter(features.private_document_store);
            let pair = |(element, other, kind): (Element, Element, AppendKind)| {
                (element, kind, (other, kind))
            };
            kinds.into_iter().map(pair).collect()
        }
        Act::OtherKindOver => {
            let kinds = append_tree_kinds(features.private_document_store);
            let mut pairs = Vec::new();
            for (at, (_, element, kind)) in kinds.iter().enumerate() {
                for step in 1..kinds.len() {
                    let (_, other, other_kind) = kinds[(at + step) % kinds.len()].clone();
                    pairs.push((element.clone(), *kind, (other, other_kind)));
                }
            }
            pairs
        }
        _ => Vec::new(),
    };
    pairs.retain(|(_, _, (_, written))| !is_made_once(*written));
    pairs
}

/// What the workload calls the kinds of each of those pairs, in their
/// order: the kind of the tree, and the kind of the tree that the act
/// writes over it.
pub fn pairs_of_another_type(features: &Features, act: Act) -> Vec<(&'static str, &'static str)> {
    let kinds = append_tree_kinds(features.private_document_store);
    let name = |kind: AppendKind| {
        let named = kinds.iter().find(|(_, _, its)| *its == kind);
        named.map_or("", |(name, ..)| *name)
    };
    trees_of_another_type(features, act)
        .into_iter()
        .map(|(_, kind, (_, other))| (name(kind), name(other)))
        .collect()
}

/// One of those pairs, drawn from `rng`.
fn of_another_type(rng: &mut Rng, features: &Features, act: Act) -> Pair {
    let pairs = trees_of_another_type(features, act);
    pairs[rng.index(pairs.len())].clone()
}

/// The stream of the scene for `seed` on a grove version with
/// `features`. With `last`, the stream is the last of its case and has
/// the rounds at which a case can end ([`ends_cases`]), after the
/// others.
pub fn stream(seed: u64, features: &Features, last: bool) -> Vec<Op> {
    dealt_stream(seed, features, last, false).0
}

/// The stream of [`stream`] with, among its rounds, the rounds of a
/// tree whose first child is under a key that the tree writes a record
/// of its own under: one for every act with every state of the
/// children in which the tree got a child ([`Children::WITH_A_CHILD`]).
/// They are dealt apart, from the seed, so every other round is the
/// round of [`stream`], in its order.
pub fn stream_with_children_under_record_keys(
    seed: u64,
    features: &Features,
    last: bool,
) -> Vec<Op> {
    dealt_stream(seed, features, last, true).0
}

/// The stream of one round alone, as [`round_of`] makes it, on a tree
/// whose first child is under a key that the tree writes a record of
/// its own under. None for an act that a grove version with `features`
/// does not have.
pub fn round_with_a_child_under_a_record_key(
    seed: u64,
    features: &Features,
    (act, state, standing): (Act, Children, Standing),
    with_records: bool,
) -> Option<Vec<Op>> {
    let set_up = SetUp {
        act,
        state,
        standing: Some(standing),
        with_records: Some(with_records),
        beside: false,
        over: false,
        cleared: false,
        under_a_record: true,
    };
    round_alone(seed, features, set_up, None)
}

/// One round of the scene by itself, for a caller that puts the rounds
/// into an order of its own ([`rounds`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Round {
    /// The act of the round.
    pub act: Act,
    /// The children of its tree.
    pub state: Children,
    /// Its operations.
    pub ops: Vec<Op>,
    /// Where among them the act is, as it is made for good: a round
    /// that rolls its act back has made it once before.
    pub acted: Range<usize>,
}

/// The operations that the rounds of [`rounds`] come after: the tree
/// under the root key of the scene, committed.
pub fn opening() -> Vec<Op> {
    vec![insert(&Vec::new(), ROOT, Element::empty_tree()), Op::Commit]
}

/// The rounds of the scene one by one, for a caller that puts them
/// into an order of its own after [`opening`]: one for every act that
/// a grove version with `features` has, with every state of the
/// children. Each is under keys of its own and is made as a round of
/// [`stream`] is, with what the seed draws for it. They are dealt
/// apart, from the seed, and no stream of a case holds them.
pub fn rounds(seed: u64, features: &Features) -> Vec<Round> {
    let mut rng = Rng::derive(seed, FLAT, 8);
    let mut rounds = Vec::new();
    for act in Act::ALL.into_iter().filter(|act| act.is_for(features)) {
        for state in Children::ALL {
            let (element, kind, other) = match Act::OVER_ANOTHER_TYPE.contains(&act) {
                true => {
                    let (element, kind, other) = of_another_type(&mut rng, features, act);
                    (element, kind, Some(other))
                }
                false => {
                    let kinds = append_tree_kinds(features.private_document_store);
                    let (_, element, kind) = kinds[rng.index(kinds.len())].clone();
                    (element, kind, None)
                }
            };
            let set_up = SetUp {
                act,
                state,
                standing: None,
                with_records: None,
                beside: false,
                over: false,
                cleared: false,
                under_a_record: false,
            };
            let mut ops = Vec::new();
            let number = rounds.len() as u16;
            let acted = round(&mut ops, &mut rng, number, set_up, element, kind, other);
            rounds.push(Round {
                act,
                state,
                ops,
                acted,
            });
        }
    }
    rounds
}

/// How many rounds of a stream put a second child beside a child tree
/// with an item, and how many put an item at the key of such a child
/// tree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Dealt {
    beside: usize,
    over: usize,
}

/// The stream of [`stream`], with what it dealt of the two; with
/// `under_record_keys`, the stream of
/// [`stream_with_children_under_record_keys`].
fn dealt_stream(
    seed: u64,
    features: &Features,
    last: bool,
    under_record_keys: bool,
) -> (Vec<Op>, Dealt) {
    let (rounds, _, dealt) = dealt_rounds(seed, features, last, under_record_keys);
    let mut ops = vec![insert(&Vec::new(), ROOT, Element::empty_tree()), Op::Commit];
    ops.extend(rounds.into_iter().flatten());
    (ops, dealt)
}

/// The rounds of [`dealt_stream`], each with its operations and with
/// whether it is a round of a tree whose first child is under a key
/// that the tree writes a record of its own under, and what the rounds
/// dealt of the two.
///
/// The rounds of the first deal ([`first_deal`]) are the rounds that
/// the seed gave before there were acts that write a tree of another
/// type over the tree ([`Act::OVER_ANOTHER_TYPE`]), in their order and
/// under their keys. A stream that is the last of its case has the
/// rounds of those acts as well: one for each state of the children,
/// and one over a tree with no child whose records are cleared at the
/// end of its set-up, which a case that keeps the contract of a put
/// can put an element over on grove versions 4 and 5 (the module's
/// statement says why). They are dealt apart, from the seed, and each
/// goes to a place among the rounds at which a case can end.
///
/// With `under_record_keys` the stream has the rounds of a tree whose
/// first child is under a key that the tree writes a record of its own
/// under: one for every act with every state in which the tree got a
/// child, of those at which a case can end only in a stream that is the
/// last of its case. They are dealt apart again, from the seed, so the
/// other rounds are the rounds of the stream without them, in their
/// order.
fn dealt_rounds(
    seed: u64,
    features: &Features,
    last: bool,
    under_record_keys: bool,
) -> (Vec<Vec<Op>>, Vec<bool>, Dealt) {
    let (mut rounds, mut ending, dealt) = first_deal(seed, features, last);
    if last {
        let mut rng = Rng::derive(seed, FLAT, 6);
        let mut over = Vec::new();
        for act in Act::OVER_ANOTHER_TYPE {
            over.extend(Children::ALL.map(|state| (act, state, false)));
            over.push((act, Children::None, true));
        }
        rng.shuffle(&mut over);
        let first = rounds.len();
        for (at, (act, state, cleared)) in over.into_iter().enumerate() {
            let (element, kind, other) = of_another_type(&mut rng, features, act);
            let set_up = SetUp {
                act,
                state,
                standing: None,
                with_records: cleared.then_some(true),
                beside: false,
                over: false,
                cleared,
                under_a_record: false,
            };
            let mut made = Vec::new();
            let number = (first + at) as u16;
            round(
                &mut made,
                &mut rng,
                number,
                set_up,
                element,
                kind,
                Some(other),
            );
            let place = ending + rng.index(rounds.len() - ending + 1);
            rounds.insert(place, made);
        }
    }
    // The rounds of a tree whose first child is under a key that the
    // tree writes a record of its own under: dealt apart again, under
    // keys of their own. One at which a case can end goes among the
    // rounds at which a case can end, and every other before them.
    let mut under_a_record = vec![false; rounds.len()];
    if under_record_keys {
        let mut rng = Rng::derive(seed, FLAT, 7);
        let mut under = Vec::new();
        for act in Act::ALL.into_iter().filter(|act| act.is_for(features)) {
            for state in Children::WITH_A_CHILD {
                let ends = ends_cases(act, state);
                if last || !ends {
                    under.push((act, state, ends));
                }
            }
        }
        rng.shuffle(&mut under);
        let first = rounds.len();
        for (at, (act, state, ends)) in under.into_iter().enumerate() {
            let (element, kind, other) = match Act::OVER_ANOTHER_TYPE.contains(&act) {
                true => {
                    let (element, kind, other) = of_another_type(&mut rng, features, act);
                    (element, kind, Some(other))
                }
                false => {
                    let kinds = append_tree_kinds(features.private_document_store);
                    let (_, element, kind) = kinds[rng.index(kinds.len())].clone();
                    (element, kind, None)
                }
            };
            let set_up = SetUp {
                act,
                state,
                standing: None,
                with_records: None,
                beside: false,
                over: false,
                cleared: false,
                under_a_record: true,
            };
            let mut made = Vec::new();
            let number = (first + at) as u16;
            round(&mut made, &mut rng, number, set_up, element, kind, other);
            let place = match ends {
                true => ending + rng.index(rounds.len() - ending + 1),
                false => {
                    ending += 1;
                    rng.index(ending)
                }
            };
            rounds.insert(place, made);
            under_a_record.insert(place, true);
        }
    }
    (rounds, under_a_record, dealt)
}

/// The rounds of every act but those that write a tree of another type
/// over the tree, each with its operations; the first of the rounds at
/// which a case can end; and what the rounds dealt of the two.
fn first_deal(seed: u64, features: &Features, last: bool) -> (Vec<Vec<Op>>, usize, Dealt) {
    let mut rng = Rng::derive(seed, FLAT, 2);
    let kinds = append_tree_kinds(features.private_document_store);
    let (mut early, mut late) = (Vec::new(), Vec::new());
    let dealt_first = |act: &Act| act.is_for(features) && !Act::OVER_ANOTHER_TYPE.contains(act);
    for act in Act::ALL.into_iter().filter(dealt_first) {
        for state in Children::ALL {
            match ends_cases(act, state) {
                true => late.push((act, state)),
                false => early.push((act, state)),
            }
        }
    }
    rng.shuffle(&mut early);
    rng.shuffle(&mut late);
    // The first of the rounds at which a case can end.
    let ending = early.len();
    if last {
        early.extend(late);
    }
    let mut rounds = Vec::new();
    let mut dealt = Dealt::default();
    for (number, (act, state)) in early.into_iter().enumerate() {
        let (_, element, kind) = kinds[rng.index(kinds.len())].clone();
        let beside =
            number >= ending && state == Children::TreeWithAnItem && rng.chance(1, BESIDE_OUT_OF);
        let stands = matches!(
            act,
            Act::Append | Act::Clear | Act::Dump | Act::SameKindOver
        );
        let over =
            state == Children::TreeWithAnItem && stands && !beside && rng.chance(1, OVER_OUT_OF);
        dealt.beside += usize::from(beside);
        dealt.over += usize::from(over);
        let set_up = SetUp {
            act,
            state,
            standing: None,
            with_records: None,
            beside,
            over,
            cleared: false,
            under_a_record: false,
        };
        let mut made = Vec::new();
        round(
            &mut made,
            &mut rng,
            number as u16,
            set_up,
            element,
            kind,
            None,
        );
        rounds.push(made);
    }
    (rounds, ending, dealt)
}

/// Of the rounds at which a case can end and whose tree has a child
/// tree with an item, one in so many puts a second child beside it.
const BESIDE_OUT_OF: u64 = 4;

/// Of the rounds whose tree has a child tree with an item and whose act
/// leaves the tree standing, one in so many puts an item at the key of
/// the child tree after the act.
const OVER_OUT_OF: u64 = 2;

/// What a round is asked for.
#[derive(Clone, Copy, Debug)]
struct SetUp {
    act: Act,
    /// The children of the tree.
    state: Children,
    /// How the set-up stands, or as the round draws it.
    standing: Option<Standing>,
    /// Whether the tree has records of its own, or as the round draws
    /// it.
    with_records: Option<bool>,
    /// Whether a child tree with an item gets a second child beside
    /// it.
    beside: bool,
    /// Whether an item is put at the key of a child tree with an item,
    /// after an act that leaves the tree standing.
    over: bool,
    /// Whether the tree is cleared at the end of its set-up. The act is
    /// then made by a batch.
    cleared: bool,
    /// Whether the first child of the tree is under a key that the tree
    /// writes a record of its own under.
    under_a_record: bool,
}

/// One round of the stream: the tree under the key of round `number`,
/// its records and children, the act, and what comes afterwards. The
/// tree of a round that moves the tree above it is in a tree of nodes
/// under a key of the round, and every other tree right under the root
/// key of the scene. The set-up stands as `standing` says and the tree
/// has records of its own as `with_records` says, or as the round draws
/// them. An act that writes a tree of another type over the tree writes
/// `other` by a batch, and in a round whose tree is not cleared one
/// time in three after a direct insert of it that GroveDB refuses; what
/// comes afterwards is appended to a tree of its kind. Returns where
/// among `ops` the act is, as it is made for good: a round that rolls
/// its act back has made it once before.
fn round(
    ops: &mut Vec<Op>,
    rng: &mut Rng,
    number: u16,
    set_up: SetUp,
    element: Element,
    kind: AppendKind,
    other: Option<(Element, AppendKind)>,
) -> Range<usize> {
    let SetUp {
        act,
        state,
        standing,
        with_records,
        beside,
        over: over_the_child,
        cleared,
        under_a_record,
    } = set_up;
    // The key of the first child.
    let keys = match under_a_record {
        true => record_keys(kind),
        false => Vec::new(),
    };
    let first = match keys.is_empty() {
        true => CHILDREN[0].to_vec(),
        false => keys[rng.index(keys.len())].clone(),
    };
    let [high, low] = number.to_be_bytes();
    let key = vec![b't', high, low];
    let moved = vec![b'm', high, low];
    let copy = vec![b'c', high, low];
    let (holder, moved_holder) = (vec![b'h', high, low], vec![b'n', high, low]);
    let above = match act {
        Act::MoveAbove => joined(&root(), &holder),
        _ => root(),
    };
    let tree = joined(&above, &key);

    // The set-up.
    let mut made = Vec::new();
    if act == Act::MoveAbove {
        made.push(insert(&root(), &holder, Element::empty_tree()));
    }
    made.push(insert(&above, &key, element.clone()));
    let records = match with_records.unwrap_or_else(|| rng.chance(1, 2)) {
        true => rng.between(1, 3),
        false => 0,
    };
    if rng.chance(1, 2) {
        children(&mut made, rng, &tree, state, beside, &first);
        appends(&mut made, rng, kind, &tree, records);
    } else {
        appends(&mut made, rng, kind, &tree, records);
        children(&mut made, rng, &tree, state, beside, &first);
    }
    if cleared {
        made.push(Op::Write(Write::ClearSubtree { path: tree.clone() }));
    }
    let standing = standing.unwrap_or_else(|| Standing::ALL[rng.index(Standing::ALL.len())]);
    match standing {
        Standing::InTheBlock => ops.extend(made),
        Standing::Committed => {
            ops.extend(made);
            ops.push(Op::Commit);
        }
        Standing::MadeAgain => {
            ops.extend(rolled_back(&made, rng));
            ops.extend(made);
            if rng.chance(1, 2) {
                ops.push(Op::Commit);
            }
        }
    }

    // The act.
    let over = |rng: &mut Rng, element: Element| match rng.chance(1, 3) {
        true => insert(&above, &key, element),
        false => Op::Batch(vec![BatchOp::InsertOrReplace {
            path: above.clone(),
            key: key.clone(),
            element,
        }]),
    };
    let mut acted = Vec::new();
    match act {
        Act::Append => {
            let count = rng.between(1, 2);
            appends(&mut acted, rng, kind, &tree, count);
            acted.extend(append_reads(kind, &tree));
        }
        Act::Clear => acted.push(Op::Write(Write::ClearSubtree { path: tree.clone() })),
        Act::Move => acted.push(Op::Batch(vec![BatchOp::Move {
            path: above.clone(),
            key: key.clone(),
            new_key: moved.clone(),
        }])),
        Act::MoveAbove => acted.push(Op::Batch(vec![BatchOp::Move {
            path: root(),
            key: holder.clone(),
            new_key: moved_holder.clone(),
        }])),
        Act::Drop => acted.push(match (rng.chance(1, 2), element.tree_type()) {
            (true, Some(tree_type)) => Op::Batch(vec![BatchOp::DropFlat {
                path: above.clone(),
                key: key.clone(),
                tree_type,
            }]),
            _ => Op::Write(Write::DropFlat {
                path: above.clone(),
                key: key.clone(),
            }),
        }),
        Act::ItemOver => {
            let item = Element::new_item(rng.bytes(8));
            acted.push(over(rng, item));
        }
        Act::TreeOver => acted.push(over(rng, Element::empty_tree())),
        Act::SameKindOver => acted.push(over(rng, element.clone())),
        // A direct insert replaces no tree as the workload applies it:
        // it is refused, and the batch writes the tree.
        Act::OtherKindOver | Act::OtherParameterOver => {
            let (element, _) = other.clone().expect("the act has the tree that it writes");
            if rng.chance(1, 3) && !cleared {
                acted.push(insert(&above, &key, element.clone()));
            }
            acted.push(Op::Batch(vec![BatchOp::InsertOrReplace {
                path: above.clone(),
                key: key.clone(),
                element,
            }]));
        }
        Act::BatchDelete => acted.push(Op::Batch(vec![
            match (rng.chance(1, 3), element.tree_type()) {
                (true, Some(tree_type)) => BatchOp::DeleteTree {
                    path: above.clone(),
                    key: key.clone(),
                    tree_type,
                },
                _ => BatchOp::Delete {
                    path: above.clone(),
                    key: key.clone(),
                },
            },
        ])),
        Act::Dump => acted.push(Op::Read(Read::DumpSubtree {
            path: above.clone(),
            key: key.clone(),
        })),
        Act::Load => {
            acted.push(insert(&above, &copy, element.clone()));
            acted.push(Op::Write(Write::LoadSubtree {
                path: above.clone(),
                key: key.clone(),
                to: copy.clone(),
            }));
        }
    }
    if rng.chance(1, 6) {
        ops.extend(rolled_back(&acted, rng));
        looks(ops, rng, kind, &above, &key, &first);
    }
    let acted = {
        let at = ops.len();
        ops.extend(acted);
        at..ops.len()
    };

    // Afterwards. Where a tree of another type was written over the
    // tree, the tree at the key is of that tree's kind.
    let kind = other.as_ref().map_or(kind, |(_, kind)| *kind);
    looks(ops, rng, kind, &above, &key, &first);
    let again = |ops: &mut Vec<Op>, rng: &mut Rng| {
        ops.push(insert(&above, &key, element.clone()));
        ops.push(insert(&tree, &first, Element::new_item(rng.bytes(6))));
        appends(ops, rng, kind, &tree, 1);
        ops.extend(append_reads(kind, &tree));
    };
    // Where the tree stands after the act, at its key or at the key it
    // was moved to.
    let after = match act {
        Act::Move => Some((above.clone(), moved.clone())),
        Act::MoveAbove => Some((joined(&root(), &moved_holder), key.clone())),
        _ => None,
    };
    match act {
        Act::Append | Act::Clear | Act::Dump | Act::SameKindOver => {
            if over_the_child && state == Children::TreeWithAnItem {
                ops.push(insert(&tree, &first, Element::new_item(rng.bytes(6))));
            }
            appends(ops, rng, kind, &tree, 1);
            ops.extend(append_reads(kind, &tree));
        }
        Act::OtherKindOver | Act::OtherParameterOver => {
            let count = rng.between(1, 2);
            appends(ops, rng, kind, &tree, count);
            ops.extend(append_reads(kind, &tree));
        }
        Act::Move | Act::MoveAbove => {
            if let Some((above, key)) = &after {
                let tree = joined(above, key);
                looks(ops, rng, kind, above, key, &first);
                appends(ops, rng, kind, &tree, 1);
                ops.extend(append_reads(kind, &tree));
            }
        }
        Act::Load => {
            for key in [&key, &copy] {
                let tree = joined(&above, key);
                appends(ops, rng, kind, &tree, 1);
                ops.extend(append_reads(kind, &tree));
            }
            looks(ops, rng, kind, &above, &copy, &first);
        }
        // A tree is made again at the key only after the drain of its
        // drop.
        Act::Drop => {
            if rng.chance(2, 3) {
                ops.push(Op::Commit);
                ops.push(Op::FlushPendingDrops);
                if rng.chance(1, 2) {
                    again(ops, rng);
                }
            }
        }
        Act::ItemOver | Act::TreeOver | Act::BatchDelete => {
            if rng.chance(1, 2) {
                again(ops, rng);
            }
        }
    }
    ops.push(Op::Commit);
    looks(ops, rng, kind, &above, &key, &first);
    if let Some((above, key)) = &after {
        looks(ops, rng, kind, above, key, &first);
    }
    acted
}

/// A tree of the scene, as the operations that the reference took made
/// it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Tree {
    /// The type of the tree that stands at the key, where it keeps
    /// flat records.
    kind: Option<TreeType>,
    /// The keys under which a child was put.
    put: BTreeSet<Vec<u8>>,
    /// Those of them whose delete was taken since.
    deleted: BTreeSet<Vec<u8>>,
    /// The keys of the children below which an element was put, and
    /// at which no element was put since.
    below: BTreeSet<Vec<u8>>,
}

impl Tree {
    fn children(&self) -> Children {
        if !self.below.is_empty() {
            Children::TreeWithAnItem
        } else if self.put.is_empty() {
            Children::None
        } else if self.deleted.len() == self.put.len() {
            Children::AllDeleted
        } else if !self.deleted.is_empty() {
            Children::SomeDeleted
        } else if self.put.len() == 1 {
            Children::One
        } else {
            Children::Several
        }
    }
}

/// The trees of the scene, each by its path.
type Trees = BTreeMap<Path, Tree>;

/// The type of a tree that keeps flat records.
pub(super) fn flat(element: &Element) -> Option<TreeType> {
    let keeps_flat_records = element.uses_non_merk_data_storage();
    (element.underlying().tree_type()).filter(|_| keeps_flat_records)
}

/// Whether `path` is the root key of the scene or the path of a tree
/// right under it: where a tree of the scene is put, or the tree above
/// one.
fn holds_trees(path: &Path) -> bool {
    matches!(path.as_slice(), [root] | [root, _] if root == ROOT)
}

/// What a run knows of the trees of the scene: what the operations that
/// the reference took made of them, as the block of the case sees them
/// ([`Watch::saw`]), and so what an act meets ([`Watch::met`]).
#[derive(Clone, Debug, Default)]
pub struct Watch {
    now: Trees,
    /// The trees at the last commit that the reference took: what a
    /// rollback of the block returns to.
    at_commit: Trees,
    /// The trees at each savepoint that the reference set in the block
    /// and has not returned to, the newest last.
    at_savepoints: Vec<Trees>,
    /// The trees where each undo scope was opened that the reference
    /// opened in the block and has not closed, the innermost last.
    at_scopes: Vec<Trees>,
    /// The paths at which a rollback took a tree away.
    taken_away: BTreeSet<Path>,
}

impl Watch {
    /// The act that `op` is on a tree of the scene that stands, with
    /// the state of its children and the standing of its set-up, as
    /// they are before the operation. An operation that puts a tree
    /// where none stands is no act, and neither is one of a batch with
    /// other operations. A batch that moves the tree above a tree of
    /// the scene is an act on the tree under it.
    pub fn met(&self, op: &Op) -> Option<(Act, Children, Standing)> {
        let stands = |place: &Path| self.now.get(place).is_some_and(|tree| tree.kind.is_some());
        let over = |place: &Path, element: &Element| {
            let kind = self.now.get(place)?.kind?;
            let of_its_kind = |other: &TreeType| other.discriminant() == kind.discriminant();
            Some(match flat(element) {
                Some(same) if same == kind => Act::SameKindOver,
                Some(other) if of_its_kind(&other) => Act::OtherParameterOver,
                Some(_) => Act::OtherKindOver,
                _ if element.is_any_tree() => Act::TreeOver,
                _ => Act::ItemOver,
            })
        };
        // The tree of the scene right under the tree at `place`.
        let held = |place: &Path| {
            let under = |path: &&Path| path.len() == place.len() + 1 && path.starts_with(place);
            let mut trees = self.now.keys().filter(under);
            trees.find(|path| stands(path)).cloned()
        };
        let (act, place) = match op {
            Op::Write(Write::Append { path, .. }) => (Act::Append, path.clone()),
            Op::Write(Write::ClearSubtree { path }) => (Act::Clear, path.clone()),
            Op::Write(Write::DropFlat { path, key }) => (Act::Drop, joined(path, key)),
            Op::Write(Write::Insert { path, key, element }) => {
                let place = joined(path, key);
                (over(&place, element)?, place)
            }
            Op::Write(Write::LoadSubtree { path, key, .. }) => (Act::Load, joined(path, key)),
            Op::Read(Read::DumpSubtree { path, key })
            | Op::Transaction(TransactionOp::BlockRead(Read::DumpSubtree { path, key })) => {
                (Act::Dump, joined(path, key))
            }
            Op::Batch(ops) | Op::FlagsBatch(ops) => match ops.as_slice() {
                [BatchOp::Append { path, .. }] => (Act::Append, path.clone()),
                [BatchOp::Move { path, key, .. }] => {
                    let place = joined(path, key);
                    match stands(&place) {
                        true => (Act::Move, place),
                        false => (Act::MoveAbove, held(&place)?),
                    }
                }
                [BatchOp::DropFlat { path, key, .. }] => (Act::Drop, joined(path, key)),
                [BatchOp::Delete { path, key } | BatchOp::DeleteTree { path, key, .. }] => {
                    (Act::BatchDelete, joined(path, key))
                }
                [BatchOp::InsertOrReplace { path, key, element }] => {
                    let place = joined(path, key);
                    (over(&place, element)?, place)
                }
                _ => return None,
            },
            _ => return None,
        };
        let tree = self.now.get(&place).filter(|tree| tree.kind.is_some())?;
        let standing = if self.taken_away.contains(&place) {
            Standing::MadeAgain
        } else if self.at_commit.get(&place) == Some(tree) {
            Standing::Committed
        } else {
            Standing::InTheBlock
        };
        Some((act, tree.children(), standing))
    }

    /// The trees as a rollback leaves them: `kept`. A tree that stood
    /// and is gone with the rollback was taken away.
    fn returns_to(&mut self, kept: Trees) {
        let stands =
            |trees: &Trees, place: &Path| trees.get(place).is_some_and(|tree| tree.kind.is_some());
        for place in self.now.keys() {
            if stands(&self.now, place) && !stands(&kept, place) {
                self.taken_away.insert(place.clone());
            }
        }
        self.now = kept;
    }

    fn ends_the_block(&mut self) {
        self.at_savepoints.clear();
        self.at_scopes.clear();
    }

    /// Follows `op`, which the reference answered with `answer`.
    ///
    /// A commit, a rollback of the block, a savepoint, a rollback to
    /// one and the steps on the undo scopes keep and return the trees
    /// as [`Known::forgets`](super::families::Known::forgets) keeps and
    /// returns the records that a plain delete left. An operation that
    /// the reference refused changes no tree.
    pub fn saw(&mut self, op: &Op, answer: Answer) {
        let taken = answer == Answer::Taken;
        match op {
            Op::Commit if taken => {
                self.at_commit = self.now.clone();
                self.ends_the_block();
            }
            Op::Commit if answer == Answer::RefusedForItsUndo => {
                self.returns_to(self.at_commit.clone());
                self.ends_the_block();
            }
            Op::Commit => {
                self.now.clear();
                self.at_commit.clear();
                self.ends_the_block();
            }
            Op::Transaction(TransactionOp::Rollback | TransactionOp::Abandon) => {
                self.returns_to(self.at_commit.clone());
                self.ends_the_block();
            }
            Op::Transaction(TransactionOp::BeginUndoScope) if taken => {
                self.at_scopes.push(self.now.clone());
            }
            Op::Transaction(TransactionOp::FinishUndoScope) if taken => {
                self.at_scopes.pop();
            }
            Op::Transaction(TransactionOp::RollbackUndoScope) if taken => {
                let kept = self.at_scopes.pop().unwrap_or_default();
                self.returns_to(kept);
            }
            Op::Transaction(TransactionOp::SetSavepoint) if taken => {
                self.at_savepoints.push(self.now.clone());
            }
            Op::Transaction(TransactionOp::RollbackToSavepoint) if taken => {
                let kept = self.at_savepoints.pop().unwrap_or_default();
                self.returns_to(kept);
            }
            Op::Transaction(TransactionOp::RollbackToSavepoint) => self.at_savepoints.clear(),
            _ => {}
        }
        if !taken {
            return;
        }
        match op {
            Op::Write(Write::Insert { path, key, element }) => self.put(path, key, element),
            Op::Write(Write::Delete { path, key }) => self.removed(path, key),
            Op::Write(Write::DropFlat { path, key }) => self.gone(&joined(path, key)),
            Op::Write(Write::ClearSubtree { path }) => {
                if let Some(tree) = self.now.get_mut(path) {
                    let kind = tree.kind;
                    *tree = Tree {
                        kind,
                        ..Tree::default()
                    };
                }
            }
            Op::Write(Write::LoadSubtree { path, key, to }) => {
                let kind = self.now.get(&joined(path, key)).and_then(|tree| tree.kind);
                if kind.is_some() {
                    let copy = Tree {
                        kind,
                        ..Tree::default()
                    };
                    self.now.insert(joined(path, to), copy);
                }
            }
            Op::Batch(ops) | Op::FlagsBatch(ops) => {
                for batch_op in ops {
                    match batch_op {
                        BatchOp::InsertOrReplace { path, key, element }
                        | BatchOp::InsertOnly { path, key, element }
                        | BatchOp::InsertIfNotExists { path, key, element }
                        | BatchOp::Replace { path, key, element } => self.put(path, key, element),
                        BatchOp::Delete { path, key } | BatchOp::DeleteTree { path, key, .. } => {
                            self.removed(path, key);
                        }
                        BatchOp::DropFlat { path, key, .. } => self.gone(&joined(path, key)),
                        BatchOp::Move { path, key, new_key } => {
                            self.moved(&joined(path, key), &joined(path, new_key));
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    /// An element was put under `key` in `path`: a child of a tree of
    /// the scene; an element below a child; or, right under the root
    /// key of the scene or in a tree there, what stands at that place
    /// from then on, a tree of the scene or not.
    fn put(&mut self, path: &Path, key: &[u8], element: &Element) {
        let a_tree = |tree: &&mut Tree| tree.kind.is_some();
        if let Some(tree) = self.now.get_mut(path).filter(a_tree) {
            tree.put.insert(key.to_vec());
            tree.deleted.remove(key);
            tree.below.remove(key);
            return;
        }
        if let Some((child, above)) = path.split_last()
            && let Some(tree) = self.now.get_mut(above).filter(a_tree)
        {
            tree.below.insert(child.clone());
            return;
        }
        if holds_trees(path) {
            let place = joined(path, key);
            self.gone(&place);
            let tree = Tree {
                kind: flat(element),
                ..Tree::default()
            };
            self.now.insert(place, tree);
        }
    }

    /// The element under `key` in `path` was deleted.
    fn removed(&mut self, path: &Path, key: &[u8]) {
        let place = joined(path, key);
        if self.now.contains_key(&place) {
            self.gone(&place);
        } else if let Some(tree) = self.now.get_mut(path)
            && tree.put.contains(key)
        {
            tree.deleted.insert(key.to_vec());
        }
    }

    /// Nothing stands at `place` any more, nor below it.
    fn gone(&mut self, place: &Path) {
        self.now.retain(|path, _| !path.starts_with(place));
    }

    /// What stood at `from` and below it was moved to `to`.
    fn moved(&mut self, from: &Path, to: &Path) {
        let below = |path: &&Path| path.starts_with(from);
        let paths: Vec<Path> = self.now.keys().filter(below).cloned().collect();
        for path in paths {
            if let Some(tree) = self.now.remove(&path) {
                let mut at = to.clone();
                at.extend_from_slice(&path[from.len()..]);
                self.now.insert(at, tree);
            }
        }
    }
}

/// How often the acts of the scene met each state of the children and
/// each standing of the set-up, where the reference took the act.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// By act and by the state of the children.
    pub by_children: [[u64; Children::ALL.len()]; Act::ALL.len()],
    /// By act and by the standing of the set-up.
    pub by_standing: [[u64; Standing::ALL.len()]; Act::ALL.len()],
}

impl Counts {
    /// Counts an act that met `children` at a set-up that stood so.
    pub fn count(&mut self, act: Act, children: Children, standing: Standing) {
        self.by_children[act.index()][children.index()] += 1;
        self.by_standing[act.index()][standing.index()] += 1;
    }

    /// Adds what another run counted.
    pub fn add(&mut self, other: &Counts) {
        for (act, row) in self.by_children.iter_mut().enumerate() {
            for (state, cell) in row.iter_mut().enumerate() {
                *cell += other.by_children[act][state];
            }
        }
        for (act, row) in self.by_standing.iter_mut().enumerate() {
            for (standing, cell) in row.iter_mut().enumerate() {
                *cell += other.by_standing[act][standing];
            }
        }
    }

    /// How often `act` met `children`.
    pub fn of(&self, act: Act, children: Children) -> u64 {
        self.by_children[act.index()][children.index()]
    }

    /// How often `act` met a set-up that stood so.
    pub fn at(&self, act: Act, standing: Standing) -> u64 {
        self.by_standing[act.index()][standing.index()]
    }

    /// Whether no act was counted.
    pub fn is_empty(&self) -> bool {
        self.by_children.iter().flatten().all(|count| *count == 0)
    }

    /// The counts as the lines of a report: one line for each act, with
    /// the count for each state of the children and then for each
    /// standing of the set-up. No line where no act was counted.
    pub fn lines(&self) -> Vec<String> {
        if self.is_empty() {
            return Vec::new();
        }
        let states: Vec<&str> = Children::ALL.iter().map(|state| state.name()).collect();
        let standings: Vec<&str> = Standing::ALL
            .iter()
            .map(|standing| standing.name())
            .collect();
        let mut lines = vec![format!(
            "acts on a tree that keeps flat records, by its keyed children ({}) and by its set-up \
             ({}):",
            states.join(", "),
            standings.join(", ")
        )];
        let row = |counts: &[u64]| {
            let counts: Vec<String> = counts.iter().map(u64::to_string).collect();
            counts.join(" ")
        };
        for act in Act::ALL {
            let by_children = row(&self.by_children[act.index()]);
            let by_standing = row(&self.by_standing[act.index()]);
            lines.push(format!("  {}: {by_children}; {by_standing}", act.name()));
        }
        lines
    }
}

/// The tree that stands where a tree that keeps flat records and is of
/// another type is put.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stood {
    /// A tree that keeps a Merk.
    Merk,
    /// A tree of another kind that keeps flat records.
    OtherKind,
    /// A tree of the kind of the tree that is put, with another
    /// parameter.
    OtherParameter,
}

impl Stood {
    /// Every tree that can stand there.
    pub const ALL: [Stood; 3] = [Stood::Merk, Stood::OtherKind, Stood::OtherParameter];

    /// The tree in a report.
    pub fn name(self) -> &'static str {
        match self {
            Stood::Merk => "a tree that keeps a Merk",
            Stood::OtherKind => "a tree of another kind that keeps flat records",
            Stood::OtherParameter => "a tree of its own kind with another parameter",
        }
    }

    /// What the element `stood` is to a tree of the type `put`, which
    /// keeps flat records and is put over it. None where `stood` is no
    /// tree, and where it is a tree of the type `put`.
    pub fn under(stood: &Element, put: TreeType) -> Option<Stood> {
        let was = stood.underlying().tree_type()?;
        if was == put {
            return None;
        }
        Some(if !stood.uses_non_merk_data_storage() {
            Stood::Merk
        } else if was.discriminant() == put.discriminant() {
            Stood::OtherParameter
        } else {
            Stood::OtherKind
        })
    }
}

/// How often an operation that the candidate took put a tree that keeps
/// flat records over a tree of another type, as the candidate's block
/// read the place before the operation
/// ([`Known::flat_over_another_type`](super::families::Known)).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OverAnotherType {
    /// By the tree that stood there, in the order of [`Stood::ALL`].
    pub puts: [u64; Stood::ALL.len()],
    /// Those of them over a tree under whose path a record was stored.
    pub over_records: [u64; Stood::ALL.len()],
    /// Those of them over a tree that a clear had emptied of its
    /// records ([`ClearedOfRecords`](super::families::ClearedOfRecords)).
    pub over_cleared: [u64; Stood::ALL.len()],
}

impl OverAnotherType {
    /// Counts a put over `stood`: one under whose path a record was
    /// stored (`over_records`), one that a clear had emptied of its
    /// records (`over_cleared`), or neither.
    pub fn count(&mut self, stood: Stood, over_records: bool, over_cleared: bool) {
        self.puts[stood as usize] += 1;
        self.over_records[stood as usize] += u64::from(over_records);
        self.over_cleared[stood as usize] += u64::from(over_cleared);
    }

    /// Adds what another run counted.
    pub fn add(&mut self, other: &OverAnotherType) {
        for stood in 0..Stood::ALL.len() {
            self.puts[stood] += other.puts[stood];
            self.over_records[stood] += other.over_records[stood];
            self.over_cleared[stood] += other.over_cleared[stood];
        }
    }

    /// How many puts stood over `stood`.
    pub fn of(&self, stood: Stood) -> u64 {
        self.puts[stood as usize]
    }

    /// How many of them stood over one under whose path a record was
    /// stored.
    pub fn over_records_of(&self, stood: Stood) -> u64 {
        self.over_records[stood as usize]
    }

    /// How many of them stood over one that a clear had emptied of its
    /// records.
    pub fn over_cleared_of(&self, stood: Stood) -> u64 {
        self.over_cleared[stood as usize]
    }

    /// Whether nothing was counted.
    pub fn is_empty(&self) -> bool {
        self.puts.iter().all(|count| *count == 0)
    }

    /// The counts as a line of a report.
    pub fn line(&self) -> String {
        let each = Stood::ALL.map(|stood| {
            format!(
                "{} over {} ({} of them over one that held a record, {} over one that was \
                 cleared of its records)",
                self.of(stood),
                stood.name(),
                self.over_records_of(stood),
                self.over_cleared_of(stood)
            )
        });
        format!(
            "a tree that keeps flat records put over a tree of another type: {}",
            each.join(", ")
        )
    }
}

/// The words of LigninDB's refusal of a batch that moves a subtree to a
/// host it cannot have (`BatchError::MoveHost` of
/// `lignindb/src/txn/error.rs`), after the subtree they name.
const MOVED_TO_NO_HOST: &str = " is moved to a host it cannot have";

/// The words of a dump that is refused where a cursor stands on a key
/// and gives no value (`grovedb/src/operations/dump_load/mod.rs`).
const NO_KEY_OR_VALUE: &str = "a cursor at a record returned no key or value";

/// The words of a dump that is refused where the element of the tree
/// says that it holds no record and a cursor shows one
/// (`grovedb/src/operations/dump_load/mod.rs`).
const NAMES_NOT_WHAT_IT_HOLDS: &str = "the element does not name what its subtree holds";

/// The words of LigninDB's refusal of a batch that leaves a node which
/// hosts a Merk where the tree of its own Merk does not reach it
/// (`BatchError::HostUnlinked` of `lignindb/src/txn/error.rs`), after
/// the Merk they name.
const HOSTS_A_MERK_UNREACHED: &str = " that its tree does not reach hosts a Merk";

/// How many node records at and below a tree are listed to see whether
/// a child tree of it holds an element.
const MOST_BELOW: usize = 4096;

/// The number of the data keyspace in the stream of a dump.
const DATA: u8 = 1;

/// The outcome of a step and the remarks that it made.
pub type Answered<'a> = (&'a Outcome, &'a [String]);

/// What the reference shows of a tree that keeps flat records and
/// holds a node of a Merk under its prefix, before an operation that
/// dumps the tree.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shown {
    /// The keys of the nodes under its prefix.
    pub nodes: BTreeSet<Vec<u8>>,
    /// Where its element says that it holds no record of its own: what
    /// a dump of it states before its records, which is the bytes of
    /// the element and the root that the element gives
    /// (`GroveDb::subtree_root_as`). None where the element counts a
    /// record, or the reference gives no root.
    pub stated: Option<(Vec<u8>, [u8; 32])>,
}

/// What an operation does to a tree that keeps flat records and holds a
/// node of a Merk under its prefix, which a keyed child puts there
/// ([`touched`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Touch {
    /// A batch moves such a tree.
    Moved,
    /// The operation dumps such a tree.
    Dumped(Shown),
    /// The operation dumps such a tree and loads the dump into a tree
    /// beside it.
    Loaded(Shown),
    /// A direct insert puts an element right under such a tree, one of
    /// whose child trees holds an element.
    PutBeside,
}

/// Whether a child tree of the tree at `place` holds an element, as
/// `transaction` sees `db`: a node is stored in a subtree below the
/// tree's own.
fn a_child_tree_holds<'db, E: StreamEngine>(
    db: &'db Db<E>,
    transaction: &Tx<'db, E>,
    place: &Path,
    grove_version: &GroveVersion,
) -> bool {
    let below = node_keys_below(db, transaction, place, MOST_BELOW, grove_version);
    let deeper = |(subtree, _): &(Path, Vec<u8>)| subtree.len() > place.len();
    below.is_ok_and(|keys| keys.is_some_and(|keys| keys.iter().any(deeper)))
}

/// The tree that `op` clears, where it keeps flat records and a child
/// tree of it holds an element as `transaction` sees `db`: asked of the
/// reference before the operation. What is below such a tree is a
/// place of [`Family::BelowAClear`](super::families::Family) once both
/// engines took the clear.
pub fn clears_above_a_subtree<'db, E: StreamEngine>(
    db: &'db Db<E>,
    transaction: &Tx<'db, E>,
    op: &Op,
    grove_version: &GroveVersion,
) -> Option<Path> {
    let Op::Write(Write::ClearSubtree { path }) = op else {
        return None;
    };
    let (key, above) = path.split_last()?;
    let above: Vec<&[u8]> = above.iter().map(Vec::as_slice).collect();
    let element = db
        .get_raw(
            above.as_slice().into(),
            key,
            Some(transaction),
            grove_version,
        )
        .value
        .ok()?;
    let hosts = element.uses_non_merk_data_storage()
        && a_child_tree_holds(db, transaction, path, grove_version);
    hosts.then(|| path.clone())
}

/// What `op` does to a tree that keeps flat records and holds a node of
/// a Merk under its prefix, as `transaction` sees `db`: asked of the
/// reference before the operation. None for an operation that moves,
/// dumps or loads no such tree.
pub fn touched<'db, E: StreamEngine>(
    db: &'db Db<E>,
    transaction: &Tx<'db, E>,
    op: &Op,
    grove_version: &GroveVersion,
) -> Option<Touch> {
    let shown = |path: &Path, key: &[u8]| {
        let place = joined(path, key);
        let (key, above) = place.split_last()?;
        let above: Vec<&[u8]> = above.iter().map(Vec::as_slice).collect();
        let element = db
            .get_raw(
                above.as_slice().into(),
                key,
                Some(transaction),
                grove_version,
            )
            .value
            .ok()?;
        if !element.uses_non_merk_data_storage() {
            return None;
        }
        let nodes = node_keys_under(db, transaction, &place, grove_version).ok()?;
        if nodes.is_empty() {
            return None;
        }
        let stated = || {
            let root = db.subtree_root_as(
                above.as_slice(),
                key,
                &element,
                Some(transaction),
                grove_version,
            );
            Some((element.serialize(grove_version).ok()?, root.ok()?))
        };
        let stated = match element.non_merk_entry_count() {
            Some(0) => stated(),
            _ => None,
        };
        Some(Shown { nodes, stated })
    };
    match op {
        Op::Read(Read::DumpSubtree { path, key })
        | Op::Transaction(TransactionOp::BlockRead(Read::DumpSubtree { path, key })) => {
            shown(path, key).map(Touch::Dumped)
        }
        Op::Write(Write::LoadSubtree { path, key, .. }) => shown(path, key).map(Touch::Loaded),
        Op::Write(Write::Insert { path, .. }) => {
            let (key, above) = path.split_last()?;
            shown(&above.to_vec(), key)?;
            a_child_tree_holds(db, transaction, path, grove_version).then_some(Touch::PutBeside)
        }
        _ => {
            let moves_one = |batch_op: &BatchOp| match batch_op {
                BatchOp::Move { path, key, .. } => shown(path, key).is_some(),
                _ => false,
            };
            op.batch_ops().any(moves_one).then_some(Touch::Moved)
        }
    }
}

/// Whether the engines answered a batch that moves such a tree
/// ([`Touch::Moved`]) as RocksDB and LigninDB do: `reference` took it,
/// and `candidate` refused it, with `before` the root hash that it had
/// and still has, and its remarks `said` hold the words of a move to a
/// host that the subtree cannot have.
pub fn refused_the_move(
    reference: &Step,
    candidate: &Step,
    said: &[String],
    before: Option<[u8; 32]>,
) -> bool {
    refused_in(MOVED_TO_NO_HOST, reference, candidate, said, before)
}

/// Whether the engines answered a direct insert of a child beside a
/// child tree that holds an element ([`Touch::PutBeside`]) as RocksDB
/// and LigninDB do: `reference` took it, and `candidate` refused it,
/// with `before` the root hash that it had and still has, and its
/// remarks `said` hold the words of a node that hosts a Merk and that
/// its tree does not reach.
pub fn refused_the_child(
    reference: &Step,
    candidate: &Step,
    said: &[String],
    before: Option<[u8; 32]>,
) -> bool {
    refused_in(HOSTS_A_MERK_UNREACHED, reference, candidate, said, before)
}

/// Whether `reference` took a write and `candidate` refused it in
/// `words`, with `before` the root hash that it had and still has.
fn refused_in(
    words: &str,
    reference: &Step,
    candidate: &Step,
    said: &[String],
    before: Option<[u8; 32]>,
) -> bool {
    !reference.failed()
        && candidate.failed()
        && before.is_some()
        && candidate.root_hash == before
        && said.iter().any(|remark| remark.contains(words))
}

/// Whether the remarks `said` of a step hold the words of a dump that
/// is refused where a cursor stands on a key and gives no value.
pub fn refused_the_dump(said: &[String]) -> bool {
    said.iter().any(|remark| remark.contains(NO_KEY_OR_VALUE))
}

/// The stream that a dump returned.
fn dumped(outcome: &Outcome) -> Option<&[u8]> {
    let Outcome::Returned(Value::Record("value", fields)) = outcome else {
        return None;
    };
    match fields.as_slice() {
        [("value", Field::Bytes(stream))] => Some(stream),
        _ => None,
    }
}

/// Whether the remarks `said` of a step hold the words of a dump that
/// is refused where the element of the tree says that it holds no
/// record and a cursor shows one.
pub fn refused_for_its_element(said: &[String]) -> bool {
    let those = |remark: &String| remark.contains(NAMES_NOT_WHAT_IT_HOLDS);
    said.iter().any(those)
}

/// Whether the engines answered a load of the dump of such a tree
/// ([`Touch::Loaded`]) as they do where their dumps differ
/// ([`dumped_without_the_nodes`]), with `before` the root hash that the
/// candidate had before it. There are three such answers.
///
/// Both took the load, and answered it alike in every part: the load
/// puts the element that the dump states, which is the same on both.
///
/// The candidate did not come to the load: it refused in the words of
/// a cursor that gives no value at a key, which are its dump's, was
/// charged nothing and has the root hash it had. The reference, which
/// dumps a stream there, took the load of it or refused it as it
/// refuses the load of any stream.
///
/// The reference did not come to the load: it refused in the words of
/// an element that names no record, which are its dump's. The
/// candidate, which dumps a stream with no record of the tree's data
/// there, took the load of it or refused it, and has the root hash it
/// had.
pub fn loaded_beside_the_nodes(
    reference: (&Step, &[String]),
    candidate: (&Step, &[String]),
    before: Option<[u8; 32]>,
) -> bool {
    let ((reference, was_said), (candidate, said)) = (reference, candidate);
    let unwritten = before.is_some() && candidate.root_hash == before;
    let both_took_it = !reference.failed() && reference == candidate;
    let at_its_dump = candidate.failed()
        && refused_the_dump(said)
        && candidate.cost == OperationCost::default()
        && unwritten;
    let at_the_other_dump = reference.failed() && refused_for_its_element(was_said) && unwritten;
    both_took_it || at_its_dump || at_the_other_dump
}

/// Whether the engines answered a dump of such a tree ([`Touch::Dumped`])
/// as RocksDB and LigninDB do, where `shown` is what the reference
/// showed of the tree before the dump. There are two such answers.
///
/// The tree has a record of its own: the reference returned a stream
/// with a node among its records. The candidate refused the dump, and
/// its remarks hold the words of a cursor that gives no value at a key;
/// or it returned the reference's stream less one or more of its nodes
/// and nothing else: the same element and root, every other record in
/// its order with its bytes, and every node that it holds with the
/// reference's bytes. A stream that lacks any other record, or has one
/// more, is none. Which of the nodes a stream lacks is not held to
/// anything: no handle of the seam names a root of the Merk under such
/// a tree to walk from.
///
/// The tree has no record of its own: the reference refused the dump,
/// and its remarks hold the words of an element that names no record
/// where a cursor shows one, which is a node. The candidate returned a
/// stream with no record of the data keyspace, which states the element
/// of the tree and the root that the element gives, as the reference
/// has them ([`Shown::stated`]).
pub fn dumped_without_the_nodes(
    reference: Answered<'_>,
    candidate: Answered<'_>,
    shown: &Shown,
) -> bool {
    let ((reference, was_said), (candidate, said)) = (reference, candidate);
    let nodes = &shown.nodes;
    if nodes.is_empty() {
        return false;
    }
    if matches!(reference, Outcome::Failed(_)) {
        let Some((element, root)) = &shown.stated else {
            return false;
        };
        let as_stated = |(head, records): (&[u8], Vec<Record<'_>>)| {
            records.iter().all(|(keyspace, ..)| *keyspace != DATA)
                && stated_by(head) == Some((element.as_slice(), root.as_slice()))
        };
        return refused_for_its_element(was_said)
            && dumped(candidate)
                .and_then(dump_records)
                .is_some_and(as_stated);
    }
    let Some((head, records)) = dumped(reference).and_then(dump_records) else {
        return false;
    };
    let a_node = |(keyspace, key, _): &Record<'_>| *keyspace == DATA && nodes.contains(*key);
    if !records.iter().any(a_node) {
        return false;
    }
    match candidate {
        Outcome::Failed(_) => refused_the_dump(said),
        returned => {
            let Some((its_head, its_records)) = dumped(returned).and_then(dump_records) else {
                return false;
            };
            // Each record of the reference, in its order, is the
            // candidate's next one or a node, which it may lack.
            let mut its = its_records.iter().peekable();
            let mut lacks = 0;
            for record in &records {
                if its.peek().copied() == Some(record) {
                    its.next();
                } else if a_node(record) {
                    lacks += 1;
                } else {
                    return false;
                }
            }
            its_head == head && its.next().is_none() && lacks > 0
        }
    }
}

/// The words of GroveDB's refusal of an append, or of a read, for a
/// store that does not fit the element of its tree. Of the kinds that
/// keep flat records one refuses so; the others take an append over
/// records that their element does not count, and answer a read by
/// what their element counts.
const STORE_UNLIKE_ITS_ELEMENT: [&str; 1] = ["invalid frontier data"];

/// Whether `op` appends to a tree that keeps flat records and has none
/// by its element, under whose prefix the reference holds a record that
/// is no node of a keyed child and the candidate holds none such, as
/// the block of each sees its database: asked before the operation.
/// Such a tree was made again where a tree with records of its own was
/// removed and the reference kept them; a keyed child that it got since
/// is a node on both.
pub fn appends_over_kept_records<'a, 'b, A: StreamEngine, B: StreamEngine>(
    reference: (&'a Db<A>, &Tx<'a, A>),
    candidate: (&'b Db<B>, &Tx<'b, B>),
    op: &Op,
    grove_version: &GroveVersion,
) -> bool {
    let path = match op {
        Op::Write(Write::Append { path, .. }) => path,
        Op::Batch(ops) | Op::FlagsBatch(ops) => match ops.as_slice() {
            [BatchOp::Append { path, .. }] => path,
            _ => return false,
        },
        _ => return false,
    };
    let held = |held: Option<(Element, bool)>| held.map(|(_, a_record)| a_record);
    held(holds_under_an_empty_tree(reference, path, grove_version)) == Some(true)
        && held(holds_under_an_empty_tree(candidate, path, grove_version)) == Some(false)
}

/// The element of the tree at `path`, where the tree keeps flat records
/// and has none by its element, and whether a record that is no node is
/// under its prefix.
fn holds_under_an_empty_tree<'db, E: StreamEngine>(
    (db, transaction): (&'db Db<E>, &Tx<'db, E>),
    path: &Path,
    grove_version: &GroveVersion,
) -> Option<(Element, bool)> {
    let (key, above) = path.split_last()?;
    let above: Vec<&[u8]> = above.iter().map(Vec::as_slice).collect();
    let element = db
        .get_raw(
            above.as_slice().into(),
            key,
            Some(transaction),
            grove_version,
        )
        .value
        .ok()?;
    let empty = element.uses_non_merk_data_storage() && element.non_merk_entry_count() == Some(0);
    if !empty {
        return None;
    }
    let a_record = a_record_that_is_no_node_is_under(db, transaction, path, grove_version).ok()?;
    Some((element, a_record))
}

/// The typed read of an append-only tree that `op` is, through the
/// transaction of the block, with the path of the tree.
fn typed_read(op: &Op) -> Option<(&Path, TreeRead)> {
    let (Op::Read(read) | Op::Transaction(TransactionOp::BlockRead(read))) = op else {
        return None;
    };
    match read {
        Read::Tree { path, read } => Some((path, *read)),
        _ => None,
    }
}

/// Where `op` is a typed read of a tree that keeps flat records and has
/// none by its element, under whose prefix the reference holds a record
/// that is no node of a keyed child and the candidate holds none such,
/// as the block of each sees its database: the element of the tree,
/// which is the same on both, and the read. Asked before the operation.
/// It is the tree of [`appends_over_kept_records`], read before
/// anything was appended to it.
pub fn reads_over_kept_records<'a, 'b, A: StreamEngine, B: StreamEngine>(
    reference: (&'a Db<A>, &Tx<'a, A>),
    candidate: (&'b Db<B>, &Tx<'b, B>),
    op: &Op,
    grove_version: &GroveVersion,
) -> Option<(Element, TreeRead)> {
    let (path, read) = typed_read(op)?;
    let (was, kept) = holds_under_an_empty_tree(reference, path, grove_version)?;
    let (is, held) = holds_under_an_empty_tree(candidate, path, grove_version)?;
    (was == is && kept && !held).then_some((is, read))
}

/// The key of the tree that [`answer_where_nothing_was_kept`] makes.
const MADE_FRESH: &[u8] = b"made-fresh";

/// What a tree of `element` answers to `read` where nothing was kept:
/// such a tree is made in `fresh`, a grove that holds nothing, and read
/// there as a step of a case is. None where the tree cannot be made.
pub fn answer_where_nothing_was_kept<'db, E: StreamEngine>(
    fresh: &'db Db<E>,
    element: &Element,
    read: TreeRead,
    grove_version: &'db GroveVersion,
) -> Option<Outcome> {
    let mut runner = Runner::new(fresh, grove_version).ok()?;
    let made = Op::Write(Write::Insert {
        path: Vec::new(),
        key: MADE_FRESH.to_vec(),
        element: element.clone(),
    });
    if runner.step(&made).ok()?.step.failed() {
        return None;
    }
    let read = Op::Read(Read::Tree {
        path: vec![MADE_FRESH.to_vec()],
        read,
    });
    Some(runner.step(&read).ok()?.step.outcome)
}

/// Whether the engines answered an append into such a tree
/// ([`appends_over_kept_records`]), or a typed read of it
/// ([`reads_over_kept_records`]), as RocksDB and LigninDB do:
/// the reference refused it, and its remarks `said` hold the words of a
/// store that does not fit the element of its tree; the candidate took
/// it.
pub fn refused_over_kept_records(reference: &Step, candidate: &Step, said: &[String]) -> bool {
    let unlike = |remark: &String| {
        STORE_UNLIKE_ITS_ELEMENT
            .iter()
            .any(|words| remark.contains(words))
    };
    reference.failed() && !candidate.failed() && said.iter().any(unlike)
}

/// The stream of a dump (`GroveDb::dump_subtree`), taken apart: what
/// stands before its records, which is the element of the tree and the
/// root its records give, and its records, each with the number of its
/// keyspace, its key and its bytes. None for a stream that is no dump.
pub fn dump_records(stream: &[u8]) -> Option<(&[u8], Vec<Record<'_>>)> {
    let mut rest = Rest(stream);
    if rest.take(8)? != b"GRVSUBT\0" || rest.number()? != 1 {
        return None;
    }
    let element = rest.number()?;
    rest.take(element)?;
    rest.take(32)?;
    let head = stream.len() - rest.0.len();
    let mut records = Vec::new();
    loop {
        let keyspace = rest.take(1)?[0];
        if keyspace == 0 {
            break;
        }
        let key = rest.number()?;
        let key = rest.take(key)?;
        let value = rest.number()?;
        let value = rest.take(value)?;
        records.push((keyspace, key, value));
    }
    let count = u64::from_be_bytes(rest.take(8)?.try_into().ok()?);
    rest.take(32)?;
    let whole = count == records.len() as u64 && rest.0.is_empty();
    whole.then_some((&stream[..head], records))
}

/// The bytes of the element and the root that stand before the records
/// of a dump, of what [`dump_records`] gives as standing before them.
fn stated_by(head: &[u8]) -> Option<(&[u8], &[u8])> {
    let mut rest = Rest(head);
    rest.take(8)?;
    rest.number()?;
    let element = rest.number()?;
    let element = rest.take(element)?;
    let root = rest.take(32)?;
    rest.0.is_empty().then_some((element, root))
}

/// What is left of a stream that is taken apart.
struct Rest<'a>(&'a [u8]);

impl<'a> Rest<'a> {
    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let (taken, left) = self.0.split_at_checked(len)?;
        self.0 = left;
        Some(taken)
    }

    /// A length: four bytes, the highest first.
    fn number(&mut self) -> Option<usize> {
        let bytes = self.take(4)?.try_into().ok()?;
        Some(u32::from_be_bytes(bytes) as usize)
    }
}

/// A record of a dump: the number of its keyspace, its key, its bytes.
pub type Record<'a> = (u8, &'a [u8], &'a [u8]);

#[cfg(test)]
mod tests {
    use grovedb_version::version::GROVE_VERSIONS;

    use super::*;
    use crate::workload::{scopes::commits_beside_an_open_scope, StreamDigest};

    /// A case takes the scene by its seed alone: one case in four where
    /// the shape says so, every case where it says every one, none
    /// where it says none; and the place and the seed of its stream are
    /// the same under every share.
    #[test]
    fn a_case_takes_the_scene_by_its_seed_alone() {
        const SEEDS: u64 = 4000;
        let mut taken = 0;
        let mut placings = BTreeSet::new();
        for seed in 0..SEEDS {
            let always = draw(seed, 4, 4).expect("every case takes it");
            assert_eq!(draw(seed, 4, 4), Some(always));
            assert_eq!(draw(seed, 0, 4), None);
            let drawn = draw(seed, 1, 4);
            assert!(drawn.is_none_or(|drawn| drawn == always), "{seed}");
            taken += u64::from(drawn.is_some());
            placings.insert(format!("{:?}", always.0));
        }
        assert!((800..1200).contains(&taken), "{taken}");
        assert_eq!(placings.len(), 3);
    }

    /// What a run counts of a stream of which the reference takes every
    /// operation.
    fn counted(ops: &[Op]) -> Counts {
        let (mut watch, mut counts) = (Watch::default(), Counts::default());
        for op in ops {
            if let Some((act, children, standing)) = watch.met(op) {
                counts.count(act, children, standing);
            }
            watch.saw(op, Answer::Taken);
        }
        counts
    }

    /// The streams of 24 seeds that are the last of their cases, on
    /// every grove version: how many of their rounds put a second child
    /// beside a child tree with an item, and how many put an item at the
    /// key of one. A stream that is not the last of its case puts no
    /// second child beside one. The bounds are below and above what the
    /// 24 seeds give: 35 and 46 rounds with a second child, and 34 to
    /// 44 with an item at the key of the child tree.
    #[test]
    fn the_streams_put_a_child_beside_and_an_item_over_a_child_tree_in_some_rounds() {
        for grove_version in GROVE_VERSIONS.iter() {
            let number = grove_version.protocol_version;
            let features = Features::for_grove_version(grove_version);
            let (mut beside, mut over, mut over_elsewhere) = (0, 0, 0);
            for seed in 0..24u64 {
                let last = dealt_stream(seed, &features, true, false).1;
                let elsewhere = dealt_stream(seed, &features, false, false).1;
                assert_eq!(elsewhere.beside, 0, "seed {seed}, grove version {number}");
                beside += last.beside;
                over += last.over;
                over_elsewhere += elsewhere.over;
            }
            println!(
                "DEALT grove version {number}: beside {beside}, over {over}, {over_elsewhere}"
            );
            assert!(BESIDE_IN_24.contains(&beside), "{beside} on {number}");
            assert!(OVER_IN_24.contains(&over), "{over} on {number}");
            assert!(
                OVER_IN_24.contains(&over_elsewhere),
                "{over_elsewhere} on {number}"
            );
        }
    }

    /// See the test above.
    const BESIDE_IN_24: std::ops::RangeInclusive<usize> = 24..=60;
    /// See the test above.
    const OVER_IN_24: std::ops::RangeInclusive<usize> = 24..=60;

    /// The streams of 24 seeds on every grove version. A stream is a
    /// function of its seed and of the features of its grove version.
    /// It makes its root key first and writes nowhere else. Where every
    /// operation is taken, every act that the grove version has meets
    /// every state of the children, but for the moves and the loads of
    /// a tree with children, which a stream has only as the last of
    /// its case; and among the streams every act meets every standing
    /// of the set-up. The rounds at which a case can end come last,
    /// and a clear among them ends the set-up of a round over a cleared
    /// tree. No read of a stream is one that GroveDB proves,
    /// no operation commits beside an open undo scope, and the pending
    /// drops are flushed right after a commit alone.
    #[test]
    fn a_stream_has_every_act_with_every_state_of_the_children() {
        for grove_version in GROVE_VERSIONS.iter() {
            let number = grove_version.protocol_version;
            let features = Features::for_grove_version(grove_version);
            let mut by_standing = Counts::default();
            for seed in 0..24u64 {
                let what = format!("seed {seed}, grove version {number}");
                for last in [false, true] {
                    let ops = stream(seed, &features, last);
                    assert_eq!(ops, stream(seed, &features, last), "{what}");
                    assert_ne!(ops, stream(seed + 1, &features, last), "{what}");
                    let first = insert(&Vec::new(), ROOT, Element::empty_tree());
                    assert_eq!(ops[..2], [first, Op::Commit], "{what}");
                    let counts = counted(&ops);
                    by_standing.add(&counts);
                    for act in Act::ALL {
                        for state in Children::ALL {
                            let met = counts.of(act, state) > 0;
                            let expected =
                                act.is_for(&features) && (last || !ends_cases(act, state));
                            assert_eq!(met, expected, "{what}: {act:?} {state:?} {last}");
                        }
                    }
                    // The rounds at which a case can end come after
                    // every other round. A clear among them ends the
                    // set-up of a round over a cleared tree: until a
                    // tree of another type is written over the tree
                    // that was cleared, every act is an append to that
                    // tree or a clear of it.
                    let mut ending = false;
                    let mut cleared: Option<Path> = None;
                    let mut watch = Watch::default();
                    for op in &ops {
                        if let Some((act, state, _)) = watch.met(op) {
                            let ends = ends_cases(act, state);
                            let of_a_set_up = ending && act == Act::Clear;
                            let follows = act == Act::Append || of_a_set_up;
                            assert!(ends || !ending || follows, "{what}: {op:?}");
                            if let Some(tree) = &cleared {
                                let over = Act::OVER_ANOTHER_TYPE.contains(&act);
                                assert!(follows || over, "{what}: after a clear: {op:?}");
                                assert_eq!(tree_of(op).as_ref(), Some(tree), "{what}: {op:?}");
                                if over {
                                    cleared = None;
                                }
                            }
                            if of_a_set_up {
                                cleared = tree_of(op);
                            }
                            ending |= ends;
                        }
                        watch.saw(op, Answer::Taken);
                    }
                    assert_eq!(cleared, None, "{what}: a clear that no act follows");
                    for (at, op) in ops.iter().enumerate().skip(1) {
                        let under_the_root = match op {
                            Op::Write(Write::Insert { path, .. })
                            | Op::Write(Write::Delete { path, .. })
                            | Op::Write(Write::ClearSubtree { path })
                            | Op::Write(Write::Append { path, .. })
                            | Op::Write(Write::DropFlat { path, .. })
                            | Op::Write(Write::LoadSubtree { path, .. }) => {
                                path.first().is_some_and(|root| root == ROOT)
                            }
                            Op::Write(other) => panic!("{what}: {other:?}"),
                            Op::Batch(batch) => batch
                                .iter()
                                .all(|op| op.path().first().is_some_and(|root| root == ROOT)),
                            Op::Read(Read::Query(_)) => panic!("{what}: a read that is proved"),
                            Op::Read(Read::PathQuery { proven, .. }) => !proven,
                            Op::FlushPendingDrops => ops[at - 1] == Op::Commit,
                            _ => true,
                        };
                        assert!(under_the_root, "{what}: operation {at}: {op:?}");
                    }
                    assert_eq!(commits_beside_an_open_scope(&ops), Vec::<usize>::new());
                }
            }
            for act in Act::ALL.into_iter().filter(|act| act.is_for(&features)) {
                for standing in Standing::ALL {
                    let met = by_standing.at(act, standing);
                    assert!(met > 0, "grove version {number}: {act:?} {standing:?}");
                }
            }
        }
    }

    /// The tree of the scene that `op` appends to, clears, or puts an
    /// element at the key of.
    fn tree_of(op: &Op) -> Option<Path> {
        match op {
            Op::Write(Write::Append { path, .. }) | Op::Write(Write::ClearSubtree { path }) => {
                Some(path.clone())
            }
            Op::Write(Write::Insert { path, key, .. }) => Some(joined(path, key)),
            Op::Batch(ops) => match ops.as_slice() {
                [BatchOp::Append { path, .. }] => Some(path.clone()),
                [BatchOp::InsertOrReplace { path, key, .. }] => Some(joined(path, key)),
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether `op` is a direct insert at the key of a tree of the scene
    /// that stands, as `watch` has it: GroveDB refuses it, since an
    /// insert replaces no tree as the workload applies it.
    fn replaces_no_tree(watch: &Watch, op: &Op) -> bool {
        matches!(op, Op::Write(Write::Insert { .. })) && watch.met(op).is_some()
    }

    /// What the reference answers `op` where it takes every operation
    /// but a direct insert that replaces no tree.
    fn answered(watch: &Watch, op: &Op) -> Answer {
        match replaces_no_tree(watch, op) {
            true => Answer::Refused,
            false => Answer::Taken,
        }
    }

    /// The first and the second kind of tree that keeps flat records.
    fn kinds() -> [(Element, AppendKind); 2] {
        let kinds = append_tree_kinds(false);
        [0, 1].map(|at| (kinds[at].1.clone(), kinds[at].2))
    }

    fn tree() -> Element {
        kinds()[0].0.clone()
    }

    /// A round alone is the root key of the scene and one tree: its act
    /// meets the children and the set-up that were asked for, on every
    /// grove version that has the act, where every operation is taken.
    /// A tree that was asked for without records of its own has none
    /// appended before the act, and one that was asked for with them
    /// has.
    #[test]
    fn a_round_alone_meets_the_children_and_the_set_up_it_was_asked_for() {
        let appends = |op: &Op| match op {
            Op::Write(Write::Append { .. }) => true,
            Op::Batch(ops) => matches!(ops.as_slice(), [BatchOp::Append { .. }]),
            _ => false,
        };
        for grove_version in GROVE_VERSIONS.iter() {
            let number = grove_version.protocol_version;
            let features = Features::for_grove_version(grove_version);
            for act in Act::ALL {
                for state in Children::ALL {
                    for standing in Standing::ALL {
                        for with_records in [false, true] {
                            let what = format!(
                                "{act:?} {state:?} {standing:?} {with_records} on {number}"
                            );
                            let asked = (act, state, standing);
                            let Some(ops) = round_of(7, &features, asked, with_records) else {
                                assert!(!act.is_for(&features), "{what}");
                                continue;
                            };
                            let again = round_of(7, &features, asked, with_records);
                            assert_eq!(Some(&ops), again.as_ref());
                            let first = insert(&Vec::new(), ROOT, Element::empty_tree());
                            assert_eq!(ops[..2], [first, Op::Commit], "{what}");
                            let mut watch = Watch::default();
                            let mut met = Vec::new();
                            // Whether a record was appended before the
                            // first act that is no append.
                            let mut appended = None;
                            let mut seen = false;
                            for op in &ops {
                                let now = watch.met(op);
                                let of_the_act = |(now, ..): &(Act, _, _)| *now == act;
                                if act != Act::Append && now.as_ref().is_some_and(of_the_act) {
                                    appended.get_or_insert(seen);
                                }
                                seen |= appends(op);
                                met.extend(now);
                                watch.saw(op, Answer::Taken);
                            }
                            assert!(met.contains(&asked), "{what}: {met:?}");
                            if act != Act::Append {
                                assert_eq!(appended, Some(with_records), "{what}");
                            }
                            assert_eq!(commits_beside_an_open_scope(&ops), Vec::<usize>::new());
                        }
                    }
                }
            }
        }
    }

    fn tree_at(key: &[u8]) -> Path {
        joined(&root(), key)
    }

    fn batch(op: BatchOp) -> Op {
        Op::Batch(vec![op])
    }

    fn clear(key: &[u8]) -> Op {
        Op::Write(Write::ClearSubtree { path: tree_at(key) })
    }

    fn delete_child(key: &[u8], child: &[u8]) -> Op {
        batch(BatchOp::Delete {
            path: tree_at(key),
            key: child.to_vec(),
        })
    }

    /// A run follows the children of a tree by the operations that the
    /// reference took: none, one, several, some deleted, all deleted, a
    /// child tree with an item below it. A clear takes them away, a
    /// move takes them to the new key, and an operation that the
    /// reference refused changes nothing.
    #[test]
    fn the_children_of_a_tree_are_what_the_taken_operations_made_of_them() {
        let mut watch = Watch::default();
        let key = b"t".as_slice();
        let children = |watch: &Watch| watch.met(&clear(key)).map(|(_, children, _)| children);
        assert_eq!(children(&watch), None, "no tree stands");
        let took = |watch: &mut Watch, op: Op| watch.saw(&op, Answer::Taken);
        took(&mut watch, insert(&root(), key, tree()));
        assert_eq!(children(&watch), Some(Children::None));
        took(
            &mut watch,
            insert(&tree_at(key), b"key-0", Element::new_item(vec![1])),
        );
        assert_eq!(children(&watch), Some(Children::One));
        // Refused: nothing changes.
        let second = insert(&tree_at(key), b"key-1", Element::new_item(vec![2]));
        watch.saw(&second, Answer::Refused);
        assert_eq!(children(&watch), Some(Children::One));
        took(&mut watch, second);
        assert_eq!(children(&watch), Some(Children::Several));
        watch.saw(&delete_child(key, b"key-0"), Answer::Refused);
        assert_eq!(children(&watch), Some(Children::Several));
        took(&mut watch, delete_child(key, b"key-0"));
        assert_eq!(children(&watch), Some(Children::SomeDeleted));
        // A key that held no child.
        took(&mut watch, delete_child(key, b"key-3"));
        assert_eq!(children(&watch), Some(Children::SomeDeleted));
        took(&mut watch, delete_child(key, b"key-1"));
        assert_eq!(children(&watch), Some(Children::AllDeleted));
        // A child put again is no longer deleted.
        took(
            &mut watch,
            insert(&tree_at(key), b"key-1", Element::empty_tree()),
        );
        assert_eq!(children(&watch), Some(Children::SomeDeleted));
        let below = joined(&tree_at(key), b"key-1");
        took(
            &mut watch,
            insert(&below, BELOW, Element::new_item(vec![3])),
        );
        assert_eq!(children(&watch), Some(Children::TreeWithAnItem));

        // A move takes the tree and its children to the new key.
        let moved = b"m".as_slice();
        let to = batch(BatchOp::Move {
            path: root(),
            key: key.to_vec(),
            new_key: moved.to_vec(),
        });
        assert_eq!(watch.met(&to).map(|(act, ..)| act), Some(Act::Move));
        took(&mut watch, to);
        assert_eq!(children(&watch), None);
        let at_the_new_key = watch.met(&clear(moved)).map(|(_, children, _)| children);
        assert_eq!(at_the_new_key, Some(Children::TreeWithAnItem));
        took(&mut watch, clear(moved));
        let cleared = watch.met(&clear(moved)).map(|(_, children, _)| children);
        assert_eq!(cleared, Some(Children::None));
    }

    /// The acts of the scene by their operations, each at a tree that
    /// stands. An operation that puts a tree where none stands is none,
    /// and neither is a batch of two operations.
    #[test]
    fn an_act_is_an_operation_on_a_tree_that_stands() {
        let key = b"t".as_slice();
        let (path, at) = (root(), key.to_vec());
        let put = |element: Element| BatchOp::InsertOrReplace {
            path: root(),
            key: key.to_vec(),
            element,
        };
        let acts = [
            (
                Op::Write(Write::Append {
                    path: tree_at(key),
                    entry: append_entry(kinds()[0].1, &mut Rng::derive(1, FLAT, 3)),
                }),
                Act::Append,
            ),
            (clear(key), Act::Clear),
            (
                Op::Write(Write::DropFlat {
                    path: path.clone(),
                    key: at.clone(),
                }),
                Act::Drop,
            ),
            (
                insert(&path, key, Element::new_item(vec![1])),
                Act::ItemOver,
            ),
            (batch(put(Element::empty_tree())), Act::TreeOver),
            (batch(put(Element::empty_sum_tree())), Act::TreeOver),
            (batch(put(tree())), Act::SameKindOver),
            (batch(put(kinds()[1].0.clone())), Act::OtherKindOver),
            (
                batch(BatchOp::Delete {
                    path: path.clone(),
                    key: at.clone(),
                }),
                Act::BatchDelete,
            ),
            (
                Op::Read(Read::DumpSubtree {
                    path: path.clone(),
                    key: at.clone(),
                }),
                Act::Dump,
            ),
            (
                Op::Transaction(TransactionOp::BlockRead(Read::DumpSubtree {
                    path: path.clone(),
                    key: at.clone(),
                })),
                Act::Dump,
            ),
            (
                Op::Write(Write::LoadSubtree {
                    path: path.clone(),
                    key: at.clone(),
                    to: b"c".to_vec(),
                }),
                Act::Load,
            ),
        ];
        let mut watch = Watch::default();
        for (op, _) in &acts {
            assert_eq!(watch.met(op), None, "no tree stands: {op:?}");
        }
        watch.saw(&insert(&root(), key, tree()), Answer::Taken);
        for (op, act) in &acts {
            let met = watch.met(op).map(|(act, ..)| act);
            assert_eq!(met, Some(*act), "{op:?}");
        }
        // Elsewhere, through a snapshot, with a second operation, and a
        // direct delete of the tree.
        let elsewhere = Op::Write(Write::ClearSubtree {
            path: vec![b"other".to_vec(), key.to_vec()],
        });
        let deleted = Op::Write(Write::Delete {
            path: path.clone(),
            key: at.clone(),
        });
        let through_a_snapshot = Op::Transaction(TransactionOp::SnapshotRead(Read::DumpSubtree {
            path: path.clone(),
            key: at.clone(),
        }));
        let two = Op::Batch(vec![put(tree()), put(tree())]);
        for op in [elsewhere, through_a_snapshot, two, deleted] {
            assert_eq!(watch.met(&op), None, "{op:?}");
        }
        // An item stands at the key: no act.
        watch.saw(
            &insert(&root(), key, Element::new_item(vec![1])),
            Answer::Taken,
        );
        for (op, _) in &acts {
            assert_eq!(watch.met(op), None, "an item stands: {op:?}");
        }

        // A batch that moves the tree above a tree that stands is an act
        // on that tree, which is under the new key from then on.
        let mut watch = Watch::default();
        let holder = b"h".as_slice();
        let above = joined(&root(), holder);
        let took = |watch: &mut Watch, op: Op| watch.saw(&op, Answer::Taken);
        took(&mut watch, insert(&root(), holder, Element::empty_tree()));
        let move_above = batch(BatchOp::Move {
            path: root(),
            key: holder.to_vec(),
            new_key: b"n".to_vec(),
        });
        assert_eq!(watch.met(&move_above), None, "no tree stands under it");
        took(&mut watch, insert(&above, key, tree()));
        let child = insert(&joined(&above, key), b"key-0", Element::new_item(vec![1]));
        took(&mut watch, child);
        let met = watch.met(&move_above);
        let expected = (Act::MoveAbove, Children::One, Standing::InTheBlock);
        assert_eq!(met, Some(expected));
        took(&mut watch, move_above.clone());
        assert_eq!(watch.met(&move_above), None, "the tree above is gone");
        let there = Op::Write(Write::ClearSubtree {
            path: vec![ROOT.to_vec(), b"n".to_vec(), key.to_vec()],
        });
        let met = watch.met(&there).map(|(act, children, _)| (act, children));
        assert_eq!(met, Some((Act::Clear, Children::One)));
        // An element written over the tree above takes the tree away.
        took(
            &mut watch,
            insert(&root(), b"n", Element::new_item(vec![1])),
        );
        assert_eq!(watch.met(&there), None);
    }

    /// The standing of a set-up: in the block until a commit that the
    /// reference took, committed after it, and in the block again after
    /// a write to the tree. A rollback that takes the tree away, of the
    /// block, to a savepoint or of an undo scope, leaves the key as one
    /// whose tree was rolled back, and a tree made there again is made
    /// again. A rollback that leaves the tree standing does not.
    #[test]
    fn the_standing_of_a_set_up_follows_commits_and_rollbacks() {
        let key = b"t".as_slice();
        let standing = |watch: &Watch| watch.met(&clear(key)).map(|(.., standing)| standing);
        let made = || insert(&root(), key, tree());
        let child = || insert(&tree_at(key), b"key-0", Element::new_item(vec![1]));
        let step = |step| Op::Transaction(step);

        let mut watch = Watch::default();
        watch.saw(&made(), Answer::Taken);
        assert_eq!(standing(&watch), Some(Standing::InTheBlock));
        watch.saw(&Op::Commit, Answer::Refused);
        assert_eq!(standing(&watch), None, "a refused commit: nothing is known");
        watch.saw(&made(), Answer::Taken);
        watch.saw(&Op::Commit, Answer::Taken);
        assert_eq!(standing(&watch), Some(Standing::Committed));
        watch.saw(&child(), Answer::Taken);
        assert_eq!(standing(&watch), Some(Standing::InTheBlock));
        // A rollback of the block returns the tree as it was committed.
        watch.saw(&step(TransactionOp::Rollback), Answer::Taken);
        assert_eq!(standing(&watch), Some(Standing::Committed));
        // A rollback of the act alone: the tree stood before and after.
        watch.saw(&step(TransactionOp::SetSavepoint), Answer::Taken);
        watch.saw(&clear(key), Answer::Taken);
        watch.saw(&step(TransactionOp::RollbackToSavepoint), Answer::Taken);
        assert_eq!(standing(&watch), Some(Standing::Committed));

        for (mark, back) in [
            (
                TransactionOp::SetSavepoint,
                TransactionOp::RollbackToSavepoint,
            ),
            (
                TransactionOp::BeginUndoScope,
                TransactionOp::RollbackUndoScope,
            ),
        ] {
            let mut watch = Watch::default();
            watch.saw(&step(mark.clone()), Answer::Taken);
            watch.saw(&made(), Answer::Taken);
            assert_eq!(standing(&watch), Some(Standing::InTheBlock));
            // A refused rollback changes nothing.
            watch.saw(&step(TransactionOp::RollbackUndoScope), Answer::Refused);
            assert_eq!(standing(&watch), Some(Standing::InTheBlock));
            watch.saw(&step(back), Answer::Taken);
            assert_eq!(standing(&watch), None, "the tree is gone");
            watch.saw(&made(), Answer::Taken);
            assert_eq!(standing(&watch), Some(Standing::MadeAgain));
            watch.saw(&Op::Commit, Answer::Taken);
            assert_eq!(standing(&watch), Some(Standing::MadeAgain));
        }

        // A scope that is finished keeps what it wrote, and a commit
        // that both engines refuse for its undo scopes returns to the
        // last commit.
        let mut watch = Watch::default();
        watch.saw(&step(TransactionOp::BeginUndoScope), Answer::Taken);
        watch.saw(&made(), Answer::Taken);
        watch.saw(&step(TransactionOp::FinishUndoScope), Answer::Taken);
        assert_eq!(standing(&watch), Some(Standing::InTheBlock));
        watch.saw(&Op::Commit, Answer::RefusedForItsUndo);
        assert_eq!(standing(&watch), None);
        watch.saw(&made(), Answer::Taken);
        assert_eq!(standing(&watch), Some(Standing::MadeAgain));
    }

    /// The counts add up, and their lines name every act with its
    /// counts by the state of the children and by the standing of the
    /// set-up. No act, no line.
    #[test]
    fn the_counts_are_printed_by_act() {
        let mut counts = Counts::default();
        assert!(counts.is_empty() && counts.lines().is_empty());
        counts.count(Act::Clear, Children::Several, Standing::Committed);
        counts.count(Act::Clear, Children::Several, Standing::MadeAgain);
        counts.count(Act::Load, Children::None, Standing::InTheBlock);
        let mut sum = counts;
        sum.add(&counts);
        assert_eq!(sum.of(Act::Clear, Children::Several), 4);
        assert_eq!(sum.at(Act::Clear, Standing::MadeAgain), 2);
        assert_eq!(sum.of(Act::Load, Children::None), 2);
        assert_eq!(sum.of(Act::Load, Children::One), 0);
        let lines = sum.lines();
        assert_eq!(lines.len(), 1 + Act::ALL.len());
        assert_eq!(
            lines[0],
            "acts on a tree that keeps flat records, by its keyed children (none, one, several, \
             some deleted, all deleted, a tree with an item) and by its set-up (in the block, \
             committed, rolled back and made again):"
        );
        assert!(
            lines.contains(&"  clear: 0 0 4 0 0 0; 0 2 2".to_string()),
            "{lines:?}"
        );
        assert!(
            lines.contains(&"  dump and load: 2 0 0 0 0 0; 2 0 0".to_string()),
            "{lines:?}"
        );
        assert!(
            lines.contains(&"  move: 0 0 0 0 0 0; 0 0 0".to_string()),
            "{lines:?}"
        );
    }

    /// A stream of a dump is taken apart into what stands before its
    /// records and its records. A stream that is cut, that states
    /// another count, or that goes on after its end is none.
    #[test]
    fn the_stream_of_a_dump_is_taken_apart() {
        let record = |keyspace: u8, key: &[u8], value: &[u8]| {
            let mut bytes = vec![keyspace];
            bytes.extend((key.len() as u32).to_be_bytes());
            bytes.extend(key);
            bytes.extend((value.len() as u32).to_be_bytes());
            bytes.extend(value);
            bytes
        };
        let stream = |records: &[Vec<u8>], stated: u64| {
            let mut bytes = b"GRVSUBT\0".to_vec();
            bytes.extend(1u32.to_be_bytes());
            bytes.extend(3u32.to_be_bytes());
            bytes.extend([7, 7, 7]);
            bytes.extend([9; 32]);
            bytes.extend(records.concat());
            bytes.push(0);
            bytes.extend(stated.to_be_bytes());
            bytes.extend([5; 32]);
            bytes
        };
        let records = [
            record(1, b"key-0", b"a node"),
            record(1, &[0x80, 0, 0, 0, 0, 0, 0, 0], b""),
            record(4, b"", b"meta"),
        ];
        let whole = stream(&records, 3);
        let (head, taken) = dump_records(&whole).expect("a dump");
        assert_eq!(head.len(), 8 + 4 + 4 + 3 + 32);
        assert_eq!(head, &whole[..head.len()]);
        let expected: Vec<Record<'_>> = vec![
            (1, b"key-0".as_slice(), b"a node".as_slice()),
            (1, [0x80, 0, 0, 0, 0, 0, 0, 0].as_slice(), b"".as_slice()),
            (4, b"".as_slice(), b"meta".as_slice()),
        ];
        assert_eq!(taken, expected);
        let empty = stream(&[], 0);
        let (_, none) = dump_records(&empty).expect("a dump of no record");
        assert!(none.is_empty());

        assert_eq!(dump_records(&stream(&records, 2)), None, "another count");
        for cut in [0, 7, 20, whole.len() - 40, whole.len() - 1] {
            assert_eq!(dump_records(&whole[..cut]), None, "cut at {cut}");
        }
        let mut longer = whole.clone();
        longer.push(0);
        assert_eq!(dump_records(&longer), None);
        let mut other = whole.clone();
        other[0] = b'X';
        assert_eq!(dump_records(&other), None);
        let mut later = whole;
        later[11] = 2;
        assert_eq!(dump_records(&later), None, "another version of the format");
    }

    /// A stream of a dump with these records, each by the number of its
    /// keyspace, its key and its bytes, behind `element`.
    fn dump_of(element: &[u8], records: &[(u8, &[u8], &[u8])]) -> Vec<u8> {
        let mut bytes = b"GRVSUBT\0".to_vec();
        bytes.extend(1u32.to_be_bytes());
        bytes.extend((element.len() as u32).to_be_bytes());
        bytes.extend(element);
        bytes.extend([9; 32]);
        for (keyspace, key, value) in records {
            bytes.push(*keyspace);
            bytes.extend((key.len() as u32).to_be_bytes());
            bytes.extend(*key);
            bytes.extend((value.len() as u32).to_be_bytes());
            bytes.extend(*value);
        }
        bytes.push(0);
        bytes.extend((records.len() as u64).to_be_bytes());
        bytes.extend([5; 32]);
        bytes
    }

    /// The outcome of a dump that returned `stream`.
    fn returned(stream: Vec<u8>) -> Outcome {
        Outcome::Returned(Value::Record(
            "value",
            vec![("value", Field::Bytes(stream))],
        ))
    }

    /// A dump of a tree with a node under its prefix is answered as the
    /// two engines do where the reference's stream has the node and the
    /// candidate refuses the dump in the words of a cursor that gives no
    /// value, or returns the reference's stream less the nodes. A
    /// candidate's stream that lacks another record, has one more, has
    /// other bytes in one, another order, another element, or the nodes
    /// too is none; nor is a refusal in other words, a reference that
    /// dumped no node, and a reference that refused.
    #[test]
    fn a_dump_without_the_nodes_is_the_reference_s_less_the_nodes() {
        let nodes = shown_of([b"key-0".to_vec(), b"key-2".to_vec()]);
        let position = [0u8, 0, 0, 0, 0, 0, 0, 1];
        let all: [(u8, &[u8], &[u8]); 5] = [
            (1, &position, b"a record"),
            (1, b"key-0", b"a node"),
            (1, b"key-2", b"another"),
            (2, b"key-0", b"aux under the key of a node"),
            (4, b"m", b"meta"),
        ];
        let less = [all[0], all[3], all[4]];
        let reference = returned(dump_of(b"tree", &all));
        let said = vec![format!("failed: refused: {NO_KEY_OR_VALUE}")];
        let nothing: Vec<String> = Vec::new();
        let shown = |candidate: &Outcome, said: &[String]| {
            dumped_without_the_nodes((&reference, &nothing), (candidate, said), &nodes)
        };

        assert!(shown(&returned(dump_of(b"tree", &less)), &nothing));
        assert!(shown(&Outcome::Failed("NotSupported".to_string()), &said));
        assert!(refused_the_dump(&said));

        // A refusal in other words, or with none.
        let other = vec!["failed: refused: the element does not name its subtree".to_string()];
        assert!(!shown(&Outcome::Failed("NotSupported".to_string()), &other));
        assert!(!shown(
            &Outcome::Failed("NotSupported".to_string()),
            &nothing
        ));
        assert!(!refused_the_dump(&other));
        // The candidate's stream lacks another record, or all of them.
        assert!(!shown(&returned(dump_of(b"tree", &less[..2])), &nothing));
        assert!(!shown(&returned(dump_of(b"tree", &less[1..])), &nothing));
        assert!(!shown(&returned(dump_of(b"tree", &[])), &nothing));
        // It has the nodes too, and lacks another record with them or
        // none.
        assert!(!shown(&returned(dump_of(b"tree", &all)), &nothing));
        assert!(!shown(&returned(dump_of(b"tree", &all[..4])), &nothing));
        // It has one of the two nodes.
        let with_one = [all[0], all[1], all[3], all[4]];
        assert!(shown(&returned(dump_of(b"tree", &with_one)), &nothing));
        // It has one more record, other bytes in one, or another order.
        let more = [all[0], all[3], all[4], (4, b"n".as_slice(), b"".as_slice())];
        assert!(!shown(&returned(dump_of(b"tree", &more)), &nothing));
        let other_bytes = [
            all[0],
            (2, b"key-0".as_slice(), b"other".as_slice()),
            all[4],
        ];
        assert!(!shown(&returned(dump_of(b"tree", &other_bytes)), &nothing));
        let other_order = [all[3], all[0], all[4]];
        assert!(!shown(&returned(dump_of(b"tree", &other_order)), &nothing));
        // Another element before the records.
        assert!(!shown(&returned(dump_of(b"item", &less)), &nothing));
        // No dump at all.
        assert!(!shown(&returned(b"no dump".to_vec()), &nothing));
        assert!(!shown(&Outcome::Returned(Value::Nothing), &nothing));

        // A record of another keyspace under the key of a node is none
        // of the nodes: a reference that dumped no node shows nothing.
        let no_node = returned(dump_of(b"tree", &less));
        let candidate = returned(dump_of(b"tree", &less));
        assert!(!dumped_without_the_nodes(
            (&no_node, &nothing),
            (&candidate, &nothing),
            &nodes
        ));
        let failed = Outcome::Failed("NotSupported".to_string());
        assert!(!dumped_without_the_nodes(
            (&no_node, &nothing),
            (&failed, &said),
            &nodes
        ));
        // A reference that refused the dump in the candidate's words
        // shows nothing.
        let refused = Outcome::Failed("NotSupported".to_string());
        assert!(!dumped_without_the_nodes(
            (&refused, &said),
            (&failed, &said),
            &nodes
        ));
        // With no node known under the prefix nothing is shown.
        let none = shown_of([]);
        assert!(!dumped_without_the_nodes(
            (&reference, &nothing),
            (&failed, &said),
            &none
        ));
    }

    /// A candidate's stream may lack one or more of the nodes under
    /// the prefix, and no other record; one that lacks none is no such
    /// answer.
    #[test]
    fn a_dump_may_lack_one_or_more_of_the_nodes_and_nothing_else() {
        let position = [0u8, 0, 0, 0, 0, 0, 0, 1];
        let all: [(u8, &[u8], &[u8]); 5] = [
            (1, &position, b"a record"),
            (1, b"key-0", b"a node"),
            (1, b"key-1", b"another"),
            (1, b"key-2", b"the last"),
            (4, b"m", b"meta"),
        ];
        let reference = returned(dump_of(b"tree", &all));
        let nothing: Vec<String> = Vec::new();
        let nodes = shown_of([b"key-0".to_vec(), b"key-1".to_vec(), b"key-2".to_vec()]);
        let shown = |records: &[(u8, &[u8], &[u8])]| {
            let candidate = returned(dump_of(b"tree", records));
            dumped_without_the_nodes((&reference, &nothing), (&candidate, &nothing), &nodes)
        };
        // One node is missing: the last, the first, the one between.
        assert!(shown(&[all[0], all[1], all[2], all[4]]));
        assert!(shown(&[all[0], all[2], all[3], all[4]]));
        assert!(shown(&[all[0], all[1], all[3], all[4]]));
        // Two, and all three.
        assert!(shown(&[all[0], all[1], all[4]]));
        assert!(shown(&[all[0], all[4]]));
        // Nothing is missing.
        assert!(!shown(&all));
        // A record that is no node is missing with a node, or alone.
        assert!(!shown(&[all[0], all[1], all[2]]));
        assert!(!shown(&[all[1], all[2], all[4]]));
        assert!(!shown(&all[..4]));
        // A node that the candidate holds has other bytes, or stands
        // elsewhere.
        let other: (u8, &[u8], &[u8]) = (1, b"key-0", b"other");
        assert!(!shown(&[all[0], other, all[2], all[4]]));
        assert!(!shown(&[all[0], all[2], all[1], all[4]]));
    }

    /// An append is answered as the two engines do over records that
    /// the reference kept where the reference refuses it in the words
    /// of a store that does not fit its element and the candidate takes
    /// it.
    #[test]
    fn an_append_refused_over_kept_records_is_one_in_those_words() {
        let taken = || step_of(Outcome::Returned(Value::Nothing), None);
        let failed = || step_of(Outcome::Failed("CommitmentTreeError".to_string()), None);
        let said = vec![format!(
            "failed: commitment tree error: {}: frontier tree_size (1) != bulk tree total_count (0)",
            STORE_UNLIKE_ITS_ELEMENT[0]
        )];
        let other = vec!["failed: path key not found".to_string()];
        let nothing: Vec<String> = Vec::new();
        assert!(refused_over_kept_records(&failed(), &taken(), &said));
        assert!(!refused_over_kept_records(&failed(), &taken(), &other));
        assert!(!refused_over_kept_records(&failed(), &taken(), &nothing));
        assert!(!refused_over_kept_records(&failed(), &failed(), &said));
        assert!(!refused_over_kept_records(&taken(), &taken(), &said));
        assert!(!refused_over_kept_records(&taken(), &failed(), &said));
    }

    /// A dump of a tree with a node under its prefix and no record of
    /// its own is answered as the two engines do where the reference
    /// refuses it in the words of an element that names no record, and
    /// the candidate returns a stream with no record of the data
    /// keyspace, which states the element and the root that the
    /// reference has for the tree. A candidate that refused, a stream
    /// with a record of the data keyspace, one that states another
    /// element or another root, no dump, a refusal of the reference in
    /// other words or with none, a reference that gave no root, and no
    /// node known under the prefix are none.
    #[test]
    fn a_dump_that_the_reference_refuses_for_its_element_has_no_data_on_the_candidate() {
        let nodes = shown_of([b"key-0".to_vec()]);
        let refused = Outcome::Failed("NotSupported".to_string());
        let said = vec![format!("failed: refused: {NAMES_NOT_WHAT_IT_HOLDS}")];
        let nothing: Vec<String> = Vec::new();
        let shown = |was_said: &[String], candidate: &Outcome, said: &[String]| {
            dumped_without_the_nodes((&refused, was_said), (candidate, said), &nodes)
        };
        assert!(refused_for_its_element(&said));
        assert!(!refused_the_dump(&said));

        let no_record = returned(dump_of(b"tree", &[]));
        assert!(shown(&said, &no_record, &nothing));
        let beside: [(u8, &[u8], &[u8]); 3] = [
            (2, b"key-0", b"aux under the key of a node"),
            (3, b"", b"key-0"),
            (4, b"m", b"meta"),
        ];
        let no_data = returned(dump_of(b"tree", &beside));
        assert!(shown(&said, &no_data, &nothing));

        // The reference refused in other words, or with none.
        let other = vec![format!("failed: refused: {NO_KEY_OR_VALUE}")];
        assert!(!refused_for_its_element(&other));
        assert!(!shown(&other, &no_data, &nothing));
        assert!(!shown(&nothing, &no_data, &nothing));
        // The candidate refused too, in those words or in its own.
        assert!(!shown(&said, &refused, &said));
        assert!(!shown(&said, &refused, &other));
        // Its stream has a record of the data keyspace: a node, or one
        // of the tree.
        let a_node: [(u8, &[u8], &[u8]); 2] = [(1, b"key-0", b"a node"), beside[2]];
        assert!(!shown(
            &said,
            &returned(dump_of(b"tree", &a_node)),
            &nothing
        ));
        let position = [0u8, 0, 0, 0, 0, 0, 0, 1];
        let a_record: [(u8, &[u8], &[u8]); 2] = [(1, &position, b"a record"), beside[2]];
        assert!(!shown(
            &said,
            &returned(dump_of(b"tree", &a_record)),
            &nothing
        ));
        // No dump at all.
        assert!(!shown(&said, &returned(b"no dump".to_vec()), &nothing));
        assert!(!shown(&said, &Outcome::Returned(Value::Nothing), &nothing));
        // Its stream states another element, or another root.
        let another = returned(dump_of(b"another tree", &beside));
        assert!(!shown(&said, &another, &nothing));
        let mut rooted = dump_of(b"tree", &beside);
        rooted[8 + 4 + 4 + b"tree".len()] ^= 1;
        assert!(!shown(&said, &returned(rooted), &nothing));
        // The reference gave no root for the tree, or counted a record.
        let unstated = Shown {
            stated: None,
            ..nodes.clone()
        };
        assert!(!dumped_without_the_nodes(
            (&refused, &said),
            (&no_data, &nothing),
            &unstated
        ));
        // With no node known under the prefix nothing is shown.
        let none = shown_of([]);
        assert!(!dumped_without_the_nodes(
            (&refused, &said),
            (&no_data, &nothing),
            &none
        ));
    }

    /// What the reference shows of a tree with these nodes under its
    /// prefix, whose dump states what [`dump_of`] puts before the
    /// records of a tree.
    fn shown_of<const N: usize>(nodes: [Vec<u8>; N]) -> Shown {
        Shown {
            nodes: nodes.into(),
            stated: Some((b"tree".to_vec(), [9; 32])),
        }
    }

    /// A load of such a dump is answered as the two engines do where
    /// both took it and answered alike in every part; where the
    /// candidate refused it in the words of its dump, charged nothing
    /// and with the root hash it had, whatever the reference answered;
    /// and where the reference refused it for its element and the
    /// candidate has the root hash it had, whether it took the load or
    /// refused it. Not so where the two took it with another cost or
    /// another root hash, where the candidate was charged for a dump
    /// that it refused, where its root hash is another than it had, or
    /// where it had none.
    #[test]
    fn a_load_beside_the_nodes_is_taken_alike_or_refused_at_a_dump_with_nothing_written() {
        let (before, after) = (Some([1; 32]), Some([2; 32]));
        let taken = |root| step_of(Outcome::Returned(Value::Nothing), root);
        let failed = |root| step_of(Outcome::Failed("NotSupported".to_string()), root);
        let charged = |step: Step| Step {
            cost: OperationCost {
                seek_count: 1,
                ..Default::default()
            },
            ..step
        };
        let no_value = vec![format!("failed: refused: {NO_KEY_OR_VALUE}")];
        let no_record = vec![format!("failed: refused: {NAMES_NOT_WHAT_IT_HOLDS}")];
        let nothing: Vec<String> = Vec::new();
        let shown = |reference: (&Step, &Vec<String>), candidate: (&Step, &Vec<String>)| {
            loaded_beside_the_nodes(
                (reference.0, reference.1.as_slice()),
                (candidate.0, candidate.1.as_slice()),
                before,
            )
        };
        // Both took it alike.
        assert!(shown((&taken(after), &nothing), (&taken(after), &nothing)));
        let both = charged(taken(after));
        assert!(shown((&both, &nothing), (&both, &nothing)));
        // The candidate refused at its dump.
        assert!(shown(
            (&taken(after), &nothing),
            (&failed(before), &no_value)
        ));
        assert!(shown(
            (&failed(before), &nothing),
            (&failed(before), &no_value)
        ));
        assert!(shown(
            (&failed(before), &no_record),
            (&failed(before), &no_value)
        ));
        // The reference refused at its dump.
        assert!(shown(
            (&failed(before), &no_record),
            (&taken(before), &nothing)
        ));
        assert!(shown(
            (&failed(before), &no_record),
            (&failed(before), &nothing)
        ));
        let came_to_it = charged(taken(before));
        assert!(shown(
            (&failed(before), &no_record),
            (&came_to_it, &nothing)
        ));

        // Both took it, with another cost or another root hash.
        assert!(!shown((&taken(after), &nothing), (&both, &nothing)));
        assert!(!shown(
            (&taken(after), &nothing),
            (&taken(before), &nothing)
        ));
        // The candidate refused in other words, or was charged, or has
        // another root hash than it had.
        assert!(!shown(
            (&taken(after), &nothing),
            (&failed(before), &no_record)
        ));
        assert!(!shown(
            (&taken(after), &nothing),
            (&failed(before), &nothing)
        ));
        let charged_for_it = charged(failed(before));
        assert!(!shown(
            (&taken(after), &nothing),
            (&charged_for_it, &no_value)
        ));
        assert!(!shown(
            (&taken(after), &nothing),
            (&failed(after), &no_value)
        ));
        // The reference refused in other words and the candidate took it.
        assert!(!shown(
            (&failed(before), &no_value),
            (&taken(before), &nothing)
        ));
        assert!(!shown(
            (&failed(before), &nothing),
            (&taken(before), &nothing)
        ));
        // The reference refused for its element, and the candidate has
        // another root hash than it had.
        assert!(!shown(
            (&failed(before), &no_record),
            (&taken(after), &nothing)
        ));
        // The candidate had no root hash before.
        let unknown = |reference: (&Step, &Vec<String>), candidate: (&Step, &Vec<String>)| {
            let (was_said, said) = (reference.1.as_slice(), candidate.1.as_slice());
            loaded_beside_the_nodes((reference.0, was_said), (candidate.0, said), None)
        };
        assert!(!unknown(
            (&taken(after), &nothing),
            (&failed(None), &no_value)
        ));
        assert!(!unknown(
            (&failed(None), &no_record),
            (&taken(None), &nothing)
        ));
    }

    /// A step with that outcome and that root hash after it.
    fn step_of(outcome: Outcome, root_hash: Option<[u8; 32]>) -> Step {
        Step {
            cost: Default::default(),
            outcome,
            root_hash,
            proof: None,
        }
    }

    /// A batch that moves a tree with a node under its prefix is
    /// answered as the two engines do where the reference took it and
    /// the candidate refused it in the words of a move to a host that
    /// the subtree cannot have, with the root hash that it had. Not so
    /// where the reference refused it too, where the candidate took it,
    /// refused it in other words, has another root hash, or had none.
    #[test]
    fn a_refused_move_is_one_in_its_words_with_the_root_it_had() {
        let taken = || Outcome::Returned(Value::Nothing);
        let refused = || Outcome::Failed("NotSupported".to_string());
        let (before, after) = (Some([1; 32]), Some([2; 32]));
        let said = vec![format!("failed: the subtree at [0x01]{MOVED_TO_NO_HOST}")];
        let other = vec!["failed: the subtree at [0x01] is moved below itself".to_string()];

        let reference = step_of(taken(), after);
        let candidate = step_of(refused(), before);
        assert!(refused_the_move(&reference, &candidate, &said, before));

        assert!(!refused_the_move(&reference, &candidate, &other, before));
        assert!(!refused_the_move(&reference, &candidate, &[], before));
        assert!(!refused_the_move(
            &step_of(refused(), before),
            &candidate,
            &said,
            before
        ));
        assert!(!refused_the_move(
            &reference,
            &step_of(taken(), after),
            &said,
            before
        ));
        assert!(!refused_the_move(
            &reference,
            &step_of(refused(), after),
            &said,
            before
        ));
        assert!(!refused_the_move(
            &reference,
            &step_of(refused(), None),
            &said,
            before
        ));
        assert!(!refused_the_move(
            &reference,
            &step_of(refused(), None),
            &said,
            None
        ));
    }

    /// A tree that keeps flat records written over a tree of another
    /// type is an act of its own: over a tree of its own kind with
    /// another parameter, and over a tree of another kind that keeps
    /// flat records. A tree of the type of the tree that stands is its
    /// own kind over it. Each pair of trees with another parameter is of
    /// one kind and of two types.
    #[test]
    fn a_tree_of_another_type_over_a_tree_is_an_act_of_its_own() {
        let key = b"t".as_slice();
        let met = |watch: &Watch, element: &Element| {
            let met = watch.met(&insert(&root(), key, element.clone()));
            met.map(|(act, ..)| act)
        };
        let pairs = append_tree_kinds_with_another_parameter(true);
        assert!(pairs.len() >= 3, "{}", pairs.len());
        for (element, other, _) in pairs {
            let was = flat(&element).expect("a type");
            let is = flat(&other).expect("a type");
            assert_ne!(was, is);
            assert_eq!(was.discriminant(), is.discriminant());
            let mut watch = Watch::default();
            watch.saw(&insert(&root(), key, element.clone()), Answer::Taken);
            assert_eq!(met(&watch, &element), Some(Act::SameKindOver));
            assert_eq!(met(&watch, &other), Some(Act::OtherParameterOver));
            for (_, another, _) in append_tree_kinds(true) {
                let expected = match flat(&another) == Some(was) {
                    true => Act::SameKindOver,
                    false => Act::OtherKindOver,
                };
                assert_eq!(met(&watch, &another), Some(expected), "{another:?}");
            }
            watch.saw(&insert(&root(), key, other.clone()), Answer::Taken);
            assert_eq!(met(&watch, &other), Some(Act::SameKindOver));
            assert_eq!(met(&watch, &element), Some(Act::OtherParameterOver));
        }
    }

    /// What an act that writes a tree of another type is given: two
    /// trees that keep flat records, of two kinds for the one act and of
    /// one kind with two parameters for the other.
    #[test]
    fn an_act_of_another_type_is_given_two_trees_of_two_types() {
        for grove_version in GROVE_VERSIONS.iter() {
            let features = Features::for_grove_version(grove_version);
            let mut rng = Rng::derive(3, FLAT, 9);
            for _ in 0..64 {
                for act in Act::OVER_ANOTHER_TYPE {
                    let (element, kind, (other, other_kind)) =
                        of_another_type(&mut rng, &features, act);
                    let was = flat(&element).expect("a type");
                    let is = flat(&other).expect("a type");
                    assert_ne!(was, is, "{act:?}");
                    let one_kind = was.discriminant() == is.discriminant();
                    assert_eq!(one_kind, act == Act::OtherParameterOver, "{act:?}");
                    assert_eq!(one_kind, kind == other_kind, "{act:?}");
                }
            }
        }
    }

    /// The rounds one by one: one for every act that the grove version
    /// has with every state of the children, each with its act where
    /// it says, before a commit of the round. A round is the round of
    /// its seed, and meets its act with the state of its children in
    /// whichever order the rounds come.
    #[test]
    fn the_rounds_one_by_one_say_where_their_act_is() {
        for version in GROVE_VERSIONS.iter() {
            let features = Features::for_grove_version(version);
            let acts = Act::ALL.into_iter().filter(|act| act.is_for(&features));
            let of_the_version: Vec<(Act, Children)> = acts
                .flat_map(|act| Children::ALL.map(|state| (act, state)))
                .collect();
            for seed in [1, 7, 23] {
                let dealt = rounds(seed, &features);
                assert_eq!(dealt, rounds(seed, &features));
                assert_ne!(dealt, rounds(seed + 1, &features));
                let made: Vec<(Act, Children)> =
                    dealt.iter().map(|round| (round.act, round.state)).collect();
                assert_eq!(made, of_the_version);
                let mut order: Vec<&Round> = dealt.iter().collect();
                Rng::derive(seed, FLAT, 99).shuffle(&mut order);
                for order in [dealt.iter().collect::<Vec<_>>(), order] {
                    let mut watch = Watch::default();
                    for op in &opening() {
                        watch.saw(op, Answer::Taken);
                    }
                    for round in order {
                        let Round {
                            act,
                            state,
                            ops,
                            acted,
                        } = round;
                        let said = format!("{} on {}, seed {seed}", act.name(), state.name());
                        assert!(!acted.is_empty() && acted.end < ops.len(), "{said}");
                        assert!(ops[acted.end..].contains(&Op::Commit), "{said}");
                        let mut met = None;
                        for (at, op) in ops.iter().enumerate() {
                            if acted.contains(&at) && met.is_none() {
                                met = watch.met(op).map(|(act, state, _)| (act, state));
                            }
                            watch.saw(op, Answer::Taken);
                        }
                        assert_eq!(met, Some((*act, *state)), "{said}");
                    }
                }
            }
        }
    }

    /// The rounds of a tree whose first child is under a key that the
    /// tree writes a record of its own under are dealt apart: the other
    /// rounds of such a stream are the rounds of the stream without
    /// them, in their order. A stream that is the last of its case has
    /// one for every act of the grove version with every state in which
    /// the tree got a child, and a stream that is not has those of them
    /// at which no case can end. In each, the first element that is put
    /// under the round's tree is put under such a key of the tree's
    /// kind, where the list has keys for the kind.
    #[test]
    fn rounds_with_a_child_under_a_record_key_are_dealt_apart() {
        for grove_version in GROVE_VERSIONS.iter() {
            let features = Features::for_grove_version(grove_version);
            let kinds = append_tree_kinds(features.private_document_store);
            for seed in 0..6u64 {
                for last in [false, true] {
                    let what = format!(
                        "seed {seed}, last {last}, on {}",
                        grove_version.protocol_version
                    );
                    let (without, none, _) = dealt_rounds(seed, &features, last, false);
                    assert!(none.iter().all(|under| !under), "{what}");
                    let (with, under, _) = dealt_rounds(seed, &features, last, true);
                    assert_eq!(with.len(), under.len(), "{what}");
                    let of = |wanted: bool| {
                        let rounds = with.iter().zip(&under);
                        let rounds = rounds.filter(move |(_, under)| **under == wanted);
                        rounds.map(|(round, _)| round.clone()).collect::<Vec<_>>()
                    };
                    assert_eq!(of(false), without, "{what}");
                    let mut expected = 0;
                    for act in Act::ALL.into_iter().filter(|act| act.is_for(&features)) {
                        for state in Children::WITH_A_CHILD {
                            expected += usize::from(last || !ends_cases(act, state));
                        }
                    }
                    let dealt = of(true);
                    assert_eq!(dealt.len(), expected, "{what}");
                    for round in &dealt {
                        let made = round.iter().find_map(|op| match op {
                            Op::Write(Write::Insert { path, key, element })
                                if flat(element).is_some() =>
                            {
                                Some((joined(path, key), element.clone()))
                            }
                            _ => None,
                        });
                        let (tree, element) = made.expect("the tree of the round");
                        let of_its_kind = |of_kind: &Element| {
                            std::mem::discriminant(of_kind) == std::mem::discriminant(&element)
                        };
                        let kind = kinds.iter().find(|(_, of_kind, _)| of_its_kind(of_kind));
                        let (_, _, kind) = kind.expect("a kind");
                        let keys = record_keys(*kind);
                        let put_under = |op: &Op| match op {
                            Op::Write(Write::Insert { path, key, .. }) if *path == tree => {
                                Some(key.clone())
                            }
                            Op::Batch(ops) => ops.iter().find_map(|op| match op {
                                BatchOp::InsertOrReplace { path, key, .. } if *path == tree => {
                                    Some(key.clone())
                                }
                                _ => None,
                            }),
                            _ => None,
                        };
                        let first = round.iter().find_map(put_under).expect("a child");
                        match keys.is_empty() {
                            true => assert_eq!(first, CHILDREN[0].to_vec(), "{what}"),
                            false => {
                                assert!(keys.contains(&first), "{what}: {}", hex::encode(&first))
                            }
                        }
                    }
                }
            }
        }
    }

    /// The pairs of trees of the two acts, on every grove version: for
    /// the one act every tree that keeps flat records with every tree of
    /// another such kind, and for the other every tree whose type has a
    /// parameter with one of its kind and another parameter, each pair
    /// once, but for the pairs whose second tree is of a kind that
    /// GroveDB makes once. A round draws each of them over seeds, and a
    /// round of a named pair has its two trees: the tree is made as the
    /// first of the pair, and the batch of the act writes the second.
    #[test]
    fn every_pair_of_trees_of_another_type_is_listed_once_and_drawn() {
        for grove_version in GROVE_VERSIONS.iter() {
            let features = Features::for_grove_version(grove_version);
            let kinds = append_tree_kinds(features.private_document_store);
            let with_a_parameter =
                append_tree_kinds_with_another_parameter(features.private_document_store);
            for act in Act::OVER_ANOTHER_TYPE {
                let pairs = trees_of_another_type(&features, act);
                let names = pairs_of_another_type(&features, act);
                assert_eq!(names.len(), pairs.len(), "{act:?}");
                let made_once = |kind: &AppendKind| is_made_once(*kind);
                let written_over_a_tree =
                    kinds.iter().filter(|(_, _, kind)| !made_once(kind)).count();
                let expected = match act {
                    Act::OtherKindOver => written_over_a_tree * (kinds.len() - 1),
                    _ => (with_a_parameter.iter())
                        .filter(|(_, _, kind)| !made_once(kind))
                        .count(),
                };
                assert_eq!(pairs.len(), expected, "{act:?}");
                assert!(!pairs.is_empty(), "{act:?}");
                assert!(
                    pairs.iter().all(|(_, _, (_, written))| !made_once(written)),
                    "{act:?}"
                );
                let types = |(element, _, (other, _)): &Pair| {
                    (flat(element).expect("a type"), flat(other).expect("a type"))
                };
                let listed: Vec<_> = pairs.iter().map(types).collect();
                for (at, pair) in listed.iter().enumerate() {
                    assert_ne!(pair.0, pair.1, "{act:?}");
                    assert!(
                        !listed[..at].contains(pair),
                        "{act:?}: {pair:?} is listed twice"
                    );
                }
                for (name, (_, kind, (_, other_kind))) in names.iter().zip(&pairs) {
                    assert_eq!(name.0 == name.1, kind == other_kind, "{act:?}");
                    assert_eq!(name.0 == name.1, act == Act::OtherParameterOver, "{act:?}");
                    assert!(!name.0.is_empty() && !name.1.is_empty(), "{act:?}");
                }
                let mut rng = Rng::derive(5, FLAT, 9);
                let mut drawn = BTreeSet::new();
                for _ in 0..400 {
                    let pair = types(&of_another_type(&mut rng, &features, act));
                    let at = listed.iter().position(|listed| *listed == pair);
                    drawn.insert(at.expect("a pair of the list"));
                }
                assert_eq!(drawn.len(), pairs.len(), "{act:?}");
                assert_eq!(trees_of_another_type(&features, Act::Append).len(), 0);
                for (at, (element, _, (other, _))) in pairs.iter().enumerate() {
                    let cell = (act, Children::None, Standing::Committed);
                    let ops = round_of_a_pair(3, &features, cell, true, at).expect("the pair");
                    let made = |op: &Op| match op {
                        Op::Write(Write::Insert { element, .. }) => flat(element).is_some(),
                        _ => false,
                    };
                    let first = ops.iter().find(|op| made(op)).expect("the tree is made");
                    let Op::Write(Write::Insert { element: made, .. }) = first else {
                        unreachable!("the operation is an insert");
                    };
                    assert_eq!(made, element, "{act:?} pair {at}");
                    let put = |op: &Op| match op {
                        Op::Batch(ops) => match ops.as_slice() {
                            [BatchOp::InsertOrReplace { element, .. }] => Some(element.clone()),
                            _ => None,
                        },
                        _ => None,
                    };
                    let written: Vec<Element> = ops.iter().filter_map(put).collect();
                    assert_eq!(written, std::slice::from_ref(other), "{act:?} pair {at}");
                    let cleared = (act, Standing::Committed);
                    let ops = round_over_a_cleared_tree_of_a_pair(3, &features, cleared, at);
                    let written: Vec<Element> =
                        ops.expect("the pair").iter().filter_map(put).collect();
                    assert_eq!(written, std::slice::from_ref(other), "{act:?} pair {at}");
                }
                let cell = (act, Children::None, Standing::Committed);
                assert!(round_of_a_pair(3, &features, cell, true, pairs.len()).is_none());
            }
            let cell = (Act::Append, Children::None, Standing::Committed);
            assert!(round_of_a_pair(3, &features, cell, true, 0).is_none());
        }
    }

    /// The rounds of the two acts alone, over seeds, on the newest grove
    /// version: the tree of another type is written over the tree by a
    /// batch, on a tree with records of its own and on a tree with none.
    /// In some rounds a direct insert of that tree comes right before
    /// the batch: it replaces no tree as the workload applies an insert,
    /// and the test answers it as refused where it follows the trees.
    /// What it holds of the insert is the operation, that it stands
    /// right before the batch, and that both write the same tree. An
    /// append to the tree that was written follows the batch.
    #[test]
    fn a_tree_of_another_type_is_written_by_a_batch_sometimes_after_an_insert_that_is_refused() {
        let grove_version = GROVE_VERSIONS.iter().last().expect("a grove version");
        let features = Features::for_grove_version(grove_version);
        let puts = |op: &Op| match op {
            Op::Write(Write::Insert { path, key, element }) => {
                Some((path.clone(), key.clone(), element.clone()))
            }
            Op::Batch(ops) => match ops.as_slice() {
                [BatchOp::InsertOrReplace { path, key, element }] => {
                    Some((path.clone(), key.clone(), element.clone()))
                }
                _ => None,
            },
            _ => None,
        };
        for act in Act::OVER_ANOTHER_TYPE {
            let mut ways = BTreeSet::new();
            for seed in 0..32u64 {
                for records in [false, true] {
                    let what = format!("{act:?}, seed {seed}, records {records}");
                    let cell = (act, Children::None, Standing::Committed);
                    let ops = round_of(seed, &features, cell, records).expect("the act");
                    let mut watch = Watch::default();
                    let mut appended = None;
                    let mut before: Option<&Op> = None;
                    for op in &ops {
                        let met = watch.met(op).map(|(met, ..)| met);
                        let refused = replaces_no_tree(&watch, op);
                        if refused {
                            assert_eq!(met, Some(act), "{what}: {op:?}");
                        } else if met == Some(act) {
                            assert!(matches!(op, Op::Batch(_)), "{what}: {op:?}");
                            let insert = before.filter(|before| replaces_no_tree(&watch, before));
                            let after_an_insert = insert.is_some();
                            if let Some(insert) = insert {
                                assert_eq!(puts(insert), puts(op), "{what}");
                            }
                            ways.insert((after_an_insert, records));
                            appended = Some(0);
                        } else if let (Some(Act::Append), Some(appended)) = (met, &mut appended) {
                            *appended += 1;
                        }
                        watch.saw(op, answered(&watch, op));
                        before = Some(op);
                    }
                    assert!(appended.is_some_and(|appended| appended >= 1), "{what}");
                }
            }
            assert_eq!(ways.len(), 4, "{act:?}: {ways:?}");
        }
    }

    /// The rounds that a seed gave before there were acts that write a
    /// tree of another type over the tree, pinned on the first and on
    /// the last grove version. A stream that is not the last of its case
    /// is those rounds and nothing else. One that is the last has them
    /// in their order: the rounds at which no case can end first, as
    /// they were, and then the others, each whole, with the rounds of
    /// the two acts among them.
    #[test]
    fn a_stream_keeps_the_rounds_its_seed_gave_before_trees_of_another_type() {
        let newest = GROVE_VERSIONS.len() - 1;
        let pinned = [
            (
                7u64,
                0usize,
                false,
                703usize,
                "dbe5e54cba0e891201d64711b8f1185f27152d61cdaf41dbbe4952103f7cb84a",
            ),
            (
                7,
                0,
                true,
                1726,
                "ab0ba48e8dadc82c738689a49b147584a139db72c8001d0f615ed37aa67c45ae",
            ),
            (
                21,
                newest,
                false,
                985,
                "b5949aad626f5bd723810242cc1bf0654e447390574919dd95d8bedf8630bbaa",
            ),
            (
                21,
                newest,
                true,
                2417,
                "10dc11657376a048eac8458c68fdad53fe16e695b5b05ff98973efdcccdd0833",
            ),
        ];
        for (seed, version, last, count, digest) in pinned {
            let what = format!("seed {seed}, grove version {}, last {last}", version + 1);
            let grove_version = GROVE_VERSIONS.get(version).expect("a grove version");
            let features = Features::for_grove_version(grove_version);
            let (rounds, ending, _) = first_deal(seed, &features, last);
            let mut first = vec![insert(&Vec::new(), ROOT, Element::empty_tree()), Op::Commit];
            first.extend(rounds.iter().flatten().cloned());
            assert_eq!(first.len(), count, "{what}");
            assert_eq!(StreamDigest::of(&first).hex(), digest, "{what}");
            let whole = stream(seed, &features, last);
            if !last {
                assert_eq!(whole, first, "{what}");
                continue;
            }
            assert!(whole.len() > first.len(), "{what}");
            let lead = 2 + rounds[..ending].iter().map(Vec::len).sum::<usize>();
            assert_eq!(whole[..lead], first[..lead], "{what}");
            let mut at = lead;
            for round in &rounds[ending..] {
                let found = whole[at..]
                    .windows(round.len())
                    .position(|ops| ops == round.as_slice());
                let found = found.unwrap_or_else(|| panic!("{what}: a round is not whole"));
                at += found + round.len();
            }
        }
    }

    /// What stands under a tree that keeps flat records which is put
    /// over it: an item and a tree of its type are nothing; a tree that
    /// keeps a Merk, a tree of another kind that keeps flat records and
    /// a tree of its own kind with another parameter are told apart. A
    /// tree in a wrapper is what the tree in it is. The counts add, and
    /// their line names the three.
    #[test]
    fn what_stood_under_a_tree_of_another_type_is_told_apart_and_counted() {
        let (element, other, _) = append_tree_kinds_with_another_parameter(false)[0].clone();
        let put = flat(&element).expect("a type");
        let of_another_kind = |another: &Element| {
            flat(another).is_some_and(|kind| kind.discriminant() != put.discriminant())
        };
        let kinds = append_tree_kinds(false).into_iter();
        let another = kinds.map(|(_, another, _)| another).find(of_another_kind);
        let another = another.expect("another kind");
        assert_eq!(Stood::under(&Element::new_item(vec![1]), put), None);
        assert_eq!(Stood::under(&element, put), None);
        assert_eq!(Stood::under(&Element::empty_tree(), put), Some(Stood::Merk));
        assert_eq!(
            Stood::under(&Element::empty_sum_tree(), put),
            Some(Stood::Merk)
        );
        assert_eq!(Stood::under(&other, put), Some(Stood::OtherParameter));
        assert_eq!(Stood::under(&another, put), Some(Stood::OtherKind));
        let wrapped =
            |tree: &Element| Element::new_non_counted(tree.clone()).expect("a tree can be wrapped");
        assert_eq!(Stood::under(&wrapped(&element), put), None);
        let merk = wrapped(&Element::empty_tree());
        assert_eq!(Stood::under(&merk, put), Some(Stood::Merk));
        let parameter = Some(Stood::OtherParameter);
        assert_eq!(Stood::under(&wrapped(&other), put), parameter);
        assert_eq!(
            Stood::under(&wrapped(&another), put),
            Some(Stood::OtherKind)
        );

        let mut counts = OverAnotherType::default();
        assert!(counts.is_empty());
        counts.count(Stood::Merk, false, true);
        counts.count(Stood::OtherKind, true, false);
        counts.count(Stood::OtherKind, false, false);
        let mut sum = counts;
        sum.add(&counts);
        assert!(!sum.is_empty());
        assert_eq!(sum.of(Stood::Merk), 2);
        assert_eq!(sum.over_records_of(Stood::Merk), 0);
        assert_eq!(sum.over_cleared_of(Stood::Merk), 2);
        assert_eq!(sum.over_cleared_of(Stood::OtherKind), 0);
        assert_eq!(sum.of(Stood::OtherKind), 4);
        assert_eq!(sum.over_records_of(Stood::OtherKind), 2);
        assert_eq!(sum.of(Stood::OtherParameter), 0);
        assert_eq!(
            sum.line(),
            "a tree that keeps flat records put over a tree of another type: 2 over a tree that \
             keeps a Merk (0 of them over one that held a record, 2 over one that was cleared of \
             its records), 4 over a tree of another kind that keeps flat records (2 of them over \
             one that held a record, 0 over one that was cleared of its records), 0 over a tree \
             of its own kind with another parameter (0 of them over one that held a record, 0 \
             over one that was cleared of its records)"
        );
    }

    /// A round over a cleared tree, for each of the two acts that write
    /// a tree of another type, over seeds and standings: one tree is
    /// appended to and then cleared, once, and twice where the set-up
    /// is rolled back and made again, and the tree of another type is
    /// written over that same tree by a batch, with no append and no
    /// other act between and no direct insert before it. There is no
    /// such round of another act.
    /// A stream that is the last of its case has such a round for one
    /// tree of each of the two acts, and a stream that is not has none.
    #[test]
    fn a_round_over_a_cleared_tree_clears_it_and_acts_by_a_batch() {
        let grove_version = GROVE_VERSIONS.last().expect("a grove version");
        let features = Features::for_grove_version(grove_version);
        // The trees of `ops` that were appended to, then cleared, and
        // then, with no append and no other act between, written over
        // by a batch with a tree of another type, each with its act;
        // how many direct inserts of a tree of another type `ops`
        // have; and the trees that were cleared after an append, one
        // for each such clear.
        let cleared_and_written_over = |ops: &[Op]| {
            let mut watch = Watch::default();
            let mut appended: BTreeSet<Path> = BTreeSet::new();
            let mut cleared: BTreeSet<Path> = BTreeSet::new();
            let mut found: Vec<(Act, Path)> = Vec::new();
            let mut clears: Vec<Path> = Vec::new();
            let mut direct = 0;
            for op in ops {
                let refused = replaces_no_tree(&watch, op);
                let met = watch.met(op).map(|(act, ..)| act);
                let over = met.filter(|act| Act::OVER_ANOTHER_TYPE.contains(act));
                direct += usize::from(refused && over.is_some());
                if let (Some(act), Some(tree), false) = (met, tree_of(op), refused) {
                    match act {
                        Act::Append => {
                            appended.insert(tree.clone());
                            cleared.remove(&tree);
                        }
                        Act::Clear => {
                            if appended.contains(&tree) {
                                clears.push(tree.clone());
                                cleared.insert(tree);
                            }
                        }
                        _ => {
                            let by_a_batch = matches!(op, Op::Batch(_));
                            if over.is_some() && by_a_batch && cleared.contains(&tree) {
                                found.push((act, tree.clone()));
                            }
                            appended.remove(&tree);
                            cleared.remove(&tree);
                        }
                    }
                }
                watch.saw(op, answered(&watch, op));
            }
            (found, direct, clears)
        };
        for act in Act::OVER_ANOTHER_TYPE {
            for standing in Standing::ALL {
                for seed in 0..16u64 {
                    let what = format!("{act:?} {standing:?}, seed {seed}");
                    let ops = round_over_a_cleared_tree(seed, &features, (act, standing));
                    let ops = ops.expect("the act");
                    let (found, direct, clears) = cleared_and_written_over(&ops);
                    let tree = joined(&root(), &[b't', 0, 0]);
                    assert_eq!(found, [(act, tree.clone())], "{what}");
                    assert_eq!(direct, 0, "{what}");
                    let set_ups = match standing {
                        Standing::MadeAgain => 2,
                        _ => 1,
                    };
                    assert_eq!(clears, vec![tree; set_ups], "{what}");
                }
            }
        }
        let other = (Act::Clear, Standing::Committed);
        assert_eq!(round_over_a_cleared_tree(1, &features, other), None);
        for seed in 0..8u64 {
            let (mut last, ..) = cleared_and_written_over(&stream(seed, &features, true));
            last.sort();
            let acts: Vec<Act> = last.iter().map(|(act, _)| *act).collect();
            assert_eq!(acts, Act::OVER_ANOTHER_TYPE, "seed {seed}: {last:?}");
            assert_ne!(last[0].1, last[1].1, "seed {seed}");
            let (not_last, direct, _) = cleared_and_written_over(&stream(seed, &features, false));
            assert_eq!(not_last, Vec::new(), "seed {seed}");
            assert_eq!(direct, 0, "seed {seed}");
        }
    }

    /// A child put beside a child tree that holds an element is
    /// answered as the two engines do where the reference took it and
    /// the candidate refused it in the words of a node that hosts a
    /// Merk and that its tree does not reach, with the root hash that
    /// it had. Not so where the candidate refused it in other words,
    /// where the reference refused it too, where the candidate took
    /// it, has another root hash, or had none.
    #[test]
    fn a_refused_child_is_one_in_its_words_with_the_root_it_had() {
        let taken = || Outcome::Returned(Value::Nothing);
        let refused = || Outcome::Failed("StorageError".to_string());
        let (before, after) = (Some([1; 32]), Some([2; 32]));
        let said = vec![format!(
            "failed: lignindb: batch: a node of the Merk 0e7a3223..{HOSTS_A_MERK_UNREACHED}"
        )];
        let others = [
            "failed: lignindb: the commits were not made into pages: no group",
            "failed: lignindb: batch: a node of the Merk 0e7a3223.. that its tree does not \
             reach leaves a hash to be made",
        ];

        let reference = step_of(taken(), after);
        let candidate = step_of(refused(), before);
        assert!(refused_the_child(&reference, &candidate, &said, before));

        for other in others {
            let other = vec![other.to_string()];
            assert!(!refused_the_child(&reference, &candidate, &other, before));
        }
        assert!(!refused_the_child(&reference, &candidate, &[], before));
        let both_refused = step_of(refused(), before);
        assert!(!refused_the_child(&both_refused, &candidate, &said, before));
        let took = step_of(taken(), after);
        assert!(!refused_the_child(&reference, &took, &said, before));
        let moved = step_of(refused(), after);
        assert!(!refused_the_child(&reference, &moved, &said, before));
        let rootless = step_of(refused(), None);
        assert!(!refused_the_child(&reference, &rootless, &said, before));
        assert!(!refused_the_child(&reference, &rootless, &said, None));
    }
}
