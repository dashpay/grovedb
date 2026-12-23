//! A host that is behind inside a subtree that leaves
//! (`engine::lignin::inside`).
//!
//! On grove version 6 a write stops at the Merk it changed, and the cell
//! of the element that hosts the Merk keeps the pointer it had: at the
//! root of before the write, which the write may have removed or put
//! another node above. A finalize names the root again. Where the tree
//! that holds such an element is removed first, with what it holds, no
//! finalize comes to the element: its cell stays in its page for the
//! reclaimer, which follows every pointer it finds, and so does the
//! physical checker. So the engine names the roots in the element's node
//! before it applies the group that drops the tree.
//!
//! The differential fuzzer found the first of these histories in its
//! first run on grove version 6 ([`the_history_the_fuzzer_found`]).
//!
//! Every history here is run on LigninDB and on RocksDB, on grove version
//! 5 and on grove version 6, and every answer, every cost and every root
//! hash it reads is compared. On LigninDB the physical checker reads the
//! store, the reclaimer then takes out what the history dropped, and
//! nothing of it is left: a cell that no pointer leads to would stay.

use grovedb_merk::{
    store::lignin::{hash::MerkHashRules, LigninNodeStore},
    TreeType,
};
use grovedb_storage::prefix::build_prefix;
use grovedb_version::version::{v5::GROVE_V5, v6::GROVE_V6, GroveVersion};

use super::{
    super::named,
    append_only::{check, Answer, History},
    indexed::{Count, Indexed},
    Lignin, LigninEngine,
};
use crate::{
    batch::{QualifiedGroveDbOp, SubelementsDeletionBehavior},
    engine::{lignin::hosts_named_first, Engine},
    operations::delete::{ClearOptions, DeleteOptions},
    reference_path::ReferencePathType,
    Element, GroveDb,
};

/// The two grove versions every history runs on, each with its number: a
/// write of the first carries into every element above it, and one of
/// the second stops.
const VERSIONS: [(usize, &GroveVersion); 2] = [(5, &GROVE_V5), (6, &GROVE_V6)];

const TOP: &[u8] = b"top";
const AT: &[u8] = b"at";
/// The key of an item beside the tree `at`, which comes before it in its
/// Merk: `at` is the last element of the Merk that the clear of these
/// histories walks.
///
/// With an element after the tree, a clear that removes subtrees
/// (`ClearOptions::allow_deleting_subtrees`) does not answer the same
/// every time on RocksDB, on grove version 5 as on grove version 6: it
/// is taken, or refused as corrupted data. LigninDB takes it. That is
/// RocksDB's, and no part of the rule these tests hold; the history has
/// no such element, so that the two engines can be held to each other.
const BEFORE: &[u8] = b"an item";
const MID: &[u8] = b"mid";
const LEAF: &[u8] = &[0];

fn flags() -> Option<Vec<u8>> {
    Some(vec![0, 0, 0])
}

fn tree() -> Element {
    Element::empty_tree_with_flags(flags())
}

fn item(n: u8) -> Element {
    Element::new_item_with_flags(vec![n; 8], flags())
}

fn owned(segments: &[&[u8]]) -> Vec<Vec<u8>> {
    segments.iter().map(|segment| segment.to_vec()).collect()
}

/// How the writes of a history leave the host of a Merk behind, inside
/// the tree `at` of the tree `top`.
#[derive(Clone, Copy, Debug)]
enum Stopped {
    /// The cell of the host points at the root of its Merk, and a write
    /// that stops removes that node: the Merk has no node.
    Emptied,
    /// The cell points at no root, and a write that stops makes one.
    Filled,
    /// The cell points at the root, and writes that stop put nodes and
    /// remove the first until another node is the root.
    AnotherRoot,
    /// The same with nothing removed: the first root is a node below
    /// another.
    Grown,
    /// The host is in a tree `mid` of `at`, one level further down, and
    /// a write stops at `mid` as well: the element of `mid` is behind
    /// too.
    Deeper,
    /// The host is the element of an indexed tree, which hosts a primary
    /// and a secondary: the write stops at the primary.
    Indexed,
}

const STOPPED: [Stopped; 6] = [
    Stopped::Emptied,
    Stopped::Filled,
    Stopped::AnotherRoot,
    Stopped::Grown,
    Stopped::Deeper,
    Stopped::Indexed,
];

impl Stopped {
    /// How many hosts are behind strictly inside `at` when it leaves, on
    /// a grove version whose writes stop: the host of each Merk below
    /// `at` that a write stopped at. A batch that makes trees and writes
    /// into them carries them into the highest Merk it writes itself, and
    /// stops there.
    fn behind(self) -> usize {
        match self {
            Self::Deeper => 2,
            _ => 1,
        }
    }
}

/// How the tree `at` leaves, with what it holds.
#[derive(Clone, Copy, Debug)]
enum Leaves {
    /// A batch removes the tree with its children.
    BatchDelete,
    /// A delete of the element with no batch.
    Delete,
    /// A clear of the tree `top`, which removes the element of `at`.
    Clear,
    /// A batch writes an item over the tree.
    Over,
}

/// What becomes of the transaction once the tree has left.
#[derive(Clone, Copy, Debug)]
enum Ends {
    Committed,
    RolledBack,
}

/// The writes of a history up to where `at` leaves, through `tx`.
fn stop_inside<'db, E: Engine>(
    h: &mut History<'db, E>,
    tx: &crate::Transaction<'db, E>,
    stopped: Stopped,
) {
    let (db, v) = (h.db, h.v);
    let only = QualifiedGroveDbOp::insert_only_known_to_not_already_exist_op;
    let leaf: &[&[u8]] = match stopped {
        Stopped::Deeper => &[TOP, AT, MID, LEAF],
        _ => &[TOP, AT, LEAF],
    };
    let put = |n: u8| only(owned(leaf), vec![n], item(n));
    let del = |n: u8| QualifiedGroveDbOp::delete_op(owned(leaf), vec![n]);
    let trees = || match stopped {
        Stopped::Deeper => vec![
            only(owned(&[TOP]), AT.to_vec(), tree()),
            only(owned(&[TOP, AT]), MID.to_vec(), tree()),
            only(owned(&[TOP, AT, MID]), LEAF.to_vec(), tree()),
        ],
        _ => vec![
            only(owned(&[TOP]), AT.to_vec(), tree()),
            only(owned(&[TOP, AT]), LEAF.to_vec(), tree()),
        ],
    };
    let batches: Vec<Vec<QualifiedGroveDbOp>> = match stopped {
        Stopped::Emptied => vec![[trees(), vec![put(1)]].concat(), vec![del(1)]],
        Stopped::Filled => vec![trees(), vec![put(1)]],
        Stopped::AnotherRoot => vec![
            [trees(), vec![put(4)]].concat(),
            (5..=9).map(put).collect(),
            vec![del(4)],
            vec![del(5), del(6)],
        ],
        Stopped::Grown => vec![[trees(), vec![put(4)]].concat(), (5..=9).map(put).collect()],
        Stopped::Deeper => vec![
            [trees(), vec![put(4)]].concat(),
            (5..=9).map(put).collect(),
            vec![only(owned(&[TOP, AT, MID]), b"beside".to_vec(), item(1))],
        ],
        Stopped::Indexed => {
            let made = db.insert(&[TOP], AT, tree(), None, Some(tx), v);
            h.read("at", made);
            let made = db.insert(&[TOP, AT], LEAF, Count::empty(), None, Some(tx), v);
            h.read("indexed", made);
            for n in 0..6 {
                let child = Count::insert(db, leaf, &[n], Count::leaf(n.into()), Some(tx), v);
                h.read("child", child);
            }
            let gone = Count::delete(db, leaf, &[0], Some(tx), v);
            h.read("child removed", gone);
            Vec::new()
        }
    };
    for ops in batches {
        h.read("stopped", db.apply_batch(ops, None, Some(tx), v));
    }
}

/// Removes the tree `at` through `tx`, with what it holds.
fn leave<'db, E: Engine>(h: &mut History<'db, E>, tx: &crate::Transaction<'db, E>, leaves: Leaves) {
    let (db, v) = (h.db, h.v);
    match leaves {
        Leaves::BatchDelete => {
            let removal = vec![QualifiedGroveDbOp::delete_tree_op(
                owned(&[TOP]),
                AT.to_vec(),
                TreeType::NormalTree,
                SubelementsDeletionBehavior::DeleteChildren,
            )];
            h.read("left", db.apply_batch(removal, None, Some(tx), v));
        }
        Leaves::Delete => {
            let options = DeleteOptions {
                allow_deleting_non_empty_trees: true,
                deleting_non_empty_trees_returns_error: false,
                ..Default::default()
            };
            h.read("left", db.delete(&[TOP], AT, Some(options), Some(tx), v));
        }
        Leaves::Clear => {
            let options = ClearOptions {
                check_for_subtrees: true,
                allow_deleting_subtrees: true,
                trying_to_clear_with_subtrees_returns_error: false,
                ..Default::default()
            };
            let cleared = db.clear_subtree(&[TOP], Some(options), Some(tx), v);
            h.plain("left", cleared);
        }
        Leaves::Over => {
            let over =
                QualifiedGroveDbOp::insert_or_replace_op(owned(&[TOP]), AT.to_vec(), item(3));
            h.read("left", db.apply_batch(vec![over], None, Some(tx), v));
        }
    }
}

/// A tree `top` that is committed, and in a transaction: a tree `at` in
/// it that holds a host which the writes leave behind (`stopped`), and
/// then `at` removed with what it holds (`leaves`), with no finalize
/// between.
fn left<'db, E: Engine>(
    db: &'db GroveDb<E>,
    v: &'db GroveVersion,
    (stopped, leaves, ends): (Stopped, Leaves, Ends),
) -> Vec<Answer> {
    let mut h = History::new(db, v);
    h.write(
        "top",
        db.insert(&[] as &[&[u8]], TOP, tree(), None, None, v),
    );
    h.write("before", db.insert(&[TOP], BEFORE, item(2), None, None, v));
    let tx = db.start_transaction();
    stop_inside(&mut h, &tx, stopped);
    leave(&mut h, &tx, leaves);
    match ends {
        Ends::Committed => {
            h.read("finalized", db.finalize(&tx, v));
            h.read("root in the transaction", db.root_hash(Some(&tx), v));
            h.read("committed", db.commit_transaction(tx));
        }
        Ends::RolledBack => {
            h.plain("rolled back", db.rollback_transaction(&tx));
            drop(tx);
        }
    }
    h.element("at", db.get(&[TOP], AT, None, v));
    h.element("before", db.get(&[TOP], BEFORE, None, v));
    h.read("root", db.root_hash(None, v));
    let issues = db.verify_grovedb(None, true, false, v);
    assert_eq!(issues.expect("a check").len(), 0);
    h.answers
}

/// Has the reclaimer of `db` take out everything that waits, and gives
/// what the physical checker then counts of what dropped Merks left, in
/// a store that it has to find sound: the cells that are reached from
/// their records, the entries of the Merks below them, the dropped Merks
/// that have their record, and the cells that are of no Merk in use.
///
/// The engine's own reclaimer runs beside these calls. What is left when
/// a round can do no more waits for the next commit, which is made, of a
/// record of no tree.
fn left_once_reclaimed(db: &Lignin, v: &GroveVersion) -> [u64; 4] {
    let database = db.engine().database();
    let settled = (0..64).any(|_| {
        let mut round = database.reclaim();
        for _ in 0..10_000 {
            if !round.more {
                break;
            }
            round = database.reclaim();
        }
        let done = round.waiting == 0 && !round.more;
        if !done {
            (db.put_aux(b"reclaimed", b"", None, None).unwrap()).expect("a commit");
        }
        done
    });
    assert!(settled, "the reclaiming did not come to an end");
    let stats = database.stats();
    let failed = (stats.background.reclaim_errors, stats.reclaimed.given_up);
    assert_eq!(failed, (0, 0), "{:?}", stats.background.last_error);
    let mut rules = MerkHashRules::for_check(v);
    let report = database.verify(Some(&mut rules));
    assert!(report.is_sound(), "{:#?}", report.findings);
    let census = report.census;
    [
        census.left_cells,
        census.left_over_entries,
        census.dropped_merks,
        census.cells - census.live_cells,
    ]
}

/// Runs the history `$history` with `$with` on LigninDB and on RocksDB
/// and holds every answer, every cost and every root hash of the first to
/// the second. Every call that is named as one of `$taken` was taken. The
/// reclaimer then takes out what the history dropped, and leaves nothing
/// of it: no cell, no entry and no record of a dropped Merk. The physical
/// checker reads the store of LigninDB before that, after it and once the
/// database is closed. Gives how many hosts LigninDB named before a group
/// that drops what they are inside.
macro_rules! as_on_rocksdb {
    ($history:ident($with:expr), $v:expr, $case:expr, $taken:expr) => {{
        let (v, case): (&'static GroveVersion, String) = ($v, $case);
        let dir = tempfile::tempdir().expect("a directory");
        hosts_named_first();
        let on_lignin = {
            let db = Lignin::open_with_engine(dir.path()).expect("a database");
            let answers = $history(&db, v, $with);
            let named = hosts_named_first();
            let mut rules = MerkHashRules::for_check(v);
            let report = db.engine().database().verify(Some(&mut rules));
            assert!(report.is_sound(), "{case}: {:#?}", report.findings);
            assert_eq!(left_once_reclaimed(&db, v), [0; 4], "{case}");
            db.flush().expect("a flush");
            (answers, named)
        };
        let (on_lignin, named) = on_lignin;
        for call in $taken {
            assert!(taken(&on_lignin, call), "{case}: {on_lignin:#?}");
        }
        check(dir.path(), v);
        // Without RocksDB among the crates there is nothing to hold the
        // answers to: the store is sound.
        #[cfg(not(feature = "rocksdb_storage"))]
        drop((on_lignin, case));
        #[cfg(feature = "rocksdb_storage")]
        {
            let dir = tempfile::tempdir().expect("a directory");
            let db = GroveDb::<crate::RocksDbEngine>::open_with_engine(dir.path());
            let db = db.expect("RocksDB");
            let on_rocksdb = $history(&db, v, $with);
            assert_eq!(on_lignin.len(), on_rocksdb.len(), "{case}");
            for (step, (lignin, rocksdb)) in on_lignin.iter().zip(&on_rocksdb).enumerate() {
                assert_eq!(lignin, rocksdb, "{case}: call {step}");
            }
        }
        named
    }};
}

/// Whether every call of `answers` named `call` was taken.
fn taken(answers: &[Answer], call: &str) -> bool {
    let mut calls = answers.iter().filter(|(named, ..)| named == call);
    calls.all(|(.., said)| said.starts_with("Ok("))
}

/// However a write that stops leaves the host of its Merk behind, where
/// the tree that holds the host leaves as `leaves` says the store is
/// sound once the transaction is committed, and once it is rolled back:
/// the host is named with the roots its Merks have before the group that
/// drops the tree is applied, on a grove version whose writes stop, and
/// no host is named on one whose writes carry. Every answer is the one
/// of RocksDB.
fn named_first_where_the_tree_leaves_by(leaves: Leaves) {
    for stopped in STOPPED {
        for ends in [Ends::Committed, Ends::RolledBack] {
            for (number, v) in VERSIONS {
                let case = format!("{stopped:?}, {leaves:?}, {ends:?}, grove version {number}");
                let taken = ["stopped", "left", "finalized", "committed"];
                let named = as_on_rocksdb!(left((stopped, leaves, ends)), v, case.clone(), taken);
                let behind = match number {
                    6 => stopped.behind(),
                    _ => 0,
                };
                assert_eq!(named, behind, "{case}");
            }
        }
    }
}

#[test]
fn a_host_that_is_behind_inside_a_tree_that_a_batch_removes_is_named_first() {
    named_first_where_the_tree_leaves_by(Leaves::BatchDelete);
}

#[test]
fn a_host_that_is_behind_inside_a_tree_that_a_delete_removes_is_named_first() {
    named_first_where_the_tree_leaves_by(Leaves::Delete);
}

#[test]
fn a_host_that_is_behind_inside_a_tree_that_a_clear_above_removes_is_named_first() {
    named_first_where_the_tree_leaves_by(Leaves::Clear);
}

#[test]
fn a_host_that_is_behind_inside_a_tree_that_an_item_is_written_over_is_named_first() {
    named_first_where_the_tree_leaves_by(Leaves::Over);
}

/// A group that is refused after its hosts were named leaves the naming:
/// the hosts point at the roots their Merks have, and stay marked. A
/// write that stops below one afterwards leaves it behind again, and the
/// group that drops the tree then names it once more.
#[cfg(all(feature = "full", grovedb_test_engine = "lignin"))]
#[test]
fn a_group_that_is_refused_leaves_its_hosts_named_and_marked() {
    let v = &GROVE_V6;
    let dir = tempfile::tempdir().expect("a directory");
    {
        let db = Lignin::open_with_engine(dir.path()).expect("a database");
        let mut h = History::new(&db, v);
        h.write(
            "top",
            db.insert(&[] as &[&[u8]], TOP, tree(), None, None, v),
        );
        h.write(
            "other",
            db.insert(&[] as &[&[u8]], b"other", tree(), None, None, v),
        );
        let before = db.root_hash(None, v).unwrap().expect("a root hash");
        let tx = db.start_transaction();
        stop_inside(&mut h, &tx, Stopped::Grown);
        hosts_named_first();
        // The removal of `at`, and a put into a tree that no write of the
        // transaction stopped at yet, whose host the group marks: the
        // engine fails where it has marked it, after the look named the
        // host inside `at`.
        let removal = || {
            QualifiedGroveDbOp::delete_tree_op(
                owned(&[TOP]),
                AT.to_vec(),
                TreeType::NormalTree,
                SubelementsDeletionBehavior::DeleteChildren,
            )
        };
        let beside =
            QualifiedGroveDbOp::insert_or_replace_op(owned(&[b"other"]), b"k".to_vec(), item(9));
        let refused = crate::engine::lignin::failing_to_mark_after(0, || {
            db.apply_batch(vec![removal(), beside], None, Some(&tx), v)
                .unwrap()
        });
        refused.expect_err("the engine fails where it marks the host");
        assert_eq!(hosts_named_first(), 1);
        // The tree is there still, and is written again: its host is
        // left behind once more.
        let only = QualifiedGroveDbOp::insert_only_known_to_not_already_exist_op;
        let more = (10..=30)
            .map(|n| only(owned(&[TOP, AT, LEAF]), vec![n], item(n)))
            .collect();
        (db.apply_batch(more, None, Some(&tx), v).unwrap()).expect("a write that stops");
        let fewer = (4..=12)
            .map(|n| QualifiedGroveDbOp::delete_op(owned(&[TOP, AT, LEAF]), vec![n]))
            .collect();
        (db.apply_batch(fewer, None, Some(&tx), v).unwrap()).expect("a write that stops");
        (db.apply_batch(vec![removal()], None, Some(&tx), v).unwrap()).expect("the removal");
        assert_eq!(hosts_named_first(), 1);
        db.finalize(&tx, v).unwrap().expect("the finalize");
        db.commit_transaction(tx).unwrap().expect("the commit");
        assert_eq!(db.root_hash(None, v).unwrap().expect("a root hash"), before);
        db.flush().expect("a flush");
    }
    check(dir.path(), v);
}

/// What the tree `at` holds when it leaves that is no host behind.
#[derive(Clone, Copy, Debug)]
enum NotBehind {
    /// A tree that no write of the transaction stopped at: the one write
    /// stops at `at` itself, whose element the removal takes away.
    NotWritten,
    /// A tree whose boundary was given, which puts its mark, and that no
    /// write stopped at: its host names its root.
    Given,
    /// A tree that keeps its data flat, which writes stopped at: its host
    /// has no root to point at.
    Flat,
    /// A tree that a write stopped at, and a finalize before `at` leaves:
    /// the finalize named the root and took the mark.
    Carried,
}

/// The trees `top`, `at` and a tree in `at` that are committed, and in a
/// transaction what `kind` says, and then `at` removed with what it
/// holds.
fn nothing_behind<'db, E: Engine>(
    db: &'db GroveDb<E>,
    v: &'db GroveVersion,
    kind: NotBehind,
) -> Vec<Answer> {
    let mut h = History::new(db, v);
    h.write(
        "top",
        db.insert(&[] as &[&[u8]], TOP, tree(), None, None, v),
    );
    h.write("at", db.insert(&[TOP], AT, tree(), None, None, v));
    h.write("leaf", db.insert(&[TOP, AT], LEAF, tree(), None, None, v));
    let first = db.insert(&[TOP, AT, LEAF], &[1], item(1), None, None, v);
    h.write("item", first);
    let tx = db.start_transaction();
    match kind {
        NotBehind::NotWritten => {
            let beside = db.insert(&[TOP, AT], b"beside", item(2), None, Some(&tx), v);
            h.read("stopped", beside);
        }
        NotBehind::Given => {
            let given = db.give_boundary(&owned(&[TOP, AT, LEAF]), &tx, v);
            h.plain("given", given);
        }
        NotBehind::Flat => {
            let flat = Element::empty_mmr_tree_with_flags(flags());
            let made = db.insert(&[TOP, AT], b"flat", flat, None, Some(&tx), v);
            h.read("stopped", made);
            for n in 0..3 {
                let appended = db.mmr_tree_append(&[TOP, AT], b"flat", vec![n; 40], Some(&tx), v);
                h.read("stopped", appended.map_ok(|(_, count)| count));
            }
        }
        NotBehind::Carried => {
            let second = db.insert(&[TOP, AT, LEAF], &[2], item(2), None, Some(&tx), v);
            h.read("stopped", second);
            h.read("finalized", db.finalize(&tx, v));
        }
    }
    leave(&mut h, &tx, Leaves::BatchDelete);
    h.read("finalized", db.finalize(&tx, v));
    h.read("committed", db.commit_transaction(tx));
    h.read("root", db.root_hash(None, v));
    h.answers
}

/// A group that drops a tree names no host inside it that is not behind,
/// on either grove version: one that no write stopped below, one whose
/// boundary was given and not written, one of a tree that keeps its data
/// flat, and one that a finalize carried.
#[test]
fn a_tree_that_leaves_with_no_host_behind_inside_it_has_nothing_named() {
    for kind in [
        NotBehind::NotWritten,
        NotBehind::Given,
        NotBehind::Flat,
        NotBehind::Carried,
    ] {
        for (number, v) in VERSIONS {
            let case = format!("{kind:?}, grove version {number}");
            let taken = ["stopped", "given", "left", "finalized", "committed"];
            let named = as_on_rocksdb!(nothing_behind(kind), v, case.clone(), taken);
            assert_eq!(named, 0, "{case}");
        }
    }
}

/// Two trees of `top`, each with a host inside it that the writes leave
/// behind, the marks of the second coming after those of the first in the
/// order of the marks. Then the first is removed, and the second is read
/// after the finalize.
fn beside<'db, E: Engine>(db: &'db GroveDb<E>, v: &'db GroveVersion, _: ()) -> Vec<Answer> {
    const OTHER: &[u8] = b"at and more";
    let mut h = History::new(db, v);
    h.write(
        "top",
        db.insert(&[] as &[&[u8]], TOP, tree(), None, None, v),
    );
    let tx = db.start_transaction();
    stop_inside(&mut h, &tx, Stopped::Grown);
    let only = QualifiedGroveDbOp::insert_only_known_to_not_already_exist_op;
    let put = |n: u8| only(owned(&[TOP, OTHER, LEAF]), vec![n], item(n));
    let made = vec![
        only(owned(&[TOP]), OTHER.to_vec(), tree()),
        only(owned(&[TOP, OTHER]), LEAF.to_vec(), tree()),
        put(4),
    ];
    h.read("stopped", db.apply_batch(made, None, Some(&tx), v));
    let more = (5..=9).map(put).collect();
    h.read("stopped", db.apply_batch(more, None, Some(&tx), v));
    leave(&mut h, &tx, Leaves::BatchDelete);
    h.read("finalized", db.finalize(&tx, v));
    h.read("committed", db.commit_transaction(tx));
    for n in 4..=9 {
        h.element("kept", db.get(&[TOP, OTHER, LEAF], &[n], None, v));
    }
    h.read("root", db.root_hash(None, v));
    let issues = db.verify_grovedb(None, true, false, v);
    assert_eq!(issues.expect("a check").len(), 0);
    h.answers
}

/// A host that is behind beside the tree that leaves is not named: it is
/// the finalize's, which carries its Merk as after any write that
/// stopped.
#[test]
fn a_host_that_is_behind_beside_the_tree_that_leaves_is_left_to_the_finalize() {
    for (number, v) in VERSIONS {
        let case = format!("grove version {number}");
        let taken = ["stopped", "left", "finalized", "committed", "kept"];
        let named = as_on_rocksdb!(beside(()), v, case.clone(), taken);
        assert_eq!(named, usize::from(number == 6), "{case}");
    }
}

/// In a process in which no mark was put, a group that drops a tree reads
/// no mark: on grove versions 1 to 5 a group is applied as it was before
/// the look. Where a write stopped, the marks under the tree that leaves
/// are read once, by the group that drops it, and a group that removes an
/// element which hosts no subtree reads none.
#[cfg(all(feature = "full", grovedb_test_engine))]
#[test]
fn the_marks_under_a_tree_that_leaves_are_read_only_where_a_mark_was_put() {
    use crate::engine::lignin::looks_for_marks_inside;

    let dir = tempfile::tempdir().expect("a directory");
    let db = Lignin::open_with_engine(dir.path()).expect("a database");
    let mut h = History::new(&db, &GROVE_V5);
    let top = db.insert(&[] as &[&[u8]], TOP, tree(), None, None, &GROVE_V5);
    h.write("top", top);
    let tx = db.start_transaction();
    stop_inside(&mut h, &tx, Stopped::Grown);
    looks_for_marks_inside();
    crate::propagation::seam::as_before_any_mark(|| leave(&mut h, &tx, Leaves::BatchDelete));
    assert_eq!(looks_for_marks_inside(), 0);
    h.read("committed", db.commit_transaction(tx));
    assert!(taken(&h.answers, "left") && taken(&h.answers, "committed"));

    let v = &GROVE_V6;
    let mut h = History::new(&db, v);
    let tx = db.start_transaction();
    stop_inside(&mut h, &tx, Stopped::Grown);
    h.read(
        "item",
        db.insert(&[TOP], b"item", item(1), None, Some(&tx), v),
    );
    let removal = vec![QualifiedGroveDbOp::delete_op(
        owned(&[TOP]),
        b"item".to_vec(),
    )];
    h.read("item removed", db.apply_batch(removal, None, Some(&tx), v));
    assert!(taken(&h.answers, "item") && taken(&h.answers, "item removed"));
    assert_eq!(looks_for_marks_inside(), 0);
    hosts_named_first();
    leave(&mut h, &tx, Leaves::BatchDelete);
    assert_eq!((looks_for_marks_inside(), hosts_named_first()), (1, 1));
    h.read("finalized", db.finalize(&tx, &GROVE_V6));
    assert_eq!(looks_for_marks_inside(), 0);
    h.read("committed", db.commit_transaction(tx));
    assert!(taken(&h.answers, "left") && taken(&h.answers, "committed"));
}

/// What the tree pages say of a write that they refuse for a page with
/// no room (`lignin_tree::fragment::FragmentError::NoRoom`).
const NO_ROOM: &str = "is full of cells the write does not hold";

/// The tree that holds the trees of a page that is filled, and in it the
/// tree of the items that fill the page.
const HOLDS: &[u8] = b"p";
const FILL: &[u8] = b"fill";

/// The bytes of an item that fills the page, the bytes that the root of
/// the tree beside is grown by where such items are counted, which is
/// more than such an item takes, and the bytes that the last item is
/// made longer by at a time, which is fewer than a pointer.
const FILLER: usize = 80;
const ROOM: usize = 240;
const PAD: usize = 4;

/// What is put beside the trees to fill their page
/// ([`fill_until_the_naming_alone_is_refused`]): how many items of
/// [`FILLER`] bytes, and how many times the last item is made longer by
/// [`PAD`] bytes.
#[derive(Clone, Copy, Debug)]
struct Fill {
    fillers: u16,
    pads: usize,
}

/// The trees of a page that is filled, made on grove version 5 with no
/// transaction, so that each small Merk is in the page of its element:
/// in `p` the tree `fill` and the tree `top`, in `top` the tree `at`
/// with an empty tree in it, and beside `at` a tree with one item.
fn made_small<E: Engine>(db: &GroveDb<E>) {
    let v = &GROVE_V5;
    let put = |at: &[&[u8]], key: &[u8], element: Element| {
        (db.insert(at, key, element, None, None, v).unwrap()).expect("an element");
    };
    put(&[], HOLDS, Element::empty_tree());
    put(&[HOLDS], FILL, Element::empty_tree());
    put(&[HOLDS, FILL], b"pad", Element::new_item(Vec::new()));
    put(&[HOLDS], TOP, Element::empty_tree());
    put(&[HOLDS, TOP], AT, Element::empty_tree());
    put(&[HOLDS, TOP, AT], LEAF, Element::empty_tree());
    put(&[HOLDS, TOP], b"x", Element::empty_tree());
    put(&[HOLDS, TOP, b"x"], &[0], Element::new_item(vec![0; 8]));
}

/// Puts the `n`th item that fills the page.
fn filler<E: Engine>(db: &GroveDb<E>, n: u16) {
    let item = Element::new_item(vec![7; FILLER]);
    let put = db.insert(
        &[HOLDS, FILL],
        &n.to_be_bytes(),
        item,
        None,
        None,
        &GROVE_V5,
    );
    put.unwrap().expect("an item that fills the page");
}

/// Writes the last item beside the trees with `pads` times [`PAD`]
/// bytes.
fn pad<E: Engine>(db: &GroveDb<E>, pads: usize) {
    let item = Element::new_item(vec![5; pads * PAD]);
    let put = db.insert(&[HOLDS, FILL], b"pad", item, None, None, &GROVE_V5);
    put.unwrap().expect("the last item");
}

/// Whether `refused` is the refusal of the tree pages for a page with no
/// room. Any other refusal fails the test.
fn for_no_room<T, R: std::fmt::Display>(written: Result<T, R>) -> bool {
    match written {
        Ok(_) => false,
        Err(refused) => {
            let refused = refused.to_string();
            assert!(refused.contains(NO_ROOM), "{refused}");
            true
        }
    }
}

/// Whether the tree pages refuse, for a page with no room, a write of
/// the Merk of the tree beside `at` alone that makes its one item
/// [`ROOM`] bytes longer. The transaction is rolled back.
fn a_growth_beside_is_refused(db: &Lignin) -> bool {
    use grovedb_merk::element::insert::ElementInsertToStorageExtensions;

    let v = &GROVE_V5;
    let tx = db.start_transaction();
    let batch = <LigninEngine as Engine>::Batch::default();
    {
        let at: &[&[u8]] = &[HOLDS, TOP, b"x"];
        let opened = db.open_transactional_merk_at_path(at.into(), &tx, Some(&batch), v);
        let mut merk = opened.unwrap().expect("the Merk of the tree beside");
        let longer = Element::new_item(vec![0; 8 + ROOM]);
        (longer.insert(&mut merk, [0], None, v).unwrap()).expect("an element in it");
    }
    let applied = db.db.apply_batch(batch, &tx).unwrap();
    db.rollback_transaction(&tx).expect("a rollback");
    for_no_room(applied)
}

/// The first write into the empty tree, on grove version 6: it stops at
/// the tree, whose Merk gets a root, and the cell of the tree's element
/// names none.
fn stop_at_the_leaf<'db, E: Engine>(h: &mut History<'db, E>, tx: &crate::Transaction<'db, E>) {
    let (db, v) = (h.db, h.v);
    let first = db.insert(&[HOLDS, TOP, AT, LEAF], &[1], item(1), None, Some(tx), v);
    h.read("stopped", first);
}

/// Whether the naming of the host of the empty tree, after a write of
/// grove version 6 stopped at that tree, is refused for a page with no
/// room where it holds no element above the host: the host is the root
/// of its Merk, its cell grows by the pointer at the root it comes to
/// name, and the tree pages carry a cell only for a write that holds the
/// cell which points at it. The transaction is rolled back.
fn the_naming_alone_is_refused(db: &Lignin) -> bool {
    let v = &GROVE_V6;
    let tx = db.start_transaction();
    let mut h = History::new(db, v);
    stop_at_the_leaf(&mut h, &tx);
    assert!(taken(&h.answers, "stopped"), "{:#?}", h.answers);
    let merk = named([HOLDS, TOP, AT].as_ref().into(), true).value;
    let own = build_prefix([HOLDS, TOP, AT, LEAF].as_ref().into()).value;
    let handle = LigninNodeStore::immediate(tx.view(), merk);
    let alone = handle.name_hosted(LEAF, &[own], &[]);
    db.rollback_transaction(&tx).expect("a rollback");
    for_no_room(alone)
}

/// What it takes beside the trees until the page of the host is so full
/// that its naming alone is refused, found on LigninDB: items of
/// [`FILLER`] bytes while a growth of [`ROOM`] bytes beside the host is
/// taken, and then an item that is made longer by [`PAD`] bytes while
/// the naming alone is taken.
fn fill_until_the_naming_alone_is_refused() -> Fill {
    let dir = tempfile::tempdir().expect("a directory");
    let db = Lignin::open_with_engine(dir.path()).expect("a database");
    made_small(&db);
    let mut fillers = 0;
    while !a_growth_beside_is_refused(&db) {
        assert!(fillers < 2048, "no growth beside the host was refused");
        filler(&db, fillers);
        fillers += 1;
    }
    let mut pads = 0;
    while !the_naming_alone_is_refused(&db) {
        assert!(pads * PAD < ROOM, "the naming alone was not refused");
        pads += 1;
        pad(&db, pads);
    }
    Fill { fillers, pads }
}

/// The trees of [`made_small`] with `fill` beside them, a write of grove
/// version 6 that stops at the empty tree, and the delete of `at`.
fn left_in_a_full_page<'db, E: Engine>(
    db: &'db GroveDb<E>,
    v: &'db GroveVersion,
    fill: Fill,
) -> Vec<Answer> {
    made_small(db);
    (0..fill.fillers).for_each(|n| filler(db, n));
    (1..=fill.pads).for_each(|pads| pad(db, pads));
    let mut h = History::new(db, v);
    h.read("root before", db.root_hash(None, v));
    let tx = db.start_transaction();
    stop_at_the_leaf(&mut h, &tx);
    let options = DeleteOptions {
        allow_deleting_non_empty_trees: true,
        deleting_non_empty_trees_returns_error: false,
        ..Default::default()
    };
    let left = db.delete(&[HOLDS, TOP], AT, Some(options), Some(&tx), v);
    h.read("left", left);
    h.read("finalized", db.finalize(&tx, v));
    h.read("root in the transaction", db.root_hash(Some(&tx), v));
    h.read("committed", db.commit_transaction(tx));
    h.element("at", db.get(&[HOLDS, TOP], AT, None, v));
    h.read("root", db.root_hash(None, v));
    let issues = db.verify_grovedb(None, true, false, v);
    assert_eq!(issues.expect("a check").len(), 0);
    h.answers
}

/// A grove that grove version 5 made has its small Merks in the page of
/// their element, and that page can be full. A write of grove version 6
/// then stops at an empty tree in it, and the tree above is deleted: the
/// host of the stopped tree is the root of its Merk, and its cell grows
/// by the pointer it comes to name. Named alone it is refused for a page
/// with no room. The engine names it with the elements above it held, so
/// that the cell can leave its page, and the delete is taken as on
/// RocksDB.
#[test]
fn a_host_in_a_page_with_no_room_is_named_with_the_elements_above_it_held() {
    let fill = fill_until_the_naming_alone_is_refused();
    let v = &GROVE_V6;
    let case = format!("{fill:?}");
    let taken = ["stopped", "left", "finalized", "committed"];
    let named = as_on_rocksdb!(left_in_a_full_page(fill), v, case.clone(), taken);
    assert_eq!(named, 1, "{case}");
}

const ID: [u8; 32] = [
    82, 66, 95, 59, 75, 194, 52, 42, 151, 172, 158, 169, 43, 177, 159, 243, 255, 204, 222, 99, 219,
    179, 184, 190, 53, 28, 91, 167, 77, 118, 231, 136,
];
const K1: [u8; 32] = [
    121, 246, 94, 89, 201, 213, 128, 242, 249, 226, 244, 108, 113, 113, 58, 46, 171, 54, 215, 214,
    228, 239, 203, 162, 170, 61, 30, 129, 195, 177, 59, 45,
];
const K2: [u8; 32] = [
    205, 118, 116, 129, 211, 194, 136, 15, 190, 139, 163, 96, 186, 203, 61, 157, 26, 73, 81, 16,
    93, 245, 112, 93, 89, 89, 189, 29, 18, 179, 71, 111,
];
const AMOUNT: &[u8] = b"amount";
const AMOUNT_OF: &[u8] = &[0, 0, 0, 0, 0, 0, 7, 208];

/// The eleven operations that the differential fuzzer shrank its first
/// case of grove version 6 to (seed `0x6fd5920bb022e5c6`), in one
/// transaction: six trees, one inside the other; two batches that put
/// three sum trees below them and a reference with a sum in the last; a
/// batch that removes the reference, which stops at the Merk it empties;
/// and a batch that removes the tree two levels above, with what it
/// holds. `finalized_after` is the number of a batch that a finalize
/// follows, or none.
fn found_by_the_fuzzer<'db, E: Engine>(
    db: &'db GroveDb<E>,
    v: &'db GroveVersion,
    finalized_after: Option<usize>,
) -> Vec<Answer> {
    let mut h = History::new(db, v);
    let tx = db.start_transaction();
    let order: [&[u8]; 4] = [b"D", &ID, &[1], b"order"];
    let zero: [&[u8]; 5] = [b"D", &ID, &[1], b"order", &[0]];
    let amount: [&[u8]; 7] = [b"D", &ID, &[1], b"order", b"$ownerId", &K1, AMOUNT];
    let leaf: [&[u8]; 9] = [
        b"D",
        &ID,
        &[1],
        b"order",
        b"$ownerId",
        &K1,
        AMOUNT,
        AMOUNT_OF,
        &[0],
    ];
    for (above, key) in [
        (&order[..0], order[0]),
        (&order[..1], order[1]),
        (&order[..2], order[2]),
        (&order[..3], order[3]),
        (&order[..], zero[4]),
        (&order[..], leaf[4]),
    ] {
        h.read("tree", db.insert(above, key, tree(), None, Some(&tx), v));
    }
    let only = QualifiedGroveDbOp::insert_only_known_to_not_already_exist_op;
    let sum_tree = || Element::empty_sum_tree_with_flags(flags());
    let reference = Element::ReferenceWithSumItem(
        ReferencePathType::AbsolutePathReference(
            owned(&zero).into_iter().chain([K2.to_vec()]).collect(),
        ),
        None,
        2000,
        flags(),
    );
    let batches: Vec<Vec<QualifiedGroveDbOp>> = vec![
        vec![
            only(owned(&leaf[..5]), K1.to_vec(), tree()),
            only(
                owned(&leaf[..6]),
                AMOUNT.to_vec(),
                Element::empty_provable_sum_tree_with_flags(flags()),
            ),
        ],
        vec![
            only(owned(&zero), K2.to_vec(), item(7)),
            only(owned(&amount), AMOUNT_OF.to_vec(), sum_tree()),
            only(owned(&leaf[..8]), vec![0], sum_tree()),
            only(owned(&leaf), K2.to_vec(), reference),
        ],
        vec![QualifiedGroveDbOp::delete_op(owned(&leaf), K2.to_vec())],
        vec![QualifiedGroveDbOp::delete_tree_op(
            owned(&amount),
            AMOUNT_OF.to_vec(),
            TreeType::SumTree,
            SubelementsDeletionBehavior::DeleteChildren,
        )],
    ];
    for (number, ops) in batches.into_iter().enumerate() {
        h.read("batch", db.apply_batch(ops, None, Some(&tx), v));
        if finalized_after == Some(number) {
            h.read("finalized between", db.finalize(&tx, v));
        }
    }
    h.read("finalized", db.finalize(&tx, v));
    h.read("root in the transaction", db.root_hash(Some(&tx), v));
    h.read("committed", db.commit_transaction(tx));
    h.read("root", db.root_hash(None, v));
    let issues = db.verify_grovedb(None, true, false, v);
    assert_eq!(issues.expect("a check").len(), 0);
    h.answers
}

/// The history that the fuzzer found leaves a sound store, with a
/// finalize after none of its batches and after each of them. Where no
/// finalize comes between the batch that empties the Merk and the one
/// that removes the tree above it, the host of the emptied Merk is named
/// first.
#[test]
fn the_history_the_fuzzer_found() {
    for (number, v) in VERSIONS {
        for finalized_after in [None, Some(0), Some(1), Some(2), Some(3)] {
            let case = format!("grove version {number}, a finalize after {finalized_after:?}");
            let taken = [
                "tree",
                "batch",
                "finalized between",
                "finalized",
                "committed",
            ];
            let named =
                as_on_rocksdb!(found_by_the_fuzzer(finalized_after), v, case.clone(), taken);
            // The finalize after the third batch names every host, and
            // nothing is behind when the tree leaves.
            let behind = match (number, finalized_after) {
                (6, Some(2)) | (5, _) => 0,
                _ => 1,
            };
            assert_eq!(named, behind, "{case}");
        }
    }
}
