//! An indexed tree whose Merks are entered otherwise than its element
//! names them, and the first write into it.
//!
//! An indexed tree that was emptied keeps its Merks entered, each with no
//! node. A write of its element alone then leaves the entries as they
//! are: the conversion to the 128-bit counterpart, which can name the
//! axes in another order, and a batch that puts an empty indexed tree of
//! other axes over it. The first write into the tree afterwards owes the
//! directory a statement anew of each Merk that the element names
//! otherwise, and the leaving of each secondary of an axis that the
//! element has no more (`engine::lignin::enter`).
//!
//! On the grove versions whose writes carry, that write puts the node of
//! the element, and both go with the batch that does. A write that stops
//! puts no node of the element. The Merks have no node, so the cell of
//! the element names no root of them, and both go with the first batch
//! of the group.
//!
//! Every history here is run on LigninDB and on RocksDB, on grove version
//! 5 and on grove version 6, and every answer, every cost and every root
//! hash it reads is compared.

use grovedb_costs::CostResult;
use grovedb_element::indexed::IndexAxis;
use grovedb_merk::{
    element::tree_type::ElementTreeTypeExtensions,
    store::lignin::{LigninNodeStore, LigninSubtree},
    TreeType,
};
use grovedb_storage::prefix::{build_prefix, secondary_prefix_for};
use grovedb_version::version::{v5::GROVE_V5, v6::GROVE_V6, GroveVersion};

use super::{
    append_only::{check, Answer, History},
    indexed::{Count, CountBigSum, CountSum, Indexed, Sum, SumAndAverage},
    Lignin, LigninEngine,
};
use crate::{batch::QualifiedGroveDbOp, engine::Engine, Element, Error, GroveDb, Transaction};

/// The two grove versions every history runs on, each with its number.
/// A write of the first under an indexed tree carries into the element;
/// one of the second stops at the primary and puts no node of the
/// element.
const VERSIONS: [(usize, &GroveVersion); 2] = [(5, &GROVE_V5), (6, &GROVE_V6)];

/// Where the indexed tree of a history is: the path of the Merk that
/// holds its element, under the key `idx`.
type Above = &'static [&'static [u8]];

/// At the root of the grove.
const ROOT: Above = &[];

/// In a tree that holds nothing else, so that the node of its element is
/// the root of a Merk which an element hosts.
const IN_A_TREE: Above = &[b"top"];

/// The path of the indexed tree whose element is in the Merk at `above`.
fn at(above: Above) -> Vec<&'static [u8]> {
    above.iter().copied().chain([&b"idx"[..]]).collect()
}

/// A tree that owes the directory something at its next write.
#[derive(Clone, Copy, Debug)]
enum Shape {
    /// D1. A count-and-sum indexed tree of three axes that was emptied
    /// and converted: the primary is entered as the narrow tree, and the
    /// secondaries of the sum and of the average axis change places.
    Converted,
    /// D2. An indexed tree of the count axis that was emptied, with an
    /// empty indexed tree of the sum axis put over it by a batch: the
    /// primary is entered as that of the old tree, the secondary of the
    /// count axis is a stray, and the one of the sum axis is not entered.
    OtherAxis,
    /// A count-and-sum indexed tree of three axes that was emptied, with
    /// an empty tree of the sum and the average axis put over it by a
    /// batch: the secondary of the count axis is a stray, and the two
    /// others each move one place down.
    FewerAxes,
    /// A tree of the sum and the average axis that was emptied, with an
    /// empty count-and-sum tree of three axes put over it by a batch:
    /// the two secondaries each move one place up, and the one of the
    /// count axis is entered at the place the first of them leaves.
    MoreAxes,
}

const SHAPES: [Shape; 4] = [
    Shape::Converted,
    Shape::OtherAxis,
    Shape::FewerAxes,
    Shape::MoreAxes,
];

impl Shape {
    /// Makes the tree under the key `idx` of the Merk at `above`, with no
    /// transaction, and the trees of `above` before it.
    fn make<E: Engine>(self, h: &mut History<'_, E>, above: Above) {
        fn emptied<I: Indexed, E: Engine>(h: &mut History<'_, E>, above: Above) {
            let (db, v) = (h.db, h.v);
            let at = at(above);
            h.write("made", db.insert(above, b"idx", I::empty(), None, None, v));
            h.write("child", I::insert(db, &at, &[0], I::leaf(0), None, v));
            h.write("emptied", I::delete(db, &at, &[0], None, v));
        }
        let (db, v) = (h.db, h.v);
        for depth in 0..above.len() {
            let tree = Element::empty_tree();
            let made = db.insert(&above[..depth], above[depth], tree, None, None, v);
            h.write("above", made);
        }
        let over = |element: Element| {
            let path = above.iter().map(|segment| segment.to_vec()).collect();
            let over = QualifiedGroveDbOp::insert_or_replace_op(path, b"idx".to_vec(), element);
            db.apply_batch(vec![over], None, None, v)
        };
        match self {
            Self::Converted => {
                emptied::<CountSum, E>(h, above);
                let converted = db.convert_to_big_sum_tree(above, b"idx", None, v);
                h.write("converted", converted);
            }
            Self::OtherAxis => {
                emptied::<Count, E>(h, above);
                h.write("over", over(Sum::empty()));
            }
            Self::FewerAxes => {
                emptied::<CountSum, E>(h, above);
                h.write("over", over(SumAndAverage::empty()));
            }
            Self::MoreAxes => {
                emptied::<SumAndAverage, E>(h, above);
                h.write("over", over(CountSum::empty()));
            }
        }
    }

    /// Whether the first write into the tree enters a secondary at a
    /// place that another Merk has until the group states or drops it.
    fn enters_at_a_taken_place(self) -> bool {
        matches!(self, Self::OtherAxis | Self::MoreAxes)
    }

    /// The `n`th child of the tree.
    fn leaf(self, n: usize) -> Element {
        match self {
            Self::Converted => CountBigSum::leaf(n),
            Self::OtherAxis => Sum::leaf(n),
            Self::FewerAxes => SumAndAverage::leaf(n),
            Self::MoreAxes => CountSum::leaf(n),
        }
    }

    /// Inserts the `n`th child under `key` into the tree at `at`.
    fn insert<'db, E: Engine>(
        self,
        db: &'db GroveDb<E>,
        at: &[&[u8]],
        (key, n): (&[u8], usize),
        through: Option<&Transaction<'db, E>>,
        v: &GroveVersion,
    ) -> CostResult<(), Error> {
        let child = self.leaf(n);
        match self {
            Self::Converted => CountBigSum::insert(db, at, key, child, through, v),
            Self::OtherAxis => Sum::insert(db, at, key, child, through, v),
            Self::FewerAxes => SumAndAverage::insert(db, at, key, child, through, v),
            Self::MoreAxes => CountSum::insert(db, at, key, child, through, v),
        }
    }

    /// Deletes the child under `key` from the tree at `at`.
    fn delete<'db, E: Engine>(
        self,
        db: &'db GroveDb<E>,
        at: &[&[u8]],
        key: &[u8],
        through: Option<&Transaction<'db, E>>,
        v: &GroveVersion,
    ) -> CostResult<bool, Error> {
        match self {
            Self::Converted => CountBigSum::delete(db, at, key, through, v),
            Self::OtherAxis => Sum::delete(db, at, key, through, v),
            Self::FewerAxes => SumAndAverage::delete(db, at, key, through, v),
            Self::MoreAxes => CountSum::delete(db, at, key, through, v),
        }
    }

    /// What [`hung`] finds before the first write into the tree: the
    /// entries of the tree that was emptied.
    fn before(self) -> Hung {
        let narrow = kind::<CountSum>();
        match self {
            Self::Converted | Self::FewerAxes => (narrow, false, [Some(1), Some(2), Some(3)]),
            Self::OtherAxis => (kind::<Count>(), false, [Some(1), None, None]),
            Self::MoreAxes => (kind::<SumAndAverage>(), false, [None, Some(1), Some(2)]),
        }
    }

    /// What [`hung`] finds once a write into the tree is applied: each
    /// Merk where the element names it, and no stray. `filled` says
    /// whether the primary has a node.
    fn after(self, filled: bool) -> Hung {
        match self {
            Self::Converted => (kind::<CountBigSum>(), filled, [Some(1), Some(3), Some(2)]),
            Self::OtherAxis => (kind::<Sum>(), filled, [None, Some(1), None]),
            Self::FewerAxes => (kind::<SumAndAverage>(), filled, [None, Some(1), Some(2)]),
            Self::MoreAxes => (kind::<CountSum>(), filled, [Some(1), Some(2), Some(3)]),
        }
    }
}

/// The tree type of the element `I::empty()`.
fn kind<I: Indexed>() -> TreeType {
    I::empty().tree_type().expect("a tree")
}

/// What the directory holds under the element of an indexed tree: the
/// tree type of the primary, whether it has a root, and the place of each
/// secondary that is stored under the tag of the count, the sum and the
/// average axis, or `None` where none is entered.
type Hung = (TreeType, bool, [Option<u8>; 3]);

/// [`Hung`] of the tree whose element is in the Merk at `above`, as
/// `through` reads the directory: a transaction with its own writes, and
/// with none the latest committed state. Each subtree that is entered
/// hangs under the element, and the primary at place 0.
fn hung(db: &Lignin, above: Above, through: Option<&Transaction<'_, LigninEngine>>) -> Hung {
    let latest = db.start_transaction();
    let view = through.unwrap_or(&latest).view();
    let entry = |prefix: [u8; 32]| {
        let handle = LigninNodeStore::read_only(view, LigninSubtree::alone(prefix));
        handle.entry().expect("a read of the directory")
    };
    let holds = build_prefix(above.into()).value;
    let primary = build_prefix(at(above).as_slice().into()).value;
    let place = |prefix: [u8; 32]| {
        let host = entry(prefix)?.host.expect("a host");
        assert_eq!((host.subtree, host.key.as_slice()), (holds, &b"idx"[..]));
        Some(host.position)
    };
    assert_eq!(place(primary), Some(0));
    let entered = entry(primary).expect("the primary is entered");
    let tree_type = entered.tree_type().expect("a tree type");
    let axes = [IndexAxis::Count, IndexAxis::Sum, IndexAxis::Avg];
    let places = axes.map(|axis| place(secondary_prefix_for(&primary, axis.tag()).value));
    (tree_type, entered.root_key.is_some(), places)
}

/// What looks at the database while a history runs: it is told the place
/// the history is at and the transaction it writes through, if any.
type Look<'l, 'db, E> = &'l mut dyn FnMut(&str, Option<&Transaction<'db, E>>);

/// What a test looks at on LigninDB while a history runs
/// ([`as_on_rocksdb`]): the place the history is at, its shape and the
/// number of its grove version, the database, and the transaction the
/// history writes through, if any.
type Told<'a> = &'a dyn Fn(&str, (Shape, usize), &Lignin, Option<&Transaction<'_, LigninEngine>>);

/// Whether every call of `answers` was taken.
fn all_taken(answers: &[Answer]) -> bool {
    answers.iter().all(|(.., said)| said.starts_with("Ok("))
}

/// Runs the history `$history` on LigninDB for every shape on both grove
/// versions, with `$look` looking at the database on the way, and holds
/// it to RocksDB: every answer, every cost and every root hash that the
/// history reads. Every call is taken. GroveDB's check of the grove
/// finds no issue, and the physical checker finds the store sound. With
/// `$runs`, the history is run for the shapes and the grove versions
/// that it says.
macro_rules! as_on_rocksdb {
    ($history:expr, $look:expr) => {
        as_on_rocksdb!($history, $look, |_: Shape, _: usize| true)
    };
    ($history:expr, $look:expr, $runs:expr) => {{
        let look: Told<'_> = $look;
        for shape in SHAPES {
            for (number, v) in VERSIONS {
                if !$runs(shape, number) {
                    continue;
                }
                let case = format!("{shape:?} on grove version {number}");
                let dir = tempfile::tempdir().expect("a directory");
                let on_lignin = {
                    let db = Lignin::open_with_engine(dir.path()).expect("a database");
                    let answers = $history(&db, v, shape, &mut |at, through| {
                        look(at, (shape, number), &db, through)
                    });
                    assert!(all_taken(&answers), "{case}: {answers:#?}");
                    let issues = db.verify_grovedb(None, true, false, v);
                    assert_eq!(issues.expect("a check").len(), 0, "{case}");
                    db.flush().expect("a flush");
                    answers
                };
                check(dir.path(), v);
                // Without RocksDB among the crates there is nothing to hold
                // the answers to: every call was taken, and the store is
                // sound.
                #[cfg(not(feature = "rocksdb_storage"))]
                drop(on_lignin);
                #[cfg(feature = "rocksdb_storage")]
                {
                    let dir = tempfile::tempdir().expect("a directory");
                    let db = GroveDb::<crate::RocksDbEngine>::open_with_engine(dir.path());
                    let db = db.expect("RocksDB");
                    let on_rocksdb = $history(&db, v, shape, &mut |_, _| ());
                    assert_eq!(on_lignin.len(), on_rocksdb.len(), "{case}");
                    for (step, (lignin, rocksdb)) in on_lignin.iter().zip(&on_rocksdb).enumerate() {
                        assert_eq!(lignin, rocksdb, "{case}: call {step}");
                    }
                }
            }
        }
    }};
}

/// The smallest history: the tree, and writes into it with no
/// transaction.
fn written<'db, E: Engine>(
    db: &'db GroveDb<E>,
    v: &'db GroveVersion,
    (shape, above): (Shape, Above),
    look: Look<'_, 'db, E>,
) -> Vec<Answer> {
    let mut h = History::new(db, v);
    let at = at(above);
    shape.make(&mut h, above);
    look("made", None);
    h.write("written", shape.insert(db, &at, (b"after", 7), None, v));
    look("written", None);
    h.element("element", db.get(above, b"idx", None, v));
    h.write("written", shape.insert(db, &at, (b"more", 3), None, v));
    h.write("removed", shape.delete(db, &at, b"after", None, v));
    h.write("removed", shape.delete(db, &at, b"more", None, v));
    look("emptied", None);
    h.write("written", shape.insert(db, &at, (b"again", 4), None, v));
    h.element("element", db.get(above, b"idx", None, v));
    h.answers
}

/// D1 and D2, each as the smallest history of it, a third shape that has
/// both a stray and Merks that change places, and a fourth in which a
/// secondary is entered at the place a Merk leaves. An emptied indexed
/// tree whose element was written alone takes a write on grove version
/// 6, where the write stops at the primary and puts no node of the
/// element. Its first batch states anew each Merk that the element names
/// otherwise, lets a secondary go that the element has no more, and
/// enters one that the element has newly: each has no node. On grove
/// version 5 the write carries into the element, and the same history
/// ends in the same entries.
///
/// The tree is at the root of the grove, and in a tree that holds
/// nothing else, whose Merk an element hosts.
#[test]
fn an_emptied_tree_whose_element_was_written_alone_takes_a_write_that_stops() {
    for above in [ROOT, IN_A_TREE] {
        as_on_rocksdb!(
            |db, v, shape, look| written(db, v, (shape, above), look),
            &|at, (shape, _), db, _| {
                let expected = match at {
                    "made" => shape.before(),
                    "written" => shape.after(true),
                    "emptied" => shape.after(false),
                    other => panic!("{other}"),
                };
                assert_eq!(hung(db, above, None), expected, "{shape:?}, {at}");
            }
        );
    }
}

/// The same write in a transaction, with a savepoint before it and a
/// rollback after it: the statements and the leaving of the stray go
/// with the write, and the transaction reads the entries of the emptied
/// tree again. The write is then made once more, which states the Merks
/// anew once more, and is finalized and committed. A rollback to a
/// savepoint that was set after the finalize takes a later write back
/// and leaves the Merks where the element names them.
fn in_a_transaction<'db, E: Engine>(
    db: &'db GroveDb<E>,
    v: &'db GroveVersion,
    shape: Shape,
    look: Look<'_, 'db, E>,
) -> Vec<Answer> {
    let mut h = History::new(db, v);
    let at = at(ROOT);
    shape.make(&mut h, ROOT);
    let tx = db.start_transaction();
    h.plain("savepoint", db.set_savepoint(&tx));
    h.read(
        "written",
        shape.insert(db, &at, (b"after", 7), Some(&tx), v),
    );
    look("written", Some(&tx));
    // The element is as the last finalize left it, on both engines.
    h.element("element", db.get(ROOT, b"idx", Some(&tx), v));
    h.plain("rolled back", db.rollback_to_savepoint(&tx));
    look("rolled back", Some(&tx));
    h.plain("finalized", db.is_finalized(Some(&tx)));
    h.element("element", db.get(ROOT, b"idx", Some(&tx), v));

    h.read(
        "written",
        shape.insert(db, &at, (b"again", 4), Some(&tx), v),
    );
    look("written", Some(&tx));
    h.plain("finalized", db.is_finalized(Some(&tx)));
    h.element("element", db.get(ROOT, b"idx", Some(&tx), v));
    h.read("finalize", db.finalize(&tx, v));
    h.read("root", db.root_hash(Some(&tx), v));
    h.element("element", db.get(ROOT, b"idx", Some(&tx), v));

    h.plain("savepoint", db.set_savepoint(&tx));
    let more = shape.insert(db, &at, (b"more", 3), Some(&tx), v);
    h.write_in("written", more, Some(&tx));
    h.plain("rolled back", db.rollback_to_savepoint(&tx));
    look("written", Some(&tx));
    h.read("root", db.root_hash(Some(&tx), v));
    h.read("committed", db.commit_transaction(tx));
    look("committed", None);
    h.write("removed", shape.delete(db, &at, b"again", None, v));
    h.element("element", db.get(ROOT, b"idx", None, v));
    h.answers
}

#[test]
fn a_write_that_stops_and_states_the_merks_anew_is_rolled_back_and_made_again() {
    as_on_rocksdb!(in_a_transaction, &|at, (shape, _), db, through| match at {
        "written" | "committed" => {
            assert_eq!(
                hung(db, ROOT, through),
                shape.after(true),
                "{shape:?}, {at}"
            );
        }
        "rolled back" => {
            assert_eq!(hung(db, ROOT, through), shape.before(), "{shape:?}");
            // Nothing of the write is committed either.
            assert_eq!(hung(db, ROOT, None), shape.before(), "{shape:?}");
        }
        other => panic!("{other}"),
    });
}

/// What follows a boundary that a tree was given.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Then {
    /// A write in the same transaction, which is finalized and committed.
    Written,
    /// No write: the transaction is finalized with nothing to carry and
    /// committed, and the history ends there, with the database closed
    /// and checked as that commit left it.
    Closed,
    /// No write in the transaction, and writes of the tree after its
    /// commit.
    WrittenLater,
}

/// The tree is given its boundary before a write of it, as a caller does
/// that then writes through a scope (`GroveDb::give_boundary`): the
/// boundary is a record of the primary, put through a handle that names
/// the element, in a group that writes no node.
fn given_its_boundary<'db, E: Engine>(
    db: &'db GroveDb<E>,
    v: &'db GroveVersion,
    (shape, then): (Shape, Then),
    look: Look<'_, 'db, E>,
) -> Vec<Answer> {
    let mut h = History::new(db, v);
    let at = at(ROOT);
    shape.make(&mut h, ROOT);
    let tx = db.start_transaction();
    h.plain("given", db.give_boundary(&[b"idx".to_vec()], &tx, v));
    look("given", Some(&tx));
    if then == Then::Written {
        let after = shape.insert(db, &at, (b"after", 7), Some(&tx), v);
        h.write_in("written", after, Some(&tx));
        look("written", Some(&tx));
    } else {
        h.read("finalize", db.finalize(&tx, v));
        h.read("root", db.root_hash(Some(&tx), v));
    }
    h.read("committed", db.commit_transaction(tx));
    look("committed", None);
    h.element("element", db.get(ROOT, b"idx", None, v));
    if then == Then::WrittenLater {
        h.write("written", shape.insert(db, &at, (b"later", 5), None, v));
        h.write("removed", shape.delete(db, &at, b"later", None, v));
        h.element("element", db.get(ROOT, b"idx", None, v));
    }
    h.answers
}

/// The group that gives a tree its boundary holds a named write for the
/// primary, puts no node of the element, and writes no node at all. On
/// grove version 6 it owes the directory what the first write would, and
/// states the Merks anew itself: they are where the element names them,
/// each with no node, before the write that the boundary was given for.
/// Where no write follows and the transaction is committed, no put of
/// the element's node ever went with the statements: the store that the
/// commit leaves is sound when it is closed, and where the history goes
/// on, the tree takes its writes. On grove version 5 no boundary is
/// given, the transaction has no mark, and a write carries into the
/// element.
#[test]
fn the_group_that_gives_a_tree_its_boundary_states_its_merks_anew() {
    for then in [Then::Written, Then::Closed, Then::WrittenLater] {
        as_on_rocksdb!(
            |db, v, shape, look| given_its_boundary(db, v, (shape, then), look),
            &|at, (shape, number), db, through| {
                let stops = number == 6;
                let expected = match (at, stops) {
                    ("written", _) => shape.after(true),
                    ("committed", _) if then == Then::Written => shape.after(true),
                    // Where writes carry, no boundary is given, and the
                    // entries stay until a write puts the element.
                    ("given" | "committed", false) => shape.before(),
                    ("given" | "committed", true) => shape.after(false),
                    other => panic!("{other:?}"),
                };
                assert_eq!(hung(db, ROOT, through), expected, "{shape:?}, {at}");
                // A mark stands where the boundary was given.
                let marked = !db.is_finalized(through).expect("a look for marks");
                assert_eq!(marked, at == "given" && stops, "{shape:?}, {at}");
            }
        );
    }
}

/// The first write into the tree is one operation of a batch that also
/// writes into a tree beside it, whole or in two segments. The tree
/// beside is under the key `beside`, and is made before the tree, so its
/// node is the root of the root Merk and the node of `idx` hangs under
/// it.
fn in_a_batch<'db, E: Engine>(
    db: &'db GroveDb<E>,
    v: &'db GroveVersion,
    shape: Shape,
    (beside, in_parts): (&'static [u8], bool),
    look: Look<'_, 'db, E>,
) -> Vec<Answer> {
    let mut h = History::new(db, v);
    let tree = Element::empty_tree();
    h.write("beside", db.insert(ROOT, beside, tree, None, None, v));
    shape.make(&mut h, ROOT);
    let item = |key: &[u8]| {
        let item = Element::new_item(key.to_vec());
        QualifiedGroveDbOp::insert_or_replace_op(vec![beside.to_vec()], key.to_vec(), item)
    };
    let child = |key: &[u8], n: usize| {
        let (path, child) = (vec![b"idx".to_vec()], shape.leaf(n));
        QualifiedGroveDbOp::insert_or_replace_op(path, key.to_vec(), child)
    };
    let first = vec![item(b"one"), child(b"after", 7)];
    let batch = match in_parts {
        true => db.apply_partial_batch(first, None, |_cost, _left_over| Ok(vec![]), None, v),
        false => db.apply_batch(first, None, None, v),
    };
    h.write("batch", batch);
    look("written", None);
    let at_beside: &[&[u8]] = &[beside];
    h.element("beside", db.get(at_beside, b"one", None, v));
    h.element("element", db.get(ROOT, b"idx", None, v));
    let second = vec![item(b"two"), child(b"more", 3)];
    h.write("batch", db.apply_batch(second, None, None, v));
    h.write("removed", shape.delete(db, &at(ROOT), b"after", None, v));
    h.element("element", db.get(ROOT, b"idx", None, v));
    h.answers
}

/// A batch that writes into the tree and into a tree beside it stops at
/// both on grove version 6, and puts neither element. It is applied
/// whole, as a group of one batch, and in two segments, as a group of
/// two of which neither puts the node of `idx`: the Merks are stated
/// anew with the first, before the batch that writes them. The tree
/// beside is under a key before `idx` and under one after it. The
/// history is RocksDB's.
///
/// **A difference on the grove versions that carry, which is as it was
/// (open).** A batch in two segments whose first segment is the first
/// write into a tree of the shape `OtherAxis` or `MoreAxes` is refused
/// on LigninDB on grove version 5, where RocksDB takes it. The second
/// segment puts the node of the element, so the stray leaves, and the
/// Merks are stated anew, with that batch, and the secondary of the new
/// axis is entered with the first, at the place another Merk still has.
/// It is asserted as it is, and not held to be right.
#[test]
fn a_batch_that_stops_at_the_tree_and_at_a_tree_beside_it_states_the_merks_anew() {
    for beside in [&b"a"[..], b"z"] {
        for in_parts in [false, true] {
            as_on_rocksdb!(
                |db, v, shape, look| in_a_batch(db, v, shape, (beside, in_parts), look),
                &|at, (shape, _), db, _| {
                    assert_eq!(at, "written");
                    assert_eq!(hung(db, ROOT, None), shape.after(true), "{shape:?}");
                },
                |shape: Shape, number: usize| {
                    !(in_parts && number == 5 && shape.enters_at_a_taken_place())
                }
            );
        }
        // The difference that is as it was.
        for shape in SHAPES
            .into_iter()
            .filter(|shape| shape.enters_at_a_taken_place())
        {
            let dir = tempfile::tempdir().expect("a directory");
            let db = Lignin::open_with_engine(dir.path()).expect("a database");
            let look = &mut |_: &str, _: Option<&Transaction<'_, LigninEngine>>| ();
            let answers = in_a_batch(&db, &GROVE_V5, shape, (beside, true), look);
            let refused = answers.iter().find(|(call, ..)| call == "batch");
            let refused = &refused.expect("the batch").2;
            assert!(
                refused.starts_with("Err(StorageError(")
                    && refused.contains("has a Merk at position"),
                "{shape:?}: {refused}"
            );
        }
    }
}

/// Where no batch of a group puts the node of the element, only a Merk
/// with no node is stated anew, and only a secondary with no node
/// leaves: of a Merk that has a node the cell of the element names the
/// root, at the place it had when the node was last put.
///
/// No operation of GroveDB writes the element of an indexed tree alone
/// over Merks that have nodes, so the element is written here through a
/// handle of the engine: a count-and-sum indexed tree of three axes with
/// a child, and over its element one that keeps fewer axes and names the
/// roots that are there. A group that then holds a named write for the
/// primary and puts no node of the element is, on every grove version:
///
/// - refused as not supported, with nothing of it applied, where the
///   new element names a Merk that has a node at another place (the
///   sum and the average axis, each a place down);
/// - applied where the element names every Merk it keeps at its place
///   (the count and the sum axis), and the secondary of the average
///   axis, which it has no more and which has a node, stays entered at
///   its place.
#[test]
fn a_merk_that_has_a_node_is_not_stated_anew_where_no_batch_puts_its_element() {
    use grovedb_merk::{element::costs::ElementCostExtensions, Merk, Op, TreeFeatureType};
    use grovedb_storage::{Error as StorageError, FlatStore};

    use crate::operations::indexed_tree::indexed_element_axes;

    for (number, v) in VERSIONS {
        for keeps in [
            [IndexAxis::Sum, IndexAxis::Avg],
            [IndexAxis::Count, IndexAxis::Sum],
        ] {
            let case = format!("{keeps:?} on grove version {number}");
            let (_dir, engine) = super::engine();
            let db = GroveDb::from_engine(engine);
            let top = at(ROOT);
            db.insert(ROOT, b"idx", CountSum::empty(), None, None, v)
                .unwrap()
                .expect("an indexed tree");
            (CountSum::insert(&db, &top, &[0], CountSum::leaf(0), None, v).unwrap())
                .expect("a child");
            let before = hung(&db, ROOT, None);
            assert_eq!(
                before,
                (kind::<CountSum>(), true, [Some(1), Some(2), Some(3)])
            );

            // The element with fewer axes, each with the root it has.
            let element = db.get(ROOT, b"idx", None, v).unwrap().expect("the tree");
            let roots = indexed_element_axes(&element).expect("an indexed tree");
            let kept = (roots.iter())
                .filter(|(axis, _)| keeps.contains(axis))
                .map(|(axis, root)| (axis.tag(), root.clone()));
            let Element::ProvableCountProvableSumIndexedTree(primary, count, sum, _, flags) =
                element
            else {
                panic!("{case}: {element:?}");
            };
            let fewer = Element::ProvableCountProvableSumIndexedTree(
                primary,
                count,
                sum,
                kept.collect(),
                flags,
            );

            let engine = db.engine();
            let tx = engine.start_transaction();
            let batch = <LigninEngine as Engine>::Batch::default();
            let root = engine.subtree(ROOT.into(), Some(&batch), &tx).unwrap();
            let cost = Some(&Element::value_defined_cost_for_serialized_value);
            let mut merk = Merk::open_base(root, TreeType::NormalTree, cost, v)
                .unwrap()
                .expect("the root Merk");
            let stated = fewer.serialize(v).expect("the bytes of an element");
            let put = Op::Put(stated, TreeFeatureType::BasicMerkNode);
            (merk.apply::<_, Vec<u8>>(&[(b"idx".to_vec(), put)], &[], None, v))
                .unwrap()
                .expect("a write of the root Merk");
            drop(merk);
            (engine.apply_batch(batch, &tx).unwrap()).expect("the element alone");
            // The element was written alone: the entries are as they were.
            assert_eq!(hung(&db, ROOT, Some(&tx)), before, "{case}");

            // A named write for the primary, and no node of the element.
            let batch = <LigninEngine as Engine>::Batch::default();
            let handle = engine
                .subtree(top.as_slice().into(), Some(&batch), &tx)
                .unwrap();
            (handle.aux().put(b"k", b"v", None).unwrap()).expect("staging");
            drop(handle);
            let applied = engine.apply_batch(batch, &tx).unwrap();
            match keeps.contains(&IndexAxis::Count) {
                // The sum and the average axis would each go a place down.
                false => {
                    let said = match applied.expect_err("a Merk with a node at another place") {
                        StorageError::NotSupported(said) => said,
                        other => panic!("{case}: {other}"),
                    };
                    assert!(
                        said.contains("not all entered where it names them"),
                        "{said}"
                    );
                }
                // The secondary of the average axis is a stray with a node.
                true => {
                    applied.unwrap_or_else(|error| panic!("{case}: {error}"));
                }
            }
            assert_eq!(hung(&db, ROOT, Some(&tx)), before, "{case}");
            engine.rollback_transaction(&tx).expect("a rollback");
        }
    }
}
