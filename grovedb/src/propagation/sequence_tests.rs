//! Generated sequences of writes, made once on grove version 5, where
//! every write carries to the root of the grove, and once on grove version
//! 6, where a write stops and a finalize carries: after the last finalize
//! both groves have one root hash, for a tree of every kind that keeps its
//! elements in a Merk of its own.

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
            Step::Finalize => self.db.finalize(self.tx(), self.version).unwrap(),
            Step::Savepoint => {
                self.savepoints += 1;
                self.db.set_savepoint(self.tx())
            }
            Step::Rollback if self.savepoints == 0 => Ok(()),
            Step::Rollback => {
                self.savepoints -= 1;
                self.db.rollback_to_savepoint(self.tx())
            }
            Step::Commit => {
                self.finalize();
                let tx = self.tx.take().expect("a transaction is open");
                let committed = self.db.commit_transaction(tx).unwrap();
                self.tx = Some(self.db.start_transaction());
                self.savepoints = 0;
                committed
            }
        };
        made.is_ok()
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
    let carried_db = grove();
    let stopped_db = grove();
    let mut carried = Run::new(&carried_db, &GROVE_V5);
    let mut stopped = Run::new(&stopped_db, &GROVE_V6);
    for (number, step) in steps.iter().enumerate() {
        let taken = carried.make(step);
        prop_assert_eq!(stopped.make(step), taken, "step {} is {:?}", number, step);
        if matches!(step, Step::Finalize | Step::Commit) {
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

/// Runs generated sequences for each kind of tree: they write the trees of
/// that kind and of the kind after it, three levels deep.
fn sequences_end_in_one_grove() {
    for kind in 0..KINDS {
        let config = ProptestConfig {
            cases: 24,
            max_shrink_iters: 300,
            failure_persistence: None,
            ..ProptestConfig::default()
        };
        let mut runner = proptest::test_runner::TestRunner::new(config);
        let sequences = prop::collection::vec(step(kind), 1..80);
        let held = runner.run(&sequences, |steps| both_end_in_one_grove(&steps));
        if let Err(failed) = held {
            panic!("the trees of kind {kind}: {failed}");
        }
    }
}

#[test]
fn a_sequence_of_writes_that_stop_ends_in_the_grove_of_the_same_writes_carried_one_by_one() {
    sequences_end_in_one_grove();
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
    crate::engine::lignin::holding_from_the_start(sequences_end_in_one_grove);
}
