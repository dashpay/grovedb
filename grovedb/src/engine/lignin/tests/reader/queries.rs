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
//! `query` and `query_item_value`, and the answers are compared as they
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

use std::collections::BTreeMap;

use grovedb_merk::proofs::{query::QueryItem, Query};
use grovedb_version::version::{GroveVersion, GROVE_VERSIONS};

use super::{add, key, slices, Grove, Lignin, Path, Random, FLAT_RECORDS};
use crate::{
    element::{query::ElementQueryExtensions, query_options::QueryOptions},
    engine::{lignin::reader::ReaderCounts, Engine},
    query_result_type::QueryResultType,
    Element, PathQuery, SizedQuery, TransactionArg,
};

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
            2 => {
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
            _ => {
                let got =
                    db.query_item_value(path_query, allow_cache, decrease, errors, transaction, v);
                (format!("{:?}", got.value), got.cost)
            }
        }
    };
    for (way, name) in ["get_path_query", "query_raw", "query", "query_item_value"]
        .into_iter()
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
