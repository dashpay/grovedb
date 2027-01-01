//! The scene of trees that keep flat records and have keyed children
//! (`lignin_testkit::diff::flat_scene`), each round of it alone on RocksDB
//! and on LigninDB:
//!
//! - **Every act meets every state of the children and every standing of
//!   the set-up** on every grove version that has the act, counted where
//!   RocksDB took the act, with no divergence.
//! - **The open differences that a round comes to**, each by its family:
//!   a move of such a tree with a keyed child, a dump of one, a dump of
//!   one that is loaded, an append into a tree made again over kept
//!   records, a clear above a child tree that holds an item, and a
//!   second child beside such a child tree. Each is held on LigninDB as
//!   it writes today and on the writer that keeps nothing.

// The fuzzer compares two engines through the `Engine` seam, which the
// engine the golden corpus is pinned to does not have (`build.rs`).
#![cfg(grovedb_engine_seam)]

use grovedb::GroveDb;
use grovedb_version::version::{GroveVersion, GROVE_VERSIONS};

use lignin_testkit::{
    diff::{
        engines::{keeping_nothing, keeping_nothing_handing_over},
        flat_scene::{
            appends_over_kept_records, ends_cases, made_again_and_read, refused_for_its_element,
            refused_the_dump, round_of, round_over_a_cleared_tree, round_with_a_child_beside,
            round_with_an_item_over_the_child_tree, Act, Children, Counts, Standing,
        },
        run, Candidate, Case, Divergence, Family, Reference, Run, Side, Stored,
    },
    golden::run::{Runner, STACK_BYTES},
    workload::{BatchOp, Features, Op, Path, Read, StreamEngine, TransactionOp, Write},
};

/// The seed of every round.
const SEED: u64 = 7;

/// Runs `case` on RocksDB and on LigninDB, with what they store compared
/// after every write.
fn ran(case: &Case) -> Run {
    ran_on(case, &Side::<Candidate>::of("LigninDB"))
}

/// Runs `case` on RocksDB and on `candidate`, with what they store
/// compared after every write.
fn ran_on(case: &Case, candidate: &Side<Candidate>) -> Run {
    let scratch = tempfile::tempdir().expect("a directory");
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(STACK_BYTES)
            .spawn_scoped(scope, || {
                run(
                    case,
                    &Side::<Reference>::of("RocksDB"),
                    candidate,
                    scratch.path(),
                    Stored::Every(1),
                    &|| false,
                )
            })
            .expect("a thread")
            .join()
            .expect("the case runs")
    })
    .expect("the run")
}

/// `case` on RocksDB and on `candidate`: a run that does not diverge and
/// is not cut short.
fn sound(case: &Case, candidate: &Side<Candidate>, what: &str) -> Run {
    let run = ran_on(case, candidate);
    if let Some(divergence) = &run.divergence {
        let report = divergence.report(case, "RocksDB", candidate.name());
        panic!("{what}:\n{}", report.join("\n"));
    }
    assert_eq!(run.cut_short, None, "{what}");
    run
}

/// The round of `cell` alone for `seed`, on a tree with `records` of its
/// own or with none, on RocksDB and on `candidate`: it does not diverge.
/// None on a grove version that has no such act.
fn round(
    grove_version: &'static GroveVersion,
    seed: u64,
    cell: (Act, Children, Standing),
    records: bool,
    candidate: &Side<Candidate>,
) -> Option<Run> {
    let features = Features::for_grove_version(grove_version);
    let ops = round_of(seed, &features, cell, records)?;
    let what = format!(
        "{cell:?}, records {records}, seed {seed}, on {} with {}",
        grove_version.protocol_version,
        candidate.name()
    );
    Some(sound(&Case::of(seed, grove_version, ops), candidate, &what))
}

/// Whether a batch's operation below a tree that keeps flat records is
/// taken on `grove_version`: a child is deleted again, and a child tree
/// gets its item, by a batch alone.
fn takes_a_batch_below(grove_version: &GroveVersion) -> bool {
    let batches = &grove_version.grovedb_versions.apply_batch;
    batches.non_merk_parent_keyed_ops_rejection < 1
}

/// Whether one of `lines` holds `words`.
fn says(lines: &[String], words: &str) -> bool {
    lines.iter().any(|line| line.contains(words))
}

/// One round alone for every act with every state of the children, the
/// standing of the set-up going round with them, on a tree with records
/// of its own: a case each.
///
/// No case diverges, and each counts its act with the children and the
/// standing that it was asked for. A grove version that has no move by a
/// batch has no round of the two moves, and one that has no flat drop
/// has none of the drop. A child is deleted again, and a child tree gets
/// the item below it, by a batch alone: GroveDB takes no direct delete of
/// a child and no element below a child tree that stands. So on a grove
/// version that refuses a batch's operation below such a tree no act
/// meets a tree with a child deleted again or with a child tree that
/// holds an item, and the count says so.
#[test]
fn every_act_meets_every_state_of_the_children_and_every_standing_of_the_set_up() {
    let mut diverged = Vec::new();
    for grove_version in GROVE_VERSIONS.iter() {
        let number = grove_version.protocol_version;
        let features = Features::for_grove_version(grove_version);
        let batches = &grove_version.grovedb_versions.apply_batch;
        let no_batch_below = batches.non_merk_parent_keyed_ops_rejection >= 1;
        let possible = |state: Children| match state {
            Children::None | Children::One | Children::Several => true,
            Children::SomeDeleted | Children::AllDeleted | Children::TreeWithAnItem => {
                !no_batch_below
            }
        };
        let mut counts = Counts::default();
        let mut acts = Vec::new();
        for (a, act) in Act::ALL.into_iter().enumerate() {
            for (s, state) in Children::ALL.into_iter().enumerate() {
                let standing = Standing::ALL[(a + s) % Standing::ALL.len()];
                let what = format!("{act:?} {state:?} {standing:?} on {number}");
                let Some(ops) = round_of(SEED, &features, (act, state, standing), true) else {
                    let absent = match act {
                        Act::Move | Act::MoveAbove => !features.move_element,
                        Act::Drop => !features.flat_drop,
                        _ => false,
                    };
                    assert!(absent, "{what}");
                    continue;
                };
                let case = Case::of(SEED, grove_version, ops);
                let run = ran(&case);
                println!(
                    "CELL v{number} {act:?} {state:?} {standing:?}: steps {} of {} ended {:?} dumps {} \
                     met {} standing {} diverged {:?}",
                    run.tally.steps,
                    case.ops.len(),
                    run.ended_at,
                    run.passed_dumps.len(),
                    run.tally.flat.of(act, state),
                    run.tally.flat.at(act, standing),
                    run.divergence.as_ref().map(|divergence| divergence.step),
                );
                if let Some(divergence) = &run.divergence {
                    let report = divergence.report(&case, "RocksDB", "LigninDB");
                    println!("DIVERGED {what}:\n{}", report.join("\n"));
                    diverged.push(what);
                    continue;
                }
                assert_eq!(run.cut_short, None, "{what}");
                assert!(run.ended_at.is_none() || ends_cases(act, state), "{what}");
                if possible(state) {
                    assert!(run.tally.flat.of(act, state) >= 1, "{what}");
                    assert!(run.tally.flat.at(act, standing) >= 1, "{what}");
                }
                counts.add(&run.tally.flat);
                if !acts.contains(&act) {
                    acts.push(act);
                }
            }
        }
        for line in counts.lines() {
            println!("COUNT v{number} {line}");
        }
        for act in acts {
            for state in Children::ALL {
                let met = counts.of(act, state);
                assert_eq!(met >= 1, possible(state), "{act:?} {state:?} on {number}");
            }
            for standing in Standing::ALL {
                let met = counts.at(act, standing);
                assert!(met >= 1, "{act:?} {standing:?} on {number}");
            }
        }
    }
    assert_eq!(diverged, Vec::<String>::new());
}

/// A move of a tree with a keyed child by a batch is refused by LigninDB
/// as it writes today, in its own words, and the case ends there
/// (`Family::MovedFlatHost`). The move of a tree with no child and the
/// move of the tree above a tree with a child are taken by both, and the
/// case goes on. The writer that keeps nothing takes each of the three
/// as RocksDB does.
#[test]
fn a_move_of_a_tree_with_a_keyed_child_ends_a_case_on_lignindb_as_it_writes_today() {
    let today = Side::<Candidate>::of("LigninDB");
    let keeps_nothing = keeping_nothing();
    let mut moved = 0;
    for grove_version in GROVE_VERSIONS.iter() {
        let number = grove_version.protocol_version;
        for standing in Standing::ALL {
            let with_a_child = (Act::Move, Children::One, standing);
            let no_child = (Act::Move, Children::None, standing);
            let above = (Act::MoveAbove, Children::One, standing);
            let Some(run) = round(grove_version, SEED, with_a_child, true, &today) else {
                continue;
            };
            moved += 1;
            assert_eq!(
                run.ended_at,
                Some(Family::MovedFlatHost),
                "{standing:?} on {number}"
            );
            let ended = run.ended_with.expect("the answer the case ended at");
            assert!(
                says(&ended.candidate, "is moved to a host it cannot have"),
                "{standing:?} on {number}: {:?}",
                ended.candidate
            );
            let taken = [
                (no_child, &today),
                (above, &today),
                (with_a_child, &keeps_nothing),
                (no_child, &keeps_nothing),
                (above, &keeps_nothing),
            ];
            for (cell, candidate) in taken {
                let run = round(grove_version, SEED, cell, true, candidate).expect("the act");
                let what = format!("{cell:?} on {number} with {}", candidate.name());
                assert_eq!(run.ended_at, None, "{what}");
                assert_eq!(run.tally.flat.of(cell.0, cell.1), 1, "{what}");
            }
        }
    }
    assert!(moved > 0, "no grove version has a move by a batch");
}

/// A dump of a tree with a keyed child is passed over, and the case goes
/// on (`Family::DumpedBesideNodes`), in each of the three answers of
/// LigninDB as it writes today: through the transaction that wrote the
/// child it refuses the dump, in its own words; once the child is
/// committed it dumps the records of a tree that has records of its own;
/// and where the tree has none, RocksDB refuses the dump for an element
/// that does not name what its subtree holds. Nothing is passed over for
/// a tree with no child. The writer that keeps nothing dumps as RocksDB
/// does.
#[test]
fn a_dump_of_a_tree_with_a_keyed_child_is_passed_over_in_each_of_its_answers() {
    let today = Side::<Candidate>::of("LigninDB");
    let keeps_nothing = keeping_nothing();
    for grove_version in GROVE_VERSIONS.iter() {
        let number = grove_version.protocol_version;
        let dumped = |state, standing, records, candidate: &Side<Candidate>| {
            let cell = (Act::Dump, state, standing);
            let run = round(grove_version, SEED, cell, records, candidate).expect("the act");
            let what = format!(
                "{cell:?}, records {records}, on {number} with {}",
                candidate.name()
            );
            assert_eq!(run.ended_at, None, "{what}");
            run.passed_dumps
        };
        let one = |standing, records| {
            let passed = dumped(Children::One, standing, records, &today);
            let [dump] = passed.as_slice() else {
                panic!(
                    "{standing:?}, records {records}, on {number}: {} dumps",
                    passed.len()
                );
            };
            assert_eq!(
                dump.family,
                Some(Family::DumpedBesideNodes),
                "{standing:?} on {number}"
            );
            (
                refused_for_its_element(&dump.reference),
                refused_the_dump(&dump.candidate),
            )
        };
        // Through the transaction that wrote the child.
        assert_eq!(
            one(Standing::InTheBlock, true),
            (false, true),
            "on {number}"
        );
        assert_eq!(one(Standing::MadeAgain, true), (false, true), "on {number}");
        // The child is committed: with records of the tree's own, and
        // with none.
        assert_eq!(
            one(Standing::Committed, true),
            (false, false),
            "on {number}"
        );
        assert_eq!(
            one(Standing::Committed, false),
            (true, false),
            "on {number}"
        );
        for standing in Standing::ALL {
            let no_child = dumped(Children::None, standing, true, &today);
            assert!(no_child.is_empty(), "{standing:?} on {number}");
            for records in [true, false] {
                let passed = dumped(Children::One, standing, records, &keeps_nothing);
                assert!(
                    passed.is_empty(),
                    "{standing:?}, records {records}, on {number}"
                );
            }
        }
    }
}

/// A dump of a tree with a keyed child that is loaded into a tree beside
/// it ends the case on LigninDB as it writes today
/// (`Family::LoadedBesideNodes`); the dump of a tree with no child is
/// loaded alike and the case goes on. On the writer that keeps nothing
/// the case goes on after either.
#[test]
fn a_dump_of_a_tree_with_a_keyed_child_that_is_loaded_ends_a_case_on_lignindb_as_it_writes_today() {
    let today = Side::<Candidate>::of("LigninDB");
    let keeps_nothing = keeping_nothing();
    for grove_version in GROVE_VERSIONS.iter() {
        let number = grove_version.protocol_version;
        for standing in Standing::ALL {
            let with_a_child = (Act::Load, Children::One, standing);
            let no_child = (Act::Load, Children::None, standing);
            let run = round(grove_version, SEED, with_a_child, true, &today).expect("the act");
            assert_eq!(
                run.ended_at,
                Some(Family::LoadedBesideNodes),
                "{standing:?} on {number}"
            );
            let taken = [
                (no_child, &today),
                (with_a_child, &keeps_nothing),
                (no_child, &keeps_nothing),
            ];
            for (cell, candidate) in taken {
                let run = round(grove_version, SEED, cell, true, candidate).expect("the act");
                let what = format!("{cell:?} on {number} with {}", candidate.name());
                assert_eq!(run.ended_at, None, "{what}");
                assert_eq!(run.tally.flat.of(cell.0, cell.1), 1, "{what}");
            }
        }
    }
}

/// The seeds of the rounds in which a tree with records of its own is
/// deleted by a batch, made again and appended to.
const APPENDED_TO: std::ops::Range<u64> = 0..10;

/// The one among them whose tree is of the kind that RocksDB refuses
/// the append for.
const REFUSED_BY_ROCKSDB: [u64; 1] = [5];

/// An append into a tree made again where a batch's plain delete removed
/// a tree with records of its own is refused by RocksDB, which kept
/// those records, for a store that does not fit the element
/// (`Family::AppendedOverKeptRecords`), and taken by the candidate and
/// by the copy of RocksDB that has lost them. RocksDB's own database
/// ends there, counted, and the round goes on against the copy: one
/// kind of tree is refused so, and no round ends early. The tree has
/// got a keyed child since it was made again. It is so on LigninDB as
/// it writes today and on the writer that keeps nothing.
#[test]
fn an_append_into_a_tree_made_again_over_kept_records_goes_on_where_rocksdb_refuses_it() {
    let writers = [Side::<Candidate>::of("LigninDB"), keeping_nothing()];
    for candidate in &writers {
        for grove_version in GROVE_VERSIONS.iter() {
            let what = format!(
                "on {} with {}",
                grove_version.protocol_version,
                candidate.name()
            );
            let mut refused = Vec::new();
            for seed in APPENDED_TO {
                let what = format!("seed {seed} {what}");
                let cell = (Act::BatchDelete, Children::One, Standing::Committed);
                let run = round(grove_version, seed, cell, true, candidate).expect("the act");
                assert_eq!(run.ended_at, None, "{what}");
                let Some(at) = run.reference_ended_at else {
                    assert_eq!(run.tally.reference_ended, 0, "{what}");
                    continue;
                };
                let of_the_append = |answer: &&Divergence| answer.step == at;
                let append = run.against_the_copy_alone.iter().find(of_the_append);
                let append = append.expect("the append that RocksDB refused");
                let family = Some(Family::AppendedOverKeptRecords);
                assert_eq!(append.family, family, "{what}");
                assert!(says(&append.reference, "invalid frontier data"), "{what}");
                assert!(!says(&append.candidate, "failed"), "{what}");
                assert_eq!(run.tally.reference_ended, 1, "{what}");
                assert!(run.tally.judged.against_the_copy > 0, "{what}");
                refused.push(seed);
            }
            assert_eq!(refused, REFUSED_BY_ROCKSDB, "{what}");
        }
    }
}

/// How many typed reads of a tree made again over kept records RocksDB
/// refuses, of all the kinds of tree together: the read of the root and
/// the read of a range of entries, of one kind.
const READS_REFUSED_BY_ROCKSDB: usize = 2;

/// What RocksDB alone answers to `read` after `ops`, less the cost: the
/// lines of its answer.
fn answered_by_rocksdb(grove_version: &'static GroveVersion, ops: &[Op], read: &Op) -> Vec<String> {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(STACK_BYTES)
            .spawn_scoped(scope, || {
                let dir = tempfile::tempdir().expect("a directory");
                let db: GroveDb<Reference> =
                    GroveDb::open_with_engine(dir.path()).expect("it opens");
                let mut runner = Runner::new(&db, grove_version).expect("a runner");
                for op in ops {
                    runner.step(op).expect("a step");
                }
                let answer = runner.step(read).expect("the read").step;
                assert!(!answer.failed(), "{read:?}");
                answer.detail().split_off(1)
            })
            .expect("a thread")
            .join()
            .expect("the engine runs")
    })
}

/// A typed read of a tree made again where a batch's plain delete
/// removed a tree with records of its own, before anything is appended
/// to it, is counted where RocksDB, which kept those records, refuses
/// the read for a store that does not fit the element
/// (`Family::AppendedOverKeptRecords`), and the case goes on: LigninDB
/// answers there as the copy of RocksDB that has lost them, which is
/// what a tree of the same element answers where nothing was kept. The test
/// holds LigninDB's answer at such a read to one that it computes apart
/// from the rule: what RocksDB answers to the same read of the tree made
/// again where the removed tree had no record. Two reads of one kind of
/// tree are refused so. Every other typed read, of that kind and of the
/// others, the engines answer alike, and the case runs to its end. Where
/// the removed tree had no record, no read is counted. It is so on
/// LigninDB as it writes today and on the writer that keeps nothing,
/// with one record kept and with five.
#[test]
fn a_read_of_a_tree_made_again_over_kept_records_is_counted_where_rocksdb_refuses_it() {
    let writers = [Side::<Candidate>::of("LigninDB"), keeping_nothing()];
    for candidate in &writers {
        for grove_version in GROVE_VERSIONS.iter() {
            let features = Features::for_grove_version(grove_version);
            let nothing_kept = made_again_and_read(SEED, &features, 0);
            for appends in [0, 1, 5] {
                let mut ended = 0;
                let kinds = made_again_and_read(SEED, &features, appends);
                for (kind, (ops, reads)) in kinds.into_iter().enumerate() {
                    for read in reads {
                        let what = format!(
                            "{read:?} after {appends} appends on {} with {}",
                            grove_version.protocol_version,
                            candidate.name()
                        );
                        let mut ops = ops.clone();
                        ops.push(read.clone());
                        let last = ops.len() - 1;
                        let run = sound(&Case::of(SEED, grove_version, ops), candidate, &what);
                        assert_eq!(run.ended_at, None, "{what}");
                        let of_the_read = |answer: &&Divergence| answer.step == last;
                        let Some(at) = run.against_the_copy_alone.iter().find(of_the_read) else {
                            continue;
                        };
                        let family = Some(Family::AppendedOverKeptRecords);
                        assert_eq!(at.family, family, "{what}");
                        assert!(says(&at.reference, "invalid frontier data"), "{what}");
                        let fresh =
                            answered_by_rocksdb(grove_version, &nothing_kept[kind].0, &read);
                        assert_eq!(at.candidate[1..], fresh[..], "{what}");
                        ended += 1;
                    }
                }
                let refused = match appends {
                    0 => 0,
                    _ => READS_REFUSED_BY_ROCKSDB,
                };
                let what = format!(
                    "{appends} appends on {} with {}",
                    grove_version.protocol_version,
                    candidate.name()
                );
                assert_eq!(ended, refused, "{what}");
            }
        }
    }
}

/// Whether `append` is an append over kept records
/// (`appends_over_kept_records`) for an engine `A` that has run the
/// operations `reference` where the reference is, and an engine `B` that
/// has run `candidate` where the candidate is.
fn over_kept_records<A: StreamEngine, B: StreamEngine>(
    grove_version: &'static GroveVersion,
    reference: &[Op],
    candidate: &[Op],
    append: &Op,
) -> bool {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(STACK_BYTES)
            .spawn_scoped(scope, || {
                let dirs = (
                    tempfile::tempdir().expect("a directory"),
                    tempfile::tempdir().expect("a directory"),
                );
                let was: GroveDb<A> = GroveDb::open_with_engine(dirs.0.path()).expect("it opens");
                let is: GroveDb<B> = GroveDb::open_with_engine(dirs.1.path()).expect("it opens");
                let mut before = Runner::new(&was, grove_version).expect("a runner");
                let mut beside = Runner::new(&is, grove_version).expect("a runner");
                for op in reference {
                    before.step(op).expect("a step where the reference is");
                }
                for op in candidate {
                    beside.step(op).expect("a step where the candidate is");
                }
                appends_over_kept_records(
                    (&was, before.transactions().block()),
                    (&is, beside.transactions().block()),
                    append,
                    grove_version,
                )
            })
            .expect("a thread")
            .join()
            .expect("the engines run")
    })
}

/// The family of such an append asks what the engines hold before it,
/// and takes the append only as RocksDB and LigninDB stand there: the
/// element counts no record on either, RocksDB holds a record that is
/// no node of a keyed child, and LigninDB holds the node of the child
/// alone. It is none of the family where the candidate holds a flat
/// record there, which RocksDB does where the candidate is; where the
/// candidate's element counts a record, which LigninDB's does once it
/// has taken the append; and where the reference holds no such record,
/// as LigninDB does where the reference is.
#[test]
fn an_append_is_over_kept_records_where_rocksdb_alone_holds_one_and_no_element_counts_one() {
    let [seed] = REFUSED_BY_ROCKSDB;
    let cell = (Act::BatchDelete, Children::One, Standing::Committed);
    for grove_version in GROVE_VERSIONS.iter() {
        let number = grove_version.protocol_version;
        let features = Features::for_grove_version(grove_version);
        let ops = round_of(seed, &features, cell, true).expect("the act");
        let today = Side::<Candidate>::of("LigninDB");
        let run = round(grove_version, seed, cell, true, &today).expect("the act");
        let at = run.reference_ended_at;
        let at = at.expect("the append at which RocksDB's database ended");
        let (before, append) = (&ops[..at], &ops[at]);
        let taken = &ops[..=at];
        assert!(
            over_kept_records::<Reference, Candidate>(grove_version, before, before, append),
            "on {number}"
        );
        assert!(
            !over_kept_records::<Reference, Reference>(grove_version, before, before, append),
            "a candidate that holds a flat record, on {number}"
        );
        assert!(
            !over_kept_records::<Reference, Candidate>(grove_version, before, taken, append),
            "a candidate whose element counts a record, on {number}"
        );
        assert!(
            !over_kept_records::<Candidate, Candidate>(grove_version, before, before, append),
            "a reference that holds no record, on {number}"
        );
    }
}

/// The seeds of the rounds in which a tree whose child tree holds an
/// item is removed by a batch, and the fewest of them, with records of
/// the tree's own and with none, that remove it by a delete of the
/// tree and by a plain delete: one in three is drawn as the first, and
/// these seeds draw more of each than that.
const REMOVED_BY_A_BATCH: std::ops::Range<u64> = 0..8;
const OF_EACH_AT_LEAST: usize = 2;

/// A batch's delete of a tree whose child tree holds an item is answered
/// alike, and the case goes on: RocksDB leaves the item behind below the
/// tree, LigninDB holds no record there, and the difference is passed
/// over at a place of the plain delete's family
/// (`Family::BelowPlainDelete`), whether the batch removes the tree by
/// a delete of the tree or by a plain delete. It is so on LigninDB as
/// it writes today and on the writer that keeps nothing, on every grove
/// version that takes a batch below such a tree.
#[test]
fn a_delete_of_a_tree_above_a_child_tree_that_holds_an_item_is_passed_over_as_a_plain_delete_is() {
    let writers = [Side::<Candidate>::of("LigninDB"), keeping_nothing()];
    let cell = (
        Act::BatchDelete,
        Children::TreeWithAnItem,
        Standing::Committed,
    );
    let deletes_the_tree = |op: &Op| match op {
        Op::Batch(batch) => matches!(batch.as_slice(), [BatchOp::DeleteTree { .. }]),
        _ => false,
    };
    for candidate in &writers {
        for grove_version in GROVE_VERSIONS.iter() {
            if !takes_a_batch_below(grove_version) {
                continue;
            }
            let features = Features::for_grove_version(grove_version);
            let (mut as_a_tree, mut plain) = (0, 0);
            for seed in REMOVED_BY_A_BATCH {
                for records in [true, false] {
                    let what = format!(
                        "seed {seed}, records {records}, on {} with {}",
                        grove_version.protocol_version,
                        candidate.name()
                    );
                    let ops = round_of(seed, &features, cell, records).expect("the act");
                    let run =
                        round(grove_version, seed, cell, records, candidate).expect("the act");
                    let ended = run.ended_at;
                    let over_kept_records = Some(Family::AppendedOverKeptRecords);
                    assert!(
                        ended.is_none() || ended == over_kept_records,
                        "{what}: {ended:?}"
                    );
                    let families = &run.tally.families;
                    assert_eq!(families.stored_of(Family::BelowPlainDelete), 1, "{what}");
                    match ops.iter().any(deletes_the_tree) {
                        true => as_a_tree += 1,
                        false => plain += 1,
                    }
                }
            }
            let what = format!(
                "on {} with {}",
                grove_version.protocol_version,
                candidate.name()
            );
            assert!(
                as_a_tree >= OF_EACH_AT_LEAST,
                "{as_a_tree} deletes of the tree {what}"
            );
            assert!(plain >= OF_EACH_AT_LEAST, "{plain} plain deletes {what}");
        }
    }
}

/// A clear of a tree whose child tree holds an item is answered alike,
/// and the case goes on: what the engines store below the cleared tree
/// differs and is passed over (`Family::BelowAClear`), and no answer
/// differs. On a grove version that takes no batch below such a tree
/// there is no such child tree, and nothing to pass over. Both writers
/// are given the round, of a tree with records of its own and of one
/// with none.
#[test]
fn a_clear_above_a_child_tree_that_holds_an_item_is_passed_over_below_it() {
    let today = Side::<Candidate>::of("LigninDB");
    let keeps_nothing = keeping_nothing();
    for grove_version in GROVE_VERSIONS.iter() {
        let number = grove_version.protocol_version;
        let made = u64::from(takes_a_batch_below(grove_version));
        for standing in Standing::ALL {
            let cell = (Act::Clear, Children::TreeWithAnItem, standing);
            let rounds = [
                (true, &today),
                (false, &today),
                (true, &keeps_nothing),
                (false, &keeps_nothing),
            ];
            for (records, candidate) in rounds {
                let run = round(grove_version, SEED, cell, records, candidate).expect("the act");
                let what = format!(
                    "{standing:?}, records {records}, on {number} with {}",
                    candidate.name()
                );
                let families = &run.tally.families;
                assert_eq!(run.ended_at, None, "{what}");
                assert_eq!(run.tally.flat.of(cell.0, cell.1), made, "{what}");
                assert_eq!(families.stored_of(Family::BelowAClear), made, "{what}");
                assert_eq!(families.answers_of(Family::BelowAClear), 0, "{what}");
            }
        }
    }
}

/// An item put at the key of a child tree that holds an item, under a
/// tree that keeps flat records, is taken by both engines and answered
/// alike, and what the child tree held is passed over as under any
/// element written over a tree (`Family::WrittenOver`): after an append
/// to the tree, with the set-up standing in each way and with records
/// of the tree's own or none. The append after the put meets a tree
/// with one child, on every grove version. On one that takes no batch
/// below such a tree there is no such child tree, the item is a child
/// like another, and nothing is passed over.
#[test]
fn an_item_put_at_the_key_of_a_child_tree_that_holds_an_item_is_passed_over_as_written_over_a_tree()
{
    let today = Side::<Candidate>::of("LigninDB");
    for grove_version in GROVE_VERSIONS.iter() {
        let number = grove_version.protocol_version;
        let features = Features::for_grove_version(grove_version);
        let made = u64::from(takes_a_batch_below(grove_version));
        for standing in Standing::ALL {
            for records in [true, false] {
                let what = format!("{standing:?}, records {records}, on {number}");
                let cell = (Act::Append, standing);
                let ops = round_with_an_item_over_the_child_tree(SEED, &features, cell, records);
                let case = Case::of(SEED, grove_version, ops.expect("the act"));
                let run = sound(&case, &today, &what);
                let families = &run.tally.families;
                assert_eq!(run.ended_at, None, "{what}");
                // The appends of the set-up are counted with the act's.
                let appended = |children: Children| run.tally.flat.of(Act::Append, children);
                assert_eq!(appended(Children::TreeWithAnItem) > 0, made == 1, "{what}");
                assert!(appended(Children::One) > 0, "{what}");
                assert_eq!(families.stored_of(Family::WrittenOver), made, "{what}");
                assert_eq!(families.answers_of(Family::WrittenOver), 0, "{what}");
            }
        }
    }
}

/// A second child put beside a child tree that holds an item is refused
/// by LigninDB as it writes today, in its own words, where RocksDB takes
/// it, and the case ends there (`Family::ChildBesideAChildTree`),
/// whatever the round goes on to. On a grove version that takes no
/// batch below such a tree there is no such child tree: the child is
/// taken by both and the case goes on. The writer that keeps nothing
/// answers the same on every grove version: it refuses the child in
/// the same words on the grove versions 1 to 3, where the case ends as
/// one of that difference, and takes it on the later ones.
#[test]
fn a_second_child_beside_a_child_tree_that_holds_an_item_ends_a_case_on_lignindb_as_it_writes_today(
) {
    let today = Side::<Candidate>::of("LigninDB");
    let keeps_nothing = keeping_nothing();
    for grove_version in GROVE_VERSIONS.iter() {
        let number = grove_version.protocol_version;
        let features = Features::for_grove_version(grove_version);
        let refused = takes_a_batch_below(grove_version).then_some(Family::ChildBesideAChildTree);
        for standing in Standing::ALL {
            for act in [Act::Append, Act::Clear, Act::Dump] {
                let ops = round_with_a_child_beside(SEED, &features, (act, standing), true);
                let case = Case::of(SEED, grove_version, ops.expect("the act"));
                let what = format!("{act:?} {standing:?} on {number}");
                assert_eq!(refused.is_some(), number <= 3, "{what}");
                for candidate in [&today, &keeps_nothing] {
                    if act == Act::Clear && candidate.keeps_nothing() {
                        continue;
                    }
                    let what = format!("{what} with {}", candidate.name());
                    let run = sound(&case, candidate, &what);
                    assert_eq!(run.ended_at, refused, "{what}");
                    if refused.is_some() {
                        let ended = run.ended_with.expect("the answer the case ended at");
                        assert!(
                            says(
                                &ended.candidate,
                                "that its tree does not reach hosts a Merk"
                            ),
                            "{what}: {:?}",
                            ended.candidate
                        );
                        let families = &run.tally.families;
                        assert_eq!(
                            families.answers_of(Family::ChildBesideAChildTree),
                            1,
                            "{what}"
                        );
                    }
                }
            }
        }
    }
}

/// How often a run met `act` and RocksDB took it, whatever children
/// the tree had.
fn taken(run: &Run, act: Act) -> u64 {
    let met = |state: Children| run.tally.flat.of(act, state);
    Children::ALL.into_iter().map(met).sum()
}

/// The batches among `ops` that put one tree which keeps flat records,
/// each by the place of that tree: in a round of one of the two acts
/// that write a tree of another type, the batches of the act.
fn puts_of_the_act(ops: &[Op]) -> Vec<Path> {
    let put = |op: &Op| match op {
        Op::Batch(ops) => match ops.as_slice() {
            [BatchOp::InsertOrReplace { path, key, element }]
                if element.uses_non_merk_data_storage() =>
            {
                let mut place = path.clone();
                place.push(key.clone());
                Some(place)
            }
            _ => None,
        },
        _ => None,
    };
    ops.iter().filter_map(put).collect()
}

/// How many batches of the act are among the operations of `case` that
/// `run` gave to the engines, in a case that leaves out none.
fn acts_come_to(case: &Case, run: &Run) -> u64 {
    let steps = usize::try_from(run.tally.steps).expect("a count of steps");
    puts_of_the_act(&case.ops[..steps.min(case.ops.len())]).len() as u64
}

/// One round alone for each of the two acts that write a tree which
/// keeps flat records over a tree of another type, with every state of
/// the children and every standing of the set-up, on a tree with records
/// of its own and on a tree with none: a case each, on LigninDB as it
/// writes today and on the writer that keeps nothing. The two trees of
/// an act are the pair that the seed of the rounds draws for it;
/// `every_pair_of_trees_of_another_type_is_written_over_a_tree` has a
/// round for every pair.
///
/// No case diverges and none is cut short, and a case that ends early
/// ends for the family of an element put over a tree that held
/// elements. In every round RocksDB takes every batch of the act that
/// the round comes to, one, or two where the round rolls the act back
/// and makes it again, and the run has counted as many puts by the tree
/// that stood there, also where the case ends after them: a tree of
/// another kind that keeps flat records for the one act, a tree of its
/// own kind with another parameter for the other; and where the tree
/// had records of its own, each as a put over a tree that held a
/// record.
///
/// The engines differ at such a write, by the open difference of an
/// element written over a tree that held elements: RocksDB keeps what
/// was under the tree, LigninDB drops it. So among the rounds of each
/// act, on every grove version and on either writer, some have an
/// answer counted for that family, at a read below the tree: RocksDB
/// answers it otherwise than the candidate and than the copy of
/// RocksDB that has lost what was under the tree, and no round ends
/// for it. A candidate that kept what was under the tree would answer
/// as RocksDB does and not as the copy, and its run would stop there.
/// That is all this holds of the candidate's write: one that drops
/// what was under the tree and states the subtree's entry wrongly
/// differs in no answer here, and the engine's own tests hold the
/// entry (`grovedb/src/engine/lignin/tests/kinds.rs`).
///
/// A round over a tree whose records were cleared is run in a case that
/// keeps the contract of a put. On grove versions 4 and 5 every batch
/// of the act is taken and counted, and one put of the round as one
/// over a tree that was cleared of its records. On grove versions 1 to
/// 3 the reference still reads the cleared tree as holding elements:
/// every batch of the act is left out, RocksDB takes none, and nothing
/// is counted.
#[test]
fn a_tree_of_another_type_over_a_tree_is_counted_by_what_stood_there() {
    use lignin_testkit::diff::flat_scene::Stood;

    let mut diverged = Vec::new();
    for grove_version in GROVE_VERSIONS.iter() {
        let number = grove_version.protocol_version;
        let features = Features::for_grove_version(grove_version);
        for writer in ["LigninDB", "the writer that keeps nothing"] {
            let candidate = match writer {
                "LigninDB" => Side::<Candidate>::of("LigninDB"),
                _ => keeping_nothing(),
            };
            for act in Act::OVER_ANOTHER_TYPE {
                let stood = match act {
                    Act::OtherKindOver => Stood::OtherKind,
                    _ => Stood::OtherParameter,
                };
                let mut counted_for_the_family = 0;
                for state in Children::ALL {
                    for standing in Standing::ALL {
                        for records in [false, true] {
                            let what = format!(
                                "{act:?} {state:?} {standing:?} records {records} on {number} \
                                 with {writer}"
                            );
                            let cell = (act, state, standing);
                            let ops = round_of(SEED, &features, cell, records).expect("the act");
                            let case = Case::of(SEED, grove_version, ops);
                            let run = ran_on(&case, &candidate);
                            let over = run.tally.flat_over;
                            let met = taken(&run, act);
                            println!(
                                "OVER v{number} {writer}: {act:?} {state:?} {standing:?} records \
                                 {records}: steps {} of {} ended {:?} met {met} puts {:?} over \
                                 records {:?} diverged {:?}",
                                run.tally.steps,
                                case.ops.len(),
                                run.ended_at,
                                over.puts,
                                over.over_records,
                                run.divergence.as_ref().map(|divergence| divergence.step),
                            );
                            if let Some(divergence) = &run.divergence {
                                let report = divergence.report(&case, "RocksDB", writer);
                                println!("DIVERGED {what}:\n{}", report.join("\n"));
                                diverged.push(what);
                                continue;
                            }
                            assert_eq!(run.cut_short, None, "{what}");
                            assert_eq!(run.ended_at, None, "{what}");
                            assert!((1..=2).contains(&met), "{what}: taken {met} times");
                            assert_eq!(met, acts_come_to(&case, &run), "{what}");
                            assert_eq!(over.of(stood), met, "{what}: {over:?}");
                            if records {
                                assert_eq!(over.over_records_of(stood), met, "{what}: {over:?}");
                            }
                            assert_eq!(over.over_cleared_of(stood), 0, "{what}: {over:?}");
                            let counted = run.tally.families.answers_of(Family::WrittenOver);
                            counted_for_the_family += u64::from(counted > 0);
                        }
                    }
                }
                assert!(
                    counted_for_the_family > 0,
                    "{act:?} on {number} with {writer}: no round was counted for the family"
                );
                for standing in Standing::ALL {
                    let what = format!(
                        "{act:?} over a cleared tree, {standing:?}, on {number} with {writer}"
                    );
                    let ops = round_over_a_cleared_tree(SEED, &features, (act, standing));
                    let ops = ops.expect("the act");
                    let case = Case::of(SEED, grove_version, ops).keeping_the_put_contract(true);
                    let run = sound(&case, &candidate, &what);
                    let over = run.tally.flat_over;
                    println!(
                        "CLEARED v{number} {writer}: {act:?} {standing:?}: steps {} of {} left \
                         out {} ended {:?} puts {:?} over records {:?} over cleared {:?}",
                        run.tally.steps,
                        case.ops.len(),
                        run.tally.left_out,
                        run.ended_at,
                        over.puts,
                        over.over_records,
                        over.over_cleared,
                    );
                    assert_eq!(run.ended_at, None, "{what}");
                    assert_eq!(over.over_records_of(stood), 0, "{what}: {over:?}");
                    let batches = puts_of_the_act(&case.ops).len() as u64;
                    let met = taken(&run, act);
                    assert!((1..=2).contains(&batches), "{what}");
                    if number >= 4 {
                        assert_eq!(run.tally.left_out, 0, "{what}");
                        assert_eq!(met, batches, "{what}");
                        assert_eq!(over.of(stood), batches, "{what}: {over:?}");
                        assert_eq!(over.over_cleared_of(stood), 1, "{what}: {over:?}");
                    } else {
                        assert_eq!(run.tally.left_out, batches, "{what}");
                        assert_eq!(met, 0, "{what}");
                        assert_eq!(over.of(stood), 0, "{what}: {over:?}");
                    }
                }
            }
        }
    }
    assert_eq!(diverged, Vec::<String>::new());
}

/// The one pair of the kinds at which RocksDB refuses an operation for
/// the store that it kept under the tree, in a case that keeps no
/// contract of a put, by the act it is of and by what the workload
/// calls the tree and the tree written over it.
const KEPT_STORE: (Act, (&str, &str)) = (Act::OtherParameterOver, ("commitment", "commitment"));

/// Whether `divergence` is an answer that RocksDB alone gave otherwise
/// in a round of [`KEPT_STORE`], in `case`: at an append into the tree
/// that the act wrote, or at a typed read of that tree whose result is
/// a hash, RocksDB refused the operation for a store that does not fit
/// the element of its tree and the candidate took it, counted for the
/// family of an element put over a tree that held elements or for the
/// one of an append over kept records.
fn over_a_kept_store(case: &Case, divergence: &Divergence) -> bool {
    let Some(tree) = puts_of_the_act(&case.ops).into_iter().next() else {
        return false;
    };
    let at_the_tree = match &case.ops[divergence.step] {
        Op::Read(Read::Tree { path, .. }) => {
            *path == tree && says(&divergence.candidate, "result hash")
        }
        Op::Write(Write::Append { path, .. }) => *path == tree,
        Op::Batch(ops) => {
            matches!(ops.as_slice(), [BatchOp::Append { path, .. }] if *path == tree)
        }
        _ => false,
    };
    let counted_for = [Family::WrittenOver, Family::AppendedOverKeptRecords];
    at_the_tree
        && divergence
            .family
            .is_some_and(|family| counted_for.contains(&family))
        && says(&divergence.reference, "invalid frontier data")
        && !says(&divergence.candidate, "failed")
}

/// The operations of `ops` through its first batch that puts one
/// element, with a mark before that batch, then a rollback to the mark,
/// the batch again and a commit.
fn with_the_put_rolled_back_and_made_again(ops: &[Op]) -> Vec<Op> {
    let puts = |op: &Op| match op {
        Op::Batch(ops) => matches!(ops.as_slice(), [BatchOp::InsertOrReplace { .. }]),
        _ => false,
    };
    let at = ops.iter().position(puts).expect("the batch of the act");
    let mut again = ops[..at].to_vec();
    again.push(Op::Transaction(TransactionOp::SetSavepoint));
    again.push(ops[at].clone());
    again.push(Op::Transaction(TransactionOp::RollbackToSavepoint));
    again.push(ops[at].clone());
    again.push(Op::Commit);
    again
}

/// One round alone for every pair of trees that the two acts have on a
/// grove version: for the one act a tree of every kind that keeps flat
/// records over a tree of every other such kind, and for the other a
/// tree over one of its own kind with another parameter, of every kind
/// whose type has one. A tree of the kind that GroveDB makes once is
/// written over no tree and is the second of no pair. The tree has no
/// child. A pair has a round with every standing of the set-up, on a
/// tree with records of its own and on a tree with none, and one with
/// every standing over a tree whose records were cleared: a case each,
/// on LigninDB as it writes today and on the writer that keeps nothing.
///
/// In every round RocksDB takes every batch of the act that the round
/// comes to, one, or two where the round rolls the act back and makes
/// it again, and the run counts as many puts by the tree that stood
/// there: where the tree had records of its own each as a put over a
/// tree that held a record, and where it had none as no such put. A
/// case that is made here of a round, in which the put is rolled back
/// to a mark and made again, counts two.
///
/// The rounds with a standing keep no contract of a put. None is cut
/// short, none ends early and none diverges: where RocksDB answers
/// otherwise than its copy that has lost what was under the tree, the
/// candidate answers as the copy, and the round runs to its end. At
/// one pair of the kinds, on a tree with records, RocksDB refuses an
/// append into the new tree or a typed read of it as
/// [`over_a_kept_store`] says, in every round of the pair
/// ([`KEPT_STORE`]), and at no other pair; at such an append its own
/// database ends and the round goes on against the copy.
///
/// The rounds over a cleared tree keep the contract of a put. On grove
/// versions 4 and 5 every batch of the act is taken and counted, none
/// as a put over a tree that held a record and one of the round as a
/// put over a tree that was cleared of its records, and the case runs
/// to its end without a divergence, for every pair. On grove versions 1
/// to 3 the reference still reads the cleared tree as holding elements:
/// every batch of the act is left out, RocksDB takes none, and nothing
/// is counted. A case that is made here of such a round, in which the
/// put is rolled back to a mark and made again, counts two puts on
/// grove versions 4 and 5 and one of them as a put over a cleared tree,
/// since the run follows a cleared tree no further than a rollback; on
/// grove versions 1 to 3 both are left out.
#[test]
fn every_pair_of_trees_of_another_type_is_written_over_a_tree() {
    use lignin_testkit::diff::flat_scene::{
        pairs_of_another_type, round_of_a_pair, round_over_a_cleared_tree_of_a_pair, Stood,
    };

    // What does not hold, with the round it is of.
    let mut unlike: Vec<String> = Vec::new();
    for grove_version in GROVE_VERSIONS.iter() {
        let number = grove_version.protocol_version;
        let features = Features::for_grove_version(grove_version);
        for writer in ["LigninDB", "the writer that keeps nothing"] {
            let candidate = match writer {
                "LigninDB" => Side::<Candidate>::of("LigninDB"),
                _ => keeping_nothing(),
            };
            for act in Act::OVER_ANOTHER_TYPE {
                let stood = match act {
                    Act::OtherKindOver => Stood::OtherKind,
                    _ => Stood::OtherParameter,
                };
                let pairs = pairs_of_another_type(&features, act);
                assert!(!pairs.is_empty(), "{act:?} on {number}");
                // The pairs of which a round diverged over a store that
                // RocksDB kept, each with how many of its rounds on a
                // tree with records did, and how many of those rounds
                // ran to their end.
                let mut over_a_store = std::collections::BTreeMap::new();
                for (pair, (tree, other)) in pairs.iter().enumerate() {
                    for standing in Standing::ALL {
                        for records in [false, true] {
                            let what = format!(
                                "{other} over {tree} ({act:?}), {standing:?}, records {records}, \
                                 on {number} with {writer}"
                            );
                            let cell = (act, Children::None, standing);
                            let ops = round_of_a_pair(SEED, &features, cell, records, pair);
                            let case = Case::of(SEED, grove_version, ops.expect("the pair"));
                            let run = ran_on(&case, &candidate);
                            let over = run.tally.flat_over;
                            let met = taken(&run, act);
                            let at = run.divergence.as_ref().map(|divergence| divergence.step);
                            println!(
                                "PAIR v{number} {writer}: {other} over {tree} {standing:?} \
                                 records {records}: steps {} of {} ended {:?} met {met} puts \
                                 {:?} over records {:?} diverged {at:?} at {:?}",
                                run.tally.steps,
                                case.ops.len(),
                                run.ended_at,
                                over.puts,
                                over.over_records,
                                at.map(|at| &case.ops[at]),
                            );
                            let mut holds = |it: bool, said: &str| {
                                if !it {
                                    unlike.push(format!("{what}: {said}: {over:?}"));
                                }
                            };
                            holds(run.cut_short.is_none(), "cut short");
                            holds(run.ended_at.is_none(), "ended for a family");
                            let to_its_end = run.tally.steps as usize == case.ops.len();
                            holds(to_its_end, "did not run to its end");
                            holds(
                                (1..=2).contains(&met),
                                "the act was not taken once or twice",
                            );
                            holds(met == acts_come_to(&case, &run), "a batch not taken");
                            holds(over.of(stood) == met, "a put that was not counted");
                            let over_records = if records { met } else { 0 };
                            holds(
                                over.over_records_of(stood) == over_records,
                                "puts over a record",
                            );
                            holds(over.over_cleared_of(stood) == 0, "puts over a cleared tree");
                            if let Some(divergence) = &run.divergence {
                                let report = divergence.report(&case, "RocksDB", writer);
                                println!("DIVERGED {what}:\n{}", report.join("\n"));
                            }
                            holds(run.divergence.is_none(), "diverged");
                            // The answers that RocksDB refused for the
                            // store that it kept, which the candidate
                            // and the copy took.
                            let refused = run.against_the_copy_alone.iter();
                            let refused = refused
                                .filter(|answer| over_a_kept_store(&case, answer))
                                .count();
                            holds(
                                refused == 0 || records,
                                "refused over a tree with no record",
                            );
                            holds(refused == 0 || act == KEPT_STORE.0, "refused for this act");
                            if records {
                                let rounds = over_a_store.entry(pair).or_insert((0, 0));
                                rounds.0 += u64::from(refused > 0);
                                rounds.1 += 1;
                            }
                        }
                    }
                    for standing in Standing::ALL {
                        let what = format!(
                            "{other} over {tree} ({act:?}) that was cleared, {standing:?}, on \
                             {number} with {writer}"
                        );
                        let cell = (act, standing);
                        let ops = round_over_a_cleared_tree_of_a_pair(SEED, &features, cell, pair);
                        let case = Case::of(SEED, grove_version, ops.expect("the pair"))
                            .keeping_the_put_contract(true);
                        let run = ran_on(&case, &candidate);
                        let over = run.tally.flat_over;
                        let met = taken(&run, act);
                        println!(
                            "PAIR-CLEARED v{number} {writer}: {other} over {tree} {standing:?}: \
                             steps {} of {} left out {} ended {:?} met {met} puts {:?} over \
                             records {:?} over cleared {:?} diverged {:?}",
                            run.tally.steps,
                            case.ops.len(),
                            run.tally.left_out,
                            run.ended_at,
                            over.puts,
                            over.over_records,
                            over.over_cleared,
                            run.divergence.as_ref().map(|divergence| divergence.step),
                        );
                        let mut holds = |it: bool, said: &str| {
                            if !it {
                                unlike.push(format!("{what}: {said}: {over:?}"));
                            }
                        };
                        if let Some(divergence) = &run.divergence {
                            let report = divergence.report(&case, "RocksDB", writer);
                            println!("DIVERGED {what}:\n{}", report.join("\n"));
                        }
                        holds(run.divergence.is_none(), "diverged");
                        holds(run.cut_short.is_none(), "cut short");
                        holds(run.ended_at.is_none(), "ended early");
                        holds(over.over_records_of(stood) == 0, "puts over a record");
                        let batches = puts_of_the_act(&case.ops).len() as u64;
                        holds(
                            (1..=2).contains(&batches),
                            "not one batch of the act or two",
                        );
                        if number >= 4 {
                            holds(run.tally.left_out == 0, "an operation left out");
                            holds(met == batches, "a batch not taken");
                            holds(over.of(stood) == batches, "a put that was not counted");
                            holds(
                                over.over_cleared_of(stood) == 1,
                                "not one put over a cleared tree",
                            );
                        } else {
                            holds(run.tally.left_out == batches, "a batch not left out");
                            holds(met == 0, "a batch taken");
                            holds(over.of(stood) == 0, "a put counted");
                        }
                    }
                }
                // The pairs at which RocksDB refused for the store that
                // it kept, by their names: the one pair, for its act,
                // in every round of it on a tree with records.
                println!("KEPT v{number} {writer}: {act:?}: {over_a_store:?}");
                let refused: Vec<(usize, (u64, u64))> = over_a_store
                    .iter()
                    .map(|(pair, rounds)| (*pair, *rounds))
                    .filter(|(_, (refused, _))| *refused > 0)
                    .collect();
                let named: Vec<(&str, &str)> =
                    refused.iter().map(|(pair, _)| pairs[*pair]).collect();
                let expected = match act == KEPT_STORE.0 {
                    true => vec![KEPT_STORE.1],
                    false => Vec::new(),
                };
                if named != expected {
                    unlike.push(format!(
                        "{act:?} on {number} with {writer}: the pairs at which RocksDB refused: \
                         {named:?}, {over_a_store:?}"
                    ));
                }
                if refused
                    .iter()
                    .any(|(_, (refused, rounds))| refused != rounds)
                {
                    unlike.push(format!(
                        "{act:?} on {number} with {writer}: a round over a kept store in which \
                         RocksDB refused nothing: {over_a_store:?}"
                    ));
                }
                // The put that is rolled back and made again.
                let cell = (act, Children::None, Standing::Committed);
                let ops = round_of_a_pair(SEED, &features, cell, true, 0).expect("the pair");
                let ops = with_the_put_rolled_back_and_made_again(&ops);
                let what = format!("{act:?} made twice on {number} with {writer}");
                let case = Case::of(SEED, grove_version, ops);
                let run = sound(&case, &candidate, &what);
                let over = run.tally.flat_over;
                println!(
                    "TWICE v{number} {writer}: {act:?}: steps {} of {} ended {:?} met {} puts \
                     {:?} over records {:?}",
                    run.tally.steps,
                    case.ops.len(),
                    run.ended_at,
                    taken(&run, act),
                    over.puts,
                    over.over_records,
                );
                assert_eq!(run.ended_at, None, "{what}");
                assert_eq!(taken(&run, act), 2, "{what}");
                assert_eq!(over.of(stood), 2, "{what}: {over:?}");
                assert_eq!(over.over_records_of(stood), 2, "{what}: {over:?}");
                // The same over a tree that was cleared, in a case that
                // keeps the contract of a put.
                let cell = (act, Standing::Committed);
                let ops = round_over_a_cleared_tree_of_a_pair(SEED, &features, cell, 0);
                let ops = with_the_put_rolled_back_and_made_again(&ops.expect("the pair"));
                let what =
                    format!("{act:?} made twice over a cleared tree on {number} with {writer}");
                let case = Case::of(SEED, grove_version, ops).keeping_the_put_contract(true);
                let run = sound(&case, &candidate, &what);
                let over = run.tally.flat_over;
                println!(
                    "TWICE-CLEARED v{number} {writer}: {act:?}: steps {} of {} left out {} ended \
                     {:?} met {} puts {:?} over records {:?} over cleared {:?}",
                    run.tally.steps,
                    case.ops.len(),
                    run.tally.left_out,
                    run.ended_at,
                    taken(&run, act),
                    over.puts,
                    over.over_records,
                    over.over_cleared,
                );
                assert_eq!(run.ended_at, None, "{what}");
                assert_eq!(puts_of_the_act(&case.ops).len(), 2, "{what}");
                assert_eq!(over.over_records_of(stood), 0, "{what}: {over:?}");
                if number >= 4 {
                    assert_eq!(run.tally.left_out, 0, "{what}");
                    assert_eq!(taken(&run, act), 2, "{what}");
                    assert_eq!(over.of(stood), 2, "{what}: {over:?}");
                    assert_eq!(over.over_cleared_of(stood), 1, "{what}: {over:?}");
                } else {
                    assert_eq!(run.tally.left_out, 2, "{what}");
                    assert_eq!(taken(&run, act), 0, "{what}");
                    assert_eq!(over.of(stood), 0, "{what}: {over:?}");
                }
            }
        }
    }
    assert_eq!(unlike, Vec::<String>::new());
}

/// A tree that keeps flat records is made and appended to, dropped flat
/// by a batch, made again and appended to: six operations with the root
/// of the scene, in the four orders of a commit and a drain between the
/// drop and the tree that is made again. Until a drain reclaims the
/// drop, RocksDB keeps the records of the dropped tree under its
/// prefix, and LigninDB dropped them with the element
/// (`docs/lignindb/engine.md`, "Flat drops and their drain"). Of one
/// kind of tree RocksDB then refuses the append into the tree made
/// again, for a store that does not fit its element, as it does over
/// the records that a plain delete left; the candidate takes it, and so
/// does the copy of RocksDB that has lost what the drop took. RocksDB's
/// own database ends at that append, counted.
///
/// Every case runs to its end with no divergence: of every kind of
/// tree, on every grove version that has a flat drop, on LigninDB as it
/// writes today and on the writer that keeps nothing. Where a commit
/// and a drain stand between the drop and the new tree, the drain has
/// reclaimed the records and RocksDB refuses nothing; in the three
/// other orders it refuses the append of that one kind.
#[test]
fn a_tree_made_again_where_one_was_dropped_flat_is_appended_to_in_every_order_of_commit_and_drain()
{
    use grovedb_merk::element::tree_type::ElementTreeTypeExtensions;

    let writers = [Side::<Candidate>::of("LigninDB"), keeping_nothing()];
    let orders: [(&str, Vec<Op>); 4] = [
        ("neither a commit nor a drain", vec![]),
        (
            "a commit and a drain",
            vec![Op::Commit, Op::FlushPendingDrops],
        ),
        ("a drain", vec![Op::FlushPendingDrops]),
        ("a commit", vec![Op::Commit]),
    ];
    let mut versions = 0;
    for grove_version in GROVE_VERSIONS.iter() {
        let features = Features::for_grove_version(grove_version);
        if !features.flat_drop {
            continue;
        }
        versions += 1;
        let number = grove_version.protocol_version;
        for candidate in &writers {
            // The kinds whose append RocksDB refused, in each order.
            let mut refused: Vec<Vec<usize>> = vec![Vec::new(); orders.len()];
            let kinds = made_again_and_read(SEED, &features, 1);
            for (kind, (made, _)) in kinds.iter().enumerate() {
                let [root, tree, append, _, again] = made.as_slice() else {
                    panic!(
                        "the tree of kind {kind} is made by {} operations",
                        made.len()
                    );
                };
                let Op::Write(Write::Insert { path, key, element }) = tree else {
                    panic!("{tree:?}");
                };
                let drop = Op::Batch(vec![BatchOp::DropFlat {
                    path: path.clone(),
                    key: key.clone(),
                    tree_type: element.tree_type().expect("a tree"),
                }]);
                for (order, (between, made_between)) in orders.iter().enumerate() {
                    let mut ops = vec![root.clone(), tree.clone(), append.clone(), drop.clone()];
                    ops.extend(made_between.iter().cloned());
                    ops.extend([again.clone(), append.clone()]);
                    let last = ops.len() - 1;
                    let what = format!(
                        "kind {kind} with {between} between, on {number} with {}",
                        candidate.name()
                    );
                    let run = sound(&Case::of(SEED, grove_version, ops), candidate, &what);
                    assert_eq!(run.ended_at, None, "{what}");
                    assert_eq!(run.tally.steps as usize, last + 1, "{what}");
                    let Some(at) = run.reference_ended_at else {
                        assert_eq!(run.tally.reference_ended, 0, "{what}");
                        continue;
                    };
                    assert_eq!(at, last, "{what}");
                    let of_the_append = |answer: &&Divergence| answer.step == at;
                    let answer = run.against_the_copy_alone.iter().find(of_the_append);
                    let answer = answer.expect("the append that RocksDB refused");
                    assert!(says(&answer.reference, "invalid frontier data"), "{what}");
                    assert!(!says(&answer.candidate, "failed"), "{what}");
                    refused[order].push(kind);
                }
            }
            let what = format!("on {number} with {}", candidate.name());
            println!("DROPPED {what}: the kinds refused by RocksDB in each order: {refused:?}");
            assert_eq!(refused[0].len(), 1, "{what}: {refused:?}");
            assert!(refused[1].is_empty(), "{what}: {refused:?}");
            assert_eq!(refused[2], refused[0], "{what}: {refused:?}");
            assert_eq!(refused[3], refused[0], "{what}: {refused:?}");
        }
    }
    assert!(versions > 0);
}

/// An entry that a commitment tree takes, as a run generated it.
fn a_commitment() -> lignin_testkit::workload::AppendEntry {
    use lignin_testkit::workload::AppendEntry;

    AppendEntry::Commitment {
        cmx: [
            43, 97, 166, 237, 178, 140, 30, 82, 110, 33, 35, 5, 216, 6, 227, 207, 135, 78, 185,
            123, 51, 94, 173, 221, 100, 180, 207, 112, 69, 14, 90, 16,
        ],
        rho: [
            171, 2, 14, 122, 210, 122, 27, 78, 162, 30, 20, 162, 145, 19, 200, 64, 104, 34, 62, 76,
            177, 167, 157, 83, 68, 236, 168, 96, 60, 124, 83, 126,
        ],
        cv_net: [
            96, 18, 110, 14, 232, 229, 1, 81, 98, 141, 68, 78, 106, 41, 204, 36, 158, 50, 94, 254,
            104, 199, 235, 90, 80, 238, 234, 85, 180, 26, 173, 239,
        ],
        payload: vec![
            230, 177, 229, 129, 11, 72, 13, 48, 139, 27, 108, 201, 2, 5, 196, 141, 191, 134, 155,
            61, 252, 182, 4, 127, 159, 22, 136, 155, 69, 110, 4, 222, 145, 238, 208, 244, 102, 181,
            25, 117, 74, 190, 157, 151, 45, 199, 5, 14, 36, 208, 67, 253, 48, 231, 155, 69, 71, 51,
            255, 246, 36, 106, 132, 144, 173, 75, 242, 171, 83, 21, 231, 107, 49, 16, 137, 52, 248,
            118, 221, 206, 22, 159, 14, 232, 35, 231, 153, 222, 216, 19, 59, 182, 253, 151, 7, 15,
            121, 97, 154, 58, 81, 179, 245, 106, 124, 71, 221, 173, 222, 197, 111, 176, 57, 236,
            70, 54, 163, 31, 161, 183, 155, 218, 251, 187, 123, 129, 160, 127, 13, 137, 71, 107,
            187, 241, 241, 156, 244, 155, 223, 142, 180, 134, 94, 122, 236, 138, 154, 55, 145, 69,
            188, 160, 20, 51, 130, 92, 28, 27, 211, 76, 24, 201, 105, 44, 200, 230, 5, 234, 223,
            178, 2, 123, 115, 170, 79, 76, 184, 108, 71, 151, 194, 233, 113, 184, 124, 154, 166,
            122, 239, 252, 36, 26, 106, 200, 153, 103, 231, 226, 112, 225, 45, 126, 249, 204, 167,
            75, 112, 160, 138, 128, 213, 78, 155, 102, 168, 196,
        ],
    }
}

/// Fifty-one operations of a case that a run generated on grove
/// version 2, with a tree that keeps flat records under a key of the
/// scene's root: the tree gets an item under a key that it writes a
/// record of its own under and an item beside it, the first is deleted
/// again by a batch, and the tree is removed by a batch's plain delete,
/// which leaves the second item behind on RocksDB. The tree is made
/// again with an item under that key, an append is made inside an undo
/// scope that is rolled back, and the tree is read.
///
/// RocksDB answers some of those reads otherwise than the candidate.
/// The candidate answers each as the copy of RocksDB that has lost what
/// the plain delete left, so the reads are counted and the case runs to
/// its last operation, with no divergence, on the writer that keeps
/// nothing. No walk of what an element leads to is needed for that
/// verdict: such a walk does not go below a tree that keeps flat
/// records, and one stands at the place again.
#[test]
fn a_tree_made_again_below_a_plain_delete_and_read_runs_to_its_end() {
    use lignin_testkit::{
        diff::flat_scene::ROOT,
        workload::{Fetch, TreeRead},
    };

    let at = |segments: &[&[u8]]| -> Path { segments.iter().map(|part| part.to_vec()).collect() };
    let (other, tree): (&[u8], &[u8]) = (b"t\x004", b"t\x00Q");
    let (record_key, beside): (&[u8], &[u8]) = (b"__ct_data__", b"key-1");
    let insert = |path: &[&[u8]], key: &[u8], element: grovedb::Element| {
        Op::Write(Write::Insert {
            path: at(path),
            key: key.to_vec(),
            element,
        })
    };
    let item = |bytes: [u8; 6]| grovedb::Element::new_item(bytes.to_vec());
    let commitment_tree = || grovedb::Element::empty_commitment_tree(2).expect("a chunk power");
    let delete = |path: &[&[u8]], key: &[u8]| {
        Op::Batch(vec![BatchOp::Delete {
            path: at(path),
            key: key.to_vec(),
        }])
    };
    let read = |path: &[&[u8]], read: TreeRead| {
        Op::Read(Read::Tree {
            path: at(path),
            read,
        })
    };
    let has_raw = |path: &[&[u8]], key: &[u8]| {
        Op::Read(Read::HasRaw {
            path: at(path),
            key: key.to_vec(),
        })
    };
    let get = |path: &[&[u8]], key: &[u8]| {
        Op::Read(Read::Get {
            path: at(path),
            key: key.to_vec(),
        })
    };
    let fetch = |path: &[&[u8]], key: &[u8], fetch: Fetch, cache: bool| {
        Op::Read(Read::Fetch {
            path: at(path),
            key: key.to_vec(),
            fetch,
            cache,
        })
    };
    let is_empty = |path: &[&[u8]]| Op::Read(Read::IsEmptyTree { path: at(path) });
    let rows = |path: &[&[u8]], limit: Option<u16>| {
        let query = grovedb::SizedQuery::new(grovedb::Query::new_range_full(), limit, None);
        Op::Read(Read::Rows {
            query: Box::new(grovedb::PathQuery::new(at(path), query)),
            raw: true,
        })
    };
    let scope = |step: TransactionOp| Op::Transaction(step);
    let range = TreeRead::CommitmentRange { start: 0, limit: 8 };
    let append = Op::Batch(vec![BatchOp::Append {
        path: at(&[ROOT, tree]),
        entry: a_commitment(),
    }]);
    let ops = vec![
        insert(&[], ROOT, grovedb::Element::empty_tree()),
        Op::Commit,
        is_empty(&[ROOT, other]),
        has_raw(&[ROOT, other], b"key-0"),
        get(&[ROOT, other], b"key-0"),
        rows(&[ROOT], Some(16)),
        read(&[ROOT, other], TreeRead::DenseCount),
        read(&[ROOT, other], TreeRead::DenseRootHash),
        read(&[ROOT, other], TreeRead::DenseValue(2)),
        insert(&[ROOT], tree, commitment_tree()),
        scope(TransactionOp::BeginUndoScope),
        insert(
            &[ROOT, tree],
            record_key,
            item([0x68, 0xbb, 0xee, 0xdf, 0x60, 0x65]),
        ),
        insert(
            &[ROOT, tree],
            beside,
            item([0xa7, 0xff, 0x9e, 0x87, 0xe8, 0x43]),
        ),
        scope(TransactionOp::BeginUndoScope),
        delete(&[ROOT, tree], record_key),
        scope(TransactionOp::FinishUndoScope),
        scope(TransactionOp::FinishUndoScope),
        Op::Commit,
        delete(&[ROOT], tree),
        get(&[ROOT], tree),
        has_raw(&[ROOT], tree),
        fetch(&[ROOT], tree, Fetch::RawOptional, true),
        is_empty(&[ROOT, tree]),
        has_raw(&[ROOT, tree], record_key),
        get(&[ROOT, tree, record_key], b"below"),
        rows(&[ROOT], Some(16)),
        read(&[ROOT, tree], TreeRead::CommitmentAnchor),
        read(&[ROOT, tree], TreeRead::CommitmentValue(0)),
        read(&[ROOT, tree], range),
        insert(&[ROOT], tree, commitment_tree()),
        scope(TransactionOp::BeginUndoScope),
        insert(
            &[ROOT, tree],
            record_key,
            item([0x0a, 0xe1, 0xe3, 0xa0, 0x2a, 0x17]),
        ),
        scope(TransactionOp::BeginUndoScope),
        append,
        scope(TransactionOp::FinishUndoScope),
        read(&[ROOT, tree], TreeRead::CommitmentCount),
        read(&[ROOT, tree], TreeRead::CommitmentAnchor),
        read(&[ROOT, tree], TreeRead::CommitmentValue(0)),
        read(&[ROOT, tree], range),
        scope(TransactionOp::RollbackUndoScope),
        Op::Commit,
        has_raw(&[ROOT], tree),
        fetch(&[ROOT], tree, Fetch::Raw, false),
        fetch(&[ROOT], tree, Fetch::RawOptional, true),
        is_empty(&[ROOT, tree]),
        get(&[ROOT, tree], record_key),
        fetch(&[ROOT, tree], beside, Fetch::Raw, true),
        get(&[ROOT, tree, record_key], b"below"),
        rows(&[ROOT, tree], None),
        read(&[ROOT, tree], TreeRead::CommitmentCount),
        read(&[ROOT, tree], TreeRead::CommitmentAnchor),
    ];
    assert_eq!(ops.len(), 51);
    let grove_version = &GROVE_VERSIONS[1];
    assert_eq!(grove_version.protocol_version, 2);
    let case = Case::of(SEED, grove_version, ops);
    let candidate = keeping_nothing();
    let run = sound(&case, &candidate, "the fifty-one operations");
    assert_eq!(run.ended_at, None);
    assert_eq!(run.tally.steps as usize, case.ops.len());
    // The plain delete left a record on RocksDB: from there on the
    // case keeps a copy of it.
    assert_eq!(run.copied_at, Some(18));
    assert_eq!(run.reference_ended_at, None);
    // RocksDB alone answered the last read otherwise.
    let last = case.ops.len() - 1;
    let alone: Vec<usize> = run
        .against_the_copy_alone
        .iter()
        .map(|answer| answer.step)
        .collect();
    println!("FIFTY-ONE: RocksDB alone answered otherwise at {alone:?}");
    assert!(alone.contains(&last), "{alone:?}");
}

/// A tree that keeps flat records has a child tree, which holds an item,
/// under a key that the tree writes a record of its own under; the tree
/// is appended to until it writes that record, and is then removed by a
/// batch's plain delete. It is the shape of the rounds that the scene
/// has for a candidate that keeps nothing, with a tree of two kinds, on
/// grove versions 1 to 3, which take a child tree with its item by one
/// batch.
///
/// Every answer is the reference's. What the copy of the reference and
/// the candidate store under that key once the tree is gone is of a
/// family of its own, asked in a case whose scene has such trees: it is
/// passed over and counted, and the count is not zero as the engines
/// stand. This test is meant to fail on the day a change makes them
/// store the same there: the family is then taken out, and this test
/// with it. In a case that is not told of
/// such trees the same difference stops the run, as any other in what
/// is stored does.
///
/// What is stored is compared after every fourth write here: once while
/// the child tree stands, and next when the tree is gone. A comparison
/// between the two would look at the subtree under the key once, find
/// it alike, and not look there again.
#[test]
fn what_is_stored_under_a_key_that_a_record_took_is_counted_once_the_tree_is_gone() {
    use lignin_testkit::{
        diff::{flat_scene::ROOT, Part, OF_THE_COPY},
        workload::AppendEntry,
    };

    let at = |segments: &[&[u8]]| -> Path { segments.iter().map(|part| part.to_vec()).collect() };
    let put = |path: &[&[u8]], key: &[u8], element: grovedb::Element| BatchOp::InsertOrReplace {
        path: at(path),
        key: key.to_vec(),
        element,
    };
    let insert = |path: &[&[u8]], key: &[u8], element: grovedb::Element| {
        Op::Write(Write::Insert {
            path: at(path),
            key: key.to_vec(),
            element,
        })
    };
    let ran_every_fourth = |case: &Case, candidate: &Side<Candidate>| -> Run {
        let scratch = tempfile::tempdir().expect("a directory");
        std::thread::scope(|scope| {
            std::thread::Builder::new()
                .stack_size(STACK_BYTES)
                .spawn_scoped(scope, || {
                    run(
                        case,
                        &Side::<Reference>::of("RocksDB"),
                        candidate,
                        scratch.path(),
                        Stored::Every(4),
                        &|| false,
                    )
                })
                .expect("a thread")
                .join()
                .expect("the case runs")
        })
        .expect("the run")
    };
    // The third node of an MMR, which its second append writes, and the
    // key that a commitment tree keeps what it holds beside its entries
    // under.
    let third_node = ((1u64 << 63) | 2).to_be_bytes().to_vec();
    let mmr = |byte: u8| AppendEntry::Mmr(vec![byte; 40]);
    let commitment_tree = || grovedb::Element::empty_commitment_tree(2).expect("a chunk power");
    let rounds: Vec<(usize, grovedb::Element, Vec<u8>, Vec<AppendEntry>)> = vec![
        (
            1,
            grovedb::Element::empty_mmr_tree(),
            third_node,
            vec![mmr(1), mmr(2)],
        ),
        (
            2,
            commitment_tree(),
            b"__ct_data__".to_vec(),
            vec![a_commitment()],
        ),
        (
            3,
            commitment_tree(),
            b"__ct_data__".to_vec(),
            vec![a_commitment()],
        ),
    ];
    for (number, tree, key, appends) in rounds {
        let what = format!("the tree with a child under {key:?}, on {number}");
        let grove_version = &GROVE_VERSIONS[number - 1];
        let mut ops = vec![
            insert(&[], ROOT, grovedb::Element::empty_tree()),
            insert(&[ROOT], b"t", tree),
            Op::Batch(vec![
                put(&[ROOT, b"t"], &key, grovedb::Element::empty_tree()),
                put(
                    &[ROOT, b"t", &key],
                    b"below",
                    grovedb::Element::new_item(vec![7; 6]),
                ),
            ]),
            Op::Commit,
        ];
        ops.extend(appends.into_iter().map(|entry| {
            Op::Batch(vec![BatchOp::Append {
                path: at(&[ROOT, b"t"]),
                entry,
            }])
        }));
        let removed = ops.len();
        ops.extend([
            Op::Batch(vec![BatchOp::Delete {
                path: at(&[ROOT]),
                key: b"t".to_vec(),
            }]),
            Op::Commit,
        ]);
        let candidate = keeping_nothing();

        let told = Case {
            flat_under_record_keys: true,
            ..Case::of(SEED, grove_version, ops.clone())
        };
        let run = ran_every_fourth(&told, &candidate);
        if let Some(divergence) = &run.divergence {
            let report = divergence.report(&told, "RocksDB", candidate.name());
            panic!("{what}:\n{}", report.join("\n"));
        }
        assert_eq!((run.ended_at, &run.cut_short), (None, &None), "{what}");
        assert_eq!(run.tally.steps as usize, told.ops.len(), "{what}");
        assert!(
            run.failed_steps.is_empty(),
            "{what}: {:?}",
            run.failed_steps
        );
        assert_eq!(run.copied_at, Some(removed), "{what}");
        let families = run.tally.families;
        assert_eq!(families.stored_of(Family::UnderARecordKey), 1, "{what}");
        assert_eq!(families.answers_of(Family::UnderARecordKey), 0, "{what}");

        let untold = Case::of(SEED, grove_version, ops);
        let run = ran_every_fourth(&untold, &candidate);
        let found = run
            .divergence
            .as_ref()
            .expect("a divergence in what is stored");
        assert_eq!(found.parts, [Part::Stored], "{what}: {found:?}");
        assert!(found.step >= removed, "{what}: {found:?}");
        assert!(
            found.reference[0].starts_with(OF_THE_COPY),
            "{what}: {found:?}"
        );
        assert!(
            found.reference[0].contains("left behind"),
            "{what}: {found:?}"
        );
    }
}

/// A block writes over an item that the pages hold, the drain of
/// pending flat drops makes commits beside it, two for each tree with
/// an item, and the block commits. Where the writer that keeps nothing
/// hands over behind every commit, the transaction of the block does
/// nothing while those hand-overs are made. It is given the pages of
/// each, up to eight: behind the two hand-overs of one drop its commit
/// is taken as RocksDB takes it, whatever the run. Behind the ten of
/// five drops it read before more hand-overs than it has the pages of,
/// and the writer refuses its commit in its own words where RocksDB
/// takes it. In a run that sets the size of a hand-over the case ends
/// there, counted, with no divergence. With the same size and a side
/// that is not of such a run the refusal is a divergence, at that
/// commit and in those words. At the kit's own size no hand-over
/// comes between, and the commit is taken.
#[test]
fn a_commit_that_the_writer_refuses_over_hand_overs_ends_a_case_where_the_run_sets_the_size() {
    let words =
        "the transaction holds nodes that it read before more hand-overs than it has the pages of";
    let tree = || vec![b"a".to_vec()];
    let item = |value: &[u8]| {
        Op::Write(Write::Insert {
            path: tree(),
            key: b"x".to_vec(),
            element: grovedb::Element::new_item(value.to_vec()),
        })
    };
    // The case with `drops` trees that are dropped flat, each with an
    // item, in its first block.
    let case_of = |drops: u8| {
        let mut ops = vec![Op::Write(Write::Insert {
            path: Vec::new(),
            key: b"a".to_vec(),
            element: grovedb::Element::empty_tree(),
        })];
        for drop in 0..drops {
            ops.push(Op::Write(Write::Insert {
                path: tree(),
                key: vec![b'd', drop],
                element: grovedb::Element::empty_tree(),
            }));
            ops.push(Op::Write(Write::Insert {
                path: vec![b"a".to_vec(), vec![b'd', drop]],
                key: b"y".to_vec(),
                element: grovedb::Element::new_item(b"dropped with its tree".to_vec()),
            }));
        }
        ops.push(item(b"at first"));
        for drop in 0..drops {
            ops.push(Op::Write(Write::DropFlat {
                path: tree(),
                key: vec![b'd', drop],
            }));
        }
        ops.extend([
            Op::Commit,
            item(b"written over"),
            Op::FlushPendingDrops,
            Op::Commit,
        ]);
        let last = ops.len() - 1;
        (Case::of(SEED, GroveVersion::latest(), ops), last)
    };

    // One drop: two hand-overs beside the block, and its commit is
    // taken.
    let (case, last) = case_of(1);
    for sets_the_size in [true, false] {
        let side = keeping_nothing_handing_over(Some(1), true);
        let side = side.handing_over_at_a_set_size(sets_the_size);
        let run = sound(&case, &side, "two hand-overs beside the block");
        assert_eq!(run.tally.read_before_two_hand_overs, 0);
        assert_eq!(run.tally.steps as usize, last + 1);
    }

    // Five drops: ten hand-overs beside the block.
    let (case, last) = case_of(5);
    let sized = keeping_nothing_handing_over(Some(1), true);
    let run = sound(&case, &sized, "a run that sets the size");
    assert_eq!(run.tally.read_before_two_hand_overs, 1);
    assert_eq!(run.tally.steps as usize, last + 1);
    assert_eq!(run.ended_at, None);

    let unsized_run = keeping_nothing_handing_over(Some(1), true).handing_over_at_a_set_size(false);
    let run = ran_on(&case, &unsized_run);
    let divergence = run.divergence.expect("the refusal is a divergence");
    assert_eq!(divergence.step, last);
    assert!(
        says(&divergence.candidate, words),
        "{:?}",
        divergence.candidate
    );
    assert_eq!(run.tally.read_before_two_hand_overs, 0);

    let at_the_kits_size = keeping_nothing_handing_over(None, true);
    let run = sound(&case, &at_the_kits_size, "the kit's own size");
    assert_eq!(run.tally.read_before_two_hand_overs, 0);
    assert_eq!(run.tally.steps as usize, last + 1);
}
