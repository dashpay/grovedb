//! The golden corpus's operation streams on grove version 5, where every
//! write carries to the root of the grove, and on grove version 6, where a
//! write stops at a stop point and a finalize carries (LigninDB task
//! GROVE-11, `docs/lignindb/stop-points.md`).
//!
//! The corpus has the traces of both grove versions, and a test of
//! `tests/golden.rs` holds the root hashes they record to each other
//! (`every_root_hash_of_grove_version_6_is_the_one_of_grove_version_5`): 16
//! bits of each, which is what a line of a trace holds, and all of the ones
//! written out in full. Here the streams of grove version 5 are generated
//! again and applied to two fresh databases of one engine, one on each
//! grove version. Each step is taken on both or refused on both, and the
//! whole root hash after every commit of a block, and at the end of the
//! stream, is the same for both. On LigninDB the physical checker reads
//! each store at the end of its stream and finds it sound.
//!
//! Whoever applies a stream on grove version 6 does what an application
//! does there, and nothing else differs between the two runs. This test
//! makes each finalize itself (`Transactions::apply_alone`), and counts
//! them:
//!
//! - it finalizes the block's transaction before it commits it;
//! - where an operation is refused because it needs a finalized tree (a
//!   move of a subtree that a write stopped under, a conversion, a proof),
//!   it finalizes and applies the operation again;
//! - where LigninDB refuses a move after the finalize, because a host was
//!   behind in the moved subtree earlier in the transaction, it commits
//!   the transaction and applies the move in the next.
//!
//! The third is the one thing an engine decides, so the runner of the
//! corpus, whose traces are to be the same on both engines, has a rule that
//! does not look at the engine instead: a batch that moves a subtree is the
//! first write of its transaction (`golden::run`). This test shows what
//! LigninDB itself asks for: in the streams of the corpus, no such commit.
//!
//! What a step that is taken answers and what it costs is not compared
//! here: grove version 6 charges a write nothing above its stop point, and
//! the cost rules have tests of their own (`cost-model.md`, section 16.7).

// The streams are applied to both engines through the `Engine` seam, which
// the engine the golden corpus is pinned to does not have (`build.rs`).
#![cfg(grovedb_engine_seam)]

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Mutex,
};

use std::any::Any;

use grovedb::{Error, GroveDb, LigninEngine, RocksDbEngine};
use grovedb_merk::store::lignin::hash::MerkHashRules;
use grovedb_version::version::{v5::GROVE_V5, v6::GROVE_V6, GroveVersion};
use lignin_testkit::{
    golden::{plan, run::STACK_BYTES},
    workload::{stop_points::asks_for_a_finalize, Op, Outcome, StreamEngine, Transactions},
};

/// How often a run did each of the three things an application does on a
/// grove version whose writes stop.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Asked {
    /// Finalizes that an operation asked for, in the middle of a block.
    finalizes: usize,
    /// Commits that a move asked for, in the middle of a block.
    commits: usize,
}

/// Whether `refused` is LigninDB's refusal of a move that names a subtree in
/// which a host was behind earlier in the transaction.
fn asks_for_the_next_transaction(refused: &Error) -> bool {
    format!("{refused:?}").contains("is moved where the move cannot be laid out")
}

/// Finalizes the transaction of the open block.
fn finalize<'db, E: StreamEngine>(
    db: &'db GroveDb<E>,
    transactions: &Transactions<'db, E>,
    grove_version: &GroveVersion,
) -> Result<(), String> {
    db.finalize(transactions.block(), grove_version)
        .unwrap()
        .map_err(|error| format!("the finalize: {error}"))
}

/// What one run of a stream came to.
struct Run {
    /// The root hash after every commit of the stream and at its end.
    roots: Vec<[u8; 32]>,
    /// For each step, how it was refused, where it was.
    refused: Vec<Option<String>>,
    asked: Asked,
}

/// The physical checker's findings of the store of `db`, where the
/// database is on LigninDB's engine.
fn checked<E: StreamEngine>(
    db: &GroveDb<E>,
    grove_version: &'static GroveVersion,
) -> Result<(), String> {
    let Some(db) = (db as &dyn Any).downcast_ref::<GroveDb<LigninEngine>>() else {
        return Ok(());
    };
    let mut rules = MerkHashRules::for_check(grove_version);
    let report = db.engine().database().verify(Some(&mut rules));
    match report.is_sound() {
        true => Ok(()),
        false => Err(format!(
            "the physical checker found {} faults, the first: {:?}",
            report.findings.len() as u64 + report.more_findings,
            report.findings.first()
        )),
    }
}

/// Applies `ops` to a fresh database of engine `E` in `dir`, on
/// `grove_version`.
fn run_of<E: StreamEngine>(
    ops: &[Op],
    grove_version: &'static GroveVersion,
    dir: &std::path::Path,
) -> Result<Run, String> {
    let db = GroveDb::<E>::open_with_engine(dir).map_err(|error| format!("open: {error}"))?;
    let mut transactions = Transactions::new(&db);
    let mut roots = Vec::new();
    let mut refused = Vec::with_capacity(ops.len());
    let mut asked = Asked::default();
    let committed = |roots: &mut Vec<[u8; 32]>| {
        let root = db.root_hash(None, grove_version).unwrap();
        roots.push(root.map_err(|error| format!("the root hash of a commit: {error}"))?);
        Ok::<(), String>(())
    };
    for (step, op) in ops.iter().enumerate() {
        if matches!(op, Op::Commit) {
            finalize(&db, &transactions, grove_version)?;
        }
        let mut applied = transactions.apply_alone(op, grove_version).unwrap();
        if applied.as_ref().is_err_and(asks_for_a_finalize) {
            finalize(&db, &transactions, grove_version)?;
            asked.finalizes += 1;
            applied = transactions.apply_alone(op, grove_version).unwrap();
        }
        if applied.as_ref().is_err_and(asks_for_the_next_transaction) {
            finalize(&db, &transactions, grove_version)?;
            (transactions
                .apply_alone(&Op::Commit, grove_version)
                .unwrap())
            .map_err(|error| format!("the commit before the move of step {step}: {error}"))?;
            asked.commits += 1;
            applied = transactions.apply_alone(op, grove_version).unwrap();
        }
        match &applied {
            Ok(Outcome::EndOfBlock) => committed(&mut roots)?,
            Err(error) if matches!(op, Op::Commit) => {
                return Err(format!("the commit of step {step}: {error}"))
            }
            _ => {}
        }
        refused.push(applied.err().map(|error| format!("{error:?}")));
    }
    finalize(&db, &transactions, grove_version)?;
    (transactions
        .apply_alone(&Op::Commit, grove_version)
        .unwrap())
    .map_err(|error| format!("the last commit: {error}"))?;
    committed(&mut roots)?;
    drop(transactions);
    checked(&db, grove_version)?;
    Ok(Run {
        roots,
        refused,
        asked,
    })
}

/// What one stream came to on both grove versions: `Ok` with the number of
/// root hashes that were compared and what the run on grove version 6
/// asked for, or what differs.
type Replayed = Result<(usize, Asked), String>;

/// One stream on both grove versions, on engine `E`.
fn replayed<E: StreamEngine>(ops: &[Op], scratch: &std::path::Path) -> Replayed {
    let run = |grove_version: &'static GroveVersion| {
        let dir = tempfile::tempdir_in(scratch).map_err(|error| error.to_string())?;
        std::thread::scope(|scope| {
            std::thread::Builder::new()
                .stack_size(STACK_BYTES)
                .spawn_scoped(scope, || run_of::<E>(ops, grove_version, dir.path()))
                .expect("a thread")
                .join()
                .unwrap_or_else(|_| Err("panicked".to_owned()))
        })
        .map_err(|error| format!("grove version {}: {error}", grove_version.protocol_version))
    };
    let carried = run(&GROVE_V5)?;
    if carried.asked != Asked::default() {
        return Err(format!("grove version 5 asked for {:?}", carried.asked));
    }
    let stopped = run(&GROVE_V6)?;
    let steps = carried.refused.iter().zip(&stopped.refused);
    for (step, (carried, stopped)) in steps.enumerate() {
        let short = |refused: &String| refused.chars().take(300).collect::<String>();
        match (carried, stopped) {
            (None, Some(refused)) => {
                return Err(format!(
                    "step {step} is taken on grove version 5 and refused on 6: {}",
                    short(refused)
                ))
            }
            (Some(refused), None) => {
                return Err(format!(
                    "step {step} is taken on grove version 6 and refused on 5: {}",
                    short(refused)
                ))
            }
            _ => {}
        }
    }
    let (carried, stopped) = (carried.roots, (stopped.roots, stopped.asked));
    let (stopped, asked) = stopped;
    if stopped.len() != carried.len() {
        return Err(format!(
            "{} commits where grove version 5 has {}",
            stopped.len(),
            carried.len()
        ));
    }
    match (carried.iter().zip(&stopped)).position(|(carried, stopped)| carried != stopped) {
        Some(commit) => Err(format!(
            "the root hash after commit {commit} of {} differs",
            carried.len()
        )),
        None => Ok((carried.len(), asked)),
    }
}

/// Every stream of the standard scale of grove version 5, on both grove
/// versions and on engine `E`.
fn every_stream_ends_alike<E: StreamEngine>(engine: &str) {
    let scratch = tempfile::tempdir().expect("a directory");
    let streams: Vec<(String, Vec<Op>)> = plan::standard(&GROVE_V5)
        .into_iter()
        .map(|planned| {
            let spec = planned.spec;
            let ops = (spec.segments.iter())
                .flat_map(|segment| segment.source.ops(spec.seed).collect::<Vec<_>>())
                .collect();
            (spec.name, ops)
        })
        .collect();
    assert!(!streams.is_empty());

    let next = AtomicUsize::new(0);
    let ended: Mutex<Vec<(usize, Replayed)>> = Mutex::new(Vec::new());
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get().min(6));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let at = next.fetch_add(1, Ordering::Relaxed);
                let Some((_, ops)) = streams.get(at) else {
                    break;
                };
                let outcome = replayed::<E>(ops, scratch.path());
                ended.lock().expect("no worker panics").push((at, outcome));
            });
        }
    });
    let mut ended = ended.into_inner().expect("no worker panics");
    ended.sort_by_key(|(at, _)| *at);
    assert_eq!(ended.len(), streams.len());

    let (mut alike, mut roots, mut steps) = (0usize, 0usize, 0usize);
    let mut asked_for = Asked::default();
    let mut differ = Vec::new();
    for (at, outcome) in ended {
        let (name, ops) = &streams[at];
        match outcome {
            Ok((compared, asked)) => {
                alike += 1;
                roots += compared;
                steps += ops.len();
                asked_for.finalizes += asked.finalizes;
                asked_for.commits += asked.commits;
            }
            Err(what) => differ.push(format!("{name}: {what}")),
        }
    }
    println!(
        "{engine}: {} streams, {alike} with every root hash the same on grove versions 5 and 6 \
         ({steps} steps, {roots} root hashes compared; grove version 6 was asked for {} \
         finalizes and {} commits in the middle of a block), {} are not",
        streams.len(),
        asked_for.finalizes,
        asked_for.commits,
        differ.len()
    );
    assert!(differ.is_empty(), "{engine}:\n{}", differ.join("\n"));
}

#[test]
fn the_corpus_streams_end_alike_on_grove_versions_5_and_6_on_rocksdb() {
    every_stream_ends_alike::<RocksDbEngine>("RocksDB");
}

#[test]
fn the_corpus_streams_end_alike_on_grove_versions_5_and_6_on_lignindb() {
    every_stream_ends_alike::<LigninEngine>("LigninDB");
}
