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
        case::{drawn_behind, Behind, Beside, Rates},
        engines::{over_a_store_handing_over, REFUSED_ON_A_FILE},
        run, Case, Family, Reference, Run, Scene, Shape, Side, Stored,
    },
    golden::run::STACK_BYTES,
    workload::{BatchOp, Op, StreamEngine, TransactionOp, Write},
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
    ran_with(case, Stored::Every(1))
}

/// The same run, with what the two store compared as `stored` says.
fn ran_with(case: &Case, stored: Stored) -> Run {
    ran_on(case, &over_a_store_handing_over(None, true), stored)
}

/// The run of `case` on RocksDB and on `candidate`.
fn ran_on<B: StreamEngine>(case: &Case, candidate: &Side<B>, stored: Stored) -> Run
where
    Side<B>: Sync,
{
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
                    stored,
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

/// Readers beside the candidate's block. The open behind the first
/// commit is quiet and a transaction is begun behind it before the
/// block's; the readers look behind both writes of that block, and
/// behind the write of the block that the second open begins. Each is
/// answered what is committed, and the walk that the quiet open left
/// out is the one at the commit of its block.
#[test]
fn readers_beside_an_open_block_are_answered_what_is_committed() {
    for version in GROVE_VERSIONS.iter() {
        let number = version.protocol_version;
        let case = four_blocks(version);
        let mut beside = vec![Beside::default(); case.ops.len()];
        beside[4] = Beside {
            quiet: true,
            older: true,
            ..Beside::default()
        };
        for at in [5, 6, 8] {
            beside[at].looks = true;
        }
        let case = case.read_beside(beside);
        let run = ran(&case);
        if let Some(divergence) = &run.divergence {
            let report = divergence.report(&case, "RocksDB", "the writer over a store");
            panic!("grove version {number}:\n{}", report.join("\n"));
        }
        assert_eq!(run.cut_short, None, "grove version {number}");
        assert_eq!(run.last_ran, Some(case.ops.len() - 1));
        let readers = run.tally.behind.readers;
        assert_eq!((readers.quiet_opens, readers.older), (1, 1));
        // The transaction that was begun before the block's read at the
        // two looks of its block, and was let go at the block's commit.
        assert_eq!((readers.looks, readers.through_older), (3, 2));
        assert_eq!(readers.behind_a_rollback, 0);
        assert_eq!(run.tally.behind.opens, 3, "grove version {number}");
        // Behind each of the twelve operations, and behind two of the
        // three opens.
        assert_eq!(run.tally.walks, 12 + 2, "grove version {number}");
    }
}

/// The readers look behind the rollback of a block that had written,
/// and behind the write that follows it in the block. A run that
/// compares what is stored makes the walk that the case says behind a
/// write, at whatever rate it walks otherwise.
#[test]
fn readers_look_behind_the_rollback_of_a_block_that_had_written() {
    for version in GROVE_VERSIONS.iter() {
        let number = version.protocol_version;
        let ops = vec![
            insert(&[], b"tree", Element::empty_tree()),
            insert(&[b"tree"], b"a", item(1)),
            Op::Commit,
            insert(&[b"tree"], b"b", item(2)),
            Op::Transaction(TransactionOp::Rollback),
            insert(&[b"tree"], b"c", item(3)),
            Op::Commit,
        ];
        let mut behind = vec![Behind::Nothing; ops.len()];
        behind[2] = Behind::Opened;
        let mut beside = vec![Beside::default(); ops.len()];
        beside[2].quiet = true;
        for at in [3, 4, 5] {
            beside[at].looks = true;
        }
        let case = Case::of(7, version, ops).doing(behind).read_beside(beside);
        let run = ran(&case);
        if let Some(divergence) = &run.divergence {
            let report = divergence.report(&case, "RocksDB", "the writer over a store");
            panic!("grove version {number}:\n{}", report.join("\n"));
        }
        assert_eq!(run.cut_short, None, "grove version {number}");
        assert_eq!(run.last_ran, Some(case.ops.len() - 1));
        let readers = run.tally.behind.readers;
        assert_eq!((readers.quiet_opens, readers.older), (1, 0));
        assert_eq!((readers.looks, readers.behind_a_rollback), (3, 1));
        assert_eq!(readers.through_older, 0);
        // A run that compares what is stored at the end walks once,
        // and once more where the case says a walk behind a write.
        let walks = |said: bool, stored: Stored| {
            let mut beside = case.beside.clone();
            beside[3].walks = said;
            let case = case.clone().read_beside(beside);
            ran_with(&case, stored).tally.walks
        };
        let at_the_end = (
            walks(false, Stored::AtTheEnd),
            walks(true, Stored::AtTheEnd),
        );
        assert_eq!(at_the_end, (1, 2), "grove version {number}");
        // A run that compares nothing of what is stored walks for
        // neither.
        assert_eq!(walks(true, Stored::Never), 0, "grove version {number}");
    }
}

/// A look behind the last operation of a case is made.
#[test]
fn readers_look_behind_the_last_operation_of_a_case() {
    for version in GROVE_VERSIONS.iter() {
        let number = version.protocol_version;
        let ops = vec![
            insert(&[], b"tree", Element::empty_tree()),
            insert(&[b"tree"], b"a", item(1)),
            Op::Commit,
            insert(&[b"tree"], b"b", item(2)),
        ];
        let mut behind = vec![Behind::Nothing; ops.len()];
        behind[2] = Behind::Opened;
        let mut beside = vec![Beside::default(); ops.len()];
        beside[3].looks = true;
        let case = Case::of(7, version, ops).doing(behind).read_beside(beside);
        let run = ran(&case);
        if let Some(divergence) = &run.divergence {
            let report = divergence.report(&case, "RocksDB", "the writer over a store");
            panic!("grove version {number}:\n{}", report.join("\n"));
        }
        assert_eq!(run.last_ran, Some(case.ops.len() - 1));
        assert_eq!(run.tally.behind.readers.looks, 1, "grove version {number}");
    }
}

/// What a reader beside the block is answered otherwise than the
/// reference ends the run behind the write that the reader looked
/// behind, as a divergence of that reader. The candidate is RocksDB,
/// opened again behind the first commit, and that commit holds a
/// record under the tree which the reference does not hold. The open
/// is quiet and the run walks what is stored at the end alone, so the
/// reader is the first that lists the record.
#[test]
fn what_a_reader_is_answered_otherwise_ends_the_run_as_a_divergence_of_the_reader() {
    use grovedb::engine::Engine;
    use grovedb_path::SubtreePath;
    use grovedb_storage::StorageContext;
    use lignin_testkit::diff::Part;

    let ops = vec![
        insert(&[], b"tree", Element::empty_tree()),
        insert(&[b"tree"], b"a", item(1)),
        Op::Commit,
        insert(&[b"tree"], b"b", item(2)),
        Op::Commit,
    ];
    let mut behind = vec![Behind::Nothing; ops.len()];
    behind[2] = Behind::Opened;
    let mut beside = vec![Beside::default(); ops.len()];
    beside[2].quiet = true;
    beside[3].looks = true;
    let case = Case::of(7, GroveVersion::latest(), ops)
        .doing(behind)
        .read_beside(beside);
    let candidate = Side::<Reference>::of("RocksDB, opened again")
        .opened_again()
        .planted_by(|db, block, step| {
            if step != 2 {
                return;
            }
            let segments: Vec<&[u8]> = vec![b"tree".as_slice()];
            let handle = db
                .engine()
                .immediate_subtree(SubtreePath::from(segments.as_slice()), block)
                .unwrap();
            StorageContext::put(&handle, b"stray", b"record", None, None)
                .unwrap()
                .expect("a record");
        });
    let ran = ran_on(&case, &candidate, Stored::AtTheEnd);
    let found = ran.divergence.as_ref().expect("a divergence");
    assert_eq!(found.step, 3);
    assert_eq!(found.parts, vec![Part::Beside, Part::Stored]);
    assert_eq!((ran.tally.walks, ran.tally.behind.readers.looks), (0, 1));
}

/// A case that took the scene of a tree first touched behind an open
/// is given an item over the tree of that scene though the tree holds
/// an element and the case keeps the contract of a put; a case that
/// did not take the scene leaves the same batch out. Both engines are
/// RocksDB, which answers itself alike.
#[test]
fn a_case_of_the_scene_of_a_first_touch_is_given_the_item_over_its_tree() {
    use lignin_testkit::diff::{scenes::FIRST_TOUCHED, Placing};

    let root: &[u8] = b"flat-records-with-keyed-children";
    let ops = vec![
        insert(&[], root, Element::empty_tree()),
        insert(&[root], FIRST_TOUCHED, Element::empty_tree()),
        insert(&[root, FIRST_TOUCHED], b"held", item(1)),
        Op::Commit,
        Op::Batch(vec![BatchOp::InsertOrReplace {
            path: at(&[root]),
            key: FIRST_TOUCHED.to_vec(),
            element: item(2),
        }]),
        Op::Commit,
    ];
    let left_out = |scene: Option<(Scene, Placing)>| {
        let mut case =
            Case::of(7, GroveVersion::latest(), ops.clone()).keeping_the_put_contract(true);
        case.scene = scene;
        let again = Side::<Reference>::of("RocksDB, a second one");
        let run = ran_on(&case, &again, Stored::Every(1));
        if let Some(divergence) = &run.divergence {
            let report = divergence.report(&case, "RocksDB", "RocksDB, a second one");
            panic!("{}", report.join("\n"));
        }
        run.tally.left_out
    };
    assert_eq!(left_out(None), 1);
    assert_eq!(left_out(Some((Scene::FlatBehindAnOpen, Placing::First))), 0);
    // A walk that a case says behind the batch is made though the
    // batch is left out: in a run that compares what is stored at the
    // end, one walk more.
    let walks = |said: bool| {
        let mut beside = vec![Beside::default(); ops.len()];
        beside[4].walks = said;
        let case = Case::of(7, GroveVersion::latest(), ops.clone())
            .keeping_the_put_contract(true)
            .read_beside(beside);
        let again = Side::<Reference>::of("RocksDB, a second one").opened_again();
        let run = ran_on(&case, &again, Stored::AtTheEnd);
        assert_eq!((run.divergence.is_none(), run.tally.left_out), (true, 1));
        run.tally.walks
    };
    assert_eq!((walks(false), walks(true)), (1, 2));
}
