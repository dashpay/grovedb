//! The differential fuzzer with LigninDB written through the writer over
//! a page store on a file (`lignin_testkit::diff::engines::over_a_store`),
//! whose database a case closes and opens again behind its commits:
//!
//! - **A case that opens its store between its blocks goes to its end**
//!   on every grove version: behind each open the root hash of what is
//!   committed and every stored record are those of RocksDB, which is
//!   not closed.
//! - **A commit that the writer refuses by a name of its list ends the
//!   case and is counted under that name**, and is no divergence.
//! - **The cases of the fuzzer that are kept by their seeds** are
//!   compared to their end, or to the named difference that they end
//!   at.

// The fuzzer compares two engines through the `Engine` seam, which the
// engine the golden corpus is pinned to does not have (`build.rs`).
#![cfg(grovedb_engine_seam)]

use grovedb::Element;
use grovedb_version::version::{GroveVersion, GROVE_VERSIONS};
use lignin_testkit::{
    diff::{
        case::{drawn_behind, Behind, Rates},
        engines::{over_a_store_handing_over, REFUSED_ON_A_FILE},
        run, Case, Family, Reference, Run, Scene, Shape, Side, Stored,
    },
    golden::run::STACK_BYTES,
    workload::{BatchOp, Op, Write},
};
use lignindb::writer::Unlogged;

fn at(path: &[&[u8]]) -> Vec<Vec<u8>> {
    path.iter().map(|segment| segment.to_vec()).collect()
}

fn insert(path: &[&[u8]], key: &[u8], element: Element) -> Op {
    Op::Write(Write::Insert {
        path: at(path),
        key: key.to_vec(),
        element,
    })
}

fn item(byte: u8) -> Element {
    Element::new_item(vec![byte; 40])
}

/// Runs `case` on RocksDB and on the writer over a store on a file,
/// which hands over where the case says so and nowhere else, with what
/// the two store compared after every write.
fn ran(case: &Case) -> Run {
    let scratch = tempfile::tempdir().expect("a directory");
    let candidate = over_a_store_handing_over(None, true);
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(STACK_BYTES)
            .spawn_scoped(scope, || {
                run(
                    case,
                    &Side::<Reference>::of("RocksDB"),
                    &candidate,
                    scratch.path(),
                    Stored::Every(1),
                    &|| false,
                )
            })
            .expect("a thread")
            .join()
            .expect("the run ends")
    })
    .expect("the case runs")
}

/// Four blocks, and what the case does behind the commit of each: an
/// open with the block's commit in the log, a hand-over and an open, a
/// hand-over alone, and an open behind the last operation.
fn four_blocks(version: &'static GroveVersion) -> Case {
    let ops = vec![
        insert(&[], b"tree", Element::empty_tree()),
        insert(&[b"tree"], b"inner", Element::empty_tree()),
        insert(&[b"tree"], b"a", item(1)),
        insert(&[b"tree", b"inner"], b"b", item(2)),
        Op::Commit,
        insert(&[b"tree"], b"c", item(3)),
        Op::Write(Write::Delete {
            path: at(&[b"tree"]),
            key: b"a".to_vec(),
        }),
        Op::Commit,
        insert(&[b"tree", b"inner"], b"d", item(4)),
        Op::Commit,
        insert(&[b"tree"], b"e", item(5)),
        Op::Commit,
    ];
    let mut behind = vec![Behind::Nothing; ops.len()];
    behind[4] = Behind::Opened;
    behind[7] = Behind::HandedOverAndOpened;
    behind[9] = Behind::HandOver;
    behind[11] = Behind::Opened;
    Case::of(7, version, ops).doing(behind)
}

#[test]
fn a_case_that_opens_its_store_between_its_blocks_goes_to_its_end() {
    for version in GROVE_VERSIONS.iter() {
        let number = version.protocol_version;
        let case = four_blocks(version);
        let run = ran(&case);
        assert_eq!(run.divergence, None, "grove version {number}");
        assert_eq!(run.cut_short, None, "grove version {number}");
        assert_eq!(run.last_ran, Some(case.ops.len() - 1));
        let done = run.tally.behind;
        assert_eq!(done.opens, 3, "grove version {number}");
        // The open behind the hand-over found no commit in the log.
        assert_eq!(done.opens_with_commits, 2, "grove version {number}");
        assert!(done.commits_made >= 2, "grove version {number}: {done:?}");
        assert_eq!(done.opens_passed_over, 0);
        assert_eq!((done.hand_overs, done.hand_overs_of_nothing), (2, 0));
        assert_eq!(done.hand_overs_inside, [0; 6]);
        // The writer tried the open behind each of the four commits,
        // over the databases that held them. A debug build of the
        // engine tries at other places too.
        match cfg!(debug_assertions) {
            true => assert!(done.dry_runs >= 4, "grove version {number}: {done:?}"),
            false => assert_eq!(done.dry_runs, 4, "grove version {number}: {done:?}"),
        }
        assert_eq!(done.unlogged, [0; 6], "grove version {number}");
        assert_eq!(done.refused, [0; REFUSED_ON_A_FILE.len()]);
        // What is stored was compared behind each of the twelve
        // operations and once more behind each open.
        assert_eq!(run.tally.walks, 12 + 3, "grove version {number}");
    }
}

/// A batch that moves a tree with what it holds, which RocksDB takes
/// and the writer over a store on a file refuses by name.
#[test]
fn a_commit_refused_by_a_name_of_the_list_ends_the_case_and_is_counted() {
    let trees: &[&[u8]] = &[b"moves", b"trees"];
    let ops = vec![
        insert(&[], b"moves", Element::empty_tree()),
        insert(&[b"moves"], b"trees", Element::empty_tree()),
        insert(trees, b"a:sum", Element::empty_sum_tree()),
        insert(
            &[b"moves", b"trees", b"a:sum"],
            b"r0",
            Element::new_sum_item(-139_472),
        ),
        Op::Commit,
        Op::Batch(vec![BatchOp::Move {
            path: at(trees),
            key: b"a:sum".to_vec(),
            new_key: b"b:sum-longer".to_vec(),
        }]),
        insert(&[b"moves"], b"behind", item(9)),
        Op::Commit,
    ];
    let mut behind = vec![Behind::Nothing; ops.len()];
    behind[4] = Behind::Opened;
    let latest = &GROVE_VERSIONS[GROVE_VERSIONS.len() - 1];
    let case = Case::of(7, latest, ops).doing(behind);
    let run = ran(&case);
    assert_eq!(run.divergence, None);
    // The case ended at the batch, behind which nothing was run.
    assert_eq!(run.last_ran, Some(5));
    let rows = REFUSED_ON_A_FILE
        .iter()
        .position(|reason| *reason == Unlogged::Rows);
    let mut refused = [0; REFUSED_ON_A_FILE.len()];
    refused[rows.expect("the list has the reason")] = 1;
    let done = run.tally.behind;
    assert_eq!(done.refused, refused);
    assert!(run.tally.ended_at_a_refusal());
    assert_eq!(done.opens, 1);
    // The writer counted the refusal under the same reason.
    let counted = Unlogged::ALL
        .iter()
        .position(|reason| *reason == Unlogged::Rows);
    assert_eq!(done.unlogged[counted.expect("a reason")], 1, "{done:?}");
}

/// The scene of an indexed tree, every block of which is followed by an
/// open: the first entry, a delete, the tree put again with an axis
/// fewer and with more, and a flat drop with its reclaim come each to a
/// database that was opened behind the call before.
#[test]
fn every_call_on_an_indexed_tree_comes_behind_an_open() {
    for version in GROVE_VERSIONS.iter() {
        let number = version.protocol_version;
        for seed in 0..4 {
            let ops = Scene::IndexedBehindOpens.stream_on(seed, version);
            let rates = Rates {
                opens: 1_000_000,
                hand_overs: 0,
                inside: 0,
            };
            let behind = drawn_behind(&ops, seed, rates);
            let commits = ops.iter().filter(|op| matches!(op, Op::Commit)).count();
            let case = Case::of(seed, version, ops).doing(behind);
            let run = ran(&case);
            if let Some(divergence) = &run.divergence {
                let report = divergence.report(&case, "RocksDB", "the writer over a store");
                panic!("seed {seed} on {number}:\n{}", report.join("\n"));
            }
            assert_eq!(run.cut_short, None, "seed {seed} on {number}");
            assert_eq!(run.last_ran, Some(case.ops.len() - 1));
            let done = run.tally.behind;
            assert_eq!(done.opens as usize, commits, "seed {seed} on {number}");
            assert_eq!(done.refused, [0; REFUSED_ON_A_FILE.len()]);
            assert_eq!(done.unlogged, [0; 6], "seed {seed} on {number}");
            assert_eq!(run.failed_steps, [0usize; 0], "seed {seed} on {number}");
        }
    }
}

/// Cases of the fuzzer that are kept, by their seeds, each with the
/// step and the named open difference that it ends at. Each is of the
/// shape of the run that made it: the shape that seldom comes to a
/// refusal by name, with the scenes of `Shape::default()` (that run had
/// not the scene of an indexed tree), an open drawn behind one commit
/// in eight and a hand-over behind one in eight of the others.
const KEPT: [(u64, usize, Family); 1] = [(0x0e6e_d656_9ce9_e13c, 193, Family::RootKeyLeftBehind)];

#[test]
fn the_kept_cases_of_the_fuzzer_are_compared_to_their_end() {
    let rates = Rates {
        opens: 8,
        hand_overs: 8,
        inside: 0,
    };
    let shape = Shape {
        behind: rates,
        ..Shape::default().seldom_refused()
    };
    for (seed, step, family) in KEPT {
        let case = Case::generate(seed, &shape);
        let run = ran(&case);
        if let Some(divergence) = &run.divergence {
            let report = divergence.report(&case, "RocksDB", "the writer over a store");
            panic!("seed {seed:#x}:\n{}", report.join("\n"));
        }
        assert_eq!(run.cut_short, None, "seed {seed:#x}");
        // The case is compared up to the answer of the named open
        // difference that it ends at, behind opens and hand-overs.
        assert_eq!(run.ended_at, Some(family), "seed {seed:#x}");
        let ended = run.ended_with.as_ref().map(|ended| ended.step);
        assert_eq!(ended, Some(step), "seed {seed:#x}");
        assert_eq!(run.tally.behind.refused, [0; REFUSED_ON_A_FILE.len()]);
        assert!(run.tally.behind.opens > 0, "seed {seed:#x}");
    }
}
