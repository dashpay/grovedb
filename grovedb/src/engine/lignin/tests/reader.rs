//! The reader held to Merk's path: every read is made twice on one grove,
//! with the reader off and with it on, and the two answers are compared
//! as they print, with their `OperationCost`.
//!
//! The groves and the reads are drawn from a seed, on every grove version
//! that is served. A grove holds trees of every kind that GroveDB takes at
//! that version, nested, with items short and long, sum items,
//! references that lead to an element, to another reference, to nothing
//! and to themselves, wrapped elements, flags, the empty key and long
//! keys, and MMRs with leaves, which are flat records. A read is of a
//! key that a tree holds or of one it does not, at a path that leads to
//! a tree, through an item, through nothing, or through a segment that is
//! too long.
//!
//! Each grove is read with no transaction, in a snapshot, in a write
//! transaction that has writes of its own, through a write scope of that
//! transaction, after its savepoint was rolled back to, inside an undo
//! scope and after that scope was rolled back, after a commit of another
//! writer met the transaction, and after the transaction itself was
//! rolled back.
//!
//! A read that the reader passes on is the same read twice, so the test
//! also counts: it says how many reads the reader answered and how many
//! it passed on by which rule, and holds that it answered most of them
//! and passed on none but under a tree that keeps flat records. It also
//! holds that the reads of each grove version met every kind of answer:
//! an element, no element under the key, no tree on the path, an element
//! on the path that is no tree, and a segment that is too long.

use std::{cell::RefCell, collections::BTreeSet};

use grovedb_costs::OperationCost;
use grovedb_merk::store::lignin::reader::FLAT_RECORDS;
use grovedb_version::version::{GroveVersion, GROVE_VERSIONS};

use super::Lignin;
use crate::{
    engine::{lignin::reader::ReaderCounts, Engine},
    reference_path::ReferencePathType,
    Element, TransactionArg,
};

mod proofs;
mod queries;
mod state;

/// Numbers that a seed fixes (xorshift64*).
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }

    fn one_in(&mut self, of: usize) -> bool {
        self.below(of) == 0
    }

    fn of<'a, T>(&mut self, all: &'a [T]) -> &'a T {
        &all[self.below(all.len())]
    }
}

type Path = Vec<Vec<u8>>;

fn slices(path: &Path) -> Vec<&[u8]> {
    path.iter().map(Vec::as_slice).collect()
}

/// A key: mostly one of few short ones, so that keys meet, and now and
/// then the empty key or a long one.
fn key(random: &mut Random) -> Vec<u8> {
    match random.below(40) {
        0 => Vec::new(),
        1 => vec![b'L'; 40 + random.below(60)],
        2 => vec![b'M'; 255],
        _ => {
            let len = 1 + random.below(3);
            (0..len).map(|_| b'a' + random.below(6) as u8).collect()
        }
    }
}

fn flags(random: &mut Random) -> Option<Vec<u8>> {
    match random.below(4) {
        0 => Some(vec![7; 1 + random.below(5)]),
        _ => None,
    }
}

/// An empty tree of a kind that keeps its data in a Merk, or now and then
/// of one that keeps flat records.
fn tree(random: &mut Random) -> Element {
    let flags = flags(random);
    match random.below(20) {
        0 => Element::empty_sum_tree_with_flags(flags),
        1 => Element::empty_big_sum_tree_with_flags(flags),
        2 => Element::empty_count_tree_with_flags(flags),
        3 => Element::empty_count_sum_tree_with_flags(flags),
        4 => Element::empty_provable_count_tree_with_flags(flags),
        5 => Element::empty_provable_count_sum_tree_with_flags(flags),
        6 => Element::empty_provable_sum_tree_with_flags(flags),
        7 => Element::empty_provable_count_provable_sum_tree_with_flags(flags),
        8 => Element::empty_count_big_sum_tree_with_flags(flags),
        9 => Element::empty_provable_big_sum_tree_with_flags(flags),
        10 => Element::empty_provable_count_provable_big_sum_tree_with_flags(flags),
        11 => Element::empty_provable_sum_indexed_tree_with_flags(flags),
        12 => Element::empty_provable_count_indexed_tree_with_flags(flags),
        13 => Element::empty_mmr_tree_with_flags(flags),
        _ => Element::empty_tree_with_flags(flags),
    }
}

/// An element that is no tree and no reference.
fn leaf(random: &mut Random) -> Element {
    let flags = flags(random);
    let value = |random: &mut Random| {
        let len = match random.below(12) {
            0 => 0,
            1 => 300 + random.below(200),
            2 => 5_000,
            3 if random.one_in(6) => 70_000,
            _ => 1 + random.below(60),
        };
        vec![random.below(256) as u8; len]
    };
    match random.below(10) {
        0 => Element::new_sum_item_with_flags(random.below(1000) as i64 - 500, flags),
        1 => Element::new_item_with_sum_item_with_flags(value(random), 7, flags),
        2 => Element::new_item_allowing_bidirectional_references_with_flags(value(random), flags),
        _ => Element::new_item_with_flags(value(random), flags),
    }
}

/// Wraps `element` now and then, in a wrapper that it may or may not be
/// taken in.
fn wrapped(random: &mut Random, element: Element) -> Element {
    let wrap = match random.below(12) {
        0 => Element::new_non_counted(element.clone()),
        1 => Element::new_not_summed(element.clone()),
        _ => return element,
    };
    wrap.unwrap_or(element)
}

/// A reference to `to`, a path with its key, or to somewhere near it.
fn reference(random: &mut Random, to: &Path) -> Element {
    let mut to = to.clone();
    if random.one_in(8) {
        to.push(b"nowhere".to_vec());
    }
    let reference = ReferencePathType::AbsolutePathReference(to);
    match random.below(5) {
        0 => Element::new_reference_with_sum_item(reference, 3),
        1 => Element::new_reference_with_hops(reference, Some(1 + random.below(3) as u8)),
        _ => Element::new_reference(reference),
    }
}

/// What a grove remembers of its writes: the paths of the trees that were
/// written, the root among them, and the elements that were written,
/// each as its path with its key. Each is kept with the depth it was
/// written at: 0 with no transaction, and one more for the transaction,
/// its savepoint and its undo scope.
#[derive(Default)]
struct Held {
    trees: Vec<(Path, usize)>,
    written: Vec<(Path, usize)>,
}

/// A grove that a seed made, with what it holds.
struct Grove {
    db: Lignin,
    _dir: tempfile::TempDir,
    held: RefCell<Held>,
    /// Which kinds of answer the reads of the grove had through Merk
    /// ([`ANSWERS`]).
    answers: RefCell<BTreeSet<&'static str>>,
}

/// The kinds of answer that a `get` at a place of a grove has, by how the
/// answer begins as it prints: an element, no element under the key, no
/// tree on the path, an element on the path that is no tree, and a path
/// with a segment that is too long.
const ANSWERS: [&str; 5] = [
    "Ok(",
    "Err(PathKeyNotFound(",
    "Err(PathParentLayerNotFound(",
    "Err(CorruptedPath(",
    "Err(InvalidInput(",
];

impl Grove {
    fn new(seed: u64, v: &GroveVersion) -> Self {
        let dir = tempfile::tempdir().expect("a directory");
        let db = Lignin::open_with_engine(dir.path()).expect("a database is made");
        let grove = Self {
            db,
            _dir: dir,
            held: RefCell::default(),
            answers: RefCell::default(),
        };
        grove.held.borrow_mut().trees.push((Vec::new(), 0));
        let mut random = Random(seed | 1);
        for _ in 0..260 {
            grove.write(&mut random, None, 0, v);
        }
        grove
    }

    /// Writes one element that the numbers choose, where GroveDB takes
    /// it: a tree, a leaf or a reference, into a tree that was written at
    /// `depth` or above it. A write with no transaction is at depth 0.
    fn write(
        &self,
        random: &mut Random,
        transaction: TransactionArg<'_, '_, super::LigninEngine>,
        depth: usize,
        v: &GroveVersion,
    ) {
        let (into, to) = {
            let held = self.held.borrow();
            let within = |all: &[(Path, usize)]| -> Vec<Path> {
                let within = all.iter().filter(|(_, at)| *at <= depth);
                within.map(|(path, _)| path.clone()).collect()
            };
            let (trees, written) = (within(&held.trees), within(&held.written));
            let to = (!written.is_empty()).then(|| random.of(&written).clone());
            (random.of(&trees).clone(), to)
        };
        let key = key(random);
        let element = match (random.below(10), to) {
            (0..=2, _) if into.len() < 4 => tree(random),
            (3, Some(to)) => reference(random, &to),
            _ => leaf(random),
        };
        let element = wrapped(random, element);
        let is_tree = element.is_any_tree();
        let keeps_flat_records = element.uses_non_merk_data_storage();
        let is_mmr = matches!(element, Element::MmrTree(..));
        let path = slices(&into);
        let taken = self
            .db
            .insert(path.as_slice(), &key, element, None, transaction, v);
        if taken.unwrap().is_err() {
            return;
        }
        // An MMR is given leaves by the operation that appends to it,
        // which keeps them as flat records under the positions of its
        // nodes.
        let mut appended = 0;
        if is_mmr {
            for leaf in 0..1 + random.below(3) {
                let value = vec![leaf as u8; 1 + random.below(40)];
                let taken = self
                    .db
                    .mmr_tree_append(path.as_slice(), &key, value, transaction, v);
                appended += u64::from(taken.unwrap().is_ok());
            }
        }
        let mut at = into;
        at.push(key);
        let mut held = self.held.borrow_mut();
        // No element is written under a tree that keeps flat records. A
        // read under one is made all the same: by its place among what
        // was written, and at the positions of the first nodes of an MMR
        // that has leaves.
        if is_tree && !keeps_flat_records {
            held.trees.push((at.clone(), depth));
        }
        for position in 0..2 * appended {
            let mut node = at.clone();
            node.push(position.to_be_bytes().to_vec());
            held.written.push((node, depth));
        }
        held.written.push((at, depth));
    }

    /// Forgets what was written below `depth`: a rollback took it out.
    fn back_to(&self, depth: usize) {
        let mut held = self.held.borrow_mut();
        held.trees.retain(|(_, at)| *at <= depth);
        held.written.retain(|(_, at)| *at <= depth);
    }

    /// Where a read is made: a path and a key.
    fn place(&self, random: &mut Random) -> (Path, Vec<u8>) {
        let held = self.held.borrow();
        let (trees, written) = (&held.trees, &held.written);
        match random.below(10) {
            // An element that was written.
            0..=4 if !written.is_empty() => {
                let mut path = random.of(written).0.clone();
                let key = path.pop().expect("a path with its key");
                (path, key)
            }
            // A key in a tree that was written, which may hold it.
            5..=7 => (random.of(trees).0.clone(), key(random)),
            // A path through an element that may be no tree, or nothing.
            8 if !written.is_empty() => {
                let mut path = random.of(written).0.clone();
                if random.one_in(2) {
                    path.push(key(random));
                }
                (path, key(random))
            }
            // A path with a segment that is too long.
            _ => {
                let mut path = random.of(trees).0.clone();
                path.push(vec![b'X'; 256]);
                (path, key(random))
            }
        }
    }
}

/// One answer as it prints, with its cost.
type Seen = (String, OperationCost);

fn seen<T: std::fmt::Debug, E: std::fmt::Debug>(read: grovedb_costs::CostResult<T, E>) -> Seen {
    (format!("{:?}", read.value), read.cost)
}

/// The point reads of `GroveDb` at one place.
fn point_reads(
    db: &Lignin,
    path: &Path,
    key: &[u8],
    transaction: TransactionArg<'_, '_, super::LigninEngine>,
    v: &GroveVersion,
) -> Vec<(&'static str, Seen)> {
    let path = slices(path);
    let path = path.as_slice();
    let mut qualified = path.to_vec();
    qualified.push(key);
    vec![
        ("get", seen(db.get(path, key, transaction, v))),
        (
            "get, no cache",
            seen(db.get_caching_optional(path.into(), key, false, transaction, v)),
        ),
        (
            "get_raw",
            seen(db.get_raw(path.into(), key, transaction, v)),
        ),
        (
            "get_raw, no cache",
            seen(db.get_raw_caching_optional(path.into(), key, false, transaction, v)),
        ),
        (
            "get_raw_optional",
            seen(db.get_raw_optional(path.into(), key, transaction, v)),
        ),
        (
            "get_raw_optional, no cache",
            seen(db.get_raw_optional_caching_optional(path.into(), key, false, transaction, v)),
        ),
        ("has_raw", seen(db.has_raw(path, key, transaction, v))),
        (
            "follow_reference",
            seen(db.follow_reference(qualified.as_slice().into(), true, transaction, v)),
        ),
    ]
}

/// Makes `reads` point reads at places the numbers choose, each with the
/// reader off and with it on, and holds the two equal.
fn compare(
    grove: &Grove,
    random: &mut Random,
    reads: usize,
    transaction: TransactionArg<'_, '_, super::LigninEngine>,
    v: &GroveVersion,
    stage: &str,
) {
    for _ in 0..reads {
        let (path, key) = grove.place(random);
        let got = same_at(&grove.db, &path, &key, transaction, v, stage);
        let kind = ANSWERS.into_iter().find(|kind| got.starts_with(kind));
        (grove.answers.borrow_mut()).extend(kind);
    }
}

/// Makes the point reads of `key` at `path` with the reader off and with
/// it on, and holds the two equal. It returns what `get` answered, as it
/// prints.
fn same_at(
    db: &Lignin,
    path: &Path,
    key: &[u8],
    transaction: TransactionArg<'_, '_, super::LigninEngine>,
    v: &GroveVersion,
    stage: &str,
) -> String {
    let engine = db.engine();
    engine.read_with_the_reader(false);
    let through_merk = point_reads(db, path, key, transaction, v);
    engine.read_with_the_reader(true);
    let through_the_reader = point_reads(db, path, key, transaction, v);
    engine.read_with_the_reader(false);
    for ((name, merk), (_, reader)) in through_merk.iter().zip(&through_the_reader) {
        assert_eq!(
            reader,
            merk,
            "{name} of the key {} at {:?}, {stage}",
            hex::encode(key),
            path.iter().map(hex::encode).collect::<Vec<_>>(),
        );
    }
    let (_, (get, _)) = through_merk
        .into_iter()
        .next()
        .expect("the reads of a place");
    get
}

fn add(total: &mut ReaderCounts, counts: ReaderCounts) {
    total.served += counts.served;
    total.queries += counts.queries;
    total.proofs += counts.proofs;
    for (rule, passed) in counts.passed {
        *total.passed.entry(rule).or_default() += passed;
    }
}

/// One grove of `seed` on the grove version `v`, read at every stage. It
/// returns what the reader counted, and which kinds of answer the reads
/// had.
fn one_grove(seed: u64, v: &GroveVersion) -> (ReaderCounts, BTreeSet<&'static str>) {
    let grove = Grove::new(seed, v);
    let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let (trees, written) = {
        let held = grove.held.borrow();
        (held.trees.len(), held.written.len())
    };
    assert!(trees > 8, "a grove of seed {seed} holds {trees} trees");
    assert!(
        written > 80,
        "a grove of seed {seed} holds {written} elements"
    );
    let db = &grove.db;

    compare(&grove, &mut random, 60, None, v, "with no transaction");

    let snapshot = db.start_snapshot_read_transaction();
    compare(&grove, &mut random, 30, Some(&snapshot), v, "in a snapshot");
    drop(snapshot);

    // A write transaction with writes of its own.
    let transaction = db.start_transaction();
    let own = Some(&transaction);
    for _ in 0..25 {
        grove.write(&mut random, own, 1, v);
    }
    for _ in 0..4 {
        let mut gone = random.of(&grove.held.borrow().written).0.clone();
        let key = gone.pop().expect("a path with its key");
        let path = slices(&gone);
        let _ = db.delete(path.as_slice(), &key, None, own, v).unwrap();
    }
    compare(&grove, &mut random, 40, own, v, "in a write transaction");

    // The same transaction through a write scope of it, which is then
    // given up.
    let engine = db.engine();
    let scope = engine.open_write_scope(&transaction).expect("a scope");
    let through = Some(super::LigninEngine::scope_transaction(&scope));
    compare(&grove, &mut random, 20, through, v, "through a write scope");
    (engine.rollback_write_scope(scope)).expect("the scope is given up");

    // A savepoint that is rolled back to.
    db.set_savepoint(&transaction).expect("a savepoint");
    for _ in 0..10 {
        grove.write(&mut random, own, 2, v);
    }
    compare(&grove, &mut random, 20, own, v, "after a savepoint");
    (db.rollback_to_savepoint(&transaction)).expect("a rollback to the savepoint");
    compare(
        &grove,
        &mut random,
        20,
        own,
        v,
        "back at a savepoint, before it is forgotten",
    );
    grove.back_to(1);
    compare(&grove, &mut random, 20, own, v, "back at a savepoint");

    // An undo scope, open and rolled back.
    transaction.begin_undo_scope().expect("an undo scope");
    for _ in 0..10 {
        grove.write(&mut random, own, 2, v);
    }
    compare(&grove, &mut random, 20, own, v, "inside an undo scope");
    (transaction.rollback_undo_scope()).expect("the scope is rolled back");
    compare(
        &grove,
        &mut random,
        10,
        own,
        v,
        "after an undo scope, before it is forgotten",
    );
    grove.back_to(1);
    compare(&grove, &mut random, 20, own, v, "after an undo scope");

    // A commit of another writer meets the transaction, which is only
    // read from then on. The records of a tree that both wrote may no
    // longer fit together (`transactions.md` WT7b), and what a write of
    // Merk into such a tree does is no matter of the reader.
    for _ in 0..12 {
        grove.write(&mut random, None, 0, v);
    }
    compare(&grove, &mut random, 40, own, v, "in a met transaction");
    compare(&grove, &mut random, 20, None, v, "beside a met transaction");

    db.rollback_transaction(&transaction).expect("a rollback");
    compare(
        &grove,
        &mut random,
        10,
        own,
        v,
        "in a transaction rolled back, before it is forgotten",
    );
    grove.back_to(0);
    compare(
        &grove,
        &mut random,
        20,
        own,
        v,
        "in a transaction rolled back",
    );
    drop(transaction);
    compare(&grove, &mut random, 30, None, v, "after the transaction");
    (db.engine().reader_counts(), grove.answers.take())
}

#[test]
fn the_reader_reads_an_element_as_merk_does_on_every_grove_version() {
    for (number, v) in GROVE_VERSIONS.iter().enumerate() {
        let mut counts = ReaderCounts::default();
        let mut answers = BTreeSet::new();
        for seed in 1..=6 {
            let (counted, met) = one_grove(seed * 977 + number as u64, v);
            add(&mut counts, counted);
            answers.extend(met);
        }
        let passed = counts.passed_on();
        println!(
            "grove version {}: the reader answered {} point reads and passed on {passed}: {:?}",
            number + 1,
            counts.served,
            counts.passed,
        );
        assert!(
            counts.served > 4 * passed,
            "the reader answered {} reads and passed on {passed} on grove version {}: {:?}",
            counts.served,
            number + 1,
            counts.passed,
        );
        // The reads met every kind of answer.
        assert_eq!(
            answers.into_iter().collect::<Vec<_>>(),
            BTreeSet::from(ANSWERS).into_iter().collect::<Vec<_>>(),
            "grove version {}",
            number + 1
        );
        // A grove of these is in no state that the reader leaves to
        // Merk's path, but under a tree that keeps flat records.
        assert!(
            counts.passed.keys().all(|rule| *rule == FLAT_RECORDS.0),
            "grove version {}: {:?}",
            number + 1,
            counts.passed,
        );
    }
}

/// A grove with a tree at the root under `tree` and an item in it under
/// `key`.
fn a_small_grove(v: &GroveVersion) -> (tempfile::TempDir, Lignin) {
    let dir = tempfile::tempdir().expect("a directory");
    let db = Lignin::open_with_engine(dir.path()).expect("a database is made");
    let root: &[&[u8]] = &[];
    let tree: &[&[u8]] = &[b"tree"];
    (db.insert(root, b"tree", Element::empty_tree(), None, None, v)
        .unwrap())
    .expect("a tree");
    let item = Element::new_item(b"an item".to_vec());
    (db.insert(tree, b"key", item, None, None, v).unwrap()).expect("an item");
    (dir, db)
}

/// A read on a grove version one of whose functions on its way is another
/// than the reader says is passed on, and is what it is through Merk: a
/// point read, a path query and its proof where an element is read
/// otherwise, and a path query where a row is pushed otherwise.
#[test]
fn a_grove_version_that_the_reader_does_not_say_is_read_through_merk() {
    use grovedb_merk::proofs::Query;

    use crate::{query_result_type::QueryResultType, PathQuery, SizedQuery};

    const VERSION: &str = "a grove version whose read the reader does not say";
    let (_dir, db) = a_small_grove(GroveVersion::latest());
    let mut unknown = GroveVersion::latest().clone();
    unknown.grovedb_versions.element.get_optional_from_storage = 2;
    let mut pushed_otherwise = GroveVersion::latest().clone();
    pushed_otherwise.grovedb_versions.element.path_query_push = 3;
    let engine = db.engine();
    let before = engine.reader_counts();
    let at = vec![b"tree".to_vec()];
    same_at(&db, &at, b"key", None, &unknown, "on another grove version");

    let mut all = Query::new();
    all.insert_all();
    let path_query = PathQuery::new(at, SizedQuery::new(all, None, None));
    let pairs = QueryResultType::QueryKeyElementPairResultType;
    let rows = |v: &GroveVersion| {
        let rows = db.query_raw(&path_query, true, true, true, pairs, None, v);
        (format!("{:?}", rows.value), rows.cost)
    };
    let proof = |v: &GroveVersion| {
        let proof = db.prove_query(&path_query, None, v);
        (format!("{:?}", proof.value), proof.cost)
    };
    type Ask<'a> = &'a dyn Fn(&GroveVersion) -> (String, OperationCost);
    let asked: [(Ask<'_>, &GroveVersion); 3] = [
        (&rows, &unknown),
        (&proof, &unknown),
        (&rows, &pushed_otherwise),
    ];
    for (n, (ask, v)) in asked.into_iter().enumerate() {
        engine.read_with_the_reader(false);
        let through_merk = ask(v);
        engine.read_with_the_reader(true);
        let through_the_reader = ask(v);
        engine.read_with_the_reader(false);
        assert_eq!(through_the_reader, through_merk, "read {n}");
        let passed = engine.reader_counts().passed.get(VERSION).copied();
        assert!(passed > Some(n as u64), "read {n}: {passed:?}");
    }

    let after = engine.reader_counts();
    assert_eq!(after.served, before.served);
    let passed = after.passed.get(VERSION).copied().unwrap_or(0);
    assert!(passed > 0, "{after:?}");
    assert_eq!(after.passed_on() - before.passed_on(), passed);
}

/// A subtree that the directory holds under a path which no element
/// hosts a Merk at. A read on a snapshot whose way down from the root
/// comes to that path and finds no element is passed on: Merk's path
/// opens the subtree by the name of its path. A write transaction names
/// a Merk so too, and is answered by the reader.
#[test]
fn a_read_through_a_subtree_that_no_element_hosts_is_passed_on_a_snapshot() {
    use grovedb_merk::{
        store::lignin::{LigninNodeStore, LigninSubtree},
        TreeType,
    };
    use grovedb_storage::prefix::build_prefix;

    const NOT_HOSTED: &str = "a subtree that no element on its path hosts";
    let v = GroveVersion::latest();
    let (_dir, db) = a_small_grove(v);
    {
        let transaction = db.start_transaction();
        let stray: &[&[u8]] = &[b"stray"];
        let prefix = build_prefix(stray.into()).value;
        let handle = LigninNodeStore::immediate(transaction.view(), LigninSubtree::alone(prefix));
        (handle.enter(TreeType::NormalTree)).expect("the subtree is entered");
        drop(handle);
        (db.commit_transaction(transaction).unwrap()).expect("a commit");
    }
    let engine = db.engine();
    let through = vec![b"stray".to_vec(), b"below".to_vec()];

    let before = engine.reader_counts();
    same_at(
        &db,
        &through,
        b"key",
        None,
        v,
        "through a subtree nothing hosts",
    );
    let after = engine.reader_counts();
    let passed = after.passed.get(NOT_HOSTED).copied().unwrap_or(0);
    assert!(passed > 0, "{after:?}");
    assert_eq!(after.passed_on() - before.passed_on(), passed);

    let transaction = db.start_transaction();
    let before = engine.reader_counts();
    let own = Some(&transaction);
    same_at(
        &db,
        &through,
        b"key",
        own,
        v,
        "through it, in a write transaction",
    );
    let after = engine.reader_counts();
    assert_eq!(after.passed_on(), before.passed_on());
    assert!(after.served > before.served);
}

/// A read on a thread where a test has a read of Merk's path fail is
/// passed on, so that it fails there, and is counted under its rule.
#[test]
fn a_read_that_a_test_has_fail_in_merks_path_is_passed_on() {
    use crate::tests::faultable_reads::{with_failed_parent_read, INJECTED_READ_FAILURE};

    const ARMED: &str = "a read while a test has a read of Merk's path fail";
    let dir = tempfile::tempdir().expect("a directory");
    let db = Lignin::open_with_engine(dir.path()).expect("a database is made");
    let v = GroveVersion::latest();
    let root: &[&[u8]] = &[];
    let tree: &[&[u8]] = &[b"tree"];
    (db.insert(root, b"tree", Element::empty_tree(), None, None, v)
        .unwrap())
    .expect("a tree");
    let item = Element::new_item(b"an item".to_vec());
    (db.insert(tree, b"key", item.clone(), None, None, v)
        .unwrap())
    .expect("an item");

    let engine = db.engine();
    engine.read_with_the_reader(true);
    let before = engine.reader_counts();
    assert_eq!(db.get(tree, b"key", None, v).unwrap().expect("a get"), item);
    let failed = with_failed_parent_read(b"tree", || db.get(tree, b"key", None, v).unwrap());
    let failed = failed.expect_err("the read of the parent fails");
    assert!(
        failed.to_string().contains(INJECTED_READ_FAILURE),
        "{failed}"
    );
    assert_eq!(db.get(tree, b"key", None, v).unwrap().expect("a get"), item);
    engine.read_with_the_reader(false);
    let after = engine.reader_counts();
    assert_eq!(after.served - before.served, 2);
    assert_eq!(after.passed.get(ARMED), Some(&1));
    assert_eq!(after.passed_on() - before.passed_on(), 1);
}

/// An element of every kind, with flags and without, and each of them in
/// each wrapper that takes it.
fn every_kind() -> Vec<Element> {
    let to = ReferencePathType::AbsolutePathReference(vec![b"tree".to_vec(), vec![0]]);
    let item = || b"an item".to_vec();
    let mut kinds = Vec::new();
    for flags in [None, Some(vec![1, 2, 3])] {
        let flags = || flags.clone();
        kinds.extend([
            Element::new_item_with_flags(item(), flags()),
            Element::new_item_with_flags(vec![7; 400], flags()),
            Element::new_sum_item_with_flags(5, flags()),
            Element::new_item_with_sum_item_with_flags(item(), 5, flags()),
            Element::new_item_allowing_bidirectional_references_with_flags(item(), flags()),
            Element::new_sum_item_allowing_bidirectional_references_with_flags(5, flags()),
            Element::new_item_with_sum_item_allowing_bidirectional_references_with_flags(
                item(),
                5,
                flags(),
            ),
            Element::new_reference_with_flags(to.clone(), flags()),
            Element::new_reference_with_sum_item_with_flags(to.clone(), 5, flags()),
            Element::new_bidirectional_reference_with_options(to.clone(), None, false, flags()),
            Element::empty_tree_with_flags(flags()),
            Element::empty_sum_tree_with_flags(flags()),
            Element::empty_big_sum_tree_with_flags(flags()),
            Element::empty_count_tree_with_flags(flags()),
            Element::empty_count_sum_tree_with_flags(flags()),
            Element::empty_provable_count_tree_with_flags(flags()),
            Element::empty_provable_count_sum_tree_with_flags(flags()),
            Element::empty_provable_sum_tree_with_flags(flags()),
            Element::empty_provable_count_provable_sum_tree_with_flags(flags()),
            Element::empty_count_big_sum_tree_with_flags(flags()),
            Element::empty_provable_big_sum_tree_with_flags(flags()),
            Element::empty_provable_count_provable_big_sum_tree_with_flags(flags()),
            Element::empty_provable_sum_indexed_tree_with_flags(flags()),
            Element::empty_provable_count_indexed_tree_with_flags(flags()),
            Element::empty_mmr_tree_with_flags(flags()),
            Element::empty_dense_tree_with_flags(3, flags()),
        ]);
        kinds.extend(Element::empty_bulk_append_tree_with_flags(3, flags()));
        kinds.extend(Element::empty_commitment_tree_with_flags(3, flags()));
    }
    for element in kinds.clone() {
        kinds.extend(Element::new_non_counted(element.clone()));
        kinds.extend(Element::new_not_summed(element.clone()));
        kinds.extend(Element::new_not_counted_or_summed(element));
    }
    kinds
}

/// A read through an element of every kind, and of it. Trees of the kinds
/// that sum and count hold an element of every kind that they take, under
/// short keys and long ones, and each element is read, and read through:
/// as the host of the Merk that the read asks for, which for an element
/// that is no tree ends the read with what the read of the host was
/// charged. On every grove version the test says how many kinds a tree
/// took, and holds that it is two in five at least.
#[test]
fn a_read_through_an_element_of_every_kind_is_as_through_merk() {
    let parents: [(&[u8], Element); 6] = [
        (b"tree", Element::empty_tree()),
        (b"sums", Element::empty_sum_tree()),
        (b"counts", Element::empty_count_tree()),
        (b"count sums", Element::empty_count_sum_tree()),
        (b"provable counts", Element::empty_provable_count_tree()),
        (b"provable sums", Element::empty_provable_sum_tree()),
    ];
    let kinds = every_kind();
    for (number, v) in GROVE_VERSIONS.iter().enumerate() {
        let dir = tempfile::tempdir().expect("a directory");
        let db = Lignin::open_with_engine(dir.path()).expect("a database is made");
        let root: &[&[u8]] = &[];
        let mut places: Vec<(Path, Vec<u8>)> = Vec::new();
        let mut taken_kinds = std::collections::BTreeSet::new();
        for (name, parent) in &parents {
            let taken = db.insert(root, name, parent.clone(), None, None, v);
            if taken.unwrap().is_err() {
                continue;
            }
            for (kind, element) in kinds.iter().enumerate() {
                // A key of one byte, and one long enough that the length
                // of the key takes two bytes where it is counted.
                let key = match kind % 3 {
                    0 => vec![b'k'; 130],
                    _ => vec![kind as u8],
                };
                let at: &[&[u8]] = &[name];
                let taken = db.insert(at, &key, element.clone(), None, None, v);
                if taken.unwrap().is_ok() {
                    places.push((vec![name.to_vec()], key));
                    taken_kinds.insert(kind);
                }
            }
        }
        println!(
            "grove version {}: {} of {} kinds were taken, at {} places",
            number + 1,
            taken_kinds.len(),
            kinds.len(),
            places.len(),
        );
        for (path, key) in &places {
            same_at(&db, path, key, None, v, "of an element");
            let mut through = path.clone();
            through.push(key.clone());
            same_at(&db, &through, b"under", None, v, "through an element");
        }
        let transaction = db.start_transaction();
        for (path, key) in places.iter().step_by(3) {
            let mut through = path.clone();
            through.push(key.clone());
            let own = Some(&transaction);
            same_at(
                &db,
                &through,
                b"under",
                own,
                v,
                "through an element, written",
            );
        }
        drop(transaction);
        assert!(
            taken_kinds.len() * 5 >= kinds.len() * 2,
            "grove version {}: {} of {} kinds were taken",
            number + 1,
            taken_kinds.len(),
            kinds.len()
        );
    }
}

/// A read on a snapshot of a grove that holds the mark of a restore which
/// did not finish is passed on, and counted under its rule. A read in a
/// write transaction of that grove is answered by the reader, and so is a
/// read on a snapshot once the mark is gone.
#[test]
fn a_grove_with_the_mark_of_a_restore_is_read_through_merk_on_a_snapshot() {
    const RESTORING: &str = "a grove whose restore has not finished";
    let dir = tempfile::tempdir().expect("a directory");
    let db = Lignin::open_with_engine(dir.path()).expect("a database is made");
    let v = GroveVersion::latest();
    let root: &[&[u8]] = &[];
    let item = Element::new_item(b"an item".to_vec());
    db.insert(root, b"key", item.clone(), None, None, v)
        .unwrap()
        .expect("an insert");
    let engine = db.engine();
    // The read with the reader off and with it on, and what the reader
    // counted for the second.
    let read = |transaction: TransactionArg<'_, '_, super::LigninEngine>| {
        engine.read_with_the_reader(false);
        let through_merk = seen(db.get(root, b"key", transaction, v));
        engine.read_with_the_reader(true);
        let before = engine.reader_counts();
        let through_the_reader = seen(db.get(root, b"key", transaction, v));
        engine.read_with_the_reader(false);
        assert_eq!(through_the_reader, through_merk);
        let after = engine.reader_counts();
        let restoring = |counts: &ReaderCounts| counts.passed.get(RESTORING).copied();
        (
            after.served - before.served,
            restoring(&after).unwrap_or(0) - restoring(&before).unwrap_or(0),
            after.passed_on() - before.passed_on(),
        )
    };
    assert_eq!(read(None), (1, 0, 0));

    let mark = crate::replication::INCOMPLETE_RESTORE_AUX_KEY;
    (db.put_aux(mark, b"a root hash", None, None).unwrap()).expect("the mark is put");
    assert!(db.has_incomplete_restore().expect("a read of the mark"));
    assert_eq!(read(None), (0, 1, 1));
    let transaction = db.start_transaction();
    assert_eq!(read(Some(&transaction)), (1, 0, 0));
    drop(transaction);

    (db.delete_aux(mark, None, None).unwrap()).expect("the mark is removed");
    assert_eq!(read(None), (1, 0, 0));
}

/// The source files of the reader's upper half, and the seam they are
/// written against, from the root of the workspace.
const UPPER_HALF: [&str; 6] = [
    "grovedb/src/engine/lignin/reader/walk.rs",
    "grovedb/src/engine/lignin/reader/charge.rs",
    "grovedb/src/engine/lignin/reader/query.rs",
    "grovedb/src/engine/lignin/reader/prove.rs",
    "merk/src/store/lignin/reader/seam.rs",
    "merk/src/store/lignin/reader/prove.rs",
];

/// What no file of the upper half names: the crates of the store, and
/// what a lower half is made of.
const OF_A_STORE: [&str; 32] = [
    "lignin_format",
    "lignin_tree",
    "lignin_store",
    "lignin_io",
    "lignindb",
    "CellAddress",
    "PageId",
    "SlotId",
    "PinnedNode",
    "PinnedPage",
    "NodeHandle",
    "NodeReader",
    "NodeRef",
    "Operation",
    "LoadBuffers",
    "ValueBuf",
    "Pages",
    "PageMerk",
    "PageRecord",
    "PageKeys",
    "Keyed",
    "KeyedKeys",
    "KeyedMerk",
    "KeyedLink",
    "KeyedRecord",
    "Access",
    "Location",
    "StoredNode",
    "LigninSnapshot",
    "LigninView",
    "LigninNodeStore",
    "WriteTxn",
];

/// The names of `source` outside its comments.
fn names(source: &str) -> impl Iterator<Item = &str> {
    let code = source.lines().map(|line| match line.find("//") {
        Some(comment) => &line[..comment],
        None => line,
    });
    code.flat_map(|line| line.split(|c: char| !(c.is_alphanumeric() || c == '_')))
        .filter(|name| !name.is_empty())
}

#[test]
fn the_upper_half_names_nothing_of_a_store() {
    let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    for file in UPPER_HALF {
        let source = std::fs::read_to_string(workspace.join(file)).expect("a source file");
        let named: Vec<&str> = names(&source)
            .filter(|name| OF_A_STORE.contains(name))
            .collect();
        assert!(named.is_empty(), "{file} names {named:?}");
        // Of the store of Merk on LigninDB it takes the seam and nothing
        // beside it.
        let beside = source
            .match_indices("store::lignin::")
            .filter(|(at, found)| !source[at + found.len()..].starts_with("reader::"))
            .count();
        assert_eq!(beside, 0, "{file} takes of the store beside the seam");
    }
    // The check finds a name where there is one.
    let lower = workspace.join("merk/src/store/lignin/reader/pages.rs");
    let source = std::fs::read_to_string(lower).expect("a source file");
    assert!(names(&source).any(|name| name == "CellAddress"));
    assert_eq!(
        names("let a = Pages; // Keyed").collect::<Vec<_>>(),
        ["let", "a", "Pages"]
    );
}

#[test]
fn the_reader_of_a_new_engine_is_off_but_where_a_test_run_asks_for_it() {
    let dir = tempfile::tempdir().expect("a directory");
    let db = Lignin::open_with_engine(dir.path()).expect("a database is made");
    let v = GroveVersion::latest();
    let root: &[&[u8]] = &[];
    let item = Element::new_item(b"an item".to_vec());
    db.insert(root, b"key", item.clone(), None, None, v)
        .unwrap()
        .expect("an insert");
    let asked_for = std::env::var_os("GROVEDB_TEST_READER").is_some();
    let read = |db: &Lignin| {
        let before = db.engine().reader_counts().served;
        assert_eq!(db.get(root, b"key", None, v).unwrap().expect("a get"), item);
        db.engine().reader_counts().served - before
    };
    println!("the reader of a new engine is on: {asked_for}");
    assert_eq!(read(&db), u64::from(asked_for));
    db.engine().read_with_the_reader(true);
    assert_eq!(read(&db), 1);
    db.engine().read_with_the_reader(false);
    assert_eq!(read(&db), 0);
    assert_eq!(db.engine().reader_counts().passed_on(), 0);
}
