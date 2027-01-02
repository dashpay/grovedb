//! Generated sequences of writes, made once on grove version 5, where
//! every write carries to the root of the grove, and once on grove version
//! 6, where a write stops and a finalize carries: after the last finalize
//! both groves have one root hash. One family of sequences writes the
//! trees of each of the twelve kinds that keep their elements in a Merk
//! of their own ([`Step`]); the other writes the five kinds that keep
//! their data flat and the five kinds of indexed tree, by operations of
//! their own and by batches ([`other_kinds`]).

use grovedb_element::reference_path::ReferencePathType;
use grovedb_merk::element::tree_type::ElementTreeTypeExtensions;
use grovedb_path::SubtreePath;
use grovedb_version::version::{v5::GROVE_V5, v6::GROVE_V6, GroveVersion};
use proptest::prelude::*;

use crate::{
    operations::{delete::DeleteOptions, insert::InsertOptions},
    tests::{make_empty_grovedb, TempGroveDb},
    Element, Error, Transaction,
};

/// The kinds of tree the sequences write: each keeps its elements in a
/// Merk of its own.
fn kinds() -> Vec<Element> {
    vec![
        Element::empty_tree(),
        Element::empty_sum_tree(),
        Element::empty_big_sum_tree(),
        Element::empty_count_tree(),
        Element::empty_count_sum_tree(),
        Element::empty_provable_count_tree(),
        Element::empty_provable_count_sum_tree(),
        Element::empty_provable_sum_tree(),
        Element::empty_provable_big_sum_tree(),
        Element::empty_provable_count_provable_sum_tree(),
        Element::empty_provable_count_provable_big_sum_tree(),
        Element::empty_count_big_sum_tree(),
    ]
}

const KINDS: u8 = 12;
/// A tree of each kind at the root, a tree of its kind in it, and one in
/// that.
const DEPTHS: u8 = 3;
/// The keys a sequence writes under in a Merk: few, so that its steps
/// meet.
const KEYS: u8 = 3;

/// The path of the Merk of the kind `kind`, `depth` trees below the tree
/// of that kind at the root.
fn merk(kind: u8, depth: u8) -> Vec<Vec<u8>> {
    let mut path = vec![vec![b't', kind]];
    path.extend((0..depth).map(|level| vec![b'n', level]));
    path
}

fn key(number: u8) -> Vec<u8> {
    vec![b'k', number]
}

/// One step of a sequence.
#[derive(Clone, Debug)]
enum Step {
    /// An item, or a sum item where the tree keeps a sum, under a key.
    Put {
        kind: u8,
        depth: u8,
        key: u8,
        value: u8,
        flags: bool,
    },
    /// The removal of what is under a key: an element, or a tree with what
    /// it holds.
    Remove {
        kind: u8,
        depth: u8,
        key: u8,
    },
    /// A tree of the Merk's kind under a key, over whatever is there.
    Tree {
        kind: u8,
        depth: u8,
        key: u8,
    },
    /// An item into the tree that `Tree` puts under a key.
    Below {
        kind: u8,
        depth: u8,
        key: u8,
        value: u8,
    },
    /// A reference under a key, to a key of another Merk.
    Refer {
        kind: u8,
        depth: u8,
        key: u8,
        to: (u8, u8, u8),
    },
    /// A finalize, which grove version 5 has none of.
    Finalize,
    Savepoint,
    Rollback,
    /// A commit, and a new transaction.
    Commit,
}

/// A key of a Merk of the kind `kind` or of the kind after it.
fn at(kind: u8) -> impl Strategy<Value = (u8, u8, u8)> {
    (0..2u8, 0..DEPTHS, 0..KEYS)
        .prop_map(move |(other, depth, key)| ((kind + other) % KINDS, depth, key))
}

/// A step of a sequence that writes the trees of the kind `kind` and of
/// the kind after it.
fn step(kind: u8) -> impl Strategy<Value = Step> {
    prop_oneof![
        6 => (at(kind), any::<u8>(), any::<bool>()).prop_map(
            |((kind, depth, key), value, flags)| Step::Put { kind, depth, key, value, flags }
        ),
        3 => at(kind).prop_map(|(kind, depth, key)| Step::Remove { kind, depth, key }),
        3 => at(kind).prop_map(|(kind, depth, key)| Step::Tree { kind, depth, key }),
        4 => (at(kind), any::<u8>()).prop_map(|((kind, depth, key), value)| {
            Step::Below { kind, depth, key, value }
        }),
        2 => (at(kind), at(kind)).prop_map(
            |((kind, depth, key), to)| Step::Refer { kind, depth, key, to }
        ),
        2 => Just(Step::Finalize),
        1 => Just(Step::Savepoint),
        1 => Just(Step::Rollback),
        1 => Just(Step::Commit),
    ]
}

/// The grove before a sequence: for each kind a tree at the root, a tree
/// of that kind in it and one in that, each of the three with one element.
fn grove() -> TempGroveDb {
    let db = make_empty_grovedb();
    for (kind, tree) in kinds().into_iter().enumerate() {
        let kind = kind as u8;
        for depth in 0..DEPTHS {
            let path = merk(kind, depth);
            let (name, parent) = path.split_last().expect("a tree has a host");
            let parent: Vec<&[u8]> = parent.iter().map(Vec::as_slice).collect();
            db.insert(
                SubtreePath::from(parent.as_slice()),
                name,
                tree.clone(),
                None,
                None,
                &GROVE_V5,
            )
            .unwrap()
            .expect("a tree of the grove");
        }
    }
    db
}

/// One grove, on one grove version, and the transaction a sequence writes
/// through.
struct Run<'db> {
    db: &'db TempGroveDb,
    version: &'static GroveVersion,
    tx: Option<Transaction<'db>>,
    savepoints: usize,
}

impl<'db> Run<'db> {
    fn new(db: &'db TempGroveDb, version: &'static GroveVersion) -> Self {
        Run {
            db,
            version,
            tx: Some(db.start_transaction()),
            savepoints: 0,
        }
    }

    fn tx(&self) -> &Transaction<'db> {
        self.tx.as_ref().expect("a transaction is open")
    }

    /// Puts `element` under `key` of the Merk at `path`, over what is
    /// there, but for a tree that holds something: an element put over
    /// such a tree leaves the tree's records under its prefix on RocksDB,
    /// on every grove version, which a verification reports. The sequences
    /// put over a tree with no element, and remove a tree with what it
    /// holds.
    fn insert(&self, path: &[Vec<u8>], key: &[u8], element: Element) -> Result<(), Error> {
        let mut below = path.to_vec();
        below.push(key.to_vec());
        let below: Vec<&[u8]> = below.iter().map(Vec::as_slice).collect();
        let path: Vec<&[u8]> = path.iter().map(Vec::as_slice).collect();
        let held = self
            .db
            .get_raw_optional(
                SubtreePath::from(path.as_slice()),
                key,
                Some(self.tx()),
                self.version,
            )
            .unwrap()?;
        if held.is_some_and(|held| held.is_any_tree())
            && !self
                .db
                .is_empty_tree(below.as_slice(), Some(self.tx()), self.version)
                .unwrap()?
        {
            return Err(Error::InvalidInput("a tree that holds something"));
        }
        let options = InsertOptions {
            validate_insertion_does_not_override_tree: false,
            ..Default::default()
        };
        self.db
            .insert(
                SubtreePath::from(path.as_slice()),
                key,
                element,
                Some(options),
                Some(self.tx()),
                self.version,
            )
            .unwrap()
    }

    /// Makes `step`, and answers whether it was taken or refused.
    fn make(&mut self, step: &Step) -> bool {
        let made = match step {
            Step::Put {
                kind,
                depth,
                key: under,
                value,
                flags,
            } => {
                let sums = kinds()[usize::from(*kind)]
                    .tree_type()
                    .is_some_and(|tree| tree.allows_sum_item());
                let flags = flags.then(|| vec![*value; 3]);
                let element = match sums && value % 2 == 0 {
                    true => Element::new_sum_item_with_flags(i64::from(*value) - 100, flags),
                    false => Element::new_item_with_flags(
                        vec![*value; 1 + (*value % 40) as usize],
                        flags,
                    ),
                };
                self.insert(&merk(*kind, *depth), &key(*under), element)
            }
            Step::Remove {
                kind,
                depth,
                key: under,
            } => {
                let path = merk(*kind, *depth);
                let path: Vec<&[u8]> = path.iter().map(Vec::as_slice).collect();
                let options = DeleteOptions {
                    allow_deleting_non_empty_trees: true,
                    deleting_non_empty_trees_returns_error: false,
                    ..Default::default()
                };
                self.db
                    .delete(
                        SubtreePath::from(path.as_slice()),
                        &key(*under),
                        Some(options),
                        Some(self.tx()),
                        self.version,
                    )
                    .unwrap()
            }
            Step::Tree {
                kind,
                depth,
                key: under,
            } => {
                let tree = kinds()[usize::from(*kind)].clone();
                self.insert(&merk(*kind, *depth), &key(*under), tree)
            }
            Step::Below {
                kind,
                depth,
                key: under,
                value,
            } => {
                let mut path = merk(*kind, *depth);
                path.push(key(*under));
                self.insert(&path, b"below", Element::new_item(vec![*value]))
            }
            Step::Refer {
                kind,
                depth,
                key: under,
                to,
            } => {
                let mut target = merk(to.0, to.1);
                target.push(key(to.2));
                let reference =
                    Element::new_reference(ReferencePathType::AbsolutePathReference(target));
                self.insert(&merk(*kind, *depth), &key(*under), reference)
            }
            Step::Finalize => self.finalized(),
            Step::Savepoint => self.savepoint(),
            Step::Rollback => self.rollback(),
            Step::Commit => self.commit(),
        };
        made.is_ok()
    }

    /// A finalize in the middle of the transaction.
    fn finalized(&self) -> Result<(), Error> {
        self.db.finalize(self.tx(), self.version).unwrap()
    }

    fn savepoint(&mut self) -> Result<(), Error> {
        self.savepoints += 1;
        self.db.set_savepoint(self.tx())
    }

    /// A rollback to the last savepoint, where there is one.
    fn rollback(&mut self) -> Result<(), Error> {
        if self.savepoints == 0 {
            return Ok(());
        }
        self.savepoints -= 1;
        self.db.rollback_to_savepoint(self.tx())
    }

    /// A finalize, a commit, and a new transaction.
    fn commit(&mut self) -> Result<(), Error> {
        self.finalize();
        let tx = self.tx.take().expect("a transaction is open");
        let committed = self.db.commit_transaction(tx).unwrap();
        self.tx = Some(self.db.start_transaction());
        self.savepoints = 0;
        committed
    }

    fn finalize(&self) {
        self.db
            .finalize(self.tx(), self.version)
            .unwrap()
            .expect("the finalize");
    }

    fn root_hash(&self) -> [u8; 32] {
        self.db
            .root_hash(Some(self.tx()), self.version)
            .unwrap()
            .expect("the root hash of a finalized transaction")
    }
}

/// Makes `steps` on both grove versions, and holds the two groves to each
/// other after every finalize and commit, and at the end.
fn both_end_in_one_grove(steps: &[Step]) -> Result<(), TestCaseError> {
    let checked = |step: &Step| matches!(step, Step::Finalize | Step::Commit);
    end_in_one_grove(grove(), grove(), steps, |run, step| run.make(step), checked)
}

/// Makes `steps` by `make` on `carried_db` on grove version 5 and on
/// `stopped_db` on grove version 6. Each step answers `make` the same on
/// both: taken, or refused. After each step that `checked` names, and at the end, the two
/// groves have one root hash; at the end a verification finds of the one
/// what it finds of the other, and on LigninDB the physical checker finds
/// both stores sound.
fn end_in_one_grove<S: std::fmt::Debug, T: PartialEq + std::fmt::Debug>(
    carried_db: TempGroveDb,
    stopped_db: TempGroveDb,
    steps: &[S],
    make: impl Fn(&mut Run<'_>, &S) -> T,
    checked: impl Fn(&S) -> bool,
) -> Result<(), TestCaseError> {
    let mut carried = Run::new(&carried_db, &GROVE_V5);
    let mut stopped = Run::new(&stopped_db, &GROVE_V6);
    for (number, step) in steps.iter().enumerate() {
        let taken = make(&mut carried, step);
        prop_assert_eq!(
            make(&mut stopped, step),
            taken,
            "step {} is {:?}",
            number,
            step
        );
        if checked(step) {
            prop_assert_eq!(
                stopped.root_hash(),
                carried.root_hash(),
                "after step {}",
                number
            );
        }
    }
    stopped.finalize();
    prop_assert_eq!(stopped.root_hash(), carried.root_hash());
    // The hashes and the aggregates of both groves are verified, and not
    // their references: a sequence can remove the target of one, on either
    // grove version. What a verification finds of the one grove it finds
    // of the other.
    let mut found = Vec::new();
    for run in [carried, stopped] {
        let Run {
            db, version, tx, ..
        } = run;
        db.commit_transaction(tx.expect("a transaction is open"))
            .unwrap()
            .expect("the last commit");
        let issues = db
            .verify_grovedb(None, false, false, version)
            .expect("the grove is verified");
        found.push(
            issues
                .into_iter()
                .collect::<std::collections::BTreeMap<_, _>>(),
        );
    }
    prop_assert_eq!(&found[1], &found[0]);
    #[cfg(grovedb_test_engine = "lignin")]
    for (db, version) in [(&carried_db, &GROVE_V5), (&stopped_db, &GROVE_V6)] {
        let mut rules = grovedb_merk::store::lignin::hash::MerkHashRules::for_check(version);
        let report = db.engine().database().verify(Some(&mut rules));
        prop_assert!(report.is_sound(), "{:#?}", report.findings);
    }
    prop_assert_eq!(
        stopped_db.root_hash(None, &GROVE_V6).unwrap().unwrap(),
        carried_db.root_hash(None, &GROVE_V5).unwrap().unwrap()
    );
    Ok(())
}

/// The runner of `cases` generated sequences. With a seed it draws the
/// sequences of that seed, which are the same in every run; with none
/// it draws others in every run.
fn runner(cases: u32, seed: Option<u64>) -> proptest::test_runner::TestRunner {
    use proptest::test_runner::{RngAlgorithm, TestRng, TestRunner};

    let config = ProptestConfig {
        cases,
        max_shrink_iters: 300,
        failure_persistence: None,
        ..ProptestConfig::default()
    };
    match seed {
        Some(seed) => {
            let mut bytes = [0; 32];
            bytes[..8].copy_from_slice(&seed.to_le_bytes());
            let rng = TestRng::from_seed(RngAlgorithm::ChaCha, &bytes);
            TestRunner::new_with_rng(config, rng)
        }
        None => TestRunner::new(config),
    }
}

/// Runs `cases` generated sequences that write the trees of `kind` and
/// of the kind after it, three levels deep: those of `seed`, or with no
/// seed ones that the run draws.
fn sequences_of_a_kind_end_in_one_grove(kind: u8, cases: u32, seed: Option<u64>) {
    let mut runner = runner(cases, seed);
    let sequences = prop::collection::vec(step(kind), 1..80);
    let held = runner.run(&sequences, |steps| both_end_in_one_grove(&steps));
    if let Err(failed) = held {
        panic!("the trees of kind {kind}, with the seed {seed:?}: {failed}");
    }
}

/// Runs `cases` generated sequences for each kind of tree, which the
/// run draws.
fn sequences_end_in_one_grove(cases: u32) {
    for kind in 0..KINDS {
        sequences_of_a_kind_end_in_one_grove(kind, cases, None);
    }
}

/// Sequences that every run of
/// [`a_sequence_of_writes_that_stop_and_hold_their_elements_ends_in_the_same_grove`]
/// makes before the ones it draws: each a kind of tree, a seed, and how
/// many sequences of that seed.
#[cfg(grovedb_test_engine = "lignin")]
const HELD: [(u8, u64, u32); 3] = [(0, 1, 6), (5, 2, 6), (10, 3, 6)];

#[test]
fn a_sequence_of_writes_that_stop_ends_in_the_grove_of_the_same_writes_carried_one_by_one() {
    sequences_end_in_one_grove(24);
}

/// On LigninDB a write that stops is applied once more where the tree
/// pages found no room for the root of its Merk, with the element that
/// hosts the Merk held (`docs/lignindb/stop-points.md`, section 8). Here
/// every write that stops holds that element from its first application:
/// the sequences end in the same grove, and in a store that the physical
/// checker finds sound.
#[cfg(grovedb_test_engine = "lignin")]
#[test]
fn a_sequence_of_writes_that_stop_and_hold_their_elements_ends_in_the_same_grove() {
    crate::engine::lignin::holding_from_the_start(|| {
        for (kind, seed, cases) in HELD {
            sequences_of_a_kind_end_in_one_grove(kind, cases, Some(seed));
        }
        sequences_end_in_one_grove(6);
    });
}

/// The kinds of tree that the sequences above do not write: the five that
/// keep their data flat, each appended to by a batch, and the five kinds
/// of indexed tree, each written by the operations of its kind and by a
/// batch.
mod other_kinds {
    use std::{cell::RefCell, collections::BTreeSet};

    use super::*;
    use crate::{
        batch::QualifiedGroveDbOp,
        tests::stop_point_batch_tree_kinds_tests::{
            append, build_flat, build_indexed, flat_trees, INDEXED,
        },
    };

    /// There are five kinds that keep their data flat, and five kinds of
    /// indexed tree.
    const EACH: u8 = 5;
    /// The keys of the entries that a sequence writes in an indexed tree:
    /// two that the tree is made with, and two more.
    const ENTRIES: [&[u8]; 4] = [b"e1", b"e2", b"e3", b"e4"];

    /// One write, which a sequence makes by itself or in a batch.
    #[derive(Clone, Debug)]
    enum Write {
        /// An append to the tree of a flat kind: the one in the root Merk,
        /// or the one under a tree.
        Append { kind: u8, under: bool, index: u8 },
        /// An entry of an indexed tree, over the one under its key.
        Entry { kind: u8, key: u8, number: u8 },
        /// An item beside the flat trees that are under a tree.
        Beside { value: u8 },
    }

    #[derive(Clone, Debug)]
    enum Other {
        One(Write),
        /// The removal of an entry of an indexed tree.
        Leave {
            kind: u8,
            key: u8,
        },
        /// An element of the entry of an indexed tree that is a tree.
        Inside {
            kind: u8,
            value: u8,
        },
        Batch(Vec<Write>),
        Finalize,
        Savepoint,
        Rollback,
        Commit,
    }

    fn write() -> impl Strategy<Value = Write> {
        prop_oneof![
            5 => (0..EACH, any::<bool>(), any::<u8>())
                .prop_map(|(kind, under, index)| Write::Append { kind, under, index }),
            5 => (0..EACH, 0..4u8, any::<u8>())
                .prop_map(|(kind, key, number)| Write::Entry { kind, key, number }),
            1 => any::<u8>().prop_map(|value| Write::Beside { value }),
        ]
    }

    fn step() -> impl Strategy<Value = Other> {
        prop_oneof![
            8 => write().prop_map(Other::One),
            2 => (0..EACH, 0..4u8).prop_map(|(kind, key)| Other::Leave { kind, key }),
            2 => (0..EACH, any::<u8>()).prop_map(|(kind, value)| Other::Inside { kind, value }),
            5 => prop::collection::vec(write(), 2..5).prop_map(Other::Batch),
            2 => Just(Other::Finalize),
            1 => Just(Other::Savepoint),
            1 => Just(Other::Rollback),
            1 => Just(Other::Commit),
        ]
    }

    /// The path of the indexed tree of `kind`.
    fn indexed(kind: u8) -> [&'static [u8]; 2] {
        [b"x".as_slice(), INDEXED[usize::from(kind)].key()]
    }

    fn entry(kind: u8, number: u8) -> Element {
        INDEXED[usize::from(kind)].entry(i64::from(number))
    }

    /// `write` as an operation of a batch.
    fn op(write: &Write) -> QualifiedGroveDbOp {
        let owned = |path: &[&[u8]]| -> Vec<Vec<u8>> {
            path.iter().map(|segment| segment.to_vec()).collect()
        };
        match write {
            Write::Append { kind, under, index } => {
                let at: &[&[u8]] = if *under { &[b"f".as_slice()] } else { &[] };
                append(at, flat_trees()[usize::from(*kind)].0, *index)
            }
            Write::Entry { kind, key, number } => QualifiedGroveDbOp::insert_or_replace_op(
                owned(&indexed(*kind)),
                ENTRIES[usize::from(*key)].to_vec(),
                entry(*kind, *number),
            ),
            Write::Beside { value } => QualifiedGroveDbOp::insert_or_replace_op(
                owned(&[b"f".as_slice()]),
                b"i".to_vec(),
                Element::new_item(vec![*value; 3]),
            ),
        }
    }

    /// What a write is called where the steps that were taken are counted.
    fn named(write: &Write) -> String {
        match write {
            Write::Append { kind, .. } => {
                let key = flat_trees()[usize::from(*kind)].0;
                format!("an append to {}", String::from_utf8_lossy(key))
            }
            Write::Entry { kind, .. } => {
                let key = INDEXED[usize::from(*kind)].key();
                format!("an entry of the tree {}", String::from_utf8_lossy(key))
            }
            Write::Beside { .. } => "an item beside".to_owned(),
        }
    }

    /// The steps that a sequence must have taken at least once for the
    /// test to have held anything of them: each kind of write by itself
    /// and in a batch, and for each kind of indexed tree a removal of an
    /// entry and a write under an entry.
    fn expected() -> BTreeSet<String> {
        let mut steps = BTreeSet::new();
        for kind in 0..EACH {
            let append = Write::Append {
                kind,
                under: false,
                index: 0,
            };
            let entry = Write::Entry {
                kind,
                key: 0,
                number: 0,
            };
            for write in [append, entry] {
                steps.insert(named(&write));
                steps.insert(format!("in a batch, {}", named(&write)));
            }
            let tree = String::from_utf8_lossy(INDEXED[usize::from(kind)].key()).into_owned();
            steps.insert(format!("a removal from the tree {tree}"));
            steps.insert(format!("a write under an entry of the tree {tree}"));
        }
        steps
    }

    /// The names of what `step` writes, for the count of what was taken.
    fn names(step: &Other) -> Vec<String> {
        let tree = |kind: &u8| String::from_utf8_lossy(INDEXED[usize::from(*kind)].key());
        match step {
            Other::One(write) => vec![named(write)],
            Other::Leave { kind, .. } => vec![format!("a removal from the tree {}", tree(kind))],
            Other::Inside { kind, .. } => {
                vec![format!("a write under an entry of the tree {}", tree(kind))]
            }
            Other::Batch(writes) => (writes.iter())
                .map(|write| format!("in a batch, {}", named(write)))
                .collect(),
            _ => Vec::new(),
        }
    }

    /// What a step came to.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Made {
        Refused,
        Taken,
        /// A removal of an entry that was not there: nothing was removed.
        Nothing,
    }

    fn make(run: &mut Run<'_>, step: &Other) -> Made {
        let (db, version) = (run.db, run.version);
        let made = match step {
            // An entry by the insert of its kind of tree, and any other
            // write as a batch of one.
            Other::One(Write::Entry { kind, key, number }) => INDEXED[usize::from(*kind)]
                .insert_entry(
                    db,
                    ENTRIES[usize::from(*key)],
                    entry(*kind, *number),
                    Some(run.tx()),
                    version,
                )
                .unwrap(),
            Other::One(write) => db
                .apply_batch(vec![op(write)], None, Some(run.tx()), version)
                .unwrap(),
            Other::Leave { kind, key } => {
                let removed = INDEXED[usize::from(*kind)]
                    .delete_entry(db, ENTRIES[usize::from(*key)], Some(run.tx()), version)
                    .unwrap();
                return match removed {
                    Ok(true) => Made::Taken,
                    Ok(false) => Made::Nothing,
                    Err(_) => Made::Refused,
                };
            }
            Other::Inside { kind, value } => {
                let [x, tree] = indexed(*kind);
                let inside = INDEXED[usize::from(*kind)].tree_entry().1;
                let key = [b'u', value % 3];
                let at: &[&[u8]] = &[x, tree, b"tree".as_slice()];
                db.insert(at, &key, inside, None, Some(run.tx()), version)
                    .unwrap()
            }
            Other::Batch(writes) => {
                let ops = writes.iter().map(op).collect();
                db.apply_batch(ops, None, Some(run.tx()), version).unwrap()
            }
            Other::Finalize => run.finalized(),
            Other::Savepoint => run.savepoint(),
            Other::Rollback => run.rollback(),
            Other::Commit => run.commit(),
        };
        match made {
            Ok(()) => Made::Taken,
            Err(_) => Made::Refused,
        }
    }

    /// The grove before a sequence, made on `version`: a tree of each flat
    /// kind in the root Merk and under a tree, and under another tree an
    /// indexed tree of each kind with two entries and an entry that is a
    /// tree.
    fn grove(version: &GroveVersion) -> TempGroveDb {
        let db = make_empty_grovedb();
        build_flat(&db, version);
        build_indexed(&db, version);
        db
    }

    /// Makes `steps` on both grove versions ([`end_in_one_grove`]), and
    /// puts what each step that was taken wrote into `taken` ([`names`]).
    fn both_end_in_one_grove(
        steps: &[Other],
        taken: &RefCell<BTreeSet<String>>,
    ) -> Result<(), TestCaseError> {
        let checked = |step: &Other| matches!(step, Other::Finalize | Other::Commit);
        let counted = |run: &mut Run<'_>, step: &Other| {
            let made = make(run, step);
            if made == Made::Taken {
                taken.borrow_mut().extend(names(step));
            }
            made
        };
        end_in_one_grove(grove(&GROVE_V5), grove(&GROVE_V6), steps, counted, checked)
    }

    /// Runs `cases` generated sequences: those of `seed`, or with no
    /// seed ones that the run draws.
    fn sequences_end_in_one_grove(cases: u32, seed: Option<u64>) {
        let mut runner = runner(cases, seed);
        let sequences = prop::collection::vec(step(), 1..60);
        let taken = RefCell::new(BTreeSet::new());
        let held = runner.run(&sequences, |steps| both_end_in_one_grove(&steps, &taken));
        if let Err(failed) = held {
            panic!("with the seed {seed:?}: {failed}");
        }
    }

    /// Sequences that every run of
    /// [`a_sequence_of_writes_to_flat_and_indexed_trees_ends_in_the_grove_of_grove_version_5`]
    /// makes before the ones it draws: each a seed, and how many
    /// sequences of that seed. The last sequence of each has a commit
    /// that states a node of a Merk and nothing of the node that hosts
    /// it.
    const SEEDED: [(u64, u32); 3] = [(2, 6), (10, 8), (7, 17)];

    /// Each grove is made on its own grove version, so the trees that the
    /// writes of grove version 6 find were made by writes that stopped.
    #[test]
    fn a_sequence_of_writes_to_flat_and_indexed_trees_ends_in_the_grove_of_grove_version_5() {
        for (seed, cases) in SEEDED {
            sequences_end_in_one_grove(cases, Some(seed));
        }
        sequences_end_in_one_grove(48, None);
    }

    /// One transaction puts an entry of an indexed tree in a batch with
    /// appends, puts an element under an entry of another indexed tree,
    /// and removes the first entry again: its commit states nodes of
    /// the Merks of the first tree, whose hashes are as they were, and
    /// nothing of the node that hosts them.
    #[test]
    fn an_entry_that_one_transaction_puts_and_removes_again_ends_in_one_grove() {
        let entry = |kind: u8, key: u8| Write::Entry {
            kind,
            key,
            number: 0,
        };
        let append = |kind: u8, under: bool| Write::Append {
            kind,
            under,
            index: 0,
        };
        let steps = [
            Other::Batch(vec![
                entry(2, 3),
                append(0, false),
                append(1, false),
                append(3, true),
            ]),
            Other::Savepoint,
            Other::Inside { kind: 3, value: 0 },
            Other::Leave { kind: 2, key: 3 },
            Other::Commit,
        ];
        let taken = RefCell::new(BTreeSet::new());
        both_end_in_one_grove(&steps, &taken).expect("the two groves are one");
    }

    /// A step that both grove versions refuse holds nothing, and a
    /// generated sequence need not hold a step of every kind. One sequence
    /// that is written out has each: every kind of write by itself and in
    /// a batch, and for each kind of indexed tree the removal of an entry
    /// that is there and a write under an entry. Every one of them is
    /// taken, on both grove versions.
    #[test]
    fn every_kind_of_write_to_a_flat_or_an_indexed_tree_is_taken_and_ends_in_one_grove() {
        let mut steps = Vec::new();
        for kind in 0..EACH {
            let append = |under: bool, index: u8| Write::Append { kind, under, index };
            let entry = |key: u8, number: u8| Write::Entry { kind, key, number };
            steps.extend([
                Other::One(append(false, 1)),
                Other::One(entry(2, 40)),
                Other::Savepoint,
                Other::One(append(true, 2)),
                Other::Rollback,
                Other::Batch(vec![
                    append(true, 3),
                    entry(3, 5),
                    Write::Beside { value: kind },
                ]),
                // The entry `e1` is one the tree was made with.
                Other::Leave { kind, key: 0 },
                Other::Inside { kind, value: 1 },
                Other::Finalize,
                Other::Batch(vec![append(false, 4), entry(1, 60)]),
                Other::Commit,
            ]);
        }
        let taken = RefCell::new(BTreeSet::new());
        both_end_in_one_grove(&steps, &taken).expect("the two groves are one");
        let taken = taken.into_inner();
        let never: Vec<_> = expected().difference(&taken).cloned().collect();
        assert!(never.is_empty(), "never taken: {never:?}");
    }

    /// As
    /// [`a_sequence_of_writes_that_stop_and_hold_their_elements_ends_in_the_same_grove`].
    #[cfg(grovedb_test_engine = "lignin")]
    #[test]
    fn a_sequence_of_writes_to_flat_and_indexed_trees_that_hold_their_elements_ends_in_the_same_grove(
    ) {
        crate::engine::lignin::holding_from_the_start(|| sequences_end_in_one_grove(12, None));
    }
}
