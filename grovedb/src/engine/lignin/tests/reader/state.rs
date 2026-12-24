//! The reader held to Merk's path on a state that a node wrote.
//!
//! The test here is ignored, and reads the store whose directory the
//! environment names (`LIGNIN_READER_STATE`). It walks the grove of that
//! store from its root. At each Merk it reads every row with the reader
//! off, and then asks, each with the reader off and with it on: the
//! point reads of some of the rows and of keys that the Merk does not
//! hold; path queries over the rows, in both orders, by keys and by
//! ranges, under limits and an offset, and with a subquery where the
//! Merk hosts trees; the proofs of those queries; and, in a tree whose
//! hashes hold an aggregate, the proofs of that aggregate over a range.
//! Every sixteenth Merk is read in a write transaction too, and every
//! sixty-fourth on each grove version. The answers as they print, proofs
//! as they are encoded, and the costs are held equal.
//!
//! It writes nothing to the grove. An open of a store is no read of it,
//! though: the engine recovers and cleans. The directory is a copy.
//!
//! The test says what it compared and what the reader passed on, by
//! rule, as it goes and at its end.
//!
//! A large state is walked by several runs at once, each on a copy of
//! its own: a run can be told after how many Merks of the walk its
//! comparisons begin (`LIGNIN_READER_STATE_FROM`) and after how many
//! Merks it ends (`LIGNIN_READER_STATE_MERKS`). The walk goes through
//! the Merks in one order, so the runs' parts lie end to end. The Merks
//! before a run's part are only listed, which is one read of their rows
//! through Merk's path.

use std::collections::BTreeMap;

use grovedb_merk::proofs::{query::QueryItem, Query};
use grovedb_version::version::{GroveVersion, GROVE_VERSIONS};

use super::{point_reads, seen, Lignin, Path, Seen};
use crate::{query_result_type::QueryResultType, Element, PathQuery, SizedQuery, TransactionArg};

/// The variable that names the directory of the store.
const STATE: &str = "LIGNIN_READER_STATE";
/// The variable that says after how many Merks the walk ends, where it
/// is to end before the last.
const MERKS: &str = "LIGNIN_READER_STATE_MERKS";
/// The variable that says after how many Merks of the walk the
/// comparisons begin, where they are not to begin at the first.
const FROM: &str = "LIGNIN_READER_STATE_FROM";

/// What a walk compared, and the answers that differed.
#[derive(Default)]
pub(super) struct Compared {
    merks: u64,
    rows: u64,
    pub(super) point_reads: u64,
    pub(super) queries: u64,
    pub(super) proofs: u64,
    pub(super) aggregates: u64,
    in_a_transaction: u64,
    /// The comparisons that ended in an error on both paths, by how the
    /// error begins as it prints.
    pub(super) errors: BTreeMap<String, u64>,
    pub(super) differed: Vec<String>,
}

impl Compared {
    /// Holds the two answers of one read equal, and keeps the first that
    /// are not.
    fn same(&mut self, through_merk: &Seen, through_the_reader: &Seen, read: impl Fn() -> String) {
        if let Some(error) = through_merk.0.strip_prefix("Err(") {
            let name = error.split(['(', ' ']).next().unwrap_or_default();
            *self.errors.entry(name.to_owned()).or_default() += 1;
        }
        if through_merk != through_the_reader && self.differed.len() < 40 {
            let cut = |seen: &Seen| -> String {
                let answer: String = seen.0.chars().take(600).collect();
                format!("{answer} at {:?}", seen.1)
            };
            let differed = format!(
                "{}:\n  through Merk:       {}\n  through the reader: {}",
                read(),
                cut(through_merk),
                cut(through_the_reader)
            );
            println!("DIFFERS {differed}");
            self.differed.push(differed);
        }
    }
}

fn shown(path: &Path) -> String {
    let segments: Vec<String> = path.iter().map(hex::encode).collect();
    format!("[{}]", segments.join("/"))
}

/// Makes `read` with the reader off and with it on.
fn both_ways(db: &Lignin, read: impl Fn() -> Seen) -> (Seen, Seen) {
    let engine = db.engine();
    engine.read_with_the_reader(false);
    let through_merk = read();
    engine.read_with_the_reader(true);
    let through_the_reader = read();
    engine.read_with_the_reader(false);
    (through_merk, through_the_reader)
}

/// The path queries that are asked of a Merk at `path` whose keys are
/// `keys`, in their order, and which hosts a tree where `hosts` says so.
fn queries(path: &Path, keys: &[Vec<u8>], hosts: bool) -> Vec<PathQuery> {
    let at = |part: usize| keys.get(keys.len() * part / 4).cloned().unwrap_or_default();
    let sized = |query: Query, limit: Option<u16>, offset: Option<u16>| {
        PathQuery::new(path.clone(), SizedQuery::new(query, limit, offset))
    };
    let mut absent = at(2);
    absent.push(0);
    let mut asked = Vec::new();
    for left_to_right in [true, false] {
        let mut all = Query::new_with_direction(left_to_right);
        all.insert_all();
        asked.push(sized(all.clone(), Some(7), None));
        asked.push(sized(all.clone(), Some(5), Some(2)));
        let mut by_keys = Query::new_with_direction(left_to_right);
        for key in [at(0), at(1), absent.clone(), at(3)] {
            by_keys.insert_key(key);
        }
        asked.push(sized(by_keys, None, None));
        let (low, high) = (at(1), at(3));
        if low < high {
            let mut range = Query::new_with_direction(left_to_right);
            range.insert_range(low.clone()..high.clone());
            asked.push(sized(range, Some(9), None));
            let mut after = Query::new_with_direction(left_to_right);
            after.insert_item(QueryItem::RangeAfterToInclusive(low..=high));
            asked.push(sized(after, None, None));
        }
        if hosts {
            let mut below = Query::new_with_direction(left_to_right);
            below.insert_all();
            let mut with_a_subquery = all;
            with_a_subquery.set_subquery(below);
            asked.push(sized(with_a_subquery, Some(30), None));
        }
    }
    let mut one_absent = Query::new();
    one_absent.insert_key(absent);
    asked.push(sized(one_absent, None, None));
    asked
}

/// The proofs of an aggregate over a range that are asked of a Merk at
/// `path` whose keys are `keys`.
fn aggregates(path: &Path, keys: &[Vec<u8>]) -> Vec<PathQuery> {
    let at = |part: usize| keys.get(keys.len() * part / 4).cloned().unwrap_or_default();
    let ranges = [
        QueryItem::RangeInclusive(at(1)..=at(3)),
        QueryItem::RangeFrom(at(2)..),
        QueryItem::RangeTo(..at(1)),
    ];
    let mut asked = Vec::new();
    for range in ranges {
        let path = || path.clone();
        asked.push(PathQuery::new_aggregate_count_on_range(
            path(),
            range.clone(),
        ));
        asked.push(PathQuery::new_aggregate_sum_on_range(path(), range.clone()));
        asked.push(PathQuery::new_aggregate_count_and_sum_on_range(
            path(),
            range,
        ));
    }
    asked
}

/// Whether the hashes of a tree hold an aggregate.
pub(super) const fn holds_an_aggregate(element: &Element) -> bool {
    matches!(
        element,
        Element::ProvableCountTree(..)
            | Element::ProvableCountSumTree(..)
            | Element::ProvableSumTree(..)
            | Element::ProvableBigSumTree(..)
            | Element::ProvableCountProvableSumTree(..)
            | Element::ProvableCountProvableBigSumTree(..)
    )
}

/// The reads of one Merk, each with the reader off and with it on.
#[allow(clippy::too_many_arguments)]
pub(super) fn one_merk(
    db: &Lignin,
    path: &Path,
    keys: &[Vec<u8>],
    hosts: bool,
    aggregate: bool,
    transaction: TransactionArg<'_, '_, super::super::LigninEngine>,
    v: &GroveVersion,
    compared: &mut Compared,
) {
    let stage = match transaction {
        Some(_) => "in a write transaction",
        None => "with no transaction",
    };
    // Some of the keys, the first and the last among them, and two keys
    // that the Merk does not hold.
    let step = keys.len().div_ceil(12).max(1);
    let mut places: Vec<Vec<u8>> = keys.iter().step_by(step).cloned().collect();
    places.extend(keys.last().cloned());
    let mut absent = keys.first().cloned().unwrap_or_default();
    absent.push(0);
    places.push(absent);
    places.push(vec![0xff; 5]);
    for key in &places {
        let (through_merk, through_the_reader) = {
            let engine = db.engine();
            engine.read_with_the_reader(false);
            let through_merk = point_reads(db, path, key, transaction, v);
            engine.read_with_the_reader(true);
            let through_the_reader = point_reads(db, path, key, transaction, v);
            engine.read_with_the_reader(false);
            (through_merk, through_the_reader)
        };
        for ((name, merk), (_, reader)) in through_merk.iter().zip(&through_the_reader) {
            compared.point_reads += 1;
            compared.same(merk, reader, || {
                format!(
                    "{name} of the key {} at {}, {stage}",
                    hex::encode(key),
                    shown(path)
                )
            });
        }
    }
    for asked in queries(path, keys, hosts) {
        let trio = QueryResultType::QueryPathKeyElementTrioResultType;
        let raw = || seen(db.query_raw(&asked, true, true, true, trio, transaction, v));
        let (through_merk, through_the_reader) = both_ways(db, raw);
        compared.queries += 1;
        compared.same(&through_merk, &through_the_reader, || {
            format!("query_raw, {stage}: {asked}")
        });
        let followed = || seen(db.query(&asked, false, true, false, trio, transaction, v));
        let (through_merk, through_the_reader) = both_ways(db, followed);
        compared.queries += 1;
        compared.same(&through_merk, &through_the_reader, || {
            format!("query, {stage}: {asked}")
        });
        // A proof is made in a snapshot of its own.
        if transaction.is_none() {
            let mut proved = asked.clone();
            proved.query.offset = None;
            let prove = || seen(db.prove_query(&proved, None, v));
            let (through_merk, through_the_reader) = both_ways(db, prove);
            compared.proofs += 1;
            compared.same(&through_merk, &through_the_reader, || {
                format!("the proof of: {proved}")
            });
        }
    }
    if aggregate && transaction.is_none() {
        for asked in aggregates(path, keys) {
            let prove = || seen(db.prove_query(&asked, None, v));
            let (through_merk, through_the_reader) = both_ways(db, prove);
            compared.aggregates += 1;
            compared.same(&through_merk, &through_the_reader, || {
                format!("the proof of: {asked}")
            });
        }
    }
}

/// The reader reads a state that a node wrote as Merk's path reads it:
/// see the head of this file.
#[test]
#[ignore = "reads the store that LIGNIN_READER_STATE names"]
fn the_reader_reads_a_state_that_a_node_wrote_as_merk_does() {
    let dir = std::env::var_os(STATE).unwrap_or_else(|| panic!("{STATE} names no store"));
    let at_most: u64 = match std::env::var(MERKS) {
        Ok(merks) => merks.parse().expect("a number of Merks"),
        Err(_) => u64::MAX,
    };
    let from: u64 = match std::env::var(FROM) {
        Ok(merks) => merks.parse().expect("a number of Merks"),
        Err(_) => 0,
    };
    let db = Lignin::open_with_engine(std::path::Path::new(&dir)).expect("the store opens");
    let latest = GroveVersion::latest();
    let engine = db.engine();
    engine.read_with_the_reader(false);
    let root_hash = db.root_hash(None, latest).unwrap().expect("a root hash");
    println!("the root hash is {}", hex::encode(root_hash));

    let mut compared = Compared::default();
    // The Merks that are still to be read: the path of each, and whether
    // the hashes of its tree hold an aggregate.
    let mut ahead: Vec<(Path, bool)> = vec![(Vec::new(), false)];
    while let Some((path, aggregate)) = ahead.pop() {
        if compared.merks >= at_most {
            break;
        }
        compared.merks += 1;
        let mut all = Query::new();
        all.insert_all();
        let whole = PathQuery::new(path.clone(), SizedQuery::new(all, None, None));
        let pairs = QueryResultType::QueryKeyElementPairResultType;
        let rows = db.query_raw(&whole, true, true, true, pairs, None, latest);
        let rows = match rows.value {
            Ok((rows, _)) => rows.to_key_elements(),
            Err(error) => {
                // A tree that a query does not read is read by its
                // point reads alone.
                *compared
                    .errors
                    .entry(format!("the rows of a Merk: {error}"))
                    .or_default() += 1;
                Vec::new()
            }
        };
        compared.rows += rows.len() as u64;
        let mut hosts = false;
        let mut keys = Vec::with_capacity(rows.len());
        for (key, element) in rows {
            let element = element.into_underlying();
            if element.is_any_tree() {
                hosts = true;
                if !element.uses_non_merk_data_storage() {
                    let mut below = path.clone();
                    below.push(key.clone());
                    ahead.push((below, holds_an_aggregate(&element)));
                }
            }
            keys.push(key);
        }
        if compared.merks <= from {
            // A Merk before this run's part: its trees are found, and
            // another run compares its reads.
            continue;
        }
        one_merk(
            &db,
            &path,
            &keys,
            hosts,
            aggregate,
            None,
            latest,
            &mut compared,
        );
        if compared.merks % 16 == 0 {
            let transaction = db.start_transaction();
            compared.in_a_transaction += 1;
            let own = Some(&transaction);
            one_merk(
                &db,
                &path,
                &keys,
                hosts,
                aggregate,
                own,
                latest,
                &mut compared,
            );
            db.rollback_transaction(&transaction).expect("a rollback");
        }
        if compared.merks % 64 == 0 {
            for v in GROVE_VERSIONS.iter() {
                one_merk(&db, &path, &keys, hosts, aggregate, None, v, &mut compared);
            }
        }
        if compared.merks % 20_000 == 0 {
            let counts = engine.reader_counts();
            println!(
                "after {} Merks and {} rows: {} point reads, {} queries, {} proofs and {} \
                 proofs of an aggregate compared, {} differ; the reader answered {} reads \
                 ({} queries, {} proofs) and passed on {}: {:?}; {} Merks are ahead at {}",
                compared.merks,
                compared.rows,
                compared.point_reads,
                compared.queries,
                compared.proofs,
                compared.aggregates,
                compared.differed.len(),
                counts.served,
                counts.queries,
                counts.proofs,
                counts.passed_on(),
                counts.passed,
                ahead.len(),
                shown(&path),
            );
        }
    }
    let counts = engine.reader_counts();
    println!(
        "the Merks after the first {from} of the walk are compared, to its Merk {}",
        compared.merks
    );
    println!(
        "{} Merks ({} in a write transaction too) with {} rows; {} left unread; compared: {} \
         point reads, {} queries, {} proofs, {} proofs of an aggregate; ended in an error on \
         both paths: {:?}; the reader answered {} reads ({} queries, {} proofs) and passed on \
         {}: {:?}",
        compared.merks,
        compared.in_a_transaction,
        compared.rows,
        ahead.len(),
        compared.point_reads,
        compared.queries,
        compared.proofs,
        compared.aggregates,
        compared.errors,
        counts.served,
        counts.queries,
        counts.proofs,
        counts.passed_on(),
        counts.passed,
    );
    assert!(
        compared.differed.is_empty(),
        "{} answers differ, the first:\n{}",
        compared.differed.len(),
        compared.differed[0]
    );
    assert!(counts.served > 0 && compared.merks > from);
}
