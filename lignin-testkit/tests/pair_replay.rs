//! The golden corpus's operation streams on RocksDB and on LigninDB, side
//! by side (LigninDB task GROVE-10).
//!
//! The corpus itself is what RocksDB answered at the pinned commit, and
//! `tests/golden.rs` replays it on RocksDB. Here the streams the corpus was
//! recorded from are generated again and applied to a fresh database of
//! each engine through the fuzzer's pair runner
//! (`lignin_testkit::diff::pair::run`), which compares the result, the
//! error, the cost, the root hash and the proofs of every step, and at the
//! end of a trace what the two databases store.
//!
//! A database of LigninDB is checked by the physical invariant checker when
//! it is closed in a debug build, with Merk's hash rules, and panics on a
//! finding. So a trace that leaves an unsound store fails here although
//! every answer was RocksDB's.
//!
//! The comparison is strict: every trace has to be the same on both
//! engines to its last step. The pair runner counts the open differences
//! that the fuzzer passes over (`diff::families`); a trace of the corpus
//! that came to one would be a trace that differs, and fails here.

// The pair runner compares two engines through the `Engine` seam, which the
// engine the golden corpus is pinned to does not have (`build.rs`).
#![cfg(grovedb_engine_seam)]

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};

use grovedb::{LigninEngine, RocksDbEngine};
use grovedb_version::version::GROVE_VERSIONS;
use lignin_testkit::{
    diff::{
        case::{Arrangement, Case},
        pair::{self, Side, Stored},
    },
    golden::{plan, run::STACK_BYTES},
    workload::Op,
};

/// How a trace ended.
enum Ended {
    /// Both engines answered every step alike, and stored the same.
    Same {
        steps: u64,
        proofs: u64,
        records: u64,
    },
    /// What happened instead, as text: a step the engines answered
    /// differently, a panic, a run that could not be made or was cut
    /// short, or an open difference of the fuzzer's that the trace came
    /// to.
    Other(String),
}

/// One trace on RocksDB and on `candidate`.
fn replayed(case: &Case, candidate: &Side<LigninEngine>, scratch: &std::path::Path) -> Ended {
    let run = std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(STACK_BYTES)
            .spawn_scoped(scope, || {
                pair::run(
                    case,
                    &Side::<RocksDbEngine>::of("RocksDB"),
                    candidate,
                    scratch,
                    Stored::AtTheEnd,
                    &|| false,
                )
            })
            .expect("a thread")
            .join()
    });
    match run {
        Err(panic) => {
            let message = panic
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| panic.downcast_ref::<&str>().map(ToString::to_string))
                .unwrap_or_default();
            Ended::Other(format!("panicked: {message}"))
        }
        Ok(Err(error)) => Ended::Other(format!("could not run: {error:?}")),
        Ok(Ok(run)) => {
            let families = run.tally.families;
            let passed_over = families.stored_differences() + families.answer_differences() > 0;
            match (run.divergence, run.cut_short) {
                (Some(divergence), _) => Ended::Other(format!(
                    "differs at step {} of {} in {:?}: {:?}\n  RocksDB:  {}\n  {}: {}",
                    divergence.step,
                    case.ops.len(),
                    divergence.parts,
                    case.ops[divergence.step],
                    divergence.reference.join("\n            "),
                    candidate.name(),
                    divergence.candidate.join("\n            "),
                )),
                (None, Some(why)) => Ended::Other(format!("cut short {why}")),
                (None, None) if run.ended_at.is_some() || passed_over => Ended::Other(format!(
                    "came to an open difference that the fuzzer passes over: {}",
                    families.lines().join("; ")
                )),
                (None, None) => {
                    assert_eq!(run.tally.closes.checked, 1, "the store is checked");
                    Ended::Same {
                        steps: run.tally.steps,
                        proofs: run.tally.proofs,
                        records: run.tally.records,
                    }
                }
            }
        }
    }
}

#[test]
fn the_corpus_streams_answer_alike_on_rocksdb_and_on_lignindb() {
    answer_alike(&|_| Side::<LigninEngine>::of("LigninDB"));
}

/// What the writer that keeps nothing counted in one trace: the commits
/// it stated as groups, the groups that are stated in part, those of
/// them that are so for a host which names no Merk, and the hosts that
/// a commit brought into its group.
type Counted = Arc<Mutex<[u64; 5]>>;

/// The same with LigninDB written through the writer that keeps nothing
/// (`LigninEngine::open_keeping_nothing`): every answer of every step and
/// what the two store, as the transactions of the trace read it. The
/// check of the store at the end of a trace reads the files, which hold
/// none of what the trace wrote: it says nothing of those writes here.
///
/// It is run by name: the corpus takes as long again on this writer.
#[test]
#[ignore = "the corpus a second time: run it by name"]
fn the_corpus_streams_answer_alike_on_rocksdb_and_on_the_writer_that_keeps_nothing() {
    answer_alike(&|counted: Counted| {
        let side = lignin_testkit::diff::engines::keeping_nothing();
        side.seen_at_the_end_by(move |db| {
            let Some(counts) = db.engine().unkept_counts() else {
                return;
            };
            let read = [
                &counts.groups,
                &counts.groups_without_rows,
                &counts.groups_without_hosts,
                &counts.hosts_brought,
                &counts.stated_over_hosts,
            ];
            let mut counted = counted.lock().expect("no reader panics");
            for (sum, count) in counted.iter_mut().zip(read) {
                *sum += count.load(Ordering::Relaxed);
            }
        })
    });
}

/// Every trace of the corpus on RocksDB and on the candidate that
/// `candidate` makes for a trace: each has to be the same to its last
/// step. The candidate of a trace is given where to keep what it
/// counted in that trace.
fn answer_alike(candidate: &(dyn Fn(Counted) -> Side<LigninEngine> + Sync)) {
    let scratch = tempfile::tempdir().expect("a directory");
    let cases: Vec<(u32, String, Case)> = GROVE_VERSIONS
        .iter()
        .flat_map(plan::standard)
        .map(|planned| {
            let spec = planned.spec;
            let ops: Vec<Op> = (spec.segments.iter())
                .flat_map(|segment| segment.source.ops(spec.seed).collect::<Vec<_>>())
                .collect();
            let case = Case {
                seed: spec.seed,
                grove_version: spec.grove_version,
                ops,
                sources: Vec::new(),
                arrangement: Arrangement::Sequential,
                mutations: Vec::new(),
                scene: None,
                flat_scene: None,
                flat_under_record_keys: false,
                scopes: 0,
                keeps_the_put_contract: false,
                behind: Vec::new(),
                beside: Vec::new(),
            };
            (spec.grove_version.protocol_version, spec.name, case)
        })
        .collect();
    assert!(!cases.is_empty());

    let next = AtomicUsize::new(0);
    let ended: Mutex<Vec<(usize, Ended, [u64; 5])>> = Mutex::new(Vec::new());
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get().min(8));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let at = next.fetch_add(1, Ordering::Relaxed);
                let Some((_, _, case)) = cases.get(at) else {
                    break;
                };
                let counted = Counted::default();
                let candidate = candidate(Arc::clone(&counted));
                let outcome = replayed(case, &candidate, scratch.path());
                let counted = *counted.lock().expect("no reader panics");
                (ended.lock().expect("no worker panics")).push((at, outcome, counted));
            });
        }
    });
    let mut ended = ended.into_inner().expect("no worker panics");
    ended.sort_by_key(|(at, ..)| *at);
    assert_eq!(ended.len(), cases.len());

    let (mut same, mut steps, mut proofs, mut records) = (0usize, 0u64, 0u64, 0u64);
    let mut failed = Vec::new();
    // What the writer that keeps nothing counted over the corpus, and
    // the traces in which a group was stated in part for a host that
    // names no Merk, and in which a commit brought a host.
    let mut counted = [0u64; 5];
    let (mut without_hosts, mut brought) = (Vec::new(), Vec::new());
    for (at, outcome, of_trace) in ended {
        let (version, name, case) = &cases[at];
        for (sum, count) in counted.iter_mut().zip(of_trace) {
            *sum += count;
        }
        if of_trace[2] > 0 {
            without_hosts.push(format!("v{version} {name}: {}", of_trace[2]));
        }
        if of_trace[3] > 0 {
            brought.push(format!("v{version} {name}: {}", of_trace[3]));
        }
        match outcome {
            Ended::Same {
                steps: s,
                proofs: p,
                records: r,
            } => {
                assert_eq!(s, case.ops.len() as u64, "v{version} {name}");
                same += 1;
                steps += s;
                proofs += p;
                records += r;
            }
            Ended::Other(what) => failed.push(format!("v{version} {name}: {what}")),
        }
    }
    println!(
        "{} traces: {same} the same to the end ({steps} steps, {proofs} proofs, {records} stored \
         records compared), {} are not",
        cases.len(),
        failed.len()
    );
    if counted[0] > 0 {
        println!(
            "the writer stated {} commits as groups: {} in part, {} of them for a host that \
             names no Merk; {} hosts were brought; {} values stated over a node that hosts a Merk \
             were taken to be met",
            counted[0], counted[1], counted[2], counted[3], counted[4]
        );
        println!("in part for a host, by trace: {without_hosts:?}");
        println!("a host brought, by trace: {brought:?}");
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
