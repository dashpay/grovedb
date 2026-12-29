//! The acceptance tests of the differential fuzzer (LigninDB task VER-01,
//! `lignin_testkit::diff`), for as long as a test may take:
//!
//! - **It finds a seeded one-byte cost bug within a bound of steps.** A
//!   defect is planted in the stand-in engine that charges one byte too
//!   many for one size of write and changes nothing else. The fuzzer has
//!   a number of steps to compare, and prints the time they took.
//! - **It is clean on the engines as they are.** The candidate answers a
//!   few dozen cases as the reference does.
//!
//! The run of an hour is the command's: `lignin-diff fuzz --duration 3600`.

// The fuzzer compares two engines through the `Engine` seam, which the
// engine the golden corpus is pinned to does not have (`build.rs`).
#![cfg(grovedb_engine_seam)]

use std::time::{Duration, Instant};

use grovedb_version::version::GROVE_VERSIONS;

use lignin_testkit::diff::{
    cli::SEEDED_FAULT, fuzz, Budget, Candidate, Fault, Part, Reference, Settings, Shape, Side,
    StandIn,
};

/// The most steps that a run compares before it reports a planted
/// defect: the steps of every case that its workers were given by then,
/// which is the case the defect is in up to its step and what the other
/// workers had compared of theirs. Three runs of each defect came to
/// 11,342 to 12,278 with four workers; one worker alone comes to the
/// cases before the one with the defect in full. The bound has room
/// for both.
const STEPS_TO_A_DEFECT: u64 = 40_000;

/// The cases a run is given to find a planted defect in: more than the
/// bound on its steps takes.
const CASES_TO_A_DEFECT: u64 = 64;

/// How many cases the candidate is given on each grove version.
const CASES_OF_A_VERSION: u64 = 8;

/// A directory for the databases, in the temporary directory, which
/// `TMPDIR` names.
fn scratch() -> tempfile::TempDir {
    tempfile::tempdir().expect("a directory")
}

fn settings(scratch: &tempfile::TempDir) -> Settings {
    Settings {
        scratch: scratch.path().to_path_buf(),
        ..Settings::default()
    }
}

/// The line of a step's values that holds its cost.
fn cost_of(lines: &[String]) -> &str {
    lines
        .iter()
        .find(|line| line.starts_with("cost "))
        .expect("a step has a cost")
}

/// The fields in which two cost lines differ: the name of each, and by how
/// much the candidate's number is above the reference's.
fn fields_apart(reference: &str, candidate: &str) -> Vec<(String, i128)> {
    let fields = |line: &str| -> Vec<(String, String)> {
        line.split_whitespace()
            .filter_map(|field| field.split_once('='))
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    };
    let (reference, candidate) = (fields(reference), fields(candidate));
    assert_eq!(reference.len(), candidate.len());
    reference
        .into_iter()
        .zip(candidate)
        .filter(|(was, is)| was != is)
        .map(|((name, was), (_, is))| {
            let number = |value: &str| value.parse::<i128>().unwrap_or(i128::MIN / 2);
            (name, number(&is) - number(&was))
        })
        .collect()
}

#[test]
fn a_seeded_one_byte_cost_bug_is_found_within_a_bound_of_steps() {
    // Two defects, each in about one write of 4,500: of the 185,138 writes
    // of one run of 240 cases, 40 added 71 bytes, and 41 loaded 413 bytes
    // for the records they delete without a cost, which are read to learn
    // what the deletes free.
    let faults = [
        (SEEDED_FAULT, "added"),
        (Fault::LoadedByte { when_loaded: 413 }, "loaded"),
    ];
    for (fault, field) in faults {
        let scratch = scratch();
        let started = Instant::now();
        let summary = fuzz(
            &Side::<Reference>::of("reference"),
            &StandIn::side(fault),
            &Settings {
                duration: None,
                cases: Some(CASES_TO_A_DEFECT),
                // The bound is on the steps to the defect, and the time
                // they take is printed. The shrinking after it takes
                // the time it takes.
                shrink: Some(Budget {
                    time: Duration::MAX,
                    ..Budget::default()
                }),
                ..settings(&scratch)
            },
            &mut |_| {},
        )
        .expect("the run");
        let finding = summary
            .finding
            .unwrap_or_else(|| panic!("{fault} was not found in {CASES_TO_A_DEFECT} cases"));
        assert_eq!(finding.not_shrunk, None);
        let shrunk = finding.shrunk.as_ref().expect("the stream is shrunk");
        println!(
            "{fault}: found after {:.1} s in case {} at step {} of {}; {} steps were compared \
             before it; shrunk to {} operations in {} runs and {:.1} s; {:.1} s in all",
            finding.after.as_secs_f64(),
            finding.index,
            finding.divergence.step,
            finding.case.ops.len(),
            summary.progress.tally.steps,
            shrunk.case.ops.len(),
            shrunk.runs,
            shrunk.took.as_secs_f64(),
            started.elapsed().as_secs_f64(),
        );
        let compared = summary.progress.tally.steps;
        assert!(
            compared <= STEPS_TO_A_DEFECT,
            "{fault}: after {compared} steps"
        );
        // A cost and nothing else: the root hash, the result and the proofs
        // of the step are the same. And of the cost one field, by one byte.
        for divergence in [&finding.divergence, &shrunk.divergence] {
            assert_eq!(divergence.parts, [Part::Cost]);
            let apart = fields_apart(
                cost_of(&divergence.reference),
                cost_of(&divergence.candidate),
            );
            assert_eq!(apart, [(field.to_string(), 1)]);
        }
        // And the stream is shrunk to the few operations that show it.
        assert!(shrunk.reproduced && shrunk.minimal);
        assert!(shrunk.case.ops.len() <= 16, "{:?}", shrunk.case.ops);
        assert!(shrunk.case.ops.len() <= finding.divergence.step + 1);
    }
}

#[test]
fn the_candidate_answers_as_the_reference_does() {
    let scratch = scratch();
    let (mut cases, mut steps, mut proofs, mut walks) = (0, 0, 0, 0);
    // A run of each grove version by itself, so that a case it reports is
    // the case `lignin-diff case --seed SEED --grove-version N` runs again.
    for number in 1..=GROVE_VERSIONS.len() {
        let mut shape = Shape::default()
            .for_grove_version(number as u32)
            .expect("a grove version");
        // GroveDB asserts in a debug build what a tree made again at a
        // dropped path before the drain of its drop breaks, and the
        // reference panics there: a debug run on a grove version with
        // flat drops keeps the contract of their caller (D-348, D-352).
        shape.keeps_the_drop_contract = cfg!(debug_assertions) && number >= 4;
        let summary = fuzz(
            &Side::<Reference>::of("reference"),
            &Side::<Candidate>::of("candidate"),
            &Settings {
                cases: Some(CASES_OF_A_VERSION),
                shape,
                ..settings(&scratch)
            },
            &mut |_| {},
        )
        .expect("the run");
        let tally = summary.progress.tally;
        println!(
            "grove version {number}: {} cases, {} steps, {} operations failed alike, {} proofs, \
             {} comparisons of {} stored records, {} cases cut short, in {:.1} s",
            summary.progress.cases,
            tally.steps,
            tally.failed,
            tally.proofs,
            tally.walks,
            tally.records,
            tally.cut_short,
            summary.progress.elapsed.as_secs_f64()
        );
        if let Some(finding) = &summary.finding {
            let shrunk = finding.shrunk.as_ref().map_or_else(
                || format!("not shrunk: {:?}", finding.not_shrunk),
                |shrunk| {
                    let ops: Vec<String> = (shrunk.case.ops.iter().enumerate())
                        .map(|(at, op)| format!("  {at}: {op:?}"))
                        .collect();
                    format!(
                        "shrunk to {} operations:\n{}\n{}",
                        ops.len(),
                        ops.join("\n"),
                        shrunk
                            .divergence
                            .report(&shrunk.case, "reference", "candidate")
                            .join("\n")
                    )
                },
            );
            panic!(
                "the engines differ on grove version {number} in case {} (lignin-diff case --seed \
                 {:#x} --grove-version {number}):\n{}\n{shrunk}",
                finding.index,
                finding.case.seed,
                finding
                    .divergence
                    .report(&finding.case, "reference", "candidate")
                    .join("\n")
            );
        }
        assert_eq!(summary.progress.cases, CASES_OF_A_VERSION);
        assert_eq!(summary.first_cut_short, None);
        // Every case that ended at an answer of a family is listed by its
        // seed, whatever the family.
        let listed = summary
            .apart
            .iter()
            .filter(|(family, ..)| family.ends_a_case());
        assert_eq!(listed.count() as u64, tally.ended, "grove version {number}");
        cases += summary.progress.cases;
        steps += tally.steps;
        proofs += tally.proofs;
        walks += tally.walks;
    }
    assert!(steps > 15_000, "{steps} steps");
    assert!(proofs > 500, "{proofs} proofs");
    assert!(walks > cases, "{walks} walks");
}

/// Two cases the fuzzer reported on grove version 4, in which a batch
/// moves a tree to the path a private-document store was moved away from,
/// or the other way round. RocksDB keeps the nodes of a Merk and the
/// records of such a store in one column of a subtree, so the walk of what
/// is stored saw the tree that lives at the path a second time, as
/// records left behind under the other kind of data, and LigninDB, which
/// keeps the two apart, showed none. The walk lists such a record once
/// (`diff::state`, "One column shown twice"), and the engines answer and
/// store these cases alike to their last operation, with no record
/// passed over for a named open difference. In each a batch that moves
/// is taken by both engines.
///
/// The rule of the walk is held by the tests of `diff::state`. This holds
/// that the two cases, as their seeds generate them, run alike to their
/// end.
#[test]
fn two_cases_reported_for_a_column_shown_twice_run_alike_to_their_end() {
    use lignin_testkit::{
        diff::{run, Case, Stored},
        golden::run::STACK_BYTES,
    };

    let scratch = scratch();
    let mut shape = Shape::default()
        .for_grove_version(4)
        .expect("a grove version");
    shape.keeps_the_put_contract = false;
    shape.scoped = 0;
    for seed in [0x6eb9_0601_2079_bb8a_u64, 0x1aeb_7a21_f504_221b] {
        let case = Case::generate(seed, &shape);
        let moves = |op: &lignin_testkit::workload::Op| {
            op.batch_ops()
                .any(|op| matches!(op, lignin_testkit::workload::BatchOp::Move { .. }))
        };
        assert!(case.ops.iter().any(moves), "the case of {seed:#x} moves");
        let ran = std::thread::scope(|scope| {
            std::thread::Builder::new()
                .stack_size(STACK_BYTES)
                .spawn_scoped(scope, || {
                    run(
                        &case,
                        &Side::<Reference>::of("RocksDB"),
                        &Side::<Candidate>::of("LigninDB"),
                        scratch.path(),
                        Stored::Every(1),
                        &|| false,
                    )
                })
                .expect("a thread")
                .join()
                .expect("the case runs")
        })
        .expect("the run");
        if let Some(divergence) = &ran.divergence {
            panic!(
                "the case of {seed:#x}:\n{}",
                divergence.report(&case, "RocksDB", "LigninDB").join("\n")
            );
        }
        assert_eq!((ran.cut_short, ran.ended_at), (None, None), "{seed:#x}");
        assert_eq!(ran.tally.steps, case.ops.len() as u64, "{seed:#x}");
        assert!(ran.tally.walks > 1, "{seed:#x}");
        let taken = |step: &usize| moves(&case.ops[*step]) && !ran.failed_steps.contains(step);
        let taken = (0..case.ops.len()).filter(taken).count();
        assert!(taken > 0, "{seed:#x}: no batch that moves was taken");
        let families = ran.tally.families;
        let passed_over = (families.stored_differences(), families.answer_differences());
        assert_eq!(passed_over, (0, 0), "{seed:#x}: {:?}", families.lines());
    }
}

/// A case the fuzzer reported on grove version 4: a tree is made again at
/// the path of a tree that was dropped flat while the record of the drop
/// is pending, and a query of the new tree with no subquery reads the old
/// tree's elements on RocksDB, which keeps them until the drain, and the
/// new tree's alone on LigninDB. It is the open difference of a dropped
/// tree until its drain. LigninDB answers as the copy of RocksDB that
/// has lost what the drop took, so the answer is counted for the
/// family, with what RocksDB returned, the new tree's element and three
/// of the old tree, beside what LigninDB returned, the new tree's
/// element alone; and the case goes on to its end.
#[test]
fn a_tree_made_again_before_the_drain_of_its_flat_drop_is_counted_and_the_case_goes_on() {
    use lignin_testkit::{
        diff::{run, Case, Divergence, Family, Part, Stored},
        golden::run::STACK_BYTES,
        workload::{Op, Read},
    };

    let scratch = scratch();
    let mut shape = Shape::default()
        .for_grove_version(4)
        .expect("a grove version");
    shape.scenes = 0;
    shape.keeps_the_put_contract = false;
    shape.scoped = 0;
    let case = Case::generate(0x9c66_50fd_c2d8_568e, &shape);
    let ran = std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(STACK_BYTES)
            .spawn_scoped(scope, || {
                run(
                    &case,
                    &Side::<Reference>::of("RocksDB"),
                    &Side::<Candidate>::of("LigninDB"),
                    scratch.path(),
                    Stored::Every(32),
                    &|| false,
                )
            })
            .expect("a thread")
            .join()
            .expect("the case runs")
    })
    .expect("the run");
    if let Some(divergence) = &ran.divergence {
        panic!(
            "{}",
            divergence.report(&case, "RocksDB", "LigninDB").join("\n")
        );
    }
    assert_eq!((ran.ended_at, &ran.cut_short), (None, &None));
    assert_eq!(ran.tally.steps as usize, case.ops.len());
    assert!(ran.tally.judged.against_the_copy > 0);
    let of_the_family = |answer: &&Divergence| answer.family == Some(Family::DroppedTree);
    let ended = ran.against_the_copy_alone.iter().find(of_the_family);
    let ended = ended.expect("the answer that RocksDB alone gave otherwise");
    let Op::Read(Read::Query(query)) = &case.ops[ended.step] else {
        panic!(
            "RocksDB alone answered {:?} otherwise",
            case.ops[ended.step]
        );
    };
    assert!(query.subquery_path.is_none() && !query.subquery_all);
    assert!(ended.parts.contains(&Part::Result), "{ended:?}");
    assert_eq!(ended.step, 113, "{ended:?}");
    let remade: [&[u8]; 2] = [b"drops", b"round-1:provable-count-provable-sum"];
    assert_eq!(query.path, remade);
    // The rows an engine returned, each with its path, its key and the
    // bytes of its element: the element of the new tree, and on RocksDB
    // the three of the old one after it.
    let rows = |lines: &[String]| -> Vec<String> {
        let rows = lines.iter().filter(|line| line.starts_with("row "));
        rows.cloned().collect()
    };
    let hex = |bytes: &[u8]| -> String { bytes.iter().map(|byte| format!("{byte:02x}")).collect() };
    let row = |key: &[u8], element: &str| {
        let (above, tree) = (hex(remade[0]), hex(remade[1]));
        format!("row {above}/{tree} {} {element}", hex(key))
    };
    let again = row(b"again", "0008f9de85776181375e00");
    let kept = [
        row(b"r0", "03fc000e9f0900"),
        row(b"r1", "03fc00093b0000"),
        row(b"r2", "03fc000d44a400"),
    ];
    assert_eq!(rows(&ended.reference)[0], again);
    assert_eq!(rows(&ended.reference)[1..], kept);
    assert_eq!(rows(&ended.candidate), [again]);
    let families = ran.tally.families;
    assert_eq!(families.answers_of(Family::DroppedTree), 1);
    assert_eq!(families.answer_seed[2], Some(case.seed));
}

/// A tree is dropped flat and the drop committed. The next block makes
/// the tree again at the dropped path and writes into it, and a drain is
/// called before the block commits. RocksDB answers the block's commit
/// with a conflict and LigninDB takes it, on grove versions 4 and 5. No
/// rule of the fuzzer holds a difference at a commit: the run ends there
/// as a divergence in the error and the root hash, and no answer is
/// counted for a family. The same on those two versions with the tree
/// made again and dropped flat a second time before any drain. Grove
/// versions 1 to 3 have no flat drop: both engines refuse it, and the
/// case with the one drop runs to its end.
///
/// With the drain after the block's commit, and with a block that puts
/// the tree's element and writes nothing into the tree, the case runs
/// to its end on grove versions 4 and 5 with no step that fails and no
/// divergence.
#[test]
fn a_commit_that_rocksdb_refuses_after_a_drain_beside_a_tree_made_again_ends_the_run() {
    use lignin_testkit::{
        diff::Case,
        workload::{BatchOp, Op, Read, Write},
    };

    let path = |segments: &[&[u8]]| -> Vec<Vec<u8>> {
        segments.iter().map(|segment| segment.to_vec()).collect()
    };
    let only = |at: &[&[u8]], key: &[u8], element: grovedb::Element| BatchOp::InsertOnly {
        path: path(at),
        key: key.to_vec(),
        element,
    };
    let tree = grovedb::Element::empty_tree;
    let item = || grovedb::Element::new_item(vec![7; 8]);
    let made = || {
        Op::Batch(vec![
            only(&[b"a"], b"t", tree()),
            only(&[b"a", b"t"], b"k", item()),
        ])
    };
    let read = || {
        Op::Read(Read::Get {
            path: path(&[b"a", b"t"]),
            key: b"k".to_vec(),
        })
    };
    let dropped = [
        Op::Write(Write::Insert {
            path: Vec::new(),
            key: b"a".to_vec(),
            element: tree(),
        }),
        made(),
        Op::Write(Write::DropFlat {
            path: path(&[b"a"]),
            key: b"t".to_vec(),
        }),
        Op::Commit,
    ];
    const DROP: usize = 2;
    const COMMIT: usize = 6;
    let beside = [made(), Op::FlushPendingDrops, Op::Commit, read()];
    let after = [
        made(),
        Op::Commit,
        Op::FlushPendingDrops,
        read(),
        Op::Commit,
    ];
    let element_alone = [
        Op::Batch(vec![only(&[b"a"], b"t", tree())]),
        Op::FlushPendingDrops,
        Op::Commit,
        Op::Read(Read::IsEmptyTree {
            path: path(&[b"a", b"t"]),
        }),
    ];
    let failed = |lines: &[String]| {
        let mut failed = lines.iter().filter(|line| line.starts_with("failed "));
        failed.next().cloned()
    };
    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        let again = [made(), dropped[DROP].clone(), Op::Commit];
        let once: Vec<Op> = dropped.iter().chain(&beside).cloned().collect();
        let twice: Vec<Op> = (dropped.iter().chain(&again).chain(&beside))
            .cloned()
            .collect();
        if number < 4 {
            let case = Case::of(43, grove_version, once);
            let run = ran(&case);
            if let Some(divergence) = &run.divergence {
                let report = divergence.report(&case, "RocksDB", "LigninDB");
                panic!("grove version {number}:\n{}", report.join("\n"));
            }
            assert_eq!(run.failed_steps, [DROP], "grove version {number}");
            assert_eq!(run.ended_at, None, "grove version {number}");
            assert_eq!(run.tally.steps as usize, case.ops.len(), "{number}");
            assert_eq!(run.tally.families.answers, [0; 21], "{number}");
            continue;
        }
        for (what, ops, commit) in [
            ("dropped once", once, COMMIT),
            ("dropped twice", twice, COMMIT + again.len()),
        ] {
            let case = Case::of(43, grove_version, ops);
            let run = ran(&case);
            assert_eq!(case.ops[commit], Op::Commit);
            assert_eq!(run.ended_at, None, "{what} on grove version {number}");
            let divergence = run.divergence.as_ref().expect("the commit");
            assert_eq!(divergence.step, commit, "{what} on {number}");
            assert_eq!(
                divergence.parts,
                [Part::Error, Part::RootHash],
                "{what} on {number}"
            );
            let conflict = Some("failed Commit::Conflict".to_string());
            assert_eq!(failed(&divergence.reference), conflict, "{divergence:?}");
            assert_eq!(failed(&divergence.candidate), None, "{divergence:?}");
            assert!(run.failed_steps.is_empty(), "{:?}", run.failed_steps);
            assert_eq!(run.tally.families.answers, [0; 21], "{what} on {number}");
            println!(
                "grove version {number}, {what}: the commit differs in {:?}\n  RocksDB: {:?}\n  LigninDB: {:?}",
                divergence.parts, divergence.reference, divergence.candidate
            );
        }

        for (what, block) in [
            ("the drain after", &after[..]),
            ("the element alone", &element_alone[..]),
        ] {
            let ops: Vec<Op> = dropped.iter().chain(block).cloned().collect();
            let case = Case::of(44, grove_version, ops);
            let run = ran(&case);
            if let Some(divergence) = &run.divergence {
                let report = divergence.report(&case, "RocksDB", "LigninDB");
                panic!("{what} on grove version {number}:\n{}", report.join("\n"));
            }
            assert_eq!(run.ended_at, None, "{what} on grove version {number}");
            assert_eq!(
                run.tally.steps as usize,
                case.ops.len(),
                "{what} on {number}"
            );
            assert!(
                run.failed_steps.is_empty(),
                "{what}: {:?}",
                run.failed_steps
            );
            assert_eq!(run.tally.families.answers, [0; 21], "{what} on {number}");
        }
    }
}

/// Three sum trees under a sum-indexed tree, whose sums are in range
/// together and out of range without the negative one, and then the
/// dedicated insert of an empty sum tree over the negative one, which
/// both engines refuse with the same answer on every grove version. The
/// insert removed what the tree held before its put was refused:
/// RocksDB keeps the removal in the block, with the old element over a
/// subtree that holds nothing, and LigninDB rolls it back and keeps the
/// tree. The case ends at the insert, counted, and is no divergence,
/// also where the next operation rolls the block back or gives it up.
///
/// The same insert over the tree with the small sum fails on neither
/// engine and replaces the tree: the one step that fails afterwards, on
/// both, is the read of what the tree held. The case runs to its end
/// with no step of the family.
#[test]
fn a_dedicated_insert_refused_after_its_removal_ends_the_case() {
    use lignin_testkit::{
        diff::{Case, Family},
        workload::{IndexedTree, Op, Read, TransactionOp, Write},
    };

    let path = |segments: &[&[u8]]| -> Vec<Vec<u8>> {
        segments.iter().map(|segment| segment.to_vec()).collect()
    };
    let insert = |at: &[&[u8]], key: &[u8], element: grovedb::Element| {
        Op::Write(Write::Insert {
            path: path(at),
            key: key.to_vec(),
            element,
        })
    };
    let dedicated = |key: &[u8]| {
        Op::Write(Write::IndexedInsert {
            path: path(&[b"indexed", b"by"]),
            key: key.to_vec(),
            element: grovedb::Element::empty_sum_tree(),
            tree: IndexedTree::Sum,
        })
    };
    let held = |key: &[u8]| {
        Op::Read(Read::Get {
            path: path(&[b"indexed", b"by", key]),
            key: b"n".to_vec(),
        })
    };
    let mut made = vec![
        insert(&[], b"indexed", grovedb::Element::empty_tree()),
        insert(
            &[b"indexed"],
            b"by",
            grovedb::Element::empty_provable_sum_indexed_tree(),
        ),
    ];
    let sums: [(&[u8], i64); 3] = [(b"g", -10), (b"a", i64::MAX - 5), (b"z", 8)];
    for (key, sum) in sums {
        made.push(dedicated(key));
        let item = grovedb::Element::new_sum_item(sum);
        made.push(insert(&[b"indexed", b"by", key], b"n", item));
    }
    made.push(Op::Commit);
    let refused = made.len();
    let after = [held(b"g"), Op::Commit, held(b"g"), held(b"z")];
    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        // Not given up: the case ends at the insert.
        let mut ops = made.clone();
        ops.push(dedicated(b"g"));
        ops.extend(after.iter().cloned());
        let case = Case::of(47, grove_version, ops);
        let run = ran(&case);
        if let Some(divergence) = &run.divergence {
            let report = divergence.report(&case, "RocksDB", "LigninDB");
            panic!("grove version {number}:\n{}", report.join("\n"));
        }
        assert_eq!(
            run.ended_at,
            Some(Family::SweptByARefusedInsert),
            "{number}"
        );
        let ended = run.ended_with.as_ref().expect("the answers it ended with");
        assert_eq!(ended.step, refused, "grove version {number}");
        assert_eq!(run.tally.steps as usize, refused + 1, "{number}");
        assert_eq!(ended.parts, [Part::Stored], "{ended:?}");
        // Both refused, with the same answer.
        assert_eq!(ended.reference, ended.candidate, "grove version {number}");
        let failed = ended
            .reference
            .iter()
            .find(|line| line.starts_with("failed "));
        println!("grove version {number}: {:?}", ended.reference);
        assert!(failed.is_some(), "{ended:?}");
        let families = run.tally.families;
        assert_eq!(families.histories[11], 1, "grove version {number}");
        assert_eq!(families.answers[11], 1, "grove version {number}");
        assert_eq!(families.answer_seed[11], Some(case.seed));
        assert_eq!(families.stored[11], 0, "grove version {number}");
        // The refusal is a common failure of the two engines.
        assert_eq!(run.failed_steps, [refused], "grove version {number}");
        assert_eq!(run.tally.failed, 1, "grove version {number}");

        // Given up by the next operation: the case ends at the insert
        // all the same.
        for end in [TransactionOp::Rollback, TransactionOp::Abandon] {
            let mut ops = made.clone();
            ops.extend([dedicated(b"g"), Op::Transaction(end.clone())]);
            ops.extend(after.iter().cloned());
            let case = Case::of(48, grove_version, ops);
            let run = ran(&case);
            if let Some(divergence) = &run.divergence {
                let report = divergence.report(&case, "RocksDB", "LigninDB");
                panic!("{end:?} on grove version {number}:\n{}", report.join("\n"));
            }
            let family = Some(Family::SweptByARefusedInsert);
            assert_eq!(run.ended_at, family, "{end:?} on {number}");
            assert_eq!(run.tally.steps as usize, refused + 1, "{end:?} on {number}");
            assert_eq!(run.failed_steps, [refused], "{end:?} on {number}");
            let families = run.tally.families;
            assert_eq!(families.histories[11], 1, "{end:?} on {number}");
            assert_eq!(families.answers[11], 1, "{end:?} on {number}");
            assert_eq!(families.stored[11], 0, "{end:?} on {number}");
        }

        // The insert over the tree with the small sum fails on neither:
        // the last read, of what that tree held, is the one failure.
        let mut ops = made.clone();
        ops.push(dedicated(b"z"));
        ops.extend(after.iter().cloned());
        let case = Case::of(49, grove_version, ops);
        let run = ran(&case);
        if let Some(divergence) = &run.divergence {
            let report = divergence.report(&case, "RocksDB", "LigninDB");
            panic!("made on grove version {number}:\n{}", report.join("\n"));
        }
        assert_eq!(run.ended_at, None, "made on grove version {number}");
        assert_eq!(run.tally.steps as usize, case.ops.len(), "{number}");
        assert_eq!(case.ops[refused + after.len()], held(b"z"));
        assert_eq!(run.failed_steps, [refused + after.len()], "{number}");
        assert_eq!(run.tally.families.histories[11], 0, "made on {number}");
    }
}

/// Two cases the fuzzer reported on grove versions 2 and 3: a batch puts
/// an empty indexed tree at a key that holds an indexed tree with a row,
/// which RocksDB takes and LigninDB refuses as not supported, since those
/// grove versions leave the rows of the old tree where they are. It is
/// the open difference of an indexed tree over an indexed tree: each case
/// ends at that answer, counted for the family, and is no divergence.
#[test]
fn an_indexed_tree_over_an_indexed_tree_ends_the_case_for_its_family() {
    use lignin_testkit::{
        diff::{run, Case, Family, Part, Stored},
        golden::run::STACK_BYTES,
    };

    let scratch = scratch();
    for (version, seed, at) in [
        (2, 0x837d_de9f_e613_4f53_u64, 234),
        (3, 0xfe7c_8837_0e0d_d536, 319),
    ] {
        let mut shape = Shape::default()
            .for_grove_version(version)
            .expect("a grove version");
        shape.keeps_the_put_contract = false;
        shape.scoped = 0;
        let case = Case::generate(seed, &shape);
        let ran = std::thread::scope(|scope| {
            std::thread::Builder::new()
                .stack_size(STACK_BYTES)
                .spawn_scoped(scope, || {
                    run(
                        &case,
                        &Side::<Reference>::of("RocksDB"),
                        &Side::<Candidate>::of("LigninDB"),
                        scratch.path(),
                        Stored::Every(32),
                        &|| false,
                    )
                })
                .expect("a thread")
                .join()
                .expect("the case runs")
        })
        .expect("the run");
        if let Some(divergence) = &ran.divergence {
            panic!(
                "the case of {seed:#x}:\n{}",
                divergence.report(&case, "RocksDB", "LigninDB").join("\n")
            );
        }
        assert_eq!(ran.ended_at, Some(Family::IndexedOverIndexed), "{seed:#x}");
        assert_eq!(ran.tally.steps, at + 1, "{seed:#x}");
        let ended = ran.ended_with.as_ref().expect("the answers it ended with");
        assert_eq!(ended.step as u64, at, "{seed:#x}");
        assert!(ended.parts.contains(&Part::Error), "{seed:#x}: {ended:?}");
        // RocksDB took the batch, and LigninDB refused it.
        let failed = |lines: &[String]| {
            let mut failed = lines.iter().filter(|line| line.starts_with("failed "));
            failed.next().cloned()
        };
        let rooted = |line: &String| line.starts_with("root ");
        assert_eq!(failed(&ended.reference), None, "{seed:#x}: {ended:?}");
        assert!(ended.reference.iter().any(rooted), "{seed:#x}: {ended:?}");
        let refused = Some("failed NotSupported".to_string());
        assert_eq!(failed(&ended.candidate), refused, "{seed:#x}: {ended:?}");
        let families = ran.tally.families;
        assert_eq!(families.answers[3], 1, "{seed:#x}");
        assert_eq!(families.answer_seed[3], Some(seed));
        assert_eq!(families.histories[3], 1, "{seed:#x}");
    }
}

#[test]
fn the_fields_of_two_cost_lines_are_compared() {
    let cost = "cost seeks=3 loaded=120 added=185 replaced=40 removed=- hashes=7 sinsemilla=0";
    let more = "cost seeks=3 loaded=120 added=186 replaced=40 removed=- hashes=7 sinsemilla=0";
    let two = "cost seeks=3 loaded=119 added=186 replaced=40 removed=9 hashes=7 sinsemilla=0";
    assert_eq!(fields_apart(cost, more), [("added".to_string(), 1)]);
    assert_eq!(fields_apart(cost, cost), []);
    let apart = fields_apart(cost, two);
    assert_eq!(apart.len(), 3);
    assert_eq!(
        apart[..2],
        [("loaded".to_string(), -1), ("added".to_string(), 1)]
    );
    assert_eq!(apart[2].0, "removed");
    assert_eq!(cost_of(&["root 00".to_string(), cost.to_string()]), cost);
}

/// A case the fuzzer reported on grove version 5: a commitment tree is
/// dropped flat and made again by a repeated batch before the drain of
/// its drop, which skips its record, and a raw query of the tree above
/// with no subquery returns it. A proof binds such a tree to its own
/// records, where RocksDB reads those it kept of the dropped tree.
///
/// In a release build RocksDB's proof is refused by its own verifier,
/// LigninDB's verifies and gives the rows both returned, and the case
/// ends there, counted apart (D-348). In a debug build GroveDB's
/// assertion fails on RocksDB and the reference panics, which is a
/// divergence of the run; with the switch that keeps the contract of a
/// flat drop's caller the tree is not made again, and the case of the
/// seed has no divergence.
#[test]
fn a_proof_of_a_tree_made_again_before_the_drain_ends_the_case_counted_apart() {
    use lignin_testkit::{
        diff::{run, Case, Family, Part, Stored},
        golden::run::STACK_BYTES,
        workload::{Op, Read},
    };

    let scratch = scratch();
    let on_both = |case: &Case| {
        std::thread::scope(|scope| {
            std::thread::Builder::new()
                .stack_size(STACK_BYTES)
                .spawn_scoped(scope, || {
                    run(
                        case,
                        &Side::<Reference>::of("RocksDB"),
                        &Side::<Candidate>::of("LigninDB"),
                        scratch.path(),
                        Stored::Every(32),
                        &|| false,
                    )
                })
                .expect("a thread")
                .join()
                .expect("the case runs")
        })
        .expect("the run")
    };
    let mut shape = Shape::default()
        .for_grove_version(5)
        .expect("a grove version");
    shape.keeps_the_put_contract = false;
    shape.scoped = 0;
    let seed = 0x3d7d_3d53_98d4_88dc;
    let case = Case::generate(seed, &shape);
    let ran = on_both(&case);
    let step = 1552;
    let Op::Read(Read::Query(query)) = &case.ops[step] else {
        panic!("step {step} is {:?}", case.ops[step]);
    };
    let above: [&[u8]; 1] = [b"drops"];
    assert_eq!(query.path, above);
    assert!(query.raw && query.subquery_path.is_none() && !query.subquery_all);
    let hex = |bytes: &[u8]| -> String { bytes.iter().map(|byte| format!("{byte:02x}")).collect() };
    let made_again = hex(b"round-0:commitment");
    let has = |lines: &[String], text: &str| lines.iter().any(|line| line.contains(text));

    if cfg!(debug_assertions) {
        // The reference panics at GroveDB's assertion for that tree: a
        // divergence, of no family.
        let divergence = ran.divergence.as_ref().expect("a divergence");
        assert_eq!(divergence.step, step);
        assert_eq!(divergence.parts, [Part::Panic]);
        let origin = "/operations/proof/bind_terminal_non_merk_tree/";
        let asserted = format!("non-Merk tree at key {made_again} has state root ");
        let panicked = |line: &String| line.contains(origin) && line.contains(&asserted);
        assert!(divergence.reference.iter().any(panicked), "{divergence:?}");
        assert_eq!(ran.ended_at, None);
        assert_eq!(ran.tally.families.answers, [0; 21]);

        // With the contract kept, the case of the seed has no divergence.
        let mut keeping = shape.clone();
        keeping.keeps_the_drop_contract = true;
        let kept = Case::generate(seed, &keeping);
        assert!(kept.ops.len() < case.ops.len());
        let ran = on_both(&kept);
        if let Some(divergence) = &ran.divergence {
            panic!(
                "{}",
                divergence.report(&kept, "RocksDB", "LigninDB").join("\n")
            );
        }
        assert_eq!(ran.cut_short, None);
        assert_ne!(ran.ended_at, Some(Family::DroppedTreeProof));
        return;
    }

    if let Some(divergence) = &ran.divergence {
        panic!(
            "{}",
            divergence.report(&case, "RocksDB", "LigninDB").join("\n")
        );
    }
    let ended = ran.ended_with.as_ref().expect("the answers it ended with");
    assert_eq!(ended.step, step, "{ended:?}");
    assert_eq!(ended.parts, [Part::Proof]);
    // LigninDB returned the tree that was made again, its proof verifies,
    // RocksDB's is refused, and both returned the same rows.
    let row = format!("row {} {made_again} ", hex(b"drops"));
    let returned = |line: &String| line.starts_with(&row);
    assert!(ended.candidate.iter().any(returned), "{ended:?}");
    assert!(has(&ended.candidate, "verification verified"), "{ended:?}");
    assert!(has(&ended.reference, "verification refused"), "{ended:?}");
    let rows = |lines: &[String]| -> Vec<String> {
        let rows = lines.iter().filter(|line| line.starts_with("row "));
        rows.cloned().collect()
    };
    assert_eq!(rows(&ended.reference), rows(&ended.candidate));
    assert_eq!(ran.ended_at, Some(Family::DroppedTreeProof));
    let families = ran.tally.families;
    assert_eq!(
        families.answers,
        [0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
    );
    assert_eq!(families.answer_seed[4], Some(case.seed));
}

/// A case the fuzzer reported on grove version 4: a batch of inserts that
/// their caller knows not to replace, repeated by the fuzzer, puts an
/// empty indexed tree at a key where an indexed tree with rows stands.
/// GroveDB reads no old element for such an insert and removes no row,
/// so RocksDB takes the batch, and LigninDB refuses it as not supported.
/// It is the open difference of an indexed tree over an indexed tree by
/// an insert known not to replace: the case ends at that answer, counted
/// apart, and is no divergence (D-354).
#[test]
fn an_insert_known_not_to_replace_over_an_indexed_tree_ends_the_case_counted_apart() {
    use lignin_testkit::{
        diff::{run, Case, Family, Part, Stored},
        golden::run::STACK_BYTES,
        workload::{BatchOp, Op},
    };

    let scratch = scratch();
    let mut shape = Shape::default()
        .for_grove_version(4)
        .expect("a grove version");
    shape.keeps_the_put_contract = false;
    shape.scoped = 0;
    let seed = 0xb444_9622_848f_067e;
    let case = Case::generate(seed, &shape);
    let ran = std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(STACK_BYTES)
            .spawn_scoped(scope, || {
                run(
                    &case,
                    &Side::<Reference>::of("RocksDB"),
                    &Side::<Candidate>::of("LigninDB"),
                    scratch.path(),
                    Stored::Every(32),
                    &|| false,
                )
            })
            .expect("a thread")
            .join()
            .expect("the case runs")
    })
    .expect("the run");
    if let Some(divergence) = &ran.divergence {
        panic!(
            "{}",
            divergence.report(&case, "RocksDB", "LigninDB").join("\n")
        );
    }
    assert_eq!(ran.ended_at, Some(Family::InsertOnlyOverIndexed));
    let ended = ran.ended_with.as_ref().expect("the answers it ended with");
    assert_eq!(ended.step, 628, "{ended:?}");
    // The batch lists an insert known not to replace of an indexed tree
    // under the key `tag`.
    let Op::Batch(ops) = &case.ops[ended.step] else {
        panic!("the case ended at {:?}", case.ops[ended.step]);
    };
    let puts_the_tree = |op: &BatchOp| {
        matches!(op, BatchOp::InsertOnly { key, element, .. }
            if key.as_slice() == b"tag" && element.is_indexed_tree())
    };
    assert!(ops.iter().any(puts_the_tree), "{ops:?}");
    // RocksDB took the batch, and LigninDB refused it in the words of
    // that refusal for that key.
    assert!(ended.parts.contains(&Part::Error), "{ended:?}");
    let failed = |lines: &[String]| {
        let mut failed = lines.iter().filter(|line| line.starts_with("failed "));
        failed.next().cloned()
    };
    assert_eq!(failed(&ended.reference), None, "{ended:?}");
    assert!(ended.reference.iter().any(|line| line.starts_with("root ")));
    let refused = Some("failed NotSupported".to_string());
    assert_eq!(failed(&ended.candidate), refused, "{ended:?}");
    let words = "# failed: not supported: lignindb: an empty indexed tree written under the key \
                 746167 over an indexed tree, a secondary of which holds rows that the batch does \
                 not remove";
    assert!(
        ended.candidate.iter().any(|line| line == words),
        "{ended:?}"
    );
    let families = ran.tally.families;
    assert_eq!(
        families.answers,
        [0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
    );
    assert_eq!(families.histories[5], 1);
    assert_eq!(families.answer_seed[5], Some(seed));
}

/// Runs `case` on RocksDB and on LigninDB, with what they store compared
/// after every write.
fn ran(case: &lignin_testkit::diff::Case) -> lignin_testkit::diff::Run {
    use lignin_testkit::{
        diff::{run, Stored},
        golden::run::STACK_BYTES,
    };

    let scratch = scratch();
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(STACK_BYTES)
            .spawn_scoped(scope, || {
                run(
                    case,
                    &Side::<Reference>::of("RocksDB"),
                    &Side::<Candidate>::of("LigninDB"),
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

/// A tree that holds an element is removed by a batch's plain delete,
/// which RocksDB keeps the records of and LigninDB does not.
///
/// The records that differ are passed over and counted, and so is a
/// read of the old key under the tree's path, which ends no case. The
/// delete, the tree made again at the key and the element put under the
/// old key are answered alike, with their root hashes and the proofs of
/// the reads after them, and so is every read once the new tree has
/// written the key. A batch that deletes what the tree holds before the
/// tree makes no place of the family.
#[test]
fn a_read_below_a_plain_delete_of_a_tree_with_an_element_is_counted_and_the_case_goes_on() {
    use lignin_testkit::{
        diff::{Case, Family},
        workload::{BatchOp, Op, Query, QueryItem, Read, Write},
    };

    let path = |segments: &[&[u8]]| -> Vec<Vec<u8>> {
        segments.iter().map(|segment| segment.to_vec()).collect()
    };
    let put = |at: &[&[u8]], key: &[u8], element: grovedb::Element| BatchOp::InsertOrReplace {
        path: path(at),
        key: key.to_vec(),
        element,
    };
    let delete = |at: &[&[u8]], key: &[u8]| BatchOp::Delete {
        path: path(at),
        key: key.to_vec(),
    };
    let has = |at: &[&[u8]], key: &[u8]| {
        Op::Read(Read::HasRaw {
            path: path(at),
            key: key.to_vec(),
        })
    };
    let range = |at: &[&[u8]]| {
        Op::Read(Read::Query(Query {
            path: path(at),
            items: vec![QueryItem::RangeFull],
            subquery_path: None,
            subquery_all: false,
            limit: None,
            left_to_right: true,
            raw: true,
        }))
    };
    let tree = grovedb::Element::empty_tree;
    let held = grovedb::Element::empty_sum_tree;
    let made = || {
        vec![
            Op::Write(Write::Insert {
                path: Vec::new(),
                key: b"p".to_vec(),
                element: tree(),
            }),
            Op::Batch(vec![
                put(&[b"p"], b"t", tree()),
                put(&[b"p", b"t"], &[1], held()),
            ]),
            Op::Commit,
            range(&[b"p", b"t"]),
        ]
    };
    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        // The plain delete alone, and the old key read under the path:
        // the read is passed over, and the tree is made again after it.
        let mut ops = made();
        ops.extend([
            Op::Batch(vec![delete(&[b"p"], b"t")]),
            Op::Commit,
            range(&[b"p"]),
            has(&[b"p", b"t"], &[1]),
            Op::Batch(vec![
                put(&[b"p"], b"t", tree()),
                put(&[b"p", b"t"], &[1], held()),
            ]),
            Op::Commit,
            has(&[b"p", b"t"], &[1]),
            range(&[b"p", b"t"]),
        ]);
        let case = Case::of(7, grove_version, ops);
        let run = ran(&case);
        if let Some(divergence) = &run.divergence {
            let report = divergence.report(&case, "RocksDB", "LigninDB");
            panic!("grove version {number}:\n{}", report.join("\n"));
        }
        assert_eq!(run.ended_at, None, "{number}");
        assert_eq!(run.tally.steps as usize, case.ops.len(), "{number}");
        assert!(run.failed_steps.is_empty(), "{:?}", run.failed_steps);
        assert!(!Family::BelowPlainDelete.ends_a_case());
        let families = run.tally.families;
        assert_eq!(
            families.histories,
            [0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            "{number}"
        );
        assert_eq!(
            families.stored,
            [0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            "{number}"
        );
        assert_eq!(
            families.answers,
            [0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            "{number}"
        );
        assert_eq!(run.tally.closes.checked, 1, "{number}");

        // The tree made again and its key written: every answer alike.
        let mut ops = made();
        ops.extend([
            Op::Batch(vec![delete(&[b"p"], b"t")]),
            Op::Commit,
            range(&[b"p"]),
            Op::Batch(vec![put(&[b"p"], b"t", tree())]),
            Op::Commit,
            range(&[b"p"]),
            Op::Batch(vec![put(&[b"p", b"t"], &[1], held())]),
            Op::Commit,
            has(&[b"p", b"t"], &[1]),
            range(&[b"p", b"t"]),
            range(&[b"p"]),
        ]);
        let case = Case::of(8, grove_version, ops);
        let run = ran(&case);
        assert_eq!(run.divergence, None, "grove version {number}");
        assert_eq!(run.ended_at, None, "grove version {number}");
        assert_eq!(run.tally.steps as usize, case.ops.len(), "{number}");
        let families = run.tally.families;
        assert_eq!(
            families.histories,
            [0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            "{number}"
        );
        assert_eq!(
            families.stored,
            [0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            "{number}"
        );
        assert_eq!(families.answers, [0; 21], "{number}");
        assert!(run.tally.proofs >= 5, "{:?}", run.tally);

        // What the tree holds deleted by the same batch: no place.
        let mut ops = made();
        ops.extend([
            Op::Batch(vec![delete(&[b"p", b"t"], &[1]), delete(&[b"p"], b"t")]),
            Op::Commit,
            has(&[b"p", b"t"], &[1]),
            range(&[b"p"]),
        ]);
        let case = Case::of(9, grove_version, ops);
        let run = ran(&case);
        assert_eq!(run.divergence, None, "grove version {number}");
        assert_eq!(run.ended_at, None, "grove version {number}");
        assert!(!run.failed_steps.contains(&made().len()), "{number}");
        assert_eq!(run.tally.families.histories, [0; 21], "{number}");
    }
}

/// On grove versions 1 to 3 the delete of a tree that holds an element
/// at the root path leaves the root-key record behind where it changes
/// the root of the root Merk. RocksDB takes the next write there and
/// LigninDB refuses it: the case ends at that answer, counted apart,
/// with LigninDB's store checked. A delete that leaves the root where it
/// was is counted as a history and ends no case, and on grove versions
/// 4 and 5 the engines answer alike to the end.
#[test]
fn a_write_after_a_root_key_record_was_left_behind_ends_the_case_counted_apart() {
    use lignin_testkit::{
        diff::{Case, Family},
        workload::{Op, Read, Write},
    };

    let insert = |at: &[&[u8]], key: &[u8], element: grovedb::Element| {
        Op::Write(Write::Insert {
            path: at.iter().map(|segment| segment.to_vec()).collect(),
            key: key.to_vec(),
            element,
        })
    };
    let item = || grovedb::Element::new_item(vec![7]);
    let delete = |key: &[u8]| {
        Op::Write(Write::Delete {
            path: Vec::new(),
            key: key.to_vec(),
        })
    };
    let get = |key: &[u8]| {
        Op::Read(Read::Get {
            path: Vec::new(),
            key: key.to_vec(),
        })
    };
    // Three trees: `b` is the root of the root Merk, `a` and `c` are
    // its children.
    let made = || {
        let mut ops = Vec::new();
        for key in [b"b", b"a", b"c"] {
            ops.push(insert(&[], key, grovedb::Element::empty_tree()));
            ops.push(insert(&[key], b"held", item()));
        }
        ops.push(Op::Commit);
        ops
    };
    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        // The delete of a leaf leaves the root, and the write is taken.
        // The delete of the root changes it: the record names a node
        // that is gone, both engines open the root Merk with no node,
        // and a tree put at the root path is a write of a node there.
        let mut ops = made();
        ops.extend([
            delete(b"c"),
            Op::Commit,
            get(b"c"),
            insert(&[b"a"], b"more", item()),
            Op::Commit,
            delete(b"b"),
            Op::Commit,
            get(b"b"),
            get(b"a"),
            insert(&[], b"n", grovedb::Element::empty_tree()),
            Op::Commit,
            get(b"n"),
        ]);
        let case = Case::of(11, grove_version, ops);
        let run = ran(&case);
        if let Some(divergence) = &run.divergence {
            let report = divergence.report(&case, "RocksDB", "LigninDB");
            panic!("grove version {number}:\n{}", report.join("\n"));
        }
        let families = run.tally.families;
        assert_eq!(run.tally.closes.checked, 1, "{number}");
        // The write after the delete of the leaf is taken by both, and
        // what both fail alike is a read: of each deleted tree.
        const WRITE_AFTER_THE_LEAF: usize = 10;
        assert!(matches!(case.ops[WRITE_AFTER_THE_LEAF], Op::Write(_)));
        assert!(
            !run.failed_steps.contains(&WRITE_AFTER_THE_LEAF),
            "{number}"
        );
        assert!(run.failed_steps.contains(&9) && run.failed_steps.contains(&14));
        for failed in &run.failed_steps {
            assert!(matches!(case.ops[*failed], Op::Read(_)), "{number}");
        }
        if number > 3 {
            assert_eq!(run.ended_at, None, "grove version {number}");
            assert_eq!(run.tally.steps as usize, case.ops.len(), "{number}");
            assert_eq!(families.histories, [0; 21], "{number}");
            continue;
        }
        assert_eq!(run.ended_at, Some(Family::RootKeyLeftBehind), "{number}");
        let ended = run.ended_with.as_ref().expect("the answers it ended with");
        assert_eq!(ended.step, case.ops.len() - 3, "{ended:?}");
        assert!(ended.parts.contains(&Part::Error), "{ended:?}");
        let failed = |lines: &[String]| lines.iter().any(|line| line.starts_with("failed "));
        assert!(!failed(&ended.reference), "{ended:?}");
        assert!(
            ended
                .candidate
                .iter()
                .any(|line| line == "failed NotSupported"),
            "{ended:?}"
        );
        assert_eq!(
            families.histories,
            [0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            "{number}"
        );
        assert_eq!(
            families.answers,
            [0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            "{number}"
        );
        assert_eq!(families.answer_seed[7], Some(11));
    }
}

/// The streams of the two scenes, each alone on every grove version it
/// is for, from sixteen seeds: no divergence, the store of LigninDB
/// sound after every one, and the cases counted for their families. A
/// plain delete leaves a record in most streams, which run to their
/// end with the reads that differ passed over, and on grove versions 4
/// and 5 with the cost of a removal of a tree made again; a delete at the root
/// path leaves the root-key record behind where it changes the root,
/// and the next write that RocksDB takes ends the case.
#[test]
fn the_streams_of_the_scenes_run_alike_but_for_their_families() {
    use lignin_testkit::{
        diff::{Case, Family, Scene},
        workload::Op,
    };

    const SEEDS: u64 = 16;
    let mut ended = [0u64; 2];
    let mut to_the_end = [0u64; 2];
    let mut made = [0u64; 2];
    let mut passed = 0;
    let mut passed_costs = [0u64; 5];
    for (at, scene) in Scene::ALL.into_iter().enumerate() {
        let family = match scene {
            Scene::PlainDelete => Family::BelowPlainDelete,
            Scene::RootDelete => Family::RootKeyLeftBehind,
        };
        let of_the_family = Family::ALL
            .iter()
            .position(|other| *other == family)
            .expect("a family");
        let versions = GROVE_VERSIONS
            .iter()
            .filter(|version| scene.is_for(version));
        for (number, grove_version) in versions.enumerate() {
            let number = number + 1;
            for seed in 0..SEEDS {
                let case = Case::of(seed, grove_version, scene.stream(seed));
                let run = ran(&case);
                if let Some(divergence) = &run.divergence {
                    let report = divergence.report(&case, "RocksDB", "LigninDB");
                    panic!("{scene:?} {seed} on {number}:\n{}", report.join("\n"));
                }
                assert_eq!(run.cut_short, None, "{scene:?} {seed} on {number}");
                // No write of a plain delete's stream is refused: what
                // both engines fail alike is a read of what a delete
                // removed. After a delete at the root path that left the
                // root-key record behind, both engines open the root
                // Merk without some of its trees, and fail a write into
                // one of those alike.
                for failed in &run.failed_steps {
                    let op = &case.ops[*failed];
                    let a_read = matches!(op, Op::Read(_));
                    assert!(a_read || scene == Scene::RootDelete, "{seed}: {op:?}");
                }
                assert_eq!(run.tally.closes.checked, 1, "{scene:?} {seed}");
                let families = run.tally.families;
                made[at] += families.histories[of_the_family];
                if scene == Scene::PlainDelete {
                    // A read that differs ends no case of this family,
                    // and a stream as generated asks for no write that
                    // an engine refuses.
                    assert_eq!(run.ended_at, None, "{seed} on {number}");
                    assert!(run.passed_refusals.is_empty(), "{seed} on {number}");
                    passed += families.answers[of_the_family];
                    // The cost of a removal of a tree made again is
                    // passed over on grove versions 4 and 5 alone.
                    assert_eq!(families.answers[8], families.histories[8]);
                    assert_eq!(families.answers[8] == 1, !run.passed_costs.is_empty());
                    passed_costs[number - 1] += families.answers[8];
                }
                match run.ended_at {
                    Some(at_family) => {
                        assert_eq!(at_family, family, "{scene:?} {seed} on {number}");
                        ended[at] += 1;
                    }
                    None => {
                        assert_eq!(run.tally.steps as usize, case.ops.len());
                        to_the_end[at] += 1;
                    }
                }
            }
        }
    }
    assert_eq!(ended[0] + to_the_end[0], 5 * SEEDS);
    assert_eq!(ended[1] + to_the_end[1], 3 * SEEDS);
    // A stream of plain deletes that empties every tree first makes no
    // place of the family; every stream of deletes at the root path has
    // a tree with an element deleted.
    assert!(made[0] > 3 * SEEDS && made[0] <= 5 * SEEDS, "{made:?}");
    assert_eq!(made[1], 3 * SEEDS);
    assert_eq!(to_the_end[0], 5 * SEEDS);
    assert_eq!(passed_costs[..3], [0, 0, 0]);
    assert!(
        passed_costs[3] > 0 && passed_costs[4] > 0,
        "{passed_costs:?}"
    );
    assert!(passed > 0, "{passed}");
    assert!(ended[1] > 0, "{ended:?} {to_the_end:?}");
}

/// On grove versions 4 and 5 a batch looks through a tree that a plain
/// delete removes for elements that take part in backward references,
/// and RocksDB reads there a record it kept of a tree that an earlier
/// plain delete removed. The batch is charged a seek and the bytes of
/// that record more on RocksDB and differs in nothing else: the step is
/// counted apart and passed over, and the case runs to its end. On
/// grove versions 1 to 3 the batch costs the same on both engines.
#[test]
fn the_cost_of_a_plain_delete_of_a_tree_made_again_is_counted_apart_on_versions_4_and_5() {
    use lignin_testkit::{
        diff::{Case, Family},
        workload::{BatchOp, Op, Read, Write},
    };

    let path = |segments: &[&[u8]]| -> Vec<Vec<u8>> {
        segments.iter().map(|segment| segment.to_vec()).collect()
    };
    let put = |at: &[&[u8]], key: &[u8], element: grovedb::Element| {
        Op::Batch(vec![BatchOp::InsertOrReplace {
            path: path(at),
            key: key.to_vec(),
            element,
        }])
    };
    let delete = |at: &[&[u8]], key: &[u8]| {
        Op::Batch(vec![BatchOp::Delete {
            path: path(at),
            key: key.to_vec(),
        }])
    };
    let ops = vec![
        Op::Write(Write::Insert {
            path: Vec::new(),
            key: b"p".to_vec(),
            element: grovedb::Element::empty_tree(),
        }),
        put(&[b"p"], b"t", grovedb::Element::empty_tree()),
        put(&[b"p", b"t"], &[0], grovedb::Element::new_item(vec![7; 12])),
        Op::Commit,
        delete(&[b"p"], b"t"),
        Op::Commit,
        put(&[b"p"], b"t", grovedb::Element::empty_tree()),
        put(&[b"p", b"t"], &[1], grovedb::Element::empty_sum_tree()),
        Op::Commit,
        delete(&[b"p"], b"t"),
        Op::Commit,
        Op::Read(Read::HasRaw {
            path: path(&[b"p"]),
            key: b"t".to_vec(),
        }),
    ];
    const SECOND_DELETE: usize = 9;
    assert_eq!(ops[SECOND_DELETE], delete(&[b"p"], b"t"));
    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        let case = Case::of(13, grove_version, ops.clone());
        let run = ran(&case);
        if let Some(divergence) = &run.divergence {
            let report = divergence.report(&case, "RocksDB", "LigninDB");
            panic!("grove version {number}:\n{}", report.join("\n"));
        }
        assert_eq!(run.ended_at, None, "grove version {number}");
        assert_eq!(run.tally.steps as usize, case.ops.len(), "{number}");
        assert!(run.failed_steps.is_empty(), "{:?}", run.failed_steps);
        assert_eq!(run.tally.closes.checked, 1, "{number}");
        let families = run.tally.families;
        assert_eq!(families.histories[6], 1, "grove version {number}");
        let passed = u64::from(number >= 4);
        assert_eq!(run.passed_costs.len() as u64, passed, "{number}");
        for cost in &run.passed_costs {
            // RocksDB was charged one seek and the bytes of the record
            // it kept more, and nothing else differs.
            assert_eq!(cost.step, SECOND_DELETE, "grove version {number}");
            assert_eq!(cost.parts, [Part::Cost], "grove version {number}");
            let apart = fields_apart(cost_of(&cost.reference), cost_of(&cost.candidate));
            let expected = [("seeks".to_string(), -1), ("loaded".to_string(), -181)];
            assert_eq!(apart, expected, "grove version {number}");
        }
        assert_eq!(families.histories[8], passed, "grove version {number}");
        assert_eq!(families.answers[8], passed, "grove version {number}");
        assert_eq!(families.answer_seed[8], (passed == 1).then_some(13));
        assert!(!Family::KeptRecordsCost.ends_a_case());
    }
}

/// The record that RocksDB kept below a plain delete is the element of
/// a tree: on grove versions 4 and 5 the look of a later plain delete of
/// the tree made again opens the subtree under it, and RocksDB is
/// charged the hash of its path beside a seek for the record, a seek in
/// the subtree and the bytes (D-394). The shape is one the fuzzer met:
/// a tree with an empty sum tree under `01` removed by a plain delete,
/// made again, an item put under `02`, and removed again. The step is
/// counted apart and passed over with both engines' whole costs as they
/// are here. With the sum tree under a key of 32 bytes the message of
/// its subtree's path is longer than 64 bytes, and its hash is two
/// calls (D-403).
#[test]
fn the_cost_of_a_plain_delete_over_a_kept_tree_differs_by_the_hash_of_its_path() {
    const LONG_REFERENCE: [u32; 3] = [20, 1758, 30];
    const LONG_CANDIDATE: [u32; 3] = [18, 1203, 28];

    use lignin_testkit::{
        diff::{Case, Family},
        workload::{BatchOp, Op, Write},
    };

    let flags = || Some(vec![0, 0, 4]);
    let tree = || grovedb::Element::empty_tree_with_flags(flags());
    let mut parent: Vec<Vec<u8>> = Vec::new();
    let mut ops = Vec::new();
    for key in [
        &b"removed-by-a-plain-delete"[..],
        b"l\x01",
        b"l\x02",
        b"l\x03",
    ] {
        ops.push(Op::Write(Write::Insert {
            path: parent.clone(),
            key: key.to_vec(),
            element: grovedb::Element::empty_tree(),
        }));
        parent.push(key.to_vec());
    }
    let mut t = vec![0; 16];
    t[15] = 1;
    let inside: Vec<Vec<u8>> = parent.iter().cloned().chain([t.clone()]).collect();
    let put =
        |path: &Vec<Vec<u8>>, key: &[u8], element: grovedb::Element| BatchOp::InsertOrReplace {
            path: path.clone(),
            key: key.to_vec(),
            element,
        };
    let delete = || {
        Op::Batch(vec![BatchOp::Delete {
            path: parent.clone(),
            key: t.clone(),
        }])
    };
    let item = grovedb::Element::new_item_with_flags(
        vec![0x25, 0xa4, 0x59, 0x51, 0x69, 0x5f, 0x88, 0x09],
        flags(),
    );
    let held = || grovedb::Element::empty_sum_tree_with_flags(flags());
    let made = ops;
    // The key of the kept sum tree, and what the look is charged more
    // for it on RocksDB: the costs of the second delete on RocksDB and
    // on LigninDB, as seeks, bytes loaded and hash calls.
    let short = (vec![1], [20, 1665, 29], [18, 1203, 28]);
    let long = (vec![1; 32], LONG_REFERENCE, LONG_CANDIDATE);
    let histories = [short, long].map(|(key, reference, candidate)| {
        let mut ops = made.clone();
        ops.extend([
            Op::Batch(vec![put(&parent, &t, tree()), put(&inside, &key, held())]),
            delete(),
            Op::Batch(vec![put(&parent, &t, tree())]),
            Op::Batch(vec![put(&inside, &[2], item.clone())]),
            delete(),
            Op::Commit,
        ]);
        (ops, reference, candidate)
    });
    const SECOND_DELETE: usize = 8;
    let versions = GROVE_VERSIONS.iter().enumerate();
    for ((number, grove_version), (ops, was, is)) in
        versions.flat_map(|version| histories.iter().map(move |history| (version, history)))
    {
        assert_eq!(ops[SECOND_DELETE], delete());
        let number = number + 1;
        let case = Case::of(31, grove_version, ops.clone());
        let run = ran(&case);
        if let Some(divergence) = &run.divergence {
            let report = divergence.report(&case, "RocksDB", "LigninDB");
            panic!("grove version {number}:\n{}", report.join("\n"));
        }
        assert_eq!(run.ended_at, None, "grove version {number}");
        assert_eq!(run.tally.steps as usize, case.ops.len(), "{number}");
        assert!(run.failed_steps.is_empty(), "{:?}", run.failed_steps);
        let passed = u64::from(number >= 4);
        assert_eq!(run.passed_costs.len() as u64, passed, "{number}");
        for cost in &run.passed_costs {
            assert_eq!(cost.step, SECOND_DELETE, "grove version {number}");
            assert_eq!(cost.parts, [Part::Cost], "grove version {number}");
            let (reference, candidate) = (cost_of(&cost.reference), cost_of(&cost.candidate));
            println!("grove version {number}: {reference} | {candidate}");
            // Both engines' whole costs: the bytes removed are of the
            // element of the tree, which grove version 5 stores shorter.
            let removed = if number == 4 { 176 } else { 143 };
            let whole = |[seeks, loaded, hashes]: [u32; 3]| {
                format!(
                    "cost seeks={seeks} loaded={loaded} added=0 replaced=327 removed={removed} \
                     hashes={hashes} sinsemilla=0"
                )
            };
            assert_eq!(reference, whole(*was), "grove version {number}");
            assert_eq!(candidate, whole(*is), "grove version {number}");
        }
        let families = run.tally.families;
        assert_eq!(families.histories[8], passed, "grove version {number}");
        assert_eq!(families.answers[8], passed, "grove version {number}");
        assert!(!Family::KeptRecordsCost.ends_a_case());
    }
}

/// A checked batch that removes a tree made again over a record that
/// RocksDB kept, and that both engines refuse for another operation it
/// lists, a delete in a tree that was never made. On grove versions 4
/// and 5 a batch looks through the trees it removes before it applies
/// any operation, so RocksDB has read the kept record, and opened the
/// subtree under it, before the batch is refused: the refusal differs
/// in the cost alone, and is counted with the costs of such batches
/// and passed over. On grove versions 1 to 3 the batch is refused alike.
#[test]
fn the_cost_of_a_refused_batch_that_looked_through_a_tree_over_a_kept_record_is_passed_over() {
    use lignin_testkit::{
        diff::Case,
        workload::{BatchOp, Op, Write},
    };

    let path = |segments: &[&[u8]]| -> Vec<Vec<u8>> {
        segments.iter().map(|segment| segment.to_vec()).collect()
    };
    let put = |at: &[&[u8]], key: &[u8], element: grovedb::Element| {
        Op::Batch(vec![BatchOp::InsertOrReplace {
            path: path(at),
            key: key.to_vec(),
            element,
        }])
    };
    let delete = |at: &[&[u8]], key: &[u8]| BatchOp::Delete {
        path: path(at),
        key: key.to_vec(),
    };
    let tree = grovedb::Element::empty_tree;
    let ops = vec![
        Op::Write(Write::Insert {
            path: Vec::new(),
            key: b"p".to_vec(),
            element: tree(),
        }),
        put(&[b"p"], b"t", tree()),
        put(&[b"p", b"t"], &[1], grovedb::Element::empty_sum_tree()),
        Op::Batch(vec![delete(&[b"p"], b"t")]),
        put(&[b"p"], b"t", tree()),
        put(&[b"p", b"t"], &[2], grovedb::Element::new_item(vec![7; 8])),
        Op::Batch(vec![delete(&[b"p"], b"t"), delete(&[b"p", b"never"], &[1])]),
        Op::Commit,
    ];
    const REFUSED: usize = 6;
    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        let case = Case::of(41, grove_version, ops.clone());
        let run = ran(&case);
        if let Some(divergence) = &run.divergence {
            let report = divergence.report(&case, "RocksDB", "LigninDB");
            panic!("grove version {number}:\n{}", report.join("\n"));
        }
        assert_eq!(run.ended_at, None, "grove version {number}");
        assert_eq!(run.tally.steps as usize, case.ops.len(), "{number}");
        let families = run.tally.families;
        if number < 4 {
            assert_eq!(run.failed_steps, [REFUSED], "grove version {number}");
            assert!(run.passed_costs.is_empty(), "grove version {number}");
            assert_eq!(families.answers[8], 0, "grove version {number}");
            continue;
        }
        assert!(run.failed_steps.is_empty(), "{:?}", run.failed_steps);
        assert_eq!(run.passed_costs.len(), 1, "grove version {number}");
        let cost = &run.passed_costs[0];
        assert_eq!(cost.step, REFUSED, "grove version {number}");
        assert_eq!(cost.parts, [Part::Cost], "grove version {number}");
        let failed = |lines: &[String]| {
            let mut failed = lines.iter().filter(|line| line.starts_with("failed "));
            failed.next().cloned()
        };
        let refused = Some("failed InvalidPath".to_string());
        assert_eq!(failed(&cost.reference), refused, "{cost:?}");
        assert_eq!(failed(&cost.candidate), refused, "{cost:?}");
        let (reference, candidate) = (cost_of(&cost.reference), cost_of(&cost.candidate));
        println!("refused batch on grove version {number}: {reference} | {candidate}");
        assert_eq!(reference, REFUSED_ON_ROCKSDB, "grove version {number}");
        assert_eq!(candidate, REFUSED_ON_LIGNINDB, "grove version {number}");
        assert_eq!(families.answers[8], 1, "grove version {number}");
    }
}

/// The batch of the test above where two trees were made again over
/// kept records, and the same batch with the removal of the second
/// tree listed last, after the delete in a tree that was never made.
/// On grove versions 4 and 5 a batch looks at its operations in the
/// order listed: both engines looked through the first tree, where
/// RocksDB read the record it kept, and were refused before they came
/// to the second, which neither looked through. The refusal differs in
/// the cost alone and is counted with the costs of such batches and
/// passed over, and each engine is charged for it what the batch
/// without the last removal costs it. The same batch with the delete
/// in the tree that was never made listed first is refused alike on
/// every grove version, and so are all three on grove versions 1 to 3.
#[test]
fn the_cost_of_a_batch_refused_between_two_trees_over_kept_records_is_passed_over() {
    use lignin_testkit::{
        diff::Case,
        workload::{BatchOp, Op, Write},
    };

    let path = |segments: &[&[u8]]| -> Vec<Vec<u8>> {
        segments.iter().map(|segment| segment.to_vec()).collect()
    };
    let put = |at: &[&[u8]], key: &[u8], element: grovedb::Element| {
        Op::Batch(vec![BatchOp::InsertOrReplace {
            path: path(at),
            key: key.to_vec(),
            element,
        }])
    };
    let delete = |at: &[&[u8]], key: &[u8]| BatchOp::Delete {
        path: path(at),
        key: key.to_vec(),
    };
    let tree = grovedb::Element::empty_tree;
    let mut ops = vec![Op::Write(Write::Insert {
        path: Vec::new(),
        key: b"p".to_vec(),
        element: tree(),
    })];
    // Each of the two trees is made with an empty sum tree under `01`,
    // removed by a plain delete, made again, and holds an item under
    // `02`.
    for key in [b"t", b"u"] {
        ops.extend([
            put(&[b"p"], key, tree()),
            put(&[b"p", key], &[1], grovedb::Element::empty_sum_tree()),
            Op::Batch(vec![delete(&[b"p"], key)]),
            put(&[b"p"], key, tree()),
            put(&[b"p", key], &[2], grovedb::Element::new_item(vec![7; 8])),
        ]);
    }
    const ALONE: usize = 11;
    const BETWEEN: usize = 12;
    const BEFORE_BOTH: usize = 13;
    ops.extend([
        Op::Batch(vec![delete(&[b"p"], b"t"), delete(&[b"p", b"never"], &[1])]),
        Op::Batch(vec![
            delete(&[b"p"], b"t"),
            delete(&[b"p", b"never"], &[1]),
            delete(&[b"p"], b"u"),
        ]),
        Op::Batch(vec![
            delete(&[b"p", b"never"], &[1]),
            delete(&[b"p"], b"t"),
            delete(&[b"p"], b"u"),
        ]),
        Op::Commit,
    ]);
    assert!(matches!(&ops[BETWEEN], Op::Batch(batch) if batch.len() == 3));
    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        let case = Case::of(43, grove_version, ops.clone());
        let run = ran(&case);
        if let Some(divergence) = &run.divergence {
            let report = divergence.report(&case, "RocksDB", "LigninDB");
            panic!("grove version {number}:\n{}", report.join("\n"));
        }
        assert_eq!(run.ended_at, None, "grove version {number}");
        assert_eq!(run.tally.steps as usize, case.ops.len(), "{number}");
        let families = run.tally.families;
        if number < 4 {
            assert_eq!(run.failed_steps, [ALONE, BETWEEN, BEFORE_BOTH], "{number}");
            assert!(run.passed_costs.is_empty(), "grove version {number}");
            assert_eq!(families.answers[8], 0, "grove version {number}");
            continue;
        }
        assert_eq!(run.failed_steps, [BEFORE_BOTH], "grove version {number}");
        let steps: Vec<usize> = run.passed_costs.iter().map(|cost| cost.step).collect();
        assert_eq!(steps, [ALONE, BETWEEN], "grove version {number}");
        let failed = |lines: &[String]| {
            let mut failed = lines.iter().filter(|line| line.starts_with("failed "));
            failed.next().cloned()
        };
        let refused = Some("failed InvalidPath".to_string());
        for cost in &run.passed_costs {
            assert_eq!(cost.parts, [Part::Cost], "grove version {number}");
            assert_eq!(failed(&cost.reference), refused, "{cost:?}");
            assert_eq!(failed(&cost.candidate), refused, "{cost:?}");
        }
        let (alone, between) = (&run.passed_costs[0], &run.passed_costs[1]);
        let (reference, candidate) = (cost_of(&between.reference), cost_of(&between.candidate));
        println!("refused between two trees on grove version {number}: {reference} | {candidate}");
        assert_eq!(reference, cost_of(&alone.reference), "{number}");
        assert_eq!(candidate, cost_of(&alone.candidate), "{number}");
        assert_ne!(reference, candidate, "grove version {number}");
        assert_eq!(families.answers[8], 1, "grove version {number}");
    }
}

/// The whole costs of the refused batch of the test above.
const REFUSED_ON_ROCKSDB: &str =
    "cost seeks=7 loaded=1070 added=0 replaced=0 removed=- hashes=5 sinsemilla=0";
const REFUSED_ON_LIGNINDB: &str =
    "cost seeks=5 loaded=612 added=0 replaced=0 removed=- hashes=4 sinsemilla=0";

/// A batch of plain deletes that deletes one of two elements of a tree
/// and the tree itself is refused by GroveDB while it applies, on every
/// grove version and both engines, with nothing written: the tree that
/// it deletes still has a root to hand up. On grove versions 4
/// and 5 the batch has looked at every operation before: where it also
/// removes a tree that was made again over a record a plain delete
/// left, both engines looked through that tree, RocksDB read the record
/// and was charged for it, and the refusal differs in the cost alone.
/// The step is counted with the costs of such batches and passed over,
/// with the removal of that tree listed last or listed first. A batch
/// that removes two such trees, one listed before the refused pair and
/// one after it, looked through both: RocksDB is charged for the kept
/// record of each, twice the seeks and the bytes that one costs it.
/// Without such a tree in the batch both engines refuse alike, and on
/// grove versions 1 to 3, which look through nothing, all four batches
/// are refused alike.
#[test]
fn the_cost_of_a_batch_refused_while_it_applies_over_a_kept_record_is_passed_over() {
    use lignin_testkit::{
        diff::Case,
        workload::{BatchOp, Op, Write},
    };

    let path = |segments: &[&[u8]]| -> Vec<Vec<u8>> {
        segments.iter().map(|segment| segment.to_vec()).collect()
    };
    let put = |at: &[&[u8]], key: &[u8], element: grovedb::Element| {
        Op::Batch(vec![BatchOp::InsertOrReplace {
            path: path(at),
            key: key.to_vec(),
            element,
        }])
    };
    let delete = |at: &[&[u8]], key: &[u8]| BatchOp::Delete {
        path: path(at),
        key: key.to_vec(),
    };
    let tree = grovedb::Element::empty_tree;
    let item = || grovedb::Element::new_item(vec![7; 8]);
    const LISTED_LAST: usize = 14;
    const LISTED_FIRST: usize = 15;
    const BOTH_TREES: usize = 16;
    const NO_SUCH_TREE: usize = 17;
    let mut ops = vec![Op::Write(Write::Insert {
        path: Vec::new(),
        key: b"p".to_vec(),
        element: tree(),
    })];
    // Each of the trees `t` and `u` is made with an empty sum tree under
    // `01`, removed by a plain delete, made again, and holds an item
    // under `02`.
    for key in [b"t", b"u"] {
        ops.extend([
            put(&[b"p"], key, tree()),
            put(&[b"p", key], &[1], grovedb::Element::empty_sum_tree()),
            Op::Batch(vec![delete(&[b"p"], key)]),
            put(&[b"p"], key, tree()),
            put(&[b"p", key], &[2], item()),
        ]);
    }
    ops.extend([
        // The tree `k` holds two items, of which the batches delete one.
        put(&[b"p"], b"k", tree()),
        put(&[b"p", b"k"], b"y", item()),
        put(&[b"p", b"k"], b"z", item()),
        Op::Batch(vec![
            delete(&[b"p", b"k"], b"z"),
            delete(&[b"p"], b"k"),
            delete(&[b"p"], b"t"),
        ]),
        Op::Batch(vec![
            delete(&[b"p"], b"t"),
            delete(&[b"p", b"k"], b"z"),
            delete(&[b"p"], b"k"),
        ]),
        Op::Batch(vec![
            delete(&[b"p"], b"t"),
            delete(&[b"p", b"k"], b"z"),
            delete(&[b"p"], b"k"),
            delete(&[b"p"], b"u"),
        ]),
        Op::Batch(vec![delete(&[b"p", b"k"], b"z"), delete(&[b"p"], b"k")]),
        Op::Commit,
    ]);
    assert!(matches!(&ops[LISTED_LAST], Op::Batch(batch) if batch.len() == 3));
    assert!(matches!(&ops[BOTH_TREES], Op::Batch(batch) if batch.len() == 4));
    assert!(matches!(&ops[NO_SUCH_TREE], Op::Batch(batch) if batch.len() == 2));
    const WORDS: &str = "modification of tree when it will be deleted";
    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        let case = Case::of(47, grove_version, ops.clone());
        let run = ran(&case);
        if let Some(divergence) = &run.divergence {
            let report = divergence.report(&case, "RocksDB", "LigninDB");
            panic!("grove version {number}:\n{}", report.join("\n"));
        }
        assert_eq!(run.ended_at, None, "grove version {number}");
        assert_eq!(run.tally.steps as usize, case.ops.len(), "{number}");
        let families = run.tally.families;
        if number < 4 {
            let all = [LISTED_LAST, LISTED_FIRST, BOTH_TREES, NO_SUCH_TREE];
            assert_eq!(run.failed_steps, all, "{number}");
            assert!(run.passed_costs.is_empty(), "grove version {number}");
            assert_eq!(families.answers[8], 0, "grove version {number}");
            continue;
        }
        assert_eq!(run.failed_steps, [NO_SUCH_TREE], "grove version {number}");
        let steps: Vec<usize> = run.passed_costs.iter().map(|cost| cost.step).collect();
        let passed = [LISTED_LAST, LISTED_FIRST, BOTH_TREES];
        assert_eq!(steps, passed, "grove version {number}");
        let failed = |lines: &[String]| {
            let mut failed = lines.iter().filter(|line| line.starts_with("failed "));
            failed.next().cloned()
        };
        let in_the_words = |lines: &[String]| lines.iter().any(|line| line.contains(WORDS));
        for cost in &run.passed_costs {
            assert_eq!(cost.parts, [Part::Cost], "grove version {number}");
            assert!(failed(&cost.reference).is_some(), "{cost:?}");
            assert_eq!(failed(&cost.reference), failed(&cost.candidate), "{cost:?}");
            assert!(in_the_words(&cost.reference), "{cost:?}");
            assert!(in_the_words(&cost.candidate), "{cost:?}");
        }
        let (last, first) = (&run.passed_costs[0], &run.passed_costs[1]);
        let (reference, candidate) = (cost_of(&last.reference), cost_of(&last.candidate));
        println!("refused while it applies on grove version {number}: {reference} | {candidate}");
        assert_ne!(reference, candidate, "grove version {number}");
        assert_eq!(cost_of(&first.reference), reference, "{number}");
        assert_eq!(cost_of(&first.candidate), candidate, "{number}");
        // With two such trees RocksDB is charged for the kept record of
        // each: twice the seeks and the bytes loaded that one costs it
        // above LigninDB.
        let both = &run.passed_costs[2];
        let (two, its) = (cost_of(&both.reference), cost_of(&both.candidate));
        println!("refused over two such trees on grove version {number}: {two} | {its}");
        let above = |apart: &[(String, i128)], field: &str| {
            let of_the_field = apart.iter().find(|(name, _)| name == field);
            of_the_field.map(|(_, above)| *above)
        };
        let (one_tree, two_trees) = (fields_apart(reference, candidate), fields_apart(two, its));
        for field in ["seeks", "loaded"] {
            let one = above(&one_tree, field).expect("the field differs");
            assert!(one < 0, "grove version {number}: {field} {one}");
            assert_eq!(above(&two_trees, field), Some(2 * one), "{number}: {field}");
        }
        assert_eq!(families.answers[8], 1, "grove version {number}");
    }
}

/// Every refusal that `run` passed over was asked of a copy of the
/// reference, and the copy without the records that a plain delete left
/// refused it as the candidate had. A run that diverged says where,
/// before its counts are looked at. `what` names the run of `case`.
fn each_passed_refusal_was_asked_of_a_copy(
    case: &lignin_testkit::diff::Case,
    run: &lignin_testkit::diff::Run,
    what: &str,
) {
    if let Some(divergence) = &run.divergence {
        let report = divergence.report(case, "RocksDB", "LigninDB");
        panic!("{what}:\n{}", report.join("\n"));
    }
    let (tally, passed) = (&run.tally, run.passed_refusals.len() as u64);
    assert_eq!(tally.asked_again, passed, "{what}: steps asked of a copy");
    assert_eq!(tally.asked_again_otherwise, 0, "{what}");
    assert_eq!(tally.broken, 0, "{what}");
}

/// A batch that writes below a tree that a plain delete removed and
/// also into a tree that was never made, which both engines refuse:
/// LigninDB at the subtree under the record that the delete left, which
/// it does not hold, and RocksDB, which opens that subtree by the kept
/// record, at the tree that was never made. On grove versions 1 to 3,
/// which open the deepest subtree first, the step is counted apart and
/// passed over in whichever order the batch lists the two, and the case
/// goes on. Grove versions 4 and 5 look at the operations in the order
/// listed: with the tree that was never made first, both engines refuse
/// the batch alike, and with the kept subtree first the step is counted
/// apart and passed over. The same batch with only the tree that was
/// never made is refused alike by both on every grove version.
#[test]
fn a_batch_refused_at_a_kept_record_by_lignindb_and_further_on_by_rocksdb_is_passed_over() {
    use lignin_testkit::{
        diff::{Case, Family},
        workload::{BatchOp, Op, Write},
    };

    let path = |segments: &[&[u8]]| -> Vec<Vec<u8>> {
        segments.iter().map(|segment| segment.to_vec()).collect()
    };
    let put = |at: &[&[u8]], key: &[u8], element: grovedb::Element| BatchOp::InsertOrReplace {
        path: path(at),
        key: key.to_vec(),
        element,
    };
    let delete = |at: &[&[u8]], key: &[u8]| BatchOp::Delete {
        path: path(at),
        key: key.to_vec(),
    };
    let tree = grovedb::Element::empty_tree;
    let ops = vec![
        Op::Write(Write::Insert {
            path: Vec::new(),
            key: b"p".to_vec(),
            element: tree(),
        }),
        Op::Batch(vec![
            put(&[b"p"], b"t", tree()),
            put(&[b"p", b"t"], &[1], grovedb::Element::empty_sum_tree()),
        ]),
        Op::Commit,
        Op::Batch(vec![delete(&[b"p"], b"t")]),
        Op::Commit,
        // Into the tree that was never made alone: refused alike.
        Op::Batch(vec![delete(&[b"p", b"never"], &[1])]),
        // With a delete below the old key of the removed tree.
        Op::Batch(vec![
            delete(&[b"p", b"never"], &[1]),
            delete(&[b"p", b"t", &[1]], b"k"),
        ]),
        // The same two, the kept subtree listed first.
        Op::Batch(vec![
            delete(&[b"p", b"t", &[1]], b"k"),
            delete(&[b"p", b"never"], &[1]),
        ]),
        Op::Batch(vec![put(&[b"p"], b"t", tree())]),
        Op::Commit,
    ];
    const ALIKE: usize = 5;
    const REFUSED: usize = 6;
    const KEPT_FIRST: usize = 7;
    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        let case = Case::of(37, grove_version, ops.clone());
        let run = ran(&case);
        each_passed_refusal_was_asked_of_a_copy(&case, &run, &format!("grove version {number}"));
        if let Some(divergence) = &run.divergence {
            let report = divergence.report(&case, "RocksDB", "LigninDB");
            panic!("grove version {number}:\n{}", report.join("\n"));
        }
        assert_eq!(run.ended_at, None, "grove version {number}");
        assert_eq!(run.tally.steps as usize, case.ops.len(), "{number}");
        let families = run.tally.families;
        let (alike, passed): (&[usize], &[usize]) = match number {
            1..=3 => (&[ALIKE], &[REFUSED, KEPT_FIRST]),
            _ => (&[ALIKE, REFUSED], &[KEPT_FIRST]),
        };
        assert_eq!(run.failed_steps, alike, "grove version {number}");
        let steps: Vec<usize> = run
            .passed_refusals
            .iter()
            .map(|passed| passed.step)
            .collect();
        assert_eq!(steps, passed, "grove version {number}");
        for refused in &run.passed_refusals {
            assert_eq!(refused.parts, [Part::Cost], "{refused:?}");
            let said = |lines: &[String]| {
                let mut failed = lines.iter().filter(|line| line.starts_with("# failed"));
                failed.next().cloned().expect("the words of a refusal")
            };
            let (reference, candidate) = (said(&refused.reference), said(&refused.candidate));
            println!("grove version {number}: {reference} | {candidate}");
            assert!(
                reference.ends_with("at path [p] for key never"),
                "{reference}"
            );
            assert!(
                candidate.ends_with("at path [p/t] for key 0x01"),
                "{candidate}"
            );
        }
        assert_eq!(families.answers[9], 1, "grove version {number}");
        assert!(!Family::RefusedBelowPlainDelete.ends_a_case());
    }
}

/// The batch of the test above where the tree that was never made is as
/// deep as the kept subtree. On grove versions 1 to 3 a batch goes
/// through the subtrees of its deepest level in the order of their
/// paths. Where the tree that was never made comes after the kept
/// subtree in that order, LigninDB refuses at the kept subtree and
/// RocksDB, which opens it by the record it kept, at the tree that was
/// never made: the step is counted apart and passed over in whichever
/// order the batch lists the two. Where it comes before the kept
/// subtree, both engines refuse the batch alike there. Grove versions 4
/// and 5 look at the operations in the order listed: with the kept
/// subtree first the step is passed over, and with the tree that was
/// never made first both engines refuse alike. No run ends.
#[test]
fn a_batch_refused_at_a_kept_record_and_at_a_subtree_as_deep_further_on_is_passed_over() {
    use lignin_testkit::{
        diff::{Case, Family},
        workload::{BatchOp, Op, Write},
    };

    let path = |segments: &[&[u8]]| -> Vec<Vec<u8>> {
        segments.iter().map(|segment| segment.to_vec()).collect()
    };
    let put = |at: &[&[u8]], key: &[u8], element: grovedb::Element| BatchOp::InsertOrReplace {
        path: path(at),
        key: key.to_vec(),
        element,
    };
    let delete = |at: &[&[u8]], key: &[u8]| BatchOp::Delete {
        path: path(at),
        key: key.to_vec(),
    };
    let tree = grovedb::Element::empty_tree;
    // The kept subtree is `p/t/01`; `p/u/01` comes after it in the order
    // of paths and `p/a/01` before it.
    let (kept, after, before) = (
        delete(&[b"p", b"t", &[1]], b"k"),
        delete(&[b"p", b"u", &[1]], b"k"),
        delete(&[b"p", b"a", &[1]], b"k"),
    );
    let ops = vec![
        Op::Write(Write::Insert {
            path: Vec::new(),
            key: b"p".to_vec(),
            element: tree(),
        }),
        Op::Batch(vec![
            put(&[b"p"], b"t", tree()),
            put(&[b"p", b"t"], &[1], grovedb::Element::empty_sum_tree()),
        ]),
        Op::Commit,
        Op::Batch(vec![delete(&[b"p"], b"t")]),
        Op::Commit,
        // Into a tree that was never made alone: refused alike.
        Op::Batch(vec![after.clone()]),
        Op::Batch(vec![after.clone(), kept.clone()]),
        Op::Batch(vec![kept.clone(), after.clone()]),
        Op::Batch(vec![before.clone(), kept.clone()]),
        Op::Batch(vec![kept.clone(), before.clone()]),
        Op::Batch(vec![put(&[b"p"], b"t", tree())]),
        Op::Commit,
    ];
    const ALONE: usize = 5;
    const AFTER_LISTED_FIRST: usize = 6;
    const AFTER_LISTED_LAST: usize = 7;
    const BEFORE_LISTED_FIRST: usize = 8;
    const BEFORE_LISTED_LAST: usize = 9;
    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        let case = Case::of(41, grove_version, ops.clone());
        let run = ran(&case);
        each_passed_refusal_was_asked_of_a_copy(&case, &run, &format!("grove version {number}"));
        if let Some(divergence) = &run.divergence {
            let report = divergence.report(&case, "RocksDB", "LigninDB");
            panic!("grove version {number}:\n{}", report.join("\n"));
        }
        assert_eq!(run.ended_at, None, "grove version {number}");
        assert_eq!(run.tally.steps as usize, case.ops.len(), "{number}");
        let (alike, passed): (&[usize], &[usize]) = match number {
            1..=3 => (
                &[ALONE, BEFORE_LISTED_FIRST, BEFORE_LISTED_LAST],
                &[AFTER_LISTED_FIRST, AFTER_LISTED_LAST],
            ),
            _ => (
                &[ALONE, AFTER_LISTED_FIRST, BEFORE_LISTED_FIRST],
                &[AFTER_LISTED_LAST, BEFORE_LISTED_LAST],
            ),
        };
        assert_eq!(run.failed_steps, alike, "grove version {number}");
        let steps: Vec<usize> = run
            .passed_refusals
            .iter()
            .map(|passed| passed.step)
            .collect();
        assert_eq!(steps, passed, "grove version {number}");
        for refused in &run.passed_refusals {
            assert_eq!(refused.parts, [Part::Cost], "{refused:?}");
            let said = |lines: &[String]| {
                let mut failed = lines.iter().filter(|line| line.starts_with("# failed"));
                failed.next().cloned().expect("the words of a refusal")
            };
            let (reference, candidate) = (said(&refused.reference), said(&refused.candidate));
            println!("grove version {number}: {reference} | {candidate}");
            let further_on = match refused.step {
                BEFORE_LISTED_LAST => "at path [p/a] for key 0x01",
                _ => "at path [p/u] for key 0x01",
            };
            assert!(reference.ends_with(further_on), "{reference}");
            assert!(
                candidate.ends_with("at path [p/t] for key 0x01"),
                "{candidate}"
            );
        }
        let family = Family::RefusedBelowPlainDelete;
        assert_eq!(run.tally.families.answers_of(family), 1, "{number}");
    }
}

/// The batch of the test above that lists the kept subtree first, after
/// a rollback. A plain delete removes a tree with an element and the
/// block is committed; the next block is rolled back, or abandoned,
/// with nothing written. The record that RocksDB kept is in committed
/// state, a rollback takes nothing of it away, and the batch is refused
/// by LigninDB at the kept subtree and by RocksDB further on, as with
/// no rollback: the step is counted apart and passed over on every
/// grove version, and the case goes on.
///
/// Where the plain delete is in the block that is rolled back, the tree
/// stands again with its element on both engines, which refuse the
/// batch alike.
#[test]
fn a_record_that_a_commit_kept_is_known_after_a_rollback_and_one_of_the_block_is_not() {
    use lignin_testkit::{
        diff::Case,
        workload::{BatchOp, Op, TransactionOp, Write},
    };

    let path = |segments: &[&[u8]]| -> Vec<Vec<u8>> {
        segments.iter().map(|segment| segment.to_vec()).collect()
    };
    let put = |at: &[&[u8]], key: &[u8], element: grovedb::Element| BatchOp::InsertOrReplace {
        path: path(at),
        key: key.to_vec(),
        element,
    };
    let delete = |at: &[&[u8]], key: &[u8]| BatchOp::Delete {
        path: path(at),
        key: key.to_vec(),
    };
    let tree = grovedb::Element::empty_tree;
    let made = [
        Op::Write(Write::Insert {
            path: Vec::new(),
            key: b"p".to_vec(),
            element: tree(),
        }),
        Op::Batch(vec![
            put(&[b"p"], b"t", tree()),
            put(&[b"p", b"t"], &[1], grovedb::Element::empty_sum_tree()),
        ]),
        Op::Commit,
        Op::Batch(vec![delete(&[b"p"], b"t")]),
    ];
    let refused = || {
        Op::Batch(vec![
            delete(&[b"p", b"t", &[1]], b"k"),
            delete(&[b"p", b"never"], &[1]),
        ])
    };
    const REFUSED: usize = 6;
    const REFUSED_ALIKE: usize = 5;
    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        for end in [TransactionOp::Rollback, TransactionOp::Abandon] {
            // The delete is committed before the block that is given up.
            let mut ops = made.to_vec();
            ops.extend([Op::Commit, Op::Transaction(end.clone()), refused()]);
            ops.extend([Op::Batch(vec![put(&[b"p"], b"t", tree())]), Op::Commit]);
            let case = Case::of(45, grove_version, ops);
            let run = ran(&case);
            if let Some(divergence) = &run.divergence {
                let report = divergence.report(&case, "RocksDB", "LigninDB");
                panic!("{end:?} on grove version {number}:\n{}", report.join("\n"));
            }
            assert_eq!(run.ended_at, None, "{end:?} on grove version {number}");
            assert_eq!(run.tally.steps as usize, case.ops.len(), "{number}");
            assert!(run.failed_steps.is_empty(), "{:?}", run.failed_steps);
            let steps: Vec<usize> = run
                .passed_refusals
                .iter()
                .map(|passed| passed.step)
                .collect();
            assert_eq!(steps, [REFUSED], "{end:?} on grove version {number}");
            let passed = &run.passed_refusals[0];
            assert_eq!(passed.parts, [Part::Cost], "{passed:?}");
            let said = |lines: &[String]| {
                let mut failed = lines.iter().filter(|line| line.starts_with("# failed"));
                failed.next().cloned().expect("the words of a refusal")
            };
            let (reference, candidate) = (said(&passed.reference), said(&passed.candidate));
            assert!(
                reference.ends_with("at path [p] for key never"),
                "{reference}"
            );
            assert!(
                candidate.ends_with("at path [p/t] for key 0x01"),
                "{candidate}"
            );
            assert_eq!(run.tally.families.answers[9], 1, "{end:?} on {number}");

            // The delete is in the block that is given up.
            let mut ops = made.to_vec();
            ops.extend([Op::Transaction(end.clone()), refused(), Op::Commit]);
            let case = Case::of(46, grove_version, ops);
            let run = ran(&case);
            if let Some(divergence) = &run.divergence {
                let report = divergence.report(&case, "RocksDB", "LigninDB");
                panic!("{end:?} on grove version {number}:\n{}", report.join("\n"));
            }
            assert_eq!(run.ended_at, None, "{end:?} on grove version {number}");
            assert_eq!(run.tally.steps as usize, case.ops.len(), "{number}");
            assert_eq!(run.failed_steps, [REFUSED_ALIKE], "{end:?} on {number}");
            assert!(run.passed_refusals.is_empty(), "{end:?} on {number}");
            assert_eq!(run.tally.families.answers[9], 0, "{end:?} on {number}");
        }
    }
}

/// A tree that holds an item is removed by a batch's plain delete, and
/// a batch then deletes below the item's key and in a tree beside that
/// was never made. RocksDB kept the item's record: where it opens the
/// subtree under that key it reads the record and refuses with
/// `CorruptedPath`, for a parent that is no tree. LigninDB holds no
/// record there and refuses with `InvalidPath`, for no element above
/// the subtree. After the refusal each has the root hash the other has.
/// The subtree under the item is the first that LigninDB cannot open,
/// on every grove version, in either order of opens: the refusal is
/// passed over for its family, and the case runs to its end.
#[test]
fn a_batch_below_a_kept_item_is_refused_with_another_error_by_each_engine_and_passed_over() {
    use lignin_testkit::{
        diff::{Case, Family},
        workload::{BatchOp, Op, Write},
    };

    let path = |segments: &[&[u8]]| -> Vec<Vec<u8>> {
        segments.iter().map(|segment| segment.to_vec()).collect()
    };
    let put = |at: &[&[u8]], key: &[u8], element: grovedb::Element| BatchOp::InsertOrReplace {
        path: path(at),
        key: key.to_vec(),
        element,
    };
    let delete = |at: &[&[u8]], key: &[u8]| BatchOp::Delete {
        path: path(at),
        key: key.to_vec(),
    };
    let ops = vec![
        Op::Write(Write::Insert {
            path: Vec::new(),
            key: b"p".to_vec(),
            element: grovedb::Element::empty_tree(),
        }),
        Op::Batch(vec![put(&[b"p"], b"t", grovedb::Element::empty_tree())]),
        Op::Batch(vec![put(
            &[b"p", b"t"],
            &[1],
            grovedb::Element::new_item(vec![7; 8]),
        )]),
        Op::Batch(vec![delete(&[b"p"], b"t")]),
        Op::Batch(vec![
            delete(&[b"p", b"t", &[1]], b"k"),
            delete(&[b"p", b"beside"], &[1]),
        ]),
        Op::Commit,
    ];
    const REFUSED: usize = 4;
    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        let case = Case::of(51, grove_version, ops.clone());
        let run = ran(&case);
        each_passed_refusal_was_asked_of_a_copy(&case, &run, &format!("grove version {number}"));
        if let Some(divergence) = &run.divergence {
            let report = divergence.report(&case, "RocksDB", "LigninDB");
            panic!("grove version {number}:\n{}", report.join("\n"));
        }
        assert_eq!(run.ended_at, None, "grove version {number}");
        assert_eq!(run.tally.steps as usize, ops.len(), "{number}");
        assert!(
            run.failed_steps.is_empty(),
            "{number}: {:?}",
            run.failed_steps
        );
        let [passed] = run.passed_refusals.as_slice() else {
            panic!("grove version {number}: {:?}", run.passed_refusals);
        };
        assert_eq!(passed.step, REFUSED, "grove version {number}");
        assert!(
            passed
                .parts
                .iter()
                .all(|part| [Part::Cost, Part::Error].contains(part)),
            "{number}: {:?}",
            passed.parts
        );
        let line = |lines: &[String], start: &str| {
            let mut found = lines.iter().filter(|line| line.starts_with(start));
            found.next().cloned().unwrap_or_default()
        };
        let (reference, candidate) = (&passed.reference, &passed.candidate);
        assert_eq!(line(reference, "failed "), "failed CorruptedPath");
        assert_eq!(line(candidate, "failed "), "failed InvalidPath");
        assert_eq!(
            line(reference, "# failed"),
            "# failed: corrupted path: cannot open a subtree as parent exists but is not a tree"
        );
        assert!(
            line(candidate, "# failed").ends_with("at path [p/t] for key 0x01"),
            "{candidate:?}"
        );
        // Each has the root hash the other has.
        assert_eq!(line(reference, "root "), line(candidate, "root "));
        assert!(line(reference, "root ").len() > 5, "{reference:?}");
        let passed = run
            .tally
            .families
            .answers_of(Family::RefusedBelowPlainDelete);
        assert_eq!(passed, 1, "grove version {number}");
    }
}

/// A write below a tree that a plain delete removed, which both engines
/// refuse, is asked of a copy whatever the case remembers of the
/// records that the delete left: the copy is told which records to
/// take away by the two blocks. On grove version 3, in two cases in
/// which the case remembers none of them: after an operation that
/// commits by itself, here a conversion that this grove version does
/// not have and both engines refuse, and where the removed tree held
/// more records than a case lists. In each the refusal is passed over
/// for its family, by one question.
#[test]
fn a_refusal_below_a_plain_delete_is_asked_of_a_copy_whatever_the_case_remembers() {
    use lignin_testkit::{
        diff::{Case, Family},
        workload::{BatchOp, Op, Write},
    };

    let path = |segments: &[&[u8]]| -> Vec<Vec<u8>> {
        segments.iter().map(|segment| segment.to_vec()).collect()
    };
    let put = |at: &[&[u8]], key: &[u8], element: grovedb::Element| BatchOp::InsertOrReplace {
        path: path(at),
        key: key.to_vec(),
        element,
    };
    let tree = grovedb::Element::empty_tree;
    let held = grovedb::Element::empty_sum_tree;
    let sum = || grovedb::Element::new_sum_item(4);
    let made = || {
        vec![
            Op::Write(Write::Insert {
                path: Vec::new(),
                key: b"p".to_vec(),
                element: tree(),
            }),
            Op::Batch(vec![
                put(&[b"p"], b"t", tree()),
                put(&[b"p", b"t"], &[1], held()),
                put(&[b"p", b"t", &[1]], b"k", sum()),
            ]),
        ]
    };
    let removed = || {
        vec![
            Op::Commit,
            Op::Batch(vec![BatchOp::Delete {
                path: path(&[b"p"]),
                key: b"t".to_vec(),
            }]),
            Op::Commit,
        ]
    };
    // The tree is gone: both engines refuse.
    let refused = || Op::Batch(vec![put(&[b"p", b"t", &[1]], b"k", sum())]);
    let forgotten = {
        let mut ops = made();
        ops.extend(removed());
        ops.push(Op::Write(Write::ConvertToBigSumTree {
            path: path(&[b"p", b"t"]),
            key: vec![1],
            own_transaction: true,
        }));
        ops.push(refused());
        ops
    };
    // More than the 4,096 node records that a case lists below a tree.
    let never_listed = {
        let mut ops = made();
        let many = (0..4100_u16).map(|n| {
            let key = [&[9_u8][..], &n.to_be_bytes()].concat();
            put(&[b"p", b"t"], &key, grovedb::Element::new_item(vec![7]))
        });
        ops.push(Op::Batch(many.collect()));
        ops.extend(removed());
        ops.push(refused());
        ops
    };
    let grove_version = &GROVE_VERSIONS[2];
    for (what, ops) in [
        ("after an operation that commits by itself", forgotten),
        ("a tree of more records than a case lists", never_listed),
    ] {
        let at = ops.len() - 1;
        let case = Case::of(19, grove_version, ops);
        let run = ran(&case);
        each_passed_refusal_was_asked_of_a_copy(&case, &run, what);
        assert_eq!(run.ended_at, None, "{what}");
        assert_eq!(run.tally.steps as usize, case.ops.len(), "{what}");
        let [passed] = run.passed_refusals.as_slice() else {
            panic!("{what}: {:?}", run.passed_refusals);
        };
        assert_eq!(passed.step, at, "{what}");
        assert_eq!(
            passed.family,
            Some(Family::RefusedBelowPlainDelete),
            "{what}"
        );
        assert_eq!(run.tally.asked_again, 1, "{what}");
    }
}

/// A write into a subtree below a tree that a plain delete removed,
/// which both engines refuse: RocksDB gets further before it refuses,
/// for the records it kept, so the cost of the refusal differs, and on
/// grove versions 4 and 5 the error. The step is counted apart and
/// passed over, nothing is written on either engine, and the case goes
/// on: the tree is made again and written, alike on both.
#[test]
fn a_write_that_both_engines_refuse_below_a_plain_delete_is_counted_apart_and_passed_over() {
    use lignin_testkit::{
        diff::{Case, Family},
        workload::{BatchOp, Op, Write},
    };

    let path = |segments: &[&[u8]]| -> Vec<Vec<u8>> {
        segments.iter().map(|segment| segment.to_vec()).collect()
    };
    let put = |at: &[&[u8]], key: &[u8], element: grovedb::Element| BatchOp::InsertOrReplace {
        path: path(at),
        key: key.to_vec(),
        element,
    };
    let tree = grovedb::Element::empty_tree;
    let held = grovedb::Element::empty_sum_tree;
    let sum = || grovedb::Element::new_sum_item(4);
    let ops = vec![
        Op::Write(Write::Insert {
            path: Vec::new(),
            key: b"p".to_vec(),
            element: tree(),
        }),
        Op::Batch(vec![
            put(&[b"p"], b"t", tree()),
            put(&[b"p", b"t"], &[1], held()),
            put(&[b"p", b"t", &[1]], b"k", sum()),
        ]),
        Op::Commit,
        Op::Batch(vec![BatchOp::Delete {
            path: path(&[b"p"]),
            key: b"t".to_vec(),
        }]),
        Op::Commit,
        // The tree is gone: both engines refuse.
        Op::Batch(vec![put(&[b"p", b"t", &[1]], b"k", sum())]),
        Op::Batch(vec![
            put(&[b"p"], b"t", tree()),
            put(&[b"p", b"t"], &[1], held()),
            put(&[b"p", b"t", &[1]], b"k", sum()),
        ]),
        Op::Commit,
    ];
    const REFUSED: usize = 5;
    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        let case = Case::of(19, grove_version, ops.clone());
        let run = ran(&case);
        each_passed_refusal_was_asked_of_a_copy(&case, &run, &format!("grove version {number}"));
        if let Some(divergence) = &run.divergence {
            let report = divergence.report(&case, "RocksDB", "LigninDB");
            panic!("grove version {number}:\n{}", report.join("\n"));
        }
        assert_eq!(run.ended_at, None, "grove version {number}");
        assert_eq!(run.tally.steps as usize, case.ops.len(), "{number}");
        // It differs, so it is no common failure, and no other step
        // fails.
        assert!(run.failed_steps.is_empty(), "{:?}", run.failed_steps);
        assert_eq!(run.passed_refusals.len(), 1, "grove version {number}");
        let refused = &run.passed_refusals[0];
        assert_eq!(refused.step, REFUSED, "grove version {number}");
        assert!(refused.parts.contains(&Part::Cost), "{refused:?}");
        assert!(
            refused
                .parts
                .iter()
                .all(|part| matches!(part, Part::Cost | Part::Error)),
            "{refused:?}"
        );
        let failed = |lines: &[String]| lines.iter().any(|line| line.starts_with("failed "));
        assert!(
            failed(&refused.reference) && failed(&refused.candidate),
            "{refused:?}"
        );
        let families = run.tally.families;
        assert_eq!(families.histories[9], 1, "grove version {number}");
        assert_eq!(families.answers[9], 1, "grove version {number}");
        assert_eq!(families.answer_seed[9], Some(19));
        assert!(!Family::RefusedBelowPlainDelete.ends_a_case());
        assert_eq!(run.tally.closes.checked, 1, "{number}");
    }
}

/// A tree is removed by a plain delete with a sum tree in it and made
/// again, and the key of the sum tree is not written again. A write
/// into the subtree under that key is taken by RocksDB, which opens the
/// subtree by the record it kept though its tree of elements holds no
/// element there, and is refused by LigninDB, which has no such
/// subtree. The case ends at that answer, counted apart, with LigninDB's
/// store checked and what the reference's own check answers kept.
#[test]
fn a_write_that_rocksdb_alone_takes_below_a_plain_delete_ends_the_case_counted_apart() {
    use lignin_testkit::{
        diff::{Case, Family},
        workload::{BatchOp, Op, Write},
    };

    let path = |segments: &[&[u8]]| -> Vec<Vec<u8>> {
        segments.iter().map(|segment| segment.to_vec()).collect()
    };
    let put = |at: &[&[u8]], key: &[u8], element: grovedb::Element| {
        Op::Batch(vec![BatchOp::InsertOrReplace {
            path: path(at),
            key: key.to_vec(),
            element,
        }])
    };
    let delete = |at: &[&[u8]], key: &[u8]| BatchOp::Delete {
        path: path(at),
        key: key.to_vec(),
    };
    let tree = grovedb::Element::empty_tree;
    let item = || grovedb::Element::new_item(vec![7; 8]);
    let sum_tree = grovedb::Element::empty_sum_tree;
    // A tree with a sum tree under `01`, removed by a plain delete and
    // made again: RocksDB keeps the record of `01`.
    let kept = |name: &[u8]| {
        vec![
            put(&[b"p"], name, tree()),
            put(&[b"p", name], &[1], sum_tree()),
            Op::Commit,
            Op::Batch(vec![delete(&[b"p"], name)]),
            Op::Commit,
            put(&[b"p"], name, tree()),
        ]
    };
    let beside = [
        put(&[b"p", b"t"], &[0], item()),
        put(&[b"p", b"t"], &[2], item()),
    ];
    let into_it = put(&[b"p", b"t", &[1]], b"k", grovedb::Element::new_sum_item(4));
    // A batch that names the key and that both engines refuse, for an
    // operation it lists twice: it puts nothing under the key.
    let twice = BatchOp::InsertOrReplace {
        path: path(&[b"p", b"t"]),
        key: vec![1],
        element: sum_tree(),
    };
    let refused_alike = Op::Batch(vec![twice.clone(), twice]);
    // A batch that deletes below the old key, the old key and the tree,
    // as one that removes the tree with what it holds would: LigninDB's
    // refusal names the subtree under the old key.
    let removal = Op::Batch(vec![
        delete(&[b"p", b"t", &[1]], b"k"),
        delete(&[b"p", b"t"], &[1]),
        delete(&[b"p"], b"t"),
    ]);
    // A second such tree `u`, made again with nothing in it: over its
    // kept element the reference's own check fails
    // (`grovedb/src/engine/lignin/tests/plain_delete.rs`), until the
    // element is put again.
    let repair = put(&[b"p", b"u"], &[1], sum_tree());
    // The histories: whether `u` is made, what follows the trees made
    // again, how many of those operations both engines refuse alike
    // before the last, and whether the reference's own check, asked in
    // its block with the last write, finds nothing.
    let histories = [
        (
            false,
            [&beside[..], &[Op::Commit, into_it.clone()][..]].concat(),
            0,
            true,
        ),
        // With `u` as it is the check does not pass; with `u` repaired
        // in the block of the write, and not committed, it finds
        // nothing: it reads the block, which holds the write too.
        (
            true,
            [&beside[..], &[Op::Commit, into_it.clone()][..]].concat(),
            0,
            false,
        ),
        (
            true,
            [&beside[..], &[Op::Commit, repair, into_it.clone()][..]].concat(),
            0,
            true,
        ),
        (
            false,
            [
                &beside[..],
                &[Op::Commit, refused_alike, into_it.clone()][..],
            ]
            .concat(),
            1,
            true,
        ),
        (false, vec![Op::Commit, removal], 0, true),
    ];
    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        for (history, (with_u, after, refused_before, nothing)) in histories.iter().enumerate() {
            let what = format!("history {history} on grove version {number}");
            let mut ops = vec![Op::Write(Write::Insert {
                path: Vec::new(),
                key: b"p".to_vec(),
                element: tree(),
            })];
            if *with_u {
                ops.extend(kept(b"u"));
            }
            ops.extend(kept(b"t"));
            ops.extend(after.iter().cloned());
            let taken_by_one = ops.len() - 1;
            ops.push(Op::Commit);
            let case = Case::of(29, grove_version, ops);
            let run = ran(&case);
            if let Some(divergence) = &run.divergence {
                let report = divergence.report(&case, "RocksDB", "LigninDB");
                panic!("{what}:\n{}", report.join("\n"));
            }
            println!(
                "{what}: ended at {:?}, {} failed alike, the reference's own check with the write: {:?}",
                run.ended_at,
                run.failed_steps.len(),
                run.reference_check
            );
            assert_eq!(run.ended_at, Some(Family::TakenBelowPlainDelete), "{what}");
            let ended = run.ended_with.as_ref().expect("the answers it ended with");
            assert_eq!(ended.step, taken_by_one, "{what}: {ended:?}");
            let failed = |lines: &[String]| {
                let mut failed = lines.iter().filter(|line| line.starts_with("failed "));
                failed.next().cloned()
            };
            assert_eq!(failed(&ended.reference), None, "{what}: {ended:?}");
            let refused = Some("failed InvalidPath".to_string());
            assert_eq!(failed(&ended.candidate), refused, "{what}: {ended:?}");
            assert!(ended.parts.contains(&Part::Error), "{what}: {ended:?}");
            assert_eq!(run.failed_steps.len(), *refused_before, "{what}");
            let families = run.tally.families;
            assert_eq!(families.histories[10], 1, "{what}");
            assert_eq!(families.answers[10], 1, "{what}");
            assert_eq!(families.answer_seed[10], Some(29), "{what}");
            assert_eq!(run.tally.closes.checked, 1, "{what}");
            let check = run.reference_check.expect("the reference's own check");
            let found_nothing = check == lignin_testkit::diff::ReferenceCheck::Nothing;
            assert_eq!(found_nothing, *nothing, "{what}: {check:?}");
        }
    }
}

/// The first of the eleven operations that a case of the fuzzer shrinks
/// to (seed 0x49bdb21b539993b2 on grove version 5, shrunk for the step
/// that one engine takes and the other refuses), up to the commit of
/// its first block. They are not that case at its full length, which
/// has met an element with backward references and whose last batch
/// removes trees that hold elements
/// (`a_batch_of_plain_deletes_that_removes_a_full_tree_ends_the_case_after_backward_references`). Below `removed-by-a-plain-delete`, in the tree
/// `6c02`, a tree with a sum tree under `01` is put under a key of 18
/// bytes and removed by a batch's plain delete, a tree is put beside it
/// under `0002`, and the tree is made again. RocksDB keeps the record
/// of `01`, and the commit makes it durable.
fn a_tree_made_again_over_a_kept_record_and_committed() -> Vec<lignin_testkit::workload::Op> {
    use lignin_testkit::workload::{BatchOp, Op, Write};

    let flags = || Some(vec![0, 0, 4]);
    let put = |at: &[&[u8]], key: &[u8], element: grovedb::Element| BatchOp::InsertOrReplace {
        path: at.iter().map(|segment| segment.to_vec()).collect(),
        key: key.to_vec(),
        element,
    };
    let insert = |at: &[&[u8]], key: &[u8]| {
        Op::Write(Write::Insert {
            path: at.iter().map(|segment| segment.to_vec()).collect(),
            key: key.to_vec(),
            element: grovedb::Element::empty_tree(),
        })
    };
    let tree = || grovedb::Element::empty_tree_with_flags(flags());
    let sum_tree = grovedb::Element::empty_sum_tree_with_flags(flags());
    let [top, l1, l2, old] = KEPT_RECORD_PATH;
    vec![
        insert(&[], top),
        insert(&[top], l1),
        insert(&[top, l1], l2),
        Op::Batch(vec![
            put(&[top, l1, l2], old, tree()),
            put(&[top, l1, l2, old], &[1], sum_tree),
        ]),
        Op::Batch(vec![BatchOp::Delete {
            path: vec![top.to_vec(), l1.to_vec(), l2.to_vec()],
            key: old.to_vec(),
        }]),
        Op::Batch(vec![put(&[top, l1, l2], &[0, 2], tree())]),
        Op::Batch(vec![put(&[top, l1, l2], old, tree())]),
        Op::Commit,
    ]
}

/// The path of the tree that
/// [`a_tree_made_again_over_a_kept_record_and_committed`] makes again.
const KEPT_RECORD_PATH: [&[u8]; 4] = [
    b"removed-by-a-plain-delete",
    &[0x6c, 1],
    &[0x6c, 2],
    &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4],
];

/// The last operation of that case: a batch of plain deletes of the
/// tree beside, of a key in the subtree under `01`, and of `01`.
/// RocksDB opens the subtree under `01` by the record it kept;
/// LigninDB has no such subtree.
fn a_batch_of_plain_deletes_below_the_kept_record() -> lignin_testkit::workload::Op {
    use lignin_testkit::workload::{BatchOp, Op};

    let [top, l1, l2, old] = KEPT_RECORD_PATH;
    let delete = |at: &[&[u8]], key: &[u8]| BatchOp::Delete {
        path: at.iter().map(|segment| segment.to_vec()).collect(),
        key: key.to_vec(),
    };
    Op::Batch(vec![
        delete(&[top, l1, l2], &[0, 2]),
        delete(&[top, l1, l2, old, &[1]], &[0xee; 32]),
        delete(&[top, l1, l2, old], &[1]),
    ])
}

/// What RocksDB answers that batch with on grove version 5.
const TAKEN_BELOW_THE_KEPT_RECORD: [&str; 2] = [
    "cost seeks=18 loaded=955 added=0 replaced=347 removed=115 hashes=29 sinsemilla=0",
    "root 6790a58211e4dcc7b59d32faf19805c02cbc18530e9ca22b37cfc586aa35934d",
];

/// What LigninDB answers it with on grove version 5.
const REFUSED_BELOW_THE_KEPT_RECORD: [&str; 4] = [
    "cost seeks=3 loaded=204 added=0 replaced=0 removed=- hashes=4 sinsemilla=0",
    "failed InvalidPath",
    "root c0fe5b241352c5831e1669889c99f8a137563344528f6daf02fa0b6c188dfba3",
    "# failed: invalid path: could not get key for parent of subtree for batch at path \
     [removed-by-a-plain-delete/0x6c01/0x6c02/0x000000000000000000000000000000000004] for key \
     0x01",
];

/// Runs a case of `ops` that is to end at its last operation, a write
/// that RocksDB alone takes below a plain delete, with no operation
/// before it refused but those at `refused_alike`: what the reference
/// and the candidate answered the last operation with.
fn ended_below_the_kept_record(
    what: &str,
    grove_version: &'static grovedb_version::version::GroveVersion,
    ops: Vec<lignin_testkit::workload::Op>,
    refused_alike: &[usize],
) -> (Vec<String>, Vec<String>) {
    use lignin_testkit::diff::{Case, Family};

    let last = ops.len() - 1;
    let case = Case::of(0x49bd_b21b_5399_93b2, grove_version, ops);
    let run = ran(&case);
    if let Some(divergence) = &run.divergence {
        let report = divergence.report(&case, "RocksDB", "LigninDB");
        panic!("{what}:\n{}", report.join("\n"));
    }
    assert_eq!(run.ended_at, Some(Family::TakenBelowPlainDelete), "{what}");
    let ended = run.ended_with.expect("the answers it ended with");
    assert_eq!(ended.step, last, "{what}: {ended:?}");
    assert!(ended.parts.contains(&Part::Error), "{what}: {ended:?}");
    assert_eq!(run.failed_steps, refused_alike, "{what}");
    assert!(run.passed_refusals.is_empty(), "{what}");
    assert_eq!(run.tally.families.answers[10], 1, "{what}");
    // Two copies of RocksDB were asked, and the one without the records
    // that the delete left answered as LigninDB did.
    assert_eq!(run.tally.asked_again, 1, "{what}");
    assert_eq!(run.tally.asked_again_otherwise, 0, "{what}");
    assert_eq!(run.tally.broken, 0, "{what}");
    // Each copy is given every operation before the write, once.
    assert_eq!(run.tally.made_again, 2 * last as u64, "{what}");
    println!("{what}:");
    for (engine, lines) in [
        ("RocksDB", &ended.reference),
        ("LigninDB", &ended.candidate),
    ] {
        for line in lines {
            println!("  {engine}: {line}");
        }
    }
    (ended.reference, ended.candidate)
}

/// A batch of plain deletes below a record that a plain delete left and
/// a commit made durable, in the block after that commit: RocksDB takes
/// it and LigninDB refuses it for no element above the subtree, on
/// every grove version, and the case ends there, counted apart. On
/// grove version 5 the answers are those of the fuzzer's shrunk case.
#[test]
fn a_batch_of_plain_deletes_below_a_kept_record_that_was_committed_ends_the_case() {
    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        let what = format!("with no commit refused, on grove version {number}");
        let mut ops = a_tree_made_again_over_a_kept_record_and_committed();
        ops.push(a_batch_of_plain_deletes_below_the_kept_record());
        let (reference, candidate) = ended_below_the_kept_record(&what, grove_version, ops, &[]);
        let failed = |lines: &[String]| lines.iter().any(|line| line.starts_with("failed "));
        assert!(!failed(&reference), "{what}: {reference:?}");
        assert_eq!(candidate[1], REFUSED_BELOW_THE_KEPT_RECORD[1], "{what}");
        assert_eq!(candidate[3], REFUSED_BELOW_THE_KEPT_RECORD[3], "{what}");
        if number == 5 {
            assert_eq!(reference, TAKEN_BELOW_THE_KEPT_RECORD, "{what}");
            assert_eq!(candidate, REFUSED_BELOW_THE_KEPT_RECORD, "{what}");
        }
    }
}

/// The eleven operations whole: after the commit that made the kept record
/// durable, the next block opens an undo scope and is committed with
/// the scope open, or is poisoned by a savepoint asked for inside the
/// scope and committed. Both engines refuse that commit in the same
/// words and go on from the committed state, in which the record is.
/// The batch below it is answered as with no such commit before it, on
/// every grove version: the case ends there for its family. Its common
/// failures are the refused commit and, where a second scope is asked
/// for of the poisoned transaction, that step before it.
///
/// Two shapes beside it are answered alike by both engines to their
/// end. Where the plain delete and the tree made again are of the block
/// whose commit is refused, the old tree stands with its sum tree on
/// both. Where the key of the record is written again after the refused
/// commit, both hold the subtree.
#[test]
fn a_commit_refused_for_its_undo_scopes_leaves_the_records_of_the_last_commit_known() {
    use lignin_testkit::{
        diff::Case,
        workload::{BatchOp, Op, TransactionOp},
    };

    let step = Op::Transaction;
    let open = vec![step(TransactionOp::BeginUndoScope), Op::Commit];
    let poisoned = vec![
        step(TransactionOp::BeginUndoScope),
        step(TransactionOp::SetSavepoint),
        Op::Commit,
    ];
    let poisoned_and_asked_for_a_scope = vec![
        step(TransactionOp::BeginUndoScope),
        step(TransactionOp::SetSavepoint),
        step(TransactionOp::BeginUndoScope),
        Op::Commit,
    ];
    let committed = a_tree_made_again_over_a_kept_record_and_committed;
    let below = a_batch_of_plain_deletes_below_the_kept_record;
    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        let what = format!("with no commit refused, on grove version {number}");
        let ops = [committed(), vec![below()]].concat();
        let with_none = ended_below_the_kept_record(&what, grove_version, ops, &[]);
        for (name, refused) in [
            ("a scope open", &open),
            ("poisoned", &poisoned),
            (
                "poisoned, a scope opened after",
                &poisoned_and_asked_for_a_scope,
            ),
        ] {
            let what = format!("{name}, on grove version {number}");
            let ops = [committed(), refused.clone(), vec![below()]].concat();
            // The second scope of a poisoned transaction is refused
            // alike too.
            let commit = ops.len() - 2;
            let refused_alike: Vec<usize> = match refused.len() {
                4 => vec![commit - 1, commit],
                _ => vec![commit],
            };
            let answers = ended_below_the_kept_record(&what, grove_version, ops, &refused_alike);
            assert_eq!(answers, with_none, "{what}");
            if number == 5 {
                assert_eq!(answers.0, TAKEN_BELOW_THE_KEPT_RECORD, "{what}");
                assert_eq!(answers.1, REFUSED_BELOW_THE_KEPT_RECORD, "{what}");
            }
        }

        // The plain delete and the tree made again are of the block
        // whose commit is refused.
        let mut of_the_block = committed();
        let last = of_the_block.len() - 1;
        of_the_block.remove(last);
        of_the_block.insert(4, Op::Commit);
        // The key of the record is written again after the commit.
        let [top, l1, l2, old] = KEPT_RECORD_PATH;
        let again = Op::Batch(vec![BatchOp::InsertOrReplace {
            path: [top, l1, l2, old].iter().map(|key| key.to_vec()).collect(),
            key: vec![1],
            element: grovedb::Element::empty_sum_tree(),
        }]);
        for (name, ops) in [
            (
                "the delete in the block of the refused commit",
                [of_the_block, open.clone(), vec![below()]].concat(),
            ),
            (
                "the key written again",
                [committed(), open.clone(), vec![again, below()]].concat(),
            ),
        ] {
            let what = format!("{name}, on grove version {number}");
            let commit = ops.iter().rposition(|op| *op == Op::Commit).expect("one");
            let case = Case::of(0x49bd_b21b_5399_93b2, grove_version, ops);
            let run = ran(&case);
            if let Some(divergence) = &run.divergence {
                let report = divergence.report(&case, "RocksDB", "LigninDB");
                panic!("{what}:\n{}", report.join("\n"));
            }
            assert_eq!(run.ended_at, None, "{what}");
            assert_eq!(run.tally.steps as usize, case.ops.len(), "{what}");
            assert_eq!(run.failed_steps[0], commit, "{what}");
            println!("{what}: failed alike at {:?}", run.failed_steps);
            assert!(run.passed_refusals.is_empty(), "{what}");
            assert_eq!(run.tally.families.answers[10], 0, "{what}");
        }
    }
}

/// A drain of the pending drops beside an undo scope that is open on the
/// block's transaction, or behind one that was rolled back in it.
///
/// No stream of the fuzzer has either. The drain writes committed state
/// beside the block, which the storage of the RocksDB engine forbids a
/// caller of undo scopes, and the streams close every scope before it
/// and roll none back before it in its transaction
/// (`Op::commits_beside_the_block`). No caller may rely on what an engine
/// answers there. This holds what was seen where it was tried, and no
/// more: a tree with two items is dropped flat and the drop committed, a
/// scope is opened on the next block, and the drain, a read and a write
/// of the block behind it, the close of the scope and the commit are
/// answered alike by both engines, with their root hashes and what they
/// store. The drain frees records that the block does not reach, so it
/// changes nothing that the scope of the RocksDB engine read before.
///
/// It is so with the scope finished and with it rolled back, with the
/// key of the dropped tree read inside the scope before the drain and
/// after it, which both engines refuse alike, with a scope that wrote
/// into the tree that stays rolled back before the drain, and with no
/// scope. Grove version 5 takes every other step of the five histories.
#[test]
fn a_drain_beside_a_transaction_with_undo_scopes_is_answered_alike_where_it_was_tried() {
    use lignin_testkit::{
        diff::Case,
        workload::{Op, Read, TransactionOp, Write},
    };

    let (top, gone, kept): (&[u8], &[u8], &[u8]) = (b"top", b"gone", b"kept");
    let at = |path: &[&[u8]]| -> Vec<Vec<u8>> { path.iter().map(|key| key.to_vec()).collect() };
    let insert = |path: &[&[u8]], key: &[u8], element: grovedb::Element| {
        Op::Write(Write::Insert {
            path: at(path),
            key: key.to_vec(),
            element,
        })
    };
    let read = |path: &[&[u8]], key: &[u8]| {
        Op::Transaction(TransactionOp::BlockRead(Read::Get {
            path: at(path),
            key: key.to_vec(),
        }))
    };
    let item = |byte: u8| grovedb::Element::new_item(vec![byte]);
    let step = Op::Transaction;
    // A tree with two items beside a tree that stays, dropped flat, and
    // the drop committed.
    let dropped = vec![
        insert(&[], top, grovedb::Element::empty_tree()),
        insert(&[top], gone, grovedb::Element::empty_tree()),
        insert(&[top, gone], b"a", item(1)),
        insert(&[top, gone], b"b", item(2)),
        insert(&[top], kept, grovedb::Element::empty_tree()),
        Op::Commit,
        Op::Write(Write::DropFlat {
            path: at(&[top]),
            key: gone.to_vec(),
        }),
        Op::Commit,
    ];
    let behind = || vec![read(&[top], kept), insert(&[top, kept], b"x", item(3))];
    let begin = || step(TransactionOp::BeginUndoScope);
    // Each history behind the drop, and its steps that grove version 5
    // refuses on both engines.
    let histories: [(&str, Vec<Op>, Vec<usize>); 5] = [
        (
            "a scope rolled back before the drain",
            [
                vec![
                    begin(),
                    insert(&[top, kept], b"w", item(4)),
                    step(TransactionOp::RollbackUndoScope),
                    Op::FlushPendingDrops,
                ],
                behind(),
                vec![Op::Commit],
            ]
            .concat(),
            Vec::new(),
        ),
        (
            "the scope finished",
            [
                vec![begin(), Op::FlushPendingDrops],
                behind(),
                vec![step(TransactionOp::FinishUndoScope), Op::Commit],
            ]
            .concat(),
            Vec::new(),
        ),
        (
            "the scope rolled back",
            [
                vec![begin(), Op::FlushPendingDrops],
                behind(),
                vec![step(TransactionOp::RollbackUndoScope), Op::Commit],
            ]
            .concat(),
            Vec::new(),
        ),
        (
            "the dropped tree's key read in the scope",
            [
                vec![
                    begin(),
                    read(&[top], gone),
                    Op::FlushPendingDrops,
                    read(&[top], gone),
                ],
                behind(),
                vec![step(TransactionOp::FinishUndoScope), Op::Commit],
            ]
            .concat(),
            vec![dropped.len() + 1, dropped.len() + 3],
        ),
        (
            "no scope",
            [vec![Op::FlushPendingDrops], behind(), vec![Op::Commit]].concat(),
            Vec::new(),
        ),
    ];
    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        for (name, history, refused) in &histories {
            let what = format!("{name}, on grove version {number}");
            let ops = [dropped.clone(), history.clone()].concat();
            let case = Case::of(0x8656_1c0c_9d9c_8c59, grove_version, ops);
            let run = ran(&case);
            if let Some(divergence) = &run.divergence {
                let report = divergence.report(&case, "RocksDB", "LigninDB");
                panic!("{what}:\n{}", report.join("\n"));
            }
            assert_eq!(run.ended_at, None, "{what}");
            assert_eq!(run.cut_short, None, "{what}");
            assert_eq!(run.tally.steps as usize, case.ops.len(), "{what}");
            println!("{what}: failed alike at {:?}", run.failed_steps);
            if number == 5 {
                assert_eq!(&run.failed_steps, refused, "{what}");
            }
        }
    }
}

/// The conversion of the sum tree at `tree` to its counterpart with a
/// 128-bit sum in a transaction of its own (`ConvertToBigSumTree`),
/// which GroveDB commits by itself, beside the block.
fn a_conversion_that_commits_by_itself(tree: &[&[u8]]) -> lignin_testkit::workload::Op {
    use lignin_testkit::workload::{Op, Write};

    let (key, above) = tree.split_last().expect("a key");
    Op::Write(Write::ConvertToBigSumTree {
        path: above.iter().map(|segment| segment.to_vec()).collect(),
        key: key.to_vec(),
        own_transaction: true,
    })
}

/// A sum tree that holds a sum item, put at `tree` and committed: a
/// tree that grove version 5 converts.
fn a_sum_tree_committed(tree: &[&[u8]]) -> Vec<lignin_testkit::workload::Op> {
    use lignin_testkit::workload::{BatchOp, Op};

    let (key, above) = tree.split_last().expect("a key");
    let put = |at: &[&[u8]], key: &[u8], element: grovedb::Element| {
        Op::Batch(vec![BatchOp::InsertOrReplace {
            path: at.iter().map(|segment| segment.to_vec()).collect(),
            key: key.to_vec(),
            element,
        }])
    };
    vec![
        put(above, key, grovedb::Element::empty_sum_tree()),
        put(tree, b"i", grovedb::Element::new_sum_item(3)),
        Op::Commit,
    ]
}

/// A conversion that commits by itself writes the tree it converts and
/// a node of every tree above that one, and no other tree. A record
/// that a plain delete left in a tree beside those is one the case
/// remembers after it: the batch below the kept record of
/// [`a_tree_made_again_over_a_kept_record_and_committed`] ends the case
/// for its family after such a conversion as with none before it, on
/// every grove version. The converted tree is a sum tree under another
/// tree of the root, or one beside the tree made again. Grove version 5
/// has the conversion, and both engines take it; on the others both
/// refuse it alike.
///
/// The last history is the shape that the fuzzer's case of seed
/// 0xb63b2da56f341316 on grove version 5 shrinks to, eight operations
/// of one block, with other values in its two items: a tree with a sum
/// tree under `01` is put and removed by a plain delete, a conversion
/// in a transaction of its own names a path at which nothing stands,
/// which both engines refuse, the tree is made again with two items,
/// and a batch puts a sum item below `01`.
#[test]
fn a_record_beside_a_conversion_that_commits_by_itself_stays_known() {
    use lignin_testkit::workload::{BatchOp, Op, Write};

    let [top, l1, l2, _] = KEPT_RECORD_PATH;
    let committed = a_tree_made_again_over_a_kept_record_and_committed;
    let below = a_batch_of_plain_deletes_below_the_kept_record;
    let failed = |lines: &[String]| lines.iter().any(|line| line.starts_with("failed "));
    let another: [&[u8]; 2] = [b"q", b"s"];
    let beside: [&[u8]; 4] = [top, l1, l2, b"s"];
    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        for (name, tree) in [
            ("under another tree of the root", &another[..]),
            ("beside the tree made again", &beside[..]),
        ] {
            let what = format!("a sum tree {name} converted, on grove version {number}");
            let mut ops = committed();
            if tree.len() == 2 {
                ops.push(Op::Write(Write::Insert {
                    path: Vec::new(),
                    key: tree[0].to_vec(),
                    element: grovedb::Element::empty_tree(),
                }));
            }
            ops.extend(a_sum_tree_committed(tree));
            let conversion = ops.len();
            ops.push(a_conversion_that_commits_by_itself(tree));
            ops.push(below());
            // Only grove version 5 has the conversion.
            let refused_alike = if number == 5 {
                Vec::new()
            } else {
                vec![conversion]
            };
            let (reference, candidate) =
                ended_below_the_kept_record(&what, grove_version, ops, &refused_alike);
            assert!(!failed(&reference), "{what}: {reference:?}");
            assert_eq!(candidate[1], REFUSED_BELOW_THE_KEPT_RECORD[1], "{what}");
            assert_eq!(candidate[3], REFUSED_BELOW_THE_KEPT_RECORD[3], "{what}");
        }

        let what = format!("the shape of the shrunk case, on grove version {number}");
        let flags = || Some(vec![0, 0, 4]);
        let put = |at: &[&[u8]], key: &[u8], element: grovedb::Element| {
            Op::Batch(vec![BatchOp::InsertOrReplace {
                path: at.iter().map(|segment| segment.to_vec()).collect(),
                key: key.to_vec(),
                element,
            }])
        };
        let tree = || grovedb::Element::empty_tree_with_flags(flags());
        let item = |byte: u8| grovedb::Element::new_item_with_flags(vec![byte; 32], flags());
        let removed: &[u8] = b"removed-by-a-plain-delete";
        let old: &[u8] = &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2];
        let ops = vec![
            Op::Write(Write::Insert {
                path: Vec::new(),
                key: removed.to_vec(),
                element: grovedb::Element::empty_tree(),
            }),
            Op::Batch(vec![
                BatchOp::InsertOrReplace {
                    path: vec![removed.to_vec()],
                    key: old.to_vec(),
                    element: tree(),
                },
                BatchOp::InsertOrReplace {
                    path: vec![removed.to_vec(), old.to_vec()],
                    key: vec![1],
                    element: grovedb::Element::empty_sum_tree_with_flags(flags()),
                },
            ]),
            Op::Batch(vec![BatchOp::Delete {
                path: vec![removed.to_vec()],
                key: old.to_vec(),
            }]),
            a_conversion_that_commits_by_itself(&[
                b"conversions",
                &[b'r', 0, 0, 0, 51],
                b"count-sum-indexed",
            ]),
            put(&[removed], old, tree()),
            put(&[removed, old], &[0], item(0xc0)),
            put(&[removed, old], &[2], item(0xe3)),
            put(
                &[removed, old, &[1]],
                &[0xee; 32],
                grovedb::Element::new_sum_item_with_flags(6, flags()),
            ),
        ];
        let (reference, candidate) = ended_below_the_kept_record(&what, grove_version, ops, &[3]);
        assert!(!failed(&reference), "{what}: {reference:?}");
        assert_eq!(candidate[1], "failed InvalidPath", "{what}");
        assert_eq!(
            candidate[3],
            "# failed: invalid path: could not get key for parent of subtree for batch at path \
             [removed-by-a-plain-delete/0x000000000000000000000000000002] for key 0x01",
            "{what}"
        );
    }
}

/// A conversion that commits by itself of a sum tree inside the tree
/// made again writes a node of that tree, in which the kept record of
/// [`a_tree_made_again_over_a_kept_record_and_committed`] lies: the
/// case forgets the record, whatever the conversion was answered. The
/// batch below the record, which RocksDB takes and LigninDB refuses, is
/// judged by two copies of RocksDB, which are given the conversion as
/// RocksDB was and need nothing of what the case remembers: it ends
/// the case for its family on every grove version, as the same batch
/// does with the sum tree put and no conversion.
#[test]
fn a_write_below_a_kept_record_is_judged_by_two_copies_after_a_conversion_that_commits_by_itself() {
    let [top, l1, l2, old] = KEPT_RECORD_PATH;
    let inside: [&[u8]; 5] = [top, l1, l2, old, b"s"];
    let committed = a_tree_made_again_over_a_kept_record_and_committed;
    let below = a_batch_of_plain_deletes_below_the_kept_record;
    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        let what = format!("no conversion, on grove version {number}");
        let with_the_tree = [committed(), a_sum_tree_committed(&inside)].concat();
        let ops = [with_the_tree.clone(), vec![below()]].concat();
        ended_below_the_kept_record(&what, grove_version, ops, &[]);

        let what = format!("the sum tree inside converted, on grove version {number}");
        let conversion = a_conversion_that_commits_by_itself(&inside);
        let ops = [with_the_tree, vec![conversion, below()]].concat();
        let last = ops.len() - 1;
        // Only grove version 5 has the conversion.
        let refused_alike = if number == 5 {
            Vec::new()
        } else {
            vec![last - 1]
        };
        ended_below_the_kept_record(&what, grove_version, ops, &refused_alike);
    }
}

/// The rule of a conversion that commits by itself hides nothing new. A
/// tree with a sum tree under `01` is never removed by a plain delete:
/// an empty tree is put over it, which RocksDB keeps the records of
/// too, and two items are put into that tree, on either side of `01`:
/// a Merk with no node reads no key, and one with nodes reads a key
/// that none of them links by its record. A sum item put below `01` is
/// then taken by RocksDB, by the
/// record it kept, and refused by LigninDB. That write is of no family,
/// and the run ends at it: with no conversion before it, and as well
/// after a conversion that commits by itself of a tree beside, in a
/// case that remembers the record a plain delete left elsewhere.
#[test]
fn a_write_rocksdb_alone_takes_below_a_tree_written_over_ends_the_run_after_such_a_conversion() {
    use lignin_testkit::{
        diff::{Case, Family},
        workload::{BatchOp, Op, Write},
    };

    let put = |at: &[&[u8]], key: &[u8], element: grovedb::Element| {
        Op::Batch(vec![BatchOp::InsertOrReplace {
            path: at.iter().map(|segment| segment.to_vec()).collect(),
            key: key.to_vec(),
            element,
        }])
    };
    let top = |key: &[u8]| {
        Op::Write(Write::Insert {
            path: Vec::new(),
            key: key.to_vec(),
            element: grovedb::Element::empty_tree(),
        })
    };
    let tree = grovedb::Element::empty_tree;
    let item = || grovedb::Element::new_item(vec![7; 8]);
    let written_over = vec![
        top(b"w"),
        put(&[b"w"], b"t", tree()),
        put(&[b"w", b"t"], &[1], grovedb::Element::empty_sum_tree()),
        Op::Commit,
        // An empty tree over the tree that holds a sum tree, and an
        // item on either side of the old key.
        put(&[b"w"], b"t", tree()),
        put(&[b"w", b"t"], &[0], item()),
        put(&[b"w", b"t"], &[2], item()),
        Op::Commit,
    ];
    let into_it = put(&[b"w", b"t", &[1]], b"k", grovedb::Element::new_sum_item(4));
    let converted: [&[u8]; 2] = [b"q", b"s"];
    let conversion = [
        vec![top(b"q")],
        a_sum_tree_committed(&converted),
        vec![a_conversion_that_commits_by_itself(&converted)],
    ]
    .concat();
    let kept_elsewhere = a_tree_made_again_over_a_kept_record_and_committed;
    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        for (name, before) in [
            ("no conversion", Vec::new()),
            ("a conversion before it", conversion.clone()),
        ] {
            let what = format!("{name}, on grove version {number}");
            let converts = !before.is_empty();
            let history = [kept_elsewhere(), written_over.clone(), before];
            let ops = [history.concat(), vec![into_it.clone()]].concat();
            let last = ops.len() - 1;
            let case = Case::of(43, grove_version, ops);
            let run = ran(&case);
            let divergence = run.divergence.as_ref().unwrap_or_else(|| {
                panic!(
                    "{what}: the write ran alike, or ended at {:?}",
                    run.ended_at
                )
            });
            assert_eq!(run.ended_at, None, "{what}");
            assert_eq!(divergence.step, last, "{what}: {divergence:?}");
            assert_eq!(divergence.family, Some(Family::WrittenOver), "{what}");
            assert!(
                divergence.parts.contains(&Part::Error),
                "{what}: {divergence:?}"
            );
            let refused = Some("failed InvalidPath".to_string());
            let failed = |lines: &[String]| {
                let mut failed = lines.iter().filter(|line| line.starts_with("failed "));
                failed.next().cloned()
            };
            assert_eq!(failed(&divergence.reference), None, "{what}");
            assert_eq!(failed(&divergence.candidate), refused, "{what}");
            // Only grove version 5 has the conversion.
            let refused_alike = match (converts, number) {
                (true, 1..=4) => vec![last - 1],
                _ => Vec::new(),
            };
            assert_eq!(run.failed_steps, refused_alike, "{what}");
            for family in [Family::TakenBelowPlainDelete, Family::WrittenOver] {
                assert_eq!(run.tally.families.answers_of(family), 0, "{what}");
            }
        }
    }
}

/// An insert of an item that keeps backward references at a path that
/// does not stand: both engines refuse it, and the case has met an
/// element that takes part in backward references from there on.
fn an_insert_that_meets_backward_references() -> lignin_testkit::workload::Op {
    use lignin_testkit::workload::{Op, Write};

    let path = [&b"references"[..], b"bidirectional", b"chain-5"];
    Op::Write(Write::Insert {
        path: path.iter().map(|segment| segment.to_vec()).collect(),
        key: b"item".to_vec(),
        element: grovedb::Element::new_item_allowing_bidirectional_references(vec![7; 32]),
    })
}

/// [`a_tree_made_again_over_a_kept_record_and_committed`], and after it
/// an item put under `00` into the tree beside, `0002`, then `planted`,
/// and a commit: the batch of
/// [`a_batch_of_plain_deletes_below_the_kept_record`] then removes a
/// tree that holds elements, which GroveDB looks through.
fn a_full_tree_beside_the_kept_record(
    planted: Vec<lignin_testkit::workload::Op>,
) -> Vec<lignin_testkit::workload::Op> {
    use lignin_testkit::workload::{BatchOp, Op};

    let [top, l1, l2, _] = KEPT_RECORD_PATH;
    let beside: &[u8] = &[0, 2];
    let mut ops = a_tree_made_again_over_a_kept_record_and_committed();
    ops.push(Op::Batch(vec![BatchOp::InsertOrReplace {
        path: [top, l1, l2, beside]
            .iter()
            .map(|key| key.to_vec())
            .collect(),
        key: vec![0],
        element: grovedb::Element::new_item(vec![9; 32]),
    }]));
    ops.extend(planted);
    ops.push(Op::Commit);
    ops
}

/// The operations of [`a_batch_of_plain_deletes_below_the_kept_record`].
fn plain_deletes_below_the_kept_record() -> Vec<lignin_testkit::workload::BatchOp> {
    match a_batch_of_plain_deletes_below_the_kept_record() {
        lignin_testkit::workload::Op::Batch(deletes) => deletes,
        op => panic!("{op:?}"),
    }
}

/// A batch of plain deletes alone that removes a tree which holds
/// elements, and deletes below a record that a plain delete left, in a
/// case that has met an element with backward references: RocksDB
/// takes it by the record and LigninDB refuses it. GroveDB's look
/// through the removed tree finds no element that takes part in
/// backward references, so the batch opened nothing for one, and the
/// case ends there for its family, on every grove version, whether the
/// operations declare the check of backward references or not. The
/// answers are those of the same case without the insert that met such
/// an element.
#[test]
fn a_batch_of_plain_deletes_that_removes_a_full_tree_ends_the_case_after_backward_references() {
    use lignin_testkit::workload::Op;

    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        for checked in [true, false] {
            let below = || match checked {
                true => Op::Batch(plain_deletes_below_the_kept_record()),
                false => Op::FlagsBatch(plain_deletes_below_the_kept_record()),
            };
            let what = format!("checked: {checked}, met none, on grove version {number}");
            let mut ops = a_full_tree_beside_the_kept_record(Vec::new());
            ops.push(below());
            let with_none = ended_below_the_kept_record(&what, grove_version, ops, &[]);

            let what = format!("checked: {checked}, met one, on grove version {number}");
            let mut ops = vec![an_insert_that_meets_backward_references()];
            ops.extend(a_full_tree_beside_the_kept_record(Vec::new()));
            ops.push(below());
            let answers = ended_below_the_kept_record(&what, grove_version, ops, &[0]);
            assert_eq!(answers, with_none, "{what}");
        }
    }
}

/// The same batch where the tree it removes holds an element that takes
/// part in backward references, directly or one level down, on grove
/// versions 4 and 5, which store such an element. Where the operations
/// declare no check, GroveDB does not look, RocksDB takes the batch and
/// LigninDB refuses it: two copies of RocksDB are asked, which open
/// whatever the batch opens, and the case ends there for its family.
/// Where the operations are checked, both engines refuse the batch
/// alike for the element it does not delete itself, and the case goes
/// on.
#[test]
fn a_batch_that_removes_a_tree_with_an_element_that_takes_part_is_judged_by_two_copies() {
    use lignin_testkit::{
        diff::{Case, Family},
        workload::{Op, Write},
    };

    let [top, l1, l2, _] = KEPT_RECORD_PATH;
    let beside: &[u8] = &[0, 2];
    let insert = |at: &[&[u8]], key: &[u8], element: grovedb::Element| {
        Op::Write(Write::Insert {
            path: at.iter().map(|segment| segment.to_vec()).collect(),
            key: key.to_vec(),
            element,
        })
    };
    let takes_part = || grovedb::Element::new_item_allowing_bidirectional_references(vec![5; 8]);
    let directly = vec![insert(&[top, l1, l2, beside], b"j", takes_part())];
    let one_level_down = vec![
        insert(&[top, l1, l2, beside], b"y", grovedb::Element::empty_tree()),
        insert(&[top, l1, l2, beside, b"y"], b"j", takes_part()),
    ];
    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate().skip(3) {
        let number = number + 1;
        for (place, planted) in [("directly", &directly), ("one level down", &one_level_down)] {
            for checked in [false, true] {
                let what = format!("{place}, checked: {checked}, on grove version {number}");
                let mut ops = vec![an_insert_that_meets_backward_references()];
                ops.extend(a_full_tree_beside_the_kept_record(planted.clone()));
                ops.push(match checked {
                    true => Op::Batch(plain_deletes_below_the_kept_record()),
                    false => Op::FlagsBatch(plain_deletes_below_the_kept_record()),
                });
                let last = ops.len() - 1;
                let case = Case::of(0x49bd_b21b_5399_93b2, grove_version, ops);
                let run = ran(&case);
                let failed = |lines: &[String]| {
                    let mut failed = lines.iter().filter(|line| line.starts_with("failed "));
                    failed.next().cloned()
                };
                match (checked, &run.divergence, &run.ended_with) {
                    (false, None, Some(ended)) => {
                        assert_eq!(run.ended_at, Some(Family::TakenBelowPlainDelete), "{what}");
                        assert_eq!(run.tally.families.answers[10], 1, "{what}");
                        assert_eq!(ended.step, last, "{what}");
                        assert!(ended.parts.contains(&Part::Error), "{what}");
                        assert_eq!(failed(&ended.reference), None, "{what}");
                        let refused = Some("failed InvalidPath".to_string());
                        assert_eq!(failed(&ended.candidate), refused, "{what}");
                        assert_eq!(run.tally.asked_again, 1, "{what}");
                        assert_eq!(run.tally.asked_again_otherwise, 0, "{what}");
                        assert_eq!(run.tally.broken, 0, "{what}");
                    }
                    (true, None, None) => {
                        println!("{what}: failed alike at {:?}", run.failed_steps);
                        assert_eq!(run.ended_at, None, "{what}");
                        assert_eq!(run.tally.families.answers[10], 0, "{what}");
                        assert_eq!(run.failed_steps, [0, last], "{what}");
                        assert_eq!(run.tally.steps as usize, case.ops.len(), "{what}");
                    }
                    (_, divergence, ended) => panic!(
                        "{what}: {divergence:?} / {ended:?} / {:?}",
                        run.failed_steps
                    ),
                }
            }
        }
    }
}

/// A planted fault in that shape is found. The candidate is RocksDB
/// behind a second engine, charged one byte more for a write that adds
/// no byte: it keeps the records that RocksDB keeps and takes the batch
/// too, so no condition of the family holds, and the one byte in the
/// cost of the batch ends the run as a divergence, on every grove
/// version. With no fault planted the two run alike to the end.
#[test]
fn a_planted_fault_in_a_batch_that_removes_a_full_tree_below_a_kept_record_ends_the_run() {
    use lignin_testkit::{
        diff::{run, Case, Stored},
        golden::run::STACK_BYTES,
        workload::{BatchOp, Op},
    };

    let [top, l1, l2, old] = KEPT_RECORD_PATH;
    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        let mut ops = vec![an_insert_that_meets_backward_references()];
        ops.extend(a_full_tree_beside_the_kept_record(Vec::new()));
        ops.push(Op::Batch(plain_deletes_below_the_kept_record()));
        // The plain delete that leaves the record puts an item beside
        // too, so that the batch at the end is the first write of the
        // case that adds no byte.
        let leaves = ops
            .iter_mut()
            .find(|op| matches!(op, Op::Batch(deletes) if matches!(deletes[..], [BatchOp::Delete { .. }])))
            .expect("the plain delete");
        let Op::Batch(deletes) = leaves else {
            unreachable!()
        };
        deletes.push(BatchOp::InsertOrReplace {
            path: [top, l1, l2].iter().map(|key| key.to_vec()).collect(),
            key: b"beside".to_vec(),
            element: grovedb::Element::new_item(vec![3; 8]),
        });
        assert!(old != b"beside");
        let last = ops.len() - 1;
        let case = Case::of(0x49bd_b21b_5399_93b2, grove_version, ops);
        for fault in [Fault::None, Fault::AddedByte { when_added: 0 }] {
            let what = format!("{fault:?} on grove version {number}");
            let scratch = scratch();
            let run = std::thread::scope(|scope| {
                std::thread::Builder::new()
                    .stack_size(STACK_BYTES)
                    .spawn_scoped(scope, || {
                        run(
                            &case,
                            &Side::<Reference>::of("RocksDB"),
                            &StandIn::side(fault),
                            scratch.path(),
                            Stored::Every(1),
                            &|| false,
                        )
                    })
                    .expect("a thread")
                    .join()
                    .expect("the case runs")
            })
            .expect("the run");
            assert_eq!(run.ended_at, None, "{what}");
            match (fault, &run.divergence) {
                (Fault::None, None) => {
                    assert_eq!(run.tally.steps as usize, case.ops.len(), "{what}");
                    assert_eq!(run.failed_steps, [0], "{what}");
                }
                (Fault::AddedByte { .. }, Some(divergence)) => {
                    assert_eq!(divergence.step, last, "{what}: {divergence:?}");
                    assert_eq!(divergence.parts, [Part::Cost], "{what}: {divergence:?}");
                    let (was, is) = (
                        cost_of(&divergence.reference),
                        cost_of(&divergence.candidate),
                    );
                    println!("{what}: RocksDB {was} / the stand-in {is}");
                    assert_eq!(fields_apart(was, is), [("added".to_string(), 1)], "{what}");
                }
                (_, divergence) => panic!("{what}: {divergence:?}"),
            }
        }
    }
}

/// The cost of a batch over a kept record, and the shape of it that no
/// rule holds (`docs/lignindb/test-engines.md`, "Shapes of these
/// differences that no rule holds"). A tree with a sum tree under `01`
/// is removed by a batch's plain delete and made again with an item in
/// it; and a batch then removes that tree and deletes below a tree that
/// was never made. Both engines refuse the batch in the same words and
/// keep their root hashes, and on grove versions 4 and 5 RocksDB, which
/// looked through the removed tree over the record it kept, is charged
/// more seeks, bytes loaded and hash calls: the cost is passed over for
/// its family. So it is in a case that has met an element which takes
/// part in backward references (an insert of such an item, refused by
/// both engines for a path that does not stand), and where the batch
/// itself lists a put of such an item, before the removal or as the
/// operation whose subtree cannot be opened: the look ends at that
/// subtree, and the batch never plans for the item. Where nothing ends
/// the look, the batch plans for it, which the rule does not state: the
/// cost is of no family and ends the run. On grove versions 1 to 3 no
/// batch looks, and the engines are charged alike.
#[test]
fn the_cost_of_a_batch_over_a_kept_record_is_of_no_family_where_the_batch_plans_for_backward_references(
) {
    use lignin_testkit::{
        diff::{Case, Family},
        workload::{BatchOp, Op, Write},
    };

    let path = |segments: &[&[u8]]| -> Vec<Vec<u8>> {
        segments.iter().map(|segment| segment.to_vec()).collect()
    };
    let flags = || Some(vec![0, 0, 4]);
    let put = |at: &[&[u8]], key: &[u8], element: grovedb::Element| {
        Op::Batch(vec![BatchOp::InsertOrReplace {
            path: path(at),
            key: key.to_vec(),
            element,
        }])
    };
    let insert = |at: &[&[u8]], key: &[u8], element: grovedb::Element| {
        Op::Write(Write::Insert {
            path: path(at),
            key: key.to_vec(),
            element,
        })
    };
    let delete = |at: &[&[u8]], key: &[u8]| BatchOp::Delete {
        path: path(at),
        key: key.to_vec(),
    };
    let tree = || grovedb::Element::empty_tree_with_flags(flags());
    let [top, l1, l2, never_made] = KEPT_RECORD_PATH;
    let beside: &[u8] = &[0, 2];
    let taking_part = || grovedb::Element::new_item_allowing_bidirectional_references(vec![7; 32]);
    let met = insert(
        &[b"references", b"bidirectional", b"chain-5"],
        b"item",
        taking_part(),
    );
    // The last batch with a put of such an item: listed first, before
    // the operation that the batch is refused at; as that operation;
    // and with no operation that it is refused at.
    let puts_one = |at: &[&[u8]]| BatchOp::InsertOrReplace {
        path: path(at),
        key: b"j".to_vec(),
        element: taking_part(),
    };
    let before_its_refusal = Op::Batch(vec![
        puts_one(&[top, l1, l2]),
        delete(&[top, l1, l2], beside),
        delete(&[top, l1, l2, never_made, &[1]], &[0xee; 32]),
    ]);
    let at_its_refusal = Op::Batch(vec![
        delete(&[top, l1, l2], beside),
        puts_one(&[top, l1, l2, never_made, &[1]]),
    ]);
    let planned = Op::Batch(vec![
        puts_one(&[top, l1, l2]),
        delete(&[top, l1, l2], beside),
    ]);
    let rest = vec![
        insert(&[], top, grovedb::Element::empty_tree()),
        insert(&[top], l1, grovedb::Element::empty_tree()),
        insert(&[top, l1], l2, grovedb::Element::empty_tree()),
        put(&[top, l1, l2], beside, tree()),
        put(
            &[top, l1, l2, beside],
            &[1],
            grovedb::Element::empty_sum_tree_with_flags(flags()),
        ),
        Op::Batch(vec![delete(&[top, l1, l2], beside)]),
        put(&[top, l1, l2], beside, tree()),
        put(
            &[top, l1, l2, beside],
            &[0],
            grovedb::Element::new_item_with_flags(vec![9; 32], flags()),
        ),
        Op::Batch(vec![
            delete(&[top, l1, l2], beside),
            delete(&[top, l1, l2, never_made, &[1]], &[0xee; 32]),
        ]),
    ];
    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        for met_by in [
            "nothing",
            "the case",
            "the batch before its refusal",
            "the batch at its refusal",
            "the batch",
        ] {
            let what = format!("backward references met by {met_by}, on grove version {number}");
            let mut ops = rest.clone();
            let last = ops.len() - 1;
            match met_by {
                "the case" => ops.insert(0, met.clone()),
                "the batch before its refusal" => ops[last] = before_its_refusal.clone(),
                "the batch at its refusal" => ops[last] = at_its_refusal.clone(),
                "the batch" => ops[last] = planned.clone(),
                _ => {}
            }
            let refused = ops.len() - 1;
            let case = Case::of(0x49bd_b21b_5399_93b2, grove_version, ops);
            let run = ran(&case);
            assert_eq!(run.ended_at, None, "{what}");
            let looked = number >= 4;
            // Where the batch plans for backward references, its cost
            // is of no family. LigninDB is charged as the copy of
            // RocksDB that the case keeps, which has lost the kept
            // record, so the cost is counted and the case goes on.
            let alone = run.against_the_copy_alone.first();
            let planned = looked && met_by == "the batch";
            let differing = match (&run.divergence, alone, planned) {
                (None, Some(alone), true) => {
                    assert_ne!(alone.family, Some(Family::KeptRecordsCost), "{what}");
                    assert!(run.passed_costs.is_empty(), "{what}");
                    alone
                }
                (None, _, false) => {
                    assert_eq!(run.tally.steps as usize, case.ops.len(), "{what}");
                    assert_eq!(run.passed_costs.len(), usize::from(looked), "{what}");
                    match run.passed_costs.first() {
                        Some(passed) => passed,
                        None => continue,
                    }
                }
                (divergence, ..) => panic!("{what}: {divergence:?}"),
            };
            assert_eq!(differing.step, refused, "{what}: {differing:?}");
            assert_eq!(differing.parts, [Part::Cost], "{what}: {differing:?}");
            // The lines of a refusal, where the batch was refused.
            let failed = |lines: &[String]| -> Vec<String> {
                let failed = lines.iter().filter(|line| line.contains("failed"));
                failed.take(2).cloned().collect()
            };
            let (reference, candidate) = (&differing.reference, &differing.candidate);
            assert_eq!(failed(reference), failed(candidate), "{what}");
            let apart = fields_apart(cost_of(reference), cost_of(candidate));
            let answered = failed(reference).first().cloned();
            println!(
                "{what}: {} / RocksDB {} / LigninDB {}",
                answered.unwrap_or_else(|| "taken".to_string()),
                cost_of(reference),
                cost_of(candidate)
            );
            let names: Vec<&str> = apart.iter().map(|(name, _)| name.as_str()).collect();
            assert_eq!(names, ["seeks", "loaded", "hashes"], "{what}");
            assert!(apart.iter().all(|(_, by)| *by < 0), "{what}: {apart:?}");
        }
    }
}

/// The records RocksDB keeps below an element written over a tree are
/// read like those below a plain delete where a checked batch replaces
/// the tree above on grove versions 4 and 5: the batch differs in the
/// seeks and the bytes loaded alone, and is counted apart and passed
/// over.
#[test]
fn the_cost_of_a_put_over_a_tree_above_an_element_written_over_a_tree_is_counted_apart() {
    use lignin_testkit::{
        diff::Case,
        workload::{BatchOp, Op, Write},
    };

    let path = |segments: &[&[u8]]| -> Vec<Vec<u8>> {
        segments.iter().map(|segment| segment.to_vec()).collect()
    };
    let put = |at: &[&[u8]], key: &[u8], element: grovedb::Element| {
        Op::Batch(vec![BatchOp::InsertOrReplace {
            path: path(at),
            key: key.to_vec(),
            element,
        }])
    };
    let tree = grovedb::Element::empty_tree;
    let held = grovedb::Element::empty_sum_tree;
    let ops = vec![
        Op::Write(Write::Insert {
            path: Vec::new(),
            key: b"p".to_vec(),
            element: tree(),
        }),
        put(&[b"p"], b"t", tree()),
        put(&[b"p", b"t"], &[1], held()),
        put(&[b"p", b"t", &[1]], b"k", grovedb::Element::new_sum_item(4)),
        Op::Commit,
        // An empty sum tree over the sum tree that holds an element.
        put(&[b"p", b"t"], &[1], held()),
        Op::Commit,
        // A tree over the tree above it.
        put(&[b"p"], b"t", tree()),
        Op::Commit,
    ];
    const OVER_THE_TREE_ABOVE: usize = 7;
    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        let case = Case::of(23, grove_version, ops.clone());
        let run = ran(&case);
        if let Some(divergence) = &run.divergence {
            let report = divergence.report(&case, "RocksDB", "LigninDB");
            panic!("grove version {number}:\n{}", report.join("\n"));
        }
        assert_eq!(run.ended_at, None, "grove version {number}");
        assert_eq!(run.tally.steps as usize, case.ops.len(), "{number}");
        assert!(run.failed_steps.is_empty(), "{:?}", run.failed_steps);
        let families = run.tally.families;
        assert_eq!(families.histories[0], 1, "grove version {number}");
        assert_eq!(families.histories[6], 0, "grove version {number}");
        let passed = usize::from(number >= 4);
        assert_eq!(run.passed_costs.len(), passed, "grove version {number}");
        assert_eq!(families.answers[8], passed as u64, "grove version {number}");
        for cost in &run.passed_costs {
            assert_eq!(cost.step, OVER_THE_TREE_ABOVE, "grove version {number}");
            let apart = fields_apart(cost_of(&cost.reference), cost_of(&cost.candidate));
            let names: Vec<&str> = apart.iter().map(|(name, _)| name.as_str()).collect();
            assert_eq!(names, ["seeks", "loaded"], "{apart:?}");
            assert!(apart.iter().all(|(_, more)| *more < 0), "{apart:?}");
        }
    }
}

/// A partial batch that puts a node into tree pages that are full of
/// cells it does not hold: the case of one seed on grove version 5, cut
/// after that batch, which is its operation 297 and pauses at height 3.
///
/// LigninDB refused the batch with an error of its tree pages, where
/// RocksDB wrote it in segments, until the write found room for such a
/// cell. The engines answer every operation of the cut case alike, the
/// batch is taken, and what they store is the same after every write.
#[test]
fn a_partial_batch_into_full_tree_pages_is_answered_alike() {
    use lignin_testkit::{diff::Case, workload::Op};

    let mut shape = Shape::default()
        .for_grove_version(5)
        .expect("a grove version");
    shape.scenes = 0;
    shape.keeps_the_put_contract = false;
    shape.scoped = 0;
    let case = Case::generate(0x2de2_9de8_f6fb_659c, &shape);
    assert_eq!(
        case.digest(),
        "06bb3e3f74d545fa667afe1269f39f77fa30e5ee41a81a3b1362577dbd6af320"
    );
    assert_eq!(case.ops.len(), 1902);
    const AT: usize = 297;
    assert!(
        matches!(&case.ops[AT], Op::PartialBatch(batch) if batch.pause_height == Some(3)),
        "{:?}",
        case.ops[AT]
    );
    let cut = case.with_ops(case.ops[..=AT].to_vec());
    let run = ran(&cut);
    if let Some(divergence) = &run.divergence {
        let report = divergence.report(&cut, "RocksDB", "LigninDB");
        panic!("{}", report.join("\n"));
    }
    assert_eq!(run.ended_at, None);
    assert_eq!(run.cut_short, None);
    assert_eq!(run.tally.steps as usize, AT + 1);
    assert!(!run.failed_steps.contains(&AT), "{:?}", run.failed_steps);
    assert_eq!(run.tally.closes.checked, 1);
    // No answer and no stored record was passed over for a family.
    assert_eq!(run.tally.families.answers, [0; 21]);
    assert_eq!(run.tally.families.stored, [0; 21]);
    assert!(run.passed_costs.is_empty());
}

/// A history at a place of each family that has one, after which RocksDB
/// holds records under the prefix of a tree there and LigninDB holds
/// none, and two ends of it: a raw query of the tree, which the engines
/// answer differently in its rows and its cost, and the delete of the one
/// element of the tree by `delete_operations_for_delete_up_tree_while_empty`,
/// applied as a batch, which goes on up the tree while the trees it
/// leaves are empty. RocksDB finds its records under the tree's prefix
/// and deletes the element alone; LigninDB finds the tree empty and
/// deletes it as well, so the two answer the write with another count and
/// another root hash after it.
///
/// The read is of the family: below a plain delete it is passed over and
/// the case runs to its end, and at a place of the other three the case
/// ends at it, counted for the family. The write is of none: the run ends
/// there as a divergence that names the family of the place. An element
/// written over a tree and a plain delete are on every grove version; a
/// flat drop is on grove versions 4 and 5, and both engines refuse it on
/// the others.
#[test]
fn a_root_hash_that_differs_after_a_write_at_a_place_of_any_family_ends_the_run() {
    use lignin_testkit::{
        diff::{Case, Family},
        workload::{BatchOp, Op, Query, QueryItem, Read, Write},
    };

    let path = |segments: &[&[u8]]| -> Vec<Vec<u8>> {
        segments.iter().map(|segment| segment.to_vec()).collect()
    };
    let put = |at: &[&[u8]], key: &[u8], element: grovedb::Element| {
        Op::Batch(vec![BatchOp::InsertOrReplace {
            path: path(at),
            key: key.to_vec(),
            element,
        }])
    };
    let top = |key: &[u8]| {
        Op::Write(Write::Insert {
            path: Vec::new(),
            key: key.to_vec(),
            element: grovedb::Element::empty_tree(),
        })
    };
    let drop = |at: &[&[u8]], key: &[u8]| {
        Op::Write(Write::DropFlat {
            path: path(at),
            key: key.to_vec(),
        })
    };
    let tree = grovedb::Element::empty_tree;
    let item = || grovedb::Element::new_item(vec![5; 4]);
    let range = |at: &[&[u8]]| {
        Op::Read(Read::Query(Query {
            path: path(at),
            items: vec![QueryItem::RangeFull],
            subquery_path: None,
            subquery_all: false,
            limit: None,
            left_to_right: true,
            raw: true,
        }))
    };
    let has = |at: &[&[u8]], key: &[u8]| {
        Op::Read(Read::HasRaw {
            path: path(at),
            key: key.to_vec(),
        })
    };
    let up = |at: &[&[u8]], key: &[u8], stop: u16| {
        Op::Write(Write::DeleteUpTree {
            path: path(at),
            key: key.to_vec(),
            stop_path_height: Some(stop),
            built: true,
        })
    };
    let written_over = vec![
        top(b"p"),
        put(&[b"p"], b"t", tree()),
        put(&[b"p", b"t"], &[1], tree()),
        put(&[b"p", b"t", &[1]], b"k", item()),
        Op::Commit,
        // An empty tree over the tree that holds an element.
        put(&[b"p", b"t"], &[1], tree()),
        Op::Commit,
        put(&[b"p", b"t", &[1]], b"new", item()),
        Op::Commit,
    ];
    let below_a_flat_drop = vec![
        top(b"a"),
        put(&[b"a"], b"t", tree()),
        put(&[b"a", b"t"], b"c", tree()),
        put(&[b"a", b"t", b"c"], b"k", item()),
        Op::Commit,
        // Dropped flat while it holds a tree, and drained.
        drop(&[b"a"], b"t"),
        Op::Commit,
        Op::FlushPendingDrops,
        Op::Commit,
        put(&[b"a"], b"t", tree()),
        put(&[b"a", b"t"], b"c", tree()),
        put(&[b"a", b"t", b"c"], b"new", item()),
        Op::Commit,
    ];
    let dropped_tree = vec![
        top(b"a"),
        put(&[b"a"], b"t", tree()),
        put(&[b"a", b"t"], b"k", item()),
        Op::Commit,
        drop(&[b"a"], b"t"),
        Op::Commit,
        // Made again before any drain.
        put(&[b"a"], b"t", tree()),
        put(&[b"a", b"t"], b"new", item()),
    ];
    let below_a_plain_delete = vec![
        top(b"p"),
        Op::Batch(vec![
            BatchOp::InsertOrReplace {
                path: path(&[b"p"]),
                key: b"t".to_vec(),
                element: tree(),
            },
            BatchOp::InsertOrReplace {
                path: path(&[b"p", b"t"]),
                key: vec![1],
                element: item(),
            },
        ]),
        Op::Commit,
        Op::Batch(vec![BatchOp::Delete {
            path: path(&[b"p"]),
            key: b"t".to_vec(),
        }]),
        Op::Commit,
        put(&[b"p"], b"t", tree()),
        put(&[b"p", b"t"], b"new", item()),
        Op::Commit,
    ];
    let histories = [
        (
            Family::WrittenOver,
            written_over,
            range(&[b"p", b"t", &[1]]),
            up(&[b"p", b"t", &[1]], b"new", 1),
            1,
        ),
        (
            Family::BelowFlatDrop,
            below_a_flat_drop,
            range(&[b"a", b"t", b"c"]),
            up(&[b"a", b"t", b"c"], b"new", 1),
            4,
        ),
        (
            Family::DroppedTree,
            dropped_tree,
            range(&[b"a", b"t"]),
            up(&[b"a", b"t"], b"new", 0),
            4,
        ),
        (
            Family::BelowPlainDelete,
            below_a_plain_delete,
            has(&[b"p", b"t"], &[1]),
            up(&[b"p", b"t"], b"new", 0),
            1,
        ),
    ];
    for (family, history, read, write, first_version) in histories {
        for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
            let number = number + 1;
            if number < first_version {
                continue;
            }
            let what = format!("{family:?} on grove version {number}");
            let at = history.len();
            let mut reads = history.clone();
            reads.push(read.clone());
            let case = Case::of(31, grove_version, reads);
            let run = ran(&case);
            if let Some(divergence) = &run.divergence {
                let report = divergence.report(&case, "RocksDB", "LigninDB");
                panic!("{what}:\n{}", report.join("\n"));
            }
            assert!(
                run.failed_steps.is_empty(),
                "{what}: {:?}",
                run.failed_steps
            );
            assert_eq!(run.tally.families.answers_of(family), 1, "{what}");
            // LigninDB answers the read as the copy of RocksDB that the
            // case keeps: it is counted for the family of its place,
            // with what RocksDB answered, and ends no case.
            assert_eq!(run.ended_at, None, "{what}");
            assert_eq!(run.tally.steps as usize, at + 1, "{what}");
            let [counted] = run.against_the_copy_alone.as_slice() else {
                panic!("{what}: {:?}", run.against_the_copy_alone);
            };
            assert_eq!((counted.step, counted.family), (at, Some(family)), "{what}");
            let of_the_read = [Part::Result, Part::Error, Part::Cost];
            assert!(counted.parts.contains(&Part::Result), "{what}: {counted:?}");
            assert!(
                counted.parts.iter().all(|part| of_the_read.contains(part)),
                "{what}: {counted:?}"
            );
            assert_eq!(
                run.tally.families.answer_seed.iter().flatten().count(),
                1,
                "{what}"
            );

            let mut writes = history.clone();
            writes.push(write.clone());
            let case = Case::of(37, grove_version, writes);
            let run = ran(&case);
            let divergence = run.divergence.as_ref().unwrap_or_else(|| {
                panic!(
                    "{what}: the write ran alike, or ended at {:?}",
                    run.ended_at
                )
            });
            assert_eq!(run.ended_at, None, "{what}");
            assert_eq!(divergence.step, at, "{what}");
            assert_eq!(divergence.family, Some(family), "{what}");
            for part in [Part::Result, Part::RootHash] {
                assert!(divergence.parts.contains(&part), "{what}: {divergence:?}");
            }
            let report = divergence.report(&case, "RocksDB", "LigninDB");
            let place = format!("at a place of the open difference: {}", family.name());
            assert!(report[0].ends_with(&place), "{what}: {}", report[0]);
            assert_eq!(run.tally.families.answers_of(family), 0, "{what}");
        }
    }
}

/// The case of `seed` on grove version `version` as a run of the fuzzer
/// generates it with no undo scopes, which is how the seeds named here
/// were found, keeping the contract of a put or not, run on both engines
/// with what they store compared every 32 steps. It panics with the
/// report where the run ends at a divergence.
fn generated_and_run(
    seed: u64,
    version: u32,
    keeps_the_put_contract: bool,
) -> (lignin_testkit::diff::Case, lignin_testkit::diff::Run) {
    let mut shape = Shape::default()
        .for_grove_version(version)
        .expect("a grove version");
    shape.keeps_the_put_contract = keeps_the_put_contract;
    shape.scoped = 0;
    generated_of_and_run(seed, version, &shape)
}

/// The case of `seed` on grove version `version` as `shape` generates
/// it, run as [`generated_and_run`] runs one.
fn generated_of_and_run(
    seed: u64,
    version: u32,
    shape: &Shape,
) -> (lignin_testkit::diff::Case, lignin_testkit::diff::Run) {
    use lignin_testkit::{
        diff::{run, Case, Stored},
        golden::run::STACK_BYTES,
    };

    let scratch = scratch();
    let case = Case::generate(seed, shape);
    let ran = std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(STACK_BYTES)
            .spawn_scoped(scope, || {
                run(
                    &case,
                    &Side::<Reference>::of("RocksDB"),
                    &Side::<Candidate>::of("LigninDB"),
                    scratch.path(),
                    Stored::Every(32),
                    &|| false,
                )
            })
            .expect("a thread")
            .join()
            .expect("the case runs")
    })
    .expect("the run");
    let what = format!("{seed:#x} on grove version {version}");
    for passed in &ran.passed_refusals {
        let report = passed.report(&case, "RocksDB", "LigninDB").join("\n");
        println!("{what}: passed over\n{report}");
    }
    if let Some(divergence) = &ran.divergence {
        let report = divergence.report(&case, "RocksDB", "LigninDB").join("\n");
        panic!("{what}:\n{report}");
    }
    assert_eq!(ran.cut_short, None, "{what}");
    if let Some(ended) = &ran.ended_with {
        println!(
            "{what}: ended at step {} for {:?}",
            ended.step, ran.ended_at
        );
    }
    (case, ran)
}

/// The refusals of a batch of plain deletes that `ran` passed over for
/// their family, each with its step and the error of each engine.
fn passed_refusals_of_plain_deletes(
    case: &lignin_testkit::diff::Case,
    ran: &lignin_testkit::diff::Run,
) -> Vec<(usize, String, String)> {
    use lignin_testkit::workload::{BatchOp, Op};

    let only_plain_deletes = |op: &Op| {
        matches!(op, Op::Batch(_) | Op::FlagsBatch(_))
            && op
                .batch_ops()
                .all(|op| matches!(op, BatchOp::Delete { .. }))
    };
    let failed = |lines: &[String]| {
        let mut failed = lines.iter().filter(|line| line.starts_with("failed "));
        failed.next().cloned().unwrap_or_default()
    };
    (ran.passed_refusals.iter())
        .filter(|passed| only_plain_deletes(&case.ops[passed.step]))
        .map(|passed| {
            let (was, is) = (failed(&passed.reference), failed(&passed.candidate));
            (passed.step, was, is)
        })
        .collect()
}

/// A batch of plain deletes that LigninDB refuses at a record a plain
/// delete left, which RocksDB holds as a tree, and that RocksDB refuses
/// further on, where another subtree of the batch is as deep. On grove
/// versions 1 to 3 the batch opens the subtrees of its deepest level
/// first, in the order of their paths. In the two cases of those
/// versions the subtree under the kept record is the first of them whose
/// element LigninDB does not hold as a tree: the refusal is passed over
/// for its family, and the case goes on, to its end or to an answer of
/// a family at which a case ends. Each case is generated as it was
/// found, without the contract of a put.
#[test]
fn a_batch_of_plain_deletes_refused_under_a_kept_record_beside_a_subtree_as_deep() {
    use lignin_testkit::diff::Family;

    for (version, seed) in [(2, 0xd589_89a4_8ca4_e070_u64), (3, 0x62aa_4864_d9c2_b9d3)] {
        let what = format!("{seed:#x} on grove version {version}");
        let (case, ran) = generated_and_run(seed, version, false);
        let refusals = passed_refusals_of_plain_deletes(&case, &ran);
        let invalid = "failed InvalidPath".to_string();
        let both_invalid =
            |(_, was, is): &(usize, String, String)| *was == invalid && *is == invalid;
        assert!(refusals.iter().any(both_invalid), "{what}: {refusals:?}");
        if let Some(ended) = &ran.ended_with {
            assert!(
                refusals.iter().all(|(at, _, _)| *at < ended.step),
                "{what}: {ended:?}"
            );
        }
        let passed = ran
            .tally
            .families
            .answers_of(Family::RefusedBelowPlainDelete);
        assert!(passed >= 1, "{what}");
    }
}

/// The same shape on grove versions 4 and 5, on which a batch of plain
/// deletes looks at its operations in the order they are listed and
/// opens the subtree of each: in a case of the fuzzer's on grove version
/// 5 an operation into a subtree that both engines hold is listed
/// before the one under the kept record. That one is the first whose
/// element LigninDB does not hold as a tree, so the refusal is passed
/// over for its family. The case is generated as it was found, without
/// the contract of a put.
#[test]
fn a_batch_of_plain_deletes_refused_under_a_kept_record_listed_after_another_subtree() {
    use lignin_testkit::diff::Family;

    {
        let seed = 0x32fa_dc4d_cfc7_3754_u64;
        let what = format!("{seed:#x} on grove version 5");
        let (case, ran) = generated_and_run(seed, 5, false);
        let refusals = passed_refusals_of_plain_deletes(&case, &ran);
        let invalid = "failed InvalidPath".to_string();
        let both_invalid =
            |(_, was, is): &(usize, String, String)| *was == invalid && *is == invalid;
        assert!(refusals.iter().any(both_invalid), "{what}: {refusals:?}");
        let passed = ran
            .tally
            .families
            .answers_of(Family::RefusedBelowPlainDelete);
        assert!(passed >= 1, "{what}");
    }
}

/// A batch of plain deletes whose first subtree that LigninDB cannot
/// open is under a record that a plain delete left and that RocksDB
/// holds as an item: RocksDB refuses there with `CorruptedPath`, for a
/// parent that is no tree, and LigninDB with `InvalidPath`, for no
/// element above the subtree. In a case of the fuzzer's on grove
/// version 3 the refusal is passed over for its family. It is generated
/// as it was found, without the contract of a put.
#[test]
fn cases_with_a_batch_below_a_kept_item_pass_its_refusal_over() {
    use lignin_testkit::diff::Family;

    {
        let (version, seed) = (3, 0x3552_94dd_7791_eefa_u64);
        let what = format!("{seed:#x} on grove version {version}");
        let (case, ran) = generated_and_run(seed, version, false);
        let refusals = passed_refusals_of_plain_deletes(&case, &ran);
        let at_the_item = |(_, was, is): &(usize, String, String)| {
            was == "failed CorruptedPath" && is == "failed InvalidPath"
        };
        assert!(refusals.iter().any(at_the_item), "{what}: {refusals:?}");
        let passed = ran
            .tally
            .families
            .answers_of(Family::RefusedBelowPlainDelete);
        assert!(passed >= 1, "{what}");
    }
}

/// A write that RocksDB takes by a record a plain delete left and that
/// LigninDB refuses, in cases of the fuzzer's that came to it after a
/// rollback to a savepoint, which undid neither the delete nor a write
/// over the record, or after an element that takes part in backward
/// references, which the write neither carries nor puts over. The case
/// remembers the record across the savepoint, and the element elsewhere
/// does not keep the rule off: each case ends at that write, counted for
/// its family, and no run ends. Two more of the hour's cases end there
/// too, whose streams were shrunk to another shape. The cases of the
/// hour keep the contract of a put; the one that was found before it
/// existed does not.
#[test]
fn cases_after_a_savepoint_or_backward_references_end_at_the_write_rocksdb_alone_takes() {
    use lignin_testkit::diff::Family;

    for (version, seed, keeps) in [
        (5, 0xe622_2470_5a8c_506e_u64, true),
        (3, 0xf7b7_33f8_02ee_60fd, true),
        (4, 0x40a0_14bb_2ad9_d4a5, true),
        (3, 0xc8d3_6e8f_5747_b69a, true),
        (4, 0x68c6_2322_5a76_a1c5, true),
        (5, 0x0f98_6124_4fd7_e26e, true),
        (5, 0x63c8_7c42_d8bb_5035, false),
        (4, 0x612a_b9cf_c33c_0a48, true),
        (5, 0x2a90_1e5a_6dca_2523, true),
        (5, 0x6751_7b60_5bad_e009, true),
        (1, 0xba2b_3299_6de4_13b4, true),
    ] {
        let what = format!("{seed:#x} on grove version {version}");
        let (_, ran) = generated_and_run(seed, version, keeps);
        assert_eq!(ran.ended_at, Some(Family::TakenBelowPlainDelete), "{what}");
    }
}

/// Two cases of the fuzzer's in which a conversion in a transaction of
/// its own, which commits by itself, comes between the plain delete
/// that left a record and a batch below the record that RocksDB takes
/// and LigninDB refuses, as a run generates them today, with undo
/// scopes where their seeds have them. The conversion writes no tree of
/// the record, so the case remembers it: each ends at that batch,
/// counted for its family, and no run ends.
#[test]
fn cases_with_a_conversion_that_commits_by_itself_end_at_the_write_rocksdb_alone_takes() {
    use lignin_testkit::diff::Family;

    for (seed, step) in [
        (0xad83_89d9_f11a_e10e_u64, 2792),
        (0xb63b_2da5_6f34_1316, 1369),
    ] {
        let what = format!("{seed:#x} on grove version 5");
        let shape = Shape::default()
            .for_grove_version(5)
            .expect("a grove version");
        let (_, ran) = generated_of_and_run(seed, 5, &shape);
        assert_eq!(ran.ended_at, Some(Family::TakenBelowPlainDelete), "{what}");
        let ended = ran.ended_with.expect("the answers it ended with");
        assert_eq!(ended.step, step, "{what}");
    }
}

/// A tree `a` with an item is removed by a batch's plain delete, or an
/// item is put over it, and a tree beside it, `s`, which holds three
/// items, is then read from right to left by a range that ends past its
/// last key. The read seeks past that key and steps back, and lands on
/// it only where a record follows the subtree of `s` in the order of
/// the prefixes, which are hashes of the paths. RocksDB still holds the
/// record of `a`'s item there and LigninDB does not, so where that
/// record comes right after `s` and nothing else does, RocksDB answers
/// the three rows and LigninDB none. Everything before the read is the
/// same on both, the root hashes too. After the plain delete the read is
/// of the family of a read past the last key: the run passes it over,
/// counts it and goes on to its end. With an item put over the tree the
/// model holds no record of what was left, the read is of no family, and
/// the run ends there. With `a` under other names the engines answer
/// alike.
#[test]
fn a_descending_read_past_the_last_key_of_a_tree_beside_a_removed_one_differs_by_what_follows() {
    use lignin_testkit::{
        diff::{Case, Family, Part},
        workload::{BatchOp, Op, Query, QueryItem, Read, Write},
    };

    let insert = |at: &[&[u8]], key: &[u8], element: grovedb::Element| {
        Op::Write(Write::Insert {
            path: at.iter().map(|segment| segment.to_vec()).collect(),
            key: key.to_vec(),
            element,
        })
    };
    let read = Op::Read(Read::Query(Query {
        path: vec![b"s".to_vec()],
        items: vec![QueryItem::RangeTo(vec![9])],
        subquery_path: None,
        subquery_all: false,
        limit: None,
        left_to_right: false,
        raw: true,
    }));
    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        for overwritten in [false, true] {
            let mut differ = 0;
            for name in 0..12 {
                let a = format!("a{name}").into_bytes();
                let removed = match overwritten {
                    false => BatchOp::Delete {
                        path: Vec::new(),
                        key: a.clone(),
                    },
                    true => BatchOp::InsertOrReplace {
                        path: Vec::new(),
                        key: a.clone(),
                        element: grovedb::Element::new_item(vec![1]),
                    },
                };
                let mut ops = vec![insert(&[], b"s", grovedb::Element::empty_tree())];
                for key in 1..=3u8 {
                    ops.push(insert(
                        &[b"s"],
                        &[key],
                        grovedb::Element::new_item(vec![key]),
                    ));
                }
                ops.extend([
                    insert(&[], &a, grovedb::Element::empty_tree()),
                    insert(&[&a], b"x", grovedb::Element::new_item(vec![9])),
                    Op::Commit,
                    Op::Batch(vec![removed]),
                    Op::Commit,
                    read.clone(),
                ]);
                let case = Case::of(53, grove_version, ops);
                let run = ran(&case);
                let what = format!("a{name}, overwritten {overwritten}, grove version {number}");
                let family = Family::PastTheLastKey;
                let counted = run.tally.families.passed_of(family);
                let passed = run.passed_past_the_last_key.as_slice();
                assert_eq!(passed.len() as u64, counted, "{what}");
                let alone = run.against_the_copy_alone.as_slice();
                let divergence = match (&run.divergence, passed, alone) {
                    (None, [], []) => {
                        assert!(
                            run.failed_steps.is_empty(),
                            "{what}: {:?}",
                            run.failed_steps
                        );
                        continue;
                    }
                    // An item over the tree: of no family. LigninDB answers
                    // as the copy of RocksDB that the case keeps, so the
                    // read is counted and the run goes on to its end.
                    (None, [], [alone]) if overwritten => {
                        assert_eq!(alone.family, None, "{what}");
                        assert_eq!(run.ended_at, None, "{what}");
                        alone
                    }
                    // A plain delete: of the family of a read past the last
                    // key, passed over, and the run goes on to its end.
                    (None, [passed], [_]) if !overwritten => {
                        assert_eq!(passed.family, Some(family), "{what}");
                        assert_eq!(run.tally.families.answers_of(family), 1, "{what}");
                        assert_eq!(run.ended_at, None, "{what}");
                        assert!(run.failed_steps.is_empty(), "{what}");
                        passed
                    }
                    other => panic!("{what}: {other:?}"),
                };
                differ += 1;
                let report = divergence.report(&case, "RocksDB", "LigninDB").join("\n");
                assert_eq!(divergence.step, case.ops.len() - 1, "{what}:\n{report}");
                assert!(
                    divergence.parts.contains(&Part::Result),
                    "{what}:\n{report}"
                );
                let not_of_the_read = [Part::RootHash, Part::Proof, Part::Error];
                let other = divergence
                    .parts
                    .iter()
                    .find(|part| not_of_the_read.contains(part));
                assert_eq!(other, None, "{what}:\n{report}");
                // RocksDB answers the three rows of `s`, LigninDB none.
                let rows =
                    |lines: &[String]| lines.iter().find(|line| line.starts_with("rows ")).cloned();
                assert_eq!(
                    rows(&divergence.reference).as_deref(),
                    Some("rows 3"),
                    "{what}:\n{report}"
                );
                assert_eq!(
                    rows(&divergence.candidate).as_deref(),
                    Some("rows 0"),
                    "{what}:\n{report}"
                );
                println!("{what}:\n{report}");
            }
            assert!(
                0 < differ && differ < 12,
                "{differ} of 12 differ, {overwritten}, {number}"
            );
        }
    }
}

/// A case that keeps the contract of a put, as a generated case does by
/// default, leaves out on both engines an insert known not to replace at
/// a key that holds an element and an element put over a tree that holds
/// elements. The history after which the write at a place of an element
/// written over a tree differs then makes no such place: the engines
/// answer every operation alike, the write as well, and what they store
/// is the same after each. The same history that does not keep it ends
/// as a divergence at the write.
#[test]
fn a_case_that_keeps_the_contract_of_a_put_leaves_out_a_put_over_a_tree_that_holds_elements() {
    use lignin_testkit::{
        diff::{Case, Family},
        workload::{BatchOp, Op, Write},
    };

    let path = |segments: &[&[u8]]| -> Vec<Vec<u8>> {
        segments.iter().map(|segment| segment.to_vec()).collect()
    };
    let put = |at: &[&[u8]], key: &[u8], element: grovedb::Element| {
        Op::Batch(vec![BatchOp::InsertOrReplace {
            path: path(at),
            key: key.to_vec(),
            element,
        }])
    };
    let tree = grovedb::Element::empty_tree;
    let item = || grovedb::Element::new_item(vec![5; 4]);
    let history = vec![
        Op::Write(Write::Insert {
            path: Vec::new(),
            key: b"p".to_vec(),
            element: tree(),
        }),
        put(&[b"p"], b"t", tree()),
        put(&[b"p", b"t"], &[1], tree()),
        put(&[b"p", b"t", &[1]], b"k", item()),
        Op::Commit,
        // An insert known not to replace, at a key that holds a tree.
        Op::Batch(vec![BatchOp::InsertOnly {
            path: path(&[b"p", b"t"]),
            key: vec![1],
            element: item(),
        }]),
        // An empty tree over the tree that holds an element.
        put(&[b"p", b"t"], &[1], tree()),
        Op::Commit,
        put(&[b"p", b"t", &[1]], b"new", item()),
        Op::Commit,
        Op::Write(Write::DeleteUpTree {
            path: path(&[b"p", b"t", &[1]]),
            key: b"new".to_vec(),
            stop_path_height: Some(1),
            built: true,
        }),
        Op::Commit,
    ];
    let write = history.len() - 2;
    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        let kept = Case::of(41, grove_version, history.clone()).keeping_the_put_contract(true);
        let run = ran(&kept);
        if let Some(divergence) = &run.divergence {
            let report = divergence.report(&kept, "RocksDB", "LigninDB");
            panic!("grove version {number}:\n{}", report.join("\n"));
        }
        assert_eq!(run.tally.left_out, 2, "{number}");
        assert_eq!(run.tally.steps as usize, history.len() - 2, "{number}");
        assert!(
            run.failed_steps.is_empty(),
            "{number}: {:?}",
            run.failed_steps
        );
        assert_eq!(run.ended_at, None, "{number}");
        assert_eq!(run.tally.families.answers, [0; 21], "{number}");
        assert_eq!(run.tally.families.stored, [0; 21], "{number}");

        let broken = Case::of(43, grove_version, history.clone());
        let run = ran(&broken);
        let divergence = run.divergence.as_ref().unwrap_or_else(|| {
            panic!("grove version {number}: the case that breaks the contract ran alike")
        });
        assert_eq!(run.tally.left_out, 0, "{number}");
        assert_eq!(divergence.step, write, "{number}");
        assert_eq!(divergence.family, Some(Family::WrittenOver), "{number}");
    }
}

/// A tree that holds a tree is removed by a batch's plain delete, and a
/// band of an axis of another tree, which has one entry, is then read in
/// descending order with its end past the last record of the axis. The
/// read seeks to the end of the band and steps back, and lands on the
/// last record only where a record follows the subtree of the axis in
/// the order of the prefixes, which are hashes of the paths. RocksDB
/// still holds the record of the removed tree and LigninDB does not, and
/// no other record follows the subtree of the axis: so with the removed
/// tree under a key whose prefix comes after that subtree, RocksDB
/// answers the entry and LigninDB none, and under a key whose prefix
/// comes before it both answer none. Everything before the read is the
/// same on both, and so are the root hashes. The case reads inside its
/// transaction, where there is no committed grove to prove and both
/// engines refuse the proof alike; with a commit before the read the
/// proof is made, and it is the same on both. The read is of the family
/// of a read past the last key: the run passes it over, counts it and
/// ends at nothing. With the tree left where it is, with the band read
/// in ascending order, and with a band that ends below a second entry,
/// the engines answer alike under every key. A band above the one entry
/// holds no row on either engine: under a key whose prefix comes after
/// the subtree of the axis RocksDB steps back onto the record of the
/// entry and LigninDB onto none, so the engines differ in the bytes
/// loaded alone, LigninDB the larger by no more than a cursor on no
/// record is charged; that read is of the family too, and under a key
/// whose prefix comes before the subtree the engines answer alike.
#[test]
fn a_descending_band_of_an_axis_past_its_last_record_beside_a_removed_tree_differs_by_what_follows()
{
    use grovedb::{AxisQuery, Element, PathQuery};
    use grovedb_merk::proofs::query::IndexAxis;
    use grovedb_storage::prefix::{build_prefix, secondary_prefix_for};
    use lignin_testkit::{
        diff::{Case, Family, Part},
        workload::{op::IndexedTree, BatchOp, Op, Read, Write},
    };

    const ABOVE: &[u8] = b"removed-by-a-plain-delete";
    const RANKED: &[u8] = b"wide-ranks";
    const BOTH: &[u8] = b"by-both";
    const ENTRY: &[u8] = &[112, 0, 0, 0, 11];
    const SECOND: &[u8] = &[113, 0, 0, 0, 1];
    // The key of the case that a run generated, and eight others.
    const KEYS: [&[u8]; 9] = [
        &[
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ],
        b"n1",
        b"n2",
        b"n3",
        b"n4",
        b"n5",
        b"n6",
        b"n7",
        b"n8",
    ];
    const LO: i128 = -660_793;
    const HI: i128 = 739_396;
    // A band above the sum of the one entry.
    const ABOVE_THE_ENTRY: (i128, i128) = (59_018, 95_267);

    let flags = || Some(vec![0, 0, 4]);
    let path = |segments: &[&[u8]]| -> Vec<Vec<u8>> {
        segments.iter().map(|segment| segment.to_vec()).collect()
    };
    let tree_at_the_root = |key: &[u8]| {
        Op::Write(Write::Insert {
            path: Vec::new(),
            key: key.to_vec(),
            element: Element::empty_tree(),
        })
    };
    let put = |at: &[&[u8]], key: &[u8], element: Element| BatchOp::InsertOrReplace {
        path: path(at),
        key: key.to_vec(),
        element,
    };
    let entry = |key: &[u8]| {
        Op::Write(Write::IndexedInsert {
            path: path(&[RANKED, BOTH]),
            key: key.to_vec(),
            element: Element::empty_count_sum_tree(),
            tree: IndexedTree::CountSum,
        })
    };
    // The read of a band, after a commit or inside the transaction.
    let band_of = |committed: bool, descending: bool, (lo, hi): (i128, i128)| {
        let band = AxisQuery::bounded(IndexAxis::Sum, lo, hi, 5, descending);
        let read = Op::Read(Read::PathQuery {
            query: Box::new(PathQuery::new_axis(path(&[RANKED, BOTH]), band)),
            proven: true,
        });
        match committed {
            true => vec![Op::Commit, read],
            false => vec![read],
        }
    };
    let band = |committed: bool, descending: bool| band_of(committed, descending, (LO, HI));
    // The operations before the read: with `removed`, the seven of the
    // case but for its read; without, the tree stays.
    let before_the_read = |key: &[u8], removed: bool| {
        let axes = [IndexAxis::Count, IndexAxis::Sum, IndexAxis::Avg];
        let element = Element::empty_provable_count_provable_sum_indexed_tree(
            axes.map(|axis| (axis.tag(), None)).to_vec(),
        )
        .expect("the axes in their order");
        let mut ops = vec![
            tree_at_the_root(ABOVE),
            Op::FlagsBatch(vec![
                put(&[ABOVE], key, Element::empty_tree_with_flags(flags())),
                put(
                    &[ABOVE, key],
                    &[1],
                    Element::empty_sum_tree_with_flags(flags()),
                ),
            ]),
        ];
        if removed {
            ops.push(Op::FlagsBatch(vec![BatchOp::Delete {
                path: path(&[ABOVE]),
                key: key.to_vec(),
            }]));
        }
        ops.extend([
            tree_at_the_root(RANKED),
            Op::Batch(vec![BatchOp::InsertOnly {
                path: path(&[RANKED]),
                key: BOTH.to_vec(),
                element,
            }]),
            entry(ENTRY),
        ]);
        ops
    };

    // The subtree of the axis is the last on the line that holds a record
    // on both engines, whatever the key of the removed tree.
    let prefix = |segments: &[&[u8]]| build_prefix(segments.into()).value;
    let ranked = prefix(&[RANKED, BOTH]);
    let of_the_axis = secondary_prefix_for(&ranked, IndexAxis::Sum.tag()).value;
    let holding = [
        prefix(&[]),
        prefix(&[ABOVE]),
        prefix(&[RANKED]),
        ranked,
        secondary_prefix_for(&ranked, IndexAxis::Count.tag()).value,
        secondary_prefix_for(&ranked, IndexAxis::Avg.tag()).value,
    ];
    assert!(holding.iter().all(|other| *other < of_the_axis));

    let entries = |lines: &[String]| {
        lines
            .iter()
            .find(|line| line.starts_with("entries "))
            .cloned()
    };
    let unproven = |lines: &[String]| lines.iter().any(|line| line.starts_with("prove-failed"));
    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate().skip(3) {
        let number = number + 1;
        let mut differ = 0;
        for (key, committed) in KEYS.into_iter().flat_map(|key| [(key, false), (key, true)]) {
            let follows = prefix(&[ABOVE, key]) > of_the_axis;
            let what = format!("the key {key:?}, committed {committed}, grove version {number}");
            let alike = |ops: Vec<Op>, state: &str| {
                let run = ran(&Case::of(59, grove_version, ops));
                let report = run
                    .divergence
                    .as_ref()
                    .map(|divergence| &divergence.candidate);
                assert_eq!(report, None, "{what}, {state}");
                assert!(run.failed_steps.is_empty(), "{what}, {state}");
            };

            // The tree left where it is: a record follows on both engines
            // or on neither.
            let mut ops = before_the_read(key, false);
            ops.extend(band(committed, true));
            alike(ops, "the tree stays");

            let mut ops = before_the_read(key, true);
            ops.extend(band(committed, false));
            alike(ops, "the band in ascending order");

            // A second entry of a greater sum than the band's end: the
            // seek comes onto its record and asks nothing of the line.
            let mut ops = before_the_read(key, true);
            ops.extend([
                entry(SECOND),
                Op::Write(Write::Insert {
                    path: path(&[RANKED, BOTH, SECOND]),
                    key: b"x".to_vec(),
                    element: Element::new_sum_item(1_000_000),
                }),
            ]);
            ops.extend(band(committed, true));
            alike(ops, "the band ends below an entry");

            // A band above the entry: no row on either engine. Where a
            // record follows on RocksDB alone, the bytes loaded alone
            // differ, and the read is passed over.
            let mut ops = before_the_read(key, true);
            ops.extend(band_of(committed, true, ABOVE_THE_ENTRY));
            if follows {
                let case = Case::of(59, grove_version, ops);
                let run = ran(&case);
                let ended = run
                    .divergence
                    .as_ref()
                    .map(|divergence| &divergence.candidate);
                assert_eq!(ended, None, "{what}, a band above the entry");
                assert_eq!(run.ended_at, None, "{what}");
                assert!(run.failed_steps.is_empty(), "{what}");
                let [passed] = run.passed_past_the_last_key.as_slice() else {
                    panic!("{what}: {:?}", run.passed_past_the_last_key);
                };
                assert_eq!(passed.step, case.ops.len() - 1, "{what}");
                assert_eq!(passed.family, Some(Family::PastTheLastKey), "{what}");
                assert_eq!(passed.parts, [Part::Cost], "{what}");
                for lines in [&passed.reference, &passed.candidate] {
                    assert_eq!(entries(lines).as_deref(), Some("entries 0"), "{what}");
                }
                let apart = fields_apart(cost_of(&passed.reference), cost_of(&passed.candidate));
                let [(field, above)] = apart.as_slice() else {
                    panic!("{what}: {apart:?}");
                };
                assert_eq!(field, "loaded", "{what}");
                assert!(0 < *above && *above <= 288, "{what}: {above}");
            } else {
                alike(ops, "a band above the entry");
            }

            // The seven operations.
            let mut ops = before_the_read(key, true);
            ops.extend(band(committed, true));
            if !follows {
                alike(ops, "the removed tree comes before the axis");
                continue;
            }
            differ += 1;
            let case = Case::of(59, grove_version, ops);
            let run = ran(&case);
            // The run passes the read over and ends at nothing.
            let ended = run
                .divergence
                .as_ref()
                .map(|divergence| &divergence.candidate);
            assert_eq!(ended, None, "{what}");
            assert_eq!(run.ended_at, None, "{what}");
            assert!(run.failed_steps.is_empty(), "{what}");
            let family = Family::PastTheLastKey;
            assert_eq!(run.tally.families.passed_of(family), 1, "{what}");
            assert_eq!(run.tally.families.answers_of(family), 1, "{what}");
            let [divergence] = run.passed_past_the_last_key.as_slice() else {
                panic!("{what}: {:?}", run.passed_past_the_last_key);
            };
            let report = divergence.report(&case, "RocksDB", "LigninDB").join("\n");
            assert_eq!(divergence.step, case.ops.len() - 1, "{what}:\n{report}");
            assert_eq!(divergence.family, Some(family), "{what}:\n{report}");
            assert!(
                divergence.parts.contains(&Part::Result),
                "{what}:\n{report}"
            );
            let not_of_the_read = [Part::RootHash, Part::Proof, Part::Error];
            let other = divergence
                .parts
                .iter()
                .find(|part| not_of_the_read.contains(part));
            assert_eq!(other, None, "{what}:\n{report}");
            assert_eq!(
                entries(&divergence.reference).as_deref(),
                Some("entries 1"),
                "{what}:\n{report}"
            );
            assert_eq!(
                entries(&divergence.candidate).as_deref(),
                Some("entries 0"),
                "{what}:\n{report}"
            );
            // The proof is of the committed grove.
            assert_eq!(
                unproven(&divergence.reference),
                !committed,
                "{what}:\n{report}"
            );
            assert_eq!(
                unproven(&divergence.candidate),
                !committed,
                "{what}:\n{report}"
            );
            // Of the committed grove each engine makes a proof, and it is
            // verified.
            let proven = |lines: &[String]| {
                let made = lines.iter().any(|line| line.starts_with("proof "));
                made && lines.iter().any(|line| line == "verification verified")
            };
            assert_eq!(
                proven(&divergence.reference),
                committed,
                "{what}:\n{report}"
            );
            assert_eq!(
                proven(&divergence.candidate),
                committed,
                "{what}:\n{report}"
            );
            println!("{what}:\n{report}");
        }
        assert!(
            0 < differ && differ < 2 * KEYS.len(),
            "{differ} of {} differ, grove version {number}",
            2 * KEYS.len()
        );
    }
}

/// A read from right to left past the last key of a tree is judged as
/// its transaction sees the grove. A tree `s` holds three items, and a
/// tree with an item, under a name whose prefix comes behind `s`, is
/// removed by a batch's plain delete: RocksDB keeps the record of the
/// item and LigninDB does not, and nothing else lies behind `s`.
///
/// - The delete is still uncommitted in the transaction that reads `s`
///   past its last key: RocksDB answers the three rows and LigninDB
///   none, and the read is passed over and counted, as a read of the
///   case and as a read that a stream makes through the block. So it is
///   with the delete committed, and a second such read is counted as
///   well.
/// - The reading transaction then has a tree with an item of its own
///   behind `s`, uncommitted: each engine has a record behind `s` to
///   step back from, both answer the rows alike, and nothing is passed
///   over.
/// - A second tree behind `s` is dropped flat, and the drop is not
///   flushed: RocksDB still holds its record and LigninDB keeps a mark
///   for it, both answer the rows alike, and nothing is passed over.
/// - A read from right to left that ends at an inclusive bound seeks
///   back from that bound onto the last key itself, and steps from no
///   place outside `s`: alike. So is the read from left to right.
///
/// No run ends in any of these, on every grove version, and each goes
/// to its last operation.
///
/// - An item is put over a second tree behind `s`, which RocksDB keeps
///   the record of as well, before the plain delete: the records behind
///   `s` on RocksDB are then not those of the plain delete alone. The
///   read differs as before, is of no family, and ends the run.
#[test]
fn a_read_past_the_last_key_is_judged_as_its_transaction_sees_the_grove() {
    use grovedb_storage::prefix::build_prefix;
    use lignin_testkit::{
        diff::{Case, Family, Part},
        workload::{BatchOp, Op, Query, QueryItem, Read, TransactionOp, Write},
    };

    let insert = |at: &[&[u8]], key: &[u8], element: grovedb::Element| {
        Op::Write(Write::Insert {
            path: at.iter().map(|segment| segment.to_vec()).collect(),
            key: key.to_vec(),
            element,
        })
    };
    let query = |item: QueryItem, left_to_right: bool| {
        Read::Query(Query {
            path: vec![b"s".to_vec()],
            items: vec![item],
            subquery_path: None,
            subquery_all: false,
            limit: None,
            left_to_right,
            raw: true,
        })
    };
    let read = |item: QueryItem, left_to_right: bool| Op::Read(query(item, left_to_right));
    // Two names at the root whose subtrees come behind that of `s`.
    let prefix = |name: &[u8]| {
        let path: &[&[u8]] = &[name];
        build_prefix(path.into()).value
    };
    let names: Vec<Vec<u8>> = (0..16)
        .map(|name| format!("a{name}").into_bytes())
        .collect();
    let behind: Vec<&[u8]> = names
        .iter()
        .map(Vec::as_slice)
        .filter(|name| prefix(name) > prefix(b"s"))
        .collect();
    let [removed, live, ..] = behind.as_slice() else {
        panic!("two names behind `s`: {behind:?}");
    };
    let (removed, live) = (*removed, *live);

    let tree = grovedb::Element::empty_tree;
    let item = |byte: u8| grovedb::Element::new_item(vec![byte]);
    let grove = || {
        let mut ops = vec![insert(&[], b"s", tree())];
        ops.extend((1..=3u8).map(|key| insert(&[b"s"], &[key], item(key))));
        ops.extend([
            insert(&[], removed, tree()),
            insert(&[removed], b"x", item(9)),
            Op::Commit,
        ]);
        ops
    };
    let plain_delete = || {
        Op::Batch(vec![BatchOp::Delete {
            path: Vec::new(),
            key: removed.to_vec(),
        }])
    };
    let past_the_last_key = || read(QueryItem::RangeTo(vec![9]), false);
    // A second tree behind `s`, with an item.
    let a_second_tree = || [insert(&[], live, tree()), insert(&[live], b"y", item(8))];

    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        let ran_with = |then: Vec<Op>| {
            let mut ops = grove();
            ops.extend(then);
            let case = Case::of(61, grove_version, ops);
            let run = ran(&case);
            (case, run)
        };
        // How many reads the run passed over, and the steps that both
        // engines refused alike; it ended at none, and went to its last
        // operation.
        let went_on = |then: Vec<Op>, what: &str| {
            let (case, run) = ran_with(then);
            let what = format!("{what}, grove version {number}");
            let report = run
                .divergence
                .as_ref()
                .map(|divergence| divergence.report(&case, "RocksDB", "LigninDB").join("\n"));
            assert_eq!(report, None, "{what}");
            assert_eq!(run.ended_at, None, "{what}");
            assert_eq!(run.cut_short, None, "{what}");
            assert_eq!(run.tally.steps, case.ops.len() as u64, "{what}");
            let counted = run.tally.families.passed_of(Family::PastTheLastKey);
            assert_eq!(run.passed_past_the_last_key.len() as u64, counted, "{what}");
            for passed in &run.passed_past_the_last_key {
                assert_eq!(passed.family, Some(Family::PastTheLastKey), "{what}");
            }
            (counted, run.failed_steps)
        };
        // The same, of a run in which no step was refused.
        let passed = |then: Vec<Op>, what: &str| {
            let (counted, refused) = went_on(then, what);
            assert_eq!(refused, [0usize; 0], "{what}, grove version {number}");
            counted
        };

        let uncommitted = vec![plain_delete(), past_the_last_key()];
        assert_eq!(
            passed(uncommitted, "the delete in the reading transaction"),
            1
        );
        let through_the_block = TransactionOp::BlockRead(query(QueryItem::RangeTo(vec![9]), false));
        let of_a_stream = vec![plain_delete(), Op::Transaction(through_the_block)];
        assert_eq!(passed(of_a_stream, "a read through the block"), 1);
        let committed = vec![plain_delete(), Op::Commit, past_the_last_key()];
        assert_eq!(passed(committed, "the delete committed"), 1);
        let twice = vec![
            plain_delete(),
            past_the_last_key(),
            Op::Commit,
            past_the_last_key(),
        ];
        assert_eq!(passed(twice, "read before and after the commit"), 2);

        let mut a_live_record = vec![plain_delete(), Op::Commit];
        a_live_record.extend(a_second_tree());
        a_live_record.push(past_the_last_key());
        assert_eq!(
            passed(a_live_record, "a record of the transaction's own behind"),
            0
        );

        let mut a_pending_drop = Vec::from(a_second_tree());
        a_pending_drop.extend([
            Op::Commit,
            plain_delete(),
            Op::Commit,
            Op::Write(Write::DropFlat {
                path: Vec::new(),
                key: live.to_vec(),
            }),
            past_the_last_key(),
        ]);
        let the_drop = grove().len() + a_pending_drop.len() - 2;
        let (dropped, refused) = went_on(a_pending_drop, "a flat drop that is not flushed");
        assert_eq!(dropped, 0, "grove version {number}");
        // Where the grove version has no flat drop, both engines refuse
        // it alike, the tree stays, and its record is live. The latest
        // has one.
        let taken = refused.is_empty();
        assert!(taken || refused == [the_drop], "{refused:?}, {number}");
        assert!(taken || number < GROVE_VERSIONS.len(), "{refused:?}");
        println!("grove version {number}: the flat drop was taken: {taken}");

        let inclusive = read(QueryItem::RangeInclusive(vec![1], vec![9]), false);
        let to_an_inclusive_end = vec![plain_delete(), Op::Commit, inclusive];
        assert_eq!(passed(to_an_inclusive_end, "an inclusive end"), 0);
        let from_the_left = read(QueryItem::RangeTo(vec![9]), true);
        let ascending = vec![plain_delete(), Op::Commit, from_the_left];
        assert_eq!(passed(ascending, "from left to right"), 0);

        // An item over a second tree behind `s`, and then the plain
        // delete: of no family. LigninDB answers the read as the copy
        // of RocksDB that the case keeps, and the run goes on.
        let mut written_over = Vec::from(a_second_tree());
        written_over.extend([
            Op::Commit,
            Op::Batch(vec![BatchOp::InsertOrReplace {
                path: Vec::new(),
                key: live.to_vec(),
                element: item(1),
            }]),
            Op::Commit,
            plain_delete(),
            Op::Commit,
            past_the_last_key(),
        ]);
        let (case, run) = ran_with(written_over);
        let what = format!("an item over a second tree, grove version {number}");
        let family = Family::PastTheLastKey;
        assert_eq!(run.tally.families.passed_of(family), 0, "{what}");
        assert!(run.passed_past_the_last_key.is_empty(), "{what}");
        assert_eq!((&run.divergence, run.ended_at), (&None, None), "{what}");
        let [divergence] = run.against_the_copy_alone.as_slice() else {
            panic!("{what}: {:?}", run.against_the_copy_alone);
        };
        let report = divergence.report(&case, "RocksDB", "LigninDB").join("\n");
        assert_eq!(divergence.family, None, "{what}:\n{report}");
        assert_eq!(divergence.step, case.ops.len() - 1, "{what}:\n{report}");
        assert!(
            divergence.parts.contains(&Part::Result),
            "{what}:\n{report}"
        );
        let rows = |lines: &[String]| lines.iter().find(|line| line.starts_with("rows ")).cloned();
        let answered = (rows(&divergence.reference), rows(&divergence.candidate));
        let expected = (Some("rows 3".to_string()), Some("rows 0".to_string()));
        assert_eq!(answered, expected, "{what}:\n{report}");
    }
}

/// The operations of a case that reads a tree `s` from right to left
/// past its last key beside a tree that a batch's plain delete removed,
/// up to that delete: `s` holds three items and the tree `beside` it
/// one, both committed.
fn a_tree_beside_one_to_remove(beside: &[u8]) -> Vec<lignin_testkit::workload::Op> {
    use lignin_testkit::workload::{Op, Write};

    let insert = |at: &[&[u8]], key: &[u8], element: grovedb::Element| {
        Op::Write(Write::Insert {
            path: at.iter().map(|segment| segment.to_vec()).collect(),
            key: key.to_vec(),
            element,
        })
    };
    let mut ops = vec![insert(&[], b"s", grovedb::Element::empty_tree())];
    for key in 1..=3u8 {
        ops.push(insert(
            &[b"s"],
            &[key],
            grovedb::Element::new_item(vec![key]),
        ));
    }
    ops.extend([
        insert(&[], beside, grovedb::Element::empty_tree()),
        insert(&[beside], b"x", grovedb::Element::new_item(vec![9])),
        Op::Commit,
    ]);
    ops
}

/// The two reads of `s` from right to left past its last key: a range
/// of `s` itself, and rows of the root with a subquery that reads `s`
/// by a range.
fn reads_past_the_last_key() -> [lignin_testkit::workload::Op; 2] {
    use lignin_testkit::workload::{Op, Query, QueryItem, Read};

    let range = Op::Read(Read::Query(Query {
        path: vec![b"s".to_vec()],
        items: vec![QueryItem::RangeTo(vec![9])],
        subquery_path: None,
        subquery_all: false,
        limit: None,
        left_to_right: false,
        raw: true,
    }));
    let mut below = grovedb::Query::new_with_direction(false);
    below.insert_range(vec![0]..vec![9]);
    let mut at_the_root = grovedb::Query::new_single_key(b"s".to_vec());
    at_the_root.set_subquery(below);
    let rows = Op::Read(Read::Rows {
        query: Box::new(grovedb::PathQuery::new_unsized(Vec::new(), at_the_root)),
        raw: true,
    });
    [range, rows]
}

/// A read from right to left past the last key of a tree is asked of a
/// copy of RocksDB, and RocksDB's block goes on as it was, also where
/// an undo scope is open on the block at the read. A tree `s` holds
/// three items, and a tree with an item, under a name whose prefix
/// comes behind `s`, is removed by a batch's plain delete inside an
/// undo scope of the block. `s` is read past its last key with the
/// scope open, by a range of its own and through a subquery; the scope
/// is finished or rolled back; the block commits; and `s` is read
/// again.
///
/// Where the engines differ at the first read it is passed over and
/// counted: one question to a copy, with every operation before the
/// read made again. Both engines take the commit. After a scope that
/// was finished the second read is passed over as well, by a second
/// copy; after one that was rolled back the tree is there again and
/// the engines answer alike. No run ends and none is cut short, on
/// every grove version.
#[test]
fn a_read_past_the_last_key_inside_an_undo_scope_is_asked_of_a_copy_and_the_block_commits() {
    use lignin_testkit::{
        diff::{Case, Family},
        workload::{BatchOp, Op, TransactionOp},
    };

    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        for (form, read) in reads_past_the_last_key().into_iter().enumerate() {
            for rolled_back in [false, true] {
                let mut differ = 0;
                for name in 0..12 {
                    let a = format!("a{name}").into_bytes();
                    let close = match rolled_back {
                        true => TransactionOp::RollbackUndoScope,
                        false => TransactionOp::FinishUndoScope,
                    };
                    let mut ops = a_tree_beside_one_to_remove(&a);
                    ops.extend([
                        Op::Transaction(TransactionOp::BeginUndoScope),
                        Op::Batch(vec![BatchOp::Delete {
                            path: Vec::new(),
                            key: a.clone(),
                        }]),
                        read.clone(),
                        Op::Transaction(close),
                        Op::Commit,
                        read.clone(),
                    ]);
                    let (first, second) = (ops.len() - 4, ops.len() - 1);
                    let case = Case::of(54, grove_version, ops);
                    let run = ran(&case);
                    let what = format!(
                        "a{name}, read {form}, rolled back {rolled_back}, grove version {number}"
                    );
                    assert!(run.divergence.is_none(), "{what}: {:?}", run.divergence);
                    assert_eq!(run.cut_short, None, "{what}");
                    assert_eq!(run.ended_at, None, "{what}");
                    assert!(
                        run.failed_steps.is_empty(),
                        "{what}: {:?}",
                        run.failed_steps
                    );
                    assert_eq!(run.tally.steps as usize, case.ops.len(), "{what}");
                    let passed = run.passed_past_the_last_key.as_slice();
                    let steps: Vec<usize> = passed.iter().map(|passed| passed.step).collect();
                    let tally = &run.tally;
                    assert_eq!(tally.asked_again as usize, steps.len(), "{what}");
                    assert_eq!(tally.asked_again_otherwise, 0, "{what}");
                    assert_eq!(tally.broken, 0, "{what}");
                    assert_eq!(
                        tally.made_again as usize,
                        steps.iter().sum::<usize>(),
                        "{what}"
                    );
                    if steps.is_empty() {
                        continue;
                    }
                    differ += 1;
                    let expected = match rolled_back {
                        true => vec![first],
                        false => vec![first, second],
                    };
                    assert_eq!(steps, expected, "{what}");
                    let family = Some(Family::PastTheLastKey);
                    assert!(
                        passed.iter().all(|passed| passed.family == family),
                        "{what}"
                    );
                }
                assert!(
                    differ > 0,
                    "read {form}, rolled back {rolled_back}, grove version {number}"
                );
            }
        }
    }
}

/// A copy of the reference that cannot be kept ends its case as broken
/// in the instrument, by that name, and as no finding against an
/// engine. The reference here opens one database and no more, so no
/// copy of it can be opened. Each case removes a tree that holds an
/// item by a batch's plain delete, which leaves a record on RocksDB:
/// the case is cut short at that delete, counted as broken, with no
/// divergence, nothing passed over and no question asked.
#[test]
#[expect(
    clippy::result_large_err,
    reason = "a database is opened with GroveDB's own error, whatever its size"
)]
fn a_copy_that_cannot_be_kept_ends_its_case_as_broken_in_the_instrument() {
    use std::sync::atomic::{AtomicU64, Ordering};

    use lignin_testkit::{
        diff::{run, Case, Stored, BROKEN_IN_THE_INSTRUMENT, COPY_NOT_KEPT},
        golden::run::STACK_BYTES,
        workload::{BatchOp, Op},
    };

    let [read, _] = reads_past_the_last_key();
    for name in 0..12 {
        let a = format!("a{name}").into_bytes();
        let mut ops = a_tree_beside_one_to_remove(&a);
        ops.extend([
            Op::Batch(vec![BatchOp::Delete {
                path: Vec::new(),
                key: a.clone(),
            }]),
            Op::Commit,
            read.clone(),
        ]);
        let latest = GROVE_VERSIONS.last().expect("a grove version");
        let case = Case::of(55, latest, ops);
        let opened = AtomicU64::new(0);
        let worn_out = Side::<Reference>::opened_by("RocksDB", move |dir| {
            if opened.fetch_add(1, Ordering::Relaxed) >= 1 {
                return Err(grovedb::Error::InvalidInput("no database any more"));
            }
            grovedb::GroveDb::open_with_engine(dir)
        });
        let scratch = scratch();
        let ran = std::thread::scope(|scope| {
            std::thread::Builder::new()
                .stack_size(STACK_BYTES)
                .spawn_scoped(scope, || {
                    run(
                        &case,
                        &worn_out,
                        &Side::<Candidate>::of("LigninDB"),
                        scratch.path(),
                        Stored::Every(1),
                        &|| false,
                    )
                })
                .expect("a thread")
                .join()
                .expect("the case runs")
        })
        .expect("the run");
        let what = format!("a{name}");
        assert!(ran.divergence.is_none(), "{what}: {:?}", ran.divergence);
        assert!(ran.passed_past_the_last_key.is_empty(), "{what}");
        let Some(why) = &ran.cut_short else {
            panic!("{what}: the case went on with no copy of the reference");
        };
        // The plain delete, before the commit and the read.
        let at = case.ops.len() - 3;
        let begins = format!("at step {at}, {BROKEN_IN_THE_INSTRUMENT}{COPY_NOT_KEPT}");
        assert!(why.starts_with(&begins), "{what}: {why}");
        assert!(why.contains("no database any more"), "{what}: {why}");
        assert_eq!(ran.cut_short_at, Some(at), "{what}");
        assert_eq!(ran.tally.broken, 1, "{what}");
        assert_eq!(ran.tally.cut_short, 1, "{what}");
        assert_eq!(ran.tally.asked_again, 0, "{what}");
        assert_eq!(ran.copied_at, None, "{what}");
    }
}

/// A case as a run generated it, on grove version 4, with a read of
/// rows whose subquery reads a tree from right to left by a range that
/// ends past its last key, behind which RocksDB alone holds the records
/// that a plain delete left. The engines differ in the cost of that
/// read and in the rows that its offset skips: RocksDB steps back from
/// a kept record onto a key of the tree, and LigninDB stands on no
/// record. A copy of RocksDB without those records answers as LigninDB
/// does, in the rows it skips and in the cost to the byte: the read is
/// passed over and counted, and the case goes on to its end.
#[test]
fn a_generated_read_through_a_subquery_past_the_last_key_is_passed_over_by_a_copy() {
    use lignin_testkit::diff::Family;

    let seed = 0x6220_e71d_a09d_13dd_u64;
    let shape = Shape::default()
        .for_grove_version(4)
        .expect("a grove version");
    let (case, ran) = generated_of_and_run(seed, 4, &shape);
    let what = format!("{seed:#x} on grove version 4");
    let at = 893;
    let passed = ran
        .passed_past_the_last_key
        .iter()
        .find(|passed| passed.step == at)
        .unwrap_or_else(|| panic!("{what}: the read at step {at} is not passed over"));
    let report = passed.report(&case, "RocksDB", "LigninDB").join("\n");
    assert_eq!(
        passed.parts,
        [Part::Cost, Part::Result],
        "{what}:\n{report}"
    );
    assert_eq!(
        passed.family,
        Some(Family::PastTheLastKey),
        "{what}:\n{report}"
    );
    let tally = &ran.tally;
    assert!(tally.asked_again >= 1, "{what}");
    assert_eq!(tally.asked_again_otherwise, 0, "{what}");
    assert_eq!(tally.broken, 0, "{what}");
    assert!(tally.made_again >= at as u64, "{what}");
    println!(
        "{what}: {} reads asked of a copy, {} operations made again, {} steps\n{report}",
        tally.asked_again, tally.made_again, tally.steps
    );
}

/// A copy of RocksDB is given what RocksDB was given and no more. A
/// case that keeps the contract of a put leaves out an operation that
/// would break it, on both engines: here a batch that puts an item
/// over the tree `s`, which holds items, between the plain delete and
/// the read of `s` past its last key. GroveDB takes such a batch. The
/// copy is not given it either: it holds `s` as RocksDB does and
/// answers the read as RocksDB did, and the read is passed over where
/// the engines differ. A copy that was given the batch would hold an
/// item at `s` and answer the read otherwise, and the case would end as
/// broken in the instrument.
#[test]
fn a_copy_is_not_given_an_operation_that_the_case_left_out() {
    use lignin_testkit::{
        diff::{Case, Family},
        workload::{BatchOp, Op},
    };

    let [read, _] = reads_past_the_last_key();
    let latest = GROVE_VERSIONS.last().expect("a grove version");
    let mut differ = 0;
    for name in 0..12 {
        let a = format!("a{name}").into_bytes();
        let mut ops = a_tree_beside_one_to_remove(&a);
        ops.extend([
            Op::Batch(vec![BatchOp::Delete {
                path: Vec::new(),
                key: a.clone(),
            }]),
            Op::Batch(vec![BatchOp::InsertOrReplace {
                path: Vec::new(),
                key: b"s".to_vec(),
                element: grovedb::Element::new_item(vec![7]),
            }]),
            read.clone(),
        ]);
        let case = Case::of(56, latest, ops).keeping_the_put_contract(true);
        let run = ran(&case);
        let what = format!("a{name}");
        assert!(run.divergence.is_none(), "{what}: {:?}", run.divergence);
        assert_eq!(run.cut_short, None, "{what}");
        assert_eq!(run.tally.left_out, 1, "{what}");
        assert_eq!(run.tally.broken, 0, "{what}");
        let passed = run.passed_past_the_last_key.as_slice();
        assert_eq!(run.tally.asked_again as usize, passed.len(), "{what}");
        let [passed] = passed else {
            assert!(passed.is_empty(), "{what}");
            continue;
        };
        differ += 1;
        assert_eq!(passed.step, case.ops.len() - 1, "{what}");
        assert_eq!(passed.family, Some(Family::PastTheLastKey), "{what}");
        // Every operation before the read but the one that was left out.
        assert_eq!(run.tally.made_again as usize, case.ops.len() - 2, "{what}");
    }
    assert!(differ > 0);
}

/// A case as a run generated it, on grove version 5: a batch of plain
/// deletes below a tree that a batch's plain delete removed, which also
/// deletes in a tree beside it, after the case has met an element that
/// takes part in backward references. Both engines refuse the batch,
/// one level apart: RocksDB opens a subtree by a record it kept and
/// refuses at the tree above, LigninDB refuses at the subtree. A copy
/// of RocksDB without the kept records refuses the batch in LigninDB's
/// words and at LigninDB's cost: the refusal is passed over and
/// counted, and the case goes on to its end.
#[test]
fn a_generated_batch_of_deletes_refused_one_level_apart_is_judged_by_a_copy() {
    use lignin_testkit::diff::Family;

    let seed = 0x6a1f_af61_5058_c7b0_u64;
    let shape = Shape::default()
        .for_grove_version(5)
        .expect("a grove version");
    let (case, ran) = generated_of_and_run(seed, 5, &shape);
    let what = format!("{seed:#x} on grove version 5");
    let at = 1937;
    let passed = ran
        .passed_refusals
        .iter()
        .find(|passed| passed.step == at)
        .unwrap_or_else(|| panic!("{what}: the refusal at step {at} is not passed over"));
    let report = passed.report(&case, "RocksDB", "LigninDB").join("\n");
    assert_eq!(passed.parts, [Part::Cost], "{what}:\n{report}");
    assert_eq!(
        passed.family,
        Some(Family::RefusedBelowPlainDelete),
        "{what}:\n{report}"
    );
    let tally = &ran.tally;
    assert!(tally.asked_again >= 1, "{what}");
    assert_eq!(tally.asked_again_otherwise, 0, "{what}");
    assert_eq!(tally.broken, 0, "{what}");
    println!(
        "{what}: {} steps asked of a copy, {} operations made again, {} steps\n{report}",
        tally.asked_again, tally.made_again, tally.steps
    );
}

/// Runs `case` on `reference` and on `candidate`, with what they store
/// compared after every write.
fn ran_between(
    case: &lignin_testkit::diff::Case,
    reference: &Side<Reference>,
    candidate: &Side<Candidate>,
) -> lignin_testkit::diff::Run {
    ran_with(
        case,
        reference,
        candidate,
        lignin_testkit::diff::Stored::Every(1),
    )
}

/// Runs `case` on `reference` and on `candidate`, with what they store
/// compared as `stored` says.
fn ran_with(
    case: &lignin_testkit::diff::Case,
    reference: &Side<Reference>,
    candidate: &Side<Candidate>,
    stored: lignin_testkit::diff::Stored,
) -> lignin_testkit::diff::Run {
    use lignin_testkit::{diff::run, golden::run::STACK_BYTES};

    let scratch = scratch();
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(STACK_BYTES)
            .spawn_scoped(scope, || {
                run(case, reference, candidate, scratch.path(), stored, &|| {
                    false
                })
            })
            .expect("a thread")
            .join()
            .expect("the case runs")
    })
    .expect("the run")
}

/// A case in which a tree that holds elements is removed by a plain
/// delete, is made again and is written, committed: the tree `p/t`
/// written with `keys`; or, with `over`, a tree `p/t/u` in it, which is
/// written over while it holds an element and is then written with
/// `keys`. With the case goes the path of the tree that holds the keys.
fn written_where_a_plain_delete_removed(
    over: bool,
    keys: &[&[u8]],
) -> (Vec<lignin_testkit::workload::Op>, Vec<Vec<u8>>) {
    use lignin_testkit::workload::{BatchOp, Op, Write};

    let path = |segments: &[&[u8]]| -> Vec<Vec<u8>> {
        segments.iter().map(|segment| segment.to_vec()).collect()
    };
    let item = |byte: u8| grovedb::Element::new_item(vec![byte]);
    let tree = grovedb::Element::empty_tree;
    let insert = |at: &[Vec<u8>], key: &[u8], element: grovedb::Element| {
        Op::Write(Write::Insert {
            path: at.to_vec(),
            key: key.to_vec(),
            element,
        })
    };
    let put = |at: &[Vec<u8>], key: &[u8], element: grovedb::Element| BatchOp::InsertOrReplace {
        path: at.to_vec(),
        key: key.to_vec(),
        element,
    };
    let (p, pt, ptu) = (
        path(&[b"p"]),
        path(&[b"p", b"t"]),
        path(&[b"p", b"t", b"u"]),
    );
    let mut ops = vec![
        insert(&[], b"p", tree()),
        Op::Batch(vec![
            put(&p, b"t", tree()),
            put(&pt, b"a", item(1)),
            put(&pt, b"b", item(2)),
        ]),
        Op::Commit,
        Op::Batch(vec![BatchOp::Delete {
            path: p.clone(),
            key: b"t".to_vec(),
        }]),
        Op::Commit,
        insert(&p, b"t", tree()),
    ];
    let written = match over {
        false => pt,
        true => {
            ops.push(insert(&pt, b"u", tree()));
            ops.push(insert(&ptu, b"x", item(3)));
            ops.push(Op::Commit);
            ops.push(Op::Batch(vec![put(&pt, b"u", tree())]));
            ops.push(Op::Commit);
            ptu
        }
    };
    for key in keys {
        ops.push(insert(&written, key, item(5)));
    }
    ops.push(Op::Commit);
    (ops, written)
}

/// LigninDB, made to lose the tree at `tree` before the operation at
/// `step`: the node records under `keys`, which are all it holds, are
/// removed from its block and its root is stated as none, while the
/// element above it still names the root and its hash. A store of
/// LigninDB takes that. It refuses a write that removes one record
/// which a link still names, so one record of several cannot be lost
/// so.
fn losing(tree: &[Vec<u8>], keys: &[&[u8]], step: usize) -> Side<Candidate> {
    use grovedb::engine::Engine;
    use grovedb_merk::store::{NodeChangeSet, NodeStore};
    use grovedb_path::SubtreePath;

    let tree = tree.to_vec();
    let keys: Vec<Vec<u8>> = keys.iter().map(|key| key.to_vec()).collect();
    Side::<Candidate>::of("LigninDB").planted_by(move |db, block, at| {
        if at != step {
            return;
        }
        let segments: Vec<&[u8]> = tree.iter().map(Vec::as_slice).collect();
        let handle = db
            .engine()
            .immediate_subtree(SubtreePath::from(segments.as_slice()), block)
            .unwrap();
        let mut changes = NodeStore::change_set(&handle);
        for key in &keys {
            changes.delete_node(key, None);
        }
        changes.state_root(None);
        NodeStore::commit(&handle, changes)
            .unwrap()
            .expect("the records are removed");
    })
}

/// A record that LigninDB has lost in a tree which was made again where
/// a plain delete removed one is not taken away from the copy of
/// RocksDB, and the loss is found.
///
/// The fault is planted: LigninDB loses every node record of a tree
/// that was written after it was made again at such a place, or after
/// it was written over a tree below such a place, while the element
/// above still names its root (`losing`). RocksDB's block holds those
/// records, LigninDB's does not, and they lie at or below a tree that a
/// plain delete removed, as the records do that the delete left. An
/// element of RocksDB leads to them, so a copy keeps them.
///
/// - A write below the lost key, which both engines refuse: RocksDB
///   reads the element under the key and LigninDB reads none, so they
///   differ in the cost and the error. A copy is asked, keeps the
///   record, answers as RocksDB did, and the step ends the run. Without
///   the fault the engines refuse it alike.
/// - A write into the tree ends the run at its step by the root hash.
/// - Where nothing reads the tree, the commit of the block that holds
///   the loss ends the run: LigninDB does not store what the copy of
///   RocksDB stores. In a run that does not compare what is stored, the
///   physical checker of LigninDB's store finds the loss when the case
///   has ended.
#[test]
fn a_record_that_the_candidate_lost_where_a_tree_was_made_again_is_found() {
    use lignin_testkit::{
        diff::Case,
        workload::{BatchOp, Op, Write},
    };

    let item = |byte: u8| grovedb::Element::new_item(vec![byte]);
    let one: &[&[u8]] = &[b"k"];
    let two: &[&[u8]] = &[b"k", b"m"];
    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        for (over, keys) in [(false, one), (false, two), (true, one), (true, two)] {
            let what = format!("grove version {number}, over {over}, {} keys", keys.len());
            let (written, tree) = written_where_a_plain_delete_removed(over, keys);
            let lost_at = written.len();
            let below_the_key = {
                let mut below = tree.clone();
                below.push(b"k".to_vec());
                below
            };
            let refused = Op::Batch(vec![BatchOp::InsertOrReplace {
                path: below_the_key,
                key: b"x".to_vec(),
                element: item(7),
            }]);
            let beside = Op::Write(Write::Insert {
                path: tree.clone(),
                key: b"n".to_vec(),
                element: item(7),
            });
            let then = |op: Op| {
                let mut ops = written.clone();
                ops.push(op);
                Case::of(37, grove_version, ops)
            };
            let reference = Side::<Reference>::of("RocksDB");

            // Without the fault the engines refuse the write alike.
            let case = then(refused.clone());
            let run = ran(&case);
            assert_eq!(run.divergence, None, "{what}");
            assert_eq!(run.failed_steps, [lost_at], "{what}");
            assert!(run.passed_refusals.is_empty(), "{what}");
            assert_eq!(run.tally.asked_again, 0, "{what}");

            // With it LigninDB answers otherwise than the copy of RocksDB
            // that the case keeps, and than the copy made for the
            // question, which is asked beside it.
            let run = ran_between(&case, &reference, &losing(&tree, keys, lost_at));
            let found = run.divergence.as_ref().expect(&what);
            assert_eq!(found.step, lost_at, "{what}");
            assert!(
                !found.parts.is_empty()
                    && found
                        .parts
                        .iter()
                        .all(|part| [Part::Cost, Part::Error].contains(part)),
                "{what}: {:?}",
                found.parts
            );
            assert!(run.passed_refusals.is_empty(), "{what}");
            assert_eq!(run.tally.asked_again, 1, "{what}");
            assert_eq!(run.tally.asked_again_otherwise, 1, "{what}");
            assert_eq!(run.tally.beside.verdicts_alike, 1, "{what}");
            assert_eq!(run.tally.broken, 0, "{what}");

            // A write into the tree: the root hash.
            let case = then(beside);
            let run = ran_between(&case, &reference, &losing(&tree, keys, lost_at));
            let found = run.divergence.as_ref().expect(&what);
            assert_eq!(found.step, lost_at, "{what}");
            assert!(found.parts.contains(&Part::RootHash), "{:?}", found.parts);
            assert_eq!(run.tally.asked_again, 0, "{what}");

            // Nothing reads the tree: what is stored, at the commit.
            let case = then(Op::Commit);
            let run = ran_between(&case, &reference, &losing(&tree, keys, lost_at));
            let found = run.divergence.as_ref().expect(&what);
            assert_eq!(found.step, lost_at, "{what}");
            assert_eq!(found.parts, [Part::Stored], "{what}");
            assert!(
                found.reference[0].starts_with(lignin_testkit::diff::OF_THE_COPY),
                "{what}: {:?}",
                found.reference
            );

            // And where what is stored is not compared: the physical
            // checker at the end.
            let unseen = lignin_testkit::diff::Stored::Never;
            let run = ran_with(&case, &reference, &losing(&tree, keys, lost_at), unseen);
            let found = run.divergence.as_ref().expect(&what);
            assert_eq!(found.parts, [Part::Check], "{what}");
            assert!(
                found.candidate[0].ends_with("findings of the physical checker"),
                "{what}: {:?}",
                found.candidate
            );
        }
    }
}

/// Where a link of RocksDB's block cannot be followed before a question
/// to a copy, no copy is made and the case ends by name: what no link
/// was followed to cannot be said to have been left by a delete, and is
/// not taken away.
///
/// A write below a tree that a plain delete removed is refused by both
/// engines with other costs, which a copy is asked about. Before it, a
/// node record of the root tree that a link names, one that neither
/// engine reads for the write, is spoiled in RocksDB's block in one of
/// three ways: it is removed; bytes that read as no node are put under
/// its key; or the bytes of the node that links it are put under its
/// key, so that it links itself.
#[test]
fn a_link_of_the_reference_that_cannot_be_followed_ends_the_case_by_name() {
    use grovedb::engine::Engine;
    use grovedb_path::SubtreePath;
    use grovedb_storage::StorageContext;
    use lignin_testkit::{
        diff::{
            state::{node_under, take_away, NOT_FOLLOWED},
            Case, BROKEN_IN_THE_INSTRUMENT,
        },
        workload::{BatchOp, Op, Write},
    };

    #[derive(Clone, Copy, Debug)]
    enum Spoiled {
        Removed,
        NoNode,
        LinkedTwice,
    }

    let path = |segments: &[&[u8]]| -> Vec<Vec<u8>> {
        segments.iter().map(|segment| segment.to_vec()).collect()
    };
    let put = |at: &[&[u8]], key: &[u8], element: grovedb::Element| BatchOp::InsertOrReplace {
        path: path(at),
        key: key.to_vec(),
        element,
    };
    let insert = |key: &[u8], element: grovedb::Element| {
        Op::Write(Write::Insert {
            path: Vec::new(),
            key: key.to_vec(),
            element,
        })
    };
    let sum = || grovedb::Element::new_sum_item(4);
    // `p` is the root of the root tree, and `z` its child.
    let ops = vec![
        insert(b"p", grovedb::Element::empty_tree()),
        insert(b"z", grovedb::Element::new_item(vec![9])),
        Op::Batch(vec![
            put(&[b"p"], b"t", grovedb::Element::empty_tree()),
            put(&[b"p", b"t"], &[1], grovedb::Element::empty_sum_tree()),
            put(&[b"p", b"t", &[1]], b"k", sum()),
        ]),
        Op::Commit,
        Op::Batch(vec![BatchOp::Delete {
            path: path(&[b"p"]),
            key: b"t".to_vec(),
        }]),
        Op::Commit,
        Op::Batch(vec![put(&[b"p", b"t", &[1]], b"k", sum())]),
    ];
    let refused = ops.len() - 1;
    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        let case = Case::of(41, grove_version, ops.clone());
        // As it is, the refusal is asked of a copy and passed over.
        let run = ran(&case);
        assert_eq!(run.divergence, None, "grove version {number}");
        assert_eq!(run.cut_short, None, "grove version {number}");
        assert_eq!(run.tally.asked_again, 1, "grove version {number}");

        for (spoiled, said) in [
            (
                Spoiled::Removed,
                "a link names the key 7a in /, where no node is",
            ),
            (
                Spoiled::NoNode,
                "the record under the key 7a in / reads as no node",
            ),
            (Spoiled::LinkedTwice, "two links name the key 7a in /"),
        ] {
            let what = format!("grove version {number}, {spoiled:?}");
            let broken = Side::<Reference>::of("RocksDB").planted_by(move |db, block, step| {
                if step != refused {
                    return;
                }
                let root_tree: Vec<Vec<u8>> = Vec::new();
                let bytes = match spoiled {
                    Spoiled::Removed => {
                        let gone = (Vec::new(), b"z".to_vec());
                        return take_away(db, block, &[&gone]).expect("taken away");
                    }
                    Spoiled::NoNode => vec![0xff; 5],
                    Spoiled::LinkedTwice => {
                        let above = node_under(db, block, &root_tree, b"p", grove_version);
                        above.expect("read").expect("the node that links it").0
                    }
                };
                let handle = db
                    .engine()
                    .immediate_subtree(SubtreePath::from(root_tree.as_slice()), block)
                    .unwrap();
                StorageContext::put(&handle, b"z", &bytes, None, None)
                    .unwrap()
                    .expect("a record");
            });
            // The candidate is held to the reference alone here: a case
            // that keeps a copy of the reference does not need the
            // question.
            let alone = Side::<Candidate>::of("LigninDB").held_to_the_reference_alone();
            let run = ran_between(&case, &broken, &alone);
            assert_eq!(run.divergence, None, "{what}");
            assert_eq!(run.cut_short_at, Some(refused), "{what}");
            let why = run.cut_short.as_deref().unwrap_or_default();
            assert!(why.contains(BROKEN_IN_THE_INSTRUMENT), "{what}: {why}");
            assert!(why.contains(NOT_FOLLOWED), "{what}: {why}");
            assert!(why.contains(said), "{what}: {why}");
            // No copy was made, and nothing was passed over.
            assert_eq!(run.tally.made_again, 0, "{what}");
            assert_eq!(run.tally.broken, 1, "{what}");
            assert!(run.passed_refusals.is_empty(), "{what}");
        }
    }
}

/// A divergence at a step stands where LigninDB's store is left
/// unsound: the close of a debug build checks the store and panics on
/// what it finds, and the run still returns what it found at the step.
///
/// LigninDB loses a tree that was made again where a plain delete
/// removed one (`losing`), and the commit of the block that holds the
/// loss ends the run: LigninDB does not store the records of the tree
/// that the copy of RocksDB stores.
#[test]
fn a_divergence_at_a_step_stands_where_the_candidates_store_is_left_unsound() {
    use lignin_testkit::{
        diff::Case,
        workload::{Op, Write},
    };

    let keys: &[&[u8]] = &[b"k"];
    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        let (mut ops, tree) = written_where_a_plain_delete_removed(false, keys);
        let lost_at = ops.len();
        ops.push(Op::Commit);
        ops.push(Op::Write(Write::Insert {
            path: tree.clone(),
            key: b"n".to_vec(),
            element: grovedb::Element::new_item(vec![7]),
        }));
        let case = Case::of(43, grove_version, ops);
        let reference = Side::<Reference>::of("RocksDB");
        let run = ran_between(&case, &reference, &losing(&tree, keys, lost_at));
        let found = run.divergence.as_ref().expect("a divergence");
        assert_eq!(found.step, lost_at, "grove version {number}");
        assert!(
            found.parts.contains(&Part::Stored),
            "grove version {number}: {:?}",
            found.parts
        );
    }
}

/// A write that RocksDB takes and LigninDB refuses because LigninDB has
/// lost the tree it goes into is not passed over as a write below a
/// plain delete: the copy of RocksDB that is asked the write once keeps
/// the records that an element leads to, takes the write as RocksDB
/// did, and the step ends the run.
///
/// LigninDB loses a tree that was written after it was made again where
/// a plain delete removed one, or after it was written over a tree
/// below such a place (`losing`). The next operation deletes a key of
/// the tree: RocksDB takes it, LigninDB reads no element under the key
/// and refuses, and each block had the other's root hash before. Two
/// copies are made. From the second, the records that the delete left
/// are taken away and the lost ones are not. Without the fault both
/// engines take the delete.
#[test]
fn a_write_that_the_candidate_refuses_for_a_tree_it_lost_ends_the_run() {
    use lignin_testkit::{
        diff::Case,
        workload::{Op, Write},
    };

    let one: &[&[u8]] = &[b"k"];
    let two: &[&[u8]] = &[b"k", b"m"];
    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        for (over, keys) in [(false, one), (false, two), (true, one), (true, two)] {
            let what = format!("grove version {number}, over {over}, {} keys", keys.len());
            let (mut ops, tree) = written_where_a_plain_delete_removed(over, keys);
            let lost_at = ops.len();
            ops.push(Op::Write(Write::Delete {
                path: tree.clone(),
                key: b"k".to_vec(),
            }));
            let case = Case::of(47, grove_version, ops);

            let run = ran(&case);
            assert_eq!(run.divergence, None, "{what}");
            assert_eq!(run.ended_at, None, "{what}");
            assert!(run.failed_steps.is_empty(), "{what}");
            assert_eq!(run.tally.asked_again, 0, "{what}");

            let reference = Side::<Reference>::of("RocksDB");
            let run = ran_between(&case, &reference, &losing(&tree, keys, lost_at));
            let found = run.divergence.as_ref().expect(&what);
            assert_eq!(found.step, lost_at, "{what}");
            assert!(
                found.parts.contains(&Part::Error),
                "{what}: {:?}",
                found.parts
            );
            assert_eq!(run.ended_at, None, "{what}");
            assert_eq!(run.tally.asked_again, 1, "{what}");
            assert_eq!(run.tally.asked_again_otherwise, 1, "{what}");
            assert_eq!(run.tally.beside.verdicts_alike, 1, "{what}");
            assert_eq!(run.tally.broken, 0, "{what}");
        }
    }
}

/// What a test plants is given the block of its engine before every
/// operation of a case, once each and in the order of the case: before
/// a write, before a read, before a commit, and before an operation
/// that the run leaves out on both engines for the contract of a put.
#[test]
fn a_plant_is_given_the_block_before_every_operation_of_a_case() {
    use std::sync::{Arc, Mutex};

    use lignin_testkit::{
        diff::Case,
        workload::{BatchOp, Op, Read, Write},
    };

    let path = |segments: &[&[u8]]| -> Vec<Vec<u8>> {
        segments.iter().map(|segment| segment.to_vec()).collect()
    };
    let put = |at: &[&[u8]], key: &[u8], element: grovedb::Element| {
        Op::Batch(vec![BatchOp::InsertOrReplace {
            path: path(at),
            key: key.to_vec(),
            element,
        }])
    };
    let tree = grovedb::Element::empty_tree;
    let item = || grovedb::Element::new_item(vec![5; 4]);
    let ops = vec![
        Op::Write(Write::Insert {
            path: Vec::new(),
            key: b"p".to_vec(),
            element: tree(),
        }),
        put(&[b"p"], b"t", tree()),
        put(&[b"p", b"t"], b"k", item()),
        Op::Commit,
        // Left out: an insert known not to replace, at a key that holds
        // a tree.
        Op::Batch(vec![BatchOp::InsertOnly {
            path: path(&[b"p"]),
            key: b"t".to_vec(),
            element: item(),
        }]),
        Op::Read(Read::Get {
            path: path(&[b"p", b"t"]),
            key: b"k".to_vec(),
        }),
        Op::Commit,
    ];
    let every: Vec<usize> = (0..ops.len()).collect();
    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        let case = Case::of(53, grove_version, ops.clone()).keeping_the_put_contract(true);
        let of_the_reference = Arc::new(Mutex::new(Vec::new()));
        let of_the_candidate = Arc::new(Mutex::new(Vec::new()));
        let reference = {
            let steps = Arc::clone(&of_the_reference);
            Side::<Reference>::of("RocksDB")
                .planted_by(move |_, _, step| steps.lock().expect("a lock").push(step))
        };
        let candidate = {
            let steps = Arc::clone(&of_the_candidate);
            Side::<Candidate>::of("LigninDB")
                .planted_by(move |_, _, step| steps.lock().expect("a lock").push(step))
        };
        let run = ran_between(&case, &reference, &candidate);
        assert_eq!(run.divergence, None, "grove version {number}");
        assert_eq!(run.tally.left_out, 1, "grove version {number}");
        let seen = |steps: &Arc<Mutex<Vec<usize>>>| steps.lock().expect("a lock").clone();
        assert_eq!(seen(&of_the_reference), every, "grove version {number}");
        assert_eq!(seen(&of_the_candidate), every, "grove version {number}");
    }
}

/// A batch that RocksDB alone takes, below a record that a plain delete
/// left and at that record. A tree `old` that holds an item lies in a
/// tree that a plain delete removes; the tree is made again with
/// nothing in it; and one batch deletes the item below `old` and then
/// `old` itself. RocksDB finds the kept record of `old`, opens the
/// subtree under it and takes the batch; LigninDB has no such subtree
/// and refuses. The two copies are asked once, the second as RocksDB
/// was before the batch and without what the delete left, and the case
/// ends for its family, on every grove version.
#[test]
fn a_batch_below_a_kept_record_and_at_it_that_the_candidate_refuses_ends_the_case() {
    use lignin_testkit::{
        diff::{Case, Family},
        workload::{BatchOp, Op, Write},
    };

    let path = |segments: &[&[u8]]| -> Vec<Vec<u8>> {
        segments.iter().map(|segment| segment.to_vec()).collect()
    };
    let put = |at: &[&[u8]], key: &[u8], element: grovedb::Element| BatchOp::InsertOrReplace {
        path: path(at),
        key: key.to_vec(),
        element,
    };
    let delete = |at: &[&[u8]], key: &[u8]| BatchOp::Delete {
        path: path(at),
        key: key.to_vec(),
    };
    let insert = |at: &[&[u8]], key: &[u8]| {
        Op::Write(Write::Insert {
            path: path(at),
            key: key.to_vec(),
            element: grovedb::Element::empty_tree(),
        })
    };
    let ops = vec![
        insert(&[], b"p"),
        Op::Batch(vec![
            put(&[b"p"], b"t", grovedb::Element::empty_tree()),
            put(&[b"p", b"t"], b"old", grovedb::Element::empty_tree()),
            put(
                &[b"p", b"t", b"old"],
                b"x",
                grovedb::Element::new_item(vec![1]),
            ),
        ]),
        Op::Commit,
        Op::Batch(vec![delete(&[b"p"], b"t")]),
        Op::Commit,
        insert(&[b"p"], b"t"),
        Op::Commit,
        Op::Batch(vec![
            delete(&[b"p", b"t", b"old"], b"x"),
            delete(&[b"p", b"t"], b"old"),
        ]),
    ];
    let last = ops.len() - 1;
    for (number, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let number = number + 1;
        let case = Case::of(59, grove_version, ops.clone());
        let run = ran(&case);
        if let Some(divergence) = &run.divergence {
            let report = divergence.report(&case, "RocksDB", "LigninDB");
            panic!("grove version {number}:\n{}", report.join("\n"));
        }
        assert_eq!(
            run.ended_at,
            Some(Family::TakenBelowPlainDelete),
            "grove version {number}"
        );
        let ended = run.ended_with.as_ref().expect("the answers it ended with");
        assert_eq!(ended.step, last, "grove version {number}");
        assert_eq!(run.tally.asked_again, 1, "grove version {number}");
        assert_eq!(run.tally.asked_again_otherwise, 0, "grove version {number}");
        assert_eq!(run.tally.broken, 0, "grove version {number}");
        assert_eq!(
            run.tally.made_again,
            2 * last as u64,
            "grove version {number}"
        );
    }
}

/// The rule by which the copy of the reference loses what leaves with
/// an element (`lignin_testkit::diff::leaves`) is what a candidate is
/// held to at every place, so a line of it that is wrong could hide the
/// same fault of an engine. Each line is planted wrong here, one at a
/// time, in a case that comes to it. With the rule as it is the case
/// runs to its end on RocksDB and LigninDB. With the line wrong the run
/// stops. Where what is stored is not compared, it stops at the last
/// operation of the case: at a read that the wrong copy answers
/// otherwise than LigninDB does, or, for the line of a move, at a batch
/// of moves that the wrong copy cannot tell from a tree written over a
/// tree and into, where the case ends by that name. Where what is
/// stored is compared, it stops no later, and sooner where the wrong
/// copy stores otherwise than LigninDB does before the read. The rows
/// of the secondaries of an indexed tree are in no answer here: the
/// wrong copy stores them where LigninDB stores none, and only the
/// stored records stop the run, at the batch that puts an item over the
/// indexed tree, on a grove version on which GroveDB does not remove
/// them itself.
#[test]
fn a_line_of_the_rule_that_is_wrong_stops_the_run() {
    use grovedb::Element;
    use grovedb_path::SubtreePath;
    use grovedb_storage::prefix::build_prefix;
    use lignin_testkit::{
        diff::{leaves::Fault as Wrong, Case, Family},
        workload::{AppendEntry, BatchOp, IndexedTree, Op, Query, QueryItem, Read, Write},
    };

    let at = |segments: &[&[u8]]| -> Vec<Vec<u8>> {
        segments.iter().map(|segment| segment.to_vec()).collect()
    };
    let insert = |path: &[&[u8]], key: &[u8], element: Element| {
        Op::Write(Write::Insert {
            path: at(path),
            key: key.to_vec(),
            element,
        })
    };
    let put = |path: &[&[u8]], key: &[u8], element: Element| BatchOp::InsertOrReplace {
        path: at(path),
        key: key.to_vec(),
        element,
    };
    let plain_delete = |key: &[u8]| {
        Op::Batch(vec![BatchOp::Delete {
            path: Vec::new(),
            key: key.to_vec(),
        }])
    };
    let item = |byte: u8| Element::new_item(vec![byte; 4]);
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
    let every_row = |tree: &[u8]| {
        Op::Read(Read::Query(Query {
            path: at(&[tree]),
            items: vec![QueryItem::RangeFull],
            subquery_path: None,
            subquery_all: false,
            limit: None,
            left_to_right: true,
            raw: true,
        }))
    };
    let past_the_last_key = |tree: &[u8]| {
        Op::Read(Read::Query(Query {
            path: at(&[tree]),
            items: vec![QueryItem::RangeTo(vec![9])],
            subquery_path: None,
            subquery_all: false,
            limit: None,
            left_to_right: false,
            raw: true,
        }))
    };
    let append = |tree: &[u8]| {
        Op::Write(Write::Append {
            path: at(&[tree]),
            entry: AppendEntry::Mmr(vec![9; 40]),
        })
    };
    // A tree that a batch's plain delete removes while it holds an
    // item: RocksDB keeps the item, and the case keeps a copy of
    // RocksDB from that delete on.
    let a_place = || {
        vec![
            insert(&[], b"p", Element::empty_tree()),
            insert(&[b"p"], b"x", item(1)),
            Op::Commit,
            plain_delete(b"p"),
            Op::Commit,
        ]
    };
    // A tree `t` with two items, made anew by a batch that writes
    // into it.
    let made_anew = |read: Op| {
        let mut ops = a_place();
        ops.extend([
            insert(&[], b"t", Element::empty_tree()),
            insert(&[b"t"], b"a", item(2)),
            insert(&[b"t"], b"b", item(3)),
            Op::Commit,
            Op::Batch(vec![
                put(&[], b"t", Element::empty_tree()),
                put(&[b"t"], b"d", item(4)),
            ]),
            read,
        ]);
        ops
    };
    // A tree that keeps flat records, with a record, and `over` put
    // over it by a batch.
    let written_over = |over: Element| {
        let mut ops = a_place();
        ops.extend([
            insert(&[], b"log", Element::empty_mmr_tree()),
            append(b"log"),
            Op::Commit,
            Op::Batch(vec![put(&[], b"log", over)]),
            every_row(b"log"),
        ]);
        ops
    };
    // Two keys at the root whose trees come after the root tree on the
    // line of the column, the second after the first: nothing but the
    // records of the second follows those of the first.
    let prefix = |segments: &[&[u8]]| {
        let path = at(segments);
        build_prefix(SubtreePath::from(path.as_slice())).unwrap()
    };
    let named: Vec<Vec<u8>> = (0u8..32).map(|number| vec![b'k', number]).collect();
    let in_order = named.iter().find_map(|first| {
        let first_prefix = prefix(&[first.as_slice()]);
        let after = |second: &&Vec<u8>| {
            prefix(&[]) < first_prefix && first_prefix < prefix(&[second.as_slice()])
        };
        named.iter().find(after).map(|second| (first, second))
    });
    let (beside, dropped) = in_order.expect("two keys in that order");
    let (beside, dropped): (&[u8], &[u8]) = (beside, dropped);
    // The tree `beside` with three items and the tree `dropped`, which
    // keeps flat records and holds one, dropped flat.
    let dropped_flat = |then: Vec<Op>| {
        let mut ops = vec![insert(&[], beside, Element::empty_tree())];
        ops.extend((1..=3u8).map(|key| insert(&[beside], &[key], item(key))));
        ops.extend([
            insert(&[], dropped, Element::empty_mmr_tree()),
            append(dropped),
            Op::Commit,
            Op::Write(Write::DropFlat {
                path: Vec::new(),
                key: dropped.to_vec(),
            }),
        ]);
        ops.extend(then);
        ops
    };
    let moves = {
        let step = |key: &[u8], new_key: &[u8]| BatchOp::Move {
            path: Vec::new(),
            key: key.to_vec(),
            new_key: new_key.to_vec(),
        };
        let mut ops = a_place();
        ops.extend([
            insert(&[], b"log", Element::empty_mmr_tree()),
            append(b"log"),
            insert(&[], b"t", Element::empty_tree()),
            insert(&[b"t"], b"a", item(2)),
            Op::Commit,
            Op::Batch(vec![step(b"t", b"u"), step(b"log", b"t")]),
        ]);
        ops
    };
    let mut gone = a_place();
    gone.extend([
        insert(&[], b"p", Element::empty_tree()),
        has_raw(&[b"p"], b"x"),
    ]);
    // An indexed tree with an entry, and an item put over it.
    let mut rows = a_place();
    rows.extend([
        insert(&[], b"i", Element::empty_provable_count_indexed_tree()),
        Op::Write(Write::IndexedInsert {
            path: at(&[b"i"]),
            key: b"entry".to_vec(),
            element: Element::empty_count_tree(),
            tree: IndexedTree::Count,
        }),
        Op::Commit,
        Op::Batch(vec![put(&[], b"i", item(9))]),
    ]);
    let cases: Vec<(Wrong, Vec<Op>)> = vec![
        (Wrong::KeepsUnderAGoneNode, gone),
        (Wrong::KeepsTheRows, rows),
        (
            Wrong::KeepsWhatNoLinkNames,
            made_anew(has_raw(&[b"t"], b"a")),
        ),
        (Wrong::TakesWhatALinkNames, made_anew(get(&[b"t"], b"d"))),
        (
            Wrong::KeepsUnderAnotherType,
            written_over(Element::empty_dense_tree(4)),
        ),
        (
            Wrong::TakesUnderItsOwnType,
            written_over(Element::empty_mmr_tree()),
        ),
        (
            Wrong::PutsNoMark,
            dropped_flat(vec![past_the_last_key(beside)]),
        ),
        (
            Wrong::KeepsTheMarkBesideARecord,
            dropped_flat(vec![
                insert(&[], dropped, Element::empty_tree()),
                insert(&[dropped], &[1], item(1)),
                past_the_last_key(dropped),
            ]),
        ),
        (
            Wrong::KeepsTheMarkAfterTheDrain,
            dropped_flat(vec![
                Op::Commit,
                Op::FlushPendingDrops,
                past_the_last_key(beside),
            ]),
        ),
        (Wrong::TakesWhatAMoveBrought, moves),
    ];
    // What does not hold, with the line it is of.
    let mut unlike: Vec<String> = Vec::new();
    for (wrong, ops) in cases {
        let what = format!("{wrong:?}");
        let grove_version = match wrong {
            Wrong::KeepsTheRows => &GROVE_VERSIONS[2],
            _ => GROVE_VERSIONS.last().expect("a grove version"),
        };
        let last = ops.len() - 1;
        let case = Case::of(61, grove_version, ops);

        // The rule as it is.
        let run = ran(&case);
        if let Some(divergence) = &run.divergence {
            let report = divergence.report(&case, "the copy", "LigninDB");
            unlike.push(format!("{what}, the rule as it is:\n{}", report.join("\n")));
            continue;
        }
        let to_its_end = run.tally.steps as usize == case.ops.len();
        if !(to_its_end && run.ended_at.is_none() && run.cut_short.is_none()) {
            unlike.push(format!(
                "{what}, the rule as it is: {} steps, ended at {:?}, cut short {:?}",
                run.tally.steps, run.ended_at, run.cut_short
            ));
        }
        if run.copied_at.is_none() {
            unlike.push(format!("{what}: the case kept no copy"));
        }

        // The line wrong: by the answers alone, and with what is stored
        // compared after every write.
        let reference = Side::<Reference>::of("RocksDB").copied_with(wrong);
        let candidate = Side::<Candidate>::of("LigninDB");
        let stopped_at = |run: &lignin_testkit::diff::Run| match wrong {
            Wrong::TakesWhatAMoveBrought => {
                let by_name = run.ended_at == Some(Family::WrittenOverAndInto);
                let ended = run.ended_with.as_ref().filter(|_| by_name);
                ended.map(|ended| ended.step)
            }
            _ => run.divergence.as_ref().map(|divergence| divergence.step),
        };
        let said = |run: &lignin_testkit::diff::Run| {
            format!(
                "stopped at {:?}, diverged {:?}, ended at {:?}, cut short {:?}",
                stopped_at(run),
                run.divergence.as_ref().map(|divergence| &divergence.parts),
                run.ended_at,
                run.cut_short
            )
        };
        let unseen = lignin_testkit::diff::Stored::Never;
        let answered = ran_with(&case, &reference, &candidate, unseen);
        let in_an_answer = !matches!(wrong, Wrong::KeepsTheRows);
        let by_its_answer = match in_an_answer {
            true => stopped_at(&answered) == Some(last),
            false => stopped_at(&answered).is_none(),
        };
        if !by_its_answer {
            unlike.push(format!(
                "{what}, by the answers alone (the last operation is {last}): {}",
                said(&answered)
            ));
        }
        let run = ran_between(&case, &reference, &candidate);
        if !stopped_at(&run).is_some_and(|step| step <= last) {
            unlike.push(format!(
                "{what}, with what is stored (the last operation is {last}): {}",
                said(&run)
            ));
        }
        if let Some(divergence) = &run.divergence {
            let report = divergence.report(&case, "the wrong copy", "LigninDB");
            println!("{what}:\n{}", report.join("\n"));
        }
    }
    assert_eq!(unlike, Vec::<String>::new(), "{}", unlike.join("\n"));
}

/// LigninDB, made to lose a tree that stands at a place where RocksDB
/// kept records, is found whatever operation comes next: a read of the
/// key it lost, of another key, of whether the key or the tree is
/// there, a write beside the tree, into it, over the key or under it, a
/// batch, or a commit. A read is found at its own step by its answer
/// alone, in a run that does not compare what is stored. In a run that
/// does, a loss that is committed before the operation is found sooner,
/// at that commit.
///
/// The tree is one made again where a batch's plain delete removed a
/// tree, or one written over a tree below such a place. It holds one
/// item or two, on a grove version of each sort. LigninDB loses every
/// node record of the tree before the operation (the element above
/// still names its root), in the block or with the block that holds the
/// loss committed first, and the case ends with the operation or goes
/// on with a write and a commit. Without the loss each case runs to its
/// end.
///
/// What the copy of RocksDB answers and stores is what LigninDB is held
/// to at such a place, so nothing that LigninDB lost there is passed
/// over: every case with the loss is reported.
#[test]
fn a_candidate_that_lost_a_tree_is_found_at_every_operation() {
    use grovedb::engine::Engine;
    use grovedb_merk::store::{NodeChangeSet, NodeStore};
    use grovedb_path::SubtreePath;
    use lignin_testkit::{
        diff::Case,
        workload::{BatchOp, Op, Read, Write},
    };

    let path = |segments: &[&[u8]]| -> Vec<Vec<u8>> {
        segments.iter().map(|segment| segment.to_vec()).collect()
    };
    let item = |byte: u8| grovedb::Element::new_item(vec![byte]);
    let tree = grovedb::Element::empty_tree;
    let insert = |at: &[Vec<u8>], key: &[u8], element: grovedb::Element| {
        Op::Write(Write::Insert {
            path: at.to_vec(),
            key: key.to_vec(),
            element,
        })
    };
    let put = |at: &[Vec<u8>], key: &[u8], element: grovedb::Element| BatchOp::InsertOrReplace {
        path: at.to_vec(),
        key: key.to_vec(),
        element,
    };
    let removed = || {
        vec![
            Op::Commit,
            Op::Batch(vec![BatchOp::Delete {
                path: path(&[b"p"]),
                key: b"t".to_vec(),
            }]),
            Op::Commit,
        ]
    };
    let (p, pt, ptu) = (
        path(&[b"p"]),
        path(&[b"p", b"t"]),
        path(&[b"p", b"t", b"u"]),
    );
    // A tree made again where a plain delete removed one.
    let made_again = |keys: &[&[u8]]| {
        let mut ops = vec![
            insert(&[], b"p", tree()),
            Op::Batch(vec![
                put(&p, b"t", tree()),
                put(&pt, b"a", item(1)),
                put(&pt, b"b", item(2)),
            ]),
        ];
        ops.extend(removed());
        ops.push(insert(&p, b"t", tree()));
        ops.extend(keys.iter().map(|key| insert(&pt, key, item(5))));
        ops
    };
    // A tree written over a tree below such a place.
    let over_a_tree = |keys: &[&[u8]]| {
        let mut ops = vec![
            insert(&[], b"p", tree()),
            Op::Batch(vec![put(&p, b"t", tree()), put(&pt, b"a", item(1))]),
        ];
        ops.extend(removed());
        ops.extend([
            insert(&p, b"t", tree()),
            insert(&pt, b"u", tree()),
            insert(&ptu, b"x", item(3)),
            Op::Commit,
            Op::Batch(vec![put(&pt, b"u", tree())]),
            Op::Commit,
        ]);
        ops.extend(keys.iter().map(|key| insert(&ptu, key, item(5))));
        ops
    };
    let under = |at: &[Vec<u8>], key: &[u8]| {
        let mut below = at.to_vec();
        below.push(key.to_vec());
        below
    };
    // What comes after the loss, each with whether it is a read.
    let next = |at: &[Vec<u8>], lost: &[u8], other: &[u8]| -> Vec<(&'static str, bool, Op)> {
        let get = |key: &[u8]| {
            Op::Read(Read::Get {
                path: at.to_vec(),
                key: key.to_vec(),
            })
        };
        let has = Op::Read(Read::HasRaw {
            path: at.to_vec(),
            key: lost.to_vec(),
        });
        let delete = Op::Write(Write::Delete {
            path: at.to_vec(),
            key: lost.to_vec(),
        });
        let empty = Op::Read(Read::IsEmptyTree { path: at.to_vec() });
        vec![
            ("get the key", true, get(lost)),
            ("get another key", true, get(other)),
            ("has the key", true, has),
            ("is the tree empty", true, empty),
            ("a write elsewhere", false, insert(&[], b"z", item(8))),
            ("an insert beside", false, insert(at, b"n", item(7))),
            ("an insert over the key", false, insert(at, lost, item(9))),
            ("a delete of the key", false, delete),
            (
                "a batch beside",
                false,
                Op::Batch(vec![put(at, b"n", item(7))]),
            ),
            (
                "an insert under the key",
                false,
                insert(&under(at, lost), b"x", item(7)),
            ),
            (
                "a batch under the key",
                false,
                Op::Batch(vec![put(&under(at, lost), b"x", item(7))]),
            ),
            (
                "an insert under no key",
                false,
                insert(&under(at, b"q"), b"x", item(7)),
            ),
            (
                "a batch under no key",
                false,
                Op::Batch(vec![put(&under(at, b"q"), b"x", item(7))]),
            ),
            ("a commit", false, Op::Commit),
        ]
    };
    // What does not hold, with the case it is of.
    let mut unlike: Vec<String> = Vec::new();
    let (mut controls, mut lost, mut reads) = (0, 0, 0);
    for number in [3_usize, 5] {
        let grove_version = &GROVE_VERSIONS[number - 1];
        for (form, at) in [("made again", &pt), ("over a tree", &ptu)] {
            for keys in [vec![&b"k"[..]], vec![&b"k"[..], &b"m"[..]]] {
                let base = match form {
                    "made again" => made_again(&keys),
                    _ => over_a_tree(&keys),
                };
                for (name, is_a_read, op) in next(at, b"k", b"m") {
                    // The loss is not planted; planted in the block
                    // with something after the operation; with nothing
                    // after it; and committed before the operation.
                    for (planted, tail, committed) in [
                        (false, true, false),
                        (true, true, false),
                        (true, false, false),
                        (true, true, true),
                    ] {
                        let mut ops = base.clone();
                        ops.push(Op::Commit);
                        let plant_at = ops.len();
                        if committed {
                            ops.push(Op::Commit);
                        }
                        let at_step = ops.len();
                        ops.push(op.clone());
                        if tail {
                            ops.push(insert(&[], b"zz", item(8)));
                            ops.push(Op::Commit);
                        }
                        let what = format!(
                            "{name} after a tree {form} with {} keys, on {number}, planted \
                             {planted}, something after {tail}, committed first {committed}",
                            keys.len()
                        );
                        let case = Case::of(31, grove_version, ops);
                        let (tree_at, gone) = (at.clone(), keys.clone());
                        let candidate =
                            Side::<Candidate>::of("LigninDB").planted_by(move |db, block, step| {
                                if !(planted && step == plant_at) {
                                    return;
                                }
                                let segments: Vec<&[u8]> =
                                    tree_at.iter().map(Vec::as_slice).collect();
                                let handle = db
                                    .engine()
                                    .immediate_subtree(
                                        SubtreePath::from(segments.as_slice()),
                                        block,
                                    )
                                    .unwrap();
                                let mut changes = NodeStore::change_set(&handle);
                                for key in &gone {
                                    changes.delete_node(key, None);
                                }
                                changes.state_root(None);
                                NodeStore::commit(&handle, changes)
                                    .unwrap()
                                    .expect("the records are taken away");
                            });
                        let reference = Side::<Reference>::of("RocksDB");
                        let run = ran_between(&case, &reference, &candidate);
                        let found = run.divergence.as_ref().map(|divergence| divergence.step);
                        match planted {
                            false => {
                                controls += 1;
                                let to_its_end = run.tally.steps as usize == case.ops.len();
                                if found.is_some() || run.ended_at.is_some() || !to_its_end {
                                    unlike.push(format!(
                                        "{what}: found at {found:?}, ended at {:?}, cut short {:?}",
                                        run.ended_at, run.cut_short
                                    ));
                                }
                            }
                            true => {
                                lost += 1;
                                // What is stored shows a loss at the
                                // commit of its block.
                                let expected = match (committed, is_a_read) {
                                    (true, _) => found == Some(plant_at),
                                    (false, true) => found == Some(at_step),
                                    (false, false) => found.is_some(),
                                };
                                if !expected {
                                    unlike.push(format!(
                                        "{what}: the operation is step {at_step}, found at \
                                         {found:?}, ended at {:?}, cut short {:?}",
                                        run.ended_at, run.cut_short
                                    ));
                                }
                                if !is_a_read {
                                    continue;
                                }
                                // The answer of the read alone.
                                reads += 1;
                                let unseen = lignin_testkit::diff::Stored::Never;
                                let run = ran_with(&case, &reference, &candidate, unseen);
                                let found = run.divergence.as_ref().map(|found| found.step);
                                if found != Some(at_step) {
                                    unlike.push(format!(
                                        "{what}, by the answers alone: the operation is step \
                                         {at_step}, found at {found:?}, ended at {:?}, cut \
                                         short {:?}",
                                        run.ended_at, run.cut_short
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    assert_eq!((controls, lost, reads), (112, 336, 96));
    assert_eq!(unlike, Vec::<String>::new(), "{}", unlike.join("\n"));
}
