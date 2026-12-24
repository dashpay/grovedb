//! The reader held to Merk's path on a grove that a restore is writing.
//!
//! A session of state sync that may commit before its end writes the
//! grove of the sync tests into a new database on LigninDB, chunk by
//! chunk. After some of the chunks the test reads the target at the
//! path of every Merk the source holds, with the keys the source holds
//! there, whether or not the restore has come to them. It makes each
//! read with the reader off and with it on: in the transaction the
//! session writes into, which shows what the session wrote and has not
//! committed, and, after a commit of the session, with no transaction,
//! which shows what the commits hold. From the session's first commit
//! until its last the database holds the mark of a restore that did not
//! finish (`GroveDb::has_incomplete_restore`). The reads of one Merk
//! are those that the test of a node's state makes ([`super::state`]).
//! The answers as they print, the proofs as they are encoded and the
//! costs are held equal.
//!
//! The session is given every chunk with the reader on, and the grove it
//! leaves is the source's, record by record.
//!
//! A second test reads a database whose session ended before its end and
//! left the mark: it was dropped, it was refused a chunk, or its commit
//! at the end was refused. The database is read with no transaction as
//! the session left it, and again after it was closed and opened.

use grovedb_merk::proofs::Query;
use grovedb_version::version::{GroveVersion, GROVE_VERSIONS};

use super::{
    super::{
        sync::{begin, left_marked, open, records, Made, Requests, Side, PARTS},
        LigninEngine,
    },
    add, slices,
    state::{holds_an_aggregate, one_merk, Compared},
    Lignin, Path, ReaderCounts,
};
use crate::{query_result_type::QueryResultType, PathQuery, TransactionArg};

/// What the source holds at the path of one Merk: its keys, whether it
/// hosts a tree, and whether the hashes of its tree hold an aggregate.
struct Place {
    path: Path,
    keys: Vec<Vec<u8>>,
    hosts: bool,
    aggregate: bool,
}

fn places(source: &Made<LigninEngine>, v: &GroveVersion) -> Vec<Place> {
    let shape = &source.shape;
    let merks = shape.merks.iter().map(|(at, _)| at);
    let indexed = shape.indexed.iter().map(|(at, _)| at);
    let place = |at: &Path| {
        let mut all = Query::new();
        all.insert_all();
        let whole = PathQuery::new_unsized(at.clone(), all);
        let pairs = QueryResultType::QueryKeyElementPairResultType;
        let rows = source
            .db
            .query_raw(&whole, true, true, true, pairs, None, v);
        let rows = rows.value.map(|(rows, _)| rows.to_key_elements());
        let mut hosts = false;
        let mut keys = Vec::new();
        for (key, element) in rows.unwrap_or_default() {
            hosts |= element.into_underlying().is_any_tree();
            keys.push(key);
        }
        let aggregate = at.split_last().is_some_and(|(key, above)| {
            let above = above.to_vec();
            let host = source
                .db
                .get_raw(slices(&above).as_slice().into(), key, None, v);
            host.value.is_ok_and(|host| holds_an_aggregate(&host))
        });
        Place {
            path: at.clone(),
            keys,
            hosts,
            aggregate,
        }
    };
    merks.chain(indexed).map(place).collect()
}

/// The reads of one stage, and what the reader counted for them.
#[derive(Default)]
struct Stage {
    compared: Compared,
    counts: ReaderCounts,
    /// How many times the whole grove was read.
    sittings: usize,
}

impl Stage {
    /// Reads the whole grove of `places` in `target`, each read with the
    /// reader off and with it on.
    fn read(
        &mut self,
        target: &Lignin,
        places: &[Place],
        transaction: TransactionArg<'_, '_, LigninEngine>,
        v: &GroveVersion,
    ) {
        let engine = target.engine();
        let before = engine.reader_counts();
        for place in places {
            one_merk(
                target,
                &place.path,
                &place.keys,
                place.hosts,
                place.aggregate,
                transaction,
                v,
                &mut self.compared,
            );
        }
        let mut after = engine.reader_counts();
        after.served -= before.served;
        after.queries -= before.queries;
        after.proofs -= before.proofs;
        for (rule, passed) in &before.passed {
            *after.passed.get_mut(rule).expect("a count goes up") -= passed;
        }
        after.passed.retain(|_, passed| *passed > 0);
        add(&mut self.counts, after);
        self.sittings += 1;
    }

    fn said(&self, name: &str) -> String {
        let (compared, counts) = (&self.compared, &self.counts);
        format!(
            "{name}, {} times: {} point reads, {} queries, {} proofs and {} proofs of an \
             aggregate compared, {} differ; an error on both paths: {:?}; the reader answered \
             {} reads ({} queries, {} proofs) and passed on {}: {:?}",
            self.sittings,
            compared.point_reads,
            compared.queries,
            compared.proofs,
            compared.aggregates,
            compared.differed.len(),
            compared.errors,
            counts.served,
            counts.queries,
            counts.proofs,
            counts.passed_on(),
            counts.passed,
        )
    }
}

/// The grove is read after the chunks and the commits whose number is a
/// power of two.
const fn is_read(number: usize) -> bool {
    number.is_power_of_two()
}

/// The reader reads a grove that a restore is writing as Merk's path
/// reads it, in the session's transaction and with no transaction, on
/// every grove version: see the head of this file.
#[test]
fn the_reader_reads_a_grove_that_a_restore_is_writing_as_merk_does() {
    for (number, v) in GROVE_VERSIONS.iter().enumerate() {
        let source = Made::<LigninEngine>::new(v);
        let places = places(&source, v);
        let dir = tempfile::tempdir().expect("a directory");
        let target = open::<LigninEngine>(dir.path());
        let engine = target.engine();
        // In the session's transaction, with no transaction while the
        // database holds the mark, and with no transaction at the end.
        let mut inside = Stage::default();
        let mut marked = Stage::default();
        let mut ended = Stage::default();
        {
            let mut session = begin(&target, source.root, PARTS, v).expect("a session starts");
            let mut requests = Requests::new(&source.db, source.root, v);
            let (mut chunks, mut commits) = (0, 0);
            while let Some((request, payload)) = requests.fetch() {
                engine.read_with_the_reader(true);
                let applied = requests.apply(&mut session, &request, &payload);
                applied.expect("the chunk is taken");
                chunks += 1;
                if is_read(chunks) {
                    let own = Some(session.transaction_for_test());
                    inside.read(&target, &places, own, v);
                }
                if session.intermediate_commits() > commits {
                    commits = session.intermediate_commits();
                    if is_read(commits) && !session.is_sync_completed() {
                        assert!(target.has_incomplete_restore().expect("a read of the mark"));
                        marked.read(&target, &places, None, v);
                    }
                }
            }
            assert!(session.is_sync_completed());
            inside.read(&target, &places, Some(session.transaction_for_test()), v);
            engine.read_with_the_reader(true);
            let committed = target.commit_session(session, v);
            committed.expect("the session commits");
        }
        assert!(!target.has_incomplete_restore().expect("a read of the mark"));
        ended.read(&target, &places, None, v);
        let root = target.root_hash(None, v).unwrap().expect("a root hash");
        assert_eq!(root, source.root);
        assert_eq!(
            records(&target, &source.shape),
            records(&source.db, &source.shape)
        );

        println!("grove version {}, {} Merks:", number + 1, places.len());
        let stages = [
            (&inside, "in the session's transaction"),
            (&marked, "with no transaction, in the middle of the restore"),
            (&ended, "with no transaction, after the restore"),
        ];
        for (stage, name) in stages {
            println!("  {}", stage.said(name));
            let differed = &stage.compared.differed;
            assert!(
                differed.is_empty(),
                "{name}: {} answers differ, the first:\n{}",
                differed.len(),
                differed[0]
            );
            assert!(stage.counts.served > 0, "{name}");
        }
        assert!(
            inside.sittings > 3 && marked.sittings > 1,
            "{}",
            marked.sittings
        );

        target.flush().expect("a flush");
        drop(target);
        LigninEngine::check(dir.path(), v);
    }
}

/// The reader reads a database whose restore ended early as Merk's path
/// reads it: however the session ended, the database holds the mark of
/// a restore that did not finish, and every read of it with no
/// transaction is the same with the reader off and with it on, as the
/// session left it and after it was closed and opened.
#[test]
fn the_reader_reads_a_grove_whose_restore_ended_early_as_merk_does() {
    let v = GroveVersion::latest();
    let source = Made::<LigninEngine>::new(v);
    let places = places(&source, v);
    for ending in ["dropped", "refused a chunk", "refused at its end"] {
        let (dir, target) = left_marked(&source, ending, v);
        let mut left = Stage::default();
        left.read(&target, &places, None, v);
        target.flush().expect("a flush");
        drop(target);
        let again = open::<LigninEngine>(dir.path());
        assert!(again.has_incomplete_restore().expect("a read of the mark"));
        let mut opened_again = Stage::default();
        opened_again.read(&again, &places, None, v);
        drop(again);
        LigninEngine::check_incomplete(dir.path(), v);

        println!("a session that was {ending}:");
        for (stage, name) in [(&left, "as it was left"), (&opened_again, "opened again")] {
            println!("  {}", stage.said(name));
            let differed = &stage.compared.differed;
            assert!(
                differed.is_empty(),
                "{ending}, {name}: {} answers differ, the first:\n{}",
                differed.len(),
                differed[0]
            );
            assert!(stage.counts.served > 0, "{ending}, {name}");
        }
        assert_eq!(
            left.compared.errors, opened_again.compared.errors,
            "{ending}: the reads end otherwise after the database is opened again"
        );
    }
}
