//! A group of batches that names its subtrees is applied with no look at
//! the subtree directory (`engine.md`, "A group that names its
//! subtrees"; `engine::lignin::named`).
//!
//! - [`a_group_that_names_its_subtrees_is_applied_with_no_look`]: what is
//!   planned and what is not, by the counts of the engine and of the
//!   looks that were made, and that a grove written with plans is the
//!   grove written with looks, cost for cost and hash for hash.
//! - [`a_batch_that_names_a_subtree_wrongly_fails_the_check`] and
//!   [`a_batch_that_does_not_name_a_subtree_is_looked_for_and_refused`]:
//!   a name that the directory does not hold, and no name.
//! - [`what_the_engine_keeps_is_forgotten_at_every_rollback`]: of an
//!   undo scope, to a savepoint and of the transaction.
//! - [`each_reason_for_a_look_is_counted`] and
//!   [`a_plan_that_the_transaction_refuses_is_looked_for`].
//! - [`a_tree_put_again_as_another_type_over_its_written_merk_states_nothing`]:
//!   a plan and the looks say the same of a tree whose element changes
//!   its type while its Merk is written on.
//! - [`a_commit_while_a_group_is_planned_for_gives_the_plan_up`] and
//!   [`a_commit_once_a_group_is_planned_for_is_met_as_a_look_meets_it`]:
//!   a commit of another writer before the plan's last read, and after
//!   it.

use grovedb_costs::OperationCost;
use grovedb_merk::{
    store::lignin::{LigninEntry, LigninHost, LigninNodeStore, LigninSubtree},
    tree::kv::ValueDefinedCostType,
    Merk, Op, TreeFeatureType, TreeType,
};
use grovedb_storage::{prefix::build_prefix, FlatStore};
use grovedb_version::version::GroveVersion;

use super::{apart, check, engine, version, Lignin, LigninEngine};
use crate::{
    batch::QualifiedGroveDbOp,
    engine::{
        lignin::{looks_made, named::applying_plans, Looked, NamesTaken},
        Engine, WriteGroup,
    },
    Element, GroveDb, Transaction,
};

const NO_COST: Option<fn(&[u8], &GroveVersion) -> Option<ValueDefinedCostType>> = None;
const ROOT: &[&[u8]] = &[];
const A: &[&[u8]] = &[b"a"];
const AB: &[&[u8]] = &[b"a", b"b"];
const SUMS: &[&[u8]] = &[b"a", b"sums"];
const IN_SUMS: &[&[u8]] = &[b"a", b"sums", b"in"];

fn item(n: u8) -> Element {
    Element::new_item(vec![n; 24])
}

fn prefix(path: &[&[u8]]) -> [u8; 32] {
    build_prefix(path.into()).unwrap()
}

fn looked(taken: &NamesTaken, why: Looked) -> u64 {
    let of = taken.looked.iter().find(|looked| looked.why == why);
    of.expect("every reason is counted").groups
}

/// What the engine counted since `before`: the groups it applied as
/// planned, and those it looked for, by the reason.
fn since(db: &Lignin, before: &NamesTaken) -> (u64, Vec<(Looked, u64)>) {
    let now = db.engine().names_taken();
    let reasons = Looked::ALL.iter().filter_map(|why| {
        let more = looked(&now, *why) - looked(before, *why);
        (more > 0).then_some((*why, more))
    });
    (now.planned - before.planned, reasons.collect())
}

fn entry_of(
    db: &Lignin,
    tx: &Transaction<'_, LigninEngine>,
    path: &[&[u8]],
) -> Option<LigninEntry> {
    let handle = db.engine().subtree(path.into(), None, tx).unwrap();
    handle.entry().expect("the directory answers")
}

/// A grove with the tree `a` under its root, into which nothing was
/// written.
fn grove() -> (tempfile::TempDir, Lignin) {
    let (dir, engine) = engine();
    let db = GroveDb::from_engine(engine);
    (db.insert(ROOT, b"a", Element::empty_tree(), None, None, version()))
        .unwrap()
        .expect("a tree under the root");
    (dir, db)
}

/// One step of [`written`]: what it cost, the root hash after it, and
/// how the engine applied its groups.
type Step = (OperationCost, [u8; 32], (u64, Vec<(Looked, u64)>));

/// Writes a grove in one transaction, step by step, and commits it: a
/// first write into a tree that was made before, a tree and a first
/// write into it, writes into trees that are entered, a batch that
/// makes a tree in a tree with what they hold, a write over an item,
/// and the removal of an item.
fn written(db: &Lignin) -> Vec<Step> {
    let v = version();
    let tx = db.start_transaction();
    let t = Some(&tx);
    let mut steps = Vec::new();
    let mut step = |cost: OperationCost, before: &NamesTaken| {
        let root = db.root_hash(t, v).unwrap().expect("a root hash");
        steps.push((cost, root, since(db, before)));
    };
    let nested = |path: &[&[u8]], key: &[u8], element: Element| {
        let path = path.iter().map(|segment| segment.to_vec()).collect();
        QualifiedGroveDbOp::insert_or_replace_op(path, key.to_vec(), element)
    };
    let inserts: [(&[&[u8]], &[u8], Element); 6] = [
        (A, b"k", item(1)),
        (A, b"b", Element::empty_tree()),
        (AB, b"k", item(2)),
        (AB, b"l", item(3)),
        (ROOT, b"z", item(4)),
        (AB, b"k", item(5)),
    ];
    for (path, key, element) in inserts {
        let before = db.engine().names_taken();
        let inserted = db.insert(path, key, element, None, t, v);
        inserted.value.expect("an insert");
        step(inserted.cost, &before);
    }
    let before = db.engine().names_taken();
    let ops = vec![
        nested(A, b"sums", Element::empty_sum_tree()),
        nested(SUMS, b"in", Element::empty_tree()),
        nested(IN_SUMS, b"s", item(6)),
        nested(SUMS, b"s", Element::new_sum_item(7)),
    ];
    let applied = db.apply_batch(ops, None, t, v);
    applied.value.expect("a batch of nested trees");
    step(applied.cost, &before);
    let before = db.engine().names_taken();
    let deleted = db.delete(AB, b"l", None, t, v);
    deleted.value.expect("a delete");
    step(deleted.cost, &before);
    db.commit_transaction(tx).unwrap().expect("a commit");
    steps
}

/// The ways in which a test has its groups laid out: as planned, and
/// with the plans held to the looks. Only a build with debug
/// assertions makes the looks beside a plan (`named::applies_plans`):
/// in any other build a plan is applied whatever a test asks, and the
/// second way would be the first again.
fn ways() -> &'static [bool] {
    match cfg!(debug_assertions) {
        true => &[true, false],
        false => &[true],
    }
}

/// Every group of [`written`] is applied as planned, with no look made,
/// where plans are applied: the removal of an item among them, under
/// which nothing is entered. And the grove is written the same, cost
/// for cost and root hash for root hash, where the looks are made and
/// the plans are held to them.
#[test]
fn a_group_that_names_its_subtrees_is_applied_with_no_look() {
    let (planned_dir, with_plans) = grove();
    looks_made();
    let planned = applying_plans(true, || written(&with_plans));
    let looks_with_plans = looks_made();
    let (looked_dir, with_looks) = grove();
    looks_made();
    let checked = applying_plans(false, || written(&with_looks));
    let looks_beside_plans = looks_made();

    for (at, ((cost, root, taken), (by_looks, root_by_looks, held))) in
        planned.iter().zip(&checked).enumerate()
    {
        assert_eq!((cost, root), (by_looks, root_by_looks), "step {at}");
        // A group whose plan is held to the looks is counted as planned.
        assert_eq!(taken, held, "step {at}");
        assert_eq!(taken, &(1, vec![]), "step {at}");
    }
    // No look was made where plans are applied, and one for every group
    // where they are held to the looks, which a build with debug
    // assertions does.
    assert_eq!(looks_with_plans, 0);
    let held_to_the_looks = u64::from(cfg!(debug_assertions)) * planned.len() as u64;
    assert_eq!(looks_beside_plans, held_to_the_looks);
    assert_eq!(with_plans.engine().names_taken().looked_for(), 0);

    // The directory holds the same subtrees, each as the other has it.
    for path in [ROOT, A, AB, SUMS, IN_SUMS] {
        let (one, other) = (
            with_plans.start_transaction(),
            with_looks.start_transaction(),
        );
        let entry = entry_of(&with_plans, &one, path);
        assert!(entry.is_some(), "{path:?}");
        assert_eq!(entry, entry_of(&with_looks, &other, path), "{path:?}");
    }
    drop((with_plans, with_looks));
    for dir in [planned_dir, looked_dir] {
        check(dir.path());
    }
}

/// The tree `t` with the item `i`, and the tree `u` with the item `j`,
/// under the root of a grove.
fn two_trees() -> (tempfile::TempDir, Lignin) {
    let (dir, engine) = engine();
    let db = GroveDb::from_engine(engine);
    let v = version();
    for (tree, key) in [(b"t", b"i"), (b"u", b"j")] {
        (db.insert(ROOT, tree, Element::empty_tree(), None, None, v))
            .unwrap()
            .expect("a tree under the root");
        let at: &[&[u8]] = &[tree.as_slice()];
        (db.insert(at, key, item(1), None, None, v))
            .unwrap()
            .expect("an item in the tree");
    }
    (dir, db)
}

/// Stages a batch that puts the element of the tree `t` again, through
/// the handle of the root Merk, and a node into the Merk that `under_t`
/// names as the one under that element, through a handle which loaded
/// the root `root_key` of that Merk. Returns whether the transaction
/// took the batch, with its refusal if not, and how the engine applied
/// it. The transaction is given up.
fn rewritten(
    db: &Lignin,
    under_t: LigninSubtree,
    root_key: &[u8],
) -> (Result<(), String>, (u64, Vec<(Looked, u64)>)) {
    let element = Element::new_tree(Some(root_key.to_vec()));
    let (applied, taken, _) = rewritten_as(db, under_t, root_key, element);
    (applied, taken)
}

/// [`rewritten`], with `element` put as the element of `t`. Returns
/// besides the entry of the subtree of `t` as the transaction holds it
/// once the batch was handed to it.
fn rewritten_as(
    db: &Lignin,
    under_t: LigninSubtree,
    root_key: &[u8],
    element: Element,
) -> (
    Result<(), String>,
    (u64, Vec<(Looked, u64)>),
    Option<LigninEntry>,
) {
    let (v, engine) = (version(), db.engine());
    let tx = engine.start_transaction();
    let batch = <LigninEngine as Engine>::Batch::default();
    let handle = LigninNodeStore::deferred(tx.view(), under_t, Some(&batch));
    let tree = TreeType::NormalTree;
    let mut merk =
        Merk::open_layered_with_root_key(handle, Some(root_key.to_vec()), tree, NO_COST, v)
            .unwrap()
            .expect("the Merk under the element");
    let put = Op::Put(
        item(9).serialize(v).expect("the bytes"),
        TreeFeatureType::BasicMerkNode,
    );
    (merk.apply::<_, Vec<u8>>(&[(b"x".to_vec(), put)], &[], None, v))
        .unwrap()
        .expect("a node of the Merk");
    drop(merk);
    let root = engine.subtree(ROOT.into(), Some(&batch), &tx).unwrap();
    let mut merk = Merk::open_base(root, tree, NO_COST, v)
        .unwrap()
        .expect("the root Merk");
    let put = Op::Put(
        element.serialize(v).expect("the bytes"),
        TreeFeatureType::BasicMerkNode,
    );
    (merk.apply::<_, Vec<u8>>(&[(b"t".to_vec(), put)], &[], None, v))
        .unwrap()
        .expect("the element of the tree, put again");
    drop(merk);
    let before = engine.names_taken();
    let applied = engine.apply_batch(batch, &tx).unwrap();
    let applied = applied.map(|_| ()).map_err(|refused| refused.to_string());
    let taken = since(db, &before);
    (applied, taken, entry_of(db, &tx, &[b"t"]))
}

/// The batch of [`rewritten`] with the element of `t` put again as a
/// tree of another type, while the Merk under it is written on through
/// a handle that loaded its nodes. The looks state nothing of such a
/// tree and read nothing of the directory for it (`engine.md`, "An
/// element written over a tree"), and neither does the plan: the group
/// is planned for, the looks that are made beside the plan say what it
/// says, and the subtree stays entered as the tree it was entered as. A
/// tree is converted by its own Merk, in a batch that states the tree
/// anew and takes the looks.
#[test]
fn a_tree_put_again_as_another_type_over_its_written_merk_states_nothing() {
    for &trusted in ways() {
        let (_dir, db) = two_trees();
        let own = prefix(&[b"t"]);
        let named = LigninSubtree {
            prefix: own,
            host: Some(LigninHost {
                subtree: [0; 32],
                key: b"t".to_vec(),
                hosted: vec![own],
            }),
        };
        looks_made();
        let sums = Element::new_sum_tree(Some(b"i".to_vec()));
        let (applied, taken, entry) =
            applying_plans(trusted, || rewritten_as(&db, named, b"i", sums));
        assert_eq!(applied, Ok(()), "trusted {trusted}");
        assert_eq!(taken, (1, vec![]), "trusted {trusted}");
        assert_eq!(looks_made(), u64::from(!trusted));
        let entry = entry.expect("entered");
        assert_eq!(entry.tree_type().expect("a type"), TreeType::NormalTree);
        assert_eq!(entry.host.expect("a host").key, b"t");
    }
}

/// A commit of another writer that is published while a group is
/// planned for, after the version of the database was read for the plan
/// and before the plan reads the directory: the plan is given up. The
/// looks are made for that group and for the groups of the transaction
/// after it, which are counted under the commit.
#[test]
fn a_commit_while_a_group_is_planned_for_gives_the_plan_up() {
    for &trusted in ways() {
        let (_dir, db) = grove();
        let db = std::sync::Arc::new(db);
        let (v, engine) = (version(), db.engine());
        // Applies a batch with the aux record `key` in the tree `a`.
        let record = |tx: &Transaction<'_, LigninEngine>, key: &[u8]| {
            let batch = <LigninEngine as Engine>::Batch::default();
            let handle = engine.subtree(A.into(), Some(&batch), tx).unwrap();
            (handle.aux().put(key, b"v", None).unwrap()).expect("staging");
            drop(handle);
            let before = engine.names_taken();
            (engine.apply_batch(batch, tx).unwrap()).expect("a record");
            since(&db, &before)
        };
        applying_plans(trusted, || {
            let tx = db.start_transaction();
            (db.insert(A, b"k", item(1), None, Some(&tx), v))
                .unwrap()
                .expect("an insert");
            assert_eq!(record(&tx, b"r"), (1, vec![]), "trusted {trusted}");
            let other = db.clone();
            let beside = move || {
                (other.insert(ROOT, b"beside", item(2), None, None, version()))
                    .unwrap()
                    .expect("a commit beside");
            };
            // What happens in the hook happens while the engine holds
            // what it keeps of `tx`: it writes through another
            // transaction, and one that used `tx` would wait for itself.
            super::super::IN_A_PLAN.set(Some(Box::new(beside)));
            looks_made();
            // The group of the other writer is planned for, and this
            // one is not.
            let taken = record(&tx, b"s");
            assert!(super::super::IN_A_PLAN.take().is_none(), "planned for");
            assert_eq!(
                taken,
                (1, vec![(Looked::CommitBeside, 1)]),
                "trusted {trusted}"
            );
            assert_eq!(looks_made(), 1 + u64::from(!trusted));
            assert_eq!(record(&tx, b"t"), (0, vec![(Looked::CommitBeside, 1)]));
        });
    }
}

/// A commit of another writer that is published once a group is planned
/// for and before it is applied or looked for. Here it takes the tree of
/// the group away and makes it anew, so the directory holds no entry of
/// a subtree that the plan read as entered, and the plan states no
/// enter. Where plans are applied, the transaction refuses the group as
/// planned and the looks enter the tree. Where plans are held to the
/// looks, the looks are made after the commit and state the enter: they
/// are not compared with the plan, which was made at another version.
/// The group is applied either way, and the next one takes the looks.
/// What the transaction answers its commit afterwards, and what the
/// grove then holds, are the same whichever way the group was laid out.
#[test]
fn a_commit_once_a_group_is_planned_for_is_met_as_a_look_meets_it() {
    let mut met = Vec::new();
    for &trusted in ways() {
        let (_dir, db) = grove();
        let db = std::sync::Arc::new(db);
        let engine = db.engine();
        // Applies a batch with the aux record `key` in the tree `a`.
        let record = |tx: &Transaction<'_, LigninEngine>, key: &[u8]| {
            let batch = <LigninEngine as Engine>::Batch::default();
            let handle = engine.subtree(A.into(), Some(&batch), tx).unwrap();
            (handle.aux().put(key, b"v", None).unwrap()).expect("staging");
            drop(handle);
            let before = engine.names_taken();
            (engine.apply_batch(batch, tx).unwrap()).expect("a record");
            (before, engine.names_taken())
        };
        // The tree is entered by a record, and has no node.
        let tx = db.start_transaction();
        record(&tx, b"q");
        db.commit_transaction(tx).unwrap().expect("a commit");
        let committed = applying_plans(trusted, || {
            let tx = db.start_transaction();
            let other = db.clone();
            let beside = move || {
                let v = version();
                (other.delete(ROOT, b"a", None, None, v))
                    .unwrap()
                    .expect("the tree, deleted beside");
                (other.insert(ROOT, b"a", Element::empty_tree(), None, None, v))
                    .unwrap()
                    .expect("the tree, made anew beside");
            };
            super::super::AFTER_A_PLAN.set(Some(Box::new(beside)));
            let (before, after) = record(&tx, b"r");
            assert!(super::super::AFTER_A_PLAN.take().is_none(), "planned for");
            let more = |why: Looked| looked(&after, why) - looked(&before, why);
            let (refused, beside) = (more(Looked::Refused), more(Looked::CommitBeside));
            assert_eq!(
                (refused, beside),
                (u64::from(trusted), u64::from(!trusted)),
                "trusted {trusted}"
            );
            let entry = entry_of(&db, &tx, A).expect("entered again");
            assert_eq!(entry.host.expect("a host").key, b"a");
            let (before, _) = record(&tx, b"s");
            assert_eq!(since(&db, &before), (0, vec![(Looked::CommitBeside, 1)]));
            db.commit_transaction(tx).unwrap().is_ok()
        });
        // The records of the tree as the grove holds them now: the one
        // of before the commit beside, and the two of the transaction.
        let reader = db.start_transaction();
        let handle = engine.subtree(A.into(), None, &reader).unwrap();
        let held: Vec<Option<Vec<u8>>> = [&b"q"[..], b"r", b"s"]
            .into_iter()
            .map(|key| handle.aux().get(key).unwrap().expect("a read"))
            .collect();
        drop(handle);
        let root = (db.root_hash(None, version()).unwrap()).expect("a root hash");
        met.push((committed, held, root));
    }
    let same = met.iter().all(|way| *way == met[0]);
    assert!(same, "plans applied, and plans held to the looks: {met:?}");
}

/// A batch that names the Merk of the tree `u` as the one under the
/// element of the tree `t`, which it puts again: its plan takes the
/// tree for written on, and the directory has another Merk under that
/// element. Where the looks are made beside the plan, the batch fails:
/// in a build with debug assertions, which alone makes them.
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "names its subtrees otherwise than the subtree directory holds them")]
fn a_batch_that_names_a_subtree_wrongly_fails_the_check() {
    let (_dir, db) = two_trees();
    let wrongly = LigninSubtree {
        prefix: prefix(&[b"u"]),
        host: Some(LigninHost {
            subtree: [0; 32],
            key: b"t".to_vec(),
            hosted: vec![prefix(&[b"u"])],
        }),
    };
    let (applied, taken) = applying_plans(false, || rewritten(&db, wrongly, b"j"));
    panic!("no check failed: the batch was applied {applied:?} and counted {taken:?}");
}

/// The same batch with the Merk of the tree `t` itself. Named with its
/// element it is planned for and applied. Written through a handle that
/// names no element it is not planned for: the looks are made, whether
/// plans are applied or held to them, and the transaction refuses the
/// batch, whose node of the element does not say which Merk it hosts
/// while the batch writes that Merk. Nothing of it is applied.
#[test]
fn a_batch_that_does_not_name_a_subtree_is_looked_for_and_refused() {
    for &trusted in ways() {
        let (_dir, db) = two_trees();
        let own = prefix(&[b"t"]);
        let named = LigninSubtree {
            prefix: own,
            host: Some(LigninHost {
                subtree: [0; 32],
                key: b"t".to_vec(),
                hosted: vec![own],
            }),
        };
        looks_made();
        let (applied, taken) = applying_plans(trusted, || rewritten(&db, named, b"i"));
        assert_eq!(applied, Ok(()), "trusted {trusted}");
        assert_eq!(taken, (1, vec![]), "trusted {trusted}");
        assert_eq!(looks_made(), u64::from(!trusted));

        let unnamed = LigninSubtree::alone(own);
        let (applied, taken) = applying_plans(trusted, || rewritten(&db, unnamed, b"i"));
        assert_eq!(
            taken,
            (0, vec![(Looked::OverATree, 1)]),
            "trusted {trusted}"
        );
        assert_eq!(looks_made(), 1);
        let refused = applied.expect_err("a host that keeps its pointers");
        assert!(refused.contains("keeps its pointers"), "{refused}");
        // The tree is as it was committed.
        let reader = db.start_transaction();
        let entry = entry_of(&db, &reader, &[b"t"]).expect("entered");
        assert_eq!(entry.root_key.as_deref(), Some(&b"i"[..]));
    }
}

/// What the engine keeps of a subtree it found entered is forgotten
/// where the transaction is rolled back: an undo scope, to a savepoint,
/// and as a whole. After each, the write into a tree whose enter the
/// rollback took out is planned with that enter: it is not refused for
/// a subtree that is not entered, and the looks state the same.
#[test]
fn what_the_engine_keeps_is_forgotten_at_every_rollback() {
    for trusted in [true, false] {
        let (dir, db) = grove();
        let (v, engine) = (version(), db.engine());
        applying_plans(trusted, || {
            let tx = db.start_transaction();
            let t = Some(&tx);
            let put = |path: &[&[u8]], key: &[u8], element: Element| {
                let before = engine.names_taken();
                (db.insert(path, key, element, None, t, v))
                    .unwrap()
                    .expect("an insert");
                assert_eq!(since(&db, &before), (1, vec![]), "trusted {trusted}");
            };
            let kept = || tx.known().kept();

            // An undo scope: the enter of the tree `a` is of the scope.
            engine.begin_undo_scope(&tx).expect("a scope");
            put(A, b"k", item(1));
            assert!(entry_of(&db, &tx, A).is_some());
            assert_eq!(kept(), 2, "the root Merk and the tree");
            engine.rollback_undo_scope(&tx).expect("a rollback");
            assert_eq!(kept(), 0);
            assert_eq!(entry_of(&db, &tx, A), None);
            put(A, b"k", item(1));
            assert!(entry_of(&db, &tx, A).is_some());

            // A savepoint: the tree `b` and its enter are made after it.
            engine.set_savepoint(&tx).expect("a savepoint");
            put(A, b"b", Element::empty_tree());
            put(AB, b"k", item(2));
            assert!(entry_of(&db, &tx, AB).is_some());
            assert_eq!(kept(), 3);
            engine.rollback_to_savepoint(&tx).expect("a rollback");
            assert_eq!(kept(), 0);
            assert_eq!(entry_of(&db, &tx, AB), None);
            put(A, b"b", Element::empty_tree());
            put(AB, b"k", item(2));
            assert!(entry_of(&db, &tx, AB).is_some());

            // The transaction: nothing of it is left.
            assert_eq!(kept(), 3);
            engine.rollback_transaction(&tx).expect("a rollback");
            assert_eq!(kept(), 0);
            assert_eq!(entry_of(&db, &tx, A), None);
            put(A, b"k", item(3));
            put(A, b"b", Element::empty_tree());
            put(AB, b"k", item(4));
            assert!(entry_of(&db, &tx, AB).is_some());
            db.commit_transaction(tx).unwrap().expect("a commit");
        });
        drop(db);
        check(dir.path());
    }
}

/// The groups that are not planned for, each counted under its reason:
/// a first record in a tree whose element the batch does not state, the
/// removal of a tree that a subtree is entered under, removals alone in
/// a tree that is not entered, a group of two batches, a test that
/// waits inside a look, a commit beside the transaction, the view of a
/// write scope, and a transaction that was written past its batches.
#[test]
fn each_reason_for_a_look_is_counted() {
    let (dir, db) = grove();
    let (v, engine) = (version(), db.engine());
    let put = |tx: &Transaction<'_, LigninEngine>, path: &[&[u8]], key: &[u8]| {
        let before = engine.names_taken();
        (db.insert(path, key, item(1), None, Some(tx), v))
            .unwrap()
            .expect("an insert");
        since(&db, &before)
    };
    // A batch with one aux record, put or removed, in the tree at `path`.
    let record = |tx: &Transaction<'_, LigninEngine>, path: &[&[u8]], removed: bool| {
        let batch = <LigninEngine as Engine>::Batch::default();
        let handle = engine.subtree(path.into(), Some(&batch), tx).unwrap();
        let staged = match removed {
            true => handle.aux().delete(b"k", None),
            false => handle.aux().put(b"k", b"v", None),
        };
        staged.unwrap().expect("staging");
        drop(handle);
        batch
    };
    applying_plans(true, || {
        let tx = db.start_transaction();
        assert_eq!(put(&tx, ROOT, b"z"), (1, vec![]));

        // The removal of an item, under which nothing is entered.
        let before = engine.names_taken();
        (db.delete(ROOT, b"z", None, Some(&tx), v))
            .unwrap()
            .expect("a delete");
        assert_eq!(since(&db, &before), (1, vec![]));

        // A tree, a first record in it through a handle by its path, and
        // its removal: the batch of the record does not state the tree's
        // element, and its looks state the enter and nothing else; the
        // batch of the removal removes a node that a subtree is entered
        // under.
        let d: &[&[u8]] = &[b"d"];
        let before = engine.names_taken();
        (db.insert(ROOT, b"d", Element::empty_tree(), None, Some(&tx), v))
            .unwrap()
            .expect("a tree");
        assert_eq!(since(&db, &before), (1, vec![]));
        let before = engine.names_taken();
        (engine.apply_batch(record(&tx, d, false), &tx).unwrap()).expect("a first record");
        assert_eq!(since(&db, &before), (0, vec![(Looked::NotEntered, 1)]));
        let for_nothing = |taken: &NamesTaken, why: Looked| {
            let looked = taken.looked.iter().find(|looked| looked.why == why);
            looked.expect("every reason is counted").for_nothing
        };
        let now = engine.names_taken();
        assert_eq!(
            for_nothing(&now, Looked::NotEntered) - for_nothing(&before, Looked::NotEntered),
            1
        );
        assert!(entry_of(&db, &tx, d).is_some());
        let before = engine.names_taken();
        (db.delete(ROOT, b"d", None, Some(&tx), v))
            .unwrap()
            .expect("a delete of an empty tree");
        assert_eq!(since(&db, &before), (0, vec![(Looked::Removes, 1)]));
        let now = engine.names_taken();
        assert_eq!(
            for_nothing(&now, Looked::Removes),
            for_nothing(&before, Looked::Removes)
        );
        assert_eq!(entry_of(&db, &tx, d), None);

        let before = engine.names_taken();
        let removal = record(&tx, A, true);
        (engine.apply_batch(removal, &tx).unwrap()).expect("a removal in a tree with no entry");
        assert_eq!(since(&db, &before), (0, vec![(Looked::NotEntered, 1)]));

        let before = engine.names_taken();
        let mut group = <LigninEngine as Engine>::WriteGroup::default();
        for path in [ROOT, A] {
            let batch = record(&tx, path, false);
            (engine.settle_batch(&mut group, batch).unwrap()).expect("a settled batch");
        }
        assert_ne!(group.pending_cost(), &OperationCost::default());
        (engine.apply_write_group(group, &tx).unwrap()).expect("a group of two");
        assert_eq!(since(&db, &before), (0, vec![(Looked::SeveralBatches, 1)]));

        super::super::AFTER_A_LOOK.set([apart(Box::new(|| ()))].into());
        assert_eq!(put(&tx, A, b"k"), (0, vec![(Looked::Waited, 1)]));
        assert!(super::super::AFTER_A_LOOK.take().is_empty());
        assert_eq!(put(&tx, A, b"l"), (1, vec![]));

        // A commit of another transaction: from there on this one is
        // looked for, whatever its groups say.
        (db.insert(ROOT, b"beside", item(2), None, None, v))
            .unwrap()
            .expect("a commit beside");
        assert_eq!(put(&tx, A, b"m"), (0, vec![(Looked::CommitBeside, 1)]));
        assert_eq!(put(&tx, A, b"n"), (0, vec![(Looked::CommitBeside, 1)]));
        engine.rollback_transaction(&tx).expect("a rollback");
        // A transaction that was rolled back is as one that begins.
        assert_eq!(put(&tx, A, b"k"), (1, vec![]));

        // The view of a write scope, and the transaction it is of.
        let scope = engine.open_write_scope(&tx).expect("a write scope");
        let view = <LigninEngine as Engine>::scope_transaction(&scope);
        let before = engine.names_taken();
        let through = record(view, A, false);
        (engine.apply_batch(through, view).unwrap()).expect("a batch through the scope");
        assert_eq!(since(&db, &before), (0, vec![(Looked::Scope, 1)]));
        engine.merge_write_scope(scope).expect("a merge");
        assert_eq!(put(&tx, A, b"l"), (0, vec![(Looked::WrittenPast, 1)]));
        db.commit_transaction(tx).unwrap().expect("a commit");

        // The write transaction lent to a caller.
        let tx = db.start_transaction();
        assert_eq!(put(&tx, A, b"o"), (1, vec![]));
        tx.with_write_transaction(|_| ())
            .expect("a write transaction");
        assert_eq!(put(&tx, A, b"p"), (0, vec![(Looked::WrittenPast, 1)]));
        db.commit_transaction(tx).unwrap().expect("a commit");

        // A handle that writes at once: while it only reads the groups
        // are planned, and from its first write they take the looks.
        let tx = db.start_transaction();
        assert_eq!(put(&tx, A, b"q"), (1, vec![]));
        let at_once = engine.immediate_subtree(A.into(), &tx).unwrap();
        let read = at_once.aux().get(b"at once").unwrap().expect("a read");
        assert_eq!(read, None);
        assert_eq!(put(&tx, A, b"r"), (1, vec![]));
        (at_once.aux().put(b"at once", b"v", None).unwrap()).expect("a write at once");
        drop(at_once);
        assert_eq!(put(&tx, A, b"s"), (0, vec![(Looked::WrittenPast, 1)]));
        db.commit_transaction(tx).unwrap().expect("a commit");
    });
    drop(db);
    check(dir.path());
}

/// A plan that states too little is refused where its group is laid
/// out, and the group is then looked for and applied: here the engine
/// is made to keep a tree as entered that is not, so the plan of the
/// first write into it states no enter.
#[test]
fn a_plan_that_the_transaction_refuses_is_looked_for() {
    let (dir, db) = grove();
    let engine = db.engine();
    // A batch with the aux record `key` in the tree `a`.
    let record = |tx: &Transaction<'_, LigninEngine>, key: &[u8]| {
        let batch = <LigninEngine as Engine>::Batch::default();
        let handle = engine.subtree(A.into(), Some(&batch), tx).unwrap();
        (handle.aux().put(key, b"v", None).unwrap()).expect("staging");
        drop(handle);
        batch
    };
    applying_plans(true, || {
        let tx = db.start_transaction();
        tx.known().keep_as_entered(prefix(A));
        let before = engine.names_taken();
        (engine.apply_batch(record(&tx, b"k"), &tx).unwrap()).expect("a record");
        assert_eq!(since(&db, &before), (0, vec![(Looked::Refused, 1)]));
        // What was kept is forgotten with the refusal, and the looks
        // entered the tree.
        assert_eq!(tx.known().kept(), 0);
        let entry = entry_of(&db, &tx, A).expect("entered");
        assert_eq!(entry.host.expect("a host").key, b"a");
        let before = engine.names_taken();
        (engine.apply_batch(record(&tx, b"l"), &tx).unwrap()).expect("a record");
        assert_eq!(since(&db, &before), (1, vec![]));
        db.commit_transaction(tx).unwrap().expect("a commit");
    });
    drop(db);
    check(dir.path());
}
