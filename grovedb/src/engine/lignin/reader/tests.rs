//! The upper half on a lower half whose reads are not of one state: a
//! write that the transaction takes between two reads of one query shows
//! in the reads after it, as it does on Merk's path, whose cursor reads at
//! each move and which opens a Merk again for each key.
//!
//! A query is one call and writes nothing, so a test of one thread cannot
//! write between two of its reads from outside. These tests write from
//! inside: the lower half they hand the upper half is the one by key, with
//! a call of the test before each of its reads of a walk's values and of a
//! node by its key.
//!
//! A third test hands the upper half the lower half of a snapshot, which
//! reads one state, with the value of one row replaced by bytes that hold
//! no element: the range passes the read on, whether the row is in its
//! first pass or in a later one, whose rows it takes as it visits them.

use std::cell::Cell;

use grovedb_costs::OperationCost;
use grovedb_merk::{
    proofs::Query,
    store::lignin::reader::{Answer, HashOf, Keyed, Lower, Pages, Record, Span, Stop, Visit},
    CryptoHash,
};
use grovedb_version::version::GroveVersion;

use super::{
    query::Asked,
    walk::{Halt, Walk, FAILED},
    ReaderCounts,
};
use crate::{
    element::{query::ElementQueryExtensions, query_options::QueryOptions},
    engine::{
        lignin::{Kind, LigninEngine, LigninTransaction},
        Engine,
    },
    query_result_type::{QueryResultElement, QueryResultType},
    Element, GroveDb, PathQuery, SizedQuery,
};

/// The lower half `lower`, with `before` called before each read of the
/// values of a walk, with `None`, and of a node by its key, with the key.
/// Where `garbled` names a key, a walk is shown the row under it with
/// bytes that hold no element for its value.
struct Told<'t, L: Lower> {
    lower: L,
    before: &'t dyn Fn(Option<&[u8]>),
    garbled: Option<&'t [u8]>,
}

/// Bytes that no element decodes from.
const NO_ELEMENT: &[u8] = &[0xff, 0xff];

impl<L: Lower> Lower for Told<'_, L> {
    type Keys = L::Keys;
    type Link = L::Link;
    type Merk = L::Merk;
    type Record = L::Record;

    fn reads_one_state(&self) -> bool {
        self.lower.reads_one_state()
    }

    fn base(&mut self) -> Result<L::Merk, Stop> {
        self.lower.base()
    }

    fn base_root_key(&mut self) -> Result<Option<Vec<u8>>, Stop> {
        self.lower.base_root_key()
    }

    fn at<S: AsRef<[u8]>>(&mut self, path: &[S]) -> Result<Option<L::Merk>, Stop> {
        self.lower.at(path)
    }

    fn none_at<S: AsRef<[u8]>>(&mut self, path: &[S]) -> Result<(), Stop> {
        self.lower.none_at(path)
    }

    fn hosted<S: AsRef<[u8]>>(
        &mut self,
        host: &L::Record,
        position: usize,
        path: &[S],
    ) -> Result<L::Merk, Stop> {
        self.lower.hosted(host, position, path)
    }

    fn root(&mut self, merk: &L::Merk) -> Result<Option<L::Link>, Stop> {
        self.lower.root(merk)
    }

    fn record(&mut self, merk: &L::Merk, link: &L::Link) -> Result<Answer<L::Record>, Stop> {
        self.lower.record(merk, link)
    }

    fn find<S: AsRef<[u8]>>(
        &mut self,
        merk: &L::Merk,
        path: &[S],
        key: &[u8],
    ) -> Result<Option<L::Record>, Stop> {
        (self.before)(Some(key));
        self.lower.find(merk, path, key)
    }

    fn hash(&mut self, merk: &L::Merk, record: &L::Record, of: HashOf) -> Result<CryptoHash, Stop> {
        self.lower.hash(merk, record, of)
    }

    fn value<'r>(&'r mut self, merk: &L::Merk, record: &'r L::Record) -> Result<&'r [u8], Stop> {
        self.lower.value(merk, record)
    }

    fn keys<S: AsRef<[u8]>>(
        &mut self,
        merk: Option<&L::Merk>,
        path: &[S],
    ) -> Result<L::Keys, Stop> {
        self.lower.keys(merk, path)
    }

    fn values(
        &mut self,
        keys: &mut L::Keys,
        span: Span<'_>,
        visit: &mut Visit<'_, L::Record>,
    ) -> Result<bool, Stop> {
        (self.before)(None);
        let garbled = self.garbled;
        self.lower.values(keys, span, &mut |record, value| {
            let value = match garbled {
                Some(key) if record.key() == key => value.map(|_| NO_ELEMENT),
                _ => value,
            };
            visit(record, value)
        })
    }

    fn beside(&mut self, keys: &mut L::Keys, back: bool, limit: usize) -> Result<usize, Stop> {
        self.lower.beside(keys, back, limit)
    }
}

type Lignin = GroveDb<LigninEngine>;

const TREE: &[&[u8]] = &[b"tree"];

fn options() -> QueryOptions {
    QueryOptions {
        allow_get_raw: true,
        ..QueryOptions::default()
    }
}

/// A grove with the items `a` to `d` in the tree `tree`.
fn a_grove(v: &GroveVersion) -> (tempfile::TempDir, Lignin) {
    let dir = tempfile::tempdir().expect("a directory");
    let db = Lignin::open_with_engine(dir.path()).expect("a database is made");
    let root: &[&[u8]] = &[];
    (db.insert(root, b"tree", Element::empty_tree(), None, None, v)
        .unwrap())
    .expect("a tree");
    for key in [b"a", b"b", b"c", b"d"] {
        let item = Element::new_item(key.to_vec());
        (db.insert(TREE, key, item, None, None, v).unwrap()).expect("an item");
    }
    (dir, db)
}

/// The keys of the rows of `query` at the tree, and its cost, through the
/// upper half on the lower half by key of `transaction`, with `before`
/// called before each read.
fn through_the_reader(
    transaction: &LigninTransaction<'_>,
    query: Query,
    before: &dyn Fn(Option<&[u8]>),
    v: &GroveVersion,
) -> (Vec<Vec<u8>>, OperationCost) {
    let lower = Told {
        lower: Keyed::new(transaction.view()),
        before,
        garbled: None,
    };
    let mut walk = Walk::new(lower, v);
    let asked = Asked {
        options: options(),
        result_type: QueryResultType::QueryKeyElementPairResultType,
    };
    let sized = SizedQuery::new(query, None, None);
    let mut cost = OperationCost::default();
    let rows = match walk.query(TREE, &sized, None, asked, None, &mut cost) {
        Ok((rows, ..)) => rows,
        Err(Halt::Passed(rule)) => panic!("the query is passed on: {}", rule.0),
        Err(Halt::Failed(error)) => panic!("the query failed: {error}"),
    };
    let keys = rows.into_iter().map(|row| match row {
        QueryResultElement::KeyElementPairResultItem((key, _)) => key,
        other => panic!("a row with no key: {other:?}"),
    });
    (keys.collect(), cost)
}

/// The cost of `query` at the tree in `transaction` through Merk's path.
fn through_merk(
    db: &Lignin,
    transaction: &LigninTransaction<'_>,
    query: Query,
    v: &GroveVersion,
) -> OperationCost {
    let path_query = PathQuery::new(vec![b"tree".to_vec()], SizedQuery::new(query, None, None));
    let pairs = QueryResultType::QueryKeyElementPairResultType;
    let got = Element::get_path_query(
        db.engine(),
        &path_query,
        options(),
        pairs,
        Some(transaction),
        v,
    );
    got.value.expect("a query through Merk");
    got.cost
}

/// A range in a write transaction reads each row at the move that comes
/// to it: a row that the transaction removes after the first row was read
/// is not among the rows, and one that it writes then is.
#[test]
fn a_range_shows_what_its_transaction_writes_between_two_of_its_moves() {
    let v = GroveVersion::latest();
    let (_dir, db) = a_grove(v);
    let transaction = db.start_transaction();
    let reads = Cell::new(0);
    let before = |key: Option<&[u8]>| {
        if key.is_some() {
            return;
        }
        reads.set(reads.get() + 1);
        // Before the second read of the range's values: the first row is
        // read, and no other.
        if reads.get() == 2 {
            (db.delete(TREE, b"b", None, Some(&transaction), v).unwrap()).expect("a delete");
            let item = Element::new_item(b"new".to_vec());
            (db.insert(TREE, b"bb", item, None, Some(&transaction), v)
                .unwrap())
            .expect("an insert");
        }
    };
    let mut all = Query::new();
    all.insert_all();
    let (keys, _) = through_the_reader(&transaction, all, &before, v);
    assert!(reads.get() >= 2, "{} reads of values", reads.get());
    let expected: [&[u8]; 4] = [b"a", b"bb", b"c", b"d"];
    assert_eq!(keys, expected);
}

/// A query of two keys in a write transaction opens the Merk again for
/// the second key: where the transaction writes between the two, the
/// second key is charged the open as it is after the write. The cost is
/// that of the first key before the write and of the second after it,
/// each through Merk's path.
#[test]
fn a_key_is_charged_the_open_as_it_is_when_the_key_is_read() {
    let v = GroveVersion::latest();
    let (_dir, db) = a_grove(v);
    let transaction = db.start_transaction();
    let one = |key: &[u8]| Query::new_single_key(key.to_vec());
    let first = through_merk(&db, &transaction, one(b"a"), v);
    let second_before = through_merk(&db, &transaction, one(b"d"), v);

    let (read_the_first, written) = (Cell::new(false), Cell::new(false));
    let before = |key: Option<&[u8]>| match key {
        Some(b"a") => read_the_first.set(true),
        // The open for the second key reads the element that hosts the
        // tree: the root of the tree is made longer before it, whichever
        // of the two keys in the middle it is.
        Some(b"tree") if read_the_first.get() && !written.get() => {
            written.set(true);
            for key in [b"b", b"c"] {
                let longer = Element::new_item(vec![7; 300]);
                (db.insert(TREE, key, longer, None, Some(&transaction), v)
                    .unwrap())
                .expect("an insert");
            }
        }
        _ => {}
    };
    let mut both = Query::new();
    both.insert_key(b"a".to_vec());
    both.insert_key(b"d".to_vec());
    let (keys, cost) = through_the_reader(&transaction, both, &before, v);
    assert!(written.get(), "the Merk was not opened for the second key");
    let expected: [&[u8]; 2] = [b"a", b"d"];
    assert_eq!(keys, expected);

    let second_after = through_merk(&db, &transaction, one(b"d"), v);
    assert_ne!(second_after, second_before, "the write changed no open");
    assert_eq!(cost, first + second_after);
}

/// A row of a range whose record holds no element is Merk's to answer
/// for: the reader passes the read on, and takes no such row. It is so
/// for a row that the first pass of the range reads, which the loop of
/// the range looks at, and for a row of a later pass, which is taken
/// where the pass visits it if it can be. Without the row replaced the
/// same read answers the twelve rows.
#[test]
fn a_range_passes_on_at_a_record_that_holds_no_element_in_any_pass() {
    let v = GroveVersion::latest();
    let dir = tempfile::tempdir().expect("a directory");
    let db = Lignin::open_with_engine(dir.path()).expect("a database is made");
    let root: &[&[u8]] = &[];
    (db.insert(root, b"tree", Element::empty_tree(), None, None, v)
        .unwrap())
    .expect("a tree");
    let keys: Vec<Vec<u8>> = (b'a'..=b'l').map(|byte| vec![byte]).collect();
    for key in &keys {
        let item = Element::new_item(key.clone());
        (db.insert(TREE, key, item, None, None, v).unwrap()).expect("an item");
    }
    let transaction = db.engine().start_read_transaction();
    let Kind::Snapshot(snapshot, _) = &transaction.kind else {
        panic!("a read transaction of the engine is a snapshot");
    };
    let snapshot = snapshot.pages().expect("a snapshot of the pages");
    let read = |garbled: Option<&[u8]>, ascending: bool| {
        let operation = snapshot.snapshot().operation();
        let lower = Told {
            lower: Pages::new(snapshot, &operation).expect("the pages of the snapshot"),
            before: &|_| {},
            garbled,
        };
        assert!(lower.reads_one_state());
        let mut walk = Walk::new(lower, v);
        let asked = Asked {
            options: options(),
            result_type: QueryResultType::QueryKeyElementPairResultType,
        };
        let mut all = Query::new_with_direction(ascending);
        all.insert_all();
        let sized = SizedQuery::new(all, None, None);
        let mut cost = OperationCost::default();
        match walk.query(TREE, &sized, None, asked, None, &mut cost) {
            Ok((rows, ..)) => Ok(rows.len()),
            Err(Halt::Passed(rule)) => Err(rule.0),
            Err(Halt::Failed(error)) => panic!("the query failed: {error}"),
        }
    };
    for ascending in [true, false] {
        assert_eq!(read(None, ascending), Ok(12));
        // The third row of either order is in the first pass, of eight
        // rows, and the tenth in the pass after it.
        for garbled in [b"c", b"j"] {
            assert_eq!(
                read(Some(garbled), ascending),
                Err(FAILED.0),
                "the row {} garbled, ascending {ascending}",
                garbled[0] as char,
            );
        }
    }
}

/// The counts of one reader added to a sum: each number, and each rule
/// with what the sum had of it.
#[test]
fn the_counts_of_a_reader_are_added_to_a_sum_rule_by_rule() {
    let mut sum = ReaderCounts {
        served: 5,
        queries: 2,
        proofs: 1,
        passed: [("one rule", 4)].into(),
    };
    sum.add(&ReaderCounts {
        served: 20,
        queries: 3,
        proofs: 7,
        passed: [("one rule", 1), ("another", 6)].into(),
    });
    let expected = ReaderCounts {
        served: 25,
        queries: 5,
        proofs: 8,
        passed: [("another", 6), ("one rule", 5)].into(),
    };
    assert_eq!(sum, expected);
    assert_eq!(sum.passed_on(), 11);
}
