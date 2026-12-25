//! Path queries with no proof through the reader, held to Merk's path.
//!
//! On the groves that the comparison of point reads draws, on every grove
//! version, queries are drawn from a seed: at the path of a tree, through
//! an element or through nothing, with one to three items of every kind
//! over keys the tree holds and keys it does not, in both orders, with
//! and without limits and an offset, with a subquery, a subquery path, a
//! subquery path with no subquery, a conditional subquery, the parent
//! tree among the rows, a limit and an offset of each instance where the
//! grove version serves them, every result type and every setting of the
//! options. Each query is made with the reader off and with it on,
//! through `Element::get_path_query` and through `GroveDb::query_raw`,
//! `query`, `query_item_value`, `query_item_value_or_sum`, `query_sums`
//! and `query_encoded_many`, of which the last five follow the reference
//! of each row, and the answers are compared as they
//! print, with their costs: with no transaction, in a snapshot, in a
//! write transaction with writes of its own and through a write scope of
//! it, after a savepoint and an undo scope and after each is rolled back,
//! in a transaction that a commit of another writer met and beside it,
//! and after the transaction is rolled back.
//!
//! At each tree of a grove one more query is made each way: a descending
//! read of the keys below a key that is past them all. Its cursor is
//! sought past the keys and stepped back, which goes to the last key
//! where the store holds a record after the Merk and nowhere where it
//! holds none, and a grove version's groves have trees of both kinds.
//!
//! The test says what the reader answered and what it passed on by which
//! rule, and how many of the queries had rows.
//!
//! A second test asks queries that end in an error which the reader makes
//! itself, and queries that it passes on by a rule which the drawn ones do
//! not meet, on every grove version.
//!
//! A fourth reads ranges that are longer than the first pass of a range,
//! whose later rows the reader takes where it visits them: to the end of
//! the tree, to a limit, to the end of the range, past an offset, with
//! trees among the rows, in both orders, on every grove version.
//!
//! A third holds the order in which the references of rows are followed:
//! in the order of the rows and no further than the first that fails,
//! with the cost up to there, through each of the five functions, on
//! every grove version.
//!
//! A fifth asks a key, as an item and as the last of a subquery path, at
//! a record that holds no element: the error names the path of the Merk,
//! and the text is that of Merk's path.
//!
//! A sixth follows a row whose reference leads under a tree that keeps
//! flat records: the read of the loop in the view that the engine keeps
//! for it is passed on, and the loop makes it through Merk.

use std::collections::BTreeMap;

use grovedb_merk::proofs::{query::QueryItem, Query};
use grovedb_version::version::{GroveVersion, GROVE_VERSIONS};

use super::{add, key, slices, Grove, Lignin, Path, Random, FLAT_RECORDS};
use crate::{
    element::{query::ElementQueryExtensions, query_options::QueryOptions},
    engine::{lignin::reader::ReaderCounts, Engine},
    query_result_type::QueryResultType,
    reference_path::ReferencePathType,
    Element, PathQuery, SizedQuery, TransactionArg,
};

/// The functions of `GroveDb` that follow the reference of each row of a
/// query, after the ways of a query that follow none.
const FOLLOWING: [&str; 5] = [
    "query",
    "query_item_value",
    "query_item_value_or_sum",
    "query_sums",
    "query_encoded_many",
];

/// One of [`FOLLOWING`], by its place there, as it prints, with its cost.
#[allow(deprecated, clippy::too_many_arguments)]
fn followed(
    db: &Lignin,
    function: usize,
    path_query: &PathQuery,
    allow_cache: bool,
    decrease: bool,
    errors: bool,
    result_type: QueryResultType,
    transaction: TransactionArg<'_, '_, super::super::LigninEngine>,
    v: &GroveVersion,
) -> (String, grovedb_costs::OperationCost) {
    match function {
        0 => {
            let got = db.query(
                path_query,
                allow_cache,
                decrease,
                errors,
                result_type,
                transaction,
                v,
            );
            (format!("{:?}", got.value), got.cost)
        }
        1 => {
            let got =
                db.query_item_value(path_query, allow_cache, decrease, errors, transaction, v);
            (format!("{:?}", got.value), got.cost)
        }
        2 => {
            let got = db.query_item_value_or_sum(
                path_query,
                allow_cache,
                decrease,
                errors,
                transaction,
                v,
            );
            (format!("{:?}", got.value), got.cost)
        }
        3 => {
            let got = db.query_sums(path_query, allow_cache, decrease, errors, transaction, v);
            (format!("{:?}", got.value), got.cost)
        }
        _ => {
            let got =
                db.query_encoded_many(&[path_query], allow_cache, decrease, errors, transaction, v);
            (format!("{:?}", got.value), got.cost)
        }
    }
}

/// A key: one that the tree at `under` holds, where it holds one and the
/// numbers say so, and a drawn one otherwise.
fn a_key(grove: &Grove, random: &mut Random, under: &Path) -> Vec<u8> {
    let held = grove.held.borrow();
    let below: Vec<&Vec<u8>> = (held.written.iter())
        .filter(|(at, _)| at.len() == under.len() + 1 && at[..under.len()] == under[..])
        .filter_map(|(at, _)| at.last())
        .collect();
    match (below.is_empty(), random.below(4)) {
        (false, 0..=2) => (*random.of(&below)).clone(),
        _ => key(random),
    }
}

fn item(grove: &Grove, random: &mut Random, under: &Path) -> QueryItem {
    let (a, b) = (a_key(grove, random, under), a_key(grove, random, under));
    let (low, high) = match a <= b {
        true => (a, b),
        false => (b, a),
    };
    match random.below(11) {
        0 | 1 => QueryItem::Key(low),
        2 => QueryItem::Range(low..high),
        3 => QueryItem::RangeInclusive(low..=high),
        4 => QueryItem::RangeFull(..),
        5 => QueryItem::RangeFrom(low..),
        6 => QueryItem::RangeTo(..high),
        7 => QueryItem::RangeToInclusive(..=high),
        8 => QueryItem::RangeAfter(low..),
        9 => QueryItem::RangeAfterTo(low..high),
        _ => QueryItem::RangeAfterToInclusive(low..=high),
    }
}

/// A query for the tree at `under`, with queries below it down to
/// `depth`.
fn query(
    grove: &Grove,
    random: &mut Random,
    under: &Path,
    depth: usize,
    v: &GroveVersion,
) -> Query {
    let mut query = Query::new();
    for _ in 0..1 + random.below(3) {
        query.insert_item(item(grove, random, under));
    }
    query.left_to_right = !random.one_in(3);
    // The keys of a query below are drawn for a tree that the grove
    // holds, which may be one the query comes to.
    let below = random.of(&grove.held.borrow().trees).0.clone();
    if depth > 0 {
        match random.below(7) {
            0..=2 => query.set_subquery(self::query(grove, random, &below, depth - 1, v)),
            3 => query.set_subquery_key(a_key(grove, random, &below)),
            4 => {
                let mut path = vec![a_key(grove, random, &below)];
                if random.one_in(2) {
                    path.push(key(random));
                }
                query.set_subquery_path(path);
                if random.one_in(2) {
                    query.set_subquery(self::query(grove, random, &below, depth - 1, v));
                }
            }
            _ => {}
        }
        if random.one_in(6) {
            let on = item(grove, random, under);
            let path = random.one_in(2).then(|| vec![a_key(grove, random, &below)]);
            let subquery =
                (random.one_in(2)).then(|| self::query(grove, random, &below, depth - 1, v));
            query.add_conditional_subquery(on, path, subquery);
        }
    }
    query.add_parent_tree_on_subquery = random.one_in(4);
    let serves_limits = v
        .grovedb_versions
        .path_query_methods
        .per_instance_query_limits
        == 1;
    if serves_limits && random.one_in(4) {
        query.limit = Some(1 + random.below(4) as u16);
    }
    // An offset of the query's own, which the reader leaves to Merk's
    // path.
    if serves_limits && random.one_in(14) {
        query.offset = Some(random.below(4) as u16);
    }
    query
}

pub(super) fn path_query(grove: &Grove, random: &mut Random, v: &GroveVersion) -> PathQuery {
    let path = {
        let held = grove.held.borrow();
        match random.below(12) {
            // Through an element that may be no tree, and through nothing.
            0 if !held.written.is_empty() => random.of(&held.written).0.clone(),
            1 => {
                let mut path = random.of(&held.trees).0.clone();
                path.push(key(random));
                path
            }
            _ => random.of(&held.trees).0.clone(),
        }
    };
    let depth = random.below(3);
    let query = query(grove, random, &path, depth, v);
    let limit = match random.one_in(3) {
        true => None,
        false => Some(1 + random.below(20) as u16),
    };
    let offset = match random.one_in(4) {
        true => Some(random.below(6) as u16),
        false => None,
    };
    PathQuery::new(path, SizedQuery::new(query, limit, offset))
}

fn options(random: &mut Random) -> QueryOptions {
    QueryOptions {
        allow_get_raw: random.one_in(2),
        include_parent_tree_on_subquery: random.one_in(2),
        allow_cache: !random.one_in(3),
        decrease_limit_on_range_with_no_sub_elements: random.one_in(2),
        error_if_intermediate_path_tree_not_present: random.one_in(2),
        decrease_instance_limits_on_range_with_no_sub_elements: random.one_in(2),
    }
}

/// What the queries of a run had: how many, how many with rows, and how
/// many ended with each error, by how it begins as it prints.
#[derive(Default)]
struct Had {
    queries: usize,
    with_rows: usize,
    errors: BTreeMap<String, usize>,
    /// The descending reads from past every key of a tree that holds a
    /// key: how many came to rows, and how many to none.
    stepped_to_rows: usize,
    stepped_nowhere: usize,
}

impl Had {
    fn take(&mut self, answer: &str) {
        self.queries += 1;
        if let Some(error) = answer.strip_prefix("Err(") {
            let name = error.split(['(', ' ']).next().unwrap_or_default();
            *self.errors.entry(name.to_owned()).or_default() += 1;
        } else if !answer.starts_with("Ok((QueryResultElements { elements: [] }") {
            self.with_rows += 1;
        }
    }
}

/// Makes one drawn query each way with the reader off and with it on, and
/// holds the answers equal.
fn same(
    db: &Lignin,
    path_query: &PathQuery,
    options: QueryOptions,
    random: &mut Random,
    transaction: TransactionArg<'_, '_, super::super::LigninEngine>,
    v: &GroveVersion,
    stage: &str,
    had: &mut Had,
) {
    let engine = db.engine();
    let result_type = match random.below(3) {
        0 => QueryResultType::QueryElementResultType,
        1 => QueryResultType::QueryKeyElementPairResultType,
        _ => QueryResultType::QueryPathKeyElementTrioResultType,
    };
    let QueryOptions {
        allow_cache,
        decrease_limit_on_range_with_no_sub_elements: decrease,
        error_if_intermediate_path_tree_not_present: errors,
        ..
    } = options;
    let seen = |way: usize| -> (String, grovedb_costs::OperationCost) {
        match way {
            0 => {
                let got = Element::get_path_query(
                    engine,
                    path_query,
                    options,
                    result_type,
                    transaction,
                    v,
                );
                (format!("{:?}", got.value), got.cost)
            }
            1 => {
                let got = db.query_raw(
                    path_query,
                    allow_cache,
                    decrease,
                    errors,
                    result_type,
                    transaction,
                    v,
                );
                (format!("{:?}", got.value), got.cost)
            }
            following => followed(
                db,
                following - 2,
                path_query,
                allow_cache,
                decrease,
                errors,
                result_type,
                transaction,
                v,
            ),
        }
    };
    for (way, name) in ["get_path_query", "query_raw"]
        .into_iter()
        .chain(FOLLOWING)
        .enumerate()
    {
        engine.read_with_the_reader(false);
        let through_merk = seen(way);
        engine.read_with_the_reader(true);
        let through_the_reader = seen(way);
        engine.read_with_the_reader(false);
        assert_eq!(
            through_the_reader, through_merk,
            "{name}, {stage}, with {options:?}:\n{path_query}"
        );
        if way == 0 {
            had.take(&through_merk.0);
        }
    }
}

/// Whether a query through Merk had rows, where it had an answer.
fn had_rows(
    db: &Lignin,
    path_query: &PathQuery,
    options: QueryOptions,
    transaction: TransactionArg<'_, '_, super::super::LigninEngine>,
    v: &GroveVersion,
) -> Option<bool> {
    let pairs = QueryResultType::QueryKeyElementPairResultType;
    let got = Element::get_path_query(db.engine(), path_query, options, pairs, transaction, v);
    let (rows, _) = got.value.ok()?;
    Some(!rows.elements.is_empty())
}

/// At each tree of the grove, a descending read of the keys below a key
/// that is past them all, each way with the reader off and on.
fn stepped_back(
    grove: &Grove,
    random: &mut Random,
    transaction: TransactionArg<'_, '_, super::super::LigninEngine>,
    v: &GroveVersion,
    stage: &str,
    had: &mut Had,
) {
    let db = &grove.db;
    let trees: Vec<Path> = (grove.held.borrow().trees.iter())
        .map(|(path, _)| path.clone())
        .collect();
    for path in trees {
        let asked = |item: QueryItem, ascending: bool| {
            let mut query = Query::new();
            query.insert_item(item);
            query.left_to_right = ascending;
            PathQuery::new(path.clone(), SizedQuery::new(query, None, None))
        };
        let back = asked(QueryItem::RangeTo(..vec![0xff; 9]), false);
        let with = QueryOptions {
            allow_get_raw: true,
            ..options(random)
        };
        same(db, &back, with, random, transaction, v, stage, had);
        let all = asked(QueryItem::RangeFull(..), true);
        let holds_a_key = had_rows(db, &all, with, transaction, v);
        match (holds_a_key, had_rows(db, &back, with, transaction, v)) {
            (Some(true), Some(true)) => had.stepped_to_rows += 1,
            (Some(true), Some(false)) => had.stepped_nowhere += 1,
            _ => {}
        }
    }
}

/// Asks `count` drawn queries of the grove, each way with the reader off
/// and on.
fn ask(
    grove: &Grove,
    random: &mut Random,
    count: usize,
    transaction: TransactionArg<'_, '_, super::super::LigninEngine>,
    v: &GroveVersion,
    stage: &str,
    had: &mut Had,
) {
    for _ in 0..count {
        let asked = path_query(grove, random, v);
        let with = options(random);
        same(&grove.db, &asked, with, random, transaction, v, stage, had);
    }
}

fn one_grove(seed: u64, v: &GroveVersion, had: &mut Had) -> ReaderCounts {
    let grove = Grove::new(seed, v);
    let mut random = Random(seed.wrapping_mul(0x51_7c_c1_b7_27_22_0a_95) | 1);
    let db = &grove.db;
    let before = db.engine().reader_counts();
    ask(&grove, &mut random, 90, None, v, "with no transaction", had);
    stepped_back(&grove, &mut random, None, v, "with no transaction", had);
    let snapshot = db.start_snapshot_read_transaction();
    let in_it = Some(&snapshot);
    ask(&grove, &mut random, 30, in_it, v, "in a snapshot", had);
    drop(snapshot);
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
    ask(
        &grove,
        &mut random,
        50,
        own,
        v,
        "in a write transaction",
        had,
    );
    stepped_back(&grove, &mut random, own, v, "in a write transaction", had);

    // The same transaction through a write scope of it, which is then
    // given up.
    let engine = db.engine();
    let scope = engine.open_write_scope(&transaction).expect("a scope");
    let through = Some(super::super::LigninEngine::scope_transaction(&scope));
    ask(
        &grove,
        &mut random,
        15,
        through,
        v,
        "through a write scope",
        had,
    );
    (engine.rollback_write_scope(scope)).expect("the scope is given up");

    // A savepoint that is rolled back to.
    db.set_savepoint(&transaction).expect("a savepoint");
    for _ in 0..10 {
        grove.write(&mut random, own, 2, v);
    }
    ask(&grove, &mut random, 15, own, v, "after a savepoint", had);
    (db.rollback_to_savepoint(&transaction)).expect("a rollback to the savepoint");
    grove.back_to(1);
    ask(&grove, &mut random, 15, own, v, "back at a savepoint", had);

    // An undo scope, open and rolled back.
    transaction.begin_undo_scope().expect("an undo scope");
    for _ in 0..10 {
        grove.write(&mut random, own, 2, v);
    }
    ask(&grove, &mut random, 15, own, v, "inside an undo scope", had);
    (transaction.rollback_undo_scope()).expect("the scope is rolled back");
    grove.back_to(1);
    ask(&grove, &mut random, 15, own, v, "after an undo scope", had);

    // A commit of another writer meets the transaction, which is only
    // read from then on, as in the comparison of point reads.
    for _ in 0..12 {
        grove.write(&mut random, None, 0, v);
    }
    ask(&grove, &mut random, 30, own, v, "in a met transaction", had);
    stepped_back(&grove, &mut random, own, v, "in a met transaction", had);
    ask(
        &grove,
        &mut random,
        15,
        None,
        v,
        "beside a met transaction",
        had,
    );

    db.rollback_transaction(&transaction).expect("a rollback");
    grove.back_to(0);
    ask(
        &grove,
        &mut random,
        15,
        own,
        v,
        "in a transaction rolled back",
        had,
    );
    drop(transaction);
    ask(
        &grove,
        &mut random,
        20,
        None,
        v,
        "after the transaction",
        had,
    );
    let mut counts = db.engine().reader_counts();
    counts.served -= before.served;
    counts.queries -= before.queries;
    counts
}

#[test]
fn the_reader_answers_a_path_query_as_merk_does_on_every_grove_version() {
    for (number, v) in GROVE_VERSIONS.iter().enumerate() {
        let mut counts = ReaderCounts::default();
        let mut had = Had::default();
        for seed in 1..=4 {
            add(
                &mut counts,
                one_grove(seed * 7919 + number as u64, v, &mut had),
            );
        }
        println!(
            "grove version {}: {} queries, {} with rows, errors {:?}; {} steps back from past \
             the keys came to rows and {} to none; the reader answered {} reads and passed on \
             {}: {:?}",
            number + 1,
            had.queries,
            had.with_rows,
            had.errors,
            had.stepped_to_rows,
            had.stepped_nowhere,
            counts.served,
            counts.passed_on(),
            counts.passed,
        );
        // Most of the reads that were answered are the gets of a
        // reference that `query` and `query_item_value` follow, and the
        // rest are the queries themselves.
        assert!(
            counts.queries > 600,
            "grove version {}: the reader answered {} path queries",
            number + 1,
            counts.queries
        );
        assert!(
            had.stepped_to_rows > 0 && had.stepped_nowhere > 0,
            "grove version {}: {} steps back from past the keys came to rows and {} to none",
            number + 1,
            had.stepped_to_rows,
            had.stepped_nowhere,
        );
        assert!(
            had.with_rows * 5 > had.queries,
            "grove version {}: {} of {} queries had rows",
            number + 1,
            had.with_rows,
            had.queries
        );
        let expected = [FLAT_RECORDS.0, "a query with an offset of its own"];
        assert!(
            counts.passed.keys().all(|rule| expected.contains(rule)),
            "grove version {}: {:?}",
            number + 1,
            counts.passed,
        );
    }
}

/// Queries that the drawn ones do not hold, each way with the reader off
/// and on, on every grove version: a limit of the query's own, of one and
/// of nothing, also in a subquery; an aggregate over a range; a read
/// mode; a range at a path with a segment that is too long; and a
/// subquery path with no segment. The answers and their costs are equal.
/// The reader passed on the aggregate and the read mode by their rules,
/// and nothing else.
#[test]
fn a_query_that_ends_in_an_error_of_the_reader_or_that_it_passes_on_is_as_through_merk() {
    use grovedb_element::indexed::IndexAxis;
    use grovedb_query::ReadMode;

    use crate::AxisQuery;

    let an_aggregate = "an aggregate over a range";
    let a_read_mode = "a query with a read mode";
    let mut passed_by = BTreeMap::new();
    for (number, v) in GROVE_VERSIONS.iter().enumerate() {
        let (_dir, db) = super::a_small_grove(v);
        let at: &[&[u8]] = &[b"tree"];
        (db.insert(at, b"sub", Element::empty_tree(), None, None, v)
            .unwrap())
        .expect("a tree");
        let below: &[&[u8]] = &[b"tree", b"sub"];
        for key in [b"x", b"y"] {
            let item = Element::new_item(key.to_vec());
            (db.insert(below, key, item, None, None, v).unwrap()).expect("an item");
        }
        let all = || {
            let mut all = Query::new();
            all.insert_all();
            all
        };
        let mut queries = Vec::new();
        for limit in [1, 0] {
            let mut limited = all();
            limited.limit = Some(limit);
            queries.push((vec![b"tree".to_vec()], limited.clone()));
            let mut above = all();
            above.set_subquery(limited);
            queries.push((vec![b"tree".to_vec()], above));
        }
        let mut counted = Query::new();
        let whole = QueryItem::RangeFull(..);
        counted.insert_item(QueryItem::AggregateCountOnRange(Box::new(whole)));
        queries.push((vec![b"tree".to_vec()], counted));
        let mut by_an_axis = Query::new();
        let top = AxisQuery::top_k(IndexAxis::Count, 1, 0, false);
        by_an_axis.read_mode = Some(Box::new(ReadMode::Axis(top)));
        queries.push((vec![b"tree".to_vec()], by_an_axis));
        queries.push((vec![b"tree".to_vec(), vec![7; 256]], all()));
        let mut to_nowhere = all();
        to_nowhere.set_subquery_path(Vec::new());
        queries.push((vec![b"tree".to_vec()], to_nowhere));

        let engine = db.engine();
        let before = engine.reader_counts();
        let mut random = Random(0x0e77_0755 + number as u64);
        let mut had = Had::default();
        for (path, query) in queries {
            let path_query = PathQuery::new(path, SizedQuery::new(query, None, None));
            for _ in 0..4 {
                let with = options(&mut random);
                same(
                    &db,
                    &path_query,
                    with,
                    &mut random,
                    None,
                    v,
                    "asked",
                    &mut had,
                );
            }
        }
        let counts = engine.reader_counts();
        println!(
            "grove version {}: {} queries, {} with rows, errors {:?}; the reader answered {} \
             path queries; passed on: {:?}",
            number + 1,
            had.queries,
            had.with_rows,
            had.errors,
            counts.queries - before.queries,
            counts.passed,
        );
        for (rule, passed) in counts.passed {
            *passed_by.entry(rule).or_insert(0) += passed;
        }
    }
    let rules: Vec<&str> = passed_by.keys().copied().collect();
    assert_eq!(rules, [a_read_mode, an_aggregate], "{passed_by:?}");
}

/// The references of the rows of a query are followed in the order of
/// the rows, and no further than the first that fails: the answer is the
/// error of that row, and the cost is that of the query and of the rows
/// followed up to it. It is so through each of the five functions that
/// follow rows, in both orders, with and without the cache, with no
/// transaction and in a write transaction, on every grove version, and
/// the reader answers as Merk's path does.
///
/// The rows of a second tree lead into twenty Merks, more than the reads
/// of one loop keep open, two rows after another into each and then into
/// each again, and one row leads through a reference of the first tree.
///
/// What the reads of one loop kept ends with the loop: the rows of a
/// third tree are followed, the element that one of them leads to is
/// replaced, and they are followed again. The second answer shows the
/// new element, through Merk and through the reader alike.
#[test]
fn the_references_of_rows_are_followed_in_their_order_up_to_the_first_that_fails() {
    let reference = |to: &[&[u8]]| {
        ReferencePathType::AbsolutePathReference(to.iter().map(|s| s.to_vec()).collect())
    };
    for (number, v) in GROVE_VERSIONS.iter().enumerate() {
        let dir = tempfile::tempdir().expect("a directory");
        let db = Lignin::open_with_engine(dir.path()).expect("a database is made");
        let put = |path: &[&[u8]], key: &[u8], element: Element| {
            (db.insert(path, key, element, None, None, v).unwrap()).expect("an element is put");
        };
        put(&[], b"refs", Element::empty_tree());
        put(&[], b"wide", Element::empty_tree());
        put(&[], b"sums", Element::empty_sum_tree());
        put(&[], b"far", Element::empty_tree());
        for (key, sum) in [
            (b"one".as_slice(), 1),
            (b"two", 2),
            (b"gone-b", 3),
            (b"gone-c", 4),
        ] {
            put(&[b"sums"], key, Element::new_sum_item(sum));
        }
        let rows: [(&[u8], &[u8]); 4] = [
            (b"a", b"one"),
            (b"b", b"gone-b"),
            (b"c", b"gone-c"),
            (b"d", b"two"),
        ];
        for (key, to) in rows {
            put(
                &[b"refs"],
                key,
                Element::new_reference(reference(&[b"sums", to])),
            );
        }
        for key in [b"gone-b".as_slice(), b"gone-c"] {
            (db.delete(&[b"sums".as_slice()], key, None, None, v)
                .unwrap())
            .expect("a sum item is deleted");
        }
        let far: Vec<Vec<u8>> = (0..20).map(|n| format!("t{n:02}").into_bytes()).collect();
        for (n, tree) in far.iter().enumerate() {
            put(&[b"far"], tree, Element::empty_sum_tree());
            put(&[b"far", tree], b"x", Element::new_sum_item(n as i64));
        }
        for row in 0..80 {
            let to = reference(&[b"far", &far[(row / 2) % 20], b"x"]);
            put(
                &[b"wide"],
                format!("r{row:02}").as_bytes(),
                Element::new_reference(to),
            );
        }
        put(
            &[b"wide"],
            b"z",
            Element::new_reference(reference(&[b"refs", b"a"])),
        );

        let engine = db.engine();
        engine.read_with_the_reader(false);
        let before = engine.reader_counts();
        let write = db.start_transaction();
        let both_ways = |function: usize, path_query: &PathQuery, allow_cache: bool, own: bool| {
            let transaction = own.then_some(&write);
            let seen = || {
                let elements = QueryResultType::QueryElementResultType;
                followed(
                    &db,
                    function,
                    path_query,
                    allow_cache,
                    true,
                    true,
                    elements,
                    transaction,
                    v,
                )
            };
            engine.read_with_the_reader(false);
            let through_merk = seen();
            engine.read_with_the_reader(true);
            let through_the_reader = seen();
            engine.read_with_the_reader(false);
            assert_eq!(
                through_the_reader, through_merk,
                "grove version {}, {}, cache {allow_cache}, in a write transaction {own}:\n{path_query}",
                number + 1,
                FOLLOWING[function],
            );
            through_merk
        };
        let all = |tree: &[u8], ascending: bool| {
            let mut all = grovedb_merk::proofs::Query::new_with_direction(ascending);
            all.insert_all();
            PathQuery::new(vec![tree.to_vec()], SizedQuery::new(all, None, None))
        };
        for (ascending, followed_rows, fails, never) in [
            (
                true,
                [b"one".as_slice(), b"gone-b"],
                b"gone-b".as_slice(),
                b"gone-c".as_slice(),
            ),
            (
                false,
                [b"two".as_slice(), b"gone-c"],
                b"gone-c".as_slice(),
                b"gone-b".as_slice(),
            ),
        ] {
            let path_query = all(b"refs", ascending);
            for allow_cache in [true, false] {
                // What the rows and the two references cost by themselves,
                // through Merk.
                let elements = QueryResultType::QueryElementResultType;
                let mut expected =
                    (db.query_raw(&path_query, allow_cache, true, true, elements, None, v)).cost;
                for to in followed_rows {
                    let to = vec![b"sums".to_vec(), to.to_vec()];
                    let follow = db.follow_reference_with_max_hop(
                        to.as_slice().into(),
                        None,
                        allow_cache,
                        None,
                        v,
                    );
                    expected += follow.cost;
                }
                for (function, name) in FOLLOWING.into_iter().enumerate() {
                    for own in [false, true] {
                        let (answer, cost) = both_ways(function, &path_query, allow_cache, own);
                        let said = format!(
                            "grove version {}, {name}, ascending {ascending}: {answer}",
                            number + 1,
                        );
                        assert!(
                            answer.starts_with("Err(CorruptedReferencePathKeyNotFound("),
                            "{said}"
                        );
                        assert!(answer.contains(&hex::encode(fails)), "{said}");
                        assert!(!answer.contains(&hex::encode(never)), "{said}");
                        assert_eq!(cost, expected, "{said}");
                    }
                }
            }
        }
        for ascending in [true, false] {
            let path_query = all(b"wide", ascending);
            for allow_cache in [true, false] {
                for (function, name) in FOLLOWING.into_iter().enumerate() {
                    for own in [false, true] {
                        let (answer, _) = both_ways(function, &path_query, allow_cache, own);
                        assert!(
                            answer.starts_with("Ok("),
                            "grove version {}, {name}: {answer}",
                            number + 1,
                        );
                    }
                }
            }
        }
        let counts = engine.reader_counts();
        println!(
            "grove version {}: the reader answered {} reads, {} of them path queries, and \
             passed on {:?}",
            number + 1,
            counts.served - before.served,
            counts.queries - before.queries,
            counts.passed,
        );
        // The loops with no transaction: two orders and two settings of
        // the cache for each function, the two rows followed of the
        // first tree and the eighty-one of the second with its chain of
        // two. Those in the write transaction follow as many, one read
        // at a time.
        let followed_reads = FOLLOWING.len() as u64 * 2 * 2 * (2 + 82);
        assert_eq!(
            counts.served - before.served - (counts.queries - before.queries),
            2 * followed_reads,
            "grove version {}: {counts:?}",
            number + 1,
        );
        assert_eq!(
            counts.passed_on(),
            before.passed_on(),
            "grove version {}",
            number + 1
        );

        put(&[], b"again", Element::empty_tree());
        for (key, to) in [(b"f1", b"one"), (b"f2", b"two")] {
            put(
                &[b"again"],
                key,
                Element::new_reference(reference(&[b"sums", to])),
            );
        }
        let path_query = all(b"again", true);
        let followed_all = || -> Vec<String> {
            (0..FOLLOWING.len())
                .map(|function| both_ways(function, &path_query, true, false).0)
                .collect()
        };
        let first = followed_all();
        put(&[b"sums"], b"one", Element::new_sum_item(100));
        let second = followed_all();
        for (name, (first, second)) in FOLLOWING.into_iter().zip(first.iter().zip(&second)) {
            assert!(
                first.starts_with("Ok("),
                "grove version {}, {name}: {first}",
                number + 1
            );
            assert_ne!(
                first,
                second,
                "grove version {}, {name}: the element that was replaced between two loops",
                number + 1,
            );
        }
    }
}

/// A range that is longer than its first pass is read with the reader off
/// and on, on every grove version, and the answers and costs are equal.
/// The first pass of a range reads eight rows, and the reader takes the
/// rows of a later pass where it visits them. The ranges here end in such
/// a pass in every way one can: at the end of the tree, at a limit, at
/// the end of the range, and at a tree among the rows, which the reader
/// does not take. Each is read in both orders, and the count of its rows
/// is held to what the tree holds.
#[test]
fn a_range_longer_than_its_first_pass_is_read_as_through_merk() {
    for (number, v) in GROVE_VERSIONS.iter().enumerate() {
        let dir = tempfile::tempdir().expect("a directory");
        let db = Lignin::open_with_engine(dir.path()).expect("a database is made");
        let put = |path: &[&[u8]], key: &[u8], element: Element| {
            (db.insert(path, key, element, None, None, v).unwrap()).expect("an element is put");
        };
        put(&[], b"long", Element::empty_tree());
        put(&[], b"mixed", Element::empty_tree());
        let key = |n: usize| format!("k{n:02}").into_bytes();
        for n in 0..40 {
            put(&[b"long"], &key(n), Element::new_item(key(n)));
        }
        // Twenty rows, of which the eleventh and the sixteenth are trees
        // with one item each.
        for n in 0..20 {
            let name = format!("m{n:02}").into_bytes();
            match n {
                10 | 15 => {
                    put(&[b"mixed"], &name, Element::empty_tree());
                    put(
                        &[b"mixed", &name],
                        b"in",
                        Element::new_item(b"below".to_vec()),
                    );
                }
                _ => put(&[b"mixed"], &name, Element::new_item(name.clone())),
            }
        }

        let engine = db.engine();
        engine.read_with_the_reader(false);
        let before = engine.reader_counts();
        let mut asked = 0;
        let mut rows_of = |tree: &[u8],
                           item: QueryItem,
                           below: bool,
                           limit: Option<u16>,
                           offset: Option<u16>,
                           expected: usize| {
            for ascending in [true, false] {
                let mut query = Query::new_with_direction(ascending);
                query.insert_item(item.clone());
                if below {
                    let mut all = Query::new();
                    all.insert_all();
                    query.set_subquery(all);
                }
                let path_query =
                    PathQuery::new(vec![tree.to_vec()], SizedQuery::new(query, limit, offset));
                let seen = || {
                    let pairs = QueryResultType::QueryKeyElementPairResultType;
                    let got = db.query_raw(&path_query, true, true, true, pairs, None, v);
                    let rows = got.value.as_ref().map(|(rows, _)| rows.len()).ok();
                    (format!("{:?}", got.value), got.cost, rows)
                };
                engine.read_with_the_reader(false);
                let through_merk = seen();
                engine.read_with_the_reader(true);
                let through_the_reader = seen();
                engine.read_with_the_reader(false);
                assert_eq!(
                    through_the_reader,
                    through_merk,
                    "grove version {}, ascending {ascending}:\n{path_query}",
                    number + 1,
                );
                assert_eq!(
                    through_merk.2,
                    Some(expected),
                    "grove version {}, ascending {ascending}:\n{path_query}",
                    number + 1,
                );
                asked += 1;
            }
        };
        let all = || QueryItem::RangeFull(..);
        // To the end of the tree, which a pass after the first reaches.
        rows_of(b"long", all(), false, None, None, 40);
        // To a limit: inside the first pass, at its end, one row past
        // it, inside a later pass, and at the end of the tree.
        for (limit, expected) in [
            (3, 3),
            (8, 8),
            (9, 9),
            (20, 20),
            (39, 39),
            (40, 40),
            (41, 40),
        ] {
            rows_of(b"long", all(), false, Some(limit), None, expected);
        }
        // Past an offset, which a row uses up as it is pushed.
        rows_of(b"long", all(), false, Some(10), Some(5), 10);
        rows_of(b"long", all(), false, Some(10), Some(35), 5);
        rows_of(b"long", all(), false, None, Some(40), 0);
        // To the end of the range, which is inside the tree.
        rows_of(
            b"long",
            QueryItem::RangeInclusive(key(5)..=key(30)),
            false,
            None,
            None,
            26,
        );
        rows_of(
            b"long",
            QueryItem::Range(key(5)..key(30)),
            false,
            None,
            None,
            25,
        );
        rows_of(
            b"long",
            QueryItem::RangeFrom(key(35)..),
            false,
            None,
            None,
            5,
        );
        rows_of(
            b"long",
            QueryItem::RangeAfter(key(10)..),
            false,
            None,
            None,
            29,
        );
        rows_of(
            b"long",
            QueryItem::RangeTo(..key(10)),
            false,
            None,
            None,
            10,
        );
        rows_of(
            b"long",
            QueryItem::RangeToInclusive(..=key(38)),
            false,
            None,
            None,
            39,
        );
        rows_of(
            b"long",
            QueryItem::RangeInclusive(key(12)..=key(30)),
            false,
            Some(15),
            None,
            15,
        );
        // Trees among the rows: as rows of their own, and with the rows
        // below them.
        rows_of(b"mixed", all(), false, None, None, 20);
        rows_of(b"mixed", all(), true, None, None, 20);
        rows_of(b"mixed", all(), true, Some(12), None, 12);
        rows_of(b"mixed", all(), false, Some(17), Some(2), 17);

        let counts = engine.reader_counts();
        assert_eq!(
            counts.queries - before.queries,
            asked,
            "grove version {}: the reader answered {} of {asked} queries; passed on {:?}",
            number + 1,
            counts.queries - before.queries,
            counts.passed,
        );
    }
}

/// A key, as an item of a query and as the last of a subquery path, at a
/// record that holds no element: an item cut short, which no write of
/// `GroveDb` leaves. The read ends in the error of the element, and the
/// error names the path of the Merk. The reader makes that text only
/// where a read fails, so it is held here: each way of a query answers as
/// with the reader off, with the text and the cost, with no transaction
/// and in a write transaction, on every grove version. The reader passes
/// none of them on, and the text holds the path as Merk's path prints it.
#[test]
fn a_key_at_a_record_that_holds_no_element_ends_in_the_error_of_merks_path_with_its_path() {
    use grovedb_merk::{Op, TreeFeatureType};

    // A segment that prints as hexadecimal digits, after one that prints
    // as it is.
    const SUB: &[u8] = &[0x00, 0xff];
    const NAMED: &str = "path is tree/0x00ff";
    for (number, v) in GROVE_VERSIONS.iter().enumerate() {
        let (_dir, db) = super::a_small_grove(v);
        let at: &[&[u8]] = &[b"tree"];
        let below: &[&[u8]] = &[b"tree", SUB];
        (db.insert(at, SUB, Element::empty_tree(), None, None, v)
            .unwrap())
        .expect("a tree");
        let item = Element::new_item(b"an item".to_vec());
        (db.insert(below, b"key", item.clone(), None, None, v)
            .unwrap())
        .expect("an item");
        {
            let mut cut_short = item.serialize(v).expect("the bytes of an item");
            cut_short.truncate(cut_short.len() / 2);
            let transaction = db.start_transaction();
            let batch = <super::super::LigninEngine as Engine>::Batch::default();
            {
                let mut merk = db
                    .open_transactional_merk_at_path(below.into(), &transaction, Some(&batch), v)
                    .unwrap()
                    .expect("the Merk of the tree");
                let put = Op::Put(cut_short, TreeFeatureType::BasicMerkNode);
                (merk.apply::<_, Vec<u8>>(&[(b"key".to_vec(), put)], &[], None, v))
                    .unwrap()
                    .expect("a change of the Merk");
            }
            (db.db.apply_batch(batch, &transaction).unwrap()).expect("the batch is applied");
            (db.commit_transaction(transaction).unwrap()).expect("a commit");
        }
        // A close of LigninDB in a debug build checks the hashes of every
        // Merk in use, and would find the record.
        db.engine().database().unchecked_at_close();
        let mut an_item = Query::new();
        an_item.insert_key(b"key".to_vec());
        let an_item = PathQuery::new(
            vec![b"tree".to_vec(), SUB.to_vec()],
            SizedQuery::new(an_item, None, None),
        );
        let mut the_last_of_a_path = Query::new();
        the_last_of_a_path.insert_key(SUB.to_vec());
        the_last_of_a_path.set_subquery_path(vec![b"key".to_vec()]);
        let the_last_of_a_path = PathQuery::new(
            vec![b"tree".to_vec()],
            SizedQuery::new(the_last_of_a_path, None, None),
        );

        let engine = db.engine();
        let mut random = Random(0x0e77_5407 + number as u64);
        let mut had = Had::default();
        for (asked, path_query) in [("an item", &an_item), ("a path", &the_last_of_a_path)] {
            for in_a_writer in [false, true] {
                let writer = in_a_writer.then(|| db.start_transaction());
                let transaction = writer.as_ref();
                let stage = format!(
                    "{asked}, in a write transaction: {in_a_writer}, grove version {}",
                    number + 1
                );
                let before = engine.reader_counts();
                for _ in 0..4 {
                    let with = options(&mut random);
                    same(
                        &db,
                        path_query,
                        with,
                        &mut random,
                        transaction,
                        v,
                        &stage,
                        &mut had,
                    );
                }
                let after = engine.reader_counts();
                assert_eq!(after.passed_on(), before.passed_on(), "{stage}: {after:?}");
                // Seven ways, four times.
                assert!(
                    after.queries - before.queries >= 28,
                    "{stage}: {after:?} after {before:?}"
                );
                let elements = QueryResultType::QueryElementResultType;
                let seen = |on: bool| {
                    engine.read_with_the_reader(on);
                    let got = db.query_raw(path_query, true, true, true, elements, transaction, v);
                    engine.read_with_the_reader(false);
                    (format!("{:?}", got.value), got.cost)
                };
                let through_merk = seen(false);
                let through_the_reader = seen(true);
                assert_eq!(through_the_reader, through_merk, "{stage}");
                let text = &through_the_reader.0;
                assert!(
                    text.starts_with("Err(") && text.contains(NAMED),
                    "{stage}: {text}"
                );
                println!("{stage}: {text}");
            }
        }
        let errors: usize = had.errors.values().sum();
        assert_eq!(errors, had.queries, "{:?}", had.errors);
    }
}

/// A row whose reference leads under a tree that keeps flat records,
/// where a tree with an item stood when the reference was put. A
/// function that follows rows reads in the view which the engine keeps
/// for its loop, and the reader passes that read on by its rule: the
/// loop then makes the read on its own way through Merk. Each of the five
/// functions answers as with the reader off, with the cost, with and
/// without the cache, on every grove version. The reader answered the
/// query of each and passed on one read, by that rule. Asked of the view
/// that the engine keeps for a snapshot, the read is passed on as well.
#[test]
fn a_row_whose_reference_leads_under_a_tree_of_flat_records_is_followed_as_through_merk() {
    let flat = FLAT_RECORDS.0;
    for (number, v) in GROVE_VERSIONS.iter().enumerate() {
        let (_dir, db) = super::a_small_grove(v);
        let put = |path: &[&[u8]], key: &[u8], element: Element| {
            (db.insert(path, key, element, None, None, v).unwrap()).expect("an element is put");
        };
        let root: &[&[u8]] = &[];
        put(root, b"spot", Element::empty_tree());
        put(&[b"spot"], b"key", Element::new_item(b"an item".to_vec()));
        let to = vec![b"spot".to_vec(), b"key".to_vec()];
        let to = ReferencePathType::AbsolutePathReference(to);
        put(&[b"tree"], b"row", Element::new_reference(to));
        (db.delete(&[b"spot".as_slice()], b"key", None, None, v)
            .unwrap())
        .expect("the item is deleted");
        (db.delete(root, b"spot", None, None, v).unwrap()).expect("the tree is deleted");
        put(root, b"spot", Element::empty_mmr_tree());

        let mut row = Query::new();
        row.insert_key(b"row".to_vec());
        let path_query = PathQuery::new(vec![b"tree".to_vec()], SizedQuery::new(row, None, None));
        let engine = db.engine();
        let passed = |counts: &ReaderCounts| counts.passed.get(flat).copied().unwrap_or(0);
        {
            engine.read_with_the_reader(true);
            let snapshot = engine.start_snapshot_read_transaction();
            let view = engine.kept_view(&snapshot).expect("a view is kept");
            let mut reads = view.reads(v);
            let before = engine.reader_counts();
            let read = reads.read_element(&[b"spot".to_vec()], b"key", true);
            let after = engine.reader_counts();
            engine.read_with_the_reader(false);
            assert!(read.is_none(), "grove version {}", number + 1);
            assert_eq!(passed(&after) - passed(&before), 1, "{after:?}");
            assert_eq!(after.served, before.served, "{after:?}");
        }
        for (function, name) in FOLLOWING.into_iter().enumerate() {
            for allow_cache in [true, false] {
                let elements = QueryResultType::QueryElementResultType;
                let seen = |on: bool| {
                    engine.read_with_the_reader(on);
                    let seen = followed(
                        &db,
                        function,
                        &path_query,
                        allow_cache,
                        true,
                        true,
                        elements,
                        None,
                        v,
                    );
                    engine.read_with_the_reader(false);
                    seen
                };
                let stage = format!(
                    "{name}, with the cache: {allow_cache}, grove version {}",
                    number + 1
                );
                let through_merk = seen(false);
                let before = engine.reader_counts();
                let through_the_reader = seen(true);
                let after = engine.reader_counts();
                assert_eq!(through_the_reader, through_merk, "{stage}");
                assert!(
                    through_merk.0.starts_with("Err("),
                    "{stage}: {}",
                    through_merk.0
                );
                assert_eq!(
                    after.queries - before.queries,
                    1,
                    "{stage}: {after:?} after {before:?}"
                );
                assert_eq!(
                    passed(&after) - passed(&before),
                    1,
                    "{stage}: {after:?} after {before:?}"
                );
                assert_eq!(
                    after.passed_on() - before.passed_on(),
                    1,
                    "{stage}: {after:?} after {before:?}"
                );
                if allow_cache {
                    println!("{stage}: {}", through_merk.0);
                }
            }
        }
    }
}
