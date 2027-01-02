//! Two engines measured in turns (`lignin-bench pair`), for a machine that
//! other work shares.
//!
//! Each engine runs in a process of its own ([`worker`]), which the driver
//! ([`drive`]) starts, in a cgroup of its own where the caller wraps the
//! command, and which holds one database open for the whole sitting. The
//! driver hands out short turns, one at a time: in the order R L L R, then
//! L R R L, and so on, so that neither engine is always the first and a
//! load that drifts falls on both. Four turns are a group.
//!
//! **How a turn ends.** A worker ends its turn by waiting until its own
//! engine's background work is idle, and only then answers, so the other
//! engine's turn begins with none of it left that the engine tells of. The
//! wait is in no time row. What the engine's other threads ran in it is in
//! the turn's CPU ([`Turn::background_cpu_us`]) up to the end of that work,
//! and the passes that find nothing to do after it are in no row. The wait's
//! length is [`Turn::drain_seconds`]. What a process ran between its turns
//! is measured too ([`Turn::cpu_between_us`]), and a table gives its share
//! of that time for each phase: more than idle passes would be work that
//! escaped the wait.
//!
//! **What is compared.** A group gives two ratios of LigninDB to RocksDB,
//! each of two turns side by side, and for each engine one ratio of its two
//! turns in the group: its control, an unchanged build against itself in
//! the same rotation. A row is the median of the ratios, or for work that
//! comes seldom the ratio of the sums ([`Reading`]), with a 95% interval
//! from resampling whole groups ([`Estimate`]). What
//! the controls leave open is the row's noise floor, and no claim is made
//! inside it ([`Verdict`]).
//!
//! **Cold reads.** A phase named `cold_` and a kind of read closes the
//! database before every read, drops its files from the page cache and opens
//! it again. The read alone is in the rows, and the opening is printed
//! beside them ([`Cold`]). The bytes of a row are those the reading thread
//! read from storage: what an engine's other threads read meanwhile is
//! printed too, since it is none of the read's.
//!
//! **Reads beside commits.** A phase named `beside_` and a kind of read has a
//! writer in the engine's process that commits a block of twenty creates at
//! a pace, the same for both engines, and the reads go on meanwhile. A turn
//! is a number of blocks. An engine that starts too many of them late did
//! not hold the pace ([`LATE_ALLOWED`]), and the phase gives no verdict.
//!
//! **Files in level 0.** What a read costs RocksDB depends on how many files
//! its flushes have left in level 0: a lookup searches each of them. A
//! sitting that is asked to ([`Between`]) ages the state a little and flushes
//! before every group of reads, so that the groups see 0, 1, 2 and 3 files in
//! turn. A row is then LigninDB's mean over the four counts by RocksDB's
//! ([`AtLevel`] has each), and both engines take the same steps.
//!
//! **What is dropped.** [`DropRule`] is given before the sitting. It reads
//! the machine and never a result, and a group is dropped whole, so both
//! engines lose the same turns.

use std::{
    io::{BufRead, BufReader, Write as _},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{sync_channel, Receiver, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};

use grovedb_version::version::GroveVersion;
use serde::{Deserialize, Serialize};

use super::{
    age,
    engine::Engine,
    machine::{self, CgroupMemory, ColdMethod, CpuClocks, InMemory, StorageReads},
    queries::Shape,
    reading::{self, Beside, Cold, PREPARED},
    run::{self, Answers, BlockOfWrites, Meter, OpenPhase, ReadKind, Reads, Settings},
    BenchError,
};
use crate::workload::{aging::BLOCK, Rng};

/// What a row is held to, by the rule of `docs/lignindb/scorecard.md`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bar {
    /// The largest ratio to RocksDB that meets it.
    pub ratio: f64,
    /// The most that the upper bound of the ratio's interval and the noise
    /// floor may come to together.
    pub upper: f64,
}

impl Bar {
    /// Of a point query with a proof.
    pub const POINT_PROOF: Bar = Bar {
        ratio: 0.272,
        upper: 0.326,
    };
    /// Of every other read and query, and of the bytes a cold read reads.
    pub const READ: Bar = Bar {
        ratio: 0.50,
        upper: 0.60,
    };
    /// Of every other row.
    pub const OTHER: Bar = Bar {
        ratio: 1.10,
        upper: 1.10,
    };

    /// The bar of the rows of `phase`. The bytes of a cold point query with
    /// a proof are held to the bar of the reads (`measure`).
    pub fn of(phase: &str, measure: &str) -> Bar {
        let point_proof = matches!(
            read_kind(phase),
            Some(ReadKind::PointProof | ReadKind::Proof(Shape::Document))
        );
        // Beside reads a writer has rows of its own, and so has the state.
        let of_the_writer = ["commit", "whole block", "bytes logged", "physical", "size"];
        let of_reads = is_read(phase) && !of_the_writer.iter().any(|of| measure.starts_with(of));
        match of_reads {
            true if point_proof && measure != BYTES_READ => Bar::POINT_PROOF,
            true => Bar::READ,
            false => Bar::OTHER,
        }
    }
}

/// The measure of the bytes a cold read reads.
const BYTES_READ: &str = "bytes read";

/// How far from 1 the whole interval of a control may lie: past it the row
/// is void in its sitting.
pub const DRIFT: f64 = 0.03;

/// The share of an engine's blocks that may start late where each has its
/// time: past it the engine did not hold the pace, and the phase gives no
/// verdict.
pub const LATE_ALLOWED: f64 = 0.05;

/// The resamplings behind an interval.
const RESAMPLES: usize = 10_000;

/// What the machine was doing over a turn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Strain {
    /// The one-minute load average at the turn's end over the machine's
    /// logical CPUs, however few of them the process may run on.
    pub load_per_cpu: Option<f64>,
    /// The share of the turn in which some task waited for a CPU
    /// (`/proc/pressure/cpu`, `some`).
    pub cpu_pressure: Option<f64>,
    /// The same of storage (`/proc/pressure/io`, `some`).
    pub io_pressure: Option<f64>,
    /// The share of the machine's CPU time that was stolen from it.
    pub steal: Option<f64>,
}

/// One turn of one engine.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Turn {
    /// The engine.
    pub engine: String,
    /// What the turn did: a write phase or a kind of read.
    pub phase: String,
    /// The group it is of, from 0, and its place in the group, 0 to 3.
    pub group: usize,
    /// Its place in the group, 0 to 3.
    pub place: usize,
    /// State transitions, or reads.
    pub units: u64,
    /// Blocks, 0 in a turn of reads.
    pub blocks: u64,
    /// The blocks that started late: whose time came before the block before
    /// had committed. None in a turn whose blocks have no time each.
    #[serde(default)]
    pub late: Option<u64>,
    /// Every sample of the applies of a block a transition, or of a read, µs.
    pub unit_us: Vec<f64>,
    /// Every commit of a block, µs.
    pub commit_us: Vec<f64>,
    /// Instructions and cycles of the measuring thread over the applies, or
    /// the reads.
    pub instructions: Option<u64>,
    /// Its cycles there, the kernel's for it among them.
    pub cycles: Option<u64>,
    /// Its instructions over the commits.
    pub commit_instructions: Option<u64>,
    /// Its cycles there.
    pub commit_cycles: Option<u64>,
    /// CPU of the measuring thread over the applies and commits, or reads.
    pub thread_cpu_us: Option<f64>,
    /// CPU of the process's other threads, the engine's background ones,
    /// from the turn's start to the end of its background work; under `--perf` also of
    /// the harness's threads that read `perf`'s replies.
    pub background_cpu_us: f64,
    /// CPU of every thread of the process from the turn's start to the end
    /// of its wait, the harness's own work among them.
    pub process_cpu_us: f64,
    /// CPU the process used between the end of its last turn and the start
    /// of this one, the harness's among it.
    pub cpu_between_us: f64,
    /// How long the process stood between those two, µs.
    pub between_us: f64,
    /// The wait for the background work at the turn's end.
    pub drain_seconds: f64,
    /// Bytes logged, and all bytes written, the wait's among them.
    pub logged_bytes: u64,
    /// Bytes the engine wrote: log, flush and compaction.
    pub physical_bytes: u64,
    /// The page versions the engine read from storage or its files, where it
    /// counts them.
    #[serde(default)]
    pub page_reads: Option<u64>,
    /// The files of each level as the turn began, for an engine that has
    /// levels ([`Engine::levels`]).
    #[serde(default)]
    pub levels: Option<Vec<u64>>,
    /// The database directory at the turn's end.
    pub size_bytes: u64,
    /// What the system counted of the process's reads; in a turn of cold
    /// reads over the reads alone, and not over the openings between them.
    pub reads: StorageReads,
    /// The bytes the reading thread read from storage for the reads.
    #[serde(default)]
    pub read_bytes: Option<u64>,
    /// The openings of a turn of cold reads.
    #[serde(default)]
    pub cold: Option<Cold>,
    /// The writer of a turn of reads beside one.
    #[serde(default)]
    pub beside: Option<Beside>,
    /// Where the engine had what it read from, at the turn's end.
    #[serde(default)]
    pub in_memory: InMemory,
    /// The memory of the process's cgroup at the turn's end.
    #[serde(default)]
    pub memory: CgroupMemory,
    /// The file system the measured copy is on.
    #[serde(default)]
    pub file_system: Option<String>,
    /// The machine meanwhile.
    pub strain: Strain,
}

/// Readings of the machine whose difference over a turn is its [`Strain`].
struct Machine {
    at: Instant,
    cpu_waited: Option<u64>,
    io_waited: Option<u64>,
    stat: Option<(u64, u64)>,
    cpus: Option<usize>,
}

/// The `total` of the `some` line of a pressure file, µs.
fn some_total(text: &str) -> Option<u64> {
    let line = text.lines().find(|line| line.starts_with("some "))?;
    line.rsplit_once("total=")?.1.trim().parse().ok()
}

/// The stolen and all CPU ticks of the first line of `/proc/stat`.
fn stolen_of_all(text: &str) -> Option<(u64, u64)> {
    let line = text.lines().next()?.strip_prefix("cpu ")?;
    // The guest's times, the last two, are in the user's already.
    let ticks: Vec<u64> = (line.split_whitespace().take(8))
        .map(|field| field.parse().ok())
        .collect::<Option<_>>()?;
    Some((*ticks.get(7)?, ticks.iter().sum()))
}

/// The CPUs `/proc/stat` lists: the machine's, where
/// `available_parallelism` gives those this process may run on.
fn listed_cpus(text: &str) -> Option<usize> {
    let of_one = |line: &&str| {
        (line.strip_prefix("cpu"))
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
    };
    Some(text.lines().filter(of_one).count()).filter(|cpus| *cpus > 0)
}

impl Machine {
    fn now() -> Machine {
        let read = |path: &str| std::fs::read_to_string(path).ok();
        let stat = read("/proc/stat");
        Machine {
            at: Instant::now(),
            cpu_waited: read("/proc/pressure/cpu").and_then(|text| some_total(&text)),
            io_waited: read("/proc/pressure/io").and_then(|text| some_total(&text)),
            stat: stat.as_deref().and_then(stolen_of_all),
            cpus: stat.as_deref().and_then(listed_cpus),
        }
    }

    fn since(&self, earlier: &Machine) -> Strain {
        let elapsed = self.at.duration_since(earlier.at).as_micros().max(1) as f64;
        let share = |now: Option<u64>, then: Option<u64>| {
            Some((now?.saturating_sub(then?) as f64 / elapsed).min(1.0))
        };
        Strain {
            load_per_cpu: (machine::load_average().zip(self.cpus))
                .map(|(load, cpus)| load[0] / cpus as f64),
            cpu_pressure: share(self.cpu_waited, earlier.cpu_waited),
            io_pressure: share(self.io_waited, earlier.io_waited),
            steal: self.stat.zip(earlier.stat).map(|(now, then)| {
                let all = now.1.saturating_sub(then.1).max(1) as f64;
                now.0.saturating_sub(then.0) as f64 / all
            }),
        }
    }
}

/// What a phase of cold reads is named with before the kind of the read.
const COLD: &str = "cold_";

/// What a phase of reads beside a writer is named with.
const BESIDE: &str = "beside_";

/// Whether each read of a phase of this name is made on a database that
/// was just opened, with its files dropped from the page cache before.
pub fn is_cold(phase: &str) -> bool {
    phase.starts_with(COLD)
}

/// Whether the reads of a phase of this name are made while blocks are
/// committed. The size of its turn is in blocks, and not in reads.
pub fn is_beside(phase: &str) -> bool {
    phase.starts_with(BESIDE)
}

/// The kind of read a phase name names, if it names one.
fn read_kind(phase: &str) -> Option<ReadKind> {
    let of_state = |state| phase.strip_prefix(state);
    let phase = of_state(COLD).or(of_state(BESIDE)).unwrap_or(phase);
    ReadKind::named(phase)
}

/// Whether a phase of this name is a kind of read.
pub fn is_read(phase: &str) -> bool {
    read_kind(phase).is_some()
}

/// Refuses a phase that asks for another index than the state has.
pub fn check_phase(phase: &str, settings: &Settings) -> Result<(), BenchError> {
    read_kind(phase).map_or(Ok(()), |kind| kind.check(settings))
}

/// The write phase whose transitions are the next steps of the run that ages
/// the state, instead of the stream's: on every index, and of documents that
/// live.
pub const STEP: &str = "step";

/// The first word of the command that asks a worker for its [`Answers`].
const ANSWERS: &str = "answers";

/// The command that asks a worker for the root hash of what it committed.
const ROOT: &str = "root";

/// The first word of the command that has a worker age its state, in no turn.
const BETWEEN: &str = "between";

/// The last word of that command where the engine flushes behind the steps.
const FLUSH: &str = "flush";

/// The reads of a kind whose answers the two engines are held to.
const ANSWERED: u64 = 16;

/// Serves turns of the engine `E` over a copy of its kept database: reads a
/// line `PHASE UNITS` from `commands`, takes the turn, and writes its
/// [`Turn`] as a line of JSON to `answers`, until `commands` ends. A line
/// `ready` comes first. A phase that names a read makes that many reads,
/// and with `cold_` before the name each on a database just opened; with
/// `beside_` before it the number is of blocks, and the reads are made for as
/// long as the blocks are committed beside them ([`reading::beside`]);
/// [`STEP`] takes that many steps of the run that ages the state, in
/// whole blocks; any other applies the next blocks of the stream until it has
/// that many transitions, so the caller asks for the creates, the updates and the
/// deletes in the numbers and the order of `settings`. A line
/// `answers PHASE COUNT` is no turn: the worker makes that many reads both
/// without a proof and with one, checks them, and writes its [`Answers`]. Nor
/// is a line `between STEPS READS flush`: the worker takes that many steps of
/// the run that ages the state, flushes (with another last word it does
/// not), waits until its background work is
/// idle, makes that many untimed warm-up reads, since the writes took pages
/// from memory, and writes the number of steps.
///
/// A line `root` asks for the root hash of the committed state.
pub fn worker<E: Engine + Sync>(
    settings: &Settings,
    grove_version: &GroveVersion,
    commands: impl BufRead,
    mut answers: impl std::io::Write,
) -> Result<(), BenchError> {
    let io = |error| BenchError::io("answering the driver", error);
    run::over_a_state::<E, _>(settings, grove_version, |mut engine, stream| {
        let dir = engine.dir().to_path_buf();
        let mut method = None;
        // A state that this process loaded has had no step.
        let aged = match run::from_nothing() {
            true => 0,
            false => age::steps_of::<E>(settings)?,
        };
        let mut reads = Reads::settled(settings, aged)?;
        run::warm_up(&engine, &mut reads, settings, grove_version)?;
        engine.wait_for_background()?;
        writeln!(answers, "ready")
            .and_then(|()| answers.flush())
            .map_err(io)?;
        let mut left = (CpuClocks::now(), Instant::now());
        for line in commands.lines() {
            let line = line.map_err(|error| BenchError::io("reading a turn", error))?;
            let mut said = |json: serde_json::Result<String>| {
                let json =
                    json.map_err(|error| BenchError::Check(format!("writing an answer: {error}")))?;
                writeln!(answers, "{json}")
                    .and_then(|()| answers.flush())
                    .map_err(io)
            };
            if let [ANSWERS, phase, count] = line.split(' ').collect::<Vec<_>>()[..] {
                let (kind, count) = (read_kind(phase).zip(count.parse().ok()))
                    .ok_or_else(|| BenchError::Check(format!("no reads to answer: {line:?}")))?;
                kind.check(settings)?;
                let seen = run::answers(&engine, kind, count, &reads, settings, grove_version)?;
                said(serde_json::to_string(&seen))?;
                continue;
            }
            if line == ROOT {
                let root = hex::encode(engine.root_hash(grove_version)?);
                said(serde_json::to_string(&root))?;
                continue;
            }
            if let [BETWEEN, count, rewarm, flush] = line.split(' ').collect::<Vec<_>>()[..] {
                let (count, rewarm) = (count.parse::<u64>().ok().zip(rewarm.parse().ok()))
                    .ok_or_else(|| BenchError::Check(format!("no steps to take: {line:?}")))?;
                age::commit_blocks(&mut engine, reads.age(count)?, grove_version)?;
                if flush == FLUSH {
                    engine.flush()?;
                }
                engine.wait_for_background()?;
                let settings = &Settings {
                    warmup_reads: rewarm,
                    ..settings.clone()
                };
                run::warm_up(&engine, &mut reads, settings, grove_version)?;
                said(serde_json::to_string(&count))?;
                continue;
            }
            let (phase, units) = (line.split_once(' '))
                .and_then(|(phase, units)| Some((phase, units.trim().parse::<u64>().ok()?)))
                .ok_or_else(|| BenchError::Check(format!("no turn: {line:?}")))?;
            let (cpu, before) = (CpuClocks::now(), Machine::now());
            let mut turn = Turn {
                engine: E::NAME.to_string(),
                phase: phase.to_string(),
                units,
                cpu_between_us: cpu.process.saturating_sub(left.0.process) as f64 / 1e3,
                between_us: left.1.elapsed().as_secs_f64() * 1e6,
                levels: engine.levels()?,
                ..Turn::default()
            };
            let mut unit_meter = Meter::new(settings, &format!("{}-units", E::NAME));
            let mut commit_meter = Meter::new(settings, &format!("{}-commits", E::NAME));
            let mut open = OpenPhase::begin(&mut engine, phase)?;
            let mut pages = None;
            if let Some(kind) = read_kind(phase) {
                kind.check(settings)?;
                // Looked for once, and only where a cold read is asked for.
                let copies = dir.parent().unwrap_or(&dir);
                if is_cold(phase)
                    && *method.get_or_insert_with(|| ColdMethod::detect(copies))
                        != ColdMethod::ReopenAndDropFileCache
                {
                    return Err(BenchError::Check(format!(
                        "{phase}: a file in {} is not read from storage again after it was \
                         dropped from the page cache, so no read is cold there (--copies DIR)",
                        dir.display()
                    )));
                }
                let prepared = if is_beside(phase) { PREPARED } else { units };
                let requests: Vec<_> = (0..prepared).map(|_| kind.request(&mut reads)).collect();
                let meter = &mut unit_meter;
                let made = if is_cold(phase) {
                    let (opened, made, cold, seen, read_in) =
                        reading::cold(engine, &dir, &requests, meter, settings, grove_version)?;
                    engine = opened;
                    // The counts of the engine began anew when it was opened.
                    open = OpenPhase::begin(&mut engine, phase)?;
                    (turn.reads, pages, turn.cold) = (seen, read_in, Some(cold));
                    made
                } else if is_beside(phase) {
                    let (made, commit_us, late, beside) = reading::beside(
                        &mut engine,
                        stream,
                        units,
                        &requests,
                        meter,
                        grove_version,
                    )?;
                    (turn.commit_us, turn.beside) = (commit_us, Some(beside));
                    turn.late = Some(late);
                    made
                } else {
                    reading::warm(&engine, &requests, meter, grove_version)?
                };
                (turn.unit_us, turn.units) = (made.unit_us, made.units);
                turn.read_bytes = made.read_bytes;
            } else {
                while open.totals.transitions < units {
                    let meters = (&mut unit_meter, &mut commit_meter);
                    let block = match phase {
                        STEP => BlockOfWrites {
                            ops: reads.age(BLOCK)?.concat(),
                            transitions: BLOCK,
                        },
                        _ => BlockOfWrites::of(stream),
                    };
                    open.block(&mut engine, block, meters, settings, grove_version)?;
                }
                turn.units = open.totals.transitions;
            }
            let (units, commits) = (unit_meter.finish()?, commit_meter.finish()?);
            let drained = Instant::now();
            let done = open.finish(&mut engine, units, commits)?;
            turn.drain_seconds = drained.elapsed().as_secs_f64();
            turn.blocks = match &turn.beside {
                Some(beside) => beside.block_us.len() as u64,
                None => done.totals.blocks,
            };
            if read_kind(phase).is_none() {
                turn.unit_us = done.transition_us;
                turn.commit_us = done.commit_ms.iter().map(|ms| ms * 1e3).collect();
                turn.late = (settings.every_ms > 0).then_some(done.late);
            }
            turn.instructions = units.perf.map(|counts| counts.instructions);
            turn.cycles = units.perf.and_then(|counts| counts.cycles);
            turn.commit_instructions = commits.perf.map(|counts| counts.instructions);
            turn.commit_cycles = commits.perf.and_then(|counts| counts.cycles);
            turn.thread_cpu_us = (units.cpu_ns.zip(commits.cpu_ns))
                .map(|(units, commits)| (units + commits) as f64 / 1e3);
            turn.background_cpu_us = done.other_threads_cpu_ns as f64 / 1e3;
            turn.logged_bytes = done.totals.counters.log_bytes;
            turn.physical_bytes = done.totals.counters.physical_bytes();
            turn.page_reads = match turn.cold {
                Some(_) => pages,
                None => done.totals.counters.page_reads,
            };
            turn.size_bytes = done.size_at_end;
            if turn.cold.is_none() {
                turn.reads = done.totals.storage_reads;
            }
            turn.in_memory = InMemory::now(engine.cache_capacity()?, engine.dir());
            turn.memory = CgroupMemory::now();
            turn.file_system = machine::file_system(engine.dir());
            turn.strain = Machine::now().since(&before);
            left = (CpuClocks::now(), Instant::now());
            turn.process_cpu_us = left.0.process.saturating_sub(cpu.process) as f64 / 1e3;
            said(serde_json::to_string(&turn))?;
        }
        Ok(())
    })
}

/// One phase of a sitting: `groups` groups of turns of `units` each.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    /// A write phase or a kind of read.
    pub phase: String,
    /// Transitions or reads a turn.
    pub units: u64,
    /// Groups of four turns.
    pub groups: usize,
}

/// What each engine does before each group of reads, outside every turn: it
/// ages the state a little further and flushes, which gives RocksDB one file
/// more in level 0, until the fourth sets off its compaction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Between {
    /// The steps it takes of the run that ages the state
    /// ([`Aging`](crate::workload::aging::Aging)).
    pub steps: u64,
    /// The warm-up reads it makes after them, 0 to time the first reads
    /// after the writes.
    pub reads: u32,
    /// Whether the engines flush only when they do by themselves. A sitting
    /// then has to be long enough to see whole cycles of RocksDB's flushes.
    #[serde(default)]
    pub unflushed: bool,
}

/// When a group is dropped, fixed before the sitting: where one of its turns
/// ran while the machine was past a limit. No limit reads a result.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DropRule {
    /// The most load a CPU.
    pub load_per_cpu: Option<f64>,
    /// The most steal, as a share.
    pub steal: Option<f64>,
    /// Whether the state is claimed to be in memory: a turn that read
    /// storage past [`storage_reads_allowed`], whose reads the system did
    /// not count, or whose engine came near its memory limit
    /// ([`MEMORY_ALLOWED`]) is then past it. Such a state lies on tmpfs,
    /// where a flush, a compaction and a load of a page read no storage.
    #[serde(default)]
    pub warm: bool,
}

/// The storage reads a unit that a turn of `phase` may make where the state
/// is claimed to be in memory. A read of storage takes some 0.1 ms, and at
/// these counts adds about a hundredth to the unit's time.
pub fn storage_reads_allowed(phase: &str) -> f64 {
    match read_kind(phase) {
        Some(ReadKind::Get) => 0.001,
        Some(ReadKind::PointProof) => 0.01,
        Some(ReadKind::ReferencesProof) => 0.3,
        Some(ReadKind::Query(Shape::Document | Shape::Absent)) => 0.001,
        Some(ReadKind::Proof(Shape::Document | Shape::Absent)) => 0.01,
        Some(ReadKind::Query(Shape::Range) | ReadKind::Proof(Shape::Range)) => 0.05,
        Some(ReadKind::Query(Shape::Dated) | ReadKind::Proof(Shape::Dated)) => 0.4,
        Some(ReadKind::Query(_)) => 0.1,
        Some(ReadKind::Proof(_)) => 0.2,
        None => 0.05,
    }
}

/// The share of its limit an engine may hold where the state is claimed to
/// be in memory.
pub const MEMORY_ALLOWED: f64 = 0.9;

impl Turn {
    /// Whether the turn's state was not in memory, as far as can be told.
    fn cold(&self) -> bool {
        let reads = (self.reads.device_reads).map(|reads| reads as f64 / self.units.max(1) as f64);
        reads.is_none_or(|reads| reads > storage_reads_allowed(&self.phase))
    }

    /// Whether the engine came near its limit. On tmpfs all it had is held
    /// and the peak tells; elsewhere the peak has clean file cache in it,
    /// whose loss shows as reads of storage.
    fn crowded(&self) -> bool {
        let held = match self.file_system.as_deref() {
            Some("tmpfs") => self.memory.peak,
            _ => self.memory.held,
        };
        (held.zip(self.memory.limit))
            .is_none_or(|(held, limit)| held as f64 > limit as f64 * MEMORY_ALLOWED)
    }
}

impl DropRule {
    fn drops(&self, turn: &Turn) -> bool {
        let past = |value: Option<f64>, limit: Option<f64>| {
            value.zip(limit).is_some_and(|(value, limit)| value > limit)
        };
        past(turn.strain.load_per_cpu, self.load_per_cpu)
            || past(turn.strain.steal, self.steal)
            || (self.warm && (turn.cold() || turn.crowded()))
    }
}

/// A sitting: what was asked, and every turn, the dropped ones among them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Sitting {
    /// The two engines, the one a ratio divides by first.
    pub engines: [String; 2],
    /// The phases in their order.
    pub plan: Vec<Plan>,
    /// The rule fixed before the first turn.
    pub drop_rule: DropRule,
    /// What each engine did before each group of reads.
    #[serde(default)]
    pub between: Between,
    /// The digest of the options that both engines were started with: the
    /// workload, the seeds, the settings. Where the state and the copies lie
    /// is not in it. A sitting from before it has none.
    #[serde(default)]
    pub asked: String,
    /// The root hash both engines began with. A sitting from before it has
    /// none.
    #[serde(default)]
    pub state: String,
    /// What both engines answered, alike, to the first reads of each kind
    /// of the plan, which are in no turn. A sitting from before that check
    /// has none.
    #[serde(default)]
    pub answers: Vec<(String, Answers)>,
    /// Every turn, in the order taken.
    pub turns: Vec<Turn>,
}

/// Which of the two engines takes each turn of the group `group`.
pub fn order(group: usize) -> [usize; 4] {
    match group % 2 {
        0 => [0, 1, 1, 0],
        _ => [1, 0, 0, 1],
    }
}

/// Whether the controls of the group `group` are the earlier turn over the
/// later, and not the later over the earlier. Of four groups one of each
/// order ([`order`]) is swapped, so a load that only grows moves a control
/// to neither side; which one is drawn, so that work of an engine that comes
/// in a cycle, as RocksDB's flushes do, falls in step with no pattern.
fn swapped(group: usize) -> bool {
    let first = Rng::derive(0x5A9, (group / 4) as u64, (group % 2) as u64).below(2) == 0;
    first == (group % 4 < 2)
}

/// How long the driver waits for an answer where it is not told: longer than
/// a worker waits for the background work of its engine, twice, so that the
/// worker is the one to say what did not end.
pub const ANSWER_WITHIN: Duration = Duration::from_secs(7_200);
/// The most time a worker has to end by itself after a sitting has failed.
const END_WITHIN: Duration = Duration::from_secs(60);

/// A process that serves turns.
struct Server {
    engine: String,
    child: Child,
    turns: Option<ChildStdin>,
    /// The lines of its standard output, which a thread reads, so that a
    /// wait for one can end without it.
    answers: Option<Receiver<std::io::Result<String>>>,
    /// How long an answer may take.
    within: Duration,
}

impl Server {
    fn start(engine: &str, command: &[String], within: Duration) -> Result<Server, BenchError> {
        let (program, args) = (command.split_first())
            .ok_or_else(|| BenchError::Check("a worker needs a command".to_string()))?;
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|error| BenchError::io(format!("starting {program}"), error))?;
        let (turns, answers) = (child.stdin.take(), child.stdout.take());
        let answers = answers.ok_or_else(|| BenchError::Check("no answers".to_string()))?;
        let (line, lines) = sync_channel(1);
        // It ends with the worker, or with the first line nobody wants.
        thread::spawn(move || {
            let mut read = BufReader::new(answers).lines();
            while read.next().is_some_and(|read| line.send(read).is_ok()) {}
        });
        Ok(Server {
            engine: engine.to_string(),
            child,
            turns,
            answers: Some(lines),
            within,
        })
    }

    /// The next line of the worker, which was asked for `what`.
    fn line(&mut self, what: &str) -> Result<String, BenchError> {
        let early = || {
            BenchError::Check(format!(
                "the worker of {} ended before it answered {what:?}",
                self.engine
            ))
        };
        let answers = self.answers.as_ref().ok_or_else(early)?;
        match answers.recv_timeout(self.within) {
            Ok(Ok(line)) => Ok(line.trim_end().to_string()),
            Ok(Err(error)) => Err(BenchError::io("reading a worker's answer", error)),
            Err(RecvTimeoutError::Disconnected) => Err(early()),
            Err(RecvTimeoutError::Timeout) => Err(BenchError::Check(format!(
                "the worker of {} did not answer {what:?} within {:?}",
                self.engine, self.within
            ))),
        }
    }

    fn turn(&mut self, phase: &str, units: u64) -> Result<Turn, BenchError> {
        self.ask(&format!("{phase} {units}"))
    }

    fn ask<T: serde::de::DeserializeOwned>(&mut self, command: &str) -> Result<T, BenchError> {
        let turns = (self.turns.as_mut())
            .ok_or_else(|| BenchError::Check("the worker was told to end".to_string()))?;
        writeln!(turns, "{command}").map_err(|error| BenchError::io("asking for a turn", error))?;
        let line = self.line(command)?;
        serde_json::from_str(&line).map_err(|error| {
            BenchError::Check(format!(
                "the answer of the worker of {} to {command:?}, {line:?}: {error}",
                self.engine
            ))
        })
    }

    fn end(mut self) -> Result<(), BenchError> {
        self.turns = None;
        let ended = machine::ended_within(&mut self.child, self.within)
            .map_err(|error| BenchError::io("a worker", error))?;
        match ended {
            Some(status) if status.success() => Ok(()),
            Some(status) => Err(BenchError::Check(format!("a worker ended with {status}"))),
            None => Err(BenchError::Check(format!(
                "the worker of {} did not end within {:?} of its last turn",
                self.engine, self.within
            ))),
        }
    }
}

impl Drop for Server {
    /// A sitting that fails leaves no worker behind: its commands end, and
    /// nobody reads what it still writes. One that does not end by that is
    /// killed, and its copy of the database stays.
    fn drop(&mut self) {
        (self.turns, self.answers) = (None, None);
        let limit = END_WITHIN.min(self.within);
        if !matches!(machine::ended_within(&mut self.child, limit), Ok(Some(_))) {
            eprintln!(
                "lignin-bench: the worker of {} did not end within {limit:?} and is killed",
                self.engine
            );
            let _ = self.child.kill();
            let _ = machine::ended_within(&mut self.child, limit);
        }
    }
}

/// The root hash of both engines, or an error that names `after` where they
/// have different ones.
fn root_of_both([first, second]: &mut [Server; 2], after: &str) -> Result<String, BenchError> {
    let (first, second) = (first.ask::<String>(ROOT)?, second.ask::<String>(ROOT)?);
    if first != second {
        return Err(BenchError::Check(format!(
            "{after}: the engines have different root hashes, {first} and {second}"
        )));
    }
    Ok(first)
}

/// What both engines answer to the first reads of the kind of `phase`, or
/// an error where they answer differently.
fn answers_of_both([first, second]: &mut [Server; 2], phase: &str) -> Result<Answers, BenchError> {
    let asked = format!("{ANSWERS} {phase} {ANSWERED}");
    let (first, second) = (first.ask::<Answers>(&asked)?, second.ask(&asked)?);
    if first != second {
        return Err(BenchError::Check(format!(
            "{phase}: the engines answer differently: {first:?} and {second:?}"
        )));
    }
    Ok(first)
}

/// Runs a sitting over two workers, started with `commands`, and hands
/// every turn to `seen` as it ends. Before each group of reads both engines
/// do what `between` says: what a read costs RocksDB depends on how many
/// files lie in level 0, and the groups are to see each number of them. A
/// worker that takes longer than `within` for one answer, or to end, fails
/// the sitting.
pub fn drive(
    engines: [String; 2],
    commands: [Vec<String>; 2],
    plan: Vec<Plan>,
    drop_rule: DropRule,
    between: Between,
    within: Duration,
    mut seen: impl FnMut(&Turn) -> Result<(), BenchError>,
) -> Result<Sitting, BenchError> {
    let mut servers = [
        Server::start(&engines[0], &commands[0], within)?,
        Server::start(&engines[1], &commands[1], within)?,
    ];
    for server in &mut servers {
        let line = server.line("ready")?;
        if line != "ready" {
            return Err(BenchError::Check(format!(
                "the worker of {} began with {line:?}",
                server.engine
            )));
        }
    }
    let state = root_of_both(&mut servers, "the start")?;
    let (mut turns, mut answers) = (Vec::new(), Vec::new());
    for phase in &plan {
        if is_read(&phase.phase) {
            let first = answers_of_both(&mut servers, &phase.phase)?;
            answers.push((phase.phase.clone(), first));
        }
        for group in 0..phase.groups {
            if between.steps > 0 && is_read(&phase.phase) {
                for server in &mut servers {
                    let flush = if between.unflushed { "no" } else { FLUSH };
                    let Between { steps, reads, .. } = between;
                    server.ask::<u64>(&format!("{BETWEEN} {steps} {reads} {flush}"))?;
                }
            }
            for (place, engine) in order(group).into_iter().enumerate() {
                let mut turn = servers[engine].turn(&phase.phase, phase.units)?;
                if turn.engine != engines[engine] {
                    let found = turn.engine;
                    return Err(BenchError::Check(format!(
                        "the worker of {} is of {found}",
                        engines[engine]
                    )));
                }
                (turn.group, turn.place) = (group, place);
                seen(&turn)?;
                turns.push(turn);
            }
        }
        // The state its last group was read in is not that of the first.
        if is_beside(&phase.phase) || between.steps > 0 && is_read(&phase.phase) {
            answers_of_both(&mut servers, &phase.phase)?;
        }
        // Both engines wrote the same, in the turns or between them.
        root_of_both(&mut servers, &phase.phase)?;
    }
    for server in servers {
        server.end()?;
    }
    Ok(Sitting {
        engines,
        plan,
        drop_rule,
        between,
        asked: String::new(),
        state,
        answers,
        turns,
    })
}

/// A median of ratios and its 95% interval.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Estimate {
    /// The median of the ratios.
    pub ratio: f64,
    /// The 2.5th percentile of the resampled medians.
    pub low: f64,
    /// The 97.5th.
    pub high: f64,
}

fn median(values: &mut [f64]) -> f64 {
    values.sort_by(f64::total_cmp);
    let middle = values.len() / 2;
    match values.len() % 2 {
        0 => (values[middle - 1] + values[middle]) / 2.0,
        _ => values[middle],
    }
}

impl Estimate {
    /// The estimate of `groups`: whole groups are drawn again, since the
    /// turns of one share its moment. None for no group.
    fn of(reading: Reading, groups: &[Shares]) -> Option<Estimate> {
        if groups.is_empty() {
            return None;
        }
        let ratio = ratio_of(reading, &groups.iter().collect::<Vec<_>>());
        let mut rng = Rng::new(0x9A12);
        let mut medians: Vec<f64> = (0..RESAMPLES)
            .map(|_| {
                let drawn: Vec<&Shares> = (0..groups.len())
                    .map(|_| &groups[rng.below(groups.len() as u64) as usize])
                    .collect();
                ratio_of(reading, &drawn)
            })
            .collect();
        medians.sort_by(f64::total_cmp);
        let at = |share: f64| medians[(share * (RESAMPLES - 1) as f64).round() as usize];
        Some(Estimate {
            ratio,
            low: at(0.025),
            high: at(0.975),
        })
    }

    /// The most the interval reaches from 1.
    fn reach(&self) -> f64 {
        (1.0 - self.low).abs().max((self.high - 1.0).abs())
    }

    /// Whether the whole interval lies more than [`DRIFT`] from 1.
    fn drifted(&self) -> bool {
        self.low > 1.0 + DRIFT || self.high < 1.0 - DRIFT
    }
}

/// Where a paired row stands against the bar. The noise floor of the row
/// ([`PairedRow::floor`]) is taken off every claim.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The ratio is at most the bar's, and the interval's upper bound and
    /// the floor together at most the bar's upper.
    Met,
    /// The interval's lower bound less the floor is above the bar's ratio.
    Missed,
    /// Neither, or too few groups for an interval. The bar is not met.
    NotResolved,
    /// The whole interval of a control lies more than [`DRIFT`] from 1: a
    /// drift or an effect of the order, and no noise. The row says nothing
    /// in this sitting, whatever its ratio.
    Void,
}

impl Verdict {
    /// Where `ratio`, with an interval from `low` to `high`, stands against
    /// `bar`, with the noise floor `floor` taken off every claim.
    pub fn of(bar: Bar, ratio: f64, (low, high): (f64, f64), floor: f64) -> Verdict {
        if ratio <= bar.ratio && high + floor <= bar.upper {
            Verdict::Met
        } else if low - floor > bar.ratio {
            Verdict::Missed
        } else {
            Verdict::NotResolved
        }
    }
}

impl std::fmt::Display for Verdict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Verdict::Met => "met",
            Verdict::Missed => "missed",
            Verdict::NotResolved => "not resolved",
            Verdict::Void => "void: a control drifted",
        })
    }
}

/// The ratios of one group, or with [`Reading::Total`] its two sums.
type Shares = Vec<(f64, f64)>;

/// The ratio over the drawn `groups`.
fn ratio_of(reading: Reading, groups: &[&Shares]) -> f64 {
    let shares = groups.iter().flat_map(|group| group.iter());
    match reading {
        Reading::Paired => {
            median(&mut shares.map(|(over, under)| over / under).collect::<Vec<_>>())
        }
        Reading::Total => {
            let (over, under) = shares.fold((0.0, 0.0), |sum, one| (sum.0 + one.0, sum.1 + one.1));
            over / under
        }
    }
}

/// The fewest groups an interval is read from, and of a row over the counts
/// of files in level 0 the fewest at each count.
pub const LEAST_GROUPS: usize = 6;

/// The counts of files in level 0 that RocksDB goes through: a flush adds
/// one, and the fourth sets off the compaction that takes them all.
pub const LEVEL_0: std::ops::Range<u64> = 0..4;

/// A row of reads at one count of files in RocksDB's level 0.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AtLevel {
    /// The files in level 0.
    pub files: u64,
    /// The groups that were read at that count.
    pub groups: usize,
    /// The medians of the two engines.
    pub values: [f64; 2],
}

impl AtLevel {
    /// The second engine over the first.
    pub fn ratio(&self) -> f64 {
        self.values[1] / self.values[0]
    }
}

/// The groups of one count of files, each with the values of both engines.
type OfLevel = Vec<[f64; 2]>;

/// The medians of both engines over the drawn groups of a count.
fn medians(groups: &[[f64; 2]]) -> [f64; 2] {
    [0, 1].map(|engine| median(&mut groups.iter().map(|group| group[engine]).collect::<Vec<_>>()))
}

/// The mean of the second engine's medians at the four counts over the mean
/// of the first's.
fn over_levels(medians: &[[f64; 2]]) -> f64 {
    let sum = |engine: usize| medians.iter().map(|one| one[engine]).sum::<f64>();
    sum(1) / sum(0)
}

/// The estimate `of` the groups of each count, with its interval from
/// drawing the groups of each count again.
fn estimate_over_levels<T: Copy>(levels: &[Vec<T>], of: impl Fn(&[Vec<T>]) -> f64) -> Estimate {
    let mut rng = Rng::new(0x9A13);
    let mut drawn: Vec<f64> = (0..RESAMPLES)
        .map(|_| {
            let mut again = |groups: &Vec<T>| -> Vec<T> {
                (0..groups.len())
                    .map(|_| groups[rng.below(groups.len() as u64) as usize])
                    .collect()
            };
            of(&levels.iter().map(&mut again).collect::<Vec<_>>())
        })
        .collect();
    drawn.sort_by(f64::total_cmp);
    let at = |share: f64| drawn[(share * (RESAMPLES - 1) as f64).round() as usize];
    Estimate {
        ratio: of(levels),
        low: at(0.025),
        high: at(0.975),
    }
}

/// The ratio over the mean of the counts.
fn ratio_over_levels(levels: &[OfLevel]) -> f64 {
    over_levels(
        &levels
            .iter()
            .map(|groups| medians(groups))
            .collect::<Vec<_>>(),
    )
}

/// The median of a control in which each count weighs the same, as it does in
/// the ratio, however many groups it has.
fn control_over_levels(levels: &[Vec<f64>]) -> f64 {
    let mut weighed: Vec<(f64, f64)> = (levels.iter())
        .flat_map(|groups| {
            let weight = 1.0 / (levels.len() * groups.len()) as f64;
            groups.iter().map(move |value| (*value, weight))
        })
        .collect();
    weighed.sort_by(|one, other| one.0.total_cmp(&other.0));
    // The first value at which the weights reach `half`, a hair apart: the
    // two differ only where the half falls between two values.
    let at = |half: f64| {
        let mut sum = 0.0;
        let reached = |one: &&(f64, f64)| {
            sum += one.1;
            sum >= half
        };
        weighed.iter().find(reached).map_or(f64::NAN, |one| one.0)
    };
    (at(0.5 - 1e-9) + at(0.5 + 1e-9)) / 2.0
}

/// One row of a sitting.
#[derive(Clone, Debug, PartialEq)]
pub struct PairedRow {
    /// The phase.
    pub phase: String,
    /// The measure ([`MEASURES`]).
    pub measure: &'static str,
    /// The second engine over the first.
    pub ratio: Estimate,
    /// Each engine's two turns of a group, one over the other: the later
    /// over the earlier in one half of the groups, the earlier over the
    /// later in the other.
    pub controls: [Estimate; 2],
    /// The row at each count of files in RocksDB's level 0, for the reads
    /// of a sitting that steps through them; empty for every other row.
    pub levels: Vec<AtLevel>,
    /// Groups read.
    pub groups: usize,
    /// Groups the rule dropped.
    pub dropped: usize,
}

impl PairedRow {
    /// The noise floor: the largest distance from 1 of a bound of the two
    /// controls' intervals.
    pub fn floor(&self) -> f64 {
        self.controls[0].reach().max(self.controls[1].reach())
    }

    /// The bar the row is held to.
    pub fn bar(&self) -> Bar {
        Bar::of(&self.phase, self.measure)
    }

    /// The row against its bar.
    pub fn verdict(&self) -> Verdict {
        let (Estimate { ratio, low, high }, floor) = (self.ratio, self.floor());
        let few = |level: &AtLevel| level.groups < LEAST_GROUPS;
        if self.groups < LEAST_GROUPS || self.levels.iter().any(few) {
            Verdict::NotResolved
        } else if self.controls.iter().any(Estimate::drifted) {
            Verdict::Void
        } else {
            Verdict::of(self.bar(), ratio, (low, high), floor)
        }
    }
}

fn mean(values: &[f64]) -> Option<f64> {
    (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64)
}

fn middle(values: &[f64]) -> Option<f64> {
    (!values.is_empty()).then(|| median(&mut values.to_vec()))
}

/// How the turns of a sitting make one ratio of a measure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reading {
    /// The median of the ratios of turns side by side: for what every turn
    /// has its share of.
    Paired,
    /// One engine's sum over the other's, whole groups resampled: for work
    /// that comes seldom and much at once, as a compaction does, of which a
    /// median tells nothing.
    Total,
}

/// A measure: its name, how it is read, and what it is of one turn.
#[derive(Clone, Copy)]
pub struct Measure {
    /// The name in a table.
    pub name: &'static str,
    /// How the turns make a ratio.
    pub reading: Reading,
    value: fn(&Turn) -> Option<f64>,
}

const fn paired(name: &'static str, value: fn(&Turn) -> Option<f64>) -> Measure {
    Measure {
        name,
        reading: Reading::Paired,
        value,
    }
}

const fn total(name: &'static str, value: fn(&Turn) -> Option<f64>) -> Measure {
    Measure {
        name,
        reading: Reading::Total,
        value,
    }
}

/// `count` of a turn's commits over its blocks, for a turn that has any.
fn a_block(turn: &Turn, count: Option<u64>) -> Option<f64> {
    (turn.blocks > 0).then_some(())?;
    Some(count? as f64 / turn.blocks as f64)
}

/// What a turn is read for. The whole block is the sum of its applies and
/// its commit, block by block.
pub const MEASURES: &[Measure] = &[
    paired("wall median", |turn| middle(&turn.unit_us)),
    paired("wall mean", |turn| mean(&turn.unit_us)),
    paired("cycles", |turn| {
        Some(turn.cycles? as f64 / turn.units as f64)
    }),
    paired("instructions", |turn| {
        Some(turn.instructions? as f64 / turn.units as f64)
    }),
    // No row where the state is in memory: no byte is read there.
    paired(BYTES_READ, |turn| {
        Some(turn.read_bytes? as f64 / turn.units as f64)
    }),
    // Of reads beside a writer, whose times are kept in their order.
    paired("wall 99th percentile", |turn| {
        turn.beside.as_ref()?;
        (turn.unit_us.get(turn.unit_us.len() * 99 / 100)).copied()
    }),
    paired("commit wall median", |turn| middle(&turn.commit_us)),
    paired("commit cycles", |turn| a_block(turn, turn.commit_cycles)),
    paired("commit instructions", |turn| {
        a_block(turn, turn.commit_instructions)
    }),
    paired("whole block wall median", |turn| {
        if let Some(beside) = &turn.beside {
            return middle(&beside.block_us);
        }
        (turn.blocks > 0).then_some(())?;
        let applied = turn.units as f64 / turn.blocks as f64;
        let blocks = turn.unit_us.iter().zip(&turn.commit_us);
        middle(
            &blocks
                .map(|(unit, commit)| unit * applied + commit)
                .collect::<Vec<_>>(),
        )
    }),
    paired("whole block cycles", |turn| {
        a_block(turn, Some(turn.cycles? + turn.commit_cycles?))
    }),
    paired("whole block instructions", |turn| {
        a_block(turn, Some(turn.instructions? + turn.commit_instructions?))
    }),
    total("CPU of every thread", |turn| {
        // Beside a writer the faster engine makes more reads, and uses more.
        // Over cold reads no other thread's CPU is measured.
        (turn.beside.is_none() && turn.cold.is_none()).then_some(())?;
        Some(turn.thread_cpu_us? + turn.background_cpu_us)
    }),
    // Of an aged state that is written on between the groups, so over whole
    // cycles of what an engine's files grow and shrink by.
    paired("size on disk", |turn| Some(turn.size_bytes as f64)),
    total("bytes logged", |turn| {
        (turn.blocks > 0).then_some(turn.logged_bytes as f64)
    }),
    total("physical bytes", |turn| {
        (turn.blocks > 0).then_some(turn.physical_bytes as f64)
    }),
];

impl Sitting {
    /// `self` with the groups of `other` behind its own: a row that was not
    /// resolved is sat once more at the same size, and the two are read
    /// together. Refused where the two were not asked for the same, and
    /// where one does not say what it was asked or which state it was of.
    /// A sitting is not its own repeat.
    pub fn pooled(mut self, other: Sitting) -> Result<Sitting, BenchError> {
        let same = self.engines == other.engines
            && self.plan == other.plan
            && self.drop_rule == other.drop_rule
            && self.between == other.between
            && self.asked == other.asked
            && self.state == other.state
            && !self.asked.is_empty()
            && !self.state.is_empty()
            && self.stood() == other.stood()
            && self.answers == other.answers;
        if !same {
            return Err(BenchError::Check(
                "two sittings are pooled only of one state, one plan and one set of options"
                    .to_string(),
            ));
        }
        if self.turns == other.turns {
            return Err(BenchError::Check(
                "a sitting is pooled with another, and not with itself".to_string(),
            ));
        }
        for mut turn in other.turns {
            let plan = self.plan.iter_mut().find(|phase| phase.phase == turn.phase);
            turn.group += plan.map_or(0, |phase| phase.groups);
            self.turns.push(turn);
        }
        for phase in &mut self.plan {
            phase.groups *= 2;
        }
        Ok(self)
    }

    /// Where the state of each engine lay, and the limit of its memory.
    fn stood(&self) -> std::collections::BTreeSet<(&str, Option<&str>, Option<u64>)> {
        (self.turns.iter())
            .map(|turn| {
                let limit = turn.memory.limit;
                (turn.engine.as_str(), turn.file_system.as_deref(), limit)
            })
            .collect()
    }

    /// The most bytes the database of `engine` had at the end of a turn of
    /// `phase`, and the bytes at the end of the last.
    fn sizes(&self, phase: &str, engine: &str) -> Option<(u64, u64)> {
        let sizes = || self.of_engine(phase, engine).map(|turn| turn.size_bytes);
        Some((sizes().max()?, sizes().last()?))
    }

    /// The pages `engine` read in for one unit of `phase`, where it counts.
    fn page_reads(&self, phase: &str, engine: &str) -> Option<f64> {
        let pages: Option<u64> = (self.of_engine(phase, engine))
            .map(|turn| turn.page_reads)
            .sum();
        let units: u64 = self.of_engine(phase, engine).map(|turn| turn.units).sum();
        (units > 0).then(|| pages.map(|pages| pages as f64 / units as f64))?
    }

    /// The most memory that `engine` had at the end of a turn of `phase`, by
    /// what it was.
    fn in_memory(&self, phase: &str, engine: &str) -> Option<String> {
        let most = |of: fn(&InMemory) -> Option<u64>| {
            let bytes = self
                .of_engine(phase, engine)
                .filter_map(|turn| of(&turn.in_memory));
            bytes
                .max()
                .map(|bytes| format!("{:.0} MiB", bytes as f64 / f64::from(1 << 20)))
        };
        let process = most(|memory| memory.process)?;
        let said = |bytes: Option<String>| bytes.unwrap_or("not told".to_string());
        Some(format!(
            "memory: {process} of its own, a cache of at most {} among it, and {} of its files",
            said(most(|memory| memory.cache)),
            said(most(|memory| memory.files)),
        ))
    }

    /// The share of the blocks of `engine` in `phase` that started late.
    fn late(&self, phase: &str, engine: &str) -> f64 {
        let (late, blocks) = (self.of_engine(phase, engine))
            .filter_map(|turn| Some((turn.late?, turn.blocks)))
            .fold((0, 0), |sum, one| (sum.0 + one.0, sum.1 + one.1));
        late as f64 / blocks.max(1) as f64
    }

    /// What the writer beside the reads of a phase did, and what the process
    /// used meanwhile.
    fn writer(&self, phase: &str, engine: &str) -> Option<String> {
        let (mut reads, mut reading_us, mut cpu_us) = (0, 0.0, 0.0);
        for turn in self.of_engine(phase, engine) {
            let beside = turn.beside.as_ref()?;
            reads += turn.units;
            reading_us += beside.reading_us;
            cpu_us += beside.process_cpu_us;
        }
        (reading_us > 0.0).then(|| {
            format!(
                "beside commits: {:.0} reads a second, {:.1}% of a CPU for every thread, \
                 {:.1}% of the blocks started late",
                reads as f64 / reading_us * 1e6,
                cpu_us / reading_us * 100.0,
                self.late(phase, engine) * 100.0
            )
        })
    }

    /// What the openings of a phase of cold reads took of `engine`, which
    /// no row is of, and what its other threads read while a read ran.
    fn openings(&self, phase: &str, engine: &str) -> Option<String> {
        let turns: Vec<(&Turn, &Cold)> = (self.of_engine(phase, engine))
            .filter_map(|turn| Some((turn, turn.cold.as_ref()?)))
            .collect();
        let reads = turns.iter().map(|(turn, _)| turn.units).sum::<u64>().max(1) as f64;
        let sum = |of: &dyn Fn(&Turn, &Cold) -> Option<u64>| -> Option<f64> {
            let all: Option<u64> = turns.iter().map(|(turn, cold)| of(turn, cold)).sum();
            Some(all? as f64 / reads)
        };
        let bytes = sum(&|_, cold| Some(cold.open_bytes))?;
        let own = sum(&|_, cold| Some(cold.read_bytes.iter().sum()))?;
        let all = sum(&|turn, _| turn.reads.process_bytes)?;
        let took: Vec<f64> = (turns.iter())
            .flat_map(|(_, cold)| cold.open_us.iter().copied())
            .collect();
        Some(format!(
            "not scored: an opening took {:.1} ms, {:.1} KB read and {} instructions; other \
             threads read {:.1} KB while a read ran",
            middle(&took)? / 1e3,
            bytes / 1e3,
            sum(&|_, cold| cold.open_instructions).map_or(
                "no count of".to_string(),
                |count| format!("{:.2} M", count / 1e6)
            ),
            (all - own) / 1e3,
        ))
    }

    /// The groups of `phase` in which a turn of `engine` was past the rule.
    /// A group in which both were counts for both.
    pub fn dropped_for(&self, phase: &str, engine: &str) -> usize {
        let past: std::collections::BTreeSet<usize> = (self.of_engine(phase, engine))
            .filter(|turn| self.drop_rule.drops(turn))
            .map(|turn| turn.group)
            .collect();
        past.len()
    }

    /// The turns of `phase` by group, the groups the rule drops left out,
    /// and how many it drops.
    fn groups(&self, phase: &str) -> (Vec<Vec<&Turn>>, usize) {
        let mut groups: Vec<Vec<&Turn>> = Vec::new();
        for turn in self.turns.iter().filter(|turn| turn.phase == phase) {
            if turn.group >= groups.len() {
                groups.resize(turn.group + 1, Vec::new());
            }
            groups[turn.group].push(turn);
        }
        let all = groups.len();
        groups.retain(|group| !group.iter().any(|turn| self.drop_rule.drops(turn)));
        let dropped = all - groups.len();
        (groups, dropped)
    }

    /// The row of `measure` in `phase`, or none where a turn lacks it.
    pub fn row(&self, phase: &str, measure: &Measure) -> Option<PairedRow> {
        let (groups, dropped) = self.groups(phase);
        let mut ratios = Vec::new();
        let mut controls = [Vec::new(), Vec::new()];
        let mut by_level: Vec<OfLevel> = LEVEL_0.map(|_| Vec::new()).collect();
        let mut controls_by_level = [0, 1].map(|_| vec![Vec::new(); by_level.len()]);
        for group in &groups {
            let mut of_engine = [Vec::new(), Vec::new()];
            for turn in group {
                let engine = self.engines.iter().position(|name| *name == turn.engine)?;
                of_engine[engine].push((measure.value)(turn).filter(|value| *value > 0.0)?);
            }
            let [first, second] = of_engine;
            if first.len() != 2 || second.len() != 2 {
                return None;
            }
            // The order is a palindrome: each engine's n-th turn stands
            // beside the other's n-th.
            ratios.push(vec![(second[0], first[0]), (second[1], first[1])]);
            let swapped = usize::from(swapped(group[0].group));
            controls[0].push(vec![(first[1 - swapped], first[swapped])]);
            controls[1].push(vec![(second[1 - swapped], second[swapped])]);
            // Only RocksDB has levels. Where it flushed between its two turns,
            // beside a writer, each pair of turns is of its own count, and the
            // controls are of the first.
            let files: Vec<usize> = (group.iter())
                .filter_map(|turn| Some(*turn.levels.as_ref()?.first()? as usize))
                .collect();
            let [before, after] = files[..] else { continue };
            let pairs = [[first[0], second[0]], [first[1], second[1]]];
            let of_group = [0, 1].map(|engine| (pairs[0][engine] + pairs[1][engine]) / 2.0);
            let seen = match before == after {
                true => vec![(before, of_group)],
                false => vec![(before, pairs[0]), (after, pairs[1])],
            };
            for (files, values) in seen {
                if let Some(of_level) = by_level.get_mut(files) {
                    of_level.push(values);
                }
            }
            for (control, of_level) in controls.iter().zip(&mut controls_by_level) {
                if let (Some(of_level), Some([(over, under)])) =
                    (of_level.get_mut(before), control.last().map(Vec::as_slice))
                {
                    of_level.push(over / under);
                }
            }
        }
        // The verdict of such a sitting is against the mean of the counts,
        // so without a group at one of them there is no row, nor without a
        // control there.
        let stepped = self.between.steps > 0 && is_read(phase);
        let missing = by_level.iter().any(Vec::is_empty)
            || controls_by_level.iter().flatten().any(Vec::is_empty);
        if stepped && missing {
            return None;
        }
        let ratio = match stepped {
            true => estimate_over_levels(&by_level, ratio_over_levels),
            false => Estimate::of(measure.reading, &ratios)?,
        };
        let control = |engine: usize| match stepped {
            true => Some(estimate_over_levels(
                &controls_by_level[engine],
                control_over_levels,
            )),
            false => Estimate::of(measure.reading, &controls[engine]),
        };
        let levels = LEVEL_0
            .zip(&by_level)
            .filter(|_| stepped)
            .map(|(files, of_level)| AtLevel {
                files,
                groups: of_level.len(),
                values: medians(of_level),
            })
            .collect();
        Some(PairedRow {
            phase: phase.to_string(),
            measure: measure.name,
            ratio,
            levels,
            controls: [control(0)?, control(1)?],
            groups: groups.len(),
            dropped,
        })
    }

    /// Every row of every phase.
    pub fn rows(&self) -> Vec<PairedRow> {
        let phases = self.plan.iter().map(|phase| phase.phase.as_str());
        phases
            .flat_map(|phase| MEASURES.iter().filter_map(move |one| self.row(phase, one)))
            .collect()
    }

    /// The turns of `engine` in `phase`.
    fn of_engine<'a>(&'a self, phase: &'a str, engine: &'a str) -> impl Iterator<Item = &'a Turn> {
        (self.turns.iter()).filter(move |turn| turn.engine == engine && turn.phase == phase)
    }

    /// The storage reads the kernel counted for the cgroup of `engine`, and
    /// their bytes, for one transition or read of `phase`; none where it
    /// counts none.
    pub fn storage_reads(&self, phase: &str, engine: &str) -> Option<(f64, f64)> {
        let of_turns = || self.of_engine(phase, engine);
        let reads: Option<u64> = of_turns().map(|turn| turn.reads.device_reads).sum();
        let bytes: Option<u64> = of_turns().map(|turn| turn.reads.device_bytes).sum();
        let units: u64 = of_turns().map(|turn| turn.units).sum();
        let a_unit = |count: u64| count as f64 / units as f64;
        (units > 0).then(|| Some((a_unit(reads?), a_unit(bytes?))))?
    }

    /// The CPU the process of `engine` used before its turns of `phase`, over
    /// the time it stood there: what escaped the wait at a turn's end.
    pub fn leaked(&self, phase: &str, engine: &str) -> f64 {
        let of_engine = || self.of_engine(phase, engine);
        let stood: f64 = of_engine().map(|turn| turn.between_us).sum();
        of_engine().map(|turn| turn.cpu_between_us).sum::<f64>() / stood.max(1.0)
    }
}

/// The rows of `sitting`, a line each, with what the machine was doing.
pub fn table(sitting: &Sitting) -> String {
    table_of(sitting, &|_| true, &|_| true)
}

/// [`table`] with the rows of the measures that `shown` holds for: a
/// sitting that is not scored on a measure does not print it, or prints it
/// without a verdict, where `scored` does not hold.
pub fn table_of(
    sitting: &Sitting,
    shown: &dyn Fn(&str) -> bool,
    scored: &dyn Fn(&str) -> bool,
) -> String {
    use std::fmt::Write as _;
    let [first, second] = &sitting.engines;
    let mut out = format!(
        "{second} over {first}; 95% intervals; before each group of reads {} steps, {} and {} \
         warm-up reads; drop rule {:?}\n",
        sitting.between.steps,
        if sitting.between.unflushed {
            "no flush"
        } else {
            "a flush"
        },
        sitting.between.reads,
        sitting.drop_rule
    );
    for phase in &sitting.plan {
        for engine in &sitting.engines {
            let share = sitting.leaked(&phase.phase, engine) * 100.0;
            let reads = sitting.storage_reads(&phase.phase, engine);
            let _ = writeln!(
                out,
                "{:<18} {engine:<9} {} storage reads a unit, {share:.2}% of a CPU between turns, \
                 {} groups dropped for it",
                phase.phase,
                reads.map_or("no count of".to_string(), |(reads, bytes)| {
                    format!("{:.1} KB in {reads:.3}", bytes / 1e3)
                }),
                sitting.dropped_for(&phase.phase, engine),
            );
            if let Some((most, last)) = sitting.sizes(&phase.phase, engine) {
                let pages = sitting.page_reads(&phase.phase, engine);
                let _ = writeln!(
                    out,
                    "{:<18} {engine:<9} {:.1} MB at the end, {:.1} MB at most; {} pages read a unit",
                    "",
                    last as f64 / 1e6,
                    most as f64 / 1e6,
                    pages.map_or("no count of".to_string(), |pages| format!("{pages:.3}")),
                );
            }
            if let Some(said) = sitting.in_memory(&phase.phase, engine) {
                let _ = writeln!(out, "{:<18} {engine:<9} {said}", "");
            }
            let beside = sitting.writer(&phase.phase, engine);
            let mut paced = sitting.of_engine(&phase.phase, engine);
            let late = (beside.is_none() && paced.any(|turn| turn.late.is_some())).then(|| {
                let late = sitting.late(&phase.phase, engine) * 100.0;
                format!("each block at its time: {late:.1}% started late")
            });
            let said = [sitting.openings(&phase.phase, engine), beside, late];
            for said in said.into_iter().flatten() {
                let _ = writeln!(out, "{:<18} {engine:<9} {said}", "");
            }
        }
    }
    for engine in &sitting.engines {
        let of_engine = || sitting.turns.iter().filter(|turn| turn.engine == *engine);
        let most = |read: fn(&CgroupMemory) -> Option<u64>| {
            let most = of_engine().filter_map(|turn| read(&turn.memory)).max();
            most.map_or("not read".to_string(), |bytes| {
                format!("{:.0} MiB", bytes as f64 / f64::from(1 << 20))
            })
        };
        let state = match of_engine().find_map(|turn| turn.file_system.as_deref()) {
            Some("tmpfs") => "state in memory (tmpfs)".to_string(),
            Some(other) => format!("state on disk ({other})"),
            None => "file system not read".to_string(),
        };
        let size = of_engine().map(|turn| turn.size_bytes).max();
        let limit = of_engine().filter_map(|turn| turn.memory.limit).max();
        let over = (size.zip(limit)).map(|(size, limit)| size as f64 / limit as f64);
        let _ = writeln!(
            out,
            "{engine}: {state}; memory: most held {}, peak {}, limit {}{}",
            most(|memory| memory.held),
            most(|memory| memory.peak),
            most(|memory| memory.limit),
            over.map_or(String::new(), |over| {
                format!(", the database {over:.2} times that")
            }),
        );
    }
    let strain = |read: fn(&Strain) -> Option<f64>| {
        let mut seen: Vec<f64> = (sitting.turns.iter())
            .filter_map(|turn| read(&turn.strain))
            .collect();
        seen.sort_by(f64::total_cmp);
        match (seen.first(), seen.last()) {
            (Some(least), Some(most)) => {
                format!("{least:.3} / {:.3} / {most:.3}", seen[seen.len() / 2])
            }
            _ => "not read".to_string(),
        }
    };
    let _ = writeln!(
        out,
        "least / middle / most of a turn: load a CPU {}, CPU pressure {}, I/O pressure {}, steal {}",
        strain(|one| one.load_per_cpu),
        strain(|one| one.cpu_pressure),
        strain(|one| one.io_pressure),
        strain(|one| one.steal),
    );
    let _ = writeln!(
        out,
        "{:<18} {:<25} {:>6} {:>15} {:>15} {:>15} {:>6} {:>7} {:>5} verdict",
        "phase", "measure", "ratio", "interval", first, second, "floor", "groups", "bar"
    );
    let interval = |one: &Estimate| format!("{:.3} to {:.3}", one.low, one.high);
    let rows = sitting.rows();
    for phase in &sitting.plan {
        let (groups, dropped) = sitting.groups(&phase.phase);
        let files: std::collections::BTreeSet<u64> = (groups.iter().flatten())
            .filter_map(|turn| turn.levels.as_ref()?.first().copied())
            .collect();
        let stepped = sitting.between.steps > 0 && is_read(&phase.phase);
        if !files.is_empty() {
            let _ = writeln!(
                out,
                "{:<18} files in level 0 of {first}: {files:?}",
                phase.phase
            );
        }
        if stepped && !groups.is_empty() && !rows.iter().any(|row| row.phase == phase.phase) {
            let _ = writeln!(
                out,
                "{:<18} no row: not read at every count of files in level 0, or at one \
                 without a control",
                phase.phase
            );
        }
        if groups.is_empty() {
            let _ = writeln!(
                out,
                "{:<18} no row: the rule dropped all {dropped} groups",
                phase.phase
            );
        }
    }
    for row in rows.into_iter().filter(|row| shown(row.measure)) {
        let late = (sitting.engines.iter())
            .find(|engine| sitting.late(&row.phase, engine) > LATE_ALLOWED)
            .map(|engine| format!("no verdict: {engine} did not hold the pace"));
        let _ = writeln!(
            out,
            "{:<18} {:<25} {:>6.3} {:>15} {:>15} {:>15} {:>6.3} {:>3} -{:<2} {:>5} {}",
            row.phase,
            row.measure,
            row.ratio.ratio,
            interval(&row.ratio),
            interval(&row.controls[0]),
            interval(&row.controls[1]),
            row.floor(),
            row.groups,
            row.dropped,
            row.bar().ratio,
            match scored(row.measure) {
                true => late.unwrap_or_else(|| row.verdict().to_string()),
                false => "not scored".to_string(),
            },
        );
        if !row.levels.is_empty() {
            let at = |level: &AtLevel| {
                let [first, second] = level.values;
                format!(
                    "{} files {:.3} ({first:.1} / {second:.1})",
                    level.files,
                    level.ratio()
                )
            };
            let _ = writeln!(
                out,
                "{:<18} level 0 of {first}: {}",
                "",
                row.levels.iter().map(at).collect::<Vec<_>>().join(", ")
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sitting of `groups` groups in which a unit takes RocksDB 100 µs and
    /// LigninDB `ratio` times that, each turn times what `noise` gives for
    /// its number.
    fn sitting(groups: usize, ratio: f64, noise: impl Fn(usize) -> f64) -> Sitting {
        let engines = ["rocksdb".to_string(), "lignindb".to_string()];
        let mut turns = Vec::new();
        for group in 0..groups {
            for (place, engine) in order(group).into_iter().enumerate() {
                let us = 100.0 * [1.0, ratio][engine] * noise(turns.len());
                turns.push(Turn {
                    engine: engines[engine].clone(),
                    phase: "create".to_string(),
                    group,
                    place,
                    units: 20,
                    blocks: 1,
                    unit_us: vec![us],
                    commit_us: vec![us * 5.0],
                    cycles: Some(us as u64 * 1_000),
                    process_cpu_us: us,
                    ..Turn::default()
                });
            }
        }
        Sitting {
            engines,
            plan: vec![Plan {
                phase: "create".to_string(),
                units: 20,
                groups,
            }],
            drop_rule: DropRule::default(),
            between: Between::default(),
            asked: "options".to_string(),
            state: "root".to_string(),
            answers: Vec::new(),
            turns,
        }
    }

    fn wall(sitting: &Sitting) -> PairedRow {
        sitting.row("create", &MEASURES[0]).unwrap()
    }

    #[test]
    fn a_row_stands_where_its_interval_and_its_controls_put_it() {
        // Up to 2% a turn, in no step with the order of the turns.
        let small = |turn: usize| 1.0 + Rng::new(turn as u64).below(1_000) as f64 / 50_000.0;
        for (ratio, verdict, printed) in [
            (0.5, Verdict::Met, "met"),
            (1.0, Verdict::Met, "met"),
            (1.1, Verdict::NotResolved, "not resolved"),
            (2.0, Verdict::Missed, "missed"),
        ] {
            let row = wall(&sitting(12, ratio, small));
            assert_eq!(row.verdict(), verdict, "{row:?}");
            assert_eq!(row.verdict().to_string(), printed);
            assert!((row.ratio.ratio / ratio - 1.0).abs() < 0.03, "{row:?}");
        }
        // Every bound of the rule, on each side of it.
        let of =
            |ratio: f64, low: f64, high: f64| Verdict::of(Bar::READ, ratio, (low, high), 0.125);
        assert_eq!(of(0.5, 0.25, 0.475), Verdict::Met);
        assert_eq!(of(0.51, 0.25, 0.475), Verdict::NotResolved);
        assert_eq!(of(0.5, 0.25, 0.48), Verdict::NotResolved);
        assert_eq!(of(0.75, 0.625, 1.0), Verdict::NotResolved);
        assert_eq!(of(0.75, 0.65, 1.0), Verdict::Missed);
        // The bound of a control further from 1 is the floor, on either
        // side; a quiet control beside 1 is a floor, and one that drifted
        // voids a row that is met.
        let of = |control: (f64, f64)| {
            let mut row = wall(&sitting(12, 0.5, |_| 1.0));
            (row.controls[1].low, row.controls[1].high) = control;
            (row.floor(), row.verdict())
        };
        assert_eq!(of((0.984375, 1.125)), (0.125, Verdict::Met));
        assert_eq!(of((0.875, 1.0)), (0.125, Verdict::Met));
        assert_eq!(of((1.029, 1.05)).1, Verdict::Met);
        assert_eq!(of((1.031, 1.05)).1, Verdict::Void);
        assert_eq!(of((0.9, 0.969)).1, Verdict::Void);
        assert_eq!(Verdict::Void.to_string(), "void: a control drifted");
        // Half the time, and nothing that can be said: too few groups, and
        // controls as wide as the difference.
        let few = wall(&sitting(LEAST_GROUPS - 1, 0.5, small));
        assert_eq!(few.verdict(), Verdict::NotResolved);
        let wild = |turn: usize| 0.4 + Rng::new(1_000 + turn as u64).below(2_600) as f64 / 1_000.0;
        let noisy = wall(&sitting(12, 0.5, wild));
        assert_eq!(noisy.verdict(), Verdict::NotResolved, "{noisy:?}");
    }

    /// A sitting of reads that steps through 0, 1, 2 and 3 files in level 0,
    /// where a read costs RocksDB 100, 120, 140 and 160 and LigninDB 65.
    fn stepped(groups: usize) -> Sitting {
        let mut all = sitting(groups, 1.0, |_| 1.0);
        all.between = Between {
            steps: 1_500,
            reads: 10,
            unflushed: false,
        };
        all.plan[0].phase = "owner_query".to_string();
        for turn in &mut all.turns {
            let files = (turn.group % 4) as u64;
            turn.phase = "owner_query".to_string();
            turn.units = 10;
            let of_rocksdb = turn.engine == "rocksdb";
            turn.levels = of_rocksdb.then(|| vec![files, 0, 4]);
            let each = if of_rocksdb { 100 + 20 * files } else { 65 };
            turn.instructions = Some(each * 10);
        }
        all
    }

    /// The row is against the mean of the four counts, however many groups
    /// each has, and gives each of them.
    #[test]
    fn a_read_is_held_to_the_mean_over_the_files_in_level_0() {
        let instructions = MEASURES.iter().find(|one| one.name == "instructions");
        let row = |all: &Sitting| all.row("owner_query", instructions.unwrap());
        let mut all = stepped(24);
        assert!(!table(&all).contains("of its own"));
        for turn in &mut all.turns {
            turn.in_memory = InMemory {
                cache: Some(32 << 20),
                process: Some((60 + turn.group as u64) << 20),
                files: None,
            };
        }
        let said = "memory: 83 MiB of its own, a cache of at most 32 MiB among it, and not told";
        assert!(table(&all).contains(said), "{}", table(&all));
        let even = row(&all).unwrap();
        assert_eq!(
            (even.ratio.ratio, even.ratio.low, even.ratio.high),
            (0.5, 0.5, 0.5)
        );
        assert_eq!(even.verdict(), Verdict::Met);
        let ratios: Vec<f64> = even.levels.iter().map(AtLevel::ratio).collect();
        assert_eq!(
            ratios,
            [65.0 / 100.0, 65.0 / 120.0, 65.0 / 140.0, 65.0 / 160.0]
        );
        assert!(even.levels.iter().all(|level| level.groups == 6));
        let text = table(&all);
        assert!(
            text.contains("files in level 0 of rocksdb: {0, 1, 2, 3}"),
            "{text}"
        );
        assert!(
            text.contains("0 files 0.650 (100.0 / 65.0), 1 files 0.542"),
            "{text}"
        );
        // Groups that were dropped at one count leave the mean where it is,
        // and too few of them to say anything.
        for turn in all.turns.iter_mut().filter(|turn| turn.group == 7) {
            turn.strain.load_per_cpu = Some(9.0);
        }
        all.drop_rule.load_per_cpu = Some(8.0);
        let fewer = row(&all).unwrap();
        assert_eq!((fewer.ratio.ratio, fewer.levels[3].groups), (0.5, 5));
        assert_eq!(fewer.verdict(), Verdict::NotResolved);
        // A count that was never read at leaves no row, and is said.
        for turn in all.turns.iter_mut().filter(|turn| turn.group % 4 == 3) {
            turn.strain.load_per_cpu = Some(9.0);
        }
        assert_eq!(row(&all), None);
        assert!(table(&all).contains("no row: not read at every count of files"));
    }

    /// RocksDB may flush between its two turns beside a writer: each pair of
    /// turns is then of the count its turn saw.
    #[test]
    fn a_turn_is_of_the_count_of_files_it_saw() {
        let instructions = MEASURES.iter().find(|one| one.name == "instructions");
        let mut all = stepped(28);
        let later = |turn: &Turn| turn.group == 4 && turn.place >= 2;
        for turn in all.turns.iter_mut().filter(|turn| later(turn)) {
            if let Some(levels) = &mut turn.levels {
                levels[0] = 1;
                turn.instructions = Some(1_200);
            }
        }
        let row = all.row("owner_query", instructions.unwrap()).unwrap();
        let of: Vec<_> = (row.levels.iter())
            .map(|level| (level.groups, level.values))
            .collect();
        assert_eq!(of[0], (7, [100.0, 65.0]));
        assert_eq!(of[1], (8, [120.0, 65.0]));
        assert_eq!((row.groups, row.ratio.ratio), (28, 0.5));
        // Where the only turns at a count are the later ones of a group, it
        // has no control, so no floor, and there is no row.
        all.turns.retain(|turn| turn.group % 4 != 1);
        assert_eq!(all.row("owner_query", instructions.unwrap()), None);
    }

    /// Each count weighs the same in a control as in the ratio: the noise at
    /// one that has few groups is in the floor.
    #[test]
    fn the_floor_of_a_read_weighs_each_count_alike() {
        let even = [vec![1.0, 2.0, 4.0], vec![3.0, 5.0, 6.0]];
        assert_eq!(control_over_levels(&even), 3.5);
        assert_eq!(control_over_levels(&[vec![1.0, 3.0, 2.0]]), 2.0);
        // Nine of ten groups are at one count, and are half of the weight.
        let uneven = [vec![1.0; 9], vec![2.0]];
        assert_eq!(control_over_levels(&uneven), 1.5);
        let uneven = [vec![1.0; 30], vec![1.2; 6], vec![1.2; 6], vec![1.2; 6]];
        assert_eq!(control_over_levels(&uneven), 1.2);
        let of = estimate_over_levels(&uneven, control_over_levels);
        assert_eq!((of.low, of.high), (1.2, 1.2));
    }

    /// A phase whose blocks have a time each says how many started late, and
    /// is no verdict where that is more than one in twenty for an engine.
    #[test]
    fn an_engine_that_falls_behind_the_pace_gives_no_verdict() {
        let mut all = sitting(12, 0.5, |_| 1.0);
        assert!(!table(&all).contains("started late"));
        for turn in &mut all.turns {
            (turn.blocks, turn.late) = (10, Some(0));
        }
        all.turns[0].late = Some(10);
        assert_eq!(all.late("create", "rocksdb"), 10.0 / 240.0);
        assert!(table(&all).contains("each block at its time: 4.2% started late"));
        assert!(table(&all).contains(" met"));
        all.turns[3].late = Some(3);
        let text = table(&all);
        assert!(
            text.contains("no verdict: rocksdb did not hold the pace"),
            "{text}"
        );
        assert!(!text.contains(" met"), "{text}");
    }

    /// What the threads beside the reader use is measured around warm reads
    /// and writes alone.
    #[test]
    fn cold_reads_have_no_row_of_the_cpu_of_every_thread() {
        let cpu = MEASURES
            .iter()
            .find(|one| one.name == "CPU of every thread");
        let mut turn = Turn {
            thread_cpu_us: Some(2.0),
            background_cpu_us: 1.0,
            ..Turn::default()
        };
        assert_eq!((cpu.unwrap().value)(&turn), Some(3.0));
        turn.cold = Some(Cold::default());
        assert_eq!((cpu.unwrap().value)(&turn), None);
    }

    #[test]
    fn each_row_is_held_to_the_bar_of_its_kind() {
        for (phase, measure, bar) in [
            ("point_query_proof", "instructions", Bar::POINT_PROOF),
            ("document_proof", "wall median", Bar::POINT_PROOF),
            ("cold_document_proof", "instructions", Bar::POINT_PROOF),
            ("cold_document_proof", BYTES_READ, Bar::READ),
            ("absent_proof", "cycles", Bar::READ),
            ("point_get", "cycles", Bar::READ),
            ("owner_query", "CPU of every thread", Bar::READ),
            ("create", "CPU of every thread", Bar::OTHER),
            ("beside_owner_query", "wall 99th percentile", Bar::READ),
            ("beside_document_proof", "cycles", Bar::POINT_PROOF),
            ("beside_document_proof", "commit wall median", Bar::OTHER),
            ("beside_owner_query", "whole block wall median", Bar::OTHER),
            ("dated_query", "size on disk", Bar::OTHER),
            ("create", "cycles", Bar::OTHER),
            ("churn", "physical bytes", Bar::OTHER),
        ] {
            assert_eq!(Bar::of(phase, measure), bar, "{phase} {measure}");
        }
    }

    /// A load that comes and goes over the sitting multiplies both engines'
    /// turns, and the ratio of turns side by side stays.
    #[test]
    fn a_load_that_drifts_moves_no_ratio() {
        let drift = |turn: usize| 1.0 + turn as f64 / 48.0;
        let row = wall(&sitting(12, 0.8, drift));
        assert!((row.ratio.ratio - 0.8).abs() < 0.01, "{row:?}");
        assert_eq!(row.verdict(), Verdict::Met);
    }

    /// The controls are swapped in half of the groups of each order, and in
    /// no cycle: one of any length up to 24 groups finds as many swapped as
    /// not, within what a draw gives.
    #[test]
    fn the_controls_are_swapped_evenly_and_in_no_cycle() {
        for four in (0..400).step_by(4) {
            assert_ne!(swapped(four), swapped(four + 2));
            assert_ne!(swapped(four + 1), swapped(four + 3));
        }
        for cycle in 1..=24 {
            for start in 0..cycle {
                let of_cycle: Vec<bool> = (start..2_400).step_by(cycle).map(swapped).collect();
                let share =
                    of_cycle.iter().filter(|one| **one).count() as f64 / of_cycle.len() as f64;
                assert!(
                    (0.3..=0.7).contains(&share),
                    "{cycle} from {start}: {share}"
                );
            }
        }
    }

    #[test]
    fn a_group_is_dropped_whole_by_the_machine_and_never_by_its_result() {
        let mut all = sitting(12, 0.8, |_| 1.0);
        all.drop_rule = DropRule {
            load_per_cpu: Some(2.0),
            steal: Some(0.1),
            warm: false,
        };
        // A wild result under no strain stays.
        all.turns[0].unit_us = vec![1e9];
        all.turns[5].strain.load_per_cpu = Some(2.1);
        all.turns[9].strain.steal = Some(0.2);
        all.turns[13].strain.load_per_cpu = Some(2.0);
        let row = wall(&all);
        assert_eq!((row.groups, row.dropped), (10, 2));
        assert!(table(&all).contains(" 10 -2 "), "{}", table(&all));
        assert!(!table(&all).contains("no row"));
        // A phase with nothing left says so.
        all.drop_rule.load_per_cpu = Some(-1.0);
        all.turns
            .iter_mut()
            .for_each(|turn| turn.strain.load_per_cpu = Some(0.0));
        let said = "no row: the rule dropped all 12 groups";
        assert!(table(&all).contains(said), "{}", table(&all));
    }

    /// A compaction in one turn of twelve groups is most of what RocksDB
    /// wrote: the sums hold it, and a median would not.
    #[test]
    fn work_that_comes_seldom_is_read_from_the_sums() {
        let mut all = sitting(12, 1.0, |_| 1.0);
        for turn in &mut all.turns {
            turn.physical_bytes = 100;
        }
        let rocksdb = (all.turns.iter_mut()).find(|turn| turn.engine == "rocksdb");
        rocksdb.unwrap().physical_bytes = 2_500;
        let physical = MEASURES.iter().find(|one| one.name == "physical bytes");
        let row = all.row("create", physical.unwrap()).unwrap();
        assert_eq!(row.ratio.ratio, 0.5);
        assert!(row.ratio.low < 0.5 && row.ratio.high == 1.0, "{row:?}");
        // What one turn decides is not resolved.
        assert_eq!(row.verdict(), Verdict::NotResolved);
    }

    /// Where the state is claimed to be in memory a turn that read storage,
    /// or cannot show that it did not, takes its group with it, and the
    /// table says for which engine.
    #[test]
    fn a_claim_of_a_warm_state_drops_the_groups_that_do_not_hold_it() {
        let mut all = sitting(12, 0.5, |_| 1.0);
        for turn in &mut all.turns {
            turn.reads.device_reads = Some(1);
            turn.file_system = Some("tmpfs".to_string());
            turn.memory = CgroupMemory {
                limit: Some(1_000),
                peak: Some(900),
                held: Some(500),
            };
        }
        let left = |all: &Sitting| {
            let of = |engine| all.dropped_for("create", engine);
            (wall(all).groups, of("rocksdb"), of("lignindb"))
        };
        // One read in 20 transitions is what is allowed; without the claim
        // nothing is asked.
        all.drop_rule.warm = true;
        assert_eq!(left(&all), (12, 0, 0));
        all.turns[0].reads.device_reads = Some(2);
        all.turns[5].reads.device_reads = None;
        // Turn 9 is LigninDB's, of the third group.
        assert_eq!(all.turns[9].engine, "lignindb");
        all.turns[9].memory.peak = Some(901);
        assert_eq!(left(&all), (9, 2, 1));
        all.drop_rule.warm = false;
        assert_eq!(left(&all), (12, 0, 0));
        assert!(table(&all).contains("state in memory (tmpfs); memory: most held 0 MiB"));
        // On disk the peak has file cache in it, and what is held counts.
        all.drop_rule.warm = true;
        for turn in &mut all.turns {
            turn.file_system = Some("xfs".to_string());
        }
        assert_eq!(left(&all), (10, 2, 0));
        all.turns[9].memory.held = None;
        assert_eq!(left(&all), (9, 2, 1));
        assert!(table(&all).contains("state on disk (xfs)"));
        let allowed = [
            "point_get",
            "point_query_proof",
            "references_proof",
            "update",
            "absent_query",
            "document_proof",
            "keys_proof",
            "owner_query",
            "range_proof",
            "dated_query",
        ];
        assert_eq!(
            allowed.map(storage_reads_allowed),
            [0.001, 0.01, 0.3, 0.05, 0.001, 0.01, 0.2, 0.1, 0.05, 0.4]
        );
    }

    /// Two sittings of six groups are read as one of twelve, each group
    /// with its own turns, and only where they were asked for the same.
    /// `--measures` takes names with commas between them.
    #[test]
    fn no_name_of_a_measure_has_a_comma() {
        assert!(MEASURES.iter().all(|measure| !measure.name.contains(',')));
    }

    #[test]
    fn two_sittings_of_one_plan_are_pooled() {
        let (first, second) = (sitting(6, 0.5, |_| 1.0), sitting(6, 0.7, |_| 1.0));
        let both = first.clone().pooled(second).unwrap();
        let row = wall(&both);
        assert_eq!(row.groups, 12);
        assert!((row.ratio.ratio - 0.6).abs() < 1e-9, "{row:?}");
        assert_eq!(both.plan[0].groups, 12);
        // Of another state, of other options, and of another plan.
        for other in 0..4 {
            let mut unlike = sitting(if other == 2 { 5 } else { 6 }, 0.5, |_| 1.0);
            if other == 0 {
                let answers = Answers {
                    root_hash: "ff".to_string(),
                    ..Answers::default()
                };
                unlike.answers = vec![("create".to_string(), answers)];
            }
            if other == 1 {
                unlike.asked = "other".to_string();
            }
            if other == 3 {
                unlike.state = "other".to_string();
            }
            assert!(first.clone().pooled(unlike).is_err(), "{other}");
        }
        // Of two that say nothing, nobody knows that they are alike.
        for no_state in [true, false] {
            let mut silent = first.clone();
            match no_state {
                true => silent.state.clear(),
                false => silent.asked.clear(),
            }
            assert!(silent.clone().pooled(silent).is_err());
        }
        // Of one with another limit of memory, and of one with itself.
        let mut limited = sitting(6, 0.5, |_| 2.0);
        limited.turns[0].memory.limit = Some(1 << 28);
        assert!(first.clone().pooled(limited).is_err());
        let refused = first.clone().pooled(first.clone()).unwrap_err();
        assert!(refused.to_string().contains("not with itself"));
        let refused = first.pooled(sitting(5, 0.5, |_| 1.0)).unwrap_err();
        assert!(refused.to_string().contains("pooled only of one state"));
    }

    #[test]
    fn a_table_gives_sizes_pages_and_the_measures_that_are_asked_for() {
        let mut all = sitting(6, 0.5, |_| 1.0);
        for (at, turn) in all.turns.iter_mut().enumerate() {
            turn.size_bytes = 1_000_000 * (30 - at as u64);
            turn.page_reads = (turn.engine == "lignindb").then_some(5);
        }
        let text = table_of(&all, &|measure| measure == "cycles", &|_| true);
        assert!(
            text.contains("8.0 MB at the end, 30.0 MB at most; no count of pages"),
            "{text}"
        );
        assert!(text.contains("0.250 pages read a unit"), "{text}");
        assert!(
            text.contains(" cycles ") && !text.contains("wall median"),
            "{text}"
        );
    }

    #[test]
    fn the_whole_block_is_its_applies_and_its_commit() {
        let row = |name: &str| {
            let measure = MEASURES.iter().find(|one| one.name == name).unwrap();
            (measure.value)(&sitting(1, 1.0, |_| 1.0).turns[0])
        };
        assert_eq!(row("whole block wall median"), Some(100.0 * 20.0 + 500.0));
        assert_eq!(row("cycles"), Some(5_000.0));
        // Counts that were not taken are no row, not a 0.
        assert_eq!(row("instructions"), None);
        assert_eq!(row("whole block cycles"), None);
    }

    #[test]
    fn what_a_process_ran_between_its_turns_is_a_share_of_that_time() {
        let mut all = sitting(1, 1.0, |_| 1.0);
        assert_eq!(all.storage_reads("create", "rocksdb"), None);
        for turn in &mut all.turns {
            turn.reads.device_reads = Some(50);
            turn.reads.device_bytes = Some(80_000);
            turn.between_us = 1_000.0;
            turn.cpu_between_us = if turn.engine == "lignindb" {
                250.0
            } else {
                0.0
            };
        }
        assert_eq!(all.leaked("create", "rocksdb"), 0.0);
        assert_eq!(all.leaked("create", "lignindb"), 0.25);
        assert_eq!(
            all.storage_reads("create", "lignindb"),
            Some((2.5, 4_000.0))
        );
        assert_eq!(all.storage_reads("churn", "lignindb"), None);
        let said =
            "4.0 KB in 2.500 storage reads a unit, 25.00% of a CPU between turns, 0 groups dropped";
        assert!(table(&all).contains(said), "{}", table(&all));
    }

    #[test]
    fn the_strain_is_read_from_the_systems_files() {
        let text = "some avg10=1.00 avg60=2.00 avg300=3.00 total=4567\nfull avg10=0.00 total=1\n";
        assert_eq!(some_total(text), Some(4_567));
        assert_eq!(some_total("full total=1"), None);
        let stat = "cpu  10 1 5 100 4 0 0 30 7 0\ncpu0 1 1 1 1 1 1 1 1 1 1\n";
        assert_eq!(stolen_of_all(stat), Some((30, 150)));
        assert_eq!(stolen_of_all("cpu 1 2"), None);
        assert_eq!(listed_cpus(stat), Some(1));
        assert_eq!(
            listed_cpus("cpu  1 2\ncpu0 1\ncpu11 1\ncpufreq 1\n"),
            Some(2)
        );
        assert_eq!(listed_cpus(""), None);
        let earlier = Machine {
            at: Instant::now(),
            cpu_waited: Some(100),
            io_waited: None,
            stat: Some((10, 100)),
            cpus: Some(2),
        };
        let later = Machine {
            at: earlier.at + std::time::Duration::from_micros(1_000),
            cpu_waited: Some(600),
            io_waited: Some(5),
            stat: Some((30, 200)),
            cpus: Some(2),
        };
        let strain = later.since(&earlier);
        assert_eq!(strain.cpu_pressure, Some(0.5));
        assert_eq!(strain.io_pressure, None);
        assert_eq!(strain.steal, Some(0.2));
    }

    #[test]
    fn a_worker_that_does_not_serve_is_an_error() {
        let shell = |script: &str| ["sh", "-c", script].map(str::to_string).to_vec();
        let run = |first: &str, second: &str| {
            let plan = vec![parse("create", 20, 1)];
            let engines = ["rocksdb".to_string(), "lignindb".to_string()];
            let commands = [shell(first), shell(second)];
            drive(
                engines,
                commands,
                plan,
                DropRule::default(),
                Between::default(),
                ANSWER_WITHIN,
                |_| Ok(()),
            )
            .unwrap_err()
            .to_string()
        };
        let idle = r#"echo ready; read a; echo '"00"'; cat > /dev/null"#;
        assert_eq!(
            run("exit 0", idle),
            "the worker of rocksdb ended before it answered \"ready\""
        );
        assert_eq!(
            run("echo what", idle),
            "the worker of rocksdb began with \"what\""
        );
        let no = run(idle, "echo ready; read a; echo no");
        assert!(
            no.starts_with("the answer of the worker of lignindb to \"root\", \"no\": "),
            "{no}"
        );
        let other = serde_json::to_string(&Turn::default()).unwrap();
        let other =
            format!("echo ready; read a; echo '\"00\"'; read a; echo '{other}'; cat > /dev/null");
        assert_eq!(run(&other, idle), "the worker of rocksdb is of ");
        assert!(Server::start("rocksdb", &[], ANSWER_WITHIN).is_err());
        // Two engines that answer one read differently are not compared.
        let answers = |results: u64| {
            let one = serde_json::to_string(&Answers {
                results,
                ..Answers::default()
            });
            shell(&format!(
                "echo ready; read a; echo '\"00\"'; read a; echo '{}'; cat > /dev/null",
                one.unwrap()
            ))
        };
        let refused = drive(
            ["rocksdb".to_string(), "lignindb".to_string()],
            [answers(1), answers(2)],
            vec![parse("owner_query", 1, 1)],
            DropRule::default(),
            Between::default(),
            ANSWER_WITHIN,
            |_| Ok(()),
        );
        let refused = refused.unwrap_err().to_string();
        assert!(
            refused.starts_with("owner_query: the engines answer differently"),
            "{refused}"
        );
        // Nor two that begin or end on different states.
        let ending = |start: &str, root: &str| {
            let turn = |engine: &str| {
                serde_json::to_string(&Turn {
                    engine: engine.to_string(),
                    ..Turn::default()
                })
                .unwrap()
            };
            let engine = if root == "aa" { "rocksdb" } else { "lignindb" };
            shell(&format!(
                "echo ready; read a; echo '\"{start}\"'; read a; echo '{0}'; read a; echo '{0}'; \
                 read a; echo '\"{root}\"'; cat > /dev/null",
                turn(engine)
            ))
        };
        for (starts, said) in [
            (
                ["00", "00"],
                "create: the engines have different root hashes, aa and bb",
            ),
            (
                ["00", "11"],
                "the start: the engines have different root hashes, 00 and 11",
            ),
        ] {
            let refused = drive(
                ["rocksdb".to_string(), "lignindb".to_string()],
                [ending(starts[0], "aa"), ending(starts[1], "bb")],
                vec![parse("create", 20, 1)],
                DropRule::default(),
                Between::default(),
                ANSWER_WITHIN,
                |_| Ok(()),
            );
            let refused = refused.unwrap_err().to_string();
            assert!(refused.contains(said), "{refused}");
        }
    }

    /// A worker that writes on after a line that is no answer, one that never
    /// answers and one that does not end: none holds up the driver, which
    /// says what it waited for.
    #[test]
    fn the_driver_waits_for_no_worker_without_end() {
        let shell = |script: &str| ["sh", "-c", script].map(str::to_string).to_vec();
        let run = |within: Duration, first: &str, second: &str| {
            let began = Instant::now();
            let said = drive(
                ["rocksdb".to_string(), "lignindb".to_string()],
                [shell(first), shell(second)],
                Vec::new(),
                DropRule::default(),
                Between::default(),
                within,
                |_| Ok(()),
            )
            .unwrap_err()
            .to_string();
            assert!(began.elapsed() < END_WITHIN / 2, "{said}");
            said
        };
        let idle = r#"echo ready; read a; echo '"00"'; cat > /dev/null"#;
        let noisy = "echo ready; read a; while echo no answer; do :; done";
        let said = run(ANSWER_WITHIN, noisy, idle);
        assert!(
            said.starts_with("the answer of the worker of rocksdb to \"root\", \"no answer\": "),
            "{said}"
        );
        let short = Duration::from_millis(500);
        assert_eq!(
            run(short, "exec sleep 600", idle),
            "the worker of rocksdb did not answer \"ready\" within 500ms"
        );
        assert_eq!(
            run(short, idle, "echo ready; exec sleep 600"),
            "the worker of lignindb did not answer \"root\" within 500ms"
        );
        let stays = r#"echo ready; read a; echo '"00"'; exec sleep 600"#;
        assert_eq!(
            run(short, idle, stays),
            "the worker of lignindb did not end within 500ms of its last turn"
        );
    }

    fn parse(phase: &str, units: u64, groups: usize) -> Plan {
        Plan {
            phase: phase.to_string(),
            units,
            groups,
        }
    }
}
