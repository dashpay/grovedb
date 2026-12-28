//! The open differences of the two engines that are ruled and named, and
//! what the fuzzer does where a case comes to one (GROVE-10).
//!
//! RocksDB leaves records behind where GroveDB changes one element and
//! does not clear what hung under it, and reads them again later. LigninDB
//! drops a subtree with its element, and refuses a write that would put
//! such records to use. Such histories are ruled as stated differences,
//! and are no defect of an engine. Each is a [`Family`]. Four have a rule
//! that is a path, and of an answer each has a read alone, by its result,
//! its error and its cost ([`Known::family_of_answer`]): a read changes
//! nothing, and takes the records under a prefix as they are. A write
//! that names a place of one of the four is compared as anywhere else: a
//! difference in its result, its error or its cost, in the root hash
//! after it, or a write that one engine takes and the other refuses, ends
//! the run, but for the kinds of a write that are counted apart below.
//!
//! - [`Family::WrittenOver`]: an element was put over a tree that held
//!   elements. The family is the subtree of that tree, and every subtree
//!   below it. A case that keeps the contract of a put, as a generated
//!   case does by default, leaves out every operation that would make
//!   such a place ([`breaks_the_put_contract`]).
//! - [`Family::BelowFlatDrop`]: a tree was dropped flat. Where it held a
//!   tree, against its caller's word, the engines differ below it. The
//!   family is every subtree below a tree that was dropped flat, and not
//!   the tree's own.
//! - [`Family::DroppedTree`]: the subtree of a tree that was dropped flat,
//!   itself, while the record of its drop is pending: from the drop until
//!   a drain reclaims the record, which no drain does while a tree stands
//!   at the path again. RocksDB keeps the tree's records until then, and
//!   a tree that is made again at the path before that reads them. The
//!   pending records are read from the reference, as its block sees them,
//!   after each operation both engines answered alike, from the case's
//!   first flat drop on
//!   ([`pending_drop_paths`](super::state::pending_drop_paths)): an
//!   answer is of the family by the records as they were before its
//!   operation.
//!
//! - [`Family::BelowPlainDelete`]: a batch's plain delete removed a
//!   tree that held elements, which a plain delete does not look at, and
//!   RocksDB kept a record under the tree's path. The family is the
//!   subtree at that path and every subtree below it, also once a tree
//!   is made at the path again. It is the narrowest of the four: the
//!   read is one of a subtree at such a place: a read of one key by the
//!   subtree it reads in, so that a read of the removed tree's own
//!   element in the tree above is none, and a query by its own subtree
//!   and those below that it reads. A read that is of the family ends no
//!   case: it is counted and passed over, and the case goes on to the
//!   tree that is made again and the writes into it.
//!
//! Of the four, a read that returns a proof or the root of an append-only
//! tree as its result is of none, and neither is a read whose proof, or
//! the cost of its proof, differs: a difference in it ends the run, but
//! for the kind of a proof that is counted apart below.
//!
//! Of the family of a dropped tree one more kind of a step is counted
//! apart, by the owner's ruling D-348, of an answer alone:
//!
//! - [`Family::DroppedTreeProof`]: a proof binds a tree that is no Merk to
//!   the tree's own records, and RocksDB reads there the records it kept
//!   of the tree that was dropped, so its proof of a query that returns a
//!   tree made again at a dropped path is refused by its own verifier. A
//!   case ends there, counted, only where all of this holds
//!   ([`Known::through_a_proof`]): the operation is a raw query of
//!   committed state; under a key that its items select, at any level, is
//!   a tree the case dropped flat whose record is pending and at whose
//!   path the reference reads a tree again; the engines differ in the
//!   proof or its cost and in nothing else, so they returned the same
//!   rows at the same cost; and the candidate's proof verifies to the
//!   root hash of its committed state and gives the rows the candidate
//!   returned.
//!
//! In a debug build GroveDB's own assertion fails there on RocksDB and the
//! reference panics, which ends a run as a divergence. A debug run on
//! grove versions 4 and 5 generates cases that keep the contract of a
//! flat drop's caller instead
//! ([`Shape::keeps_the_drop_contract`](super::case::Shape)).
//!
//! One difference at such a tree is of no family: a conflict that the
//! reference alone answers to the commit of a block which wrote into
//! the subtree of a dropped tree before a drain reclaimed the record of
//! its drop. A drain writes beside the open block, and RocksDB's deletes
//! the range of the dropped prefix. No rule holds a difference at a
//! commit: the run ends there as a divergence.
//!
//! One family is of no answer that differs (GROVE-04-F3, D-422):
//!
//! - [`Family::SweptByARefusedInsert`]: a dedicated insert into an
//!   indexed tree, over a child that is a tree, makes two writes of its
//!   transaction: it removes what the child held, and then puts the
//!   element. Where the put is refused, both engines answer alike, and
//!   RocksDB keeps the removal in the caller's transaction, with the
//!   old element over a subtree that holds nothing; LigninDB rolls the
//!   removal back and keeps the child as it was. The root hash is the
//!   same. The case ends at such an insert, counted
//!   ([`Known::swept_by_a_refused_insert`]).
//!
//! Of a place below a plain delete a refused write is counted apart, by
//! the owner's ruling D-386:
//!
//! - [`Family::RefusedBelowPlainDelete`]: a write of elements into a
//!   subtree at or below such a place which both engines refuse. RocksDB
//!   gets further before it refuses, because it finds the records it
//!   kept, so the cost of the refusal differs, and on grove versions 4
//!   and 5 the error. Such a step is counted and passed over where the
//!   engines differ in the cost or the error and in nothing else, each
//!   engine has the root hash it had before the write, one at least of
//!   the subtrees the write names is at or below such a place, and
//!   every other is the subtree a removed tree was in, with what the
//!   caller of a partial batch adds among them; or, for a batch of
//!   plain deletes that also writes elsewhere: the subtree that the
//!   batch cannot open first on the candidate (on grove versions 1 to
//!   3 the first of its deepest level, in the order of paths, whose
//!   element the candidate does not hold as a tree; from grove version
//!   4 on the first, in the order the batch lists its operations, whose
//!   element the candidate does not hold as a tree, in a case that has
//!   met no element with backward references) is under a record that
//!   a plain delete left, which the reference holds and LigninDB does
//!   not ([`Known::under_a_left_record`]); LigninDB's answer is
//!   `InvalidPath` and its remark GroveDB's words for no element above
//!   that subtree, printed so by no other path of the batch; and either
//!   the reference holds the record as a tree that keeps a Merk, its
//!   answer is `InvalidPath`, its remark the same words for a path that
//!   the batch opens later (a shallower one, or one as deep that
//!   comes later in the order of paths; from grove version 4 on the
//!   subtree of an operation listed later), printed so by no other
//!   path, and it was charged more bytes loaded than LigninDB and no
//!   fewer seeks and hash calls, for it read the kept record, opened
//!   the subtree by it and refused at one it came to afterwards; or
//!   it holds the record as another element, and its answer is
//!   `CorruptedPath` in GroveDB's words for a parent that is no tree,
//!   for it refused at the record it kept. At the next walk
//!   every stored record outside the family's places is compared; what
//!   is in no hash and inside a place is not
//!   ([`Known::family_of_refused_write`]).
//! - [`Family::TakenBelowPlainDelete`]: a tree is made again at such a
//!   path and a key under which the old tree held a tree is not written
//!   again. GroveDB reads an element by its key under the prefix of its
//!   subtree, so RocksDB finds the record it kept, opens the subtree
//!   under that key and takes a write into it, though no element of
//!   the tree made again leads there; LigninDB has no such subtree and
//!   refuses with `InvalidPath`. The groves differ from there, so the
//!   case ends there, counted apart (the owner's ruling D-390), where
//!   all of this holds ([`Known::named_by_a_kept_record_alone`],
//!   [`Known::family_of_taken_write`]): the operation is a direct
//!   insert ([`Write::Insert`]), a batch ([`Op::Batch`]) or a batch with
//!   the flags callbacks ([`Op::FlagsBatch`]), which the runner applies
//!   in the block the engines are read in, and no other kind, also no
//!   handover batch; one of the subtrees it writes into is such that
//!   LigninDB reads an element under every key of its path but the
//!   last, and under the last answers that it reads none, the subtree
//!   above it is at or below such a place, the reference held a node
//!   record under that key below the tree right before the plain
//!   delete that removed it, the case has not forgotten the record
//!   since, the reference holds a node record under the key now and
//!   LigninDB holds none, and no operation of the batch puts an element
//!   under that key; the reference took the write; LigninDB's answer is
//!   the error `InvalidPath`; and the refusal is about that subtree,
//!   which for a direct insert is the one it writes into and for a
//!   batch is the one LigninDB names, in GroveDB's words for a batch at
//!   a path whose element it cannot read, where no other path that
//!   the batch opens prints so (the words print a path as text, in
//!   which two paths can read alike), the batch lists nothing but
//!   plain deletes and puts, made whatever the key holds, of elements
//!   that are no references, and, in a case that has met an element
//!   that takes part in backward references, the write carries no such
//!   element and the reference reads under a key it names neither one
//!   nor a tree with elements, or, where the batch lists plain deletes
//!   alone, a tree in which GroveDB's look for such elements finds one
//!   or cannot be followed to its end
//!   ([`Known::may_touch_backward_references`]),
//!   so that the Merks the
//!   batch opens by the element above them are those of its operations
//!   and the ones above them. That the record is one the
//!   delete left is so taken from what the case did, and not from what
//!   the engines hold ([`Known::forgets`]): the case forgets a record
//!   where an operation that the reference took, or refused with
//!   another root hash than it had, names its key (a direct insert and
//!   an operation of a batch with a key name one key; a direct delete
//!   names its key and what is below it; a move both of its keys and
//!   what is below them; an operation of a batch with no key, an
//!   append, every key at or below its path; any other direct write
//!   every key at or below the subtree it writes); a rollback of the
//!   block returns it to the records of the last commit, and so does a
//!   commit that both engines refused for the undo scopes of its
//!   transaction ([`Answer::RefusedForItsUndo`]); a rollback to a
//!   savepoint that the reference took returns it to those it knew at
//!   that savepoint; and it forgets every record at any other commit
//!   that the reference refused. What the reference's own check answers in its
//!   block right after the write is kept with the seed and the step,
//!   and the case is not held to it. A write that one engine takes and
//!   the other refuses and that is of no family ends the run.
//!
//! One kind of a write is counted apart, by the owner's rulings D-382
//! and D-386, of a cost alone:
//!
//! - [`Family::KeptRecordsCost`]: on grove versions 4 and 5 a batch
//!   looks, before it removes a tree that holds elements by an
//!   operation that is to check backward references, at every element
//!   of the tree for one that takes part in such a reference
//!   (`grovedb/src/batch/backward_references.rs`, "A removal whose
//!   contents nothing in this batch reads is scanned";
//!   `GroveDb::backward_reference_participants`). The look walks the
//!   records under the prefix of the tree and of every tree in it that
//!   keeps a Merk, so RocksDB reads there the records it kept of a tree
//!   that a plain delete removed before, and is charged a seek and the
//!   bytes of each, and, where such a record is the element of a tree
//!   that keeps a Merk, a seek in the subtree it opens under it and
//!   the hash of that subtree's path (D-394), which is one hash call
//!   for every 64 bytes begun of the path's message.
//!   A step is of this family, and is counted and passed over, where
//!   all of this holds ([`Known::kept_below_a_removed_tree`],
//!   [`Known::family_of_cost`]): the grove version is 4 or 5; the
//!   operation is a batch that lists a plain delete, or a put that is
//!   made whatever the key holds, at a key it names once, of a path at,
//!   above or below a place of [`Family::BelowPlainDelete`] or of
//!   [`Family::WrittenOver`], whichever kept the records; at or
//!   below that path the reference holds, before the batch, a node
//!   record that the candidate does not hold; the engines differ in the
//!   cost of the batch and in no other part; and the costs differ in
//!   the seeks, the bytes loaded and the hash calls alone, the
//!   reference's being no smaller in any, and its hash calls the larger
//!   by no more than GroveDB charges for the paths of the subtrees
//!   under the records the reference alone holds there that are the
//!   element of a tree that keeps a Merk (D-403): a bound on the sum,
//!   within which a count that is off by another cause passes.
//!   The batch is a whole batch of checked
//!   operations ([`Op::Batch`] that lists no flat drop) which both
//!   engines took, or, where it lists plain deletes alone, both refused
//!   with their root hashes as they were and in the same words, for no
//!   element above the subtree of an operation that the batch lists
//!   after such a removal ([`Known::refused_after_the_look`]: the
//!   batch looks at its operations in the order listed, so both looked
//!   through the trees whose removal it lists before that operation,
//!   which alone count, and neither through one whose removal it lists
//!   after it), the candidate reads at the path, before it, a tree
//!   that keeps a Merk and whose element names a root, which is the
//!   tree GroveDB looks through, and every record that the reference
//!   holds more is in a subtree at or below such a place, on the walk
//!   GroveDB makes: under the tree's prefix and that of every tree in
//!   it that keeps a Merk, not under a tree of flat records. The
//!   outcome, the bytes added, replaced and removed and the root hash
//!   are compared, and the hash calls within that bound. A cost that
//!   differs otherwise in a write that both engines take ends the run, at
//!   a place of a family as anywhere else.
//!
//! Four have no place, and are of an answer alone:
//!
//! - [`Family::IndexedOverIndexed`]: on grove versions 1 to 3, which leave
//!   the records of the old tree where they are, an operation puts an
//!   indexed tree at a key where the reference read an indexed tree
//!   before the operation, the reference takes the operation, and the
//!   candidate answers `NotSupported` ([`Known::indexed_under`],
//!   [`Known::family_of_refusal`]). All three are required. The case
//!   ends there, counted, before what is stored is compared again: no
//!   stored record is passed over for it.
//! - [`Family::InsertOnlyOverIndexed`]: on grove versions 4 and 5 GroveDB
//!   removes the records of an indexed tree that an operation which can
//!   replace is put over, and not those under an insert that its caller
//!   knows not to replace (`InsertOnly`): it reads no old element for
//!   that. Where a batch lists such an insert of an indexed tree at a key
//!   where the reference read an indexed tree before, the reference
//!   takes the batch, and the candidate answers `NotSupported` in the
//!   words of that refusal for that key
//!   ([`Known::indexed_under_an_insert_only`],
//!   [`Known::family_of_insert_only_refusal`]), the case ends there,
//!   counted apart (the owner's ruling D-354). Any other operation that
//!   the candidate so refuses on those versions is a divergence.
//! - [`Family::RootKeyLeftBehind`]: on grove versions 1 to 3 the delete
//!   of a tree that holds elements, by `GroveDb::delete` at the root
//!   path, leaves the root-key record of the root Merk naming the old
//!   root where the delete changes that root. RocksDB takes the next
//!   write of a node of the root Merk, and LigninDB refuses it. A case
//!   ends there, counted apart, where all of this holds
//!   ([`Known::trees_under_a_root_delete`],
//!   [`Known::family_of_root_key_refusal`]): the case is of one of those
//!   grove versions; both engines took, with the same answer, such a
//!   delete of a tree in which the reference read an element before it;
//!   the operation is a write of elements, which the reference takes;
//!   and the candidate answers `NotSupported` in the words of that
//!   refusal for the root Merk, whole, with a record that does not name
//!   the root. A put that both engines take after the delete shows that
//!   the record names the root, and ends what the delete began: a
//!   refusal after it is of no family until another such delete.
//!   Whether the delete changed the root is not asked of the
//!   reference: the words are the candidate's. Every answer before the
//!   refusal is compared, and the candidate's store is checked when the
//!   case has ended.
//! - [`Family::PastTheLastKey`]: a read of one subtree from right to
//!   left by a range with an exclusive end seeks to that end and steps
//!   back, and past the last key the step comes onto that key only
//!   where a record lies behind the subtree in its column. After a
//!   batch's plain delete of a tree that held elements the reference
//!   has such a record and the candidate has none, so the reference
//!   answers the rows and the candidate no row. An answer that no other
//!   family takes is of the family only where the case shows that cause
//!   ([`read_back`], [`Known::family_past_the_last_key`]): the read is
//!   a query with one such range and no subquery, or a bounded band of
//!   an axis in descending order, through the transaction of the block;
//!   the engines differ in the result and the cost alone, the candidate
//!   has none of the reference's rows and was charged no more than the
//!   reference and no less than a read that finds nothing at the end of
//!   the range, and the blocks have one root hash; the reference holds
//!   nothing at and past the end of the range; behind the subtree the
//!   column of the reference holds left records of the model and no
//!   other record, by the count of its own cursor, and the candidate
//!   has nothing there, no mark of a flat drop either, all as the block
//!   sees it; and the reference's rows are those of the same read from
//!   left to right, whole, in reverse and then cut to the limit. The
//!   read is counted and passed over, and the case goes on. Where the
//!   range holds no row, the reference's step back comes onto a key
//!   before the range and both engines answer no row: such a read is
//!   of the family under the same conditions where the engines differ
//!   in the bytes loaded alone, the candidate the larger by no more
//!   than a cursor on no record is charged for its key
//!   ([`Known::stands_on_no_record`]). Any other
//!   difference at such a read that no other family takes ends the run.
//!
//! A case keeps the paths it made so ([`Known`]), from the operations both
//! engines took. Of a batch it counts the operations by a rule about its
//! lists and not by what GroveDB applied: those the caller of a partial
//! batch adds last only where the batch has an operation of its own and
//! the reference took it. A put or a flat drop at a key that the batch
//! names twice makes no place of a family; the operations still name
//! that key where an answer is compared. A plain delete makes a place
//! where the reference still holds a record under the tree's path once
//! the batch is applied, as its block sees it: a batch that deletes what
//! the tree holds before the tree leaves none. Nothing else is of a
//! family:
//!
//! - **What is stored.** The records of a subtree of a family are not
//!   compared. Where the two engines hold different records there, the
//!   case counts the difference for the family and goes on.
//! - **An answer.** A result, an error, a cost, a root hash and a proof
//!   are compared at every step, also of a family. Where a read that
//!   names a place of a family differs in its result, its error or its
//!   cost and in nothing else, the case ends there, is counted for the
//!   family with its seed, and is no divergence of the run; below a plain
//!   delete the case does not end, and the read is counted and passed
//!   over. A write that names such a place and differs in any part ends
//!   the run, and the divergence names the family of the place
//!   ([`Divergence::family`](super::pair::Divergence::family)).
//!   A query names the subtree it is of and every subtree below it that
//!   it reads: one under a key its items select, where the branch of that
//!   key has a subquery path or a subquery to go down by, and so on down
//!   each subquery. That is asked of the query as it is written, and not
//!   of the grove: whether such a key holds a tree, and whether a limit
//!   ends the query before it comes there, is not looked at, so a query
//!   can name a subtree that it did not come to in this grove. A
//!   difference at any other operation ends the run, as
//!   it always did: so does a read of the subtree of a dropped tree once
//!   the record of its drop is reclaimed. Whether a record is pending is
//!   asked for every read alike, also for one that reads an older version
//!   through a snapshot, or the committed state with no transaction.
//!
//! The counts are in the [`Tally`](super::pair::Tally) of a run
//! ([`Counts`]): the cases that made a place of a family, or for the
//! families of an indexed tree over an indexed tree those in which the
//! reference took such a put, for that of the root-key record those in
//! which both engines took such a delete, those with a stored
//! difference passed over and those ended at an answer, and for the last
//! two the seed of one such case. A fuzzing run lists every case that
//! ended at an answer of a family by its seed and step
//! ([`Summary::apart`](super::fuzz::Summary::apart)).

use std::collections::BTreeSet;

use grovedb_costs::OperationCost;
use grovedb_merk::element::tree_type::ElementTreeTypeExtensions;
use grovedb_merk::proofs::query::{IndexAxis, ReadMode};
use grovedb_path::SubtreePath;
use grovedb_storage::prefix::build_prefix;
use grovedb_version::version::GroveVersion;

use grovedb::{
    operations::proof::util::hex_to_ascii, AxisQuery, AxisTraversal, Element, GroveDb, PathQuery,
    SubqueryBranch,
};

use super::pair::Part;
use super::state::Record;
use super::state::{
    a_node_is_under, a_record_is_under, a_secondary_holds_a_row, comes_behind, node_keys_below,
    node_keys_under, node_records_below, nodes_held, none_takes_part_below, Keyspace, NodeKey,
    Place,
};
use crate::golden::step::{Field, Outcome, Proof, Proved, Step, Value, Verification};
use crate::workload::{
    BatchOp, Db, Op, Path, Prove, Query, QueryItem, Read, StreamEngine, TransactionOp, TreeRead,
    Tx, Write,
};

/// A named open difference.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Family {
    /// An element put over a tree that held elements.
    WrittenOver,
    /// What is below a tree that was dropped flat.
    BelowFlatDrop,
    /// The subtree of a tree that was dropped flat, while the record of
    /// its drop is pending.
    DroppedTree,
    /// An indexed tree put over an indexed tree on grove versions 1 to 3,
    /// which the candidate refuses.
    IndexedOverIndexed,
    /// A tree made again at a dropped path whose record is pending, in a
    /// proof of a query that returns it: the engines differ in the proof
    /// alone.
    DroppedTreeProof,
    /// An indexed tree put over an indexed tree on grove versions 4 and
    /// 5 by an insert that its caller knows not to replace, which the
    /// candidate refuses.
    InsertOnlyOverIndexed,
    /// What is at and below the path of a tree that a batch's plain
    /// delete removed while it held elements: the reads there.
    BelowPlainDelete,
    /// A write after a delete at the root path that left the root-key
    /// record of the root Merk behind, on grove versions 1 to 3, which
    /// the candidate refuses.
    RootKeyLeftBehind,
    /// The cost of a whole batch of checked operations that removes or
    /// replaces a tree at or below which RocksDB holds records it kept,
    /// below a plain delete or below an element written over a tree, on
    /// grove versions 4 and 5: the seeks, the bytes loaded, and the
    /// hash calls, up to what the paths of the subtrees cost that the
    /// batch opens under such records.
    KeptRecordsCost,
    /// A write of elements at or below the path of a tree that a batch's
    /// plain delete removed while it held elements, which both engines
    /// refuse: the cost and the error of the refusal.
    RefusedBelowPlainDelete,
    /// A write of elements into a subtree at or below such a path that
    /// only a record RocksDB kept leads to, which RocksDB takes and the
    /// candidate refuses.
    TakenBelowPlainDelete,
    /// A dedicated insert into an indexed tree, over a child that is a
    /// tree with elements, that both engines refuse alike after the
    /// removal of what the child held: RocksDB keeps the removal in the
    /// caller's transaction and LigninDB rolls it back.
    SweptByARefusedInsert,
    /// A read of one subtree from right to left that ends past its last
    /// key, with nothing behind that subtree in its column but records
    /// the reference kept of a tree that a batch's plain delete removed:
    /// the reference steps back from such a record onto the last key and
    /// answers the rows, and the candidate, which holds no record there,
    /// answers none.
    PastTheLastKey,
    /// A batch that moves a tree that keeps flat records and has a
    /// keyed child, which the reference takes and the candidate refuses
    /// for the host that the moved subtree would have.
    MovedFlatHost,
    /// A dump of a tree that keeps flat records and has a keyed child.
    /// Where the tree has a record of its own, the reference dumps the
    /// nodes of the children among the records of the tree, and the
    /// candidate refuses the dump through the transaction that wrote
    /// such a node, or dumps the records without the nodes. Where it
    /// has none, the reference refuses the dump for an element that
    /// names no record over the nodes it finds, and the candidate dumps
    /// a stream with no record of the tree's data.
    DumpedBesideNodes,
    /// Such a dump that is loaded into a tree beside it: the two engines
    /// store other records from there on.
    LoadedBesideNodes,
    /// An append into a tree that keeps flat records, made again where
    /// a batch's plain delete removed a tree with records of its own:
    /// the reference, which kept those records, refuses the append for
    /// a store that does not fit the element of the tree, and the
    /// candidate, which holds none, takes it.
    AppendedOverKeptRecords,
    /// What is below a tree that keeps flat records and was cleared
    /// while a child tree of it held an element: the reference keeps
    /// the subtree of the child tree, and the candidate drops it with
    /// the node.
    BelowAClear,
    /// A direct insert of a child under a tree that keeps flat records,
    /// one of whose child trees holds an element, which the reference
    /// takes and the candidate refuses for a node that hosts a Merk and
    /// that its tree would not reach.
    ChildBesideAChildTree,
}

/// How many families there are.
const FAMILIES: usize = Family::ALL.len();

/// What the engines said of a batch that both refused, for the one
/// shape in which the candidate refused at a record that a plain delete
/// left and the reference further on ([`Known::family_of_refused_write`]).
#[derive(Clone, Copy, Debug, Default)]
pub struct AtALeftRecord<'a> {
    /// The subtree of the batch under such a record, with whether the
    /// reference holds the record as the element of a tree that keeps a
    /// Merk ([`Known::under_a_left_record`]), if there is one.
    pub subtrees: &'a [(Path, bool)],
    /// The remarks of the reference at the step.
    pub reference_said: &'a [String],
    /// The remarks of the candidate at the step.
    pub candidate_said: &'a [String],
    /// Whether the reference was charged more bytes loaded than the
    /// candidate, and no fewer seeks and hash calls.
    pub reference_read_more: bool,
    /// Whether the grove version is one on which a batch of plain
    /// deletes looks at its operations in the order they are listed
    /// before it applies any ([`Known::looks_in_the_order_listed`]):
    /// the fourth and later. On the earlier ones it opens its subtrees
    /// from the deepest level up, and those of one level in the order
    /// of their paths.
    pub in_the_order_listed: bool,
}

/// The paths that a batch `op` opens where it lists nothing but
/// operations that open their own path and those above it
/// ([`opens_its_own_paths_alone`]): the subtree of each of its
/// operations and each subtree above one.
fn opened_by(op: &Op) -> BTreeSet<Path> {
    let mut opened = BTreeSet::new();
    for subtree in written_subtrees(op, true) {
        for depth in 1..=subtree.len() {
            opened.insert(subtree[..depth].to_vec());
        }
    }
    opened
}

/// Whether a batch `op` lists nothing but plain deletes and puts, made
/// whatever the key holds, of elements that are no references. Where
/// the store holds no element that takes part in backward references,
/// the Merks that such a batch opens by the element above them are
/// those of [`opened_by`]: a reference makes a batch open the subtree
/// of what it points at, a delete or a put over an element with
/// backward references that of the element at the other end, and what
/// the other kinds of operation open is not looked into here.
fn opens_its_own_paths_alone(op: &Op) -> bool {
    op.batch_ops().all(|batch_op| match batch_op {
        BatchOp::Delete { .. } => true,
        BatchOp::InsertOrReplace { element, .. } => !element.is_reference(),
        _ => false,
    })
}

/// Whether one of the remarks `said` is the refusal of a batch for no
/// element above `subtree` ([`refuses_for_no_element_above`]), and no
/// other path that `op` opens ([`opened_by`]) prints so. The words
/// print a path and a key as text, in which two paths can read alike:
/// a remark that two paths of the batch could have produced says
/// nothing, whatever those paths are.
fn says_no_element_above_alone(op: &Op, said: &[String], subtree: &Path) -> bool {
    let words = |subtree: &Path| {
        let (key, above) = subtree.split_last()?;
        Some(refuses_for_no_element_above(above, key))
    };
    let Some(so) = words(subtree) else {
        return false;
    };
    let another = |other: &Path| other != subtree && words(other).as_ref() == Some(&so);
    said.contains(&so) && !opened_by(op).iter().any(another)
}

/// The places at which a batch `op` can put an element: those that its
/// operations name, but for the operations that only remove one.
fn places_put_at(op: &Op) -> Vec<Path> {
    let removes = |batch_op: &&BatchOp| {
        matches!(
            batch_op,
            BatchOp::Delete { .. } | BatchOp::DeleteTree { .. } | BatchOp::DropFlat { .. }
        )
    };
    op.batch_ops()
        .filter(|batch_op| !removes(batch_op))
        .flat_map(keyed)
        .collect()
}

/// What an engine says where a batch opens a subtree by an element that
/// it reads above it and that is no tree, as a remark of the runner has
/// it: GroveDB's words (`grovedb/src/batch/mod.rs`, "cannot open a
/// subtree as parent exists but is not a tree"), which name no path.
const PARENT_IS_NO_TREE: &str =
    "failed: corrupted path: cannot open a subtree as parent exists but is not a tree";

/// What an engine says where a batch writes into the subtree under `key`
/// in the subtree at `above` and no element is read there, as a remark of
/// the runner has it: GroveDB's words where it opens the Merk of a
/// batch's path by the element above it (`grovedb/src/batch/mod.rs`,
/// "could not get key for parent of subtree for batch").
fn refuses_for_no_element_above(above: &[Vec<u8>], key: &[u8]) -> String {
    let path: Vec<String> = above.iter().map(|segment| hex_to_ascii(segment)).collect();
    format!(
        "failed: invalid path: could not get key for parent of subtree for batch at path [{}] \
         for key {}",
        path.join("/"),
        hex_to_ascii(key)
    )
}

/// The trees a batch removes or replaces over records that the
/// reference kept ([`Known::kept_below_a_removed_tree`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeptBelow {
    /// The trees.
    pub trees: Vec<Path>,
    /// The hash calls GroveDB charges for the paths of the subtrees
    /// under the node records that the reference alone holds at or
    /// below them and that are the element of a tree which keeps a
    /// Merk: for each such subtree what `build_prefix` charges for its
    /// path, one call for every 64 bytes begun of the path's message.
    pub path_hashes: u64,
    /// Those node records, each with the tree that it is at or below
    /// and the hash calls of the path of the subtree under it. A record
    /// at or below two of the trees is listed with each.
    pub opened: Vec<(Path, NodeKey, u64)>,
}

impl KeptBelow {
    /// Those of the trees that `listed` holds, with the node records at
    /// or below them and what the paths under those cost: a record at
    /// or below two of them counts once.
    fn of(&self, listed: impl Fn(&Path) -> bool) -> KeptBelow {
        let trees: Vec<Path> = (self.trees.iter())
            .filter(|tree| listed(tree))
            .cloned()
            .collect();
        let below = |(tree, ..): &&(Path, NodeKey, u64)| trees.contains(tree);
        let opened: Vec<(Path, NodeKey, u64)> = self.opened.iter().filter(below).cloned().collect();
        let records: BTreeSet<(&NodeKey, u64)> = (opened.iter())
            .map(|(_, record, hashes)| (record, *hashes))
            .collect();
        KeptBelow {
            path_hashes: records.iter().map(|(_, hashes)| hashes).sum(),
            trees,
            opened,
        }
    }
}

/// The first grove version on which a batch looks through a tree that
/// it removes for elements that take part in backward references.
const FIRST_VERSION_THAT_LOOKS_THROUGH_A_REMOVED_TREE: u32 = 4;

/// The most node records at and below a tree that
/// [`Known::kept_below_a_removed_tree`] lists of an engine.
const MOST_LISTED_BELOW: usize = 4096;

/// The last grove version on which GroveDB leaves the records of an
/// indexed tree where they are when an element is put over it.
const LAST_VERSION_THAT_LEAVES_THE_OLD_ROWS: u32 = 3;

impl Family {
    /// Every family.
    pub const ALL: [Family; 19] = [
        Family::WrittenOver,
        Family::BelowFlatDrop,
        Family::DroppedTree,
        Family::IndexedOverIndexed,
        Family::DroppedTreeProof,
        Family::InsertOnlyOverIndexed,
        Family::BelowPlainDelete,
        Family::RootKeyLeftBehind,
        Family::KeptRecordsCost,
        Family::RefusedBelowPlainDelete,
        Family::TakenBelowPlainDelete,
        Family::SweptByARefusedInsert,
        Family::PastTheLastKey,
        Family::MovedFlatHost,
        Family::DumpedBesideNodes,
        Family::LoadedBesideNodes,
        Family::AppendedOverKeptRecords,
        Family::BelowAClear,
        Family::ChildBesideAChildTree,
    ];

    /// What a report calls the family.
    pub fn name(self) -> &'static str {
        match self {
            Family::WrittenOver => "an element written over a tree that held elements",
            Family::BelowFlatDrop => "below a tree that was dropped flat",
            Family::DroppedTree => "a tree that was dropped flat, until the drain of its drop",
            Family::IndexedOverIndexed => {
                "an indexed tree written over an indexed tree, grove versions 1 to 3"
            }
            Family::DroppedTreeProof => {
                "a tree that was dropped flat and made again before the drain, through a proof"
            }
            Family::InsertOnlyOverIndexed => {
                "an indexed tree written over an indexed tree by an insert known not to replace, \
                 grove versions 4 and 5"
            }
            Family::BelowPlainDelete => {
                "below a tree that a batch's plain delete removed while it held elements"
            }
            Family::RootKeyLeftBehind => {
                "a write after a delete at the root path that left the root-key record behind, \
                 grove versions 1 to 3"
            }
            Family::KeptRecordsCost => {
                "the cost of a checked batch that removes or replaces a tree over records that \
                 RocksDB kept, grove versions 4 and 5"
            }
            Family::RefusedBelowPlainDelete => {
                "a write that both engines refuse at or below a tree that a batch's plain delete \
                 removed while it held elements"
            }
            Family::TakenBelowPlainDelete => {
                "a write below a tree that a batch's plain delete removed, into a subtree that \
                 only a record RocksDB kept leads to, which RocksDB takes and LigninDB refuses"
            }
            Family::SweptByARefusedInsert => {
                "a dedicated insert into an indexed tree over a tree with elements, refused by \
                 both after its removal, which RocksDB keeps and LigninDB rolls back"
            }
            Family::PastTheLastKey => {
                "a read from right to left past the last key of its subtree, with nothing behind \
                 the subtree but records that a batch's plain delete left"
            }
            Family::MovedFlatHost => {
                "a move of a tree that keeps flat records and has a keyed child, which RocksDB \
                 takes and LigninDB refuses"
            }
            Family::DumpedBesideNodes => {
                "a dump of a tree that keeps flat records and has a keyed child, whose nodes \
                 RocksDB dumps among the records of the tree, or refuses the dump over, and \
                 LigninDB does not"
            }
            Family::LoadedBesideNodes => {
                "a dump of a tree that keeps flat records and has a keyed child that is loaded \
                 into a tree beside it"
            }
            Family::AppendedOverKeptRecords => {
                "an append into a tree that keeps flat records, made again where a batch's plain \
                 delete removed one with records, which RocksDB refuses over the records it kept \
                 and LigninDB takes"
            }
            Family::BelowAClear => {
                "below a tree that keeps flat records, cleared while a child tree of it held an \
                 element"
            }
            Family::ChildBesideAChildTree => {
                "a child put under a tree that keeps flat records beside a child tree that holds \
                 an element, which RocksDB takes and LigninDB refuses"
            }
        }
    }

    /// Whether a case ends at an answer of the family. Below a plain
    /// delete it does not: the answer is of a read, which changes
    /// nothing, or of a write that differs in what it was charged for
    /// reading and in nothing it wrote, and is passed over. Nor does it
    /// at a read past the last key of a subtree, which is a read as
    /// well.
    pub fn ends_a_case(self) -> bool {
        !matches!(
            self,
            Family::BelowPlainDelete
                | Family::KeptRecordsCost
                | Family::RefusedBelowPlainDelete
                | Family::PastTheLastKey
                | Family::DumpedBesideNodes
        )
    }

    fn index(self) -> usize {
        match self {
            Family::WrittenOver => 0,
            Family::BelowFlatDrop => 1,
            Family::DroppedTree => 2,
            Family::IndexedOverIndexed => 3,
            Family::DroppedTreeProof => 4,
            Family::InsertOnlyOverIndexed => 5,
            Family::BelowPlainDelete => 6,
            Family::RootKeyLeftBehind => 7,
            Family::KeptRecordsCost => 8,
            Family::RefusedBelowPlainDelete => 9,
            Family::TakenBelowPlainDelete => 10,
            Family::SweptByARefusedInsert => 11,
            Family::PastTheLastKey => 12,
            Family::MovedFlatHost => 13,
            Family::DumpedBesideNodes => 14,
            Family::LoadedBesideNodes => 15,
            Family::AppendedOverKeptRecords => 16,
            Family::BelowAClear => 17,
            Family::ChildBesideAChildTree => 18,
        }
    }
}

/// What a run met of the families, by [`Family::ALL`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// The cases that made a place of the family: an element put over a
    /// tree that held elements, a flat drop of a tree, whatever it
    /// held, or a batch's plain delete of a tree that left a record
    /// under its path; for the two families of an indexed tree over an
    /// indexed tree the cases in which the reference took such a put,
    /// whatever the candidate answered; for the root-key record left
    /// behind the cases in which both engines took a delete at the root
    /// path of a tree that held elements, whether or not it changed the
    /// root; and for a dropped tree through a proof and for the cost of
    /// a batch that removes a tree made again below a plain delete,
    /// which are counted apart, the cases that came to such a step;
    /// and for a dedicated insert refused after its removal the cases
    /// that came to one.
    pub histories: [u64; FAMILIES],
    /// The cases in which the engines stored different records in a
    /// subtree of the family, which were passed over.
    pub stored: [u64; FAMILIES],
    /// The cases that ended at an answer the engines gave differently at
    /// an operation that names a place of the family. For the family
    /// below a plain delete, the cases with a read that the engines
    /// answered differently there, which was passed over and ended no
    /// case, and for the cost of a batch that removes a tree made again
    /// there, the cases with such a cost, passed over likewise.
    pub answers: [u64; FAMILIES],
    /// The seed of a case counted in `stored`: of the first whose counts
    /// were added.
    pub stored_seed: [Option<u64>; FAMILIES],
    /// The seed of a case counted in `answers`, likewise.
    pub answer_seed: [Option<u64>; FAMILIES],
    /// The answers of the family that were passed over, each one
    /// counted, where `answers` counts their cases.
    pub passed: [u64; FAMILIES],
}

impl Counts {
    /// Adds what another run met.
    pub fn add(&mut self, other: &Counts) {
        for at in 0..Family::ALL.len() {
            self.histories[at] += other.histories[at];
            self.stored[at] += other.stored[at];
            self.answers[at] += other.answers[at];
            self.passed[at] += other.passed[at];
            self.stored_seed[at] = self.stored_seed[at].or(other.stored_seed[at]);
            self.answer_seed[at] = self.answer_seed[at].or(other.answer_seed[at]);
        }
    }

    /// Whether nothing was met.
    pub fn is_empty(&self) -> bool {
        *self == Counts::default()
    }

    /// The cases with a stored difference passed over, a case counted
    /// once for each family it has one of.
    pub fn stored_differences(&self) -> u64 {
        self.stored.iter().sum()
    }

    /// The cases with an answer of a family, a case counted once for
    /// each family it has one of: those that ended there, and for a
    /// family at whose answers no case ends ([`Family::ends_a_case`])
    /// those that passed one over.
    pub fn answer_differences(&self) -> u64 {
        self.answers.iter().sum()
    }

    /// The cases with stored records of `family` that differ.
    pub fn stored_of(&self, family: Family) -> u64 {
        self.stored[family.index()]
    }

    /// The cases with an answer of `family`.
    pub fn answers_of(&self, family: Family) -> u64 {
        self.answers[family.index()]
    }

    /// The answers of `family` that were passed over, each one counted.
    pub fn passed_of(&self, family: Family) -> u64 {
        self.passed[family.index()]
    }

    /// Whether something was passed over: stored records that differ, or
    /// an answer of a family at whose answers no case ends.
    pub fn passed_over(&self) -> bool {
        let passed = |family: &Family| !family.ends_a_case() && self.answers_of(*family) > 0;
        self.stored_differences() > 0 || Family::ALL.iter().any(passed)
    }

    /// The counts, a line for each family that has one.
    pub fn lines(&self) -> Vec<String> {
        let seed =
            |seed: Option<u64>| seed.map_or(String::new(), |seed| format!(" (seed {seed:#x})"));
        Family::ALL
            .iter()
            .filter(|family| {
                let at = family.index();
                self.histories[at] + self.stored[at] + self.answers[at] > 0
            })
            .map(|family| {
                let at = family.index();
                let answers = match family {
                    Family::BelowPlainDelete => "with a read that differs passed over",
                    Family::KeptRecordsCost => "with such a cost passed over",
                    Family::RefusedBelowPlainDelete => "with such a refusal passed over",
                    Family::SweptByARefusedInsert
                    | Family::LoadedBesideNodes
                    | Family::AppendedOverKeptRecords
                    | Family::ChildBesideAChildTree => "ended there",
                    Family::PastTheLastKey => "with such a read passed over",
                    Family::DumpedBesideNodes => "with such a dump passed over",
                    _ => "ended at an answer that differs",
                };
                // How many reads were passed over, where the family is of
                // reads past the last key.
                let reads = match family {
                    Family::PastTheLastKey => format!(", {} such reads in all", self.passed[at]),
                    Family::DumpedBesideNodes => {
                        format!(", {} such dumps in all", self.passed[at])
                    }
                    _ => String::new(),
                };
                format!(
                    "open difference, {}: {} cases made it, {} with stored records that differ \
                     passed over{}, {} {answers}{}{reads}",
                    family.name(),
                    self.histories[at],
                    self.stored[at],
                    seed(self.stored_seed[at]),
                    self.answers[at],
                    seed(self.answer_seed[at]),
                )
            })
            .collect()
    }
}

/// The message the corpus runner records where LigninDB refuses an empty
/// indexed tree put under `key` over an indexed tree a secondary of which
/// holds rows that the batch does not remove (D-292; `rows_left` of
/// `grovedb/src/engine/lignin/over.rs`).
fn refusal_of_rows_left(key: &[u8]) -> String {
    let key: String = key.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "failed: not supported: lignindb: an empty indexed tree written under the key {key} over \
         an indexed tree, a secondary of which holds rows that the batch does not remove"
    )
}

/// The words of LigninDB's refusal of a write of a node of a Merk whose
/// root-key record does not name its root, after the keys it names
/// (`RootLeftBehind::refusal` of `merk/src/store/lignin/mod.rs`).
const REFUSAL_OF_A_ROOT_KEY_LEFT_BEHIND: &str =
    ": no node of a Merk is written where its root-key record was read and does not name its \
     root. On grove versions 1 to 3 the delete of a tree that holds elements leaves the record \
     so where it changes the root of the Merk the tree was in \
     (grovedb/src/operations/delete/delete_internal_on_transaction/v0.rs, GroveDB #686 and #1065)";

/// The words of the refusal where `remark` is, whole, the message the
/// corpus runner records where an engine refuses the commit of a
/// transaction for its undo scopes: one of them still open, or the
/// transaction poisoned. The words are those of the storage of the
/// RocksDB engine, which LigninDB says after its name. None for any
/// other message.
fn refusal_of_a_commit_for_its_undo(remark: &str) -> Option<&str> {
    let words = remark.strip_prefix("commit failed: storage_cost error: storage error: ")?;
    let words = words.strip_prefix("lignindb: ").unwrap_or(words);
    matches!(
        words,
        "undo scope still open"
            | "transaction poisoned, roll back the entire transaction or discard it"
    )
    .then_some(words)
}

/// Whether `remark` is, whole, the message the corpus runner records
/// where LigninDB refuses a write of a node of the root Merk because its
/// root-key record does not name its root: the record absent or naming
/// a key, and the root under another key, each in lowercase hex as the
/// refusal writes it.
fn refuses_for_the_root_key_left_behind(remark: &str) -> bool {
    let root_merk = hex::encode(build_prefix(SubtreePath::from(&[] as &[&[u8]])).unwrap());
    let opening =
        format!("failed: not supported: lignindb: the root-key record of Merk {root_merk} ");
    let a_key = |rest: &'_ str| -> Option<usize> {
        let hex = |byte: &u8| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
        let digits = rest.bytes().take_while(hex).count();
        (digits % 2 == 0).then_some(digits)
    };
    let parsed = || {
        let rest = remark.strip_prefix(&opening)?;
        let (record, rest) = match rest.strip_prefix("is absent") {
            Some(rest) => (None, rest),
            None => {
                let rest = rest.strip_prefix("names the key ")?;
                let (key, rest) = rest.split_at(a_key(rest)?);
                (Some(key), rest)
            }
        };
        let rest = rest.strip_prefix(", and the root of that Merk is the node under the key ")?;
        let (root, rest) = rest.split_at(a_key(rest)?);
        Some(record != Some(root) && rest == REFUSAL_OF_A_ROOT_KEY_LEFT_BEHIND)
    };
    parsed().unwrap_or(false)
}

/// Whether `read` returns a proof or the root of an append-only tree as
/// its result: an answer that differs there differs in a hash, which no
/// family holds.
fn returns_a_proof_or_a_root(read: &Read) -> bool {
    matches!(
        read,
        Read::Prove(_)
            | Read::Tree {
                read: TreeRead::MmrRootHash | TreeRead::DenseRootHash | TreeRead::CommitmentAnchor,
                ..
            }
    )
}

/// Whether `op` breaks the contract that a caller of GroveDB keeps of a
/// put ([`Case::keeps_the_put_contract`](super::case::Case)), as the
/// grove of `db` stands in `transaction`, before the operation: it lists
/// an insert known not to replace (`InsertOnly`) at a key under which an
/// element is read, or it puts an element over a tree that is read as
/// holding an element, by a direct insert, an insert made where the
/// element differs from the one read there, a put of a batch made
/// whatever the key holds, a replace, a patch, or a move to the key. A
/// move to a key that another move of the batch moves away from puts
/// nothing over it: two keys trade places. A conditional insert puts
/// nothing over what is there, and the dedicated insert of an indexed
/// tree is held by its own rule ([`Family::SweptByARefusedInsert`]).
pub fn breaks_the_put_contract<'db, E: StreamEngine>(
    db: &'db Db<E>,
    transaction: &Tx<'db, E>,
    op: &Op,
    grove_version: &GroveVersion,
) -> bool {
    let read = |place: &Path| -> Option<Element> {
        let (key, above) = place.split_last()?;
        let above: Vec<&[u8]> = above.iter().map(Vec::as_slice).collect();
        let element = db.get_raw(
            above.as_slice().into(),
            key,
            Some(transaction),
            grove_version,
        );
        element.value.ok()
    };
    let holds_an_element = |place: &Path| read(place).is_some();
    let moved_away: Vec<Path> = (op.batch_ops())
        .filter_map(|batch_op| match batch_op {
            BatchOp::Move { path, key, .. } => Some(joined(path, key)),
            _ => None,
        })
        .collect();
    let mut over = Vec::new();
    match op {
        Op::Write(Write::Insert { path, key, .. }) => over.push(joined(path, key)),
        Op::Write(Write::InsertIfChanged { path, key, element }) => {
            let place = joined(path, key);
            if read(&place).as_ref() != Some(element) {
                over.push(place);
            }
        }
        _ => {}
    }
    for batch_op in op.batch_ops() {
        match batch_op {
            BatchOp::InsertOnly { path, key, .. } => {
                if holds_an_element(&joined(path, key)) {
                    return true;
                }
            }
            BatchOp::InsertOrReplace { path, key, .. }
            | BatchOp::Replace { path, key, .. }
            | BatchOp::Patch { path, key, .. } => over.push(joined(path, key)),
            BatchOp::Move { path, new_key, .. } => {
                let to = joined(path, new_key);
                if !moved_away.contains(&to) {
                    over.push(to);
                }
            }
            _ => {}
        }
    }
    (over.iter()).any(|place| holds_elements(db, transaction, place, grove_version))
}

/// Whether `op` is a write of elements: a direct write other than of an
/// aux record, or a batch of any kind.
fn writes_elements(op: &Op) -> bool {
    match op {
        Op::Write(Write::PutAux { .. } | Write::DeleteAux { .. }) => false,
        Op::Write(_)
        | Op::Batch(_)
        | Op::PartialBatch(_)
        | Op::FlagsBatch(_)
        | Op::FlagsPartialBatch(_)
        | Op::FlagsHandoverBatch(_) => true,
        Op::Read(_) | Op::Commit | Op::FlushPendingDrops | Op::Transaction(_) => false,
    }
}

/// How the engines answered an operation, as far as the records that a
/// plain delete left ask ([`Known::forgets`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// The reference took the operation.
    Taken,
    /// The reference refused the operation, and it is not a commit that
    /// is [`Answer::RefusedForItsUndo`].
    Refused,
    /// The operation is a commit that both engines refused for the undo
    /// scopes of its transaction, one of them still open or the
    /// transaction poisoned: both with the error of one name, and with
    /// a message that is, whole, that refusal in the same words
    /// ([`Answer::of`]). Such a commit wrote nothing on either engine,
    /// and the block is gone as after a rollback of it. A commit that
    /// one engine alone refused so, or each for another of the two, is
    /// none: the engines differ in it.
    RefusedForItsUndo,
}

impl Answer {
    /// The answer to an operation of which the reference's answer alone
    /// is known: taken (`taken`) or refused.
    pub fn of_the_reference(taken: bool) -> Self {
        match taken {
            true => Self::Taken,
            false => Self::Refused,
        }
    }

    /// The answer to `op`, which the reference answered with
    /// `reference` and the candidate with `candidate`: each the outcome
    /// of the step and the messages of its errors.
    pub fn of(op: &Op, reference: (&Outcome, &[String]), candidate: (&Outcome, &[String])) -> Self {
        let in_the_words = |said: &'_ [String]| -> Option<String> {
            let mut refusals = said
                .iter()
                .filter_map(|remark| refusal_of_a_commit_for_its_undo(remark));
            refusals.next().map(str::to_string)
        };
        let both_for_its_undo = || {
            let alike = reference.0 == candidate.0;
            let words = in_the_words(reference.1);
            matches!(op, Op::Commit)
                && alike
                && words.is_some()
                && words == in_the_words(candidate.1)
        };
        match reference.0 {
            Outcome::Returned(_) => Self::Taken,
            Outcome::Failed(_) if both_for_its_undo() => Self::RefusedForItsUndo,
            Outcome::Failed(_) => Self::Refused,
        }
    }
}

/// The places of the families that one case has made.
#[derive(Clone, Debug, Default)]
pub struct Known {
    over: Vec<Path>,
    /// The trees that keep flat records and were cleared while a child
    /// tree of them held an element ([`Known::cleared`]).
    cleared: Vec<Path>,
    /// The trees that a batch's plain delete removed while they held
    /// elements, a record of which the reference kept.
    plain_deletes: Vec<Path>,
    /// The node records the reference held at or below such a tree
    /// right before the plain delete that removed it, less every one at
    /// whose key the case has written since ([`Known::left_records`],
    /// [`Known::forgets`]): the records that the delete left with no
    /// element leading to them, by what the case did and not by what an
    /// engine holds now.
    left_records: BTreeSet<NodeKey>,
    /// `left_records` as it was at the last commit that the reference
    /// took, and nothing before the first: what a rollback of the block
    /// returns the case to ([`Known::forgets`]).
    left_at_commit: BTreeSet<NodeKey>,
    /// `left_records` as it was at each savepoint that the reference
    /// set in the block and has not returned to, the newest last: what a
    /// rollback to the newest returns the case to ([`Known::forgets`]).
    left_at_savepoints: Vec<BTreeSet<NodeKey>>,
    /// `left_records` as it was where each undo scope was opened that the
    /// reference opened in the block and has not closed, the innermost
    /// last: what a rollback of the innermost returns the case to
    /// ([`Known::forgets`]).
    left_at_scopes: Vec<BTreeSet<NodeKey>>,
    /// Every path at which an operation of the case, whatever it was
    /// answered, drops a tree flat: where a drain may delete the
    /// records that RocksDB kept ([`Known::forgets`]).
    asked_to_drop_flat: Vec<Path>,
    /// Whether an operation of the case has carried an element that
    /// takes part in backward references (an item that keeps them, or
    /// a bidirectional reference), whatever it was answered. From
    /// grove version 4 on, a batch that deletes or replaces such an
    /// element opens the subtrees of the elements at the other end,
    /// which no operation of the batch names: in such a case the words
    /// of a refusal are held to no path, and no write that the
    /// reference alone takes, and no cost of a refused batch, is of a
    /// family.
    backward_references: bool,
    /// Whether both engines took a delete at the root path of a tree
    /// that held elements, on a grove version that can leave the
    /// root-key record behind there, and no write since that both took
    /// and that changed the root hash.
    root_delete: bool,
    flat_drops: Vec<Path>,
    /// The trees among `flat_drops` whose drop has a pending record, as
    /// [`Known::pending`] was last told.
    pending: Vec<Path>,
    /// The trees among `pending` at whose path the reference reads a tree
    /// again, as [`Known::made_again`] was last told.
    remade: Vec<Path>,
    stored: [bool; FAMILIES],
    counts: Counts,
}

fn joined(path: &Path, key: &[u8]) -> Path {
    let mut joined = path.clone();
    joined.push(key.to_vec());
    joined
}

/// The places at which `op` puts an element whatever is there. An insert
/// that is made only where the key holds no element, or only where the
/// element differs, can succeed and write nothing, so it is none: where
/// such an insert does write over a tree, the place is of no family, and a
/// difference there ends the run.
fn puts(op: &Op) -> Vec<Path> {
    let places = put_elements(op).into_iter().map(|(place, _)| place);
    places.collect()
}

/// The operations of the batch `op` that the families count, where
/// `taken` says whether the reference took the operation: every one a
/// batch lists, and of a partial batch its own, with those its caller
/// adds last only where the batch has an operation of its own and the
/// reference took it. This is a rule about the lists, and no trace of
/// what GroveDB applied: it does not ask for the added operations of a
/// batch with none of its own, and whether a batch that the reference
/// did not take came to them, or to each of its own, is not looked at.
fn counted(op: &Op, taken: bool) -> impl Iterator<Item = &BatchOp> {
    let own = match op {
        Op::PartialBatch(batch) | Op::FlagsPartialBatch(batch) => Some(batch.ops.len()),
        _ => None,
    };
    let reached = match own {
        Some(0) => 0,
        Some(own) if !taken => own,
        _ => usize::MAX,
    };
    op.batch_ops().take(reached)
}

/// The places with a key that `batch_op` names.
fn keyed(batch_op: &BatchOp) -> Vec<Path> {
    match batch_op {
        BatchOp::InsertOrReplace { path, key, .. }
        | BatchOp::InsertOnly { path, key, .. }
        | BatchOp::InsertIfNotExists { path, key, .. }
        | BatchOp::Replace { path, key, .. }
        | BatchOp::Patch { path, key, .. }
        | BatchOp::RefreshReference { path, key, .. }
        | BatchOp::Delete { path, key, .. }
        | BatchOp::DeleteTree { path, key, .. }
        | BatchOp::DropFlat { path, key, .. } => vec![joined(path, key)],
        BatchOp::Move {
            path, key, new_key, ..
        } => vec![joined(path, key), joined(path, new_key)],
        BatchOp::Append { .. } => Vec::new(),
    }
}

/// Whether the operations of the batch `op`, those its caller adds last
/// among them, name `place` once at most, each key an operation names
/// counted. Where the batch names a key twice, one operation can take the
/// place of another, and which of them the batch applies is not looked
/// at: a put or a flat drop there makes no place of a family.
fn named_once(op: &Op, place: &Path) -> bool {
    let named = op.batch_ops().flat_map(keyed);
    named.filter(|named| named == place).count() <= 1
}

/// The places of [`puts`], each with the element that is put there, as
/// the families count them for an operation the reference takes
/// ([`counted`], [`named_once`]).
fn put_elements(op: &Op) -> Vec<(Path, &Element)> {
    let mut puts = Vec::new();
    if let Op::Write(
        Write::Insert { path, key, element }
        | Write::IndexedInsert {
            path, key, element, ..
        },
    ) = op
    {
        puts.push((joined(path, key), element));
    }
    for batch_op in counted(op, true) {
        if let BatchOp::InsertOrReplace {
            path, key, element, ..
        }
        | BatchOp::InsertOnly {
            path, key, element, ..
        }
        | BatchOp::Replace {
            path, key, element, ..
        }
        | BatchOp::Patch {
            path, key, element, ..
        } = batch_op
        {
            puts.push((joined(path, key), element));
        }
    }
    puts.retain(|(place, _)| named_once(op, place));
    puts
}

/// The trees `op` drops flat, as the families count them for an operation
/// the reference takes ([`counted`], [`named_once`]).
fn flat_drops(op: &Op) -> Vec<Path> {
    let mut drops = Vec::new();
    if let Op::Write(Write::DropFlat { path, key }) = op {
        drops.push(joined(path, key));
    }
    for batch_op in counted(op, true) {
        if let BatchOp::DropFlat { path, key, .. } = batch_op {
            drops.push(joined(path, key));
        }
    }
    drops.retain(|place| named_once(op, place));
    drops
}

/// The trees a batch `op` removes by a plain delete, as the families
/// count them for an operation the reference takes ([`counted`],
/// [`named_once`]).
fn plain_deletes(op: &Op) -> Vec<Path> {
    let mut deletes = Vec::new();
    for batch_op in counted(op, true) {
        if let BatchOp::Delete { path, key } = batch_op {
            deletes.push(joined(path, key));
        }
    }
    deletes.retain(|place| named_once(op, place));
    deletes
}

/// The trees a batch `op` removes by a delete of a tree, as the families
/// count them for an operation the reference takes ([`counted`],
/// [`named_once`]).
fn tree_deletes(op: &Op) -> Vec<Path> {
    let mut deletes = Vec::new();
    for batch_op in counted(op, true) {
        if let BatchOp::DeleteTree { path, key, .. } = batch_op {
            deletes.push(joined(path, key));
        }
    }
    deletes.retain(|place| named_once(op, place));
    deletes
}

/// Whether `transaction` reads in `db` a tree that keeps flat records
/// at `place`.
fn keeps_flat_records<'db, E: StreamEngine>(
    db: &'db Db<E>,
    transaction: &Tx<'db, E>,
    place: &Path,
    grove_version: &GroveVersion,
) -> bool {
    let Some((key, above)) = place.split_last() else {
        return false;
    };
    let above: Vec<&[u8]> = above.iter().map(Vec::as_slice).collect();
    let element = db
        .get_raw(
            above.as_slice().into(),
            key,
            Some(transaction),
            grove_version,
        )
        .value;
    element.is_ok_and(|element| element.uses_non_merk_data_storage())
}

/// Whether `transaction` reads in `db`, at `place`, a keyed child of a
/// tree that keeps flat records under whose own path a record is
/// stored: a child tree that holds something. GroveDB reads no element
/// under such a tree, so the records say it: a node under the child's
/// key in the subtree of the tree, and a record under the child's own
/// path ([`a_node_is_under`], [`a_record_is_under`]).
fn holds_records_as_a_keyed_child<'db, E: StreamEngine>(
    db: &'db Db<E>,
    transaction: &Tx<'db, E>,
    place: &Path,
    grove_version: &GroveVersion,
) -> bool {
    let Some((key, above)) = place.split_last() else {
        return false;
    };
    keeps_flat_records(db, transaction, &above.to_vec(), grove_version)
        && a_node_is_under(db, transaction, above, key).unwrap_or(false)
        && a_record_is_under(db, transaction, place).unwrap_or(false)
}

/// Whether `transaction` reads in `db` a tree at `place` as empty, and
/// nothing where it cannot ask: where no tree is there, or the read
/// fails.
fn reads_empty<'db, E: StreamEngine>(
    db: &'db Db<E>,
    transaction: &Tx<'db, E>,
    place: &Path,
    grove_version: &GroveVersion,
) -> Option<bool> {
    db.is_empty_tree(place.as_slice(), Some(transaction), grove_version)
        .value
        .ok()
}

/// Whether `transaction` reads in `db` a tree at `place` that holds an
/// element. A tree that keeps flat records has no Merk that says so:
/// it holds one where a node is under its prefix, which a keyed child
/// puts there ([`node_keys_under`]), as the reference shows it.
fn holds_elements<'db, E: StreamEngine>(
    db: &'db Db<E>,
    transaction: &Tx<'db, E>,
    place: &Path,
    grove_version: &GroveVersion,
) -> bool {
    let Some((key, above)) = place.split_last() else {
        return false;
    };
    let above: Vec<&[u8]> = above.iter().map(Vec::as_slice).collect();
    let element = db
        .get_raw(
            above.as_slice().into(),
            key,
            Some(transaction),
            grove_version,
        )
        .value;
    let Ok(element) = element else {
        return false;
    };
    if !element.is_any_tree() {
        return false;
    }
    let segments: Vec<&[u8]> = place.iter().map(Vec::as_slice).collect();
    let holds = db
        .is_empty_tree(segments.as_slice(), Some(transaction), grove_version)
        .value
        .is_ok_and(|empty| !empty);
    let a_keyed_child = || {
        let nodes = node_keys_under(db, transaction, place, grove_version);
        nodes.is_ok_and(|nodes| !nodes.is_empty())
    };
    holds || (element.uses_non_merk_data_storage() && a_keyed_child())
}

/// The subtrees `op` writes elements into: of a direct write the subtree
/// it names, and of a batch that of each operation the families count
/// for it, where `taken` says whether the reference took it
/// ([`counted`]).
fn written_subtrees(op: &Op, taken: bool) -> Vec<Path> {
    let mut subtrees = Vec::new();
    if let Op::Write(write) = op {
        match write {
            Write::Insert { path, .. }
            | Write::Delete { path, .. }
            | Write::ClearSubtree { path }
            | Write::Append { path, .. }
            | Write::DropFlat { path, .. }
            | Write::InsertIfNotExists { path, .. }
            | Write::InsertIfChanged { path, .. }
            | Write::DeleteIfEmptyTree { path, .. }
            | Write::DeleteUpTree { path, .. }
            | Write::DeleteBuilt { path, .. }
            | Write::IndexedInsert { path, .. }
            | Write::IndexedDelete { path, .. }
            | Write::ReconcileIndexed { path }
            | Write::CommitmentInsert { path, .. }
            | Write::SectionalDelete { path, .. }
            | Write::SectionalDeleteUpTree { path, .. }
            | Write::ConvertToBigSumTree { path, .. }
            | Write::LoadSubtree { path, .. } => subtrees.push(path.clone()),
            Write::PutAux { .. } | Write::DeleteAux { .. } => {}
        }
    }
    subtrees.extend(counted(op, taken).map(|batch_op| batch_op.path().clone()));
    subtrees
}

/// Whether `transaction` reads in `db` a tree at `place` that keeps a
/// Merk and whose element names a root: the tree a batch of grove
/// version 4 or 5 looks through before it removes it.
fn names_a_root_in_a_merk<'db, E: StreamEngine>(
    db: &'db Db<E>,
    transaction: &Tx<'db, E>,
    place: &Path,
    grove_version: &GroveVersion,
) -> bool {
    let Some((key, above)) = place.split_last() else {
        return false;
    };
    let above: Vec<&[u8]> = above.iter().map(Vec::as_slice).collect();
    let element = db
        .get_raw(
            above.as_slice().into(),
            key,
            Some(transaction),
            grove_version,
        )
        .value;
    element.is_ok_and(|tree| {
        let root = tree.root_key_and_tree_type();
        !tree.uses_non_merk_data_storage() && root.is_some_and(|(root, _)| root.is_some())
    })
}

fn read_places(read: &Read, places: &mut Vec<Path>) {
    match read {
        Read::Get { path, key }
        | Read::HasRaw { path, key }
        | Read::Fetch { path, key, .. }
        | Read::DumpSubtree { path, key } => {
            places.push(path.clone());
            places.push(joined(path, key));
        }
        Read::IsEmptyTree { path } | Read::Tree { path, .. } => places.push(path.clone()),
        Read::Query(query) => places.push(query.path.clone()),
        Read::PathQuery { query, .. }
        | Read::Rows { query, .. }
        | Read::KeysOptional { query, .. }
        | Read::ItemValues { query, .. }
        | Read::SumValues { query }
        | Read::BigSum { query, .. } => places.push(query.path.clone()),
        Read::SumBudget { query, .. } => places.push(query.path.clone()),
        Read::Many { queries } => places.extend(queries.iter().map(|query| query.path.clone())),
        Read::Prove(
            Prove::BulkPositionRange { path, key, .. } | Prove::BranchChunk { path, key, .. },
        ) => {
            places.push(path.clone());
            places.push(joined(path, key));
        }
        Read::Prove(Prove::TrunkChunk { path, .. } | Prove::Chunk { path, .. }) => {
            places.push(path.clone());
        }
        Read::Prove(Prove::PathQuery(query)) => places.push(query.path.clone()),
        Read::Prove(Prove::Many(queries)) => {
            places.extend(queries.iter().map(|query| query.path.clone()));
        }
        // An aux record is under no path.
        Read::GetAux { .. } | Read::AuxByPrefix { .. } => {}
    }
}

/// The path queries of `read`.
fn queries(read: &Read) -> Vec<grovedb::PathQuery> {
    match read {
        Read::Query(query) => vec![query.to_path_query()],
        Read::PathQuery { query, .. }
        | Read::Rows { query, .. }
        | Read::KeysOptional { query, .. }
        | Read::ItemValues { query, .. }
        | Read::SumValues { query }
        | Read::BigSum { query, .. }
        | Read::Prove(Prove::PathQuery(query)) => vec![(**query).clone()],
        Read::Many { queries } | Read::Prove(Prove::Many(queries)) => queries.clone(),
        Read::SumBudget { .. }
        | Read::Get { .. }
        | Read::HasRaw { .. }
        | Read::Fetch { .. }
        | Read::IsEmptyTree { .. }
        | Read::Tree { .. }
        | Read::Prove(_)
        | Read::DumpSubtree { .. }
        | Read::GetAux { .. }
        | Read::AuxByPrefix { .. } => Vec::new(),
    }
}

/// Whether `branch` leads into the subtree under a key it is taken for.
fn goes_down(branch: &SubqueryBranch) -> bool {
    let along = branch.subquery_path.as_ref();
    branch.subquery.is_some() || along.is_some_and(|along| !along.is_empty())
}

/// The branch of `query` that `key` takes: the first conditional one
/// whose item selects the key, and else the default one.
fn branch_of<'query>(query: &'query grovedb::Query, key: &[u8]) -> &'query SubqueryBranch {
    let mut conditional = query.conditional_subquery_branches.iter().flatten();
    conditional
        .find(|(item, _)| item.contains(key))
        .map_or(&query.default_subquery_branch, |(_, branch)| branch)
}

/// Whether some key that the items of `query` select takes a branch that
/// goes down.
///
/// A few keys decide it. The items of the query and of its conditional
/// branches are ranges of keys, so the keys that are selected and take
/// one branch are made of the bounds of those ranges and of the gaps
/// between two bounds that follow each other. The least key of a gap is
/// the bound before it with a zero byte added, and the least key of all
/// is the empty one: where a set so made holds any key, it holds one of
/// these.
fn goes_down_somewhere(query: &grovedb::Query) -> bool {
    let conditional = query.conditional_subquery_branches.iter().flatten();
    let ranges = query.items.iter().chain(conditional.map(|(item, _)| item));
    let mut keys = vec![Vec::new()];
    for range in ranges {
        let bounds = [range.lower_bound().0, range.upper_bound().0];
        for bound in bounds.into_iter().flatten() {
            keys.push(bound.to_vec());
            keys.push([bound, &[0]].concat());
        }
    }
    let selected = |key: &Vec<u8>| query.items.iter().any(|item| item.contains(key));
    (keys.iter().filter(|key| selected(key))).any(|key| goes_down(branch_of(query, key)))
}

/// Whether `query`, asked of a subtree, reads the subtree at `below`, a
/// path down from its own, and if it does, whether it goes on into a
/// subtree below that one.
///
/// A query goes into the subtree under a key that its items select where
/// the branch of that key ([`branch_of`]) has a subquery path or a
/// subquery. It reads the subtrees along the subquery path for the next
/// key of the path, and with a subquery the subtree at the end of the
/// path, of which the subquery is then asked. Of its own subtree it goes
/// on below where some key its items select takes a branch that goes down
/// ([`goes_down_somewhere`]). Which keys hold a tree, and where a limit
/// ends the query, is not looked at.
///
/// With `proved`, the subtree under a key that the items of the query, or
/// of a subquery it comes to, select is read as well, and nothing below
/// it: a proof binds a tree it returns that is no Merk to the tree's own
/// records.
fn reads(query: &grovedb::Query, below: &[Vec<u8>], proved: bool) -> Option<bool> {
    let Some((key, below)) = below.split_first() else {
        return Some(goes_down_somewhere(query));
    };
    if !query.items.iter().any(|item| item.contains(key)) {
        return None;
    }
    let bound = (proved && below.is_empty()).then_some(false);
    let branch = branch_of(query, key);
    let along = branch.subquery_path.as_deref().unwrap_or_default();
    if below.len() < along.len() {
        let further = below.len() + 1 < along.len() || branch.subquery.is_some();
        return along.starts_with(below).then_some(further).or(bound);
    }
    let down = || {
        let subquery = branch.subquery.as_ref()?;
        let below = below.strip_prefix(along)?;
        reads(subquery, below, proved)
    };
    down().or(bound)
}

/// The places `op` names: the subtree it reads or writes in, and with a
/// key the place under that key. Of a batch, those of the operations
/// the families count for it, where `taken` says whether the reference
/// took it ([`counted`]).
fn places(op: &Op, taken: bool) -> Vec<Path> {
    let mut places = Vec::new();
    match op {
        Op::Read(read)
        | Op::Transaction(TransactionOp::SnapshotRead(read) | TransactionOp::BlockRead(read)) => {
            read_places(read, &mut places);
        }
        Op::Write(
            Write::Insert { path, key, .. }
            | Write::Delete { path, key }
            | Write::DropFlat { path, key }
            | Write::InsertIfNotExists { path, key, .. }
            | Write::InsertIfChanged { path, key, .. }
            | Write::DeleteIfEmptyTree { path, key }
            | Write::DeleteUpTree { path, key, .. }
            | Write::DeleteBuilt { path, key }
            | Write::IndexedInsert { path, key, .. }
            | Write::IndexedDelete { path, key, .. }
            | Write::SectionalDelete { path, key }
            | Write::SectionalDeleteUpTree { path, key, .. }
            | Write::ConvertToBigSumTree { path, key, .. },
        ) => {
            places.push(path.clone());
            places.push(joined(path, key));
        }
        Op::Write(
            Write::ClearSubtree { path }
            | Write::Append { path, .. }
            | Write::ReconcileIndexed { path }
            | Write::CommitmentInsert { path, .. },
        ) => places.push(path.clone()),
        // The tree that is dumped and the tree that takes the dump.
        Op::Write(Write::LoadSubtree { path, key, to }) => {
            places.push(path.clone());
            places.push(joined(path, key));
            places.push(joined(path, to));
        }
        Op::Write(Write::PutAux { .. } | Write::DeleteAux { .. })
        | Op::Commit
        | Op::FlushPendingDrops
        | Op::Transaction(_) => {}
        Op::Batch(_)
        | Op::PartialBatch(_)
        | Op::FlagsBatch(_)
        | Op::FlagsPartialBatch(_)
        | Op::FlagsHandoverBatch(_) => {}
    }
    for batch_op in counted(op, taken) {
        places.push(batch_op.path().clone());
        places.extend(keyed(batch_op));
    }
    places
}

impl Known {
    /// The trees that hold elements, as `transaction` reads `db`, among
    /// the places at which `op` puts an element: asked before the
    /// operation is applied, and handed to [`Known::took`] once both
    /// engines took it. A child tree of a tree that keeps flat records
    /// is one where a record is stored under its own path
    /// ([`holds_records_as_a_keyed_child`]).
    pub fn trees_under<'db, E: StreamEngine>(
        db: &'db Db<E>,
        transaction: &Tx<'db, E>,
        op: &Op,
        grove_version: &GroveVersion,
    ) -> Vec<Path> {
        let mut trees = puts(op);
        trees.retain(|place| {
            holds_elements(db, transaction, place, grove_version)
                || holds_records_as_a_keyed_child(db, transaction, place, grove_version)
        });
        trees
    }

    /// The trees that hold elements, as `transaction` reads `db`, among
    /// those that a batch `op` removes by a plain delete, and by a
    /// delete of a tree where the tree keeps flat records: asked before
    /// the operation is applied. A delete of such a tree removes the
    /// records under the tree's own path and nothing below a child tree
    /// of it, whose element names no root to walk from. A delete of a
    /// tree that keeps a Merk is none.
    pub fn trees_under_a_plain_delete<'db, E: StreamEngine>(
        db: &'db Db<E>,
        transaction: &Tx<'db, E>,
        op: &Op,
        grove_version: &GroveVersion,
    ) -> Vec<Path> {
        let mut trees = plain_deletes(op);
        let flat = |place: &Path| keeps_flat_records(db, transaction, place, grove_version);
        trees.extend(tree_deletes(op).into_iter().filter(flat));
        trees.retain(|place| holds_elements(db, transaction, place, grove_version));
        trees
    }

    /// Those of `trees` that the batch `op` removes by a delete of the
    /// tree and at or below whose path `transaction` still reads in `db`
    /// one of `records`, the node records that it read there before the
    /// batch ([`Known::records_below`]): asked of the reference once the
    /// batch is applied, beside [`Known::left_a_record`], and handed to
    /// [`Known::took`] with its trees. A delete of a tree that keeps
    /// flat records leaves no record under the tree's own path, and
    /// leaves what a child tree of it held. Where the reference cannot
    /// be read, none.
    pub fn left_a_record_below<'db, E: StreamEngine>(
        db: &'db Db<E>,
        transaction: &Tx<'db, E>,
        op: &Op,
        mut trees: Vec<Path>,
        records: &[NodeKey],
    ) -> Vec<Path> {
        let removed = tree_deletes(op);
        trees.retain(|tree| {
            let below = records
                .iter()
                .filter(|(subtree, _)| subtree.starts_with(tree));
            let below: Vec<&NodeKey> = below.collect();
            removed.contains(tree) && nodes_held(db, transaction, &below).is_ok_and(|held| held > 0)
        });
        trees
    }

    /// Those of `trees` under whose path `transaction` reads a record in
    /// `db` ([`a_record_is_under`]): asked of the reference once a batch
    /// that removed them by a plain delete
    /// ([`Known::trees_under_a_plain_delete`]) is applied, and handed to
    /// [`Known::took`]. Where the reference cannot be read, none.
    pub fn left_a_record<'db, E: StreamEngine>(
        db: &'db Db<E>,
        transaction: &Tx<'db, E>,
        mut trees: Vec<Path>,
    ) -> Vec<Path> {
        trees.retain(|tree| a_record_is_under(db, transaction, tree).is_ok_and(|left| left));
        trees
    }

    /// The trees that `op`, a whole batch of checked operations
    /// ([`Op::Batch`] that lists no flat drop), removes by a plain
    /// delete or replaces by a put that is made whatever the key holds,
    /// on a grove version from the fourth on, where `candidate` reads a
    /// tree that keeps a Merk and whose element names a root, and at or
    /// below which `reference` holds node records that `candidate` does
    /// not hold, each as its block sees it ([`node_keys_below`]), every
    /// one of them in a subtree at or below a place where RocksDB kept
    /// records (of [`Family::BelowPlainDelete`] or
    /// [`Family::WrittenOver`]): asked before the operation is applied.
    /// A tree at or below which an engine holds
    /// more than [`MOST_LISTED_BELOW`] records, or cannot be read, is
    /// none. A batch of operations that declare no check looks through
    /// nothing before it removes a tree, and has none. A partial batch
    /// has none either: this family is of whole batches alone, whatever
    /// a partial batch looks through. With the trees, what the paths of the subtrees cost in
    /// hash calls that the look opens under the records which the
    /// reference alone holds at or below them: under each that is the
    /// element of a tree that keeps a Merk ([`KeptBelow::path_hashes`]).
    pub fn kept_below_a_removed_tree<'db, A: StreamEngine, B: StreamEngine>(
        &self,
        reference: (&'db Db<A>, &Tx<'db, A>),
        candidate: (&'db Db<B>, &Tx<'db, B>),
        op: &Op,
        grove_version: &GroveVersion,
    ) -> KeptBelow {
        // A flat drop is the one operation of such a batch that declares
        // no check: a batch that lists one is not a batch of checked
        // operations.
        let checked = |batch_op: &BatchOp| !matches!(batch_op, BatchOp::DropFlat { .. });
        let checked_and_whole = matches!(op, Op::Batch(_)) && op.batch_ops().all(checked);
        let no_place = self.plain_deletes.is_empty() && self.over.is_empty();
        if grove_version.protocol_version < FIRST_VERSION_THAT_LOOKS_THROUGH_A_REMOVED_TREE
            || !checked_and_whole
            || no_place
        {
            return KeptBelow::default();
        }
        let mut trees = plain_deletes(op);
        trees.extend(puts(op));
        trees.retain(|tree| {
            let (db, transaction) = candidate;
            names_a_root_in_a_merk(db, transaction, tree, grove_version)
        });
        // A record is one that a plain delete or an element written
        // over a tree left where its subtree is at or below the place
        // of one.
        let kept = |(subtree, _): &&NodeKey| {
            let mut places = self.plain_deletes.iter().chain(&self.over);
            places.any(|place| subtree.starts_with(place))
        };
        // The records the reference alone holds that are the element of
        // a tree that keeps a Merk, each with the tree that holds it.
        let mut merks: Vec<(Path, NodeKey)> = Vec::new();
        trees.retain(|tree| {
            let most = MOST_LISTED_BELOW;
            let was = node_records_below(reference.0, reference.1, tree, most, grove_version);
            let is = node_keys_below(candidate.0, candidate.1, tree, most, grove_version);
            match (was, is) {
                (Ok(Some(was)), Ok(Some(is))) => {
                    let more: Vec<&NodeKey> = was.keys().filter(|key| !is.contains(*key)).collect();
                    let counts = !more.is_empty() && more.iter().all(kept);
                    if counts {
                        let merk = more.into_iter().filter(|key| was[*key]);
                        merks.extend(merk.map(|key| (tree.clone(), key.clone())));
                    }
                    counts
                }
                _ => false,
            }
        });
        let path_hashes = |(subtree, key): &NodeKey| {
            let opened = joined(subtree, key);
            let segments: Vec<&[u8]> = opened.iter().map(Vec::as_slice).collect();
            let prefix = build_prefix(SubtreePath::from(segments.as_slice()));
            u64::from(prefix.cost.hash_node_calls)
        };
        let opened = merks.into_iter().map(|(tree, record)| {
            let hashes = path_hashes(&record);
            (tree, record, hashes)
        });
        // Each record once, though two of the trees hold it.
        let all = KeptBelow {
            path_hashes: 0,
            opened: opened.collect(),
            trees,
        };
        all.of(|_| true)
    }

    /// The family of a differing answer to a batch that removes the
    /// trees `kept` ([`Known::kept_below_a_removed_tree`]), which the
    /// engines answered with `reference` and `candidate` and differently
    /// in `parts`: [`Family::KeptRecordsCost`] where there is such a
    /// tree, both engines took the batch, or both refused it with the
    /// same error and with `refused_after_the_look` each has the root
    /// hash it had and `kept` are the trees that both looked through
    /// before the operation they refused at
    /// ([`Known::refused_after_the_look`]),
    /// they differ in the cost and in
    /// no other part, and the costs differ in the seeks, the bytes
    /// loaded and the hash calls alone, the reference's being no smaller
    /// in any, and its hash calls the larger by no more than the paths
    /// of the subtrees cost that the look opens under the records it
    /// alone holds ([`KeptBelow::path_hashes`]; D-394, D-403). None
    /// otherwise.
    pub fn family_of_cost(
        kept: &KeptBelow,
        reference: &Step,
        candidate: &Step,
        parts: &[Part],
        refused_after_the_look: bool,
    ) -> Option<Family> {
        let (was, is) = (&reference.cost, &candidate.cost);
        let read_alone = OperationCost {
            seek_count: was.seek_count,
            storage_loaded_bytes: was.storage_loaded_bytes,
            hash_node_calls: was.hash_node_calls,
            ..is.clone()
        } == *was;
        let more =
            was.seek_count >= is.seek_count && was.storage_loaded_bytes >= is.storage_loaded_bytes;
        let opened = was.hash_node_calls.checked_sub(is.hash_node_calls);
        let opened = opened.is_some_and(|hashes| u64::from(hashes) <= kept.path_hashes);
        let alike = match (&reference.outcome, &candidate.outcome) {
            (Outcome::Returned(_), Outcome::Returned(_)) => true,
            (Outcome::Failed(was), Outcome::Failed(is)) => was == is && refused_after_the_look,
            _ => false,
        };
        (!kept.trees.is_empty() && alike && parts == [Part::Cost] && read_alone && more && opened)
            .then_some(Family::KeptRecordsCost)
    }

    /// Those of the trees `kept` ([`Known::kept_below_a_removed_tree`])
    /// that a batch `op` which both engines refused looked through on
    /// both engines before it was refused, as far as the refusals show
    /// it, with what the paths under their records cost. None where it
    /// looked through none of them.
    ///
    /// On grove versions 4 and 5 a batch of plain deletes looks at its
    /// operations in the order they are listed, before it applies any:
    /// it opens the subtree of each, and looks through the tree that
    /// the operation removes. So both engines looked through such a
    /// tree where: `op` is a whole batch that lists plain deletes
    /// and nothing else; the case has met no element that takes part
    /// in backward references; both engines said the same words,
    /// GroveDB's for no element above a subtree
    /// ([`refuses_for_no_element_above`]), which no other path of the
    /// batch prints so ([`says_no_element_above_alone`]); and the
    /// first operation of the batch into that subtree is listed after
    /// the delete of the tree. A tree whose delete the batch lists
    /// after that operation was looked through by neither engine: it
    /// is none of the answer, and neither are the paths under its
    /// records. A batch that is refused at an operation before every
    /// such delete, or by the engines at different operations, has not
    /// looked on both.
    ///
    /// Or both engines said GroveDB's words for a batch that modifies a
    /// tree which it deletes ([`MODIFIES_A_TREE_IT_DELETES`]): that
    /// refusal comes while the batch applies, after its look at every
    /// operation, so such a batch looked through every tree of `kept`,
    /// wherever it lists their deletes.
    pub fn refused_after_the_look(
        &self,
        op: &Op,
        kept: &KeptBelow,
        reference_said: &[String],
        candidate_said: &[String],
    ) -> Option<KeptBelow> {
        let deletes_alone = matches!(op, Op::Batch(_))
            && (op.batch_ops()).all(|batch_op| matches!(batch_op, BatchOp::Delete { .. }));
        if !deletes_alone || self.backward_references || kept.trees.is_empty() {
            return None;
        }
        let while_it_applied = |said: &[String]| {
            let those = |remark: &String| remark.contains(MODIFIES_A_TREE_IT_DELETES);
            said.iter().any(those)
        };
        if while_it_applied(reference_said) && while_it_applied(candidate_said) {
            return Some(kept.of(|_| true));
        }
        let refused_at = op.batch_ops().position(|batch_op| {
            let subtree = batch_op.path();
            says_no_element_above_alone(op, reference_said, subtree)
                && says_no_element_above_alone(op, candidate_said, subtree)
        })?;
        let removed_at = |tree: &Path| {
            op.batch_ops().position(|batch_op| match batch_op {
                BatchOp::Delete { path, key } => joined(path, key) == *tree,
                _ => false,
            })
        };
        let looked = kept.of(|tree| removed_at(tree).is_some_and(|at| at < refused_at));
        (!looked.trees.is_empty()).then_some(looked)
    }

    /// The subtree that `op` writes into and whose own element is a
    /// record that a plain delete left, where `op` is of the one shape
    /// in which the order of its opens is known, with whether the
    /// reference holds that record as the element of a tree that keeps
    /// a Merk: none, or one.
    ///
    /// - On the first three grove versions a batch of plain deletes
    ///   opens its subtrees from the deepest level up, and opens nothing
    ///   before; within a level it opens its paths in their order, key
    ///   by key and byte by byte (`KeyInfoPath`'s). There the subtree is
    ///   of the deepest level among the subtrees the batch writes into,
    ///   and the first of that level in that order whose element
    ///   `candidate` does not hold as a tree: it opens every one before
    ///   it, and refuses at that one. From the fourth on such a batch
    ///   looks at its operations in the order they are listed, before
    ///   it applies any, and opens the subtree of each: there the
    ///   subtree is that of the first operation listed whose element
    ///   `candidate` does not hold as a tree, and the case has met no
    ///   element that takes part in backward references.
    /// - `op` is a batch or a batch with the flags callbacks that lists
    ///   plain deletes and nothing else: it puts no tree, follows no
    ///   reference, and opens the paths of [`opened_by`] alone.
    /// - Either way the subtree is the first that the batch cannot open
    ///   on `candidate`.
    /// - The record under the subtree's key in the subtree above is one
    ///   the case remembers ([`Known::left_records`],
    ///   [`Known::forgets`]), which `reference` holds, and `candidate`
    ///   does not. Where `reference` holds it as the element of a tree
    ///   that keeps a Merk it opens the subtree by it; where it holds it
    ///   as another element it refuses there, for a parent that is no
    ///   tree.
    ///
    /// Asked before the operation is applied. The tree that the delete
    /// removed need not have been made again: GroveDB opens the Merk of
    /// a batch's path by the element right above it and by nothing
    /// higher.
    pub fn under_a_left_record<'db, A: StreamEngine, B: StreamEngine>(
        &self,
        reference: (&'db Db<A>, &Tx<'db, A>),
        candidate: (&'db Db<B>, &Tx<'db, B>),
        op: &Op,
        grove_version: &GroveVersion,
    ) -> Vec<(Path, bool)> {
        let deletes_alone = matches!(op, Op::Batch(_) | Op::FlagsBatch(_))
            && (op.batch_ops()).all(|batch_op| matches!(batch_op, BatchOp::Delete { .. }));
        let listed = Self::looks_in_the_order_listed(grove_version);
        if self.left_records.is_empty() || !deletes_alone || (listed && self.backward_references) {
            return Vec::new();
        }
        let mut subtrees = written_subtrees(op, true);
        subtrees.sort();
        subtrees.dedup();
        let deepest = subtrees.iter().map(Vec::len).max().unwrap_or(0);
        let held_by_the_candidate = |subtree: &Path| {
            let Some((key, above)) = subtree.split_last() else {
                return false;
            };
            let above: Vec<&[u8]> = above.iter().map(Vec::as_slice).collect();
            let (db, transaction) = candidate;
            let element = db.get_raw(
                above.as_slice().into(),
                key,
                Some(transaction),
                grove_version,
            );
            element.value.is_ok_and(|element| element.is_any_tree())
        };
        let opened_first = match listed {
            true => (op.batch_ops().map(BatchOp::path))
                .find(|path| !held_by_the_candidate(path))
                .cloned(),
            false => (subtrees.iter())
                .filter(|path| path.len() == deepest)
                .find(|path| !held_by_the_candidate(path))
                .cloned(),
        };
        let kept_as = |subtree: &Path| -> Option<bool> {
            let (key, above) = subtree.split_last()?;
            let record = (above.to_vec(), key.clone());
            if !self.left_records.contains(&record) {
                return None;
            }
            let (db, transaction) = reference;
            let most = MOST_LISTED_BELOW;
            let kept = node_records_below(db, transaction, above, most, grove_version);
            let a_tree = *kept.ok()??.get(&record)?;
            let candidate_holds = a_node_is_under(candidate.0, candidate.1, above, key);
            (candidate_holds == Ok(false)).then_some(a_tree)
        };
        opened_first
            .and_then(|subtree| kept_as(&subtree).map(|a_tree| (subtree, a_tree)))
            .into_iter()
            .collect()
    }

    /// Whether a batch of plain deletes looks at its operations in the
    /// order they are listed before it applies any, on `grove_version`:
    /// from the fourth on.
    pub fn looks_in_the_order_listed(grove_version: &GroveVersion) -> bool {
        grove_version.protocol_version >= FIRST_VERSION_THAT_LOOKS_THROUGH_A_REMOVED_TREE
    }

    /// The family of a differing answer to `op` which the engines
    /// answered with `reference` and `candidate` and differently in
    /// `parts`: [`Family::RefusedBelowPlainDelete`] where `op` is a write
    /// of elements, both engines refused it, they differ in the cost or
    /// the error and in no other part, with `unchanged` the root hash of
    /// each engine after it is that engine's own from before it, and
    /// one of two holds.
    ///
    /// - One at least of the subtrees it writes into
    ///   ([`written_subtrees`]) is at or below a place of
    ///   [`Family::BelowPlainDelete`] and every other is the subtree such
    ///   a removed tree was in. The subtrees are those of every
    ///   operation the batch lists, with what the caller of a partial
    ///   batch adds: how far a refused batch came is not known.
    /// - `at` holds ([`AtALeftRecord`]): `op` is a batch of plain
    ///   deletes whose first subtree that the candidate cannot open is
    ///   under a record that a plain delete left
    ///   ([`Known::under_a_left_record`]); the candidate's answer is
    ///   `InvalidPath` and its remark GroveDB's for no element above
    ///   that subtree, printed so by no other path of the batch
    ///   ([`says_no_element_above_alone`]); and one of two holds.
    ///   - The reference holds the record as the element of a tree that
    ///     keeps a Merk. Its answer is `InvalidPath`, its remark is
    ///     GroveDB's for no element above a path that the batch opens
    ///     later (on the first three grove versions another path that
    ///     is shallower, or as deep and greater in the order of paths:
    ///     a batch of those versions goes through its levels from the
    ///     deepest up, and through the subtrees of one level in that
    ///     order; from the fourth on the subtree of an operation that is
    ///     listed after the first one into that subtree), printed so by
    ///     no other path of the batch, and it was charged more bytes
    ///     loaded than the candidate and no fewer seeks and hash calls.
    ///     The reference read the record it kept there, opened the
    ///     subtree, and refused at one it came to afterwards.
    ///   - The reference holds the record as another element. Its answer
    ///     is `CorruptedPath`, and its remark GroveDB's for a parent
    ///     that is no tree ([`PARENT_IS_NO_TREE`]). Those words name no
    ///     path: the reference opened every subtree before that one as
    ///     the candidate did, since the candidate holds each as a tree,
    ///     and refused at the record it kept. Its cost is not held: one of
    ///     GroveDB's opens charges nothing for that refusal
    ///     (`grovedb/src/batch/mod.rs`, the open of a batch's Merk by
    ///     the element above it).
    ///
    /// None otherwise: a write that one engine takes is of no family
    /// here.
    pub fn family_of_refused_write(
        &self,
        op: &Op,
        reference: &Outcome,
        candidate: &Outcome,
        parts: &[Part],
        unchanged: bool,
        at: &AtALeftRecord,
    ) -> Option<Family> {
        let refused = |outcome: &Outcome| matches!(outcome, Outcome::Failed(_));
        let of_the_refusal = |part: &Part| matches!(part, Part::Cost | Part::Error);
        let below = |path: &Path| self.plain_deletes.iter().any(|tree| path.starts_with(tree));
        let above = |path: &Path| {
            let was_in = |tree: &Path| tree.split_last().is_some_and(|(_, above)| above == path);
            self.plain_deletes.iter().any(was_in)
        };
        let subtrees = written_subtrees(op, true);
        let within =
            subtrees.iter().any(below) && subtrees.iter().all(|path| below(path) || above(path));
        let failed_with = |outcome: &Outcome, name: &str| matches!(outcome, Outcome::Failed(error) if error == name);
        let invalid = |outcome: &Outcome| failed_with(outcome, "InvalidPath");
        let at_a_left_record = || {
            let said_of = |other: &Path| says_no_element_above_alone(op, at.reference_said, other);
            let listed_at =
                |path: &Path| op.batch_ops().position(|batch_op| batch_op.path() == path);
            let further_on = |subtree: &Path| match at.in_the_order_listed {
                false => (opened_by(op).iter()).any(|other| {
                    let later = other.len() < subtree.len()
                        || (other.len() == subtree.len() && other > subtree);
                    later && said_of(other)
                }),
                true => op.batch_ops().map(BatchOp::path).any(|other| {
                    other != subtree && listed_at(subtree) < listed_at(other) && said_of(other)
                }),
            };
            let no_tree = PARENT_IS_NO_TREE.to_string();
            invalid(candidate)
                && at.subtrees.iter().any(|(subtree, a_tree)| {
                    let refused_there = says_no_element_above_alone(op, at.candidate_said, subtree);
                    let further =
                        || invalid(reference) && at.reference_read_more && further_on(subtree);
                    let at_the_record = || {
                        failed_with(reference, "CorruptedPath")
                            && at.reference_said.contains(&no_tree)
                    };
                    refused_there && if *a_tree { further() } else { at_the_record() }
                })
        };
        (writes_elements(op)
            && refused(reference)
            && refused(candidate)
            && unchanged
            && !parts.is_empty()
            && parts.iter().all(of_the_refusal)
            && (within || at_a_left_record()))
        .then_some(Family::RefusedBelowPlainDelete)
    }

    /// The subtrees that `op` writes elements into ([`written_subtrees`])
    /// and that only a record which a plain delete left names. `op` is a
    /// direct insert ([`Write::Insert`]), a batch ([`Op::Batch`]) or a
    /// batch with the flags callbacks ([`Op::FlagsBatch`]), which the
    /// runner applies in the block that `reference` and `candidate` are
    /// read in; a partial batch, a handover batch and every other
    /// operation have none, and so has one that puts a reference or
    /// lists any operation but plain deletes and puts that are made
    /// whatever the key holds ([`opens_its_own_paths_alone`]): what
    /// such an operation opens is not looked into here. In a case that
    /// has met an element which takes part in backward references, an
    /// operation that may touch one has none either
    /// ([`Known::may_touch_backward_references`]): from grove version 4
    /// on a delete or a put over such an element opens the subtree of
    /// the element at the other end. Asked before the operation is
    /// applied.
    ///
    /// A subtree is so named where `candidate` reads an element under
    /// every key of its path but the last, and under the last answers
    /// that there is none (a read that fails says nothing); the subtree
    /// above it is at or below a place of [`Family::BelowPlainDelete`];
    /// the node record under that last key is one the reference held
    /// below a tree right before the plain delete that removed it and
    /// that the case has not forgotten since ([`Known::left_records`],
    /// [`Known::forgets`]); `reference` holds a node record under the
    /// key now, and `candidate` holds none; and no operation of the
    /// batch puts an element under that key ([`places_put_at`]): a batch
    /// that puts the tree brings its own, and a refusal of it is no
    /// evidence of a kept record. GroveDB reads an element by its key under the
    /// prefix of its subtree, so RocksDB finds such a record though no
    /// element of the tree made again leads to it.
    pub fn named_by_a_kept_record_alone<'db, A: StreamEngine, B: StreamEngine>(
        &self,
        reference: (&'db Db<A>, &Tx<'db, A>),
        candidate: (&'db Db<B>, &Tx<'db, B>),
        op: &Op,
        grove_version: &GroveVersion,
    ) -> Vec<Path> {
        let in_the_block = matches!(
            op,
            Op::Write(Write::Insert { .. }) | Op::Batch(_) | Op::FlagsBatch(_)
        );
        let a_reference = |element: &Element| element.is_reference();
        let direct_reference =
            matches!(op, Op::Write(Write::Insert { element, .. }) if a_reference(element));
        if self.left_records.is_empty()
            || (self.backward_references
                && Self::may_touch_backward_references(reference, op, grove_version))
            || !in_the_block
            || direct_reference
            || !opens_its_own_paths_alone(op)
        {
            return Vec::new();
        }
        let put_at = places_put_at(op);
        let mut subtrees = written_subtrees(op, true);
        subtrees.sort();
        subtrees.dedup();
        let (db, transaction) = candidate;
        // Whether the candidate reads an element under the key: none
        // where the read fails.
        let reads = |above: &[Vec<u8>], key: &[u8]| {
            let segments: Vec<&[u8]> = above.iter().map(Vec::as_slice).collect();
            let above = segments.as_slice().into();
            let read = db.get_raw_optional(above, key, Some(transaction), grove_version);
            read.value.ok().map(|element| element.is_some())
        };
        subtrees.retain(|subtree| {
            let Some((key, above)) = subtree.split_last() else {
                return false;
            };
            let record = (above.to_vec(), key.clone());
            if !self.left_records.contains(&record) || put_at.contains(subtree) {
                return false;
            }
            let leads_there = (1..subtree.len()).all(|depth| {
                let (key, above) = subtree[..depth].split_last().expect("a key");
                reads(above, key) == Some(true)
            });
            leads_there
                && reads(above, key) == Some(false)
                && self
                    .plain_deletes
                    .iter()
                    .any(|tree| above.starts_with(tree))
                && a_node_is_under(reference.0, reference.1, above, key) == Ok(true)
                && a_node_is_under(db, transaction, above, key) == Ok(false)
        });
        subtrees
    }

    /// Whether `op` may touch an element that takes part in backward
    /// references, as the grove of `reference` stands in its block
    /// before the operation: it carries such an element, or under a key
    /// that it names (a direct insert its own, a batch those its
    /// operations name, [`keyed`]) `reference` reads one, or a tree
    /// that keeps a Merk and holds elements, or cannot read what is
    /// there.
    ///
    /// A batch that lists plain deletes and nothing else is held to
    /// what GroveDB's look finds, and not to whether the tree holds
    /// elements: under a key that it names, a tree that keeps a Merk
    /// counts only where the walk of that look from the tree
    /// ([`none_takes_part_below`], up to [`MOST_LISTED_BELOW`] records)
    /// meets an element that takes part, fails, is cut short, or meets
    /// a record it cannot read. Such a batch puts nothing, so it plans
    /// the upkeep only for an element that takes part under a key it
    /// names, and where it removes a tree in which none does, it has
    /// looked and opened nothing for one.
    ///
    /// GroveDB plans the upkeep of backward references for a
    /// batch, and for a direct insert, only where an element it puts,
    /// or one it finds under the key of an operation, takes part in
    /// them (`grovedb/src/batch/backward_references.rs`,
    /// `needs_reference_planning`;
    /// `grovedb/src/operations/insert/insert_on_transaction/v1.rs`,
    /// `needs_maintenance`), and it looks through a tree with elements
    /// that an operation removes or replaces for elements that take
    /// part in them (`backward_reference_participants`). Without either
    /// such an operation opens no subtree for them, so an element of
    /// that kind elsewhere in the grove does not change what it opens.
    /// GroveDB reads the element under a key by the prefix of its
    /// subtree, as `reference` does here, so a record that RocksDB kept
    /// there counts.
    fn may_touch_backward_references<'db, A: StreamEngine>(
        reference: (&'db Db<A>, &Tx<'db, A>),
        op: &Op,
        grove_version: &GroveVersion,
    ) -> bool {
        let takes_part = |element: &&Element| element.supports_backward_references();
        if op.elements().iter().any(takes_part) {
            return true;
        }
        let mut places = Vec::new();
        if let Op::Write(Write::Insert { path, key, .. }) = op {
            places.push(joined(path, key));
        }
        places.extend(op.batch_ops().flat_map(keyed));
        let deletes_alone = matches!(op, Op::Batch(_) | Op::FlagsBatch(_))
            && (op.batch_ops()).all(|batch_op| matches!(batch_op, BatchOp::Delete { .. }));
        let (db, transaction) = reference;
        places.iter().any(|place| {
            let Some((key, above)) = place.split_last() else {
                return true;
            };
            let segments: Vec<&[u8]> = above.iter().map(Vec::as_slice).collect();
            let read = db.get_raw_optional(
                segments.as_slice().into(),
                key,
                Some(transaction),
                grove_version,
            );
            match read.value {
                Ok(Some(element)) if element.supports_backward_references() => true,
                Ok(Some(element))
                    if element.is_any_tree() && !element.uses_non_merk_data_storage() =>
                {
                    match deletes_alone {
                        true => {
                            let most = MOST_LISTED_BELOW;
                            !none_takes_part_below(db, transaction, place, most, grove_version)
                        }
                        false => holds_elements(db, transaction, place, grove_version),
                    }
                }
                Ok(_) => false,
                Err(_) => true,
            }
        })
    }

    /// The family of a differing answer to `op`, a write of elements, of
    /// whose subtrees `named` are named by a record that a plain delete
    /// left and by nothing else ([`Known::named_by_a_kept_record_alone`]),
    /// which the engines answered with `reference` and `candidate`, the
    /// candidate with the remarks `said`:
    /// [`Family::TakenBelowPlainDelete`] where the reference took the
    /// write, the candidate's answer is the error `InvalidPath`, and the
    /// refusal is about such a subtree. For a direct insert that is the
    /// one subtree it writes into. For a batch, which may write into
    /// other subtrees too, the candidate must say so, in GroveDB's words
    /// for a batch at a path whose element it cannot read, with the path
    /// and the key of such a subtree ([`refuses_for_no_element_above`]),
    /// where no other path that the batch opens prints so
    /// ([`says_no_element_above_alone`]): a refusal in other words, or
    /// one that may be for another path, is of no family here. None
    /// otherwise.
    pub fn family_of_taken_write(
        op: &Op,
        named: &[Path],
        reference: &Outcome,
        candidate: &Outcome,
        said: &[String],
    ) -> Option<Family> {
        let taken = matches!(reference, Outcome::Returned(_));
        let refused = matches!(candidate, Outcome::Failed(error) if error == "InvalidPath");
        let about_one = match op {
            Op::Write(Write::Insert { path, .. }) => named.contains(path),
            Op::Batch(_) | Op::FlagsBatch(_) => named
                .iter()
                .any(|subtree| says_no_element_above_alone(op, said, subtree)),
            _ => false,
        };
        (taken && refused && about_one).then_some(Family::TakenBelowPlainDelete)
    }

    /// Whether `op` is a delete by `GroveDb::delete` at the root path, on
    /// a grove version up to the third, of a tree in which `transaction`
    /// reads an element in `db`: asked before the operation is applied,
    /// and handed to [`Known::took`] once both engines took it. Such a
    /// delete leaves the root-key record of the root Merk behind where
    /// it changes that Merk's root, which is not asked here.
    pub fn trees_under_a_root_delete<'db, E: StreamEngine>(
        db: &'db Db<E>,
        transaction: &Tx<'db, E>,
        op: &Op,
        grove_version: &GroveVersion,
    ) -> bool {
        if grove_version.protocol_version > LAST_VERSION_THAT_LEAVES_THE_OLD_ROWS {
            return false;
        }
        let Op::Write(Write::Delete { path, key } | Write::SectionalDelete { path, key }) = op
        else {
            return false;
        };
        path.is_empty() && holds_elements(db, transaction, &joined(path, key), grove_version)
    }

    /// The family of a differing answer to `op` which the reference gave
    /// as `reference` and the candidate as `candidate`, with the
    /// messages `said`: [`Family::RootKeyLeftBehind`] where the case has
    /// a delete at the root path of a tree that held elements
    /// ([`Known::trees_under_a_root_delete`]) which both engines took,
    /// with no write since that both took and that changed the root
    /// hash ([`Known::wrote`]), `op` is a
    /// write of elements, the reference took it, the candidate's answer
    /// is the error `NotSupported`, and one of its messages is, whole,
    /// the refusal of a write of a node of the root Merk whose root-key
    /// record does not name its root. None otherwise.
    pub fn family_of_root_key_refusal(
        &self,
        op: &Op,
        reference: &Outcome,
        candidate: &Outcome,
        said: &[String],
    ) -> Option<Family> {
        let taken = matches!(reference, Outcome::Returned(_));
        let refused = matches!(candidate, Outcome::Failed(error) if error == "NotSupported");
        let in_those_words = || {
            said.iter()
                .any(|remark| refuses_for_the_root_key_left_behind(remark))
        };
        (self.root_delete && writes_elements(op) && taken && refused && in_those_words())
            .then_some(Family::RootKeyLeftBehind)
    }

    /// The places at which `op` puts an indexed tree where `transaction`
    /// reads an indexed tree in `db`, filled or not: asked before the
    /// operation is applied. On a grove version after the third, which
    /// removes the records of the old tree, there is none.
    pub fn indexed_under<'db, E: StreamEngine>(
        db: &'db Db<E>,
        transaction: &Tx<'db, E>,
        op: &Op,
        grove_version: &GroveVersion,
    ) -> Vec<Path> {
        if grove_version.protocol_version > LAST_VERSION_THAT_LEAVES_THE_OLD_ROWS {
            return Vec::new();
        }
        let holds_an_indexed_tree = |place: &Path| {
            let Some((key, above)) = place.split_last() else {
                return false;
            };
            let above: Vec<&[u8]> = above.iter().map(Vec::as_slice).collect();
            let element = db
                .get_raw(
                    above.as_slice().into(),
                    key,
                    Some(transaction),
                    grove_version,
                )
                .value;
            element.is_ok_and(|element| element.is_indexed_tree())
        };
        let indexed = put_elements(op)
            .into_iter()
            .filter(|(_, element)| element.is_indexed_tree());
        let mut places: Vec<Path> = indexed.map(|(place, _)| place).collect();
        places.retain(holds_an_indexed_tree);
        places
    }

    /// The places at which a batch `op` lists an insert that its caller
    /// knows not to replace (`InsertOnly`) of an indexed tree where
    /// `transaction` reads in `db` an indexed tree a secondary of which
    /// holds a row, and the batch names no key in that tree or below it,
    /// so that it removes no row of it (D-358): asked before the
    /// operation is applied. The candidate's refusal names a key by its
    /// bytes and no path, so a place counts only where no other operation
    /// of the batch names a key of those bytes, in whatever tree. On a
    /// grove version up to the third, where [`Known::indexed_under`] has
    /// every such put, there is none.
    pub fn indexed_under_an_insert_only<'db, E: StreamEngine>(
        db: &'db Db<E>,
        transaction: &Tx<'db, E>,
        op: &Op,
        grove_version: &GroveVersion,
    ) -> Vec<Path> {
        if grove_version.protocol_version <= LAST_VERSION_THAT_LEAVES_THE_OLD_ROWS {
            return Vec::new();
        }
        let holds_an_indexed_tree = |place: &Path| {
            let Some((key, above)) = place.split_last() else {
                return false;
            };
            let above: Vec<&[u8]> = above.iter().map(Vec::as_slice).collect();
            let element = db
                .get_raw(
                    above.as_slice().into(),
                    key,
                    Some(transaction),
                    grove_version,
                )
                .value;
            element.is_ok_and(|element| element.is_indexed_tree())
        };
        let mut places = Vec::new();
        for batch_op in counted(op, true) {
            if let BatchOp::InsertOnly { path, key, element } = batch_op
                && element.is_indexed_tree()
            {
                places.push(joined(path, key));
            }
        }
        let named_by_its_key_once = |place: &Path| {
            let named = op.batch_ops().flat_map(keyed);
            named.filter(|named| named.last() == place.last()).count() == 1
        };
        let untouched_below = |place: &Path| {
            let mut named = op.batch_ops().flat_map(keyed);
            !named.any(|named| named.len() > place.len() && named.starts_with(place))
        };
        let holds_a_row = |place: &Path| {
            let read = a_secondary_holds_a_row(db, transaction, place);
            read.is_ok_and(|holds| holds)
        };
        places.retain(|place| {
            named_by_its_key_once(place)
                && untouched_below(place)
                && holds_an_indexed_tree(place)
                && holds_a_row(place)
        });
        places
    }

    /// The reference took a batch that lists an insert known not to
    /// replace of an indexed tree over the indexed trees at `over`
    /// ([`Known::indexed_under_an_insert_only`]).
    pub fn came_to_insert_only_over_indexed(&mut self, over: &[Path]) {
        if !over.is_empty() {
            self.counts.histories[Family::InsertOnlyOverIndexed.index()] = 1;
        }
    }

    /// The family of a differing answer to a batch that lists an insert
    /// known not to replace of an indexed tree over the indexed trees at
    /// `over` ([`Known::indexed_under_an_insert_only`]), which the
    /// reference answered with `reference` and the candidate with
    /// `candidate` and the messages `said`:
    /// [`Family::InsertOnlyOverIndexed`] where the reference took the
    /// batch, the candidate's answer is the error `NotSupported`, and one
    /// of its messages is, word for word, the candidate's refusal of an
    /// empty indexed tree over an indexed tree whose rows the batch does
    /// not remove ([`refusal_of_rows_left`]) for the key of one of the
    /// trees. None otherwise.
    pub fn family_of_insert_only_refusal(
        over: &[Path],
        reference: &Outcome,
        candidate: &Outcome,
        said: &[String],
    ) -> Option<Family> {
        let taken = matches!(reference, Outcome::Returned(_));
        let refused = matches!(candidate, Outcome::Failed(error) if error == "NotSupported");
        let for_a_tree = |tree: &Path| {
            let words = tree.last().map(|key| refusal_of_rows_left(key));
            words.is_some_and(|words| said.contains(&words))
        };
        (taken && refused && over.iter().any(for_a_tree)).then_some(Family::InsertOnlyOverIndexed)
    }

    /// The reference took an operation that puts an indexed tree over the
    /// indexed trees at `over` ([`Known::indexed_under`]).
    pub fn came_to_indexed_over_indexed(&mut self, over: &[Path]) {
        if !over.is_empty() {
            self.counts.histories[Family::IndexedOverIndexed.index()] = 1;
        }
    }

    /// The family of a differing answer to an operation that puts an
    /// indexed tree over the indexed trees at `over`
    /// ([`Known::indexed_under`]), which the reference answered with
    /// `reference` and the candidate with `candidate`:
    /// [`Family::IndexedOverIndexed`] where there is such a tree, the
    /// reference took the operation and the candidate's answer is the
    /// error `NotSupported`, and none otherwise.
    pub fn family_of_refusal(
        over: &[Path],
        reference: &Outcome,
        candidate: &Outcome,
    ) -> Option<Family> {
        let taken = matches!(reference, Outcome::Returned(_));
        let refused = matches!(candidate, Outcome::Failed(error) if error == "NotSupported");
        (taken && refused && !over.is_empty()).then_some(Family::IndexedOverIndexed)
    }

    /// Both engines took a clear of `tree`, a tree that keeps flat
    /// records, while a child tree of it held an element on the
    /// reference: what is below the tree is a place of
    /// [`Family::BelowAClear`] from here on. The tree's own subtree is
    /// none.
    pub fn cleared(&mut self, tree: Option<Path>) {
        if let Some(tree) = tree {
            self.counts.histories[Family::BelowAClear.index()] = 1;
            self.cleared.push(tree);
        }
    }

    /// Both engines took `op` and answered it alike: its flat drops, the
    /// trees it put an element over ([`Known::trees_under`]) and the
    /// trees `plain_deletes` that it removed by a plain delete and left
    /// a record of ([`Known::left_a_record`]) are places of their
    /// families from here on, and with `root_delete` the case has a
    /// delete at the root path of a tree that held elements
    /// ([`Known::trees_under_a_root_delete`]).
    pub fn took(&mut self, op: &Op, over: Vec<Path>, plain_deletes: Vec<Path>, root_delete: bool) {
        if !over.is_empty() {
            self.counts.histories[Family::WrittenOver.index()] = 1;
        }
        self.over.extend(over);
        if !plain_deletes.is_empty() {
            self.counts.histories[Family::BelowPlainDelete.index()] = 1;
        }
        self.plain_deletes.extend(plain_deletes);
        if root_delete {
            self.counts.histories[Family::RootKeyLeftBehind.index()] = 1;
            self.root_delete = true;
        }
        let drops = flat_drops(op);
        if !drops.is_empty() {
            self.counts.histories[Family::BelowFlatDrop.index()] = 1;
            self.counts.histories[Family::DroppedTree.index()] = 1;
        }
        self.flat_drops.extend(drops);
    }

    /// The node records `db` holds at or below `trees` as `transaction`
    /// sees them: asked of the reference before an operation for the
    /// trees its plain deletes remove ([`Known::trees_under_a_plain_delete`]),
    /// and handed to [`Known::left_records`] once both engines took it.
    /// A tree with more than [`MOST_LISTED_BELOW`] records, or one that
    /// cannot be read, gives none.
    pub fn records_below<'db, E: StreamEngine>(
        db: &'db Db<E>,
        transaction: &Tx<'db, E>,
        trees: &[Path],
        grove_version: &GroveVersion,
    ) -> Vec<NodeKey> {
        let mut records = Vec::new();
        for tree in trees {
            let most = MOST_LISTED_BELOW;
            if let Ok(Some(below)) = node_keys_below(db, transaction, tree, most, grove_version) {
                records.extend(below);
            }
        }
        records
    }

    /// Both engines took an operation before which the reference held
    /// `records` below the trees its plain deletes removed
    /// ([`Known::records_below`]): those at or below a place of
    /// [`Family::BelowPlainDelete`] are records that a plain delete
    /// left. Called after [`Known::took`], which makes the places.
    pub fn left_records(&mut self, records: Vec<NodeKey>) {
        let places = &self.plain_deletes;
        let left = |(subtree, _): &NodeKey| places.iter().any(|tree| subtree.starts_with(tree));
        self.left_records.extend(records.into_iter().filter(left));
    }

    /// The block is gone with what it wrote, and the next begins on the
    /// committed state: the records are again those of the last commit
    /// that the reference took, and no savepoint and no undo scope of
    /// the block is left to return to.
    fn returns_to_the_last_commit(&mut self) {
        self.left_records = self.left_at_commit.clone();
        self.left_at_savepoints.clear();
        self.left_at_scopes.clear();
    }

    /// The case came to `op`, which the engines answered with `answer`:
    /// the reference took it or refused it, with (`root_changed`) or
    /// without another root hash than it had. A record that a plain
    /// delete left is no longer one where
    /// the operation can have put an element under its key, so that a
    /// record written since is never taken for one that was left.
    ///
    /// - A commit that the reference took keeps the records as they
    ///   are then, for a rollback.
    /// - A rollback of the block and an abandoned block, whatever they
    ///   are answered, return the case to the committed state: the
    ///   records are again those of the last commit that the reference
    ///   took, and none where it took none. What the block added, a
    ///   delete of the block left; what it forgot for a write of the
    ///   block, it wrote in a block that is gone.
    /// - An operation that commits by itself (a conversion in a
    ///   transaction of its own, [`Op::commits_by_itself`]) is no write
    ///   of the block: it writes into the committed state beside it.
    ///   A conversion writes the nodes of the tree it converts, which
    ///   Merk reaches by the links from the tree's root and not by the
    ///   records under its prefix, the element of that tree, and with
    ///   its new hash a node of every tree above
    ///   (`GroveDb::convert_to_big_sum_tree`); what it writes of the
    ///   secondaries of an indexed tree is no node record of the kind
    ///   the case keeps. Whatever it is answered, it forgets the
    ///   records of the tree it converts and of every tree on the way
    ///   from the root to that one, and no other: among the records,
    ///   among those of the last commit, and among those kept at each
    ///   savepoint and at each undo scope. The block's transaction is
    ///   left as it is, so its savepoints and its undo scopes stay.
    /// - A savepoint that the reference set keeps the records as they
    ///   are then. A rollback to a savepoint that the reference took
    ///   returns the case to the records kept at the newest savepoint,
    ///   and takes that savepoint off: GroveDB discards every write
    ///   since it and pops it, on both engines, so a delete or a write
    ///   made since is undone with what it added or forgot. One that it
    ///   took where the case knows of no savepoint forgets every record.
    ///   One that it refused, as GroveDB refuses one where no savepoint
    ///   is set, changes nothing in the block and forgets no record, but
    ///   every savepoint the case knows of. A rollback of the block, an
    ///   abandoned block, a commit and a refused commit end every
    ///   savepoint of the block; a later rollback of the block still
    ///   returns the records of the last commit.
    /// - A commit that both engines refused for the undo scopes of its
    ///   transaction, one still open or the transaction poisoned
    ///   ([`Answer::RefusedForItsUndo`]), returns the case to the
    ///   records of the last commit, as a rollback of the block does:
    ///   the engine refuses it before it writes, the transaction is
    ///   dropped with its writes, and the runner begins a new block on
    ///   the committed state.
    /// - Any other commit that the reference refused, also one that it
    ///   alone refused for its undo scopes, forgets every record, also
    ///   those of the last commit: the runner begins a new block on a
    ///   committed state of which the case knows nothing.
    /// - A drain writes beside the block, also into what a rollback
    ///   returns to: whatever it is answered, it forgets, among the
    ///   records and among those of the last commit, every record at or
    ///   below a path at which an operation of the case, whatever it
    ///   was answered, drops a tree flat. RocksDB's drain deletes the
    ///   range under the prefix of such a tree, with what it kept there.
    /// - A write that the reference refused and that left its root hash
    ///   as it was put no element that an element leads to, and forgets
    ///   nothing.
    /// - Any other direct insert forgets the record under the key it
    ///   names. A direct delete forgets the record under its key and
    ///   every record below that key. Any other direct write forgets
    ///   every record at or below the subtree it writes into.
    /// - An operation of a batch, also one that the caller of a partial
    ///   batch adds, forgets the record under the key it names; a move
    ///   forgets every record at or below either of its two keys, since
    ///   it puts a subtree with what it holds under the new one; and an
    ///   operation with no key forgets every record at or below its
    ///   path.
    ///
    /// Called before [`Known::left_records`].
    pub fn forgets(&mut self, op: &Op, answer: Answer, root_changed: bool) {
        let taken = answer == Answer::Taken;
        let at_or_below = |records: &mut BTreeSet<NodeKey>, path: &Path| {
            records.retain(|(subtree, key)| !joined(subtree, key).starts_with(path));
        };
        let takes_part = |element: &&Element| element.supports_backward_references();
        if op.elements().iter().any(takes_part) {
            self.backward_references = true;
        }
        if let Op::Write(Write::DropFlat { path, key }) = op {
            self.asked_to_drop_flat.push(joined(path, key));
        }
        for batch_op in op.batch_ops() {
            if let BatchOp::DropFlat { path, key, .. } = batch_op {
                self.asked_to_drop_flat.push(joined(path, key));
            }
        }
        if op.commits_by_itself() {
            let converted = match op {
                Op::Write(Write::ConvertToBigSumTree { path, key, .. }) => Some(joined(path, key)),
                _ => None,
            };
            let written = |(subtree, _): &NodeKey| {
                (converted.as_ref()).is_none_or(|tree| tree.starts_with(subtree))
            };
            self.left_records.retain(|record| !written(record));
            self.left_at_commit.retain(|record| !written(record));
            let at_marks = self.left_at_savepoints.iter_mut();
            for kept in at_marks.chain(&mut self.left_at_scopes) {
                kept.retain(|record| !written(record));
            }
            return;
        }
        match op {
            Op::Commit if taken => {
                self.left_at_commit = self.left_records.clone();
                self.left_at_savepoints.clear();
                self.left_at_scopes.clear();
            }
            // A commit that both engines refused for its undo scopes
            // ends its transaction as a rollback of the block does.
            Op::Commit if answer == Answer::RefusedForItsUndo => self.returns_to_the_last_commit(),
            Op::Commit => {
                self.left_records.clear();
                self.left_at_commit.clear();
                self.left_at_savepoints.clear();
                self.left_at_scopes.clear();
            }
            Op::Transaction(TransactionOp::Rollback | TransactionOp::Abandon) => {
                self.returns_to_the_last_commit();
            }
            Op::Transaction(TransactionOp::BeginUndoScope) if taken => {
                self.left_at_scopes.push(self.left_records.clone());
            }
            Op::Transaction(TransactionOp::FinishUndoScope) if taken => {
                self.left_at_scopes.pop();
            }
            Op::Transaction(TransactionOp::RollbackUndoScope) if taken => {
                match self.left_at_scopes.pop() {
                    Some(kept) => self.left_records = kept,
                    None => self.left_records.clear(),
                }
            }
            Op::Transaction(TransactionOp::SetSavepoint) if taken => {
                self.left_at_savepoints.push(self.left_records.clone());
            }
            Op::Transaction(TransactionOp::RollbackToSavepoint) if taken => {
                match self.left_at_savepoints.pop() {
                    Some(kept) => self.left_records = kept,
                    None => self.left_records.clear(),
                }
            }
            Op::Transaction(TransactionOp::RollbackToSavepoint) => self.left_at_savepoints.clear(),
            Op::FlushPendingDrops => {
                for tree in &self.asked_to_drop_flat {
                    at_or_below(&mut self.left_records, tree);
                    at_or_below(&mut self.left_at_commit, tree);
                    let at_marks = self.left_at_savepoints.iter_mut();
                    for kept in at_marks.chain(&mut self.left_at_scopes) {
                        at_or_below(kept, tree);
                    }
                }
            }
            _ => {}
        }
        let records = &mut self.left_records;
        let wrote = taken || root_changed;
        match op {
            Op::Read(_) | Op::FlushPendingDrops | Op::Commit => {}
            Op::Transaction(_) => {}
            _ if !wrote => {}
            Op::Write(Write::Insert { path, key, .. }) => {
                records.remove(&(path.clone(), key.clone()));
            }
            Op::Write(Write::Delete { path, key }) => at_or_below(records, &joined(path, key)),
            Op::Write(_) => {
                for path in written_subtrees(op, true) {
                    at_or_below(records, &path);
                }
            }
            Op::Batch(_)
            | Op::PartialBatch(_)
            | Op::FlagsBatch(_)
            | Op::FlagsPartialBatch(_)
            | Op::FlagsHandoverBatch(_) => {
                for batch_op in op.batch_ops() {
                    let keyed = keyed(batch_op);
                    if keyed.is_empty() {
                        at_or_below(records, batch_op.path());
                    }
                    let moved = matches!(batch_op, BatchOp::Move { .. });
                    for place in keyed {
                        match place.split_last() {
                            Some(_) if moved => at_or_below(records, &place),
                            Some((key, above)) => {
                                records.remove(&(above.to_vec(), key.clone()));
                            }
                            None => {}
                        }
                    }
                }
            }
        }
    }

    /// The tree under the key of a dedicated insert into an indexed
    /// tree: where `op` is such an insert (`Write::IndexedInsert`) and
    /// each engine's block reads, under the key it names, a tree that
    /// holds elements. Asked before the operation is applied. None for
    /// any other operation, and where either engine reads there no
    /// tree, an empty one, or cannot read.
    pub fn tree_under_a_dedicated_insert<'db, A: StreamEngine, B: StreamEngine>(
        reference: (&'db Db<A>, &Tx<'db, A>),
        candidate: (&'db Db<B>, &Tx<'db, B>),
        op: &Op,
        grove_version: &GroveVersion,
    ) -> Option<Path> {
        let Op::Write(Write::IndexedInsert { path, key, .. }) = op else {
            return None;
        };
        let child = joined(path, key);
        let held = holds_elements(reference.0, reference.1, &child, grove_version)
            && holds_elements(candidate.0, candidate.1, &child, grove_version);
        held.then_some(child)
    }

    /// Whether a dedicated insert over the tree `child`
    /// ([`Known::tree_under_a_dedicated_insert`]), which both engines
    /// refused with the same answer, left the stated difference of such
    /// an insert (GROVE-04-F3): asked after the operation, of each
    /// engine's block. The reference reads the tree as empty, since it
    /// keeps in the caller's transaction the removal that the insert
    /// made before its put was refused, and the candidate reads it as
    /// holding elements, as before the call. With any other pair of
    /// reads, also one that fails, it did not.
    ///
    /// The case ends at such an insert, counted
    /// ([`Family::SweptByARefusedInsert`]).
    pub fn swept_by_a_refused_insert<'db, A: StreamEngine, B: StreamEngine>(
        reference: (&'db Db<A>, &Tx<'db, A>),
        candidate: (&'db Db<B>, &Tx<'db, B>),
        child: &Path,
        grove_version: &GroveVersion,
    ) -> bool {
        let swept = reads_empty(reference.0, reference.1, child, grove_version);
        let kept = reads_empty(candidate.0, candidate.1, child, grove_version);
        swept == Some(true) && kept == Some(false)
    }

    /// The case came to a dedicated insert that was refused after its
    /// removal ([`Known::swept_by_a_refused_insert`]).
    pub fn came_to_a_refused_insert(&mut self) {
        self.counts.histories[Family::SweptByARefusedInsert.index()] = 1;
    }

    /// Whether the case has dropped a tree flat.
    pub fn dropped_flat(&self) -> bool {
        !self.flat_drops.is_empty()
    }

    /// Told the paths that the pending records of flat drops name now:
    /// those of them that the case dropped flat are the places of
    /// [`Family::DroppedTree`], until this is told again.
    pub fn pending(&mut self, paths: Vec<Path>) {
        self.pending = paths;
        self.pending.retain(|path| self.flat_drops.contains(path));
    }

    /// The paths [`Known::pending`] was last told and kept.
    pub fn pending_paths(&self) -> &[Path] {
        &self.pending
    }

    /// Those of `paths` at which `transaction` reads a tree in `db`.
    pub fn trees_at<'db, E: StreamEngine>(
        db: &'db Db<E>,
        transaction: &Tx<'db, E>,
        paths: &[Path],
        grove_version: &GroveVersion,
    ) -> Vec<Path> {
        let holds_a_tree = |place: &&Path| {
            let Some((key, above)) = place.split_last() else {
                return false;
            };
            let above: Vec<&[u8]> = above.iter().map(Vec::as_slice).collect();
            let element = db
                .get_raw(
                    above.as_slice().into(),
                    key,
                    Some(transaction),
                    grove_version,
                )
                .value;
            element.is_ok_and(|element| element.is_any_tree())
        };
        paths.iter().filter(holds_a_tree).cloned().collect()
    }

    /// Told the paths at which the reference reads a tree now
    /// ([`Known::trees_at`]): those of them that are places of
    /// [`Family::DroppedTree`] are trees made again before the drain of
    /// their drop, until this is told again.
    pub fn made_again(&mut self, paths: Vec<Path>) {
        self.remade = paths;
        self.remade.retain(|path| self.pending.contains(path));
    }

    /// The trees made again at a dropped path whose record is pending
    /// ([`Known::made_again`]) that a proof of `op` binds: those under a
    /// key that the items of the query select, or those of a subquery it
    /// comes to ([`reads`]), where `op` is a raw query of committed state.
    /// None for any other operation.
    pub fn trees_a_proof_binds(&self, op: &Op) -> Vec<Path> {
        let Op::Read(Read::Query(query)) = op else {
            return Vec::new();
        };
        if !query.raw {
            return Vec::new();
        }
        let query = query.to_path_query();
        let bound = |tree: &&Path| {
            let below = tree.strip_prefix(query.path.as_slice());
            below.is_some_and(|below| reads(&query.query.query, below, true).is_some())
        };
        self.remade.iter().filter(bound).cloned().collect()
    }

    /// Whether `op`, which the reference answered with `reference` and
    /// the candidate with `candidate`, is a step of
    /// [`Family::DroppedTreeProof`] (the owner's ruling D-348):
    ///
    /// - the operation is a raw query of committed state, and a proof of
    ///   it binds a tree made again at a dropped path whose record is
    ///   pending ([`Known::trees_a_proof_binds`]);
    /// - the reference's cost, its outcome with every row, and its root
    ///   hash are the candidate's: the two differ in the proof or its
    ///   cost alone, if they differ;
    /// - the candidate returned rows, and its proof verifies to the root
    ///   hash of its committed state and gives those rows, path, key and
    ///   bytes.
    ///
    /// The first and the last are [`Known::proof_holds`].
    pub fn through_a_proof(
        &self,
        op: &Op,
        reference: &Step,
        candidate: &Step,
        grove_version: &GroveVersion,
    ) -> bool {
        let proof_alone = reference.cost == candidate.cost
            && reference.outcome == candidate.outcome
            && reference.root_hash == candidate.root_hash;
        proof_alone && self.proof_holds(op, candidate, grove_version)
    }

    /// What a step of a dropped tree through a proof needs of the
    /// operation and of the candidate alone: the operation is a raw query
    /// of committed state and a proof of it binds a tree made again at a
    /// dropped path whose record is pending
    /// ([`Known::trees_a_proof_binds`]), and the candidate returned rows
    /// and its proof verifies to the root hash of its committed state and
    /// gives those rows, path, key and bytes.
    fn proof_holds(&self, op: &Op, candidate: &Step, grove_version: &GroveVersion) -> bool {
        let Op::Read(Read::Query(query)) = op else {
            return false;
        };
        if self.trees_a_proof_binds(op).is_empty() {
            return false;
        }
        let query = query.to_path_query();
        let Outcome::Returned(Value::Rows(returned)) = &candidate.outcome else {
            return false;
        };
        let Some(Proof {
            proved: Proved::Bytes(proof, Verification::Verified),
            ..
        }) = &candidate.proof
        else {
            return false;
        };
        let Ok((_, proved)) = GroveDb::verify_query_raw(proof, &query, grove_version) else {
            return false;
        };
        let mut rows = returned.iter().zip(&proved);
        returned.len() == proved.len()
            && rows.all(|(row, proved)| {
                row.path == proved.path && row.key == proved.key && row.element == proved.value
            })
    }

    /// The family the subtree at `path` is of.
    pub fn family(&self, path: &[Vec<u8>]) -> Option<Family> {
        if self.over.iter().any(|over| path.starts_with(over)) {
            return Some(Family::WrittenOver);
        }
        if self.pending.iter().any(|dropped| dropped == path) {
            return Some(Family::DroppedTree);
        }
        let below = |drop: &Path| path.len() > drop.len() && path.starts_with(drop);
        if self.flat_drops.iter().any(below) {
            return Some(Family::BelowFlatDrop);
        }
        if self.cleared.iter().any(below) {
            return Some(Family::BelowAClear);
        }
        let removed = |tree: &Path| path.starts_with(tree);
        (self.plain_deletes.iter())
            .any(removed)
            .then_some(Family::BelowPlainDelete)
    }

    /// The family of a subtree below that of `query` which the query
    /// reads ([`reads`]).
    fn family_below(&self, query: &grovedb::PathQuery) -> Option<Family> {
        let read = |place: &Path| {
            let below = place.strip_prefix(query.path.as_slice())?;
            reads(&query.query.query, below, false)
        };
        if self.over.iter().any(|over| read(over).is_some()) {
            return Some(Family::WrittenOver);
        }
        if self.pending.iter().any(|dropped| read(dropped).is_some()) {
            return Some(Family::DroppedTree);
        }
        // Below a dropped tree: the query reads the tree's own subtree
        // and goes on into one under it.
        if (self.flat_drops.iter()).any(|drop| read(drop) == Some(true)) {
            return Some(Family::BelowFlatDrop);
        }
        if (self.cleared.iter()).any(|tree| read(tree) == Some(true)) {
            return Some(Family::BelowAClear);
        }
        (self.plain_deletes.iter())
            .any(|tree| read(tree).is_some())
            .then_some(Family::BelowPlainDelete)
    }

    /// The family an answer to `op` that differs in `parts` is of, where
    /// `taken` says whether the reference took the operation. Only a read
    /// is of one: a read that returns neither a proof nor the root of an
    /// append-only tree as its result ([`returns_a_proof_or_a_root`]),
    /// where the engines differ in its result, its error or its cost and
    /// in no other part. It is of the family the read names
    /// ([`Known::family_named`]), and where that is
    /// [`Family::BelowPlainDelete`], only where the read takes the records
    /// of a subtree at or below a plain delete as they are
    /// ([`Known::reads_below_a_plain_delete`]). A write is of no family,
    /// whatever place it names and whatever part of its answer differs: a
    /// root hash, a proof, a cost, or a write that one engine takes and
    /// the other refuses.
    pub fn family_of_answer(&self, op: &Op, taken: bool, parts: &[Part]) -> Option<Family> {
        let (Op::Read(read)
        | Op::Transaction(TransactionOp::SnapshotRead(read) | TransactionOp::BlockRead(read))) = op
        else {
            return None;
        };
        let of_the_read = |part: &Part| matches!(part, Part::Result | Part::Error | Part::Cost);
        if !parts.iter().all(of_the_read) || returns_a_proof_or_a_root(read) {
            return None;
        }
        let family = self.family_named(op, taken)?;
        (family != Family::BelowPlainDelete || self.reads_below_a_plain_delete(read))
            .then_some(family)
    }

    /// Whether `read` takes the records of a subtree at or below a plain
    /// delete as they are, and returns neither a proof nor the root of
    /// an append-only tree as its result: a read of one key in such a
    /// subtree, of whether such a tree is empty, of an append-only tree
    /// there, or a query of such a subtree or of one above that reads
    /// one below its own ([`reads`]). A read of a key in the tree above
    /// the removed tree, also of the removed tree's own key, reads no
    /// such subtree.
    fn reads_below_a_plain_delete(&self, read: &Read) -> bool {
        let below = |path: &Path| self.plain_deletes.iter().any(|tree| path.starts_with(tree));
        match read {
            Read::Prove(_)
            | Read::Tree {
                read: TreeRead::MmrRootHash | TreeRead::DenseRootHash | TreeRead::CommitmentAnchor,
                ..
            }
            | Read::GetAux { .. }
            | Read::AuxByPrefix { .. }
            | Read::DumpSubtree { .. } => false,
            Read::Get { path, .. }
            | Read::HasRaw { path, .. }
            | Read::Fetch { path, .. }
            | Read::IsEmptyTree { path }
            | Read::Tree { path, .. } => below(path),
            Read::SumBudget { query, .. } => below(&query.path),
            Read::Query(_)
            | Read::PathQuery { .. }
            | Read::Rows { .. }
            | Read::KeysOptional { .. }
            | Read::ItemValues { .. }
            | Read::SumValues { .. }
            | Read::BigSum { .. }
            | Read::Many { .. } => queries(read).iter().any(|query| {
                let goes_into = |tree: &Path| {
                    let down = tree.strip_prefix(query.path.as_slice());
                    down.is_some_and(|down| reads(&query.query.query, down, false).is_some())
                };
                below(&query.path) || self.plain_deletes.iter().any(goes_into)
            }),
        }
    }

    /// The family of the first place `op` names that is of one
    /// ([`places`]), where `taken` says whether the reference took the
    /// operation, and else, for a query, that of a subtree below its own
    /// that it reads. A run names it with a step at which the engines
    /// differ, also where the answer is of no family
    /// ([`Divergence::family`](super::pair::Divergence::family)).
    pub fn family_named(&self, op: &Op, taken: bool) -> Option<Family> {
        let named = places(op, taken)
            .iter()
            .find_map(|place| self.family(place));
        let read = match op {
            Op::Read(read)
            | Op::Transaction(TransactionOp::SnapshotRead(read) | TransactionOp::BlockRead(read)) => {
                Some(read)
            }
            _ => None,
        };
        named.or_else(|| {
            let queries = read.map(queries).unwrap_or_default();
            queries.iter().find_map(|query| self.family_below(query))
        })
    }

    /// The records of `listed` that are of no family, and for each family
    /// those that are of it.
    fn split(&self, listed: &[Record]) -> (Vec<Record>, [Vec<Record>; FAMILIES]) {
        let mut plain = Vec::new();
        let mut of_family: [Vec<Record>; FAMILIES] = Default::default();
        for record in listed {
            // The data of a subtree, its aux and its meta records are the
            // subtree's. The record of a pending drop carries the path of
            // the tree it frees as a label and is kept in a namespace of
            // its own, and the root key is the root tree's: they are of
            // no family, whatever path they name.
            let of_a_subtree = matches!(
                record.keyspace,
                Keyspace::Nodes
                    | Keyspace::Flat
                    | Keyspace::FlatShown
                    | Keyspace::Aux
                    | Keyspace::Meta
            );
            match self.family(&record.path).filter(|_| of_a_subtree) {
                Some(family) => of_family[family.index()].push(record.clone()),
                None => plain.push(record.clone()),
            }
        }
        (plain, of_family)
    }

    /// The records two walks listed that are of no family, to compare, with
    /// the difference in the records of each family counted for the case
    /// with the seed `seed`.
    pub fn passed_over(
        &mut self,
        seed: u64,
        reference: &[Record],
        candidate: &[Record],
    ) -> (Vec<Record>, Vec<Record>) {
        let (reference, was) = self.split(reference);
        let (candidate, is) = self.split(candidate);
        for family in Family::ALL {
            let at = family.index();
            if was[at] != is[at] && !self.stored[at] {
                self.stored[at] = true;
                self.counts.stored[at] = 1;
                self.counts.stored_seed[at] = Some(seed);
            }
        }
        (reference, candidate)
    }

    /// The case with the seed `seed` has an answer of `family`, one at
    /// which no case ends ([`Family::ends_a_case`]), that the engines
    /// gave differently, which is passed over.
    pub fn passed_an_answer(&mut self, family: Family, seed: u64) {
        let at = family.index();
        if family != Family::BelowPlainDelete {
            self.counts.histories[at] = 1;
        }
        self.counts.answers[at] = 1;
        self.counts.answer_seed[at] = Some(seed);
        self.counts.passed[at] += 1;
    }

    /// Both engines took `op`, and with `root_changed` the root hash
    /// after it is another than before it. Where `op` is a write of
    /// elements, that ends what an earlier delete at the root path
    /// began: a write that changes the root hash writes a node of the
    /// root Merk, and LigninDB writes none while the root-key record
    /// does not name its root. Called before [`Known::took`], which
    /// begins it again where `op` is itself such a delete.
    pub fn wrote(&mut self, op: &Op, root_changed: bool) {
        if writes_elements(op) && root_changed {
            self.root_delete = false;
        }
    }

    /// The case with the seed `seed` ended at an answer of `family`.
    pub fn ended_at(&mut self, family: Family, seed: u64) {
        if matches!(
            family,
            Family::DroppedTreeProof
                | Family::TakenBelowPlainDelete
                | Family::MovedFlatHost
                | Family::LoadedBesideNodes
                | Family::AppendedOverKeptRecords
                | Family::ChildBesideAChildTree
        ) {
            self.counts.histories[family.index()] = 1;
        }
        self.counts.answers[family.index()] = 1;
        self.counts.answer_seed[family.index()] = Some(seed);
    }

    /// What the case met.
    pub fn counts(&self) -> Counts {
        self.counts
    }
}

/// A read of one subtree from right to left by a range with an
/// exclusive end, through the transaction of the block: what
/// [`Known::family_past_the_last_key`] judges. GroveDB makes such a read
/// by a seek to the end of the range and a step back, and the step comes
/// onto the last key of the subtree only where a record lies behind the
/// subtree in its column.
#[derive(Clone, Debug, PartialEq)]
pub struct ReadBack {
    /// The subtree whose records the read walks: the one at the path of
    /// the query, or for a band of an axis the secondary tree that the
    /// axis is stored in.
    pub place: Place,
    /// The same read from left to right: with no limit, or for a band
    /// with the greatest limit a band takes ([`ReadBack::whole_below`]).
    pub ascending: Read,
    /// A read from left to right of what the subtree holds at and past
    /// the end of the range, which is nothing where the end is past its
    /// last key.
    pub beyond: Read,
    /// The most rows the read returns.
    pub limit: Option<usize>,
    /// For a band, the limit of its read from left to right: an answer
    /// to that read with fewer rows is the whole band, and one with so
    /// many shows no whole band.
    pub whole_below: Option<usize>,
}

/// The tag that the secondary tree of an axis is stored under: the tag
/// of the axis, but for the big sum axis, whose rows GroveDB keeps under
/// the tag of the sum axis.
fn stored_under(axis: IndexAxis) -> u8 {
    match axis {
        IndexAxis::BigSum => IndexAxis::Sum.tag(),
        IndexAxis::Count | IndexAxis::Sum | IndexAxis::Avg => axis.tag(),
    }
}

/// `op` as a read of one subtree from right to left by a range with an
/// exclusive end ([`ReadBack`]), where it is one of the two that the
/// model can show the rows of:
///
/// - a query of one subtree, with one item that is a range with an
///   exclusive end and with no subquery, read from right to left;
/// - a bounded band of an axis read in descending order, by a path query
///   that is nothing but the band, with an upper bound that is no less
///   than the least value of the axis and below its greatest: GroveDB
///   reads such a band as a range that ends before the next value, and
///   a band up to the greatest value as a range with no end.
///
/// The read is one through the transaction of the block. A read
/// through a snapshot is none: what lies behind a subtree is shown as
/// the block sees it. The form alone is looked at: a read that GroveDB
/// refuses has it as well, and is of no family by its answer.
pub fn read_back(op: &Op) -> Option<ReadBack> {
    let (Op::Read(read) | Op::Transaction(TransactionOp::BlockRead(read))) = op else {
        return None;
    };
    match read {
        Read::Query(query) => {
            let [item] = query.items.as_slice() else {
                return None;
            };
            let (QueryItem::Range(_, end) | QueryItem::RangeTo(end)) = item else {
                return None;
            };
            if query.left_to_right || query.subquery_path.is_some() || query.subquery_all {
                return None;
            }
            let from_the_left = |items: Vec<QueryItem>, limit: Option<u16>| {
                Read::Query(Query {
                    items,
                    limit,
                    left_to_right: true,
                    ..query.clone()
                })
            };
            Some(ReadBack {
                place: Place {
                    path: query.path.clone(),
                    secondary: None,
                    data: Keyspace::Nodes,
                },
                ascending: from_the_left(query.items.clone(), None),
                beyond: from_the_left(vec![QueryItem::RangeFrom(end.clone())], Some(1)),
                limit: query.limit.map(usize::from),
                whole_below: None,
            })
        }
        Read::PathQuery { query, .. } => {
            let Some(ReadMode::Axis(band)) = query.query.query.read_mode.as_deref() else {
                return None;
            };
            let AxisTraversal::Bounded { lo, hi, limit } = band.traversal else {
                return None;
            };
            if !band.descending || **query != PathQuery::new_axis(query.path.clone(), band.clone())
            {
                return None;
            }
            // The values an axis is ranked by, as GroveDB clamps the
            // bounds of a band to them.
            let (least, greatest) = match band.axis {
                IndexAxis::Count => (0, i128::from(u64::MAX)),
                IndexAxis::Sum => (i128::from(i64::MIN), i128::from(i64::MAX)),
                IndexAxis::Avg | IndexAxis::BigSum => (i128::MIN, i128::MAX),
            };
            if hi < least || hi >= greatest {
                return None;
            }
            let from_the_left = |lo: i128, hi: i128, limit: u16| {
                let band = AxisQuery {
                    traversal: AxisTraversal::Bounded { lo, hi, limit },
                    descending: false,
                    ..band.clone()
                };
                Read::PathQuery {
                    query: Box::new(PathQuery::new_axis(query.path.clone(), band)),
                    proven: false,
                }
            };
            Some(ReadBack {
                place: Place {
                    path: query.path.clone(),
                    secondary: Some(stored_under(band.axis)),
                    data: Keyspace::Nodes,
                },
                ascending: from_the_left(lo, hi, u16::MAX),
                beyond: from_the_left(hi + 1, i128::MAX, 1),
                limit: Some(usize::from(limit)),
                whole_below: Some(usize::from(u16::MAX)),
            })
        }
        _ => None,
    }
}

/// What a run shows of a read from right to left ([`ReadBack`]) at its
/// step, as the transaction of the block sees each engine.
#[derive(Clone, Copy, Debug)]
pub struct Behind<'a> {
    /// How many of the left records of the model that lie behind the
    /// subtree ([`Known::left_behind`]) the reference holds.
    pub left: usize,
    /// Whether the records behind the subtree in the column of the
    /// reference are so many and no more, by the reference's own cursor
    /// ([`records_behind_are`](super::state::records_behind_are)): every
    /// record there is one of those left records.
    pub left_alone: bool,
    /// Whether the candidate has something behind the subtree: one of
    /// those left records, or a record that a walk from the root tree
    /// reaches; or whether a flat drop that waits to be flushed frees a
    /// prefix there on either engine, for which the candidate keeps a
    /// mark.
    pub beside: bool,
    /// Whether the blocks of the two engines have the same root hash.
    pub one_root: bool,
    /// The reference's step of the read from left to right.
    pub ascending: &'a Step,
    /// The reference's step of the read of what lies at and past the
    /// end of the range.
    pub beyond: &'a Step,
    /// The most rows the read returns.
    pub limit: Option<usize>,
    /// [`ReadBack::whole_below`].
    pub whole_below: Option<usize>,
}

/// `value` with its rows in reverse and no more than `limit` of them:
/// what the read that returned it from left to right, with no limit,
/// returns from right to left. The limit is applied after the reversal:
/// before it, it would keep the rows of the other end. Only for the rows
/// of a query and for a record with one list of rows or of items.
fn turned(value: &Value, limit: Option<usize>) -> Option<Value> {
    fn back<T: Clone>(rows: &[T], limit: Option<usize>) -> Vec<T> {
        let most = limit.unwrap_or(usize::MAX);
        rows.iter().rev().take(most).cloned().collect()
    }
    match value {
        Value::Rows(rows) => Some(Value::Rows(back(rows, limit))),
        Value::Record(kind, fields) => {
            rows_in(value)?;
            let fields = fields.iter().map(|(name, field)| {
                let field = match field {
                    Field::Rows(rows) => Field::Rows(back(rows, limit)),
                    Field::List(items) => Field::List(back(items, limit)),
                    other => other.clone(),
                };
                (*name, field)
            });
            Some(Value::Record(kind, fields.collect()))
        }
        Value::Nothing | Value::Element(_) => None,
    }
}

/// How many rows `value` lists: the rows of a query, or those of the one
/// list of rows or of items in a record. None for a value of another
/// shape.
fn rows_in(value: &Value) -> Option<usize> {
    match value {
        Value::Rows(rows) => Some(rows.len()),
        Value::Record(_, fields) => {
            let mut lists = fields.iter().filter_map(|(_, field)| match field {
                Field::Rows(rows) => Some(rows.len()),
                Field::List(items) => Some(items.len()),
                _ => None,
            });
            let rows = lists.next()?;
            lists.next().is_none().then_some(rows)
        }
        Value::Nothing | Value::Element(_) => None,
    }
}

/// GroveDB's words for a batch that modifies a tree which one of its
/// operations deletes (`grovedb/src/batch/batch_structure.rs`). A batch
/// is refused so while it applies.
const MODIFIES_A_TREE_IT_DELETES: &str = "modification of tree when it will be deleted";

/// What a cursor is charged for its key where it stands on no record of
/// its subtree: the longest stored key, 32 bytes of prefix and 256 of
/// key (`grovedb_costs::cost_model`).
const NO_RECORD_BYTES: u64 = 32 + 256;

/// Whether `cost` is no more than `most` in the seeks, the bytes loaded
/// and the hash calls.
fn charged_no_more(cost: &OperationCost, most: &OperationCost) -> bool {
    cost.seek_count <= most.seek_count
        && cost.storage_loaded_bytes <= most.storage_loaded_bytes
        && cost.hash_node_calls <= most.hash_node_calls
}

impl Known {
    /// The left records of the model that lie behind `place` in a
    /// column: the node records, at and below a tree that a batch's
    /// plain delete removed, of a subtree whose prefix is the greater.
    pub fn left_behind(&self, place: &Place) -> Vec<&NodeKey> {
        let behind = |record: &&NodeKey| comes_behind(&record.0, place);
        self.left_records.iter().filter(behind).collect()
    }

    /// Whether the engines differ at a read as they do where the
    /// candidate loses every row of it: in the result, and the cost, and
    /// in no other part; both returned a value, the reference's with a
    /// row and the candidate's the same with none; the candidate was
    /// charged no more seeks, bytes loaded and hash calls than the
    /// reference; and in the bytes added, replaced and removed, which a
    /// read has none of, the two costs are the same.
    pub fn loses_every_row(parts: &[Part], reference: &Step, candidate: &Step) -> bool {
        let of_the_read = |part: &Part| matches!(part, Part::Result | Part::Cost);
        let (Outcome::Returned(was), Outcome::Returned(is)) =
            (&reference.outcome, &candidate.outcome)
        else {
            return false;
        };
        let (more, less) = (&reference.cost, &candidate.cost);
        parts.contains(&Part::Result)
            && parts.iter().all(of_the_read)
            && rows_in(was).is_some_and(|rows| rows > 0)
            && turned(was, Some(0)).as_ref() == Some(is)
            && charged_no_more(less, more)
            && less.storage_cost == more.storage_cost
            && less.sinsemilla_hash_calls == more.sinsemilla_hash_calls
    }

    /// Whether the engines differ at a read as they do where the step
    /// back from past the last key comes onto a key that is none of the
    /// read's on the reference, and onto no record on the candidate: in
    /// the cost and in no other part; both returned the same value,
    /// with no row; and the costs differ in the bytes loaded alone, the
    /// candidate's the larger by no more than a cursor is charged for
    /// its key where it stands on no record ([`NO_RECORD_BYTES`]),
    /// which the candidate was charged in the place of the key that
    /// the reference read. A read with no row for which the reference
    /// was charged the more is none.
    pub fn stands_on_no_record(parts: &[Part], reference: &Step, candidate: &Step) -> bool {
        let (Outcome::Returned(was), Outcome::Returned(is)) =
            (&reference.outcome, &candidate.outcome)
        else {
            return false;
        };
        let (less, more) = (&reference.cost, &candidate.cost);
        let loaded_alone = OperationCost {
            storage_loaded_bytes: more.storage_loaded_bytes,
            ..less.clone()
        } == *more;
        let above = (more.storage_loaded_bytes).checked_sub(less.storage_loaded_bytes);
        parts == [Part::Cost]
            && was == is
            && rows_in(was) == Some(0)
            && loaded_alone
            && above.is_some_and(|bytes| 0 < bytes && bytes <= NO_RECORD_BYTES)
    }

    /// The family of an answer to a read of one subtree from right to
    /// left ([`ReadBack`]) that differs in `parts`: that of a read past
    /// the last key, only where the case shows the cause, never by the
    /// kind of read alone.
    ///
    /// - The engines differ as where the candidate loses every row
    ///   ([`Known::loses_every_row`]): no error is among the parts, no
    ///   root hash and no proof, and the blocks of the two engines have
    ///   the same root hash. Or they differ as where the range holds no
    ///   row, the reference steps back onto a key before the range and
    ///   the candidate stands on no record
    ///   ([`Known::stands_on_no_record`]): in the bytes loaded alone.
    /// - The end of the range is past the last key of the subtree: the
    ///   reference holds nothing at and past it.
    /// - A batch's plain delete of a tree that held something came
    ///   before the read, and what it left is all that lies behind the
    ///   subtree: the reference holds left records of the model there,
    ///   and its cursor counts so many records behind the subtree in
    ///   the column and no more.
    /// - The candidate has nothing there: none of those records, no
    ///   record that a walk reaches, and no mark of a flat drop.
    /// - The reference's rows are the rows of the range: those the same
    ///   read returns from left to right, whole, in reverse, and then
    ///   no more than the limit of the read.
    /// - The candidate was charged no less than the reference for the
    ///   read of what lies at and past the end of the range, which
    ///   opens the same subtree, seeks to the same key and finds
    ///   nothing.
    ///
    /// What the candidate holds behind the subtree with no element
    /// leading to it, other than those left records, is not looked for:
    /// a walk does not reach it, and the candidate's cursor is what is
    /// judged.
    pub fn family_past_the_last_key(
        &self,
        parts: &[Part],
        reference: &Step,
        candidate: &Step,
        shown: &Behind<'_>,
    ) -> Option<Family> {
        if !Self::loses_every_row(parts, reference, candidate)
            && !Self::stands_on_no_record(parts, reference, candidate)
        {
            return None;
        }
        let Outcome::Returned(was) = &reference.outcome else {
            return None;
        };
        let (Outcome::Returned(from_the_left), Outcome::Returned(beyond)) =
            (&shown.ascending.outcome, &shown.beyond.outcome)
        else {
            return None;
        };
        let past_the_last_key = rows_in(beyond) == Some(0);
        let nothing_but_left = shown.left > 0 && shown.left_alone && !shown.beside;
        let whole = rows_in(from_the_left)
            .is_some_and(|rows| shown.whole_below.is_none_or(|most| rows < most));
        let the_rows_of_the_range =
            whole && turned(from_the_left, shown.limit).as_ref() == Some(was);
        let charged_for_the_seek = charged_no_more(&shown.beyond.cost, &candidate.cost);
        (past_the_last_key
            && nothing_but_left
            && shown.one_root
            && the_rows_of_the_range
            && charged_for_the_seek)
            .then_some(Family::PastTheLastKey)
    }
}

#[cfg(test)]
mod tests {
    use grovedb::{GroveDb, RocksDbEngine};
    use grovedb_version::version::GROVE_VERSIONS;

    use super::*;
    use crate::{
        diff::pair::testing::scratch,
        golden::{run::Runner, step::Row},
        workload::{IndexedTree, PartialBatch, Transactions},
    };

    impl Known {
        /// The family of the places that an operation the reference took
        /// names.
        fn family_of_taken(&self, op: &Op) -> Option<Family> {
            self.family_named(op, true)
        }
    }

    /// An answer is of the family of an indexed tree over an indexed tree
    /// where the operation puts an indexed tree, unconditionally, at a
    /// key at which the reference reads an indexed tree, on a grove
    /// version up to the third, the reference took the operation and the
    /// candidate's answer is `NotSupported`. Without any one of these it
    /// is of no family: at a
    /// key that holds a tree of another kind, an item or nothing, with
    /// another element put, with a conditional insert, on grove version
    /// 4 or 5, with a put that a partial batch with no operation of its
    /// own would have added, and with another answer of the candidate.
    #[test]
    fn a_refusal_is_of_the_family_of_an_indexed_tree_over_an_indexed_tree_and_no_other() {
        let indexed = Element::empty_provable_count_indexed_tree;
        let put = |key: &[u8], element: Element| {
            Op::Batch(vec![BatchOp::InsertOrReplace {
                path: path(&[b"t"]),
                key: key.to_vec(),
                element,
            }])
        };
        let insert = |at: &[&[u8]], key: &[u8], element: Element| {
            Op::Write(Write::Insert {
                path: path(at),
                key: key.to_vec(),
                element,
            })
        };
        let took = Outcome::Returned(Value::Nothing);
        let refused = Outcome::Failed("NotSupported".to_string());
        let family = Some(Family::IndexedOverIndexed);
        for grove_version in GROVE_VERSIONS.iter() {
            let dir = scratch();
            let db: GroveDb<RocksDbEngine> =
                GroveDb::open_with_engine(dir.path()).expect("a database");
            let mut transactions = Transactions::new(&db);
            for op in [
                insert(&[], b"t", Element::empty_tree()),
                insert(&[b"t"], b"indexed", indexed()),
                insert(&[b"t"], b"tree", Element::empty_tree()),
                insert(&[b"t"], b"item", Element::new_item(vec![1])),
                Op::Commit,
            ] {
                transactions
                    .apply(&op, grove_version)
                    .unwrap()
                    .unwrap_or_else(|error| panic!("{op:?}: {error}"));
            }
            let under =
                |op: &Op| Known::indexed_under(&db, transactions.block(), op, grove_version);
            let over_indexed = under(&put(b"indexed", indexed()));
            let expected = match grove_version.protocol_version {
                1..=3 => vec![path(&[b"t", b"indexed"])],
                _ => Vec::new(),
            };
            assert_eq!(over_indexed, expected, "{}", grove_version.protocol_version);
            assert_eq!(under(&insert(&[b"t"], b"indexed", indexed())), expected);
            let on_a_kept_version = !expected.is_empty();
            assert_eq!(
                Known::family_of_refusal(&over_indexed, &took, &refused),
                family.filter(|_| on_a_kept_version)
            );

            // A key that holds another tree, an item or nothing; another
            // element put over the indexed tree; an insert that is made
            // only where the key holds nothing; a put that the caller of
            // a partial batch is never asked for.
            let conditional = Op::Batch(vec![BatchOp::InsertIfNotExists {
                path: path(&[b"t"]),
                key: b"indexed".to_vec(),
                element: indexed(),
            }]);
            for elsewhere in [
                put(b"tree", indexed()),
                put(b"item", indexed()),
                put(b"absent", indexed()),
                put(b"indexed", Element::empty_tree()),
                put(b"indexed", Element::new_item(vec![2])),
                conditional,
                Op::PartialBatch(PartialBatch {
                    ops: Vec::new(),
                    add_on: vec![BatchOp::InsertOrReplace {
                        path: path(&[b"t"]),
                        key: b"indexed".to_vec(),
                        element: indexed(),
                    }],
                    pause_height: None,
                }),
            ] {
                let over = under(&elsewhere);
                assert_eq!(over, Vec::<Path>::new(), "{elsewhere:?}");
                assert_eq!(Known::family_of_refusal(&over, &took, &refused), None);
                let mut known = Known::default();
                known.came_to_indexed_over_indexed(&over);
                assert!(known.counts().is_empty());
            }
        }

        // Another answer of the candidate at such a put is of no family.
        let over = vec![path(&[b"t", b"indexed"])];
        assert_eq!(Known::family_of_refusal(&over, &took, &refused), family);
        for other in [
            Outcome::Failed("StorageError::StorageError".to_string()),
            Outcome::Failed("InvalidBatchOperation".to_string()),
            Outcome::Failed("NotSupported::".to_string()),
            Outcome::Returned(Value::Nothing),
        ] {
            assert_eq!(
                Known::family_of_refusal(&over, &took, &other),
                None,
                "{other:?}"
            );
        }
        // Where the reference did not take the operation, a refusal of
        // the candidate is not of this family.
        for failed in ["InvalidInput", "NotSupported"] {
            let failed = Outcome::Failed(failed.to_string());
            assert_eq!(Known::family_of_refusal(&over, &failed, &refused), None);
        }
        // The family has no place: no path is of it, and no stored record.
        let mut known = Known::default();
        known.came_to_indexed_over_indexed(&over);
        assert_eq!(
            known.counts().histories,
            [0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(known.family(&over[0]), None);
        let differs = [record(&[b"t", b"indexed"], 1)];
        let (was, is) = known.passed_over(7, &differs, &[]);
        assert_eq!((was.len(), is.len()), (1, 0));
        assert_eq!(known.counts().stored, [0; 19]);
        known.ended_at(Family::IndexedOverIndexed, 11);
        let counts = known.counts();
        assert_eq!(
            counts.answers,
            [0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(counts.answer_seed[3], Some(11));
        assert_eq!(
            counts.lines(),
            ["open difference, an indexed tree written over an indexed tree, grove versions 1 to \
              3: 1 cases made it, 0 with stored records that differ passed over, 1 ended at an \
              answer that differs (seed 0xb)"]
        );
    }

    /// An answer is of the family of an insert known not to replace over
    /// an indexed tree where a batch lists such an insert of an indexed
    /// tree at a key at which the reference reads an indexed tree with a
    /// row in a secondary, on grove version 4 or 5, the reference took
    /// the batch, and the candidate's answer is `NotSupported` in the
    /// words of that refusal for that key. Without any one of these it is
    /// of no such family.
    #[test]
    fn a_refusal_of_an_insert_known_not_to_replace_is_of_its_family_on_versions_4_and_5_alone() {
        let indexed = Element::empty_provable_count_indexed_tree;
        let insert_only = |key: &[u8], element: Element| {
            Op::Batch(vec![BatchOp::InsertOnly {
                path: path(&[b"t"]),
                key: key.to_vec(),
                element,
            }])
        };
        let insert = |at: &[&[u8]], key: &[u8], element: Element| {
            Op::Write(Write::Insert {
                path: path(at),
                key: key.to_vec(),
                element,
            })
        };
        let took = Outcome::Returned(Value::Nothing);
        let refused = Outcome::Failed("NotSupported".to_string());
        let said = vec![refusal_of_rows_left(b"indexed")];
        assert_eq!(
            said[0],
            "failed: not supported: lignindb: an empty indexed tree written under the key \
             696e6465786564 over an indexed tree, a secondary of which holds rows that the batch \
             does not remove"
        );
        let family = Some(Family::InsertOnlyOverIndexed);
        for grove_version in GROVE_VERSIONS.iter() {
            let dir = scratch();
            let db: GroveDb<RocksDbEngine> =
                GroveDb::open_with_engine(dir.path()).expect("a database");
            let mut transactions = Transactions::new(&db);
            for op in [
                insert(&[], b"t", Element::empty_tree()),
                insert(&[b"t"], b"indexed", indexed()),
                Op::Write(Write::IndexedInsert {
                    path: path(&[b"t", b"indexed"]),
                    key: b"entry".to_vec(),
                    element: Element::empty_count_tree(),
                    tree: IndexedTree::Count,
                }),
                insert(&[b"t"], b"bare", indexed()),
                insert(&[b"t"], b"tree", Element::empty_tree()),
                Op::Commit,
            ] {
                transactions
                    .apply(&op, grove_version)
                    .unwrap()
                    .unwrap_or_else(|error| panic!("{op:?}: {error}"));
            }
            let block = transactions.block();
            let rows = |at: &[&[u8]]| a_secondary_holds_a_row(&db, block, &path(at));
            assert_eq!(rows(&[b"t", b"indexed"]), Ok(true));
            assert_eq!(rows(&[b"t", b"bare"]), Ok(false));
            let under = |op: &Op| {
                Known::indexed_under_an_insert_only(&db, transactions.block(), op, grove_version)
            };
            let over = under(&insert_only(b"indexed", indexed()));
            let expected = match grove_version.protocol_version {
                1..=3 => Vec::new(),
                _ => vec![path(&[b"t", b"indexed"])],
            };
            assert_eq!(over, expected, "{}", grove_version.protocol_version);
            let on_a_later_version = !expected.is_empty();
            assert_eq!(
                Known::family_of_insert_only_refusal(&over, &took, &refused, &said),
                family.filter(|_| on_a_later_version)
            );
            // The two families of an indexed tree over an indexed tree
            // share no grove version.
            let by_any_put = Known::indexed_under(
                &db,
                transactions.block(),
                &insert_only(b"indexed", indexed()),
                grove_version,
            );
            assert_eq!(by_any_put.is_empty(), on_a_later_version);

            // Another operation at the key: one that can replace, a
            // conditional insert, a direct insert; another element; a
            // key that holds another tree, an indexed tree with no row,
            // or nothing; the key named twice; a key of the same bytes
            // named in another tree; a key named in the tree itself.
            let replacing = |op: BatchOp| Op::Batch(vec![op]);
            let at = || (path(&[b"t"]), b"indexed".to_vec());
            let twice = Op::Batch(vec![
                BatchOp::InsertOnly {
                    path: at().0,
                    key: at().1,
                    element: indexed(),
                },
                BatchOp::Delete {
                    path: at().0,
                    key: at().1,
                },
            ]);
            let in_another_tree = Op::Batch(vec![
                BatchOp::InsertOnly {
                    path: at().0,
                    key: at().1,
                    element: indexed(),
                },
                BatchOp::InsertOrReplace {
                    path: path(&[b"t", b"tree"]),
                    key: at().1,
                    element: indexed(),
                },
            ]);
            let with_a_delete_in_it = Op::Batch(vec![
                BatchOp::InsertOnly {
                    path: at().0,
                    key: at().1,
                    element: indexed(),
                },
                BatchOp::Delete {
                    path: path(&[b"t", b"indexed"]),
                    key: b"entry".to_vec(),
                },
            ]);
            for elsewhere in [
                replacing(BatchOp::InsertOrReplace {
                    path: at().0,
                    key: at().1,
                    element: indexed(),
                }),
                replacing(BatchOp::Replace {
                    path: at().0,
                    key: at().1,
                    element: indexed(),
                }),
                replacing(BatchOp::InsertIfNotExists {
                    path: at().0,
                    key: at().1,
                    element: indexed(),
                }),
                insert(&[b"t"], b"indexed", indexed()),
                insert_only(b"indexed", Element::empty_tree()),
                insert_only(b"indexed", Element::new_item(vec![1])),
                insert_only(b"tree", indexed()),
                insert_only(b"bare", indexed()),
                insert_only(b"absent", indexed()),
                twice,
                in_another_tree,
                with_a_delete_in_it,
            ] {
                let over = under(&elsewhere);
                assert_eq!(over, Vec::<Path>::new(), "{elsewhere:?}");
                let none = Known::family_of_insert_only_refusal(&over, &took, &refused, &said);
                assert_eq!(none, None);
                let mut known = Known::default();
                known.came_to_insert_only_over_indexed(&over);
                assert!(known.counts().is_empty());
            }
        }

        // Another answer: a reference that did not take the batch,
        // another error of the candidate, a candidate that took it,
        // other words, the words for another key, and the words inside
        // a longer message.
        let over = vec![path(&[b"t", b"indexed"])];
        let of = Known::family_of_insert_only_refusal;
        assert_eq!(of(&over, &took, &refused, &said), family);
        assert_eq!(of(&over, &refused, &refused, &said), None);
        let invalid = Outcome::Failed("InvalidBatchOperation".to_string());
        assert_eq!(of(&over, &invalid, &refused, &said), None);
        assert_eq!(of(&over, &took, &invalid, &said), None);
        assert_eq!(of(&over, &took, &took, &said), None);
        assert_eq!(of(&over, &took, &refused, &[]), None);
        let other_words = vec!["failed: not supported: lignindb: a write".to_string()];
        assert_eq!(of(&over, &took, &refused, &other_words), None);
        let other_key = vec![refusal_of_rows_left(b"other")];
        assert_eq!(of(&over, &took, &refused, &other_key), None);
        let longer = vec![format!("{}, and more", said[0])];
        assert_eq!(of(&over, &took, &refused, &longer), None);
        assert_eq!(of(&[], &took, &refused, &said), None);
        // The family has no place, and no stored record is of it.
        let mut known = Known::default();
        known.came_to_insert_only_over_indexed(&over);
        assert_eq!(
            known.counts().histories,
            [0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(known.family(&over[0]), None);
        known.ended_at(Family::InsertOnlyOverIndexed, 13);
        assert_eq!(
            known.counts().answers,
            [0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(known.counts().answer_seed[5], Some(13));
    }

    /// The subtree of a tree that was dropped flat is of its family while
    /// the record of its drop is pending, and of none before the case
    /// took the drop and after the record is reclaimed. No other place is
    /// of the family: not the tree above, not a tree beside, not the path
    /// of a pending record of a drop that is none of the case's, and what
    /// is below the dropped tree stays of the family it was of.
    #[test]
    fn a_dropped_tree_is_of_its_family_while_the_record_of_its_drop_is_pending() {
        let dropped = path(&[b"a", b"dropped"]);
        let foreign = path(&[b"not", b"of", b"the", b"case"]);
        let tree = Some(Family::DroppedTree);
        // A read that names the subtree at its path and no other place.
        let get = |at: &Path| Op::Read(Read::IsEmptyTree { path: at.clone() });
        let remake = Op::Write(Write::Insert {
            path: path(&[b"a"]),
            key: b"dropped".to_vec(),
            element: Element::empty_tree(),
        });

        let mut before = Known::default();
        before.pending(vec![dropped.clone()]);
        assert_eq!(before.family(&dropped), None);
        assert!(!before.dropped_flat());

        let mut known = known();
        assert!(known.dropped_flat());
        assert_eq!(known.family(&dropped), None);
        assert_eq!(known.family_of_taken(&get(&dropped)), None);
        known.pending(vec![foreign.clone(), dropped.clone()]);
        assert_eq!(known.family(&dropped), tree);
        assert_eq!(known.family_of_taken(&get(&dropped)), tree);
        assert_eq!(known.family_of_taken(&remake), tree);
        let below = path(&[b"a", b"dropped", b"child"]);
        assert_eq!(known.family(&below), Some(Family::BelowFlatDrop));
        for elsewhere in [
            path(&[]),
            path(&[b"a"]),
            path(&[b"a", b"beside"]),
            path(&[b"a", b"droppe"]),
            path(&[b"dropped"]),
            foreign.clone(),
        ] {
            assert_eq!(known.family(&elsewhere), None, "{elsewhere:?}");
            assert_eq!(known.family_of_taken(&get(&elsewhere)), None);
            let mut differs = vec![record(&[b"c"], 1), record(&[], 2)];
            differs[1].path = elsewhere.clone();
            let (was, is) = known.passed_over(7, &differs, &differs[..1]);
            assert_eq!((was.len(), is.len()), (2, 1), "{elsewhere:?}");
        }
        assert_eq!(known.counts().stored, [0; 19]);

        // A stored difference in the dropped tree's own subtree is passed
        // over and counted, but not in the record of its drop.
        let kept = [record(&[b"c"], 1), record(&[b"a", b"dropped"], 1)];
        let (was, is) = known.passed_over(7, &kept, &kept[..1]);
        assert_eq!((was.len(), is.len()), (1, 1));
        assert_eq!(
            known.counts().stored,
            [0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(known.counts().stored_seed[..4], [None, None, Some(7), None]);
        let mut drop_record = record(&[b"a", b"dropped"], 1);
        drop_record.keyspace = Keyspace::DropRecord;
        let (was, is) = known.passed_over(7, &[drop_record], &[]);
        assert_eq!((was.len(), is.len()), (1, 0));

        // A query above reads the dropped tree where it selects its key
        // and goes down into it.
        let query = |key: &[u8], all: bool| {
            Op::Read(Read::Query(crate::workload::Query {
                path: path(&[b"a"]),
                items: vec![crate::workload::QueryItem::Key(key.to_vec())],
                subquery_path: None,
                subquery_all: all,
                limit: None,
                left_to_right: true,
                raw: false,
            }))
        };
        assert_eq!(known.family_of_taken(&query(b"dropped", true)), tree);
        assert_eq!(known.family_of_taken(&query(b"dropped", false)), None);
        assert_eq!(known.family_of_taken(&query(b"beside", true)), None);

        // The record is reclaimed: the subtree is compared again.
        known.pending(vec![foreign]);
        assert_eq!(known.family(&dropped), None);
        assert_eq!(known.family_of_taken(&get(&dropped)), None);
        assert_eq!(known.family_of_taken(&remake), None);
        let (was, is) = known.passed_over(7, &kept, &kept[..1]);
        assert_eq!((was.len(), is.len()), (2, 1));
        assert_eq!(known.family(&below), Some(Family::BelowFlatDrop));
    }

    /// The tree under a dedicated insert is asked for an insert through
    /// the method of an indexed tree alone, where both engines read a
    /// tree with an element under its key; and the insert left the
    /// stated difference where, after it, the reference reads that tree
    /// as empty and the candidate as holding elements, and with no
    /// other pair of reads.
    #[test]
    fn a_refused_dedicated_insert_swept_the_tree_where_the_reference_alone_reads_it_empty() {
        let insert = |at: &[&[u8]], key: &[u8], element: Element| {
            Op::Write(Write::Insert {
                path: path(at),
                key: key.to_vec(),
                element,
            })
        };
        let dedicated = |key: &[u8]| {
            Op::Write(Write::IndexedInsert {
                path: path(&[b"top"]),
                key: key.to_vec(),
                element: Element::empty_sum_tree(),
                tree: IndexedTree::Sum,
            })
        };
        for grove_version in GROVE_VERSIONS.iter() {
            // Two groves that differ in what the tree `g` holds.
            let (full_dir, swept_dir) = (scratch(), scratch());
            let full: GroveDb<RocksDbEngine> =
                GroveDb::open_with_engine(full_dir.path()).expect("a database");
            let swept: GroveDb<RocksDbEngine> =
                GroveDb::open_with_engine(swept_dir.path()).expect("a database");
            let mut in_full = Transactions::new(&full);
            let mut in_swept = Transactions::new(&swept);
            let both = [
                insert(&[], b"top", Element::empty_tree()),
                insert(&[b"top"], b"g", Element::empty_tree()),
                insert(&[b"top"], b"e", Element::empty_tree()),
                insert(&[b"top"], b"i", Element::new_item(vec![1])),
            ];
            let held = insert(&[b"top", b"g"], b"n", Element::new_item(vec![1]));
            for op in both.iter().chain([&held]) {
                (in_full.apply(op, grove_version).unwrap())
                    .unwrap_or_else(|error| panic!("{op:?}: {error}"));
            }
            for op in &both {
                (in_swept.apply(op, grove_version).unwrap())
                    .unwrap_or_else(|error| panic!("{op:?}: {error}"));
            }
            let (full, swept) = ((&full, in_full.block()), (&swept, in_swept.block()));
            let child = path(&[b"top", b"g"]);
            let under =
                |op: &Op| Known::tree_under_a_dedicated_insert(full, full, op, grove_version);
            assert_eq!(under(&dedicated(b"g")), Some(child.clone()));
            for other in [
                dedicated(b"e"),
                dedicated(b"i"),
                dedicated(b"absent"),
                insert(&[b"top"], b"g", Element::empty_sum_tree()),
                Op::Batch(vec![BatchOp::InsertOrReplace {
                    path: path(&[b"top"]),
                    key: b"g".to_vec(),
                    element: Element::empty_sum_tree(),
                }]),
                Op::Commit,
            ] {
                assert_eq!(under(&other), None, "{other:?}");
            }
            // An engine that reads the tree as empty before the insert.
            let op = dedicated(b"g");
            let asked = Known::tree_under_a_dedicated_insert(full, swept, &op, grove_version);
            assert_eq!(asked, None);
            let asked = Known::tree_under_a_dedicated_insert(swept, full, &op, grove_version);
            assert_eq!(asked, None);

            let left = |reference, candidate, child: &Path| {
                Known::swept_by_a_refused_insert(reference, candidate, child, grove_version)
            };
            assert!(left(swept, full, &child));
            assert!(!left(full, full, &child));
            assert!(!left(swept, swept, &child));
            assert!(!left(full, swept, &child));
            // No tree at the place on one engine, or on both.
            assert!(!left(swept, full, &path(&[b"top", b"i"])));
            assert!(!left(swept, full, &path(&[b"top", b"absent"])));
        }
        let mut known = Known::default();
        known.came_to_a_refused_insert();
        assert_eq!(known.counts().histories[11], 1);
        assert_eq!(known.counts().answers[11], 0);
        assert!(!known.counts().passed_over());
        known.ended_at(Family::SweptByARefusedInsert, 9);
        assert_eq!(known.counts().answers[11], 1);
        assert_eq!(known.counts().answer_seed[11], Some(9));
        assert!(Family::SweptByARefusedInsert.ends_a_case());
    }

    /// A step is of a dropped tree through a proof where the operation
    /// is a raw query of committed state, a tree made again at a dropped
    /// path whose record is pending is under a key its items select, and
    /// the candidate's proof verifies and gives the rows it returned.
    /// Without any one of these it is not.
    #[test]
    fn a_step_is_of_a_dropped_tree_through_a_proof_by_the_query_and_the_candidates_proof() {
        let grove_version = GROVE_VERSIONS.last().expect("a grove version");
        let dir = scratch();
        let db: GroveDb<RocksDbEngine> = GroveDb::open_with_engine(dir.path()).expect("a database");
        let mut runner = Runner::new(&db, grove_version).expect("a runner");
        let insert = |at: &[&[u8]], key: &[u8], element: Element| {
            Op::Write(Write::Insert {
                path: path(at),
                key: key.to_vec(),
                element,
            })
        };
        for op in [
            insert(&[], b"t", Element::empty_tree()),
            insert(&[b"t"], b"again", Element::empty_tree()),
            insert(&[b"t"], b"item", Element::new_item(vec![1])),
            Op::Commit,
        ] {
            let taken = runner.step(&op).expect("a step");
            assert!(!taken.step.failed(), "{op:?}: {taken:?}");
        }
        let query = |at: &[&[u8]], items, raw| crate::workload::Query {
            path: path(at),
            items,
            subquery_path: None,
            subquery_all: false,
            limit: None,
            left_to_right: true,
            raw,
        };
        let everything = vec![crate::workload::QueryItem::RangeFull];
        let asked = Op::Read(Read::Query(query(&[b"t"], everything.clone(), true)));
        let answered = runner.step(&asked).expect("a step").step;
        let Outcome::Returned(Value::Rows(rows)) = &answered.outcome else {
            panic!("a query returns rows: {answered:?}");
        };
        assert_eq!(rows.len(), 2);
        let verified = matches!(
            &answered.proof,
            Some(Proof {
                proved: Proved::Bytes(_, Verification::Verified),
                ..
            })
        );
        assert!(verified, "{answered:?}");

        let again = path(&[b"t", b"again"]);
        let mut known = Known::default();
        let drop = Op::Write(Write::DropFlat {
            path: path(&[b"t"]),
            key: b"again".to_vec(),
        });
        known.took(&drop, Vec::new(), Vec::new(), false);
        // Dropped, and no record told: not pending, so not made again.
        known.made_again(vec![again.clone()]);
        assert!(!known.through_a_proof(&asked, &answered, &answered, grove_version));
        // Pending, and not told that a tree stands there again.
        known.pending(vec![again.clone()]);
        assert!(!known.through_a_proof(&asked, &answered, &answered, grove_version));
        // Pending and made again: what `trees_at` reads of the database.
        let block = runner.transactions().block();
        let standing = Known::trees_at(&db, block, known.pending_paths(), grove_version);
        assert_eq!(standing, vec![again.clone()]);
        let item = [path(&[b"t", b"item"]), path(&[b"t", b"absent"])];
        assert!(Known::trees_at(&db, block, &item, grove_version).is_empty());
        known.made_again(standing);
        assert!(known.through_a_proof(&asked, &answered, &answered, grove_version));
        assert!(known.proof_holds(&asked, &answered, grove_version));
        assert_eq!(known.trees_a_proof_binds(&asked), vec![again.clone()]);
        // It is of no path: no place is of the kind, and no stored record.
        assert_eq!(known.family(&again), Some(Family::DroppedTree));
        assert_eq!(known.family(&path(&[b"t"])), None);

        // Another operation: a query that is not raw, one whose items do
        // not select the key, one of another subtree, a read through the
        // block, and a read that is no query.
        let one = |key: &[u8]| vec![crate::workload::QueryItem::Key(key.to_vec())];
        let selects = Op::Read(Read::Query(query(&[b"t"], one(b"again"), true)));
        let selected = runner.step(&selects).expect("a step").step;
        assert!(known.through_a_proof(&selects, &selected, &selected, grove_version));
        for other in [
            Op::Read(Read::Query(query(&[b"t"], everything.clone(), false))),
            Op::Read(Read::Query(query(&[b"t"], one(b"item"), true))),
            Op::Read(Read::Query(query(&[], everything.clone(), true))),
            Op::Read(Read::IsEmptyTree {
                path: path(&[b"t"]),
            }),
        ] {
            let step = runner.step(&other).expect("a step").step;
            assert!(
                !known.through_a_proof(&other, &step, &step, grove_version),
                "{other:?}"
            );
            assert!(!known.proof_holds(&other, &step, grove_version));
            assert!(known.trees_a_proof_binds(&other).is_empty(), "{other:?}");
        }
        let Op::Read(read) = asked.clone() else {
            unreachable!()
        };
        let through_the_block = Op::Transaction(TransactionOp::BlockRead(read));
        assert!(!known.through_a_proof(&through_the_block, &answered, &answered, grove_version));

        // Another answer of the candidate: no rows, a row more or less or
        // another one than its proof gives, a proof that verifies to
        // another root, one the verifier refuses, one that is not the
        // query's, and none.
        let with = |change: &dyn Fn(&mut Step)| {
            let mut step = answered.clone();
            change(&mut step);
            known.through_a_proof(&asked, &step, &step, grove_version)
        };
        assert!(with(&|_| {}));
        assert!(!with(
            &|step| step.outcome = Outcome::Failed("InvalidQuery".to_string())
        ));
        assert!(!with(
            &|step| step.outcome = Outcome::Returned(Value::Nothing)
        ));
        let rows_of = |step: &mut Step, change: &dyn Fn(&mut Vec<Row>)| {
            if let Outcome::Returned(Value::Rows(rows)) = &mut step.outcome {
                change(rows);
            }
        };
        assert!(!with(&|step| rows_of(step, &|rows| drop_last(rows))));
        assert!(!with(
            &|step| rows_of(step, &|rows| rows.push(rows[0].clone()))
        ));
        assert!(!with(&|step| rows_of(step, &|rows| rows[1]
            .element
            .push(0))));
        assert!(!with(&|step| rows_of(step, &|rows| rows[1].key.push(0))));
        assert!(!with(&|step| rows_of(step, &|rows| rows[0]
            .path
            .push(vec![0]))));
        let proof_of = |step: &mut Step, change: &dyn Fn(Vec<u8>) -> Proved| {
            let Some(Proof {
                proved: Proved::Bytes(bytes, _),
                cost,
            }) = step.proof.take()
            else {
                panic!("a proof");
            };
            step.proof = Some(Proof {
                cost,
                proved: change(bytes),
            });
        };
        assert!(!with(&|step| proof_of(step, &|bytes| {
            Proved::Bytes(bytes, Verification::OtherRoot)
        })));
        assert!(!with(&|step| proof_of(step, &|bytes| {
            Proved::Bytes(bytes, Verification::Refused("InvalidProof".to_string()))
        })));
        assert!(!with(&|step| proof_of(step, &|_| {
            Proved::Failed("InvalidQuery".to_string())
        })));
        let Some(Proof {
            proved: Proved::Bytes(of_one_key, _),
            ..
        }) = &selected.proof
        else {
            panic!("a proof");
        };
        assert!(!with(&|step| proof_of(step, &|_| {
            Proved::Bytes(of_one_key.clone(), Verification::Verified)
        })));
        assert!(!with(&|step| step.proof = None));

        // Another answer of the reference: it may differ from the
        // candidate's in the proof, in what the verifier made of it and
        // in the cost of proving, and in nothing else. A row with another
        // byte, a row less, another cost of the query, an error or a root
        // hash beside the candidate's valid proof is not of the kind.
        let against = |change: &dyn Fn(&mut Step)| {
            let mut reference = answered.clone();
            change(&mut reference);
            assert_ne!(reference, answered);
            known.through_a_proof(&asked, &reference, &answered, grove_version)
        };
        assert!(against(&|step| proof_of(step, &|bytes| {
            Proved::Bytes(bytes, Verification::Refused("InvalidProof".to_string()))
        })));
        assert!(against(&|step| proof_of(step, &|mut bytes| {
            bytes.push(0);
            Proved::Bytes(bytes, Verification::Verified)
        })));
        assert!(against(&|step| {
            let proof = step.proof.as_mut().expect("a proof");
            proof.cost.seek_count += 1;
        }));
        assert!(!against(&|step| rows_of(step, &|rows| rows[1]
            .element
            .push(0))));
        assert!(!against(&|step| rows_of(step, &|rows| drop_last(rows))));
        assert!(!against(&|step| step.cost.seek_count += 1));
        assert!(!against(
            &|step| step.outcome = Outcome::Failed("InvalidQuery".to_string())
        ));
        assert!(!against(&|step| step.root_hash = Some([0; 32])));

        // The case that ends there is counted for the kind alone.
        known.ended_at(Family::DroppedTreeProof, 5);
        let counts = known.counts();
        assert_eq!(
            counts.answers,
            [0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(
            counts.histories,
            [0, 1, 1, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(counts.answer_seed[4], Some(5));
    }

    fn drop_last(rows: &mut Vec<Row>) {
        rows.pop();
    }

    /// With a proof, a query reads the subtree under each key that its
    /// items select, or those of a subquery it comes to, and no other.
    #[test]
    fn a_proved_query_reads_the_subtree_under_each_key_its_items_select() {
        let key = |key: &[u8]| grovedb::QueryItem::Key(key.to_vec());
        let below = |segments: &[&[u8]]| path(segments);
        let mut plain = grovedb::Query::new();
        plain.insert_item(key(b"k"));
        assert_eq!(reads(&plain, &below(&[b"k"]), false), None);
        assert_eq!(reads(&plain, &below(&[b"k"]), true), Some(false));
        assert_eq!(reads(&plain, &below(&[b"other"]), true), None);
        assert_eq!(reads(&plain, &below(&[b"k", b"l"]), true), None);
        // Under a subquery: the keys its items select, one level down.
        let mut inner = grovedb::Query::new();
        inner.insert_item(key(b"l"));
        let mut outer = grovedb::Query::new();
        outer.insert_item(key(b"k"));
        outer.set_subquery(inner);
        assert_eq!(reads(&outer, &below(&[b"k"]), true), Some(false));
        assert_eq!(reads(&outer, &below(&[b"k", b"l"]), false), None);
        assert_eq!(reads(&outer, &below(&[b"k", b"l"]), true), Some(false));
        assert_eq!(reads(&outer, &below(&[b"k", b"m"]), true), None);
        assert_eq!(reads(&outer, &below(&[b"k", b"l", b"m"]), true), None);
        // Along a subquery path the next key of the path is no key the
        // items select: the tree at the end of the path is not bound by
        // this rule.
        let mut along = grovedb::Query::new();
        along.insert_item(key(b"k"));
        along.set_subquery_path(vec![b"a".to_vec()]);
        assert_eq!(reads(&along, &below(&[b"k"]), true), Some(false));
        assert_eq!(reads(&along, &below(&[b"k", b"a"]), true), None);
    }

    fn path(segments: &[&[u8]]) -> Path {
        segments.iter().map(|segment| segment.to_vec()).collect()
    }

    fn record(at: &[&[u8]], value: u8) -> Record {
        Record {
            path: path(at),
            secondary: None,
            keyspace: Keyspace::Nodes,
            key: b"k".to_vec(),
            value: vec![value],
            left_behind: false,
        }
    }

    fn known() -> Known {
        let mut known = Known::default();
        let drop = Op::Write(Write::DropFlat {
            path: path(&[b"a"]),
            key: b"dropped".to_vec(),
        });
        let put = Op::Batch(vec![BatchOp::InsertOnly {
            path: path(&[b"b"]),
            key: b"over".to_vec(),
            element: Element::empty_tree(),
        }]);
        known.took(&drop, Vec::new(), Vec::new(), false);
        known.took(&put, vec![path(&[b"b", b"over"])], Vec::new(), false);
        known
    }

    /// The rule of a family is its path: the subtree of a tree that was
    /// written over and what is below it, and what is below a tree that
    /// was dropped flat, and no other place.
    #[test]
    fn a_family_is_a_path_and_nothing_beside_it() {
        let known = known();
        let over = Some(Family::WrittenOver);
        let below = Some(Family::BelowFlatDrop);
        assert_eq!(known.family(&path(&[b"b", b"over"])), over);
        assert_eq!(known.family(&path(&[b"b", b"over", b"deeper"])), over);
        assert_eq!(known.family(&path(&[b"a", b"dropped", b"child"])), below);
        assert_eq!(
            known.family(&path(&[b"a", b"dropped", b"child", b"x"])),
            below
        );
        // The dropped tree's own subtree is of no family where no record
        // of its drop is pending.
        assert_eq!(known.family(&path(&[b"a", b"dropped"])), None);
        for elsewhere in [
            path(&[]),
            path(&[b"a"]),
            path(&[b"b"]),
            path(&[b"a", b"other"]),
            path(&[b"b", b"other", b"over"]),
            path(&[b"a", b"droppe"]),
            path(&[b"over"]),
        ] {
            assert_eq!(known.family(&elsewhere), None, "{elsewhere:?}");
        }
        // A put that was over no tree with elements names no place.
        let mut none = Known::default();
        none.took(
            &Op::Batch(vec![BatchOp::InsertOnly {
                path: path(&[b"b"]),
                key: b"over".to_vec(),
                element: Element::empty_tree(),
            }]),
            Vec::new(),
            Vec::new(),
            false,
        );
        assert_eq!(none.family(&path(&[b"b", b"over"])), None);
        assert!(none.counts().is_empty());
    }

    /// A difference in what is stored is passed over in a subtree of a
    /// family and counted once for the case, and a difference anywhere
    /// else is left for the comparison.
    #[test]
    fn a_stored_difference_is_passed_over_in_a_family_and_nowhere_else() {
        let mut known = known();
        let same = record(&[b"c"], 1);
        let reference = [
            same.clone(),
            record(&[b"a", b"dropped", b"child"], 1),
            record(&[b"b", b"over"], 1),
        ];
        let candidate = [same.clone()];
        let (was, is) = known.passed_over(7, &reference, &candidate);
        assert_eq!((was, is), (vec![same.clone()], vec![same.clone()]));
        let (was, is) = known.passed_over(7, &reference, &candidate);
        assert_eq!(was, is);
        let counts = known.counts();
        assert_eq!(
            counts.stored,
            [1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(counts.stored_seed[..4], [Some(7), Some(7), None, None]);
        assert_eq!(
            (counts.histories, counts.answers),
            (
                [1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
                [0; 19]
            )
        );
        assert_eq!(counts.stored_differences(), 2);
        assert_eq!(counts.answer_differences(), 0);

        // Elsewhere: the dropped tree's own subtree, a subtree beside, and
        // the record of a pending drop that names a place of a family.
        let mut pending = record(&[b"b", b"over"], 2);
        pending.keyspace = Keyspace::PendingDrop;
        let mut queued = record(&[b"a", b"dropped", b"child"], 2);
        queued.keyspace = Keyspace::DropRecord;
        for elsewhere in [
            record(&[b"a", b"dropped"], 2),
            record(&[b"a", b"beside"], 2),
            pending,
            queued,
        ] {
            let mut known = self::known();
            let reference = [same.clone(), elsewhere.clone()];
            let (was, is) = known.passed_over(7, &reference, &candidate);
            assert_eq!(was, vec![same.clone(), elsewhere]);
            assert_eq!(is, vec![same.clone()]);
            assert_eq!(known.counts().stored, [0; 19]);
        }
    }

    /// An operation names a place of a family where it reads or writes a
    /// subtree of the family's, and of none otherwise.
    #[test]
    fn an_answer_is_of_a_family_where_its_operation_names_a_place_of_it() {
        let known = known();
        let empty = |at: &[&[u8]]| Op::Read(Read::IsEmptyTree { path: path(at) });
        let get = |at: &[&[u8]], key: &[u8]| {
            Op::Read(Read::Get {
                path: path(at),
                key: key.to_vec(),
            })
        };
        let delete = |at: &[&[u8]], key: &[u8]| {
            Op::Write(Write::Delete {
                path: path(at),
                key: key.to_vec(),
            })
        };
        let over = Some(Family::WrittenOver);
        assert_eq!(known.family_of_taken(&empty(&[b"b", b"over"])), over);
        assert_eq!(known.family_of_taken(&get(&[b"b", b"over"], b"old")), over);
        assert_eq!(known.family_of_taken(&delete(&[b"b"], b"over")), over);
        assert_eq!(
            known.family_of_taken(&get(&[b"a", b"dropped", b"child"], b"k")),
            Some(Family::BelowFlatDrop)
        );
        assert_eq!(known.family_of_taken(&empty(&[b"b"])), None);
        // A query of the subtree above goes down to the place by its
        // subquery, which is of one subtree down.
        let query = |at: &[&[u8]]| {
            Op::Read(Read::Query(crate::workload::Query {
                path: path(at),
                items: vec![crate::workload::QueryItem::RangeFull],
                subquery_path: None,
                subquery_all: true,
                limit: None,
                left_to_right: true,
                raw: false,
            }))
        };
        assert_eq!(known.family_of_taken(&query(&[b"b"])), over);
        assert_eq!(known.family_of_taken(&query(&[])), None);
        assert_eq!(known.family_of_taken(&query(&[b"a"])), None);
        assert_eq!(known.family_of_taken(&query(&[b"c"])), None);
        assert_eq!(known.family_of_taken(&query(&[b"b", b"other"])), None);
        // With no subquery a query reads its own subtree alone: the one
        // above a place is of no family, and neither is the one of the
        // dropped tree's own subtree.
        let alone = |at: &[&[u8]]| {
            let Op::Read(Read::Query(mut query)) = query(at) else {
                unreachable!()
            };
            query.subquery_all = false;
            Op::Read(Read::Query(query))
        };
        assert_eq!(known.family_of_taken(&alone(&[b"b"])), None);
        assert_eq!(known.family_of_taken(&alone(&[b"a", b"dropped"])), None);
        assert_eq!(known.family_of_taken(&alone(&[])), None);
        // With one, a query reads the subtrees under the keys its items
        // select, and no other.
        let of_key = |at: &[&[u8]], key: &[u8], subquery_path: Option<&[&[u8]]>, all: bool| {
            let Op::Read(Read::Query(mut query)) = query(at) else {
                unreachable!()
            };
            query.items = vec![crate::workload::QueryItem::Key(key.to_vec())];
            query.subquery_path = subquery_path.map(path);
            query.subquery_all = all;
            Op::Read(Read::Query(query))
        };
        let below = Some(Family::BelowFlatDrop);
        let check = |at: &[&[u8]], key: &[u8], along: Option<&[&[u8]]>, all: bool, family| {
            let asked = of_key(at, key, along, all);
            assert_eq!(known.family_of_taken(&asked), family, "{asked:?}");
        };
        check(&[b"b"], b"over", None, true, over);
        check(&[b"b"], b"other", None, true, None);
        check(&[b"b"], b"over", None, false, None);
        // One subquery goes one subtree down, and no further.
        check(&[], b"b", None, true, None);
        check(&[], b"a", None, true, None);
        check(&[], b"c", None, true, None);
        // A subquery path is read along: without a subquery the last
        // subtree read is the one that holds the path's last key.
        check(&[], b"b", Some(&[b"over"]), false, None);
        check(&[], b"b", Some(&[b"over"]), true, over);
        check(&[], b"b", Some(&[b"over", b"k"]), false, over);
        check(&[], b"b", Some(&[b"other", b"k"]), true, None);
        check(&[], b"b", Some(&[b"other"]), true, None);
        check(&[], b"c", Some(&[b"over"]), true, None);
        // Below the dropped tree: the query reads the tree's own subtree
        // and goes on into one under it.
        check(&[b"a"], b"dropped", None, true, None);
        check(&[b"a"], b"other", Some(&[b"k"]), true, None);
        check(&[b"a"], b"dropped", Some(&[b"k"]), false, None);
        check(&[b"a"], b"dropped", Some(&[b"k"]), true, below);
        check(&[b"a"], b"dropped", Some(&[b"k", b"l"]), false, below);
        check(&[], b"a", Some(&[b"dropped"]), false, None);
        check(&[], b"a", Some(&[b"dropped"]), true, None);
        check(&[], b"a", Some(&[b"dropped", b"k"]), false, None);
        check(&[], b"a", Some(&[b"dropped", b"k"]), true, below);
        // The branch of a key is the first conditional one that selects
        // it, and else the default one.
        let branched = |key: &[u8], conditional_goes_down: bool| {
            let mut query = grovedb::Query::new();
            query.insert_item(grovedb::QueryItem::Key(b"b".to_vec()));
            query.set_subquery_path(vec![b"over".to_vec(), b"k".to_vec()]);
            let along = conditional_goes_down.then(|| vec![b"other".to_vec(), b"k".to_vec()]);
            query.add_conditional_subquery(grovedb::QueryItem::Key(key.to_vec()), along, None);
            let query = grovedb::PathQuery::new_unsized(Vec::new(), query);
            Op::Read(Read::Prove(Prove::PathQuery(Box::new(query))))
        };
        assert_eq!(known.family_of_taken(&branched(b"c", false)), over);
        assert_eq!(known.family_of_taken(&branched(b"b", false)), None);
        assert_eq!(known.family_of_taken(&branched(b"b", true)), None);
        // Of its own subtree a query goes on below only where a key its
        // items select takes a branch that goes down: not by a
        // conditional branch of keys the items do not select, and not by
        // a default branch where conditional ones that end there take
        // every selected key.
        let down = |items: Vec<grovedb::QueryItem>,
                    default_goes_down: bool,
                    conditional: grovedb::QueryItem,
                    conditional_goes_down: bool| {
            let mut query = grovedb::Query::new();
            for item in items {
                query.insert_item(item);
            }
            if default_goes_down {
                query.set_subquery(grovedb::Query::new_range_full());
            }
            let subquery = conditional_goes_down.then(grovedb::Query::new_range_full);
            query.add_conditional_subquery(conditional, None, subquery);
            let query = grovedb::PathQuery::new_unsized(path(&[b"a", b"dropped"]), query);
            known.family_of_taken(&Op::Read(Read::Prove(Prove::PathQuery(Box::new(query)))))
        };
        let key = |key: &[u8]| grovedb::QueryItem::Key(key.to_vec());
        let from = |key: &[u8]| grovedb::QueryItem::RangeFrom(key.to_vec()..);
        let after = |key: &[u8]| grovedb::QueryItem::RangeAfter(key.to_vec()..);
        let full = || grovedb::QueryItem::RangeFull(..);
        assert_eq!(down(vec![key(b"s")], false, key(b"x"), true), None);
        assert_eq!(down(vec![key(b"s")], false, from(b"t"), true), None);
        assert_eq!(down(vec![key(b"s")], false, key(b"s"), true), below);
        assert_eq!(down(vec![key(b"s")], false, from(b"r"), true), below);
        assert_eq!(down(vec![from(b"t")], false, key(b"s"), true), None);
        assert_eq!(down(vec![from(b"s")], false, key(b"s"), true), below);
        assert_eq!(down(vec![key(b"s")], true, key(b"s"), false), None);
        assert_eq!(down(vec![key(b"s")], true, full(), false), None);
        assert_eq!(down(vec![from(b"s")], true, from(b"s"), false), None);
        assert_eq!(down(vec![full()], true, from(b""), false), None);
        assert_eq!(
            down(vec![key(b"s"), key(b"u")], true, key(b"s"), false),
            below
        );
        // The keys between two bounds, the key right after a bound, and
        // the empty key are left to the default branch.
        assert_eq!(down(vec![from(b"s")], true, from(b"t"), false), below);
        assert_eq!(down(vec![from(b"s")], true, key(b"s"), false), below);
        assert_eq!(down(vec![full()], true, after(b""), false), below);
        assert_eq!(down(vec![after(b"")], true, after(b""), false), None);
        assert_eq!(known.family_of_taken(&alone(&[b"b", b"over"])), over);
        assert_eq!(
            known.family_of_taken(&query(&[b"a", b"dropped"])),
            Some(Family::BelowFlatDrop)
        );
        assert_eq!(known.family_of_taken(&get(&[b"b"], b"other")), None);
        assert_eq!(known.family_of_taken(&delete(&[b"a"], b"dropped")), None);
        // A proof of a chunk names its subtree, and a move its new key.
        let trunk = |at: &[&[u8]]| {
            Op::Read(Read::Prove(Prove::TrunkChunk {
                path: path(at),
                max_depth: 2,
                min_depth: None,
            }))
        };
        assert_eq!(known.family_of_taken(&trunk(&[b"b", b"over"])), over);
        assert_eq!(known.family_of_taken(&trunk(&[b"b"])), None);
        let moved = |key: &[u8], new_key: &[u8]| {
            Op::Batch(vec![BatchOp::Move {
                path: path(&[b"b"]),
                key: key.to_vec(),
                new_key: new_key.to_vec(),
            }])
        };
        assert_eq!(known.family_of_taken(&moved(b"src", b"over")), over);
        assert_eq!(known.family_of_taken(&moved(b"src", b"other")), None);
        // An insert that is made only where the key holds none names no
        // place it puts an element at.
        let conditional = Op::Write(Write::InsertIfNotExists {
            path: path(&[]),
            key: b"t".to_vec(),
            element: Element::empty_tree(),
            return_existing: false,
        });
        assert!(puts(&conditional).is_empty());
        let batched = Op::Batch(vec![BatchOp::InsertIfNotExists {
            path: path(&[]),
            key: b"t".to_vec(),
            element: Element::empty_tree(),
        }]);
        assert!(puts(&batched).is_empty());
        assert_eq!(known.family_of_taken(&Op::Commit), None);
        // A partial batch with no operation of its own is answered before
        // its caller is asked for the operations it adds last: they put
        // nothing, drop nothing and name no place. With an operation of
        // its own, a batch that an engine takes applies them; one that
        // the reference did not take may have failed before, and names
        // the places of its own operations alone.
        let added = |ops: Vec<BatchOp>| {
            let put = BatchOp::InsertOrReplace {
                path: path(&[b"b"]),
                key: b"over".to_vec(),
                element: Element::empty_tree(),
            };
            let drop = BatchOp::DropFlat {
                path: path(&[b"a"]),
                key: b"dropped".to_vec(),
                tree_type: grovedb::TreeType::NormalTree,
            };
            Op::PartialBatch(PartialBatch {
                ops,
                add_on: vec![put, drop],
                pause_height: None,
            })
        };
        let nothing_of_its_own = added(Vec::new());
        assert!(puts(&nothing_of_its_own).is_empty());
        assert!(flat_drops(&nothing_of_its_own).is_empty());
        assert_eq!(known.family_of_taken(&nothing_of_its_own), None);
        assert_eq!(known.family_named(&nothing_of_its_own, false), None);
        let one_of_its_own = added(vec![BatchOp::InsertOnly {
            path: path(&[b"c"]),
            key: b"k".to_vec(),
            element: Element::new_item(vec![1]),
        }]);
        assert_eq!(puts(&one_of_its_own).len(), 2);
        assert_eq!(flat_drops(&one_of_its_own), vec![path(&[b"a", b"dropped"])]);
        assert_eq!(known.family_of_taken(&one_of_its_own), over);
        assert_eq!(known.family_named(&one_of_its_own, false), None);
        let own_over = added(vec![BatchOp::Delete {
            path: path(&[b"b"]),
            key: b"over".to_vec(),
        }]);
        assert_eq!(known.family_named(&own_over, false), over);
        // A put or a flat drop at a key that another operation of the
        // batch names as well is not counted: one can take the place of
        // the other. The operations still name the place.
        let twice = |second: BatchOp| {
            let put = BatchOp::InsertOrReplace {
                path: path(&[b"c"]),
                key: b"t".to_vec(),
                element: Element::new_item(vec![1]),
            };
            let drop = BatchOp::DropFlat {
                path: path(&[b"c"]),
                key: b"d".to_vec(),
                tree_type: grovedb::TreeType::NormalTree,
            };
            Op::PartialBatch(PartialBatch {
                ops: vec![put, drop],
                add_on: vec![second],
                pause_height: None,
            })
        };
        let elsewhere = twice(BatchOp::Delete {
            path: path(&[b"c"]),
            key: b"other".to_vec(),
        });
        assert_eq!(puts(&elsewhere), vec![path(&[b"c", b"t"])]);
        assert_eq!(flat_drops(&elsewhere), vec![path(&[b"c", b"d"])]);
        let over_the_put = twice(BatchOp::InsertIfNotExists {
            path: path(&[b"c"]),
            key: b"t".to_vec(),
            element: Element::new_item(vec![2]),
        });
        assert!(puts(&over_the_put).is_empty());
        assert_eq!(flat_drops(&over_the_put), vec![path(&[b"c", b"d"])]);
        assert!(places(&over_the_put, true).contains(&path(&[b"c", b"t"])));
        let over_the_drop = twice(BatchOp::Move {
            path: path(&[b"c"]),
            key: b"src".to_vec(),
            new_key: b"d".to_vec(),
        });
        assert_eq!(puts(&over_the_drop), vec![path(&[b"c", b"t"])]);
        assert!(flat_drops(&over_the_drop).is_empty());
        let both_puts = Op::Batch(vec![
            BatchOp::InsertOrReplace {
                path: path(&[b"c"]),
                key: b"t".to_vec(),
                element: Element::empty_tree(),
            },
            BatchOp::Replace {
                path: path(&[b"c"]),
                key: b"t".to_vec(),
                element: Element::new_item(vec![3]),
            },
        ]);
        assert!(puts(&both_puts).is_empty());

        let mut counts = Counts::default();
        let mut one = self::known();
        one.ended_at(Family::WrittenOver, 9);
        counts.add(&one.counts());
        counts.add(&one.counts());
        assert_eq!(
            counts.answers,
            [2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(counts.answer_seed[..4], [Some(9), None, None, None]);
        assert_eq!(counts.answer_differences(), 2);
        assert_eq!(
            counts.histories,
            [2, 2, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
        let lines = counts.lines();
        assert_eq!(lines.len(), 3);
        assert!(lines[0].starts_with(
            "open difference, an element written over a tree that held elements: 2 cases made \
             it, 0 with stored records that differ passed over, 2 ended at an answer that \
             differs (seed 0x9)"
        ));
        assert!(Counts::default().lines().is_empty());
    }

    /// Below a tree that a plain delete removed, an answer is of the
    /// family where its operation is a read, also one in the block or
    /// through a snapshot, and the engines differ in the result, the
    /// error or the cost of the read and in nothing else. A write there,
    /// and a read that differs in its proof or in a root hash, are of no
    /// family. Where the place is also one of an element written over a
    /// tree, that family has every operation.
    #[test]
    fn below_a_plain_delete_a_read_is_of_the_family_by_its_result_and_its_cost_alone() {
        let removed = path(&[b"p", b"t"]);
        let delete = Op::Batch(vec![BatchOp::Delete {
            path: path(&[b"p"]),
            key: b"t".to_vec(),
        }]);
        assert_eq!(plain_deletes(&delete), vec![removed.clone()]);
        let mut known = Known::default();
        known.took(&delete, Vec::new(), vec![removed.clone()], false);
        let family = Some(Family::BelowPlainDelete);
        assert_eq!(
            known.counts().histories,
            [0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
        let of_it: [&[&[u8]]; 2] = [&[b"p", b"t"], &[b"p", b"t", b"below"]];
        for of in of_it {
            assert_eq!(known.family(&path(of)), family, "{of:?}");
        }
        let of_none: [&[&[u8]]; 4] = [&[b"p"], &[b"p", b"u"], &[b"t"], &[]];
        for elsewhere in of_none {
            assert_eq!(known.family(&path(elsewhere)), None, "{elsewhere:?}");
        }

        let has = || Read::HasRaw {
            path: removed.clone(),
            key: vec![1],
        };
        let reads = [
            Op::Read(has()),
            Op::Transaction(TransactionOp::BlockRead(has())),
            Op::Transaction(TransactionOp::SnapshotRead(has())),
        ];
        let of_a_read: [&[Part]; 4] = [
            &[Part::Result],
            &[Part::Cost],
            &[Part::Result, Part::Cost],
            &[Part::Error, Part::Cost],
        ];
        let of_more: [&[Part]; 5] = [
            &[Part::RootHash],
            &[Part::Result, Part::Proof],
            &[Part::ProofCost],
            &[Part::Cost, Part::RootHash],
            &[Part::Panic],
        ];
        for read in &reads {
            for parts in of_a_read {
                assert_eq!(known.family_of_answer(read, true, parts), family);
                assert_eq!(known.family_of_answer(read, false, parts), family);
            }
            for parts in of_more {
                assert_eq!(known.family_of_answer(read, true, parts), None);
            }
        }
        let write = Op::Batch(vec![BatchOp::InsertOrReplace {
            path: removed.clone(),
            key: vec![1],
            element: Element::empty_sum_tree(),
        }]);
        let made_again = Op::Write(Write::Insert {
            path: path(&[b"p"]),
            key: b"t".to_vec(),
            element: Element::empty_tree(),
        });
        for parts in of_a_read {
            assert_eq!(known.family_of_answer(&write, true, parts), None);
            assert_eq!(known.family_of_answer(&made_again, true, parts), None);
        }

        // A read of the removed tree's own key reads the tree above, and
        // is of no family; so is a read that returns a proof or the root
        // of an append-only tree as its result.
        let in_the_tree_above = [
            Read::HasRaw {
                path: path(&[b"p"]),
                key: b"t".to_vec(),
            },
            Read::Get {
                path: path(&[b"p"]),
                key: b"t".to_vec(),
            },
            Read::Fetch {
                path: path(&[b"p"]),
                key: b"t".to_vec(),
                fetch: crate::workload::Fetch::Raw,
                cache: true,
            },
        ];
        let everything =
            grovedb::PathQuery::new_unsized(removed.clone(), grovedb::Query::new_range_full());
        let as_its_result = [
            Read::Prove(Prove::PathQuery(Box::new(everything.clone()))),
            Read::Prove(Prove::Many(vec![everything])),
            Read::Tree {
                path: removed.clone(),
                read: TreeRead::MmrRootHash,
            },
            Read::Tree {
                path: removed.clone(),
                read: TreeRead::DenseRootHash,
            },
            Read::Tree {
                path: removed.clone(),
                read: TreeRead::CommitmentAnchor,
            },
        ];
        for read in in_the_tree_above.into_iter().chain(as_its_result) {
            for op in [
                Op::Read(read.clone()),
                Op::Transaction(TransactionOp::BlockRead(read.clone())),
                Op::Transaction(TransactionOp::SnapshotRead(read.clone())),
            ] {
                for parts in of_a_read {
                    assert_eq!(known.family_of_answer(&op, true, parts), None, "{op:?}");
                }
            }
        }
        let below_it = [
            Read::IsEmptyTree {
                path: removed.clone(),
            },
            Read::Get {
                path: path(&[b"p", b"t", b"below"]),
                key: vec![1],
            },
            Read::Tree {
                path: removed.clone(),
                read: TreeRead::MmrLeafCount,
            },
        ];
        for read in below_it {
            let op = Op::Read(read);
            assert_eq!(known.family_of_answer(&op, true, &[Part::Result]), family);
        }

        // A query of the tree above is of the family where it goes down
        // into the tree, and of none where it reads the tree above alone.
        let range = |below: bool| {
            Op::Read(Read::Query(crate::workload::Query {
                path: path(&[b"p"]),
                items: vec![crate::workload::QueryItem::RangeFull],
                subquery_path: None,
                subquery_all: below,
                limit: None,
                left_to_right: true,
                raw: true,
            }))
        };
        assert_eq!(
            known.family_of_answer(&range(true), true, &[Part::Result]),
            family
        );
        assert_eq!(
            known.family_of_answer(&range(false), true, &[Part::Result]),
            None
        );

        // A key that the batch names twice is no place.
        let twice = Op::Batch(vec![
            BatchOp::Delete {
                path: path(&[b"p"]),
                key: b"t".to_vec(),
            },
            BatchOp::InsertOrReplace {
                path: path(&[b"p"]),
                key: b"t".to_vec(),
                element: Element::empty_tree(),
            },
        ]);
        assert!(plain_deletes(&twice).is_empty());

        // An element written over a tree at the same path: the place is
        // of that family, which has a read by the same rule, and no write.
        known.took(&made_again, vec![removed.clone()], Vec::new(), false);
        let over = Some(Family::WrittenOver);
        assert_eq!(known.family_named(&write, true), over);
        assert_eq!(known.family_of_answer(&write, true, &[Part::Cost]), None);
        assert_eq!(
            known.family_of_answer(&reads[0], true, &[Part::Result]),
            over
        );
        assert_eq!(
            known.family_of_answer(&reads[0], true, &[Part::Proof]),
            None
        );
    }

    /// At a place of each family that has one, a write is of no family,
    /// whatever part of its answer differs: the root hash after it, its
    /// cost, its result, or that one engine refused it. A read there is of
    /// the family where the engines differ in its result, its error or
    /// its cost and in nothing else, and of none where they differ in a
    /// proof, its cost or a root hash, or where the read returns a proof
    /// or the root of an append-only tree. The operation still names the
    /// place.
    #[test]
    fn at_a_place_of_any_family_a_write_is_of_none_and_a_read_is_of_the_family() {
        let removed = path(&[b"p", b"t"]);
        let mut known = known();
        let gone = Op::Write(Write::DropFlat {
            path: path(&[b"d"]),
            key: b"gone".to_vec(),
        });
        known.took(&gone, Vec::new(), Vec::new(), false);
        known.pending(vec![path(&[b"d", b"gone"])]);
        let delete = Op::Batch(vec![BatchOp::Delete {
            path: path(&[b"p"]),
            key: b"t".to_vec(),
        }]);
        known.took(&delete, Vec::new(), vec![removed.clone()], false);
        let places: [(Family, Path); 4] = [
            (Family::WrittenOver, path(&[b"b", b"over"])),
            (Family::BelowFlatDrop, path(&[b"a", b"dropped", b"child"])),
            (Family::DroppedTree, path(&[b"d", b"gone"])),
            (Family::BelowPlainDelete, removed),
        ];
        let of_a_read: [&[Part]; 5] = [
            &[Part::Result],
            &[Part::Cost],
            &[Part::Error],
            &[Part::Result, Part::Cost],
            &[Part::Error, Part::Cost],
        ];
        let of_a_write: [&[Part]; 8] = [
            &[Part::RootHash],
            &[Part::Cost],
            &[Part::Result],
            &[Part::Error],
            &[Part::Error, Part::RootHash],
            &[Part::Cost, Part::RootHash],
            &[Part::Result, Part::Cost, Part::RootHash],
            &[Part::Proof],
        ];
        let of_more: [&[Part]; 5] = [
            &[Part::RootHash],
            &[Part::Proof],
            &[Part::ProofCost],
            &[Part::Result, Part::Proof],
            &[Part::Cost, Part::ProofCost],
        ];
        for (family, place) in places {
            assert_eq!(known.family(&place), Some(family), "{place:?}");
            let (above, key) = (
                place[..place.len() - 1].to_vec(),
                place[place.len() - 1].clone(),
            );
            let writes = [
                Op::Write(Write::Insert {
                    path: place.clone(),
                    key: vec![1],
                    element: Element::new_item(vec![2]),
                }),
                Op::Write(Write::Delete {
                    path: place.clone(),
                    key: vec![1],
                }),
                Op::Write(Write::DeleteUpTree {
                    path: place.clone(),
                    key: vec![1],
                    stop_path_height: Some(1),
                    built: true,
                }),
                Op::Batch(vec![BatchOp::InsertOrReplace {
                    path: place.clone(),
                    key: vec![1],
                    element: Element::new_item(vec![2]),
                }]),
                Op::Batch(vec![BatchOp::Delete { path: above, key }]),
            ];
            for write in &writes {
                for taken in [true, false] {
                    assert_eq!(known.family_named(write, taken), Some(family), "{write:?}");
                    for parts in of_a_write {
                        let answer = known.family_of_answer(write, taken, parts);
                        assert_eq!(answer, None, "{family:?} {write:?} {parts:?}");
                    }
                }
            }
            let reads = [
                Read::HasRaw {
                    path: place.clone(),
                    key: vec![1],
                },
                Read::Get {
                    path: place.clone(),
                    key: vec![1],
                },
                Read::IsEmptyTree {
                    path: place.clone(),
                },
            ];
            for read in reads {
                for op in [
                    Op::Read(read.clone()),
                    Op::Transaction(TransactionOp::BlockRead(read.clone())),
                    Op::Transaction(TransactionOp::SnapshotRead(read)),
                ] {
                    for parts in of_a_read {
                        let answer = known.family_of_answer(&op, true, parts);
                        assert_eq!(answer, Some(family), "{op:?} {parts:?}");
                    }
                    for parts in of_more {
                        let answer = known.family_of_answer(&op, true, parts);
                        assert_eq!(answer, None, "{op:?} {parts:?}");
                    }
                }
            }
            let everything =
                grovedb::PathQuery::new_unsized(place.clone(), grovedb::Query::new_range_full());
            let as_its_result = [
                Read::Prove(Prove::PathQuery(Box::new(everything))),
                Read::Tree {
                    path: place.clone(),
                    read: TreeRead::MmrRootHash,
                },
                Read::Tree {
                    path: place.clone(),
                    read: TreeRead::DenseRootHash,
                },
                Read::Tree {
                    path: place.clone(),
                    read: TreeRead::CommitmentAnchor,
                },
            ];
            for read in as_its_result {
                let op = Op::Read(read);
                assert_eq!(known.family_named(&op, true), Some(family), "{op:?}");
                assert_eq!(known.family_of_answer(&op, true, &[Part::Result]), None);
            }
        }
    }

    /// A plain delete of a batch makes a place where the reference read
    /// a tree with an element at the key before the batch and still
    /// holds a record under the tree's path after it: not for a tree
    /// with nothing in it, an item, a key that holds nothing, or a tree
    /// whose elements the same batch deletes.
    #[test]
    fn a_plain_delete_makes_a_place_where_the_reference_kept_a_record_of_a_tree() {
        let insert = |at: &[&[u8]], key: &[u8], element: Element| {
            Op::Write(Write::Insert {
                path: path(at),
                key: key.to_vec(),
                element,
            })
        };
        let delete = |at: &[&[u8]], key: &[u8]| BatchOp::Delete {
            path: path(at),
            key: key.to_vec(),
        };
        for grove_version in GROVE_VERSIONS.iter().take(4) {
            let dir = scratch();
            let db: GroveDb<RocksDbEngine> =
                GroveDb::open_with_engine(dir.path()).expect("a database");
            let mut transactions = Transactions::new(&db);
            let mut apply = |op: &Op| {
                transactions
                    .apply(op, grove_version)
                    .unwrap()
                    .unwrap_or_else(|error| panic!("{op:?}: {error}"));
            };
            for op in [
                insert(&[], b"p", Element::empty_tree()),
                insert(&[b"p"], b"filled", Element::empty_tree()),
                insert(&[b"p", b"filled"], &[1], Element::empty_sum_tree()),
                insert(&[b"p"], b"emptied", Element::empty_tree()),
                insert(&[b"p", b"emptied"], &[1], Element::empty_sum_tree()),
                insert(&[b"p"], b"empty", Element::empty_tree()),
                insert(&[b"p"], b"item", Element::new_item(vec![1])),
                Op::Commit,
            ] {
                apply(&op);
            }
            let batch = Op::Batch(vec![
                delete(&[b"p"], b"filled"),
                delete(&[b"p", b"emptied"], &[1]),
                delete(&[b"p"], b"emptied"),
                delete(&[b"p"], b"empty"),
                delete(&[b"p"], b"item"),
                delete(&[b"p"], b"absent"),
            ]);
            let number = grove_version.protocol_version;
            let before =
                Known::trees_under_a_plain_delete(&db, transactions.block(), &batch, grove_version);
            let held = vec![path(&[b"p", b"filled"]), path(&[b"p", b"emptied"])];
            assert_eq!(before, held, "grove version {number}");
            transactions
                .apply(&batch, grove_version)
                .unwrap()
                .unwrap_or_else(|error| panic!("the batch on {number}: {error}"));
            let left = Known::left_a_record(&db, transactions.block(), before);
            assert_eq!(
                left,
                vec![path(&[b"p", b"filled"])],
                "grove version {number}"
            );
        }
    }

    /// A delete of a tree by a batch makes a place as a plain delete
    /// does where the tree keeps flat records, the reference read a
    /// keyed child under it before the batch, and still holds a record
    /// at or below the tree's path after it: the item of a child tree.
    /// It makes none for such a tree whose keyed child is an item, of
    /// which the reference keeps nothing, and none for a tree that
    /// keeps a Merk, whatever the tree holds.
    #[test]
    fn a_delete_of_a_tree_makes_a_place_where_the_reference_kept_a_record_below_flat_records() {
        let insert = |at: &[&[u8]], key: &[u8], element: Element| {
            Op::Write(Write::Insert {
                path: path(at),
                key: key.to_vec(),
                element,
            })
        };
        let put = |at: &[&[u8]], key: &[u8], element: Element| BatchOp::InsertOrReplace {
            path: path(at),
            key: key.to_vec(),
            element,
        };
        let delete_tree = |key: &[u8], tree_type: grovedb::TreeType| BatchOp::DeleteTree {
            path: path(&[b"p"]),
            key: key.to_vec(),
            tree_type,
        };
        // A batch below a tree that keeps flat records is taken on the
        // first three grove versions.
        for grove_version in GROVE_VERSIONS.iter().take(3) {
            let dir = scratch();
            let db: GroveDb<RocksDbEngine> =
                GroveDb::open_with_engine(dir.path()).expect("a database");
            let mut transactions = Transactions::new(&db);
            let mut apply = |op: &Op| {
                transactions
                    .apply(op, grove_version)
                    .unwrap()
                    .unwrap_or_else(|error| panic!("{op:?}: {error}"));
            };
            for op in [
                insert(&[], b"p", Element::empty_tree()),
                insert(&[b"p"], b"over a tree", Element::empty_mmr_tree()),
                Op::Batch(vec![
                    put(&[b"p", b"over a tree"], b"child", Element::empty_tree()),
                    put(
                        &[b"p", b"over a tree", b"child"],
                        b"below",
                        Element::new_item(vec![1]),
                    ),
                ]),
                insert(&[b"p"], b"over an item", Element::empty_mmr_tree()),
                insert(
                    &[b"p", b"over an item"],
                    b"child",
                    Element::new_item(vec![2]),
                ),
                insert(&[b"p"], b"merk", Element::empty_tree()),
                insert(&[b"p", b"merk"], b"child", Element::empty_tree()),
                Op::Commit,
            ] {
                apply(&op);
            }
            let number = grove_version.protocol_version;
            let block = transactions.block();
            let merk = Op::Batch(vec![delete_tree(b"merk", grovedb::TreeType::NormalTree)]);
            let none = Known::trees_under_a_plain_delete(&db, block, &merk, grove_version);
            assert_eq!(none, Vec::<Path>::new(), "grove version {number}");

            let batch = Op::Batch(vec![
                delete_tree(b"over a tree", grovedb::TreeType::MmrTree),
                delete_tree(b"over an item", grovedb::TreeType::MmrTree),
            ]);
            let before = Known::trees_under_a_plain_delete(&db, block, &batch, grove_version);
            let held = vec![
                path(&[b"p", b"over a tree"]),
                path(&[b"p", b"over an item"]),
            ];
            assert_eq!(before, held, "grove version {number}");
            let records = Known::records_below(&db, block, &before, grove_version);
            transactions
                .apply(&batch, grove_version)
                .unwrap()
                .unwrap_or_else(|error| panic!("the batch on {number}: {error}"));
            let block = transactions.block();
            let under = Known::left_a_record(&db, block, before.clone());
            assert_eq!(under, Vec::<Path>::new(), "grove version {number}");
            let below = Known::left_a_record_below(&db, block, &batch, before, &records);
            assert_eq!(
                below,
                vec![path(&[b"p", b"over a tree"])],
                "grove version {number}"
            );
            // A plain delete is no delete of a tree: its trees are those
            // of the look under the tree's own path.
            let plain = Op::Batch(vec![BatchOp::Delete {
                path: path(&[b"p"]),
                key: b"over a tree".to_vec(),
            }]);
            let none = Known::left_a_record_below(&db, block, &plain, held, &records);
            assert_eq!(none, Vec::<Path>::new(), "grove version {number}");
        }
    }

    /// An element put at the key of a child tree of a tree that keeps
    /// flat records is put over a tree that holds elements where a
    /// record is stored under the child tree's own path: the item below
    /// it. It is not at the key of a child tree that holds nothing, of
    /// a child that is an item, or of no child; and under a tree that
    /// keeps a Merk a child tree is asked as it was.
    #[test]
    fn an_element_put_at_the_key_of_a_child_tree_under_flat_records_is_over_a_tree_that_holds_a_record(
    ) {
        let insert = |at: &[&[u8]], key: &[u8], element: Element| {
            Op::Write(Write::Insert {
                path: path(at),
                key: key.to_vec(),
                element,
            })
        };
        let put = |at: &[&[u8]], key: &[u8], element: Element| BatchOp::InsertOrReplace {
            path: path(at),
            key: key.to_vec(),
            element,
        };
        let item = |n: u8| Element::new_item(vec![n]);
        // A batch below a tree that keeps flat records is taken on the
        // first three grove versions.
        for grove_version in GROVE_VERSIONS.iter().take(3) {
            let dir = scratch();
            let db: GroveDb<RocksDbEngine> =
                GroveDb::open_with_engine(dir.path()).expect("a database");
            let mut transactions = Transactions::new(&db);
            let mut apply = |op: &Op| {
                transactions
                    .apply(op, grove_version)
                    .unwrap()
                    .unwrap_or_else(|error| panic!("{op:?}: {error}"));
            };
            for op in [
                insert(&[], b"p", Element::empty_tree()),
                insert(&[b"p"], b"flat", Element::empty_mmr_tree()),
                Op::Batch(vec![
                    put(&[b"p", b"flat"], b"filled", Element::empty_tree()),
                    put(&[b"p", b"flat", b"filled"], b"below", item(1)),
                ]),
                insert(&[b"p", b"flat"], b"empty", Element::empty_tree()),
                insert(&[b"p", b"flat"], b"item", item(2)),
                insert(&[b"p"], b"merk", Element::empty_tree()),
                insert(&[b"p", b"merk"], b"filled", Element::empty_tree()),
                insert(&[b"p", b"merk", b"filled"], b"below", item(3)),
                insert(&[b"p", b"merk"], b"empty", Element::empty_tree()),
                Op::Commit,
            ] {
                apply(&op);
            }
            let number = grove_version.protocol_version;
            let block = transactions.block();
            let over = |at: &[&[u8]], key: &[u8]| {
                let direct = insert(at, key, item(9));
                let by_a_batch = Op::Batch(vec![put(at, key, item(9))]);
                let trees = Known::trees_under(&db, block, &direct, grove_version);
                let batched = Known::trees_under(&db, block, &by_a_batch, grove_version);
                assert_eq!(trees, batched, "{key:?} on grove version {number}");
                trees
            };
            let none = Vec::<Path>::new();
            let filled = vec![path(&[b"p", b"flat", b"filled"])];
            assert_eq!(over(&[b"p", b"flat"], b"filled"), filled, "on {number}");
            assert_eq!(over(&[b"p", b"flat"], b"empty"), none, "on {number}");
            assert_eq!(over(&[b"p", b"flat"], b"item"), none, "on {number}");
            assert_eq!(over(&[b"p", b"flat"], b"absent"), none, "on {number}");
            let filled = vec![path(&[b"p", b"merk", b"filled"])];
            assert_eq!(over(&[b"p", b"merk"], b"filled"), filled, "on {number}");
            assert_eq!(over(&[b"p", b"merk"], b"empty"), none, "on {number}");
        }
    }

    /// The delete that can leave the root-key record behind is one by
    /// `GroveDb::delete` at the root path, on a grove version up to the
    /// third, of a tree that holds an element.
    #[test]
    fn a_delete_at_the_root_path_of_a_tree_with_an_element_is_asked_on_versions_1_to_3() {
        let insert = |at: &[&[u8]], key: &[u8], element: Element| {
            Op::Write(Write::Insert {
                path: path(at),
                key: key.to_vec(),
                element,
            })
        };
        let delete = |at: &[&[u8]], key: &[u8]| {
            Op::Write(Write::Delete {
                path: path(at),
                key: key.to_vec(),
            })
        };
        for grove_version in GROVE_VERSIONS.iter() {
            let dir = scratch();
            let db: GroveDb<RocksDbEngine> =
                GroveDb::open_with_engine(dir.path()).expect("a database");
            let mut transactions = Transactions::new(&db);
            for op in [
                insert(&[], b"filled", Element::empty_tree()),
                insert(&[b"filled"], b"k", Element::new_item(vec![1])),
                insert(&[b"filled"], b"below", Element::empty_tree()),
                insert(&[b"filled", b"below"], b"k", Element::new_item(vec![1])),
                insert(&[], b"empty", Element::empty_tree()),
                insert(&[], b"item", Element::new_item(vec![1])),
                Op::Commit,
            ] {
                transactions
                    .apply(&op, grove_version)
                    .unwrap()
                    .unwrap_or_else(|error| panic!("{op:?}: {error}"));
            }
            let asked = |op: &Op| {
                Known::trees_under_a_root_delete(&db, transactions.block(), op, grove_version)
            };
            let kept = grove_version.protocol_version <= 3;
            assert_eq!(asked(&delete(&[], b"filled")), kept);
            let sectional = Op::Write(Write::SectionalDelete {
                path: Vec::new(),
                key: b"filled".to_vec(),
            });
            assert_eq!(asked(&sectional), kept);
            let in_a_batch = Op::Batch(vec![BatchOp::Delete {
                path: Vec::new(),
                key: b"filled".to_vec(),
            }]);
            for other in [
                delete(&[], b"empty"),
                delete(&[], b"item"),
                delete(&[], b"absent"),
                delete(&[b"filled"], b"below"),
                in_a_batch,
            ] {
                assert!(!asked(&other), "{other:?}");
            }
        }
    }

    /// An answer is of the family of the root-key record left behind
    /// where the case has such a delete, the reference took the
    /// operation, and the candidate refused it in the words of that
    /// refusal for the root Merk, whole.
    #[test]
    fn the_refusal_for_a_root_key_record_left_behind_is_matched_whole() {
        let root_merk = "0".repeat(64);
        let said = |merk: &str, record: &str, root: &str, rest: &str| {
            format!(
                "failed: not supported: lignindb: the root-key record of Merk {merk} {record}, \
                 and the root of that Merk is the node under the key {root}{rest}"
            )
        };
        let whole = REFUSAL_OF_A_ROOT_KEY_LEFT_BEHIND;
        for refusal in [
            said(&root_merk, "is absent", "62", whole),
            said(&root_merk, "names the key 61", "6263", whole),
            said(&root_merk, "names the key ", "62", whole),
        ] {
            assert!(refuses_for_the_root_key_left_behind(&refusal), "{refusal}");
        }
        let cut = &whole[..whole.len() - 1];
        for other in [
            // A record that names the root, and a key in uppercase.
            said(&root_merk, "names the key 62", "62", whole),
            said(&root_merk, "names the key ", "", whole),
            said(&root_merk, "names the key 6A", "62", whole),
            said(&root_merk, "is absent", "6B", whole),
            said(&"1".repeat(64), "is absent", "62", whole),
            said(&root_merk, "is absent", "62", cut),
            said(&root_merk, "is absent", "62", &format!("{whole} and more")),
            said(&root_merk, "is absent", "6", whole),
            said(&root_merk, "names the key 6", "62", whole),
            said(&root_merk, "names the key zz", "62", whole),
            said(&root_merk, "is gone", "62", whole),
            format!("first: {}", said(&root_merk, "is absent", "62", whole)),
            String::new(),
        ] {
            assert!(!refuses_for_the_root_key_left_behind(&other), "{other}");
        }

        let words = vec![said(&root_merk, "is absent", "62", whole)];
        let took = Outcome::Returned(Value::Nothing);
        let refused = Outcome::Failed("NotSupported".to_string());
        let family = Some(Family::RootKeyLeftBehind);
        let delete = Op::Write(Write::Delete {
            path: Vec::new(),
            key: b"t".to_vec(),
        });
        let put = Op::Write(Write::Insert {
            path: Vec::new(),
            key: b"n".to_vec(),
            element: Element::empty_tree(),
        });
        let batch = Op::Batch(vec![BatchOp::Delete {
            path: path(&[b"a"]),
            key: b"k".to_vec(),
        }]);
        let mut known = Known::default();
        let of = |known: &Known, op: &Op, was: &Outcome, is: &Outcome, said: &[String]| {
            known.family_of_root_key_refusal(op, was, is, said)
        };
        assert_eq!(of(&known, &put, &took, &refused, &words), None);
        known.took(&delete, Vec::new(), Vec::new(), true);
        assert_eq!(
            known.counts().histories,
            [0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(of(&known, &put, &took, &refused, &words), family);
        assert_eq!(of(&known, &batch, &took, &refused, &words), family);
        assert_eq!(of(&known, &delete, &took, &refused, &words), family);
        let corrupted = Outcome::Failed("CorruptedData".to_string());
        let other_words = vec!["failed: not supported: lignindb: something else".to_string()];
        assert_eq!(of(&known, &put, &refused, &refused, &words), None);
        assert_eq!(of(&known, &put, &took, &corrupted, &words), None);
        assert_eq!(of(&known, &put, &took, &took, &words), None);
        assert_eq!(of(&known, &put, &took, &refused, &other_words), None);
        assert_eq!(of(&known, &put, &took, &refused, &[]), None);
        // The refusal of an operation that writes no element is of no
        // family: a read, a step on the transaction, a commit, a write
        // of an aux record.
        let read = Read::Get {
            path: Vec::new(),
            key: b"a".to_vec(),
        };
        for other in [
            Op::Read(read.clone()),
            Op::Transaction(TransactionOp::BlockRead(read)),
            Op::Transaction(TransactionOp::SetSavepoint),
            Op::Commit,
            Op::Write(Write::PutAux {
                key: b"k".to_vec(),
                value: vec![1],
            }),
        ] {
            assert_eq!(
                of(&known, &other, &took, &refused, &words),
                None,
                "{other:?}"
            );
        }
        // A write that both took and that left the root hash as it was,
        // and a step that is no write of elements, leave it; a write
        // that both took and that changed the root hash ends it, a
        // conditional insert that wrote among them, though the case
        // stays counted; and another such delete begins it again.
        known.wrote(&batch, false);
        known.wrote(&Op::Transaction(TransactionOp::Rollback), true);
        known.wrote(&Op::Commit, true);
        assert_eq!(of(&known, &put, &took, &refused, &words), family);
        let conditional = Op::Write(Write::InsertIfNotExists {
            path: Vec::new(),
            key: b"vacant".to_vec(),
            element: Element::empty_tree(),
            return_existing: false,
        });
        known.wrote(&conditional, true);
        assert_eq!(of(&known, &put, &took, &refused, &words), None);
        known.took(&delete, Vec::new(), Vec::new(), true);
        assert_eq!(of(&known, &put, &took, &refused, &words), family);
        known.wrote(&put, true);
        assert_eq!(of(&known, &put, &took, &refused, &words), None);
        assert_eq!(
            known.counts().histories,
            [0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
        known.took(&delete, Vec::new(), Vec::new(), true);
        assert_eq!(of(&known, &put, &took, &refused, &words), family);
        // It is of an answer alone: no path is of it.
        assert_eq!(known.family(&[]), None);
        known.ended_at(Family::RootKeyLeftBehind, 9);
        assert_eq!(
            known.counts().answers,
            [0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
    }

    /// A cost is of the family of a plain delete of a tree made again
    /// where the batch removes such a tree, the engines differ in the
    /// cost alone, and the costs differ in the seeks, the bytes loaded
    /// and the hash calls alone, the reference's the larger, its hash
    /// calls by no more than the trees that keep a Merk among the
    /// records it alone holds. Without any one of these it is of no
    /// family.
    #[test]
    fn a_cost_is_of_the_family_by_the_seeks_the_bytes_loaded_and_the_subtrees_opened() {
        let step = |seeks: u32, loaded: u64, hashes: u32, removed: u32| {
            Step {
            cost: OperationCost {
                seek_count: seeks,
                storage_loaded_bytes: loaded,
                hash_node_calls: hashes,
                storage_cost: grovedb_costs::storage_cost::StorageCost {
                    added_bytes: 0,
                    replaced_bytes: 75,
                    removed_bytes:
                        grovedb_costs::storage_cost::removal::StorageRemovedBytes::BasicStorageRemoval(
                            removed,
                        ),
                },
                ..OperationCost::default()
            },
            outcome: Outcome::Returned(Value::Nothing),
            root_hash: Some([1; 32]),
            proof: None,
        }
        };
        let kept = KeptBelow {
            trees: vec![path(&[b"p", b"t"])],
            path_hashes: 0,
            opened: Vec::new(),
        };
        let family = Some(Family::KeptRecordsCost);
        let cost = [Part::Cost];
        let is = step(10, 966, 8, 142);
        for was in [
            step(11, 1147, 8, 142),
            step(11, 966, 8, 142),
            step(10, 967, 8, 142),
        ] {
            assert_eq!(Known::family_of_cost(&kept, &was, &is, &cost, true), family);
        }
        let was = step(11, 1147, 8, 142);
        // No such tree, another part, another field of the cost, and a
        // candidate that was charged more.
        let none = KeptBelow::default();
        assert_eq!(Known::family_of_cost(&none, &was, &is, &cost, true), None);
        // A hash call for each subtree that the reference alone opens:
        // one more than those, and fewer than the candidate's, are of
        // no family.
        let two = KeptBelow {
            path_hashes: 2,
            ..kept.clone()
        };
        for hashes in [8, 9, 10] {
            let was = step(12, 1400, hashes, 142);
            assert_eq!(Known::family_of_cost(&two, &was, &is, &cost, true), family);
        }
        for hashes in [7, 11] {
            let was = step(12, 1400, hashes, 142);
            assert_eq!(Known::family_of_cost(&two, &was, &is, &cost, true), None);
        }
        let hashes_alone = step(10, 966, 9, 142);
        assert_eq!(
            Known::family_of_cost(&two, &hashes_alone, &is, &cost, true),
            family
        );
        let parts = [Part::Cost, Part::RootHash];
        assert_eq!(Known::family_of_cost(&kept, &was, &is, &parts, true), None);
        assert_eq!(
            Known::family_of_cost(&kept, &was, &is, &[Part::Result], true),
            None
        );
        for other in [step(11, 1147, 9, 142), step(11, 1147, 8, 215)] {
            assert_eq!(Known::family_of_cost(&kept, &other, &is, &cost, true), None);
        }
        for less in [step(9, 1147, 8, 142), step(11, 900, 8, 142)] {
            assert_eq!(Known::family_of_cost(&kept, &less, &is, &cost, true), None);
        }
        // A batch that both engines refuse with the same error, after
        // the look through the tree, is of the family; one that they
        // refuse with different errors, or of which that is not known,
        // is of none.
        let refused = |mut step: Step, error: &str| {
            step.outcome = Outcome::Failed(error.to_string());
            step
        };
        let invalid = "InvalidPath";
        let (was_refused, is_refused) =
            (refused(was.clone(), invalid), refused(is.clone(), invalid));
        let of = Known::family_of_cost;
        assert_eq!(of(&kept, &was_refused, &is_refused, &cost, true), family);
        assert_eq!(of(&kept, &was_refused, &is_refused, &cost, false), None);
        let otherwise = refused(is.clone(), "PathKeyNotFound");
        assert_eq!(of(&kept, &was_refused, &otherwise, &cost, true), None);
        assert_eq!(of(&kept, &was_refused, &is, &cost, true), None);
        assert_eq!(of(&kept, &was, &is_refused, &cost, true), None);
        // The trees that a refused batch looked through: plain deletes
        // alone, both refusals in GroveDB's words for no element above
        // the subtree of an operation that is listed after the removal.
        let delete = |at: &[&[u8]], key: &[u8]| BatchOp::Delete {
            path: path(at),
            key: key.to_vec(),
        };
        let words = |at: &str, key: &str| {
            let text = "failed: invalid path: could not get key for parent of subtree for batch";
            vec![format!("{text} at path [{at}] for key {key}")]
        };
        let never = words("p", "never");
        let after = Op::Batch(vec![delete(&[b"p"], b"t"), delete(&[b"p", b"never"], &[1])]);
        let known = Known::default();
        let looked = |op: &Op, kept: &KeptBelow, was: &[String], is: &[String]| {
            known.refused_after_the_look(op, kept, was, is)
        };
        assert_eq!(looked(&after, &kept, &never, &never), Some(kept.clone()));
        // Refused before the removal; in different words, in other
        // words, or with a remark on one side alone; with no such tree;
        // with a put in the batch; and a batch of another kind.
        let before = Op::Batch(vec![delete(&[b"p", b"never"], &[1]), delete(&[b"p"], b"t")]);
        assert_eq!(looked(&before, &kept, &never, &never), None);
        // Refused while it applied, for a tree that it modifies and
        // deletes: both refusals in GroveDB's words for that, wherever
        // the removal is listed. One refusal in those words is none.
        let applying = vec![format!(
            "failed: invalid batch operation error: {MODIFIES_A_TREE_IT_DELETES}"
        )];
        let both = |op: &Op| looked(op, &kept, &applying, &applying);
        assert_eq!(both(&after), Some(kept.clone()));
        assert_eq!(both(&before), Some(kept.clone()));
        assert_eq!(looked(&after, &kept, &applying, &never), None);
        assert_eq!(looked(&before, &kept, &never, &applying), None);
        assert_eq!(
            looked(&after, &KeptBelow::default(), &applying, &applying),
            None
        );
        let two = KeptBelow {
            trees: vec![path(&[b"p", b"t"]), path(&[b"p", b"u"])],
            path_hashes: 0,
            opened: Vec::new(),
        };
        let between = Op::Batch(vec![
            delete(&[b"p"], b"t"),
            delete(&[b"p", b"never"], &[1]),
            delete(&[b"p"], b"u"),
        ]);
        // Refused at an operation between two removals: the batch
        // looked through the first of the trees, and that one alone
        // counts, with the paths under its records.
        assert_eq!(looked(&between, &two, &never, &never), Some(kept.clone()));
        assert_eq!(looked(&between, &kept, &never, &never), Some(kept.clone()));
        let record = |subtree: &[&[u8]], key: &[u8]| (path(subtree), key.to_vec());
        let with_paths = KeptBelow {
            trees: two.trees.clone(),
            path_hashes: 3,
            opened: vec![
                (path(&[b"p", b"t"]), record(&[b"p", b"t"], &[1]), 1),
                (path(&[b"p", b"u"]), record(&[b"p", b"u"], &[1]), 2),
            ],
        };
        let first = looked(&between, &with_paths, &never, &never).expect("the first tree");
        assert_eq!(first.trees, [path(&[b"p", b"t"])]);
        assert_eq!(first.path_hashes, 1);
        assert_eq!(first.opened, with_paths.opened[..1]);
        let after_both = Op::Batch(vec![
            delete(&[b"p"], b"t"),
            delete(&[b"p"], b"u"),
            delete(&[b"p", b"never"], &[1]),
        ]);
        let both = looked(&after_both, &with_paths, &never, &never);
        assert_eq!(both, Some(with_paths.clone()));
        // A record at or below two trees that the batch looked through
        // counts once.
        let below_both = KeptBelow {
            trees: vec![path(&[b"p"]), path(&[b"p", b"t"])],
            path_hashes: 1,
            opened: vec![
                (path(&[b"p"]), record(&[b"p", b"t"], &[1]), 1),
                (path(&[b"p", b"t"]), record(&[b"p", b"t"], &[1]), 1),
            ],
        };
        let nested = Op::Batch(vec![
            delete(&[], b"p"),
            delete(&[b"p"], b"t"),
            delete(&[b"q", b"never"], &[1]),
        ]);
        let never_in_q = words("q", "never");
        let both = known.refused_after_the_look(&nested, &below_both, &never_in_q, &never_in_q);
        assert_eq!(both, Some(below_both.clone()));
        let elsewhere = words("p/t", "0x01");
        assert_eq!(looked(&after, &kept, &never, &elsewhere), None);
        assert_eq!(looked(&after, &kept, &elsewhere, &elsewhere), None);
        assert_eq!(looked(&after, &kept, &never, &[]), None);
        assert_eq!(looked(&after, &KeptBelow::default(), &never, &never), None);
        let with_a_put = Op::Batch(vec![
            delete(&[b"p"], b"t"),
            delete(&[b"p", b"never"], &[1]),
            BatchOp::InsertOrReplace {
                path: path(&[b"p"]),
                key: b"x".to_vec(),
                element: Element::new_item(vec![1]),
            },
        ]);
        assert_eq!(looked(&with_a_put, &kept, &never, &never), None);
        let flags = Op::FlagsBatch(vec![delete(&[b"p"], b"t"), delete(&[b"p", b"never"], &[1])]);
        assert_eq!(looked(&flags, &kept, &never, &never), None);
        // And a case that has met an element with backward references.
        let mut met = Known::default();
        let item = Element::new_item_allowing_bidirectional_references(vec![1]);
        let carries = Op::Write(Write::Insert {
            path: path(&[b"p"]),
            key: b"j".to_vec(),
            element: item,
        });
        met.forgets(&carries, Answer::Refused, false);
        assert_eq!(
            met.refused_after_the_look(&after, &kept, &never, &never),
            None
        );
        let mut known = Known::default();
        known.passed_an_answer(Family::KeptRecordsCost, 5);
        assert_eq!(
            known.counts().histories,
            [0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(
            known.counts().answers,
            [0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
        known.passed_an_answer(Family::BelowPlainDelete, 5);
        assert_eq!(
            known.counts().histories,
            [0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(
            known.counts().answers,
            [0, 0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
    }

    /// A refusal is of the family of a write that both engines refuse
    /// below a plain delete where the operation writes elements into a
    /// subtree at or below such a place, both engines failed, and they
    /// differ in the cost or the error alone. Without any one of these
    /// it is of no family.
    #[test]
    fn a_write_that_both_engines_refuse_below_a_plain_delete_is_of_its_family() {
        let delete = Op::Batch(vec![BatchOp::Delete {
            path: path(&[b"p"]),
            key: b"t".to_vec(),
        }]);
        let mut known = Known::default();
        known.took(&delete, Vec::new(), vec![path(&[b"p", b"t"])], false);
        let put = |at: &[&[u8]], key: &[u8]| BatchOp::InsertOrReplace {
            path: path(at),
            key: key.to_vec(),
            element: Element::new_item(vec![1]),
        };
        let below = Op::Batch(vec![put(&[b"p", b"t", &[1]], b"k")]);
        let invalid = Outcome::Failed("InvalidPath".to_string());
        let not_found = Outcome::Failed("PathKeyNotFound".to_string());
        let took = Outcome::Returned(Value::Nothing);
        let family = Some(Family::RefusedBelowPlainDelete);
        let of = |op: &Op, was: &Outcome, is: &Outcome, parts: &[Part]| {
            known.family_of_refused_write(op, was, is, parts, true, &AtALeftRecord::default())
        };
        assert_eq!(of(&below, &invalid, &invalid, &[Part::Cost]), family);
        let both = [Part::Cost, Part::Error];
        assert_eq!(of(&below, &not_found, &invalid, &both), family);
        assert_eq!(of(&below, &not_found, &invalid, &[Part::Error]), family);
        // Into the tree's own subtree, by a direct write, and by a
        // batch that also writes into the subtree the tree was in.
        let direct = Op::Write(Write::Insert {
            path: path(&[b"p", b"t"]),
            key: vec![1],
            element: Element::empty_sum_tree(),
        });
        let mixed = Op::Batch(vec![put(&[b"p"], b"x"), put(&[b"p", b"t"], &[1])]);
        let partial = Op::PartialBatch(PartialBatch {
            ops: vec![put(&[b"p", b"t"], &[1])],
            add_on: Vec::new(),
            pause_height: None,
        });
        for op in [&direct, &mixed, &partial] {
            assert_eq!(of(op, &invalid, &invalid, &[Part::Cost]), family, "{op:?}");
        }
        // One engine took it; the root hash differs too; nothing
        // differs; a write into the tree above, of the removed tree's
        // own key; a write elsewhere; a read; an operation that a
        // partial batch's caller adds.
        assert_eq!(of(&below, &took, &invalid, &[Part::Error]), None);
        assert_eq!(of(&below, &invalid, &took, &[Part::Error]), None);
        let with_the_root = [Part::Cost, Part::RootHash];
        assert_eq!(of(&below, &invalid, &invalid, &with_the_root), None);
        assert_eq!(of(&below, &invalid, &invalid, &[]), None);
        let above = Op::Batch(vec![put(&[b"p"], b"t")]);
        let elsewhere = Op::Batch(vec![put(&[b"q", b"t"], b"k")]);
        // A batch that also writes into another subtree: its refusal
        // may be of that one. And a root hash that changed on an engine.
        let beside = Op::Batch(vec![put(&[b"q"], b"k"), put(&[b"p", b"t"], &[1])]);
        assert_eq!(of(&beside, &invalid, &invalid, &[Part::Cost]), None);
        let changed = known.family_of_refused_write(
            &below,
            &invalid,
            &invalid,
            &[Part::Cost],
            false,
            &AtALeftRecord::default(),
        );
        assert_eq!(changed, None);
        let read = Op::Read(Read::HasRaw {
            path: path(&[b"p", b"t"]),
            key: vec![1],
        });
        let added = Op::PartialBatch(PartialBatch {
            ops: vec![put(&[b"q"], b"k")],
            add_on: vec![put(&[b"p", b"t"], &[1])],
            pause_height: None,
        });
        // And a partial batch whose caller adds a write elsewhere: how
        // far a refused batch came is not known.
        let adds_elsewhere = Op::PartialBatch(PartialBatch {
            ops: vec![put(&[b"p", b"t"], &[1])],
            add_on: vec![put(&[b"q"], b"k")],
            pause_height: None,
        });
        for op in [&above, &elsewhere, &read, &added, &adds_elsewhere] {
            assert_eq!(of(op, &invalid, &invalid, &[Part::Cost]), None, "{op:?}");
        }
        // A batch of plain deletes that also writes elsewhere is of
        // the family where its deepest subtree is under a record that
        // a plain delete left, the candidate's refusal names that
        // subtree in GroveDB's words and the reference's a shallower
        // path of the batch, and the reference read more.
        let delete = |at: &[&[u8]], key: &[u8]| BatchOp::Delete {
            path: path(at),
            key: key.to_vec(),
        };
        let mixed = Op::Batch(vec![
            delete(&[b"p", b"never"], &[1]),
            delete(&[b"p", b"t", &[1]], b"k"),
        ]);
        let left = vec![(path(&[b"p", b"t", &[1]]), true)];
        let words = |at: &str, key: &str| {
            let text = "failed: invalid path: could not get key for parent of subtree for batch";
            vec![format!("{text} at path [{at}] for key {key}")]
        };
        let (at_the_record, further_on) = (words("p/t", "0x01"), words("p", "never"));
        let cost = [Part::Cost];
        let at = AtALeftRecord {
            subtrees: &left,
            reference_said: &further_on,
            candidate_said: &at_the_record,
            reference_read_more: true,
            in_the_order_listed: false,
        };
        let (was, is) = (&invalid, &invalid);
        let of_left = |op: &Op, was: &Outcome, is: &Outcome, at: &AtALeftRecord| {
            known.family_of_refused_write(op, was, is, &cost, true, at)
        };
        assert_eq!(of_left(&mixed, was, is, &at), family);
        // Not with another error on either side, where one engine took
        // it, with a root hash that changed, or where the reference
        // was not charged for reading more.
        assert_eq!(of_left(&mixed, &not_found, is, &at), None);
        assert_eq!(of_left(&mixed, was, &not_found, &at), None);
        assert_eq!(of_left(&mixed, &took, is, &at), None);
        let changed = known.family_of_refused_write(&mixed, was, is, &cost, false, &at);
        assert_eq!(changed, None);
        let read_no_more = AtALeftRecord {
            reference_read_more: false,
            ..at
        };
        assert_eq!(of_left(&mixed, was, is, &read_no_more), None);
        // Not with no such subtree, in other words on either side,
        // where the reference refused at the same subtree or at none
        // that the batch opens, or at one that is as deep and comes
        // before it in the order of paths.
        let none = AtALeftRecord {
            subtrees: &[],
            ..at
        };
        assert_eq!(of_left(&mixed, was, is, &none), None);
        let other = words("p/t", "0x02");
        for (reference_said, candidate_said) in [
            (&further_on, &other),
            (&other, &at_the_record),
            (&at_the_record, &at_the_record),
            (&words("q", "never"), &at_the_record),
        ] {
            let said = AtALeftRecord {
                reference_said,
                candidate_said,
                ..at
            };
            assert_eq!(of_left(&mixed, was, is, &said), None, "{said:?}");
        }
        let as_deep = Op::Batch(vec![
            delete(&[b"p", b"never", &[2]], &[1]),
            delete(&[b"p", b"t", &[1]], b"k"),
        ]);
        let at_as_deep = AtALeftRecord {
            reference_said: &words("p/never", "0x02"),
            ..at
        };
        assert_eq!(of_left(&as_deep, was, is, &at_as_deep), None);
        // At one that is as deep and comes after it in the order of
        // paths, the batch came to it afterwards: of the family, in
        // whichever order the batch lists the two.
        let later = [
            delete(&[b"p", b"t", &[1]], b"k"),
            delete(&[b"p", b"u", &[2]], &[1]),
        ];
        let at_later = AtALeftRecord {
            reference_said: &words("p/u", "0x02"),
            ..at
        };
        for listed in [[0, 1], [1, 0]] {
            let batch = Op::Batch(listed.map(|at| later[at].clone()).to_vec());
            assert_eq!(of_left(&batch, was, is, &at_later), family, "{listed:?}");
            let read_no_more = AtALeftRecord {
                reference_read_more: false,
                ..at_later
            };
            assert_eq!(of_left(&batch, was, is, &read_no_more), None, "{listed:?}");
        }
        // A deeper one comes before it.
        let deeper = Op::Batch(vec![
            delete(&[b"p", b"t", &[1]], b"k"),
            delete(&[b"p", b"u", &[2], &[3]], &[1]),
        ]);
        let at_deeper = AtALeftRecord {
            reference_said: &words("p/u/0x02", "0x03"),
            ..at
        };
        assert_eq!(of_left(&deeper, was, is, &at_deeper), None);
        // From grove version 4 on the order is the one listed: the
        // reference's refusal is for the subtree of an operation that
        // is listed after the one into the kept subtree, whatever its
        // depth; not for one listed before it.
        let listed = AtALeftRecord {
            in_the_order_listed: true,
            ..at
        };
        let kept_first = Op::Batch(vec![
            delete(&[b"p", b"t", &[1]], b"k"),
            delete(&[b"p", b"never"], &[1]),
        ]);
        assert_eq!(of_left(&kept_first, was, is, &listed), family);
        assert_eq!(of_left(&mixed, was, is, &listed), None);
        let listed_as_deep = AtALeftRecord {
            in_the_order_listed: true,
            ..at_as_deep
        };
        let as_deep_kept_first = Op::Batch(vec![
            delete(&[b"p", b"t", &[1]], b"k"),
            delete(&[b"p", b"never", &[2]], &[1]),
        ]);
        assert_eq!(
            of_left(&as_deep_kept_first, was, is, &listed_as_deep),
            family
        );
        assert_eq!(of_left(&as_deep, was, is, &listed_as_deep), None);
        // A tree under the one key `p/t` prints as the tree `t` in
        // `p` does: a batch that writes into both says nothing by
        // those words, also where both are under such a record.
        let reads_alike = Op::Batch(vec![
            delete(&[b"p", b"never"], &[1]),
            delete(&[b"p/t", &[1]], b"k"),
            delete(&[b"p", b"t", &[1]], b"k"),
        ]);
        assert_eq!(of_left(&reads_alike, was, is, &at), None);
        let both = vec![
            (path(&[b"p/t", &[1]]), true),
            (path(&[b"p", b"t", &[1]]), true),
        ];
        let at_both = AtALeftRecord {
            subtrees: &both,
            ..at
        };
        assert_eq!(of_left(&reads_alike, was, is, &at_both), None);
        // A record that the reference holds as an element that is no
        // tree: the reference refuses there with `CorruptedPath`, in
        // GroveDB's words for a parent that is no tree, whatever it was
        // charged and in either order of opens. Not with `InvalidPath`
        // from the reference, other words on either side, another
        // answer of the candidate, or a record held as a tree.
        let at_an_item = vec![(path(&[b"p", b"t", &[1]]), false)];
        let no_tree = vec![PARENT_IS_NO_TREE.to_string()];
        let corrupted = Outcome::Failed("CorruptedPath".to_string());
        let item = AtALeftRecord {
            subtrees: &at_an_item,
            reference_said: &no_tree,
            reference_read_more: false,
            ..at
        };
        assert_eq!(of_left(&mixed, &corrupted, is, &item), family);
        let item_listed = AtALeftRecord {
            in_the_order_listed: true,
            ..item
        };
        assert_eq!(of_left(&mixed, &corrupted, is, &item_listed), family);
        assert_eq!(of_left(&mixed, was, is, &item), None);
        assert_eq!(of_left(&mixed, &corrupted, &not_found, &item), None);
        let item_other_words = AtALeftRecord {
            reference_said: &further_on,
            ..item
        };
        assert_eq!(of_left(&mixed, &corrupted, is, &item_other_words), None);
        let item_elsewhere = AtALeftRecord {
            candidate_said: &other,
            ..item
        };
        assert_eq!(of_left(&mixed, &corrupted, is, &item_elsewhere), None);
        let tree_with_those_words = AtALeftRecord {
            reference_said: &no_tree,
            ..at
        };
        let tree_refused_so = of_left(&mixed, &corrupted, is, &tree_with_those_words);
        assert_eq!(tree_refused_so, None);
        // A case with no such place.
        let none = Known::default();
        let parts = [Part::Cost];
        assert_eq!(
            none.family_of_refused_write(&below, was, is, &parts, true, &AtALeftRecord::default()),
            None
        );
        known.passed_an_answer(Family::RefusedBelowPlainDelete, 3);
        assert_eq!(
            known.counts().histories,
            [0, 0, 0, 0, 0, 0, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(
            known.counts().answers,
            [0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
        assert!(known.counts().passed_over());
    }

    /// A write is of the family of a write that RocksDB alone takes
    /// where the reference took it, the candidate refused it with
    /// `InvalidPath`, and the refusal is about a subtree that only a
    /// record a plain delete left names: of a direct insert the subtree
    /// it writes into, of a batch one that the candidate names in
    /// GroveDB's words for a path whose element it cannot read.
    #[test]
    fn a_write_that_the_reference_alone_takes_is_of_its_family_by_the_subtree_and_the_refusal() {
        let held = path(&[b"removed", b"t", &[1]]);
        let subtrees = vec![held.clone()];
        let took = Outcome::Returned(Value::Nothing);
        let invalid = Outcome::Failed("InvalidPath".to_string());
        let family = Some(Family::TakenBelowPlainDelete);
        let put = |at: &Path, key: &[u8]| BatchOp::InsertOrReplace {
            path: at.clone(),
            key: key.to_vec(),
            element: Element::new_item(vec![1]),
        };
        let elsewhere = path(&[b"q"]);
        let batch = Op::Batch(vec![put(&elsewhere, b"k"), put(&held, b"k")]);
        let flags = Op::FlagsBatch(vec![put(&held, b"k")]);
        let direct = Op::Write(Write::Insert {
            path: held.clone(),
            key: b"k".to_vec(),
            element: Element::new_item(vec![1]),
        });
        // GroveDB's words, with the path and the key as it prints them.
        let words = "failed: invalid path: could not get key for parent of subtree for batch at \
                     path [removed/t] for key 0x01";
        assert_eq!(refuses_for_no_element_above(&held[..2], &[1]), words);
        let said = vec!["a remark".to_string(), words.to_string()];
        let of = |op: &Op, named: &[Path], was: &Outcome, is: &Outcome, said: &[String]| {
            Known::family_of_taken_write(op, named, was, is, said)
        };
        for op in [&batch, &flags] {
            assert_eq!(of(op, &subtrees, &took, &invalid, &said), family, "{op:?}");
            // A refusal in other words, or about another path or key.
            assert_eq!(of(op, &subtrees, &took, &invalid, &[]), None, "{op:?}");
            let about_another = [
                words.replace("[removed/t]", "[q]"),
                words.replace("0x01", "0x02"),
                words.replace("for batch", "for a batch"),
                format!("{words} "),
            ];
            for other in about_another {
                assert_eq!(of(op, &subtrees, &took, &invalid, &[other]), None);
            }
        }
        // A batch that also writes into a subtree whose path prints as
        // that of the kept one does: its words say nothing.
        // And neither do those of one that writes below a key which
        // prints as the key `01` does.
        for alike in [
            path(&[b"removed/t", &[1]]),
            path(&[b"removed", b"t", b"0x01"]),
        ] {
            let reads_alike = Op::Batch(vec![put(&alike, b"k"), put(&held, b"k")]);
            assert_eq!(of(&reads_alike, &subtrees, &took, &invalid, &said), None);
            // Also where both are subtrees that a kept record names.
            let both = vec![alike.clone(), held.clone()];
            assert_eq!(of(&reads_alike, &both, &took, &invalid, &said), None);
        }
        // A direct insert writes into one subtree: its refusal is about
        // that one, in whatever words.
        assert_eq!(of(&direct, &subtrees, &took, &invalid, &[]), family);
        let into_another = Op::Write(Write::Insert {
            path: elsewhere.clone(),
            key: b"k".to_vec(),
            element: Element::new_item(vec![1]),
        });
        assert_eq!(of(&into_another, &subtrees, &took, &invalid, &said), None);
        // No such subtree, another error, both refused, the candidate
        // alone took it, both took it, and an operation of another
        // kind.
        assert_eq!(of(&batch, &[], &took, &invalid, &said), None);
        assert_eq!(of(&direct, &[], &took, &invalid, &said), None);
        let other = Outcome::Failed("PathKeyNotFound".to_string());
        assert_eq!(of(&batch, &subtrees, &took, &other, &said), None);
        assert_eq!(of(&batch, &subtrees, &invalid, &invalid, &said), None);
        assert_eq!(of(&batch, &subtrees, &invalid, &took, &said), None);
        assert_eq!(of(&batch, &subtrees, &took, &took, &said), None);
        let partial = Op::PartialBatch(PartialBatch {
            ops: vec![put(&held, b"k")],
            add_on: Vec::new(),
            pause_height: None,
        });
        assert_eq!(of(&partial, &subtrees, &took, &invalid, &said), None);
        assert!(Family::TakenBelowPlainDelete.ends_a_case());
        let mut known = Known::default();
        known.ended_at(Family::TakenBelowPlainDelete, 4);
        assert_eq!(
            known.counts().histories,
            [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(
            known.counts().answers,
            [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0]
        );
        assert!(!known.counts().passed_over());
    }

    /// The subtrees a write goes into that count for a write the
    /// reference alone takes: each at or below a place of a plain
    /// delete, under a key whose record the reference held below the
    /// tree before the delete, which the case has not forgotten since,
    /// which the reference holds and the candidate does not, in a
    /// direct insert or a batch. And what makes a case forget a record.
    #[test]
    fn a_subtree_counts_where_only_a_record_that_a_plain_delete_left_names_it() {
        let insert = |at: &[&[u8]], key: &[u8], element: Element| {
            Op::Write(Write::Insert {
                path: path(at),
                key: key.to_vec(),
                element,
            })
        };
        let put = |at: &[&[u8]], key: &[u8]| {
            Op::Batch(vec![BatchOp::InsertOrReplace {
                path: path(at),
                key: key.to_vec(),
                element: Element::new_item(vec![1]),
            }])
        };
        let delete = Op::Batch(vec![BatchOp::Delete {
            path: path(&[b"p"]),
            key: b"t".to_vec(),
        }]);
        let delete_tree = Op::Batch(vec![BatchOp::DeleteTree {
            path: path(&[b"p"]),
            key: b"t".to_vec(),
            tree_type: grovedb::TreeType::NormalTree,
        }]);
        for grove_version in GROVE_VERSIONS.iter() {
            let dirs = [scratch(), scratch()];
            let open = |dir: &tempfile::TempDir| -> GroveDb<RocksDbEngine> {
                GroveDb::open_with_engine(dir.path()).expect("a database")
            };
            let (reference, candidate) = (open(&dirs[0]), open(&dirs[1]));
            let mut on_reference = Transactions::new(&reference);
            let mut on_candidate = Transactions::new(&candidate);
            // `t` with a sum tree `held`, removed, by a plain delete on
            // the reference, which keeps `held`, and with what it holds
            // on the candidate; then made again with another key.
            let sum_tree = Element::empty_sum_tree;
            let ops = [
                (insert(&[], b"p", Element::empty_tree()), None),
                (insert(&[b"p"], b"t", Element::empty_tree()), None),
                (insert(&[b"p", b"t"], b"held", sum_tree()), None),
                (insert(&[b"p"], b"u", Element::empty_tree()), None),
                (insert(&[b"p"], b"a", Element::empty_tree()), None),
                (insert(&[b"p", b"a"], b"x", sum_tree()), None),
                (
                    insert(&[b"p", b"a"], b"i", Element::new_item(vec![1])),
                    None,
                ),
                (Op::Commit, None),
                (delete.clone(), Some(delete_tree.clone())),
                (Op::Commit, None),
                (insert(&[b"p"], b"t", Element::empty_tree()), None),
                (insert(&[b"p", b"t"], b"other", sum_tree()), None),
                (Op::Commit, None),
            ];
            for (op, on_the_candidate) in ops {
                let other = on_the_candidate.unwrap_or_else(|| op.clone());
                for (transactions, op) in [(&mut on_reference, &op), (&mut on_candidate, &other)] {
                    transactions
                        .apply(op, grove_version)
                        .unwrap()
                        .unwrap_or_else(|error| panic!("{op:?}: {error}"));
                }
            }
            // A tree `fresh` that the reference alone holds in the tree
            // made again, as if the candidate had lost it: no record
            // that the plain delete left.
            let fresh = insert(&[b"p", b"t"], b"fresh", sum_tree());
            on_reference
                .apply(&fresh, grove_version)
                .unwrap()
                .unwrap_or_else(|error| panic!("{fresh:?}: {error}"));
            let held = (path(&[b"p", b"t"]), b"held".to_vec());
            let mut known = Known::default();
            known.took(&delete, Vec::new(), vec![path(&[b"p", b"t"])], false);
            // The places alone, with no record of the history: nothing.
            let asked_of = |known: &Known, op: &Op| {
                known.named_by_a_kept_record_alone(
                    (&reference, on_reference.block()),
                    (&candidate, on_candidate.block()),
                    op,
                    grove_version,
                )
            };
            assert!(asked_of(&known, &put(&[b"p", b"t", b"held"], b"k")).is_empty());
            // A record outside the places is none that a delete left.
            known.left_records(vec![held.clone(), (path(&[b"p", b"u"]), b"held".to_vec())]);
            assert_eq!(known.left_records.len(), 1);
            let asked = |op: &Op| asked_of(&known, op);
            assert!(asked(&put(&[b"p", b"t", b"fresh"], b"k")).is_empty());
            // Both read the new tree and its sum tree `other`: nothing.
            assert!(asked(&put(&[b"p", b"t"], b"k")).is_empty());
            assert!(asked(&put(&[b"p", b"t", b"other"], b"k")).is_empty());
            // The subtree under the key whose record the reference kept.
            let kept = path(&[b"p", b"t", b"held"]);
            assert_eq!(asked(&put(&[b"p", b"t", b"held"], b"k")), [kept]);
            // Under a key that holds no element and no kept record,
            // outside the place, a read, and a case with no place.
            assert!(asked(&put(&[b"p", b"t", b"absent"], b"k")).is_empty());
            assert!(asked(&put(&[b"p", b"u", b"held"], b"k")).is_empty());
            let read = Op::Read(Read::HasRaw {
                path: path(&[b"p", b"t", b"held"]),
                key: b"k".to_vec(),
            });
            assert!(asked(&read).is_empty());
            let none = Known::default().named_by_a_kept_record_alone(
                (&reference, on_reference.block()),
                (&candidate, on_candidate.block()),
                &put(&[b"p", b"t", b"held"], b"k"),
                grove_version,
            );
            assert!(none.is_empty());
            // A direct insert counts as a whole batch does; a batch
            // that also writes into a subtree both engines read, and a
            // partial batch, have none.
            let batch_op = |at: &[&[u8]], key: &[u8]| BatchOp::InsertOrReplace {
                path: path(at),
                key: key.to_vec(),
                element: Element::new_item(vec![1]),
            };
            let direct = insert(&[b"p", b"t", b"held"], b"k", Element::new_item(vec![1]));
            assert_eq!(asked(&direct), [path(&[b"p", b"t", b"held"])]);
            let twice = Op::FlagsBatch(vec![
                batch_op(&[b"p", b"t", b"held"], b"k"),
                batch_op(&[b"p", b"t", b"held"], b"l"),
            ]);
            assert_eq!(asked(&twice), [path(&[b"p", b"t", b"held"])]);
            // Of a batch that also writes into a subtree both engines
            // read, the one subtree: whether a refusal is about it is
            // asked of the refusal.
            let with_another = Op::Batch(vec![
                batch_op(&[b"p", b"u"], b"k"),
                batch_op(&[b"p", b"t", b"held"], b"k"),
            ]);
            assert_eq!(asked(&with_another), [path(&[b"p", b"t", b"held"])]);
            let handover = Op::FlagsHandoverBatch(crate::workload::HandoverBatch {
                ops: vec![batch_op(&[b"p", b"t", b"held"], b"k")],
                full_handover_owners: Default::default(),
            });
            assert!(asked(&handover).is_empty());
            // A batch that puts a tree under the key itself brings its
            // own tree; one that deletes the key does not.
            let makes_it = Op::Batch(vec![
                BatchOp::InsertOrReplace {
                    path: path(&[b"p", b"t"]),
                    key: b"held".to_vec(),
                    element: sum_tree(),
                },
                batch_op(&[b"p", b"t", b"held"], b"k"),
            ]);
            assert!(asked(&makes_it).is_empty());
            // A batch that puts a reference, and one that lists another
            // kind of operation, open other paths than their own.
            let points_elsewhere = Element::new_reference(
                grovedb::reference_path::ReferencePathType::AbsolutePathReference(path(&[
                    b"p", b"u", b"k",
                ])),
            );
            let follows = Op::Batch(vec![
                BatchOp::InsertOrReplace {
                    path: path(&[b"p", b"u"]),
                    key: b"r".to_vec(),
                    element: points_elsewhere.clone(),
                },
                batch_op(&[b"p", b"t", b"held"], b"k"),
            ]);
            assert!(asked(&follows).is_empty());
            let direct_reference = insert(&[b"p", b"t", b"held"], b"r", points_elsewhere);
            assert!(asked(&direct_reference).is_empty());
            let conditional = Op::Batch(vec![
                BatchOp::InsertIfNotExists {
                    path: path(&[b"p", b"u"]),
                    key: b"k".to_vec(),
                    element: Element::new_item(vec![1]),
                },
                batch_op(&[b"p", b"t", b"held"], b"k"),
            ]);
            assert!(asked(&conditional).is_empty());
            let removes_it = Op::Batch(vec![
                batch_op(&[b"p", b"t", b"held"], b"k"),
                BatchOp::Delete {
                    path: path(&[b"p", b"t"]),
                    key: b"held".to_vec(),
                },
            ]);
            assert_eq!(asked(&removes_it), [path(&[b"p", b"t", b"held"])]);
            // The subtree of a batch of plain deletes under a record
            // that a delete left, which the reference holds as a tree:
            // on grove versions 1 to 3, where it is of the deepest level
            // of the batch and the first of that level, in the order of
            // paths, whose element the candidate does not hold as a
            // tree; from grove version 4 on, the first in the order the
            // batch lists them. None for a batch with a put, for a
            // direct insert, where a subtree that the candidate does not
            // hold comes first, or where the case has forgotten the
            // record.
            let delete_in = |at: &[&[u8]], key: &[u8]| BatchOp::Delete {
                path: path(at),
                key: key.to_vec(),
            };
            let under = |known: &Known, op: &Op| {
                let under = known.under_a_left_record(
                    (&reference, on_reference.block()),
                    (&candidate, on_candidate.block()),
                    op,
                    grove_version,
                );
                assert!(under.iter().all(|(_, a_tree)| *a_tree), "{op:?}");
                under
                    .into_iter()
                    .map(|(subtree, _)| subtree)
                    .collect::<Vec<_>>()
            };
            let deletes = Op::Batch(vec![
                delete_in(&[b"p", b"never"], b"k"),
                delete_in(&[b"p", b"t", b"held"], b"k"),
            ]);
            // On grove versions 1 to 3 the deepest subtree of the batch;
            // from 4 on that of the operation listed first.
            let kept_first = Op::Batch(vec![
                delete_in(&[b"p", b"t", b"held"], b"k"),
                delete_in(&[b"p", b"never"], b"k"),
            ]);
            let the_subtree = vec![path(&[b"p", b"t", b"held"])];
            let listed = Known::looks_in_the_order_listed(grove_version);
            let (deepest, first) = match listed {
                true => (Vec::new(), the_subtree.clone()),
                false => (the_subtree.clone(), the_subtree.clone()),
            };
            assert_eq!(under(&known, &deletes), deepest);
            assert_eq!(under(&known, &kept_first), first);
            let mut met = known.clone();
            let item = Element::new_item_allowing_bidirectional_references(vec![1]);
            met.forgets(&insert(&[b"p", b"u"], b"j", item), Answer::Refused, false);
            let with_references = match listed {
                true => Vec::new(),
                false => the_subtree.clone(),
            };
            assert_eq!(under(&met, &kept_first), with_references);
            assert!(under(&known, &with_another).is_empty());
            assert!(under(&known, &removes_it).is_empty());
            assert!(under(&known, &direct).is_empty());
            // A subtree as deep that comes after it in the order of
            // paths ("u" after "t"); one that comes before it ("a"),
            // which both hold, so that the batch opens it and goes on;
            // and one that comes before it and that the candidate does
            // not hold ("fresh" before "held"), or holds as an item
            // ("a", "i"), at which the batch is refused on the
            // candidate first.
            let as_deep_after = Op::Batch(vec![
                delete_in(&[b"p", b"u", b"x"], b"k"),
                delete_in(&[b"p", b"t", b"held"], b"k"),
            ]);
            let first_of_its_depth = match listed {
                true => Vec::new(),
                false => the_subtree.clone(),
            };
            assert_eq!(under(&known, &as_deep_after), first_of_its_depth);
            let as_deep_before = Op::Batch(vec![
                delete_in(&[b"p", b"t", b"held"], b"k"),
                delete_in(&[b"p", b"a", b"x"], b"k"),
            ]);
            assert_eq!(under(&known, &as_deep_before), the_subtree);
            let unheld_before = Op::Batch(vec![
                delete_in(&[b"p", b"t", b"held"], b"k"),
                delete_in(&[b"p", b"t", b"fresh"], b"k"),
            ]);
            let listed_first = match listed {
                true => the_subtree.clone(),
                false => Vec::new(),
            };
            assert_eq!(under(&known, &unheld_before), listed_first);
            let item_before = Op::Batch(vec![
                delete_in(&[b"p", b"t", b"held"], b"k"),
                delete_in(&[b"p", b"a", b"i"], b"k"),
            ]);
            assert_eq!(under(&known, &item_before), listed_first);
            // Listed after a subtree that both hold as a tree, on every
            // grove version: the batch opens that one and goes on.
            let after_one_both_hold = Op::Batch(vec![
                delete_in(&[b"p", b"a", b"x"], b"k"),
                delete_in(&[b"p", b"t", b"held"], b"k"),
            ]);
            assert_eq!(under(&known, &after_one_both_hold), the_subtree);
            assert!(under(&Known::default(), &deletes).is_empty());
            let partial = Op::PartialBatch(PartialBatch {
                ops: vec![batch_op(&[b"p", b"t", b"held"], b"k")],
                add_on: Vec::new(),
                pause_height: None,
            });
            assert!(asked(&partial).is_empty());
            // An operation that names the key of the record and that
            // the reference took, or refused with another root hash
            // than it had, ends it; one that names another key, a
            // commit and a read do not.
            let below = put(&[b"p", b"t", b"held"], b"k");
            let rollback = Op::Transaction(TransactionOp::Rollback);
            let delete_it = Op::Write(Write::Delete {
                path: path(&[b"p", b"t"]),
                key: b"held".to_vec(),
            });
            let clears = Op::Write(Write::ClearSubtree {
                path: path(&[b"p", b"t"]),
            });
            let names_it = [
                insert(&[b"p", b"t"], b"held", sum_tree()),
                put(&[b"p", b"t"], b"held"),
                Op::PartialBatch(PartialBatch {
                    ops: vec![batch_op(&[b"p"], b"x")],
                    add_on: vec![batch_op(&[b"p", b"t"], b"held")],
                    pause_height: None,
                }),
                delete_it,
                clears,
                Op::Batch(vec![BatchOp::Move {
                    path: path(&[b"p"]),
                    key: b"u".to_vec(),
                    new_key: b"t".to_vec(),
                }]),
                Op::Batch(vec![BatchOp::Move {
                    path: path(&[b"p"]),
                    key: b"t".to_vec(),
                    new_key: b"w".to_vec(),
                }]),
                rollback.clone(),
            ];
            for op in &names_it {
                for (taken, root_changed) in [(true, true), (true, false), (false, true)] {
                    let mut forgot = known.clone();
                    forgot.forgets(op, Answer::of_the_reference(taken), root_changed);
                    assert!(asked_of(&forgot, &below).is_empty(), "{op:?}");
                }
                // Refused by the reference, with the root hash it had:
                // nothing was put under the key. A rollback forgets
                // whatever it is answered.
                let mut refused = known.clone();
                refused.forgets(op, Answer::Refused, false);
                let kept = usize::from(*op != rollback);
                assert_eq!(asked_of(&refused, &below).len(), kept, "{op:?}");
            }
            // A commit that the reference refused: the runner goes on
            // from the committed state, in which the delete may not be.
            let mut lost_its_block = known.clone();
            lost_its_block.forgets(&Op::Commit, Answer::Refused, false);
            assert!(asked_of(&lost_its_block, &below).is_empty());
            // A commit that both engines refused for its undo scopes
            // left the committed state as it was. The record of a
            // delete of the block that went with it is none.
            let mut undone = known.clone();
            undone.forgets(&Op::Commit, Answer::RefusedForItsUndo, false);
            assert!(asked_of(&undone, &below).is_empty());
            // One that a commit before it kept is known after it, until
            // an operation names its key: a rollback of the block names
            // none of the committed state. After a commit refused for
            // anything else it is not known.
            let mut durable = known.clone();
            durable.forgets(&Op::Commit, Answer::Taken, false);
            let mut refused_otherwise = durable.clone();
            refused_otherwise.forgets(&Op::Commit, Answer::Refused, false);
            assert!(asked_of(&refused_otherwise, &below).is_empty());
            durable.forgets(&Op::Commit, Answer::RefusedForItsUndo, false);
            assert_eq!(asked_of(&durable, &below).len(), 1);
            for op in &names_it {
                let mut written_again = durable.clone();
                written_again.forgets(op, Answer::Taken, true);
                let kept = usize::from(*op == rollback);
                assert_eq!(asked_of(&written_again, &below).len(), kept, "{op:?}");
            }
            let names_another = [
                insert(&[b"p", b"t"], b"other", sum_tree()),
                insert(&[b"p"], b"t", Element::empty_tree()),
                put(&[b"p", b"t"], b"k"),
                put(&[b"p", b"t", b"held"], b"k"),
                Op::Commit,
                read,
            ];
            for op in names_another {
                let mut still = known.clone();
                still.forgets(&op, Answer::Taken, true);
                assert_eq!(asked_of(&still, &below).len(), 1, "{op:?}");
            }
            // A case that has met an element with backward references,
            // whatever it was answered there, still has such a subtree
            // for an operation that carries no such element and under
            // whose keys the reference reads none. It has none for an
            // operation that carries one, and, where the reference holds
            // one under the key, for a put over it.
            let mut met = known.clone();
            let item = Element::new_item_allowing_bidirectional_references(vec![1]);
            met.forgets(
                &insert(&[b"p", b"u"], b"j", item.clone()),
                Answer::Refused,
                false,
            );
            assert!(met.backward_references);
            assert_eq!(asked_of(&met, &below), asked_of(&known, &below));
            assert_eq!(asked_of(&known, &below).len(), 1);
            let carries = Op::Batch(vec![BatchOp::InsertOrReplace {
                path: path(&[b"p", b"t", b"held"]),
                key: b"k".to_vec(),
                element: item.clone(),
            }]);
            assert!(asked_of(&met, &carries).is_empty());
            assert_eq!(asked_of(&known, &carries).len(), 1);
            // Nor for a batch that also removes a tree that holds
            // elements, which GroveDB looks through for such elements.
            let removes_a_full_tree = Op::Batch(vec![
                BatchOp::InsertOrReplace {
                    path: path(&[b"p", b"t", b"held"]),
                    key: b"k".to_vec(),
                    element: Element::new_item(vec![1]),
                },
                BatchOp::Delete {
                    path: path(&[b"p"]),
                    key: b"a".to_vec(),
                },
            ]);
            assert!(asked_of(&met, &removes_a_full_tree).is_empty());
            assert_eq!(asked_of(&known, &removes_a_full_tree).len(), 1);
            // A batch that lists plain deletes alone is held to what
            // GroveDB's look through a tree it removes finds: with no
            // element that takes part in `a`, which holds elements, or
            // in `u`, it has such a subtree as a case that has met none.
            let removes = |tree: &[u8], flags: bool| {
                let deletes = vec![
                    BatchOp::Delete {
                        path: path(&[b"p", b"t", b"held"]),
                        key: b"k".to_vec(),
                    },
                    BatchOp::Delete {
                        path: path(&[b"p", b"t"]),
                        key: b"held".to_vec(),
                    },
                    BatchOp::Delete {
                        path: path(&[b"p"]),
                        key: tree.to_vec(),
                    },
                ];
                match flags {
                    true => Op::FlagsBatch(deletes),
                    false => Op::Batch(deletes),
                }
            };
            for tree in [b"a", b"u"] {
                for flags in [false, true] {
                    let op = removes(tree, flags);
                    assert_eq!(asked_of(&met, &op), [path(&[b"p", b"t", b"held"])]);
                    assert_eq!(asked_of(&met, &op), asked_of(&known, &op), "{op:?}");
                }
            }
            // The walk of that look, cut short, says nothing.
            let none_in = |tree: &[u8], most: usize| {
                let block = on_reference.block();
                none_takes_part_below(&reference, block, &path(&[b"p", tree]), most, grove_version)
            };
            assert!(none_in(b"a", MOST_LISTED_BELOW) && none_in(b"a", 2));
            assert!(!none_in(b"a", 1));
            // With an element that takes part in the tree, one level
            // down in `a` and directly in `u`, it has none, whether or
            // not the operations declare the check; a case that has met
            // no such element is not asked.
            if Known::looks_in_the_order_listed(grove_version) {
                for planted in [
                    insert(&[b"p", b"a"], b"y", Element::empty_tree()),
                    insert(&[b"p", b"a", b"y"], b"j", item.clone()),
                    insert(&[b"p", b"u"], b"j", item.clone()),
                ] {
                    on_reference
                        .apply(&planted, grove_version)
                        .unwrap()
                        .unwrap_or_else(|error| panic!("{planted:?}: {error}"));
                }
                let asked = |known: &Known, op: &Op| {
                    known.named_by_a_kept_record_alone(
                        (&reference, on_reference.block()),
                        (&candidate, on_candidate.block()),
                        op,
                        grove_version,
                    )
                };
                for tree in [b"a", b"u"] {
                    let block = on_reference.block();
                    let at = path(&[b"p", tree]);
                    let most = MOST_LISTED_BELOW;
                    assert!(!none_takes_part_below(
                        &reference,
                        block,
                        &at,
                        most,
                        grove_version
                    ));
                    for flags in [false, true] {
                        let op = removes(tree, flags);
                        assert!(asked(&met, &op).is_empty(), "{op:?}");
                        assert_eq!(asked(&known, &op).len(), 1, "{op:?}");
                    }
                }
            }
            if Known::looks_in_the_order_listed(grove_version) {
                let over = insert(&[b"p", b"t", b"held"], b"k", item.clone());
                on_reference
                    .apply(&over, grove_version)
                    .unwrap()
                    .unwrap_or_else(|error| panic!("{over:?}: {error}"));
                let asked = |known: &Known| {
                    known.named_by_a_kept_record_alone(
                        (&reference, on_reference.block()),
                        (&candidate, on_candidate.block()),
                        &below,
                        grove_version,
                    )
                };
                assert!(asked(&met).is_empty());
                assert_eq!(asked(&known).len(), 1);
            }
        }
    }

    /// The walk that says whether a tree holds an element which takes
    /// part in backward references ([`none_takes_part_below`]) is held
    /// to GroveDB's own look by what the reference does with a checked
    /// batch that removes the tree by a plain delete: GroveDB takes the
    /// batch where its look finds no such element, and refuses it where
    /// it finds one that the batch does not delete itself. On every
    /// grove version the walk says none exactly where the reference
    /// takes the batch. An element of either side, an item that keeps
    /// backward references and a bidirectional reference, is tried
    /// directly in the tree and one level down, bare and wrapped: the
    /// reference stores a bare one from grove version 4 on, where the
    /// walk then finds it and the batch is refused for it, and stores
    /// no wrapped one on any, so that the tree holds none.
    #[test]
    fn the_walk_for_elements_that_take_part_says_none_where_a_checked_delete_of_the_tree_is_taken()
    {
        use grovedb::reference_path::ReferencePathType;

        let insert = |at: &[&[u8]], key: &[u8], element: Element| {
            Op::Write(Write::Insert {
                path: path(at),
                key: key.to_vec(),
                element,
            })
        };
        let put = |at: &[&[u8]], key: &[u8], element: Element| {
            Op::Batch(vec![BatchOp::InsertOrReplace {
                path: path(at),
                key: key.to_vec(),
                element,
            }])
        };
        let item = || Element::new_item_allowing_bidirectional_references(vec![1]);
        let reference_to_the_target = || {
            let target = path(&[b"p", b"target"]);
            Element::new_bidirectional_reference(ReferencePathType::AbsolutePathReference(target))
        };
        let wrapped = |element: Element| Element::NonCounted(Box::new(element));
        let direct: &[&[u8]] = &[b"p", b"t"];
        let down: &[&[u8]] = &[b"p", b"t", b"s"];
        // What is tried, where, and whether it is bare.
        let mut tried: Vec<(String, Option<Op>, bool)> = vec![("nothing".to_string(), None, false)];
        for (place, at) in [("directly", direct), ("one level down", down)] {
            for (side, element) in [
                ("an item that keeps backward references", item()),
                ("a bidirectional reference", reference_to_the_target()),
            ] {
                let bare = insert(at, b"j", element.clone());
                tried.push((format!("{side}, {place}"), Some(bare), true));
                let by_an_insert = insert(at, b"j", wrapped(element.clone()));
                tried.push((
                    format!("{side}, wrapped, {place}"),
                    Some(by_an_insert),
                    false,
                ));
                let by_a_batch = put(at, b"j", wrapped(element));
                let what = format!("{side}, wrapped, by a batch, {place}");
                tried.push((what, Some(by_a_batch), false));
            }
        }
        for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
            let number = number + 1;
            for (what, planted, bare) in &tried {
                let what = format!("{what}, on grove version {number}");
                let dir = scratch();
                let db: GroveDb<RocksDbEngine> =
                    GroveDb::open_with_engine(dir.path()).expect("a database");
                let mut transactions = Transactions::new(&db);
                for op in [
                    insert(&[], b"p", Element::empty_tree()),
                    insert(&[b"p"], b"target", item()),
                    insert(&[b"p"], b"t", Element::empty_tree()),
                    insert(&[b"p", b"t"], b"i", Element::new_item(vec![1])),
                    insert(&[b"p", b"t"], b"s", Element::empty_tree()),
                    insert(&[b"p", b"t", b"s"], b"i", Element::new_item(vec![2])),
                    Op::Commit,
                ] {
                    // The target is an item that keeps backward
                    // references, which grove versions 1 to 3 refuse.
                    let made = transactions.apply(&op, grove_version).unwrap();
                    let the_target =
                        matches!(&op, Op::Write(Write::Insert { key, .. }) if key == b"target");
                    assert_eq!(made.is_ok(), !the_target || number >= 4, "{what}: {op:?}");
                }
                let stored = planted
                    .as_ref()
                    .is_some_and(|op| transactions.apply(op, grove_version).unwrap().is_ok());
                assert_eq!(stored, *bare && number >= 4, "{what}");
                let most = MOST_LISTED_BELOW;
                let block = transactions.block();
                let none = none_takes_part_below(&db, block, &path(direct), most, grove_version);
                assert_eq!(none, !stored, "{what}");
                let removal = Op::Batch(vec![BatchOp::Delete {
                    path: path(&[b"p"]),
                    key: b"t".to_vec(),
                }]);
                let removed = transactions.apply(&removal, grove_version).unwrap();
                assert_eq!(
                    removed.is_ok(),
                    none,
                    "{what}: {:?}",
                    removed.as_ref().err()
                );
                if let Err(refused) = removed {
                    let words = refused.to_string();
                    assert!(
                        words.contains("backward-reference participants"),
                        "{what}: {words}"
                    );
                }
            }
        }
    }

    /// The subtree of a batch of plain deletes under a record that a
    /// plain delete left and that the reference holds as an item is
    /// named with that record as no tree, on every grove version, where
    /// it is the first subtree that the candidate cannot open; and not
    /// where a subtree that the candidate cannot open comes before it.
    #[test]
    fn a_subtree_under_a_kept_item_is_named_with_its_record_as_no_tree() {
        let insert = |at: &[&[u8]], key: &[u8], element: Element| {
            Op::Write(Write::Insert {
                path: path(at),
                key: key.to_vec(),
                element,
            })
        };
        let delete_in = |at: &[&[u8]], key: &[u8]| BatchOp::Delete {
            path: path(at),
            key: key.to_vec(),
        };
        let delete = Op::Batch(vec![delete_in(&[b"p"], b"t")]);
        let delete_tree = Op::Batch(vec![BatchOp::DeleteTree {
            path: path(&[b"p"]),
            key: b"t".to_vec(),
            tree_type: grovedb::TreeType::NormalTree,
        }]);
        for grove_version in GROVE_VERSIONS.iter() {
            let number = grove_version.protocol_version;
            let dirs = [scratch(), scratch()];
            let open = |dir: &tempfile::TempDir| -> GroveDb<RocksDbEngine> {
                GroveDb::open_with_engine(dir.path()).expect("a database")
            };
            let (reference, candidate) = (open(&dirs[0]), open(&dirs[1]));
            let mut on_reference = Transactions::new(&reference);
            let mut on_candidate = Transactions::new(&candidate);
            // `t` with an item `i`, removed by a plain delete on the
            // reference, which keeps `i`, and with what it holds on the
            // candidate.
            let ops = [
                (insert(&[], b"p", Element::empty_tree()), None),
                (insert(&[b"p"], b"t", Element::empty_tree()), None),
                (
                    insert(&[b"p", b"t"], b"i", Element::new_item(vec![1])),
                    None,
                ),
                (Op::Commit, None),
                (delete.clone(), Some(delete_tree.clone())),
                (Op::Commit, None),
            ];
            for (op, on_the_candidate) in ops {
                let other = on_the_candidate.unwrap_or_else(|| op.clone());
                for (transactions, op) in [(&mut on_reference, &op), (&mut on_candidate, &other)] {
                    transactions
                        .apply(op, grove_version)
                        .unwrap()
                        .unwrap_or_else(|error| panic!("{op:?}: {error}"));
                }
            }
            let mut known = Known::default();
            known.took(&delete, Vec::new(), vec![path(&[b"p", b"t"])], false);
            known.left_records(vec![(path(&[b"p", b"t"]), b"i".to_vec())]);
            let under = |op: &Op| {
                known.under_a_left_record(
                    (&reference, on_reference.block()),
                    (&candidate, on_candidate.block()),
                    op,
                    grove_version,
                )
            };
            let item_first = Op::Batch(vec![
                delete_in(&[b"p", b"t", b"i"], b"k"),
                delete_in(&[b"p", b"beside"], b"k"),
            ]);
            let at_the_item = vec![(path(&[b"p", b"t", b"i"]), false)];
            assert_eq!(under(&item_first), at_the_item, "{number}");
            let unheld_first = Op::Batch(vec![
                delete_in(&[b"p", b"never", b"x"], b"k"),
                delete_in(&[b"p", b"t", b"i"], b"k"),
            ]);
            assert!(under(&unheld_first).is_empty(), "{number}");
        }
    }

    /// A commit is answered as one refused for its undo scopes where
    /// both engines failed it with the error of one name and each said,
    /// whole, the same of the two refusals, LigninDB after its name. It
    /// is not where one engine alone said so, where each said another
    /// of the two, where the words are of another refusal or of another
    /// call, where the names of the errors differ, or for an operation
    /// that is no commit: then the answer is the reference's alone.
    #[test]
    fn a_commit_is_refused_for_its_undo_where_both_engines_say_so_in_the_same_words() {
        const OPEN: &str = "undo scope still open";
        const POISONED: &str =
            "transaction poisoned, roll back the entire transaction or discard it";
        let commit = |words: &str| {
            vec![format!(
                "commit failed: storage_cost error: storage error: {words}"
            )]
        };
        let named = |words: &str| commit(&format!("lignindb: {words}"));
        let failed = Outcome::Failed("StorageError::StorageError".to_string());
        let taken = Outcome::Returned(Value::Nothing);
        let of =
            |op: &Op, reference: (&Outcome, &Vec<String>), candidate: (&Outcome, &Vec<String>)| {
                Answer::of(op, (reference.0, reference.1), (candidate.0, candidate.1))
            };
        for words in [OPEN, POISONED] {
            assert_eq!(
                refusal_of_a_commit_for_its_undo(&commit(words)[0]),
                Some(words)
            );
            assert_eq!(
                refusal_of_a_commit_for_its_undo(&named(words)[0]),
                Some(words)
            );
            for (reference, candidate) in [
                (commit(words), named(words)),
                (named(words), commit(words)),
                (commit(words), commit(words)),
            ] {
                let answer = of(&Op::Commit, (&failed, &reference), (&failed, &candidate));
                assert_eq!(answer, Answer::RefusedForItsUndo, "{words}");
                // One engine alone.
                let none = Vec::new();
                for (reference, candidate) in [
                    ((&failed, &reference), (&taken, &none)),
                    ((&failed, &reference), (&failed, &none)),
                    ((&failed, &none), (&failed, &candidate)),
                ] {
                    let answer = of(&Op::Commit, reference, candidate);
                    assert_eq!(answer, Answer::Refused, "{words}");
                }
                let answer = of(&Op::Commit, (&taken, &none), (&failed, &candidate));
                assert_eq!(answer, Answer::Taken, "{words}");
                // The same words, under errors of two names.
                let conflict = Outcome::Failed("Commit::Conflict".to_string());
                let answer = of(&Op::Commit, (&failed, &reference), (&conflict, &candidate));
                assert_eq!(answer, Answer::Refused, "{words}");
                // No commit.
                for op in [
                    Op::Transaction(TransactionOp::Rollback),
                    Op::Transaction(TransactionOp::FinishUndoScope),
                    Op::FlushPendingDrops,
                ] {
                    let answer = of(&op, (&failed, &reference), (&failed, &candidate));
                    assert_eq!(answer, Answer::Refused, "{op:?}");
                }
            }
        }
        // Each engine for another of the two.
        let answer = of(
            &Op::Commit,
            (&failed, &commit(OPEN)),
            (&failed, &named(POISONED)),
        );
        assert_eq!(answer, Answer::Refused);
        // Other words, and those words in no message of a commit or
        // not whole.
        for words in [
            "no undo scope".to_string(),
            "the transaction has no savepoint".to_string(),
            format!("{OPEN} "),
            format!("{OPEN}: 2"),
            format!("rocksdb: {OPEN}"),
            format!("lignindb: lignindb: {OPEN}"),
            "transaction poisoned".to_string(),
        ] {
            assert_eq!(refusal_of_a_commit_for_its_undo(&commit(&words)[0]), None);
            let answer = of(
                &Op::Commit,
                (&failed, &commit(&words)),
                (&failed, &named(&words)),
            );
            assert_eq!(answer, Answer::Refused, "{words}");
        }
        for remark in [
            format!("failed: storage_cost error: storage error: {OPEN}"),
            format!("commit failed: storage error: {OPEN}"),
            format!("commit failed: storage_cost error: storage error: {OPEN}\n"),
            format!(" commit failed: storage_cost error: storage error: {OPEN}"),
            OPEN.to_string(),
        ] {
            assert_eq!(refusal_of_a_commit_for_its_undo(&remark), None, "{remark}");
            let said = vec![remark];
            let answer = of(&Op::Commit, (&failed, &said), (&failed, &said));
            assert_eq!(answer, Answer::Refused, "{said:?}");
        }
        assert_eq!(Answer::of_the_reference(true), Answer::Taken);
        assert_eq!(Answer::of_the_reference(false), Answer::Refused);
    }

    /// A rollback of the block and an abandoned block return the
    /// records that a plain delete left to those the case knew at the
    /// last commit the reference took: a record that a commit made
    /// durable is remembered, also where the block wrote under its key,
    /// and one that a delete of the block left is forgotten. A write
    /// that was committed stays forgotten. With no commit taken before,
    /// nothing is remembered. A commit that the reference refused
    /// forgets every record, also for a rollback after it, but one that
    /// both engines refused for its undo scopes, which returns those of
    /// the last commit as a rollback does; a rollback
    /// to a savepoint where the case knows of none forgets every
    /// record, and a rollback of the block after it returns those of
    /// the last commit. A conversion that commits by itself forgets,
    /// also for a rollback after it and whatever it was answered, the
    /// records of the tree it converts and of every tree above that
    /// one, and no other. A drain forgets,
    /// also for a rollback after it, the records at or below a path at
    /// which the case came to a flat drop, whatever that was answered,
    /// and no other.
    #[test]
    fn a_rollback_returns_the_records_a_plain_delete_left_to_those_of_the_last_commit_taken() {
        let durable: NodeKey = (path(&[b"p", b"t"]), b"k".to_vec());
        let of_the_block: NodeKey = (path(&[b"p", b"u"]), b"k".to_vec());
        let both = [durable.clone(), of_the_block.clone()];
        let alone = vec![durable.clone()];
        let rollback = Op::Transaction(TransactionOp::Rollback);
        let abandon = Op::Transaction(TransactionOp::Abandon);
        let back = Op::Transaction(TransactionOp::RollbackToSavepoint);
        let set = Op::Transaction(TransactionOp::SetSavepoint);
        let begin = Op::Transaction(TransactionOp::BeginUndoScope);
        let insert_at = |record: &NodeKey| {
            Op::Write(Write::Insert {
                path: record.0.clone(),
                key: record.1.clone(),
                element: Element::new_item(vec![1]),
            })
        };
        let left = |known: &Known| known.left_records.iter().cloned().collect::<Vec<_>>();
        let places = || vec![path(&[b"p", b"t"]), path(&[b"p", b"u"])];
        // A case in which a plain delete left `durable` before a commit
        // that the reference took.
        let committed = || {
            let mut known = Known {
                plain_deletes: places(),
                ..Known::default()
            };
            known.left_records(vec![durable.clone()]);
            known.forgets(&Op::Commit, Answer::Taken, false);
            known
        };
        for (end, taken) in [
            (&rollback, true),
            (&rollback, false),
            (&abandon, true),
            (&abandon, false),
        ] {
            // Made durable before the block: remembered. Left by a
            // delete of the block: forgotten.
            let mut known = committed();
            known.left_records(vec![of_the_block.clone()]);
            assert_eq!(left(&known), both);
            known.forgets(end, Answer::of_the_reference(taken), false);
            assert_eq!(left(&known), alone, "{end:?}");

            // A write of the block under the key of the durable record
            // goes with the block.
            let mut known = committed();
            known.forgets(&insert_at(&durable), Answer::Taken, true);
            assert!(left(&known).is_empty());
            known.forgets(end, Answer::of_the_reference(taken), false);
            assert_eq!(left(&known), alone, "{end:?}");

            // A write that was committed stays.
            let mut known = committed();
            known.forgets(&insert_at(&durable), Answer::Taken, true);
            known.forgets(&Op::Commit, Answer::Taken, true);
            known.forgets(end, Answer::of_the_reference(taken), false);
            assert!(left(&known).is_empty(), "{end:?}");

            // A record of a block that was committed is durable too.
            let mut known = committed();
            known.left_records(vec![of_the_block.clone()]);
            known.forgets(&Op::Commit, Answer::Taken, true);
            known.forgets(&insert_at(&of_the_block), Answer::Taken, true);
            assert_eq!(left(&known), alone);
            known.forgets(end, Answer::of_the_reference(taken), false);
            assert_eq!(left(&known), both, "{end:?}");

            // No commit taken before: nothing is remembered.
            let mut known = Known {
                plain_deletes: places(),
                ..Known::default()
            };
            known.left_records(vec![of_the_block.clone()]);
            known.forgets(end, Answer::of_the_reference(taken), false);
            assert!(left(&known).is_empty(), "{end:?}");

            // A commit that the reference refused forgets every record,
            // also for a rollback after it.
            let mut known = committed();
            known.left_records(vec![of_the_block.clone()]);
            known.forgets(&Op::Commit, Answer::Refused, false);
            assert!(left(&known).is_empty());
            known.forgets(end, Answer::of_the_reference(taken), false);
            assert!(left(&known).is_empty(), "{end:?}");

            // A commit that both engines refused for its undo scopes
            // returns the records of the last commit, as a rollback of
            // the block does: what the block added and what it forgot
            // went with the block, and so did its savepoints and its
            // undo scopes. A rollback after it returns the same.
            let mut known = committed();
            known.forgets(&set, Answer::Taken, false);
            known.forgets(&begin, Answer::Taken, false);
            known.left_records(vec![of_the_block.clone()]);
            known.forgets(&insert_at(&durable), Answer::Taken, true);
            assert_eq!(left(&known), std::slice::from_ref(&of_the_block));
            known.forgets(&Op::Commit, Answer::RefusedForItsUndo, false);
            assert_eq!(left(&known), alone);
            assert!(known.left_at_savepoints.is_empty() && known.left_at_scopes.is_empty());
            let mut then_written = known.clone();
            then_written.forgets(&insert_at(&durable), Answer::Taken, true);
            assert!(left(&then_written).is_empty());
            known.forgets(end, Answer::of_the_reference(taken), false);
            assert_eq!(left(&known), alone, "{end:?}");

            // A rollback to a savepoint where the case knows of none
            // forgets every record; a commit after it keeps none, and a
            // rollback of the block after it returns those of the last
            // commit.
            let mut known = committed();
            known.left_records(vec![of_the_block.clone()]);
            known.forgets(&back, Answer::Taken, false);
            assert!(left(&known).is_empty());
            let mut then_committed = known.clone();
            then_committed.forgets(&Op::Commit, Answer::Taken, false);
            then_committed.forgets(end, Answer::of_the_reference(taken), false);
            assert!(left(&then_committed).is_empty(), "{end:?}");
            known.forgets(end, Answer::of_the_reference(taken), false);
            assert_eq!(left(&known), alone, "{end:?}");
        }

        // A conversion that commits by itself writes the nodes of the
        // tree it converts and a node of every tree above that one. It
        // forgets the records of those trees, also among those of the
        // last commit and whatever it was answered, and no other: the
        // record of a tree beside them, above none of which the
        // converted tree is, stays, and so does that of a tree below
        // the converted one.
        let converts = |tree: &[&[u8]], own_transaction: bool| {
            let (key, above) = tree.split_last().expect("a key");
            Op::Write(Write::ConvertToBigSumTree {
                path: path(above),
                key: key.to_vec(),
                own_transaction,
            })
        };
        let of_u = vec![of_the_block.clone()];
        let none: Vec<NodeKey> = Vec::new();
        // The converted tree, what is left of the two records, and what
        // a rollback of the block then returns.
        type Conversion<'a> = (&'a [&'a [u8]], &'a [NodeKey], &'a [NodeKey]);
        let conversions: [Conversion<'_>; 7] = [
            (&[b"q", b"elsewhere"], &both, &alone),
            (&[b"p", b"v"], &both, &alone),
            (&[b"p"], &both, &alone),
            (&[b"p", b"t"], &of_u, &none),
            (&[b"p", b"t", b"s"], &of_u, &none),
            (&[b"p", b"t", b"s", b"deep"], &of_u, &none),
            (&[b"p", b"u", b"s"], &alone, &alone),
        ];
        for (taken, root_changed) in [(true, true), (true, false), (false, false)] {
            for (tree, stay, at_the_commit) in conversions {
                let mut known = committed();
                known.left_records(vec![of_the_block.clone()]);
                known.forgets(
                    &converts(tree, true),
                    Answer::of_the_reference(taken),
                    root_changed,
                );
                assert_eq!(left(&known), stay, "{tree:?}");
                for end in [&rollback, &abandon] {
                    let mut ended = known.clone();
                    ended.forgets(end, Answer::Taken, false);
                    assert_eq!(left(&ended), at_the_commit, "{tree:?} {end:?}");
                }
                let mut ended = known.clone();
                ended.forgets(&Op::Commit, Answer::Taken, false);
                ended.forgets(&rollback, Answer::Taken, false);
                assert_eq!(left(&ended), stay, "{tree:?}");
            }
            // The same conversion in the block's transaction is a write
            // of the block, and forgets what is at or below its subtree.
            let mut known = committed();
            known.left_records(vec![of_the_block.clone()]);
            known.forgets(
                &converts(&[b"q", b"elsewhere"], false),
                Answer::of_the_reference(taken),
                root_changed,
            );
            assert_eq!(left(&known), both);
            known.forgets(&rollback, Answer::Taken, false);
            assert_eq!(left(&known), alone);
        }

        // A drain forgets the records at or below a path at which the
        // case came to a flat drop, among those of the last commit too.
        let drop_flat = |above: &[u8]| {
            Op::Write(Write::DropFlat {
                path: path(&[above]),
                key: b"t".to_vec(),
            })
        };
        let in_a_batch = Op::Batch(vec![BatchOp::DropFlat {
            path: path(&[b"p"]),
            key: b"t".to_vec(),
            tree_type: grovedb::TreeType::NormalTree,
        }]);
        let added_last = Op::PartialBatch(PartialBatch {
            ops: Vec::new(),
            add_on: vec![BatchOp::DropFlat {
                path: path(&[b"p"]),
                key: b"t".to_vec(),
                tree_type: grovedb::TreeType::NormalTree,
            }],
            pause_height: None,
        });
        let above = Op::Batch(vec![BatchOp::DropFlat {
            path: Vec::new(),
            key: b"p".to_vec(),
            tree_type: grovedb::TreeType::NormalTree,
        }]);
        let drain = Op::FlushPendingDrops;
        for (drop, taken, kept) in [
            (&in_a_batch, true, vec![of_the_block.clone()]),
            (&in_a_batch, false, vec![of_the_block.clone()]),
            (&added_last, false, vec![of_the_block.clone()]),
            (&drop_flat(b"p"), false, vec![of_the_block.clone()]),
            (&above, false, Vec::new()),
            (&drop_flat(b"q"), false, both.to_vec()),
        ] {
            for drained in [true, false] {
                let mut known = committed();
                known.left_records(vec![of_the_block.clone()]);
                known.forgets(&Op::Commit, Answer::Taken, false);
                known.forgets(drop, Answer::of_the_reference(taken), false);
                assert_eq!(left(&known), both, "{drop:?}");
                known.forgets(&drain, Answer::of_the_reference(drained), false);
                assert_eq!(left(&known), kept, "{drop:?}");
                known.forgets(&rollback, Answer::Taken, false);
                assert_eq!(left(&known), kept, "{drop:?}");
            }
        }
        // A drain in a case with no flat drop forgets nothing.
        let mut known = committed();
        known.forgets(&drain, Answer::Taken, false);
        assert_eq!(left(&known), alone);
        known.forgets(&rollback, Answer::Taken, false);
        assert_eq!(left(&known), alone);
    }

    /// A savepoint that the reference set keeps the records that a plain
    /// delete left as they are then, and a rollback to it that the
    /// reference took returns the case to them: a record that a delete
    /// after the savepoint left is forgotten, and one at whose key the
    /// case wrote since is remembered again. Savepoints are a stack: a
    /// rollback returns to the newest and takes it off. A rollback that
    /// the reference refused keeps the records as they are; one that it
    /// took where the case knows of no savepoint forgets them. A refused
    /// rollback and every end of the block (a commit taken or refused, a
    /// rollback, an abandoned block) forget the savepoints, and a
    /// savepoint that the reference refused is none. A conversion that
    /// commits by itself is no end of the block: the savepoints and the
    /// undo scopes stay, each without the records of the tree it
    /// converts and of every tree above that one. A drain forgets, at
    /// each savepoint too, the
    /// records at or below a path at which the case came to a flat drop.
    #[test]
    fn a_rollback_to_a_savepoint_returns_the_records_a_plain_delete_left_to_those_it_kept() {
        let first: NodeKey = (path(&[b"p", b"t"]), b"k".to_vec());
        let second: NodeKey = (path(&[b"p", b"u"]), b"k".to_vec());
        let set = Op::Transaction(TransactionOp::SetSavepoint);
        let back = Op::Transaction(TransactionOp::RollbackToSavepoint);
        let insert_at = |record: &NodeKey| {
            Op::Write(Write::Insert {
                path: record.0.clone(),
                key: record.1.clone(),
                element: Element::new_item(vec![1]),
            })
        };
        let left = |known: &Known| known.left_records.iter().cloned().collect::<Vec<_>>();
        let known_with = |records: Vec<NodeKey>| {
            let mut known = Known {
                plain_deletes: vec![path(&[b"p", b"t"]), path(&[b"p", b"u"])],
                ..Known::default()
            };
            known.left_records(records);
            known
        };

        // A delete after the savepoint left `second`, and a write
        // forgot `first`: the rollback returns to `first` alone, and
        // takes the savepoint off.
        let mut known = known_with(vec![first.clone()]);
        known.forgets(&set, Answer::Taken, false);
        known.left_records(vec![second.clone()]);
        known.forgets(&insert_at(&first), Answer::Taken, true);
        assert_eq!(left(&known), std::slice::from_ref(&second));
        known.forgets(&back, Answer::Taken, false);
        assert_eq!(left(&known), std::slice::from_ref(&first));
        known.forgets(&back, Answer::Taken, false);
        assert!(left(&known).is_empty());

        // Two savepoints: each rollback returns to the newest.
        let mut known = known_with(vec![first.clone()]);
        known.forgets(&set, Answer::Taken, false);
        known.left_records(vec![second.clone()]);
        known.forgets(&set, Answer::Taken, false);
        known.forgets(&insert_at(&second), Answer::Taken, true);
        known.forgets(&insert_at(&first), Answer::Taken, true);
        assert!(left(&known).is_empty());
        known.forgets(&back, Answer::Taken, false);
        assert_eq!(left(&known), [first.clone(), second.clone()]);
        known.forgets(&insert_at(&second), Answer::Taken, true);
        known.forgets(&back, Answer::Taken, false);
        assert_eq!(left(&known), std::slice::from_ref(&first));

        // A refused rollback changes nothing and forgets no record, but
        // every savepoint; a refused savepoint is none.
        let mut known = known_with(vec![first.clone()]);
        known.forgets(&set, Answer::Taken, false);
        known.left_records(vec![second.clone()]);
        known.forgets(&back, Answer::Refused, false);
        assert_eq!(left(&known), [first.clone(), second.clone()]);
        known.forgets(&back, Answer::Taken, false);
        assert!(left(&known).is_empty());
        let mut known = known_with(vec![first.clone()]);
        known.forgets(&set, Answer::Refused, false);
        known.forgets(&back, Answer::Taken, false);
        assert!(left(&known).is_empty());
        // A refused savepoint above one that was set leaves that one as
        // the newest.
        let mut known = known_with(vec![first.clone()]);
        known.forgets(&set, Answer::Taken, false);
        known.left_records(vec![second.clone()]);
        known.forgets(&set, Answer::Refused, false);
        known.forgets(&insert_at(&first), Answer::Taken, true);
        known.forgets(&back, Answer::Taken, false);
        assert_eq!(left(&known), std::slice::from_ref(&first));

        // A conversion that commits by itself ends no savepoint and no
        // undo scope: a rollback to either returns the records kept
        // there, less those of the tree it converts and of every tree
        // above that one.
        let converts = |tree: &[&[u8]]| {
            let (key, above) = tree.split_last().expect("a key");
            Op::Write(Write::ConvertToBigSumTree {
                path: path(above),
                key: key.to_vec(),
                own_transaction: true,
            })
        };
        let begin = Op::Transaction(TransactionOp::BeginUndoScope);
        let undo = Op::Transaction(TransactionOp::RollbackUndoScope);
        let both = [first.clone(), second.clone()];
        let stay: [(&[&[u8]], &[NodeKey]); 3] = [
            (&[b"q", b"elsewhere"], &both),
            (&[b"p", b"t", b"s"], std::slice::from_ref(&second)),
            (&[b"p", b"u"], std::slice::from_ref(&first)),
        ];
        for (mark, back_to_it) in [(&set, &back), (&begin, &undo)] {
            for (tree, kept) in stay {
                for taken in [true, false] {
                    let mut known = known_with(both.to_vec());
                    known.forgets(mark, Answer::Taken, false);
                    known.forgets(&insert_at(&first), Answer::Taken, true);
                    known.forgets(&insert_at(&second), Answer::Taken, true);
                    assert!(left(&known).is_empty());
                    known.forgets(&converts(tree), Answer::of_the_reference(taken), taken);
                    assert!(left(&known).is_empty());
                    known.forgets(back_to_it, Answer::Taken, false);
                    assert_eq!(left(&known), kept, "{tree:?} {mark:?}");
                }
            }
        }

        // Every end of the block ends its savepoints.
        for (end, taken) in [
            (Op::Commit, true),
            (Op::Commit, false),
            (Op::Transaction(TransactionOp::Rollback), true),
            (Op::Transaction(TransactionOp::Abandon), true),
        ] {
            let mut known = known_with(vec![first.clone()]);
            known.forgets(&set, Answer::Taken, false);
            known.forgets(&end, Answer::of_the_reference(taken), false);
            known.left_records(vec![second.clone()]);
            known.forgets(&back, Answer::Taken, false);
            assert!(left(&known).is_empty(), "{end:?}");
        }

        // A drain forgets the records of a flat drop's path at each
        // savepoint too.
        let mut known = known_with(vec![first.clone(), second.clone()]);
        known.forgets(&set, Answer::Taken, false);
        let drop = Op::Write(Write::DropFlat {
            path: path(&[b"p"]),
            key: b"t".to_vec(),
        });
        known.forgets(&drop, Answer::Refused, false);
        known.forgets(&Op::FlushPendingDrops, Answer::Taken, false);
        assert_eq!(left(&known), std::slice::from_ref(&second));
        known.forgets(&back, Answer::Taken, false);
        assert_eq!(left(&known), std::slice::from_ref(&second));
    }

    /// The trees a batch removes by a plain delete, or replaces by a
    /// put, that count for the cost: on grove versions 4 and 5, at,
    /// above or below a place where records were kept, where the
    /// reference holds a node record at or below the path that the
    /// candidate does not hold, also one below a tree that the new tree
    /// holds under an old key.
    #[test]
    fn a_tree_made_again_counts_for_the_cost_where_the_reference_kept_a_record_below_it() {
        let insert = |at: &[&[u8]], key: &[u8], element: Element| {
            Op::Write(Write::Insert {
                path: path(at),
                key: key.to_vec(),
                element,
            })
        };
        let delete = |key: &[u8]| {
            Op::Batch(vec![BatchOp::Delete {
                path: path(&[b"p"]),
                key: key.to_vec(),
            }])
        };
        let delete_tree = |key: &[u8]| {
            Op::Batch(vec![BatchOp::DeleteTree {
                path: path(&[b"p"]),
                key: key.to_vec(),
                tree_type: grovedb::TreeType::NormalTree,
            }])
        };
        for grove_version in GROVE_VERSIONS.iter() {
            // Two databases with the same elements: in `kept` the trees
            // were removed by a plain delete, in `clean` with what they
            // held.
            let dirs = [scratch(), scratch()];
            let open = |dir: &tempfile::TempDir| -> GroveDb<RocksDbEngine> {
                GroveDb::open_with_engine(dir.path()).expect("a database")
            };
            let (kept, clean) = (open(&dirs[0]), open(&dirs[1]));
            let mut on_kept = Transactions::new(&kept);
            let mut on_clean = Transactions::new(&clean);
            let mut both = |plain: &Op, whole: &Op| {
                for (transactions, op) in [(&mut on_kept, plain), (&mut on_clean, whole)] {
                    transactions
                        .apply(op, grove_version)
                        .unwrap()
                        .unwrap_or_else(|error| panic!("{op:?}: {error}"));
                }
            };
            let sum_tree = Element::empty_sum_tree;
            for op in [
                insert(&[], b"p", Element::empty_tree()),
                // `other`: an item under a key the new tree does not write.
                insert(&[b"p"], b"other", Element::empty_tree()),
                insert(&[b"p", b"other"], &[0], Element::new_item(vec![1])),
                // `same`: the key is written again.
                insert(&[b"p"], b"same", Element::empty_tree()),
                insert(&[b"p", b"same"], &[1], sum_tree()),
                // `deep`: the key is written again, and a record is below it.
                insert(&[b"p"], b"deep", Element::empty_tree()),
                insert(&[b"p", b"deep"], &[1], sum_tree()),
                insert(&[b"p", b"deep", &[1]], b"sum", Element::new_sum_item(4)),
                // `bare` is made again with nothing in it, and `item` as
                // an item.
                insert(&[b"p"], b"bare", Element::empty_tree()),
                insert(&[b"p", b"bare"], &[0], Element::new_item(vec![1])),
                insert(&[b"p"], b"item", Element::empty_tree()),
                insert(&[b"p", b"item"], &[0], Element::new_item(vec![1])),
                Op::Commit,
            ] {
                both(&op, &op);
            }
            let mut known = Known::default();
            for tree in [&b"other"[..], b"same", b"deep", b"bare", b"item"] {
                let place = path(&[b"p", tree]);
                both(&delete(tree), &delete_tree(tree));
                known.took(&delete(tree), Vec::new(), vec![place], false);
            }
            for op in [
                Op::Commit,
                insert(&[b"p"], b"other", Element::empty_tree()),
                insert(&[b"p", b"other"], &[1], sum_tree()),
                insert(&[b"p"], b"same", Element::empty_tree()),
                insert(&[b"p", b"same"], &[1], sum_tree()),
                insert(&[b"p"], b"deep", Element::empty_tree()),
                insert(&[b"p", b"deep"], &[1], sum_tree()),
                insert(&[b"p"], b"new", Element::empty_tree()),
                insert(&[b"p", b"new"], &[1], sum_tree()),
                insert(&[b"p"], b"bare", Element::empty_tree()),
                insert(&[b"p"], b"item", Element::new_item(vec![2])),
                Op::Commit,
            ] {
                both(&op, &op);
            }
            let asked_of = |op: &Op| {
                known.kept_below_a_removed_tree(
                    (&kept, on_kept.block()),
                    (&clean, on_clean.block()),
                    op,
                    grove_version,
                )
            };
            let asked = |op: &Op| asked_of(op).trees;
            let number = grove_version.protocol_version;
            // What the reference kept there are items: the look opens no
            // subtree more for them.
            assert_eq!(asked_of(&delete(b"other")).path_hashes, 0, "{number}");
            let expected = |tree: &[u8]| match number {
                4 | 5 => vec![path(&[b"p", tree])],
                _ => Vec::new(),
            };
            assert_eq!(asked(&delete(b"other")), expected(b"other"), "{number}");
            assert_eq!(asked(&delete(b"deep")), expected(b"deep"), "{number}");
            // Every key written again, a tree that is no such place, a
            // delete of a tree with what it holds, and a put.
            assert!(asked(&delete(b"same")).is_empty(), "{number}");
            assert!(asked(&delete(b"new")).is_empty(), "{number}");
            assert!(asked(&delete_tree(b"other")).is_empty(), "{number}");
            // A tree made again that holds nothing, an item at the path,
            // a batch of operations that declare no check, and a partial
            // batch: nothing is looked through.
            assert!(asked(&delete(b"bare")).is_empty(), "{number}");
            assert!(asked(&delete(b"item")).is_empty(), "{number}");
            let plain = || {
                vec![BatchOp::Delete {
                    path: path(&[b"p"]),
                    key: b"other".to_vec(),
                }]
            };
            assert!(asked(&Op::FlagsBatch(plain())).is_empty(), "{number}");
            let partial = Op::PartialBatch(PartialBatch {
                ops: plain(),
                add_on: Vec::new(),
                pause_height: None,
            });
            assert!(asked(&partial).is_empty(), "{number}");
            // A put that replaces such a tree is looked through as a
            // delete of it is, and so is a delete of the tree above;
            // a conditional insert is not.
            let put = Op::Batch(vec![BatchOp::InsertOrReplace {
                path: path(&[b"p"]),
                key: b"other".to_vec(),
                element: Element::new_item(vec![1]),
            }]);
            assert_eq!(asked(&put), expected(b"other"), "{number}");
            let above = Op::Batch(vec![BatchOp::Delete {
                path: Vec::new(),
                key: b"p".to_vec(),
            }]);
            let the_tree_above = match number {
                4 | 5 => vec![path(&[b"p"])],
                _ => Vec::new(),
            };
            assert_eq!(asked(&above), the_tree_above, "{number}");
            let conditional = Op::Batch(vec![BatchOp::InsertIfNotExists {
                path: path(&[b"p"]),
                key: b"other".to_vec(),
                element: Element::new_item(vec![1]),
            }]);
            assert!(asked(&conditional).is_empty(), "{number}");
            // A flat drop beside the delete: no batch of checked
            // operations.
            let beside_a_flat_drop = Op::Batch(vec![
                BatchOp::Delete {
                    path: path(&[b"p"]),
                    key: b"other".to_vec(),
                },
                BatchOp::DropFlat {
                    path: path(&[b"p"]),
                    key: b"new".to_vec(),
                    tree_type: grovedb::TreeType::NormalTree,
                },
            ]);
            assert!(asked(&beside_a_flat_drop).is_empty(), "{number}");
            // A case whose one place is `same`, every key of which was
            // written again: the records the reference kept under the
            // other trees are of no place of it, so the tree above them
            // does not count.
            let mut one_place = Known::default();
            let same = vec![path(&[b"p", b"same"])];
            one_place.took(&delete(b"same"), Vec::new(), same, false);
            let above_them = one_place.kept_below_a_removed_tree(
                (&kept, on_kept.block()),
                (&clean, on_clean.block()),
                &above,
                grove_version,
            );
            assert_eq!(above_them, KeptBelow::default(), "{number}");
            // The place of an element written over a tree counts as
            // that of a plain delete does, and a case with no place has
            // no such tree.
            let mut written_over = Known::default();
            let over = vec![path(&[b"p", b"other"])];
            written_over.took(&delete(b"other"), over, Vec::new(), false);
            let none = Known::default();
            let of = |known: &Known| {
                let kept = known.kept_below_a_removed_tree(
                    (&kept, on_kept.block()),
                    (&clean, on_clean.block()),
                    &delete(b"other"),
                    grove_version,
                );
                kept.trees
            };
            assert_eq!(of(&written_over), expected(b"other"), "{number}");
            assert!(of(&none).is_empty(), "{number}");
        }
    }

    /// An operation breaks the contract of a put where it lists an insert
    /// known not to replace at a key that holds an element, of any kind,
    /// or puts an element over a tree that holds elements: by a direct
    /// insert, an insert made where the element differs, a put of a
    /// batch, a replace, a patch or a move to the key. Over an empty tree,
    /// an item or nothing it keeps it, and so does a conditional insert, a
    /// delete, and two moves that trade the places of two keys.
    #[test]
    fn an_operation_breaks_the_contract_of_a_put_over_a_tree_that_holds_elements() {
        let at = |key: &[u8]| (path(&[b"t"]), key.to_vec());
        let item = || Element::new_item(vec![7]);
        let writes = |key: &[u8]| {
            let (path, key) = at(key);
            vec![
                Op::Write(Write::Insert {
                    path: path.clone(),
                    key: key.clone(),
                    element: item(),
                }),
                Op::Write(Write::InsertIfChanged {
                    path: path.clone(),
                    key: key.clone(),
                    element: item(),
                }),
                Op::Batch(vec![BatchOp::InsertOrReplace {
                    path: path.clone(),
                    key: key.clone(),
                    element: item(),
                }]),
                Op::Batch(vec![BatchOp::Replace {
                    path: path.clone(),
                    key: key.clone(),
                    element: item(),
                }]),
                Op::Batch(vec![BatchOp::Patch {
                    path: path.clone(),
                    key: key.clone(),
                    element: item(),
                    change_in_bytes: 0,
                }]),
                Op::Batch(vec![BatchOp::Move {
                    path,
                    key: b"item".to_vec(),
                    new_key: key,
                }]),
            ]
        };
        let insert_only = |key: &[u8]| {
            let (path, key) = at(key);
            Op::Batch(vec![BatchOp::InsertOnly {
                path,
                key,
                element: item(),
            }])
        };
        for grove_version in GROVE_VERSIONS.iter() {
            let number = grove_version.protocol_version;
            let dir = scratch();
            let db: GroveDb<RocksDbEngine> =
                GroveDb::open_with_engine(dir.path()).expect("a database");
            let mut transactions = Transactions::new(&db);
            for op in [
                Op::Write(Write::Insert {
                    path: path(&[]),
                    key: b"t".to_vec(),
                    element: Element::empty_tree(),
                }),
                Op::Write(Write::Insert {
                    path: path(&[b"t"]),
                    key: b"full".to_vec(),
                    element: Element::empty_tree(),
                }),
                Op::Write(Write::Insert {
                    path: path(&[b"t", b"full"]),
                    key: b"x".to_vec(),
                    element: item(),
                }),
                Op::Write(Write::Insert {
                    path: path(&[b"t"]),
                    key: b"empty".to_vec(),
                    element: Element::empty_tree(),
                }),
                Op::Write(Write::Insert {
                    path: path(&[b"t"]),
                    key: b"item".to_vec(),
                    element: item(),
                }),
                Op::Commit,
            ] {
                transactions
                    .apply(&op, grove_version)
                    .unwrap()
                    .unwrap_or_else(|error| panic!("{op:?}: {error}"));
            }
            let breaks =
                |op: &Op| breaks_the_put_contract(&db, transactions.block(), op, grove_version);

            for op in writes(b"full") {
                assert!(breaks(&op), "{number}: {op:?}");
            }
            for key in [&b"empty"[..], b"absent"] {
                for op in writes(key) {
                    assert!(!breaks(&op), "{number}: {op:?}");
                }
            }
            for op in writes(b"item").into_iter().take(5) {
                assert!(!breaks(&op), "{number}: {op:?}");
            }
            for key in [&b"full"[..], b"empty", b"item"] {
                assert!(breaks(&insert_only(key)), "{number}: {key:?}");
            }
            assert!(!breaks(&insert_only(b"absent")), "{number}");

            let (t, full) = at(b"full");
            let as_it_is = db
                .get_raw(
                    [&b"t"[..]].as_slice().into(),
                    b"full",
                    Some(transactions.block()),
                    grove_version,
                )
                .unwrap()
                .expect("the tree");
            let kept = [
                Op::Write(Write::InsertIfChanged {
                    path: t.clone(),
                    key: full.clone(),
                    element: as_it_is,
                }),
                Op::Batch(vec![BatchOp::InsertIfNotExists {
                    path: t.clone(),
                    key: full.clone(),
                    element: item(),
                }]),
                Op::Batch(vec![BatchOp::Delete {
                    path: t.clone(),
                    key: full.clone(),
                }]),
                Op::Batch(vec![
                    BatchOp::Move {
                        path: t.clone(),
                        key: b"item".to_vec(),
                        new_key: full.clone(),
                    },
                    BatchOp::Move {
                        path: t.clone(),
                        key: full.clone(),
                        new_key: b"item".to_vec(),
                    },
                ]),
                Op::Commit,
            ];
            for op in kept {
                assert!(!breaks(&op), "{number}: {op:?}");
            }
        }
    }

    /// What a read returned as rows, by the keys of the rows.
    fn rows_of(keys: &[u8]) -> Outcome {
        let row = |key: &u8| Row {
            path: vec![b"s".to_vec()],
            key: vec![*key],
            element: vec![*key],
        };
        Outcome::Returned(Value::Rows(keys.iter().map(row).collect()))
    }

    /// The step of a read with that outcome and that cost.
    fn charged(outcome: Outcome, cost: OperationCost) -> Step {
        Step {
            cost,
            outcome,
            root_hash: None,
            proof: None,
        }
    }

    /// The step of a read with that outcome, charged that many seeks.
    fn read_step(outcome: Outcome, seeks: u32) -> Step {
        let cost = OperationCost {
            seek_count: seeks,
            ..Default::default()
        };
        charged(outcome, cost)
    }

    /// An answer to a read from right to left is of the family of a read
    /// past the last key where the engines differ in the result and the
    /// cost alone, the candidate has none of the reference's rows and
    /// was charged no more than the reference and no less than a read
    /// that finds nothing at the end of the range, with no bytes written
    /// that the reference has not, the blocks have one root hash,
    /// nothing lies at and past the end of the range, the records behind
    /// the subtree on the reference are left records of the model, at
    /// least one and no other, the candidate has nothing there, and the
    /// reference's rows are those of the whole read from left to right,
    /// in reverse. Without any one of these it is of no family.
    #[test]
    fn a_read_past_the_last_key_is_of_its_family_only_where_the_case_shows_the_cause() {
        let known = Known::default();
        let from_the_left = read_step(rows_of(&[1, 2, 3]), 5);
        let nothing = read_step(rows_of(&[]), 2);
        let shown = Behind {
            left: 1,
            left_alone: true,
            beside: false,
            one_root: true,
            ascending: &from_the_left,
            beyond: &nothing,
            limit: None,
            whole_below: None,
        };
        let parts = [Part::Cost, Part::Result];
        let (was, is) = (
            read_step(rows_of(&[3, 2, 1]), 5),
            read_step(rows_of(&[]), 3),
        );
        let family = |parts: &[Part], was: &Step, is: &Step, shown: &Behind<'_>| {
            known.family_past_the_last_key(parts, was, is, shown)
        };
        let of_the_family = Some(Family::PastTheLastKey);
        assert_eq!(family(&parts, &was, &is, &shown), of_the_family);
        // Charged the same as the reference, so that the result alone
        // differs, or the same as the read that finds nothing.
        let charged_the_same = read_step(rows_of(&[]), 5);
        assert_eq!(
            family(&[Part::Result], &was, &charged_the_same, &shown),
            of_the_family
        );
        let charged_the_least = read_step(rows_of(&[]), 2);
        assert_eq!(
            family(&parts, &was, &charged_the_least, &shown),
            of_the_family
        );

        // Another part differs as well, or the cost alone.
        let others = [
            Part::RootHash,
            Part::Proof,
            Part::ProofCost,
            Part::Error,
            Part::Stored,
        ];
        for other in others {
            let parts = [Part::Cost, Part::Result, other];
            assert_eq!(family(&parts, &was, &is, &shown), None, "{other:?}");
        }
        assert_eq!(family(&[Part::Cost], &was, &is, &shown), None);
        // No row on either engine, and the bytes loaded alone differ,
        // the candidate's the larger by no more than a cursor on no
        // record is charged: the reference stepped back onto a key
        // before the range. The reference's read from left to right
        // has no row either.
        let none_from_the_left = read_step(rows_of(&[]), 5);
        let no_row = Behind {
            ascending: &none_from_the_left,
            ..shown
        };
        let loaded = |bytes: u64| {
            let cost = OperationCost {
                seek_count: 3,
                storage_loaded_bytes: bytes,
                hash_node_calls: 2,
                ..Default::default()
            };
            charged(rows_of(&[]), cost)
        };
        let cost_alone =
            |was: u64, is: u64| family(&[Part::Cost], &loaded(was), &loaded(is), &no_row);
        assert_eq!(cost_alone(90, 288), of_the_family);
        assert_eq!(cost_alone(90, 91), of_the_family);
        assert_eq!(cost_alone(90, 90 + NO_RECORD_BYTES), of_the_family);
        // The candidate is the larger by more than that, or the
        // reference is the larger.
        assert_eq!(cost_alone(90, 91 + NO_RECORD_BYTES), None);
        assert_eq!(cost_alone(288, 90), None);
        assert_eq!(cost_alone(91, 90), None);
        // With a row on both, with the result among the parts, with a
        // seek more, or where the read from left to right has a row.
        let with_a_row = |bytes: u64| {
            let cost = OperationCost {
                seek_count: 3,
                storage_loaded_bytes: bytes,
                hash_node_calls: 2,
                ..Default::default()
            };
            charged(rows_of(&[3]), cost)
        };
        assert_eq!(
            family(&[Part::Cost], &with_a_row(90), &with_a_row(288), &no_row),
            None
        );
        assert_eq!(
            family(
                &[Part::Cost, Part::Result],
                &loaded(90),
                &loaded(288),
                &no_row
            ),
            None
        );
        let one_seek_more = charged(
            rows_of(&[]),
            OperationCost {
                seek_count: 4,
                storage_loaded_bytes: 288,
                hash_node_calls: 2,
                ..Default::default()
            },
        );
        assert_eq!(
            family(&[Part::Cost], &loaded(90), &one_seek_more, &no_row),
            None
        );
        assert_eq!(
            family(&[Part::Cost], &loaded(90), &loaded(288), &shown),
            None
        );
        // The candidate has a row.
        let with_a_row = read_step(rows_of(&[3]), 3);
        assert_eq!(family(&parts, &was, &with_a_row, &shown), None);
        // It was charged more than the reference, in the seeks, in the
        // bytes loaded or in the hash calls; or less than the read that
        // finds nothing at the end of the range, in any of the three; or
        // bytes written, or a hash call of the other kind, that the
        // reference was not charged.
        let cost = |seeks: u32, loaded: u64, hashes: u32| OperationCost {
            seek_count: seeks,
            storage_loaded_bytes: loaded,
            hash_node_calls: hashes,
            ..Default::default()
        };
        let was_charged = charged(rows_of(&[3, 2, 1]), cost(5, 90, 4));
        let least = charged(rows_of(&[]), cost(2, 30, 1));
        let against = Behind {
            beyond: &least,
            ..shown
        };
        let with = |cost: OperationCost| {
            let is = charged(rows_of(&[]), cost);
            family(&parts, &was_charged, &is, &against)
        };
        assert_eq!(with(cost(3, 40, 2)), of_the_family);
        assert_eq!(with(cost(5, 90, 4)), of_the_family);
        assert_eq!(with(cost(2, 30, 1)), of_the_family);
        let outside = [
            cost(6, 40, 2),
            cost(3, 91, 2),
            cost(3, 40, 5),
            cost(1, 40, 2),
            cost(3, 29, 2),
            cost(3, 40, 0),
        ];
        for cost in outside {
            assert_eq!(with(cost.clone()), None, "{cost:?}");
        }
        let mut written = cost(3, 40, 2);
        written.storage_cost.added_bytes = 1;
        assert_eq!(with(written), None);
        let mut replaced = cost(3, 40, 2);
        replaced.storage_cost.replaced_bytes = 1;
        assert_eq!(with(replaced), None);
        let mut of_the_other_kind = cost(3, 40, 2);
        of_the_other_kind.sinsemilla_hash_calls = 1;
        assert_eq!(with(of_the_other_kind), None);
        // The reference has no row, or one of the two failed.
        let no_row = read_step(rows_of(&[]), 5);
        assert_eq!(family(&parts, &no_row, &is, &shown), None);
        let failed = read_step(Outcome::Failed("PathKeyNotFound".to_string()), 3);
        assert_eq!(family(&parts, &was, &failed, &shown), None);
        assert_eq!(family(&parts, &failed, &is, &shown), None);
        // A key at or past the end of the range.
        let a_key = read_step(rows_of(&[9]), 2);
        let beyond = Behind {
            beyond: &a_key,
            ..shown
        };
        assert_eq!(family(&parts, &was, &is, &beyond), None);
        // No left record behind the subtree that the reference holds; a
        // record behind it that is none of them; something behind it on
        // the candidate; another root hash.
        let none_left = Behind { left: 0, ..shown };
        assert_eq!(family(&parts, &was, &is, &none_left), None);
        let another_record = Behind {
            left_alone: false,
            ..shown
        };
        assert_eq!(family(&parts, &was, &is, &another_record), None);
        let beside = Behind {
            beside: true,
            ..shown
        };
        assert_eq!(family(&parts, &was, &is, &beside), None);
        let another_root = Behind {
            one_root: false,
            ..shown
        };
        assert_eq!(family(&parts, &was, &is, &another_root), None);
        // The reference's rows are not the rows of the range, or not in
        // their order from the right.
        let fewer = read_step(rows_of(&[1, 2]), 5);
        let another_range = Behind {
            ascending: &fewer,
            ..shown
        };
        assert_eq!(family(&parts, &was, &is, &another_range), None);
        let from_the_left_still = read_step(rows_of(&[1, 2, 3]), 5);
        assert_eq!(family(&parts, &from_the_left_still, &is, &shown), None);
        // The read from left to right failed, or returned as many rows
        // as its limit lets it: not shown to be the whole range.
        let unread = read_step(Outcome::Failed("PathKeyNotFound".to_string()), 5);
        let not_shown = Behind {
            ascending: &unread,
            ..shown
        };
        assert_eq!(family(&parts, &was, &is, &not_shown), None);
        let filled = Behind {
            whole_below: Some(3),
            ..shown
        };
        assert_eq!(family(&parts, &was, &is, &filled), None);
        let whole = Behind {
            whole_below: Some(4),
            ..shown
        };
        assert_eq!(family(&parts, &was, &is, &whole), of_the_family);
    }

    /// The rows of a read from right to left with a limit are the last
    /// rows of the range, the last first: the limit is applied after the
    /// reversal. The first rows of the range, which a limit before the
    /// reversal would keep, are another set, and an answer with them is
    /// of no family. A record with one list of items is turned as rows
    /// are.
    #[test]
    fn the_rows_of_a_read_past_the_last_key_are_cut_to_the_limit_after_the_reversal() {
        let known = Known::default();
        let from_the_left = read_step(rows_of(&[1, 2, 3]), 5);
        let nothing = read_step(rows_of(&[]), 2);
        let shown = Behind {
            left: 2,
            left_alone: true,
            beside: false,
            one_root: true,
            ascending: &from_the_left,
            beyond: &nothing,
            limit: Some(2),
            whole_below: None,
        };
        let parts = [Part::Cost, Part::Result];
        let is = read_step(rows_of(&[]), 3);
        let family = |rows: &[u8]| {
            let was = read_step(rows_of(rows), 5);
            known.family_past_the_last_key(&parts, &was, &is, &shown)
        };
        assert_eq!(family(&[3, 2]), Some(Family::PastTheLastKey));
        assert_eq!(family(&[2, 1]), None);
        assert_eq!(family(&[3, 2, 1]), None);
        assert_eq!(family(&[3]), None);

        let entries = |values: &[i128]| {
            let items = values.iter().map(|value| vec![Field::Number(*value)]);
            let fields = vec![
                ("axis", Field::Word("sum")),
                ("entries", Field::List(items.collect())),
                ("skipped", Field::Absent),
            ];
            Outcome::Returned(Value::Record("axis-entries", fields))
        };
        let from_the_left = read_step(entries(&[10, 20, 30]), 5);
        let nothing = read_step(entries(&[]), 2);
        let shown = Behind {
            ascending: &from_the_left,
            beyond: &nothing,
            whole_below: Some(usize::from(u16::MAX)),
            ..shown
        };
        let is = read_step(entries(&[]), 3);
        let family = |values: &[i128]| {
            let was = read_step(entries(values), 5);
            known.family_past_the_last_key(&parts, &was, &is, &shown)
        };
        assert_eq!(family(&[30, 20]), Some(Family::PastTheLastKey));
        assert_eq!(family(&[20, 10]), None);
        // Another field of the record differs.
        let of_another_axis = Outcome::Returned(Value::Record(
            "axis-entries",
            vec![
                ("axis", Field::Word("count")),
                ("entries", Field::List(Vec::new())),
                ("skipped", Field::Absent),
            ],
        ));
        let was = read_step(entries(&[30, 20]), 5);
        let is = read_step(of_another_axis, 3);
        assert_eq!(
            known.family_past_the_last_key(&parts, &was, &is, &shown),
            None
        );
    }

    /// An operation is a read of one subtree from right to left by a
    /// range with an exclusive end in two forms: a query with one such
    /// range and no subquery, and a bounded band of an axis in descending
    /// order whose upper bound is below the greatest value of the axis.
    /// It goes through the transaction of the block. Every other read is
    /// none: from left to right, with an inclusive end or no end, with a
    /// second item or a subquery, through a snapshot, a band up to the
    /// greatest value, a page at a rank. The subtree of a band is the
    /// one its axis is stored in, which for the big sum axis is that of
    /// the sum axis.
    #[test]
    fn a_read_from_right_to_left_by_an_exclusive_end_is_found_in_its_two_forms_alone() {
        let query = |items: Vec<QueryItem>| Query {
            path: vec![b"s".to_vec()],
            items,
            subquery_path: None,
            subquery_all: false,
            limit: Some(2),
            left_to_right: false,
            raw: true,
        };
        let to_nine = || vec![QueryItem::RangeTo(vec![9])];
        let read = |query: Query| Op::Read(Read::Query(query));
        let in_s = Place {
            path: vec![b"s".to_vec()],
            secondary: None,
            data: Keyspace::Nodes,
        };
        let back = read_back(&read(query(to_nine()))).expect("a read from right to left");
        assert_eq!(back.place, in_s);
        assert_eq!((back.limit, back.whole_below), (Some(2), None));
        let from_the_left = Query {
            limit: None,
            left_to_right: true,
            ..query(to_nine())
        };
        assert_eq!(back.ascending, Read::Query(from_the_left));
        let beyond = Query {
            limit: Some(1),
            left_to_right: true,
            ..query(vec![QueryItem::RangeFrom(vec![9])])
        };
        assert_eq!(back.beyond, Read::Query(beyond));
        let between = vec![QueryItem::Range(vec![1], vec![9])];
        assert!(read_back(&read(query(between))).is_some());
        let through_the_block = TransactionOp::BlockRead(Read::Query(query(to_nine())));
        assert!(read_back(&Op::Transaction(through_the_block)).is_some());
        let through_a_snapshot = TransactionOp::SnapshotRead(Read::Query(query(to_nine())));
        assert_eq!(read_back(&Op::Transaction(through_a_snapshot)), None);
        let others = [
            vec![QueryItem::RangeInclusive(vec![1], vec![9])],
            vec![QueryItem::RangeFull],
            vec![QueryItem::RangeFrom(vec![1])],
            vec![QueryItem::RangeAfter(vec![1])],
            vec![QueryItem::Key(vec![1])],
            vec![QueryItem::RangeTo(vec![9]), QueryItem::Key(vec![1])],
            Vec::new(),
        ];
        for items in others {
            assert_eq!(read_back(&read(query(items.clone()))), None, "{items:?}");
        }
        let from_the_left = Query {
            left_to_right: true,
            ..query(to_nine())
        };
        assert_eq!(read_back(&read(from_the_left)), None);
        let into_every_tree = Query {
            subquery_all: true,
            ..query(to_nine())
        };
        assert_eq!(read_back(&read(into_every_tree)), None);
        let down_a_path = Query {
            subquery_path: Some(vec![b"t".to_vec()]),
            ..query(to_nine())
        };
        assert_eq!(read_back(&read(down_a_path)), None);

        let ranked = || vec![b"r".to_vec()];
        let band = |axis: IndexAxis, hi: i128, descending: bool| {
            let band = AxisQuery::bounded(axis, -5, hi, 3, descending);
            Op::Read(Read::PathQuery {
                query: Box::new(PathQuery::new_axis(ranked(), band)),
                proven: true,
            })
        };
        let back = read_back(&band(IndexAxis::Sum, 7, true)).expect("a band");
        let of_the_axis = Place {
            path: ranked(),
            secondary: Some(IndexAxis::Sum.tag()),
            data: Keyspace::Nodes,
        };
        assert_eq!(back.place, of_the_axis);
        let greatest_limit = usize::from(u16::MAX);
        assert_eq!(
            (back.limit, back.whole_below),
            (Some(3), Some(greatest_limit))
        );
        let from_the_left = |lo: i128, hi: i128, limit: u16| {
            let band = AxisQuery::bounded(IndexAxis::Sum, lo, hi, limit, false);
            Read::PathQuery {
                query: Box::new(PathQuery::new_axis(ranked(), band)),
                proven: false,
            }
        };
        assert_eq!(back.ascending, from_the_left(-5, 7, u16::MAX));
        assert_eq!(back.beyond, from_the_left(8, i128::MAX, 1));
        assert_eq!(read_back(&band(IndexAxis::Sum, 7, false)), None);
        // Each axis is stored under its own tag, but for the big sum
        // axis, which is stored under the tag of the sum axis.
        let stored_under = |axis: IndexAxis| {
            let back = read_back(&band(axis, 7, true)).expect("a band");
            assert_eq!(back.place.path, ranked(), "{axis:?}");
            back.place.secondary
        };
        for axis in [IndexAxis::Count, IndexAxis::Sum, IndexAxis::Avg] {
            assert_eq!(stored_under(axis), Some(axis.tag()), "{axis:?}");
        }
        assert_eq!(stored_under(IndexAxis::BigSum), Some(IndexAxis::Sum.tag()));
        assert_ne!(IndexAxis::BigSum.tag(), IndexAxis::Sum.tag());
        // A band up to the greatest value of its axis is a range with no
        // end, and one below the least value holds nothing.
        let greatest_sum = i128::from(i64::MAX);
        assert_eq!(read_back(&band(IndexAxis::Sum, greatest_sum, true)), None);
        assert!(read_back(&band(IndexAxis::Sum, greatest_sum - 1, true)).is_some());
        let least_sum = i128::from(i64::MIN);
        assert!(read_back(&band(IndexAxis::Sum, least_sum, true)).is_some());
        assert_eq!(read_back(&band(IndexAxis::Sum, least_sum - 1, true)), None);
        let greatest_count = i128::from(u64::MAX);
        assert_eq!(
            read_back(&band(IndexAxis::Count, greatest_count, true)),
            None
        );
        assert!(read_back(&band(IndexAxis::Count, greatest_count - 1, true)).is_some());
        assert!(read_back(&band(IndexAxis::Count, 0, true)).is_some());
        assert_eq!(read_back(&band(IndexAxis::Count, -1, true)), None);
        assert_eq!(read_back(&band(IndexAxis::Avg, i128::MAX, true)), None);
        assert!(read_back(&band(IndexAxis::Avg, i128::MAX - 1, true)).is_some());
        assert_eq!(read_back(&band(IndexAxis::BigSum, i128::MAX, true)), None);
        assert!(read_back(&band(IndexAxis::BigSum, i128::MAX - 1, true)).is_some());
        let page = AxisQuery::top_k(IndexAxis::Sum, 3, 0, true);
        let page = Op::Read(Read::PathQuery {
            query: Box::new(PathQuery::new_axis(ranked(), page)),
            proven: false,
        });
        assert_eq!(read_back(&page), None);
    }
}
