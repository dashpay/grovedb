//! The soak (VER-09): the reference shape under a sustained load for days,
//! with rolling checkpoints, snapshots held for seconds and for hours, and
//! write-back and the cleaner at their defaults, recording at a fixed
//! interval what the acceptance check ([`check`]) decides "dead space
//! bounded", "no latency drift" and "no leak" by.
//!
//! # What runs
//!
//! One process, one thread, GroveDB on LigninDB in `<dir>/db`, opened with
//! the engine's defaults unless `--set` says otherwise (the keys of
//! `bench/lignindb.rs`, `pace` excepted):
//!
//! 1. **The load**: the contract's set-up, then `documents` documents of
//!    the reference shape, 20 a block, back to back ([`stream`]); none
//!    where the run continues the churn of an earlier soak on the database
//!    it left ([`SoakSettings::continue_after`]).
//! 2. **The churn**, for `duration`: blocks of `creates` creates, as many
//!    deletes of the oldest documents and `updates` replacements, so what
//!    the database holds stays the same size. Blocks are started on a
//!    schedule of `blocks_per_second` (back to back where it is 0); a
//!    block that starts late is not dropped, and how late the blocks are
//!    is recorded. After each block, `reads` gets of live documents on the
//!    latest state, and one get through each open snapshot.
//! 3. **Snapshots**: a short one is opened every `short_every` and closed
//!    after `short_hold`; a long one is opened every `long_every`, the
//!    first at half of it, and closed after `long_hold`. A snapshot reads
//!    documents that were live when it was opened, which the churn deletes
//!    in the meantime, and its root hash is the same at its close as at its
//!    open.
//! 4. **Checkpoints**: one every `checkpoint_every` in
//!    `<dir>/checkpoints/`, the last `checkpoints_kept` kept. The oldest is
//!    opened before it is deleted, and its root hash is the one the
//!    database had when it was made.
//! 5. **Samples** every `sample`, and a **window** every `window`
//!    ([`record`]): the cleaner's accounting of the segments and the value
//!    log (`Db::space`), the files and bytes of each directory, the bytes
//!    allocated for the database and its checkpoints, the process's
//!    resident memory, descriptors and threads, the log held, the pool, the
//!    pins, and every count of the engine (`Db::stats`); and per window
//!    the percentiles of the blocks' and the commits' times and of the
//!    checkpoints' times.
//!
//! **What ends the run.** Its duration, or a file `<dir>/STOP`: both end it
//! as done, and `end.json` then states how many blocks of the churn the
//! database holds ([`End::churn_blocks`]), which is what a soak that
//! continues it is given. An error of GroveDB or of the engine, a turn of
//! the background work that failed, a read that does not find its
//! document, a root hash that is not the one it should be, and more than
//! `max_disk_bytes` allocated: each ends it as failed. Either way the run
//! writes `<dir>/end.json`, and nothing it wrote is removed: a failed run
//! leaves its database as the failure left it.
//!
//! A bound of the check that is broken does not end the run: the check
//! reads the records, at any time ([`check::status`]).

pub mod check;
pub mod cli;
pub mod record;
pub mod stream;

use std::{
    collections::VecDeque,
    fs::{File, OpenOptions},
    io::Write as _,
    ops::Range,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use grovedb::{Element, GroveDb, LigninEngine, Transaction};
use grovedb_version::version::GroveVersion;
use serde::{Deserialize, Serialize};

use self::{
    record::{End, Gauge, Layout, Percentiles, Sample, Window, CHECKPOINTS},
    stream::Churn,
};
use super::{
    engine::EngineSettings,
    lignindb::{no_failure, Pace, Tuning},
    machine::{self, Machine},
    BenchError, STACK_BYTES,
};
use crate::workload::{apply, Op, Outcome, Path as GrovePath};

/// What a soak applies, and how often it records.
#[derive(Clone, Debug, PartialEq)]
pub struct SoakSettings {
    /// The soak's directory: the database, the checkpoints and the records.
    pub dir: PathBuf,
    /// How long the churn runs.
    pub duration: Duration,
    /// The workload's seed.
    pub seed: u64,
    /// The live documents.
    pub documents: u64,
    /// The owners they are spread over.
    pub owners: u64,
    /// Creates a block of the churn, and as many deletes.
    pub creates: u32,
    /// Replacements a block of the churn.
    pub updates: u32,
    /// Gets of the latest state after each block.
    pub reads: u32,
    /// Blocks started a second; 0 applies them back to back.
    pub blocks_per_second: f64,
    /// How often a window is written.
    pub window: Duration,
    /// How often a sample is taken.
    pub sample: Duration,
    /// How often a checkpoint is made.
    pub checkpoint_every: Duration,
    /// How many checkpoints are kept.
    pub checkpoints_kept: usize,
    /// How often a short snapshot is opened, and how long it is held.
    pub short_every: Duration,
    /// See [`Self::short_every`].
    pub short_hold: Duration,
    /// How often the long snapshot is opened, and how long it is held.
    pub long_every: Duration,
    /// See [`Self::long_every`].
    pub long_hold: Duration,
    /// The most bytes the database and its checkpoints may have allocated.
    pub max_disk_bytes: u64,
    /// What the engine is asked beyond its defaults.
    pub engine: EngineSettings,
    /// A label for the machine.
    pub label: Option<String>,
    /// The commit to record; found with `git` when not given.
    pub commit: Option<String>,
    /// Where set, `<dir>/db` holds the database an earlier soak of the same
    /// seed, documents, owners, creates and updates left after this many
    /// blocks of its churn, the count that the earlier soak states
    /// ([`End::churn_blocks`]) and not the sum of its windows' blocks: the
    /// load is not made, the churn goes on from the next block, and before
    /// it the documents at the edges of what is live are read (the oldest
    /// and the newest are there, the one before the oldest, where there is
    /// one, and the next to create are not). It needs a create in a block:
    /// with none, what is live does not move.
    /// The reads do not see another number of owners, another number of
    /// creates a block with the same product of blocks and creates, another
    /// number of replacements, what the bodies hold (only their length) or
    /// the documents between the edges; and the run's reads begin where a
    /// new soak's begin, not where the earlier soak's left off.
    pub continue_after: Option<u64>,
}

const HOUR: Duration = Duration::from_secs(3600);
const GIB: u64 = 1 << 30;

impl SoakSettings {
    /// The seven-day soak of the reference state in `dir`: a million
    /// documents over ten thousand owners, 20 transitions a block (6
    /// creates, 6 deletes, 8 replacements), 12 blocks a second, two reads
    /// a block; a window every 10 minutes, a sample every 10 seconds; a
    /// checkpoint every 10 minutes, three kept; a short snapshot every 10
    /// seconds for 2 seconds, the long one every 6 hours for half an hour; at
    /// most 200 GiB on disk.
    pub fn seven_days(dir: PathBuf) -> Self {
        SoakSettings {
            dir,
            duration: 7 * 24 * HOUR,
            seed: 1,
            documents: 1_000_000,
            owners: 10_000,
            creates: 6,
            updates: 8,
            reads: 2,
            blocks_per_second: 12.0,
            window: Duration::from_secs(600),
            sample: Duration::from_secs(10),
            checkpoint_every: Duration::from_secs(600),
            checkpoints_kept: 3,
            short_every: Duration::from_secs(10),
            short_hold: Duration::from_secs(2),
            long_every: 6 * HOUR,
            long_hold: HOUR / 2,
            max_disk_bytes: 200 * GIB,
            engine: EngineSettings::default(),
            label: None,
            commit: None,
            continue_after: None,
        }
    }

    /// Refuses settings the soak cannot run.
    pub fn check(&self) -> Result<(), BenchError> {
        let refuse = |why: &str| Err(BenchError::Check(format!("soak: {why}")));
        if self.documents == 0 || self.owners == 0 {
            return refuse("--documents and --owners must be above 0");
        }
        if self.creates == 0 && self.updates == 0 {
            return refuse("a block needs a create or a replacement");
        }
        if u64::from(self.creates) >= self.documents {
            // A block's deletes can all come before its creates.
            return refuse("--creates must be below --documents");
        }
        if self.continue_after.is_some() && self.creates == 0 {
            // With no creates the live documents never move, and the edges
            // read before the first block cannot tell one count from another.
            return refuse("--continue-after-blocks needs a create in a block");
        }
        if !(self.blocks_per_second >= 0.0 && self.blocks_per_second.is_finite()) {
            return refuse("--blocks-per-second must be 0 or above");
        }
        let times = [
            self.duration,
            self.window,
            self.sample,
            self.checkpoint_every,
            self.short_every,
            self.short_hold,
            self.long_every,
            self.long_hold,
        ];
        if times.iter().any(Duration::is_zero) {
            return refuse("every duration and interval must be above 0");
        }
        if self.sample > self.window {
            return refuse("a window must hold a sample: --sample at most --window");
        }
        if self.short_hold >= self.short_every || self.long_hold >= self.long_every {
            return refuse(
                "a snapshot is closed before the next opens: --short-hold below --short-every, \
                 --long-hold below --long-every",
            );
        }
        let cycle = self.long_every.as_secs_f64() / self.window.as_secs_f64();
        if (cycle - cycle.round()).abs() > 1e-9 {
            // The check reads a series by its windows' offsets in the cycle.
            return refuse("--long-every-secs must be a whole number of --window-secs");
        }
        if self.checkpoints_kept == 0 {
            return refuse("--checkpoints-kept must be above 0");
        }
        let tuning = Tuning::new(&self.engine)?;
        if tuning.pace != Pace::Free {
            return refuse("the setting pace is the benchmark's; the soak has its own schedule");
        }
        Ok(())
    }
}

/// The settings, the machine and the commit, as `soak.json` holds them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Header {
    /// The commit the binary was built from.
    pub commit: Option<String>,
    /// The machine.
    pub machine: Machine,
    /// When the run started, in seconds since the Unix epoch.
    pub started_at_unix: u64,
    /// How long the load took, in seconds, once it is done.
    pub load_s: Option<f64>,
    /// When the churn started, in seconds since the Unix epoch.
    pub churn_started_at_unix: Option<u64>,
    /// [`SoakSettings::duration`], in seconds.
    pub duration_s: f64,
    /// [`SoakSettings::window`], in seconds.
    pub window_s: f64,
    /// [`SoakSettings::sample`], in seconds.
    pub sample_s: f64,
    /// The rest of the settings.
    pub seed: u64,
    /// See [`SoakSettings::documents`].
    pub documents: u64,
    /// See [`SoakSettings::owners`].
    pub owners: u64,
    /// See [`SoakSettings::creates`].
    pub creates: u32,
    /// See [`SoakSettings::updates`].
    pub updates: u32,
    /// See [`SoakSettings::reads`].
    pub reads: u32,
    /// See [`SoakSettings::blocks_per_second`].
    pub blocks_per_second: f64,
    /// See [`SoakSettings::checkpoint_every`], in seconds.
    pub checkpoint_every_s: f64,
    /// See [`SoakSettings::checkpoints_kept`].
    pub checkpoints_kept: usize,
    /// The short snapshots' interval and hold, in seconds.
    pub short_snapshot_s: (f64, f64),
    /// The long snapshot's interval and hold, in seconds.
    pub long_snapshot_s: (f64, f64),
    /// See [`SoakSettings::max_disk_bytes`].
    pub max_disk_bytes: u64,
    /// The engine's settings, `KEY=VALUE`.
    pub engine: Vec<String>,
    /// The most log that no table checkpoint covers before a committer
    /// waits, as the database was opened.
    pub max_log_held: u64,
    /// See [`SoakSettings::continue_after`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continued_after: Option<u64>,
}

impl Header {
    fn new(settings: &SoakSettings, tuning: &Tuning) -> Self {
        let flush = tuning.options.flush.unwrap_or_else(|| {
            lignin_store::flush::FlushConfig::new(lignin_format::PageSize::DEFAULT)
        });
        Header {
            commit: settings
                .commit
                .clone()
                .or_else(|| machine::source_commit(Path::new(env!("CARGO_MANIFEST_DIR")))),
            machine: Machine::detect(settings.label.clone()),
            started_at_unix: super::run::unix_now(),
            load_s: None,
            churn_started_at_unix: None,
            duration_s: settings.duration.as_secs_f64(),
            window_s: settings.window.as_secs_f64(),
            sample_s: settings.sample.as_secs_f64(),
            seed: settings.seed,
            documents: settings.documents,
            owners: settings.owners,
            creates: settings.creates,
            updates: settings.updates,
            reads: settings.reads,
            blocks_per_second: settings.blocks_per_second,
            checkpoint_every_s: settings.checkpoint_every.as_secs_f64(),
            checkpoints_kept: settings.checkpoints_kept,
            short_snapshot_s: (
                settings.short_every.as_secs_f64(),
                settings.short_hold.as_secs_f64(),
            ),
            long_snapshot_s: (
                settings.long_every.as_secs_f64(),
                settings.long_hold.as_secs_f64(),
            ),
            max_disk_bytes: settings.max_disk_bytes,
            engine: settings.engine.list(),
            max_log_held: flush.max_log_held,
            continued_after: settings.continue_after,
        }
    }
}

/// Writes `value` as JSON to `path` through a file beside it, so a reader
/// finds the old or the new whole.
pub(crate) fn write_json(path: &Path, value: &impl Serialize) -> Result<(), BenchError> {
    let json = serde_json::to_string_pretty(value)
        .map_err(|error| BenchError::Check(format!("encoding {}: {error}", path.display())))?;
    let beside = path.with_extension("json.new");
    let io = |error| BenchError::io(format!("writing {}", path.display()), error);
    std::fs::write(&beside, json).map_err(io)?;
    std::fs::rename(&beside, path).map_err(io)
}

/// Runs the soak of `settings` on a thread with [`STACK_BYTES`] of stack,
/// calling `progress` with every window. Returns how it ended, which is
/// also in `end.json`. A directory that holds a database or a record of
/// an earlier run is refused before anything is written.
pub fn run(
    settings: &SoakSettings,
    progress: impl FnMut(&Window) + Send,
) -> Result<End, BenchError> {
    settings.check()?;
    let layout = Layout::new(&settings.dir);
    let continuing = settings.continue_after.is_some();
    if continuing && !layout.db().is_dir() {
        return Err(BenchError::Check(format!(
            "soak: a run that continues an earlier soak's churn needs its database in {}",
            layout.db().display()
        )));
    }
    let earlier = [
        (!continuing).then(|| layout.db()),
        Some(layout.checkpoints()),
        Some(layout.header()),
        Some(layout.windows()),
        Some(layout.samples()),
        Some(layout.latest()),
        Some(layout.end()),
    ];
    if let Some(found) = earlier.iter().flatten().find(|path| path.exists()) {
        return Err(BenchError::Check(format!(
            "soak: {} holds a database already or the records of an earlier run ({}); a soak \
             starts on an empty directory, or on one that holds the database it continues and \
             no record of a run",
            settings.dir.display(),
            found.display()
        )));
    }
    let creating = |dir: &Path, error| BenchError::io(format!("creating {}", dir.display()), error);
    std::fs::create_dir_all(&settings.dir).map_err(|error| creating(&settings.dir, error))?;
    // The run that makes the database's directory, or the checkpoints' where
    // it continues a database, owns the soak's: a second run started on the
    // same directory stops here and writes nothing.
    if !continuing {
        std::fs::create_dir(layout.db()).map_err(|error| creating(&layout.db(), error))?;
    }
    std::fs::create_dir(layout.checkpoints())
        .map_err(|error| creating(&layout.checkpoints(), error))?;
    let settings = settings.clone();
    let ended = std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("lignin-soak".to_string())
            .stack_size(STACK_BYTES)
            .spawn_scoped(scope, || soak(&settings, &layout, progress))
            .map_err(|error| BenchError::io("starting the soak's thread", error))
            .map(|thread| {
                thread
                    .join()
                    .unwrap_or_else(|_| Err(BenchError::Check("the soak's thread panicked".into())))
            })
    })?;
    let end = match ended {
        Ok(finished) => End {
            result: "done".to_string(),
            cause: Some(finished.cause.to_string()),
            verified: true,
            reason: finished.reason,
            at_unix: super::run::unix_now(),
            windows: Some(finished.windows),
            churn_blocks: Some(finished.churn_blocks),
        },
        Err(error) => End {
            result: "failed".to_string(),
            cause: None,
            verified: false,
            reason: error.to_string(),
            at_unix: super::run::unix_now(),
            windows: None,
            churn_blocks: None,
        },
    };
    write_json(&layout.end(), &end)?;
    Ok(end)
}

/// Documents read when a snapshot is opened or a checkpoint made, by their
/// index, with the bodies read then: each is read again later, through the
/// snapshot or in the checkpoint, and must be the same.
type Witnesses = Vec<(u64, Vec<u8>)>;

/// How many documents a snapshot or a checkpoint is checked by.
const WITNESSES: usize = 4;

/// A snapshot that is held.
struct Held<'db> {
    transaction: Transaction<'db, LigninEngine>,
    opened_s: f64,
    live: Range<u64>,
    root: [u8; 32],
    witnesses: Witnesses,
    reads: u64,
}

/// A checkpoint that is kept, with what the database held when it was made.
struct Kept {
    path: PathBuf,
    root: [u8; 32],
    witnesses: Witnesses,
}

/// What a window gathers until it is written.
#[derive(Default)]
struct Gathering {
    start_s: f64,
    blocks: u64,
    transitions: u64,
    block_ms: Vec<f64>,
    commit_ms: Vec<f64>,
    checkpoint_ms: Vec<f64>,
    checkpoints_verified: u64,
    short_closed: u64,
    short_reads: u64,
    long_closed: u64,
    long_reads: u64,
    latest_reads: u64,
    long_held: bool,
    samples: Vec<Sample>,
}

impl Gathering {
    fn window(
        &mut self,
        index: u64,
        end_s: f64,
        behind_s: f64,
        long: Option<f64>,
        long_closed_at_s: Option<f64>,
    ) -> Window {
        let samples = std::mem::take(&mut self.samples);
        let gauge = |of: &dyn Fn(&Sample) -> Option<f64>| Gauge::of(samples.iter().filter_map(of));
        let window = Window {
            index,
            start_s: self.start_s,
            end_s,
            blocks: self.blocks,
            transitions: self.transitions,
            behind_s,
            block_ms: Percentiles::of(&mut self.block_ms),
            commit_ms: Percentiles::of(&mut self.commit_ms),
            checkpoint_ms: Percentiles::of(&mut self.checkpoint_ms),
            checkpoints_verified: self.checkpoints_verified,
            short_closed: self.short_closed,
            short_reads: self.short_reads,
            long_closed: self.long_closed,
            long_reads: self.long_reads,
            long_closed_at_s,
            long_held: self.long_held,
            latest_reads: self.latest_reads,
            long_snapshot_age_s: long,
            samples: samples.len() as u64,
            probes_missing: samples.iter().filter(|s| !s.probed()).count() as u64,
            dead_percent: gauge(&|s| Some(s.dead_percent)),
            value_dead_percent: gauge(&|s| Some(s.value_dead_percent)),
            segment_bytes: gauge(&|s| Some(s.segment_bytes as f64)),
            segment_live_bytes: gauge(&|s| Some(s.segment_live_bytes as f64)),
            pinned_bytes: gauge(&|s| Some(s.pinned_bytes as f64)),
            value_bytes: gauge(&|s| Some(s.value_bytes as f64)),
            value_live_bytes: gauge(&|s| Some(s.value_live_bytes as f64)),
            db_bytes: gauge(&|s| Some(s.db_bytes() as f64)),
            disk_bytes: gauge(&|s| s.disk_bytes.map(|b| b as f64)),
            rss_bytes: gauge(&|s| s.rss_bytes.map(|b| b as f64)),
            fds: gauge(&|s| s.fds.map(|b| b as f64)),
            fd_headroom: gauge(&|s| s.fd_headroom().map(|b| b as f64)),
            threads: gauge(&|s| s.threads.map(|b| b as f64)),
            log_held: gauge(&|s| Some(s.log_held as f64)),
            unwritten: gauge(&|s| Some(s.unwritten as f64)),
            pool_held: gauge(&|s| Some(s.pool_held as f64)),
            pins: gauge(&|s| Some(s.pins as f64)),
            last: samples.last().cloned().unwrap_or_default(),
        };
        *self = Gathering {
            start_s: end_s,
            long_held: long.is_some(),
            ..Gathering::default()
        };
        window
    }
}

/// A reading of the engine, the process and the disk.
fn sample(grove: &GroveDb<LigninEngine>, layout: &Layout, at_s: f64) -> Result<Sample, BenchError> {
    let db = grove.engine().database();
    let (segments, values) = db.space().map_err(|error| {
        BenchError::Check(format!("reading the space of the database: {error}"))
    })?;
    let stats = db.stats();
    no_failure(&stats)?;
    let io = |what: &str| {
        let what = what.to_string();
        move |error| BenchError::io(format!("measuring {what}"), error)
    };
    let mut dirs = record::database_files(&layout.db()).map_err(io("the database"))?;
    let kept = record::files_under(&layout.checkpoints()).map_err(io("the checkpoints"))?;
    dirs.insert(
        CHECKPOINTS.to_string(),
        record::Files {
            files: kept.len() as u64,
            bytes: kept.iter().map(|(_, len)| len).sum(),
        },
    );
    let disk_bytes =
        record::allocated_once(&[layout.db(), layout.checkpoints()]).map_err(io("the disk"))?;
    let (rss_bytes, fds, threads) = record::process();
    let every = format!("{stats:?}");
    let watch = &stats.store.watch;
    Ok(Sample {
        at_s,
        dead_percent: segments.dead_percent(),
        segment_bytes: segments.block_bytes(),
        segment_live_bytes: segments.live_bytes(),
        pinned_bytes: segments.pinned_bytes(),
        retired_bytes: segments.retired_bytes(),
        value_bytes: values.bytes,
        value_live_bytes: values.live_bytes,
        value_waiting_bytes: values.waiting_bytes,
        value_dead_percent: match values.bytes {
            0 => 0.0,
            all => 100.0 * values.dead_bytes() as f64 / all as f64,
        },
        dirs,
        disk_bytes,
        rss_bytes,
        fds,
        threads,
        log_held: watch.log_held,
        unwritten: watch.unwritten as u64,
        pool_held: stats.memory.held as u64,
        pins: stats.pins as u64,
        guards: stats.guards as u64,
        directories: stats.directories as u64,
        room_waits: watch.room_waits,
        checkpoints_put_off: watch.checkpoints_put_off,
        checkpoints_failed: watch.checkpoints_failed,
        segment_syncs_failed: watch.segment_syncs_failed,
        log_bytes: stats.store.log_bytes,
        flush_bytes: stats.store.flush_bytes,
        cleaner_bytes: stats.store.cleaner_bytes,
        stats: Some(every),
    })
}

/// The database a soak continues after `blocks` blocks holds what `churn`,
/// moved on by them, leaves live: its oldest and newest documents are
/// there, and the one before the oldest and the next to create are not.
fn continued(
    grove: &GroveDb<LigninEngine>,
    churn: &Churn,
    primary: &GrovePath,
    blocks: u64,
    grove_version: &GroveVersion,
) -> Result<(), BenchError> {
    let live = churn.live();
    let what = format!("the database continued after {blocks} blocks");
    for index in [Some(live.start), live.end.checked_sub(1)]
        .into_iter()
        .flatten()
    {
        document(grove, churn, primary, index, None, &what, grove_version)?;
    }
    for index in [live.start.checked_sub(1), Some(live.end)]
        .into_iter()
        .flatten()
    {
        let id = churn.documents().document_id(churn.seed(), index);
        match grove
            .get(primary.as_slice(), &id, None, grove_version)
            .value
        {
            Err(grovedb::Error::PathKeyNotFound(_)) => {}
            other => {
                return Err(BenchError::Check(format!(
                    "{what} holds document {index}, which is not live then ({live:?}): {other:?}"
                )))
            }
        }
    }
    Ok(())
}

/// The body of the document `index` of `churn` as `grove` holds it,
/// through `transaction` (the latest state where it is `None`): it must be
/// there, an item of the documents' size.
fn document(
    grove: &GroveDb<LigninEngine>,
    churn: &Churn,
    primary: &GrovePath,
    index: u64,
    transaction: Option<&Transaction<'_, LigninEngine>>,
    what: &str,
    grove_version: &GroveVersion,
) -> Result<Vec<u8>, BenchError> {
    let documents = churn.documents();
    let id = documents.document_id(churn.seed(), index);
    let found = grove
        .get(primary.as_slice(), &id, transaction, grove_version)
        .value;
    match found {
        Ok(Element::Item(body, _)) if body.len() == documents.document_size as usize => Ok(body),
        other => Err(BenchError::Check(format!(
            "a read through {what} of document {index}, which it holds, found {other:?}"
        ))),
    }
}

/// The witnesses of `live` as `transaction` gives them: the oldest document,
/// which the churn deletes first, and others drawn from the reads'
/// generator.
#[allow(clippy::too_many_arguments)]
fn witnesses(
    grove: &GroveDb<LigninEngine>,
    churn: &mut Churn,
    primary: &GrovePath,
    live: &Range<u64>,
    transaction: Option<&Transaction<'_, LigninEngine>>,
    what: &str,
    grove_version: &GroveVersion,
) -> Result<Witnesses, BenchError> {
    let mut indexes = vec![live.start];
    indexes.extend((1..WITNESSES).map(|_| churn.pick(live)));
    (indexes.into_iter())
        .map(|index| {
            let body = document(
                grove,
                churn,
                primary,
                index,
                transaction,
                what,
                grove_version,
            )?;
            Ok((index, body))
        })
        .collect()
}

/// Reads every witness again through `transaction` and refuses a body that
/// is not the one it had.
fn same_witnesses(
    grove: &GroveDb<LigninEngine>,
    churn: &Churn,
    primary: &GrovePath,
    witnesses: &Witnesses,
    transaction: Option<&Transaction<'_, LigninEngine>>,
    what: &str,
    grove_version: &GroveVersion,
) -> Result<(), BenchError> {
    for (index, body) in witnesses {
        let found = document(
            grove,
            churn,
            primary,
            *index,
            transaction,
            what,
            grove_version,
        )?;
        if found != *body {
            return Err(BenchError::Check(format!(
                "{what} gives document {index} another body than it had"
            )));
        }
    }
    Ok(())
}

/// Applies `ops` in one transaction and commits it: the time of the whole
/// block and of its commit, in milliseconds. The engine is asked whether
/// its background work failed after both times are taken.
fn apply_block(
    grove: &GroveDb<LigninEngine>,
    ops: &[Op],
    grove_version: &GroveVersion,
) -> Result<(f64, f64), BenchError> {
    let began = Instant::now();
    let transaction = grove.start_transaction();
    for op in ops {
        match apply(grove, op, Some(&transaction), grove_version).value? {
            Outcome::Written => {}
            other => {
                return Err(BenchError::Check(format!(
                    "a write of the soak returned {other:?}"
                )))
            }
        }
    }
    let committing = Instant::now();
    grove.commit_transaction(transaction).value?;
    let (block, commit) = (began.elapsed(), committing.elapsed());
    no_failure(&grove.engine().database().stats())?;
    Ok((ms(block), ms(commit)))
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1e3
}

/// Moves `due` on to the first tick of its schedule (`every` apart) after
/// `at`: a tick that work held up is not made up for.
fn advance(due: &mut f64, every: f64, at: f64) {
    *due += every;
    if *due <= at {
        *due += ((at - *due) / every).floor() * every + every;
    }
    while *due <= at {
        *due += every;
    }
}

fn append_line(file: &mut File, value: &impl Serialize, what: &str) -> Result<(), BenchError> {
    let line = serde_json::to_string(value)
        .map_err(|error| BenchError::Check(format!("encoding {what}: {error}")))?;
    writeln!(file, "{line}")
        .and_then(|()| file.flush())
        .map_err(|error| BenchError::io(format!("writing {what}"), error))
}

fn append_only(path: &Path) -> Result<File, BenchError> {
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| BenchError::io(format!("opening {}", path.display()), error))
}

/// Which snapshot a slot holds.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    Short,
    Long,
}

impl Slot {
    fn what(self) -> &'static str {
        match self {
            Slot::Short => "a short snapshot",
            Slot::Long => "the long snapshot",
        }
    }
}

/// How a soak that ended as done ended: [`End::cause`] (`duration` or
/// `stop`), the words of [`End::reason`], the windows it wrote, and the
/// blocks of the churn that its database holds ([`End::churn_blocks`]). It
/// ends so only once its store has been verified sound.
struct Finished {
    cause: &'static str,
    reason: String,
    windows: u64,
    churn_blocks: u64,
}

/// The soak itself, on its thread. The progress callback is called on
/// this thread and must return at once: the time it takes is the
/// window's.
fn soak(
    settings: &SoakSettings,
    layout: &Layout,
    mut progress: impl FnMut(&Window),
) -> Result<Finished, BenchError> {
    let grove_version = GroveVersion::latest();
    let tuning = Tuning::new(&settings.engine)?;
    let mut header = Header::new(settings, &tuning);
    write_json(&layout.header(), &header)?;
    let engine = LigninEngine::open_with(layout.db(), &tuning.options)
        .map_err(grovedb::Error::StorageError)?;
    let grove = GroveDb::from_engine(engine);
    let mut churn = Churn::new(
        settings.seed,
        settings.documents,
        settings.owners,
        settings.creates,
        settings.updates,
    );
    let primary = churn.documents().primary_path(settings.seed);

    let loading = Instant::now();
    match settings.continue_after {
        None => {
            apply_block(&grove, &churn.setup(), grove_version)?;
            while let Some(block) = churn.load_block() {
                apply_block(&grove, &block, grove_version)?;
            }
        }
        Some(blocks) => {
            churn.skip(blocks);
            continued(&grove, &churn, &primary, blocks, grove_version)?;
        }
    }
    header.load_s = Some(loading.elapsed().as_secs_f64());
    header.churn_started_at_unix = Some(super::run::unix_now());
    write_json(&layout.header(), &header)?;

    let mut windows = append_only(&layout.windows())?;
    let mut samples = append_only(&layout.samples())?;
    let started = Instant::now();
    let now_s = || started.elapsed().as_secs_f64();
    let secs = |duration: Duration| duration.as_secs_f64();
    let duration = secs(settings.duration);
    let rate = settings.blocks_per_second;
    let interval = (rate > 0.0).then_some(1.0 / rate);
    let mut gathering = Gathering::default();
    let mut window_index = 0;
    let mut next = Due {
        window: secs(settings.window),
        sample: 0.0,
        checkpoint: secs(settings.checkpoint_every),
        short: secs(settings.short_every),
        long: secs(settings.long_every) / 2.0,
    };
    let mut short: Option<Held<'_>> = None;
    let mut long: Option<Held<'_>> = None;
    let mut long_closed_at_s = None;
    let mut kept: VecDeque<Kept> = VecDeque::new();
    let mut checkpoints_made = 0u64;
    let mut blocks = 0u64;
    // How late the next block is at `at`.
    let behind = |blocks: u64, at: f64| interval.map_or(0.0, |i| (at - blocks as f64 * i).max(0.0));

    let (cause, reason) = loop {
        let at = now_s();
        if at >= duration {
            break (
                "duration",
                format!("the duration of {:?} is reached", settings.duration),
            );
        }
        if let Some(interval) = interval {
            let due = blocks as f64 * interval;
            match due - at {
                wait if wait > 0.0 => {
                    std::thread::sleep(Duration::from_secs_f64(wait.min(duration - at)));
                    if now_s() >= duration {
                        continue;
                    }
                }
                _ => {}
            }
        }
        let ops = churn.churn_block();
        let (block_ms, commit_ms) = apply_block(&grove, &ops, grove_version)?;
        blocks += 1;
        gathering.blocks += 1;
        gathering.transitions += ops.len() as u64;
        gathering.block_ms.push(block_ms);
        gathering.commit_ms.push(commit_ms);

        let live = churn.live();
        for _ in 0..settings.reads {
            let index = churn.pick(&live);
            let what = "the latest state";
            document(&grove, &churn, &primary, index, None, what, grove_version)?;
            gathering.latest_reads += 1;
        }
        for (held, slot) in [(&mut short, Slot::Short), (&mut long, Slot::Long)] {
            if let Some(held) = held {
                let index = churn.pick(&held.live);
                let tx = Some(&held.transaction);
                document(
                    &grove,
                    &churn,
                    &primary,
                    index,
                    tx,
                    slot.what(),
                    grove_version,
                )?;
                // One witness a block, in turn.
                let (index, body) = &held.witnesses[held.reads as usize % held.witnesses.len()];
                let found = document(
                    &grove,
                    &churn,
                    &primary,
                    *index,
                    tx,
                    slot.what(),
                    grove_version,
                )?;
                if found != *body {
                    return Err(BenchError::Check(format!(
                        "{} opened at {:.0} s gives document {index} another body than at its open",
                        slot.what(),
                        held.opened_s
                    )));
                }
                held.reads += 1;
                match slot {
                    Slot::Short => gathering.short_reads += 1,
                    Slot::Long => gathering.long_reads += 1,
                }
            }
        }

        let at = now_s();
        for (holder, every, hold, due, slot) in [
            (
                &mut short,
                settings.short_every,
                settings.short_hold,
                &mut next.short,
                Slot::Short,
            ),
            (
                &mut long,
                settings.long_every,
                settings.long_hold,
                &mut next.long,
                Slot::Long,
            ),
        ] {
            match holder {
                Some(held) if at - held.opened_s >= secs(hold) => {
                    let held = holder.take().expect("a held snapshot");
                    let tx = Some(&held.transaction);
                    let root = grove.root_hash(tx, grove_version).value?;
                    if root != held.root {
                        return Err(BenchError::Check(format!(
                            "{} opened at {:.0} s read the root hash {} at its open and {} at \
                             its close",
                            slot.what(),
                            held.opened_s,
                            hex::encode(held.root),
                            hex::encode(root)
                        )));
                    }
                    let what = slot.what();
                    same_witnesses(
                        &grove,
                        &churn,
                        &primary,
                        &held.witnesses,
                        tx,
                        what,
                        grove_version,
                    )?;
                    match slot {
                        Slot::Short => gathering.short_closed += 1,
                        Slot::Long => {
                            gathering.long_closed += 1;
                            long_closed_at_s = Some(at);
                        }
                    }
                }
                None if at >= *due => {
                    let transaction = grove.start_snapshot_read_transaction();
                    let tx = Some(&transaction);
                    let root = grove.root_hash(tx, grove_version).value?;
                    let what = slot.what();
                    let witnesses =
                        witnesses(&grove, &mut churn, &primary, &live, tx, what, grove_version)?;
                    *holder = Some(Held {
                        transaction,
                        opened_s: at,
                        live: live.clone(),
                        root,
                        witnesses,
                        reads: 0,
                    });
                    advance(due, secs(every), at);
                }
                _ => {}
            }
        }

        gathering.long_held |= long.is_some();

        if at >= next.checkpoint {
            let root = grove.root_hash(None, grove_version).value?;
            let what = "the latest state";
            let witnesses = witnesses(
                &grove,
                &mut churn,
                &primary,
                &live,
                None,
                what,
                grove_version,
            )?;
            let path = layout.checkpoints().join(format!("{checkpoints_made:08}"));
            checkpoints_made += 1;
            let made = Instant::now();
            grove.create_checkpoint(&path)?;
            gathering.checkpoint_ms.push(ms(made.elapsed()));
            kept.push_back(Kept {
                path,
                root,
                witnesses,
            });
            while kept.len() > settings.checkpoints_kept {
                let oldest = kept.pop_front().expect("a kept checkpoint");
                verify_checkpoint(&oldest, &churn, &primary, grove_version)?;
                GroveDb::<LigninEngine>::delete_checkpoint_with_engine(&oldest.path)?;
                gathering.checkpoints_verified += 1;
            }
            advance(
                &mut next.checkpoint,
                secs(settings.checkpoint_every),
                now_s(),
            );
        }

        // What follows is timed at its own moment, after the work above.
        let at = now_s();
        if at >= next.sample {
            let taken = sample(&grove, layout, at)?;
            write_json(&layout.latest(), &taken)?;
            append_line(&mut samples, &taken, "samples.jsonl")?;
            if taken
                .disk_bytes
                .is_some_and(|bytes| bytes > settings.max_disk_bytes)
            {
                return Err(BenchError::Check(format!(
                    "the database and its checkpoints have {} bytes allocated, more than the \
                     soak's bound of {}",
                    taken.disk_bytes.unwrap_or_default(),
                    settings.max_disk_bytes
                )));
            }
            gathering.samples.push(taken);
            advance(&mut next.sample, secs(settings.sample), now_s());
            if layout.stop().exists() {
                break (
                    "stop",
                    format!("{} was found at {at:.0} s", layout.stop().display()),
                );
            }
        }

        let at = now_s();
        if at >= next.window {
            advance(&mut next.window, secs(settings.window), at);
            let age = long.as_ref().map(|held| at - held.opened_s);
            let late = behind(blocks, at);
            let window = gathering.window(window_index, at, late, age, long_closed_at_s);
            window_index += 1;
            append_line(&mut windows, &window, "windows.jsonl")?;
            progress(&window);
        }
    };
    // The window under way, if it holds a sample.
    if !gathering.samples.is_empty() {
        let at = now_s();
        let age = long.as_ref().map(|held| at - held.opened_s);
        let late = behind(blocks, at);
        let window = gathering.window(window_index, at, late, age, long_closed_at_s);
        window_index += 1;
        append_line(&mut windows, &window, "windows.jsonl")?;
        progress(&window);
    }
    drop((short, long));
    grove.flush()?;
    let db = grove.engine().database();
    no_failure(&db.stats())?;
    let (root, version) = (grove.root_hash(None, grove_version).value?, db.version());
    drop(grove);
    let verified = close_and_verify(&layout.db(), &tuning, root, version)?;
    Ok(Finished {
        cause,
        reason: format!("{reason}; {verified}"),
        windows: window_index,
        // Every block that the loop made: also those behind its last
        // window that are in no window, since no sample was taken among
        // them.
        churn_blocks: settings.continue_after.unwrap_or(0) + blocks,
    })
}

/// The close of GroveDB's engine tells no error, so the store is opened
/// again by itself, never made anew, and must hold the root hash `root`
/// at the version `version` or a later one; then it is opened once more
/// on the engine alone and closed with the whole check of the still store,
/// whose close does tell an error: every page, Merk, flat keyspace and
/// value of the latest version, every stored hash made again by Merk's
/// rules at the latest GroveVersion with no exception for what older
/// versions' deletes left (the soak writes at the latest alone), and what
/// the still store keeps beside its pages. A turn of the background work
/// that failed in either session fails the run. What the first session's
/// close met and did not tell is seen only as far as it left the store
/// otherwise.
fn close_and_verify(
    dir: &Path,
    tuning: &Tuning,
    root: [u8; 32],
    version: lignin_format::CommitVersion,
) -> Result<String, BenchError> {
    use grovedb_merk::store::lignin::{hash::MerkHashRules, keeps_flat_records};
    use lignin_tree::hash::HashRules;

    let failed = |what: &str, error: &dyn std::fmt::Display| {
        BenchError::Check(format!("{what} the database after the run: {error}"))
    };
    let checking = Instant::now();
    let options = lignindb::Options {
        create_if_missing: false,
        ..tuning.options.clone()
    };
    let engine =
        LigninEngine::open_with(dir, &options).map_err(|error| failed("opening", &error))?;
    let grove = GroveDb::from_engine(engine);
    let found = (grove.root_hash(None, GroveVersion::latest()).value)
        .map_err(|error| failed("reading the root hash of", &error))?;
    let reopened = grove.engine().database().version();
    no_failure(&grove.engine().database().stats())?;
    drop(grove);
    if found != root || reopened < version {
        return Err(BenchError::Check(format!(
            "the database opened again after the run holds the root hash {} at version \
             {reopened}, and the run left {} at version {version}",
            hex::encode(found),
            hex::encode(root)
        )));
    }
    let db = lignindb::Db::open(dir, &options).map_err(|error| failed("opening", &error))?;
    db.check_kinds_by(keeps_flat_records);
    let mut rules = MerkHashRules::for_check(GroveVersion::latest());
    no_failure(&db.stats())?;
    let report = db
        .close_and_verify(Some(&mut rules as &mut dyn HashRules))
        .map_err(|error| failed("closing", &error))?;
    match report.is_sound() {
        true => Ok(format!(
            "the store was opened again at the same root hash, closed and verified sound in \
             {:.0} s",
            checking.elapsed().as_secs_f64()
        )),
        false => Err(BenchError::Check(format!(
            "the database after the run is not sound:\n{report}"
        ))),
    }
}

/// When each thing is due next, in seconds since the churn began.
struct Due {
    window: f64,
    sample: f64,
    checkpoint: f64,
    short: f64,
    long: f64,
}

/// Opens the checkpoint `kept` and checks that its root hash and its
/// witnesses are the ones the database had when it was made.
fn verify_checkpoint(
    kept: &Kept,
    churn: &Churn,
    primary: &GrovePath,
    grove_version: &GroveVersion,
) -> Result<(), BenchError> {
    let checkpoint = GroveDb::<LigninEngine>::open_checkpoint_with_engine(&kept.path)?;
    let found = checkpoint.root_hash(None, grove_version).value?;
    if found != kept.root {
        return Err(BenchError::Check(format!(
            "the checkpoint {} has the root hash {}, and the database had {} when it was made",
            kept.path.display(),
            hex::encode(found),
            hex::encode(kept.root)
        )));
    }
    let what = format!("the checkpoint {}", kept.path.display());
    same_witnesses(
        &checkpoint,
        churn,
        primary,
        &kept.witnesses,
        None,
        &what,
        grove_version,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A soak of seconds: 200 documents, a window every half second. Its
    /// duration of ten minutes is a guard and no test's measure: a test
    /// ends its run by a stop file or by a failure, or gives it a duration
    /// of its own. A run that the soak ends at the ten minutes is done at
    /// its duration, and the test that waited for the stop file or for
    /// the failure fails on how the run ended.
    fn short(dir: &Path) -> SoakSettings {
        SoakSettings {
            duration: Duration::from_secs(600),
            documents: 200,
            owners: 10,
            creates: 3,
            updates: 4,
            reads: 2,
            blocks_per_second: 200.0,
            window: Duration::from_millis(500),
            sample: Duration::from_millis(100),
            checkpoint_every: Duration::from_millis(500),
            checkpoints_kept: 2,
            short_every: Duration::from_millis(300),
            short_hold: Duration::from_millis(100),
            long_every: Duration::from_secs(3),
            long_hold: Duration::from_millis(500),
            commit: Some("test".to_string()),
            ..SoakSettings::seven_days(dir.to_path_buf())
        }
    }

    /// Runs the soak of `settings` until its windows show what a test waits
    /// for: `shown` is asked with the windows that the run has written so
    /// far, each time it writes one, and once it says yes a stop file ends
    /// the run as done at its next sample. So a test counts what its run
    /// did, in blocks or in what the schedule made, and not what fitted
    /// into a number of seconds: a machine that is slow makes the run
    /// longer. The duration of the settings still bounds the run, and a
    /// run that is done by it fails here: the duration was up before a
    /// sample found the stop file. A run that the stop file ends has
    /// every block that it made in a window, the last with the sample at
    /// which the file was found.
    fn run_until(settings: &SoakSettings, mut shown: impl FnMut(&[Window]) -> bool + Send) -> End {
        let stop = Layout::new(&settings.dir).stop();
        let mut windows = Vec::new();
        let end = run(settings, |window| {
            windows.push(window.clone());
            if shown(&windows) {
                std::fs::write(&stop, b"").unwrap();
            }
        })
        .unwrap();
        if end.result == "done" {
            assert_eq!(end.cause.as_deref(), Some("stop"), "{end:?}");
        }
        end
    }

    /// The sum of one count over windows.
    fn total(windows: &[Window], of: fn(&Window) -> u64) -> u64 {
        windows.iter().map(of).sum()
    }

    /// A soak of `short` on a copy of the database that the soak in `first`
    /// left, continued after `after` blocks until its windows hold a block:
    /// its directory and how it ended. A run that is refused for its count
    /// makes no block and writes no window, so it is not asked anything.
    fn continued(first: &Path, after: u64) -> (tempfile::TempDir, End) {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (Layout::new(first).db(), Layout::new(dir.path()).db());
        crate::bench::machine::copy_tree(&from, &to).unwrap();
        let settings = SoakSettings {
            continue_after: Some(after),
            ..short(dir.path())
        };
        let end = run_until(&settings, |windows| total(windows, |w| w.blocks) >= 1);
        (dir, end)
    }

    /// A short soak runs to its duration and records what the check needs:
    /// every window has blocks, a window that has samples has what they
    /// measured, and the check reads the records. What fits into the
    /// duration follows the machine's pace and is not asked here: not
    /// what the schedule made
    /// (`a_short_soak_keeps_its_schedule_of_checkpoints_and_snapshots`),
    /// not that a window has a sample, and not that the run came to its
    /// first block, without which it has no window.
    #[test]
    fn a_short_soak_runs_to_its_duration_and_records_every_window() {
        let dir = tempfile::tempdir().unwrap();
        let settings = SoakSettings {
            duration: Duration::from_secs(2),
            ..short(dir.path())
        };
        let mut seen = 0;
        let end = run(&settings, |_| seen += 1).unwrap();
        assert_eq!(end.result, "done", "{end:?}");
        assert!(end.reason.starts_with("the duration"), "{end:?}");
        assert!(end.reason.contains("verified sound"), "{end:?}");
        assert_eq!(
            (end.cause.as_deref(), end.verified),
            (Some("duration"), true)
        );
        let records = check::read(dir.path()).unwrap();
        let (header, windows, read_end) = (&records.header, &records.windows, &records.end);
        assert_eq!(*read_end, Some(end));
        assert!(!records.cut);
        assert_eq!(seen, windows.len());
        assert_eq!(header.documents, 200);
        assert!(header.load_s.is_some() && header.churn_started_at_unix.is_some());
        // The first block is followed by a sample, and what was gathered
        // with a sample is written when the run ends at the latest: a run
        // that is done has written a window if and only if it has taken
        // a sample. A single window can be without one.
        let samples = std::fs::read_to_string(Layout::new(dir.path()).samples()).unwrap();
        assert_eq!(samples.is_empty(), windows.is_empty());
        if windows.is_empty() {
            // The machine stalled through the whole duration before the
            // run's first block, and there is no more of the run to read.
            return;
        }
        for (index, window) in windows.iter().enumerate() {
            assert_eq!(window.index, index as u64);
            // A window is written behind a block.
            assert!(window.blocks > 0, "{window:?}");
            assert_eq!(window.transitions, 10 * window.blocks);
            assert_eq!(window.latest_reads, 2 * window.blocks);
            assert_eq!(window.block_ms.count, window.blocks);
            // A machine that stalls across the time of a sample can write
            // a window that has none.
            if window.samples > 0 {
                assert!(window.db_bytes.mean > 0.0 && window.last.segment_bytes > 0);
                assert!((0.0..=100.0).contains(&window.dead_percent.max));
            }
        }
        // Every checkpoint but the two that are kept was verified, however
        // many the duration had room for.
        let made = total(windows, |w| w.checkpoint_ms.count);
        assert_eq!(
            total(windows, |w| w.checkpoints_verified),
            made.saturating_sub(2)
        );
        // Linux gives every probe; a system without `/proc` gives none.
        let missing = match cfg!(target_os = "linux") {
            true => 0,
            false => total(windows, |w| w.samples),
        };
        assert_eq!(total(windows, |w| w.probes_missing), missing);
        assert_eq!(
            samples.lines().count() as u64,
            total(windows, |w| w.samples)
        );
        for line in samples.lines() {
            let sample: Sample = serde_json::from_str(line).unwrap();
            let stats = sample
                .stats
                .expect("a sample keeps every count of the engine");
            assert!(
                stats.contains("flush: FlushStats {") && stats.contains("base_blocks: "),
                "{stats}"
            );
        }
        // Which bounds a run of seconds can decide follows the machine's
        // pace; that the check reads the records whole and the run ended as
        // done does not.
        let bounds = check::bounds(header, windows, read_end.as_ref(), records.cut);
        assert_eq!(bounds.len(), 14);
        assert_eq!(bounds[0].name, "ended as done at its duration");
        assert_eq!(bounds[0].holds, Some(true), "{:?}", bounds[0]);
        let (report, _) = check::report(&records);
        assert!(
            report.contains("last window") && report.contains("verdict: "),
            "{report}"
        );
    }

    /// A short soak keeps its schedule: checkpoints are made, opened,
    /// verified and deleted but for the two that are kept, and the short
    /// and the long snapshot are held, read through and closed. The run
    /// goes on until its windows have shown each of these, and for no
    /// number of seconds that a slow machine could use up before one of
    /// them came, short of the ten minutes that bound it.
    #[test]
    fn a_short_soak_keeps_its_schedule_of_checkpoints_and_snapshots() {
        let dir = tempfile::tempdir().unwrap();
        let end = run_until(&short(dir.path()), |windows| {
            total(windows, |w| w.checkpoint_ms.count) >= 3
                && total(windows, |w| w.checkpoints_verified) >= 1
                && total(windows, |w| w.short_closed) >= 1
                && total(windows, |w| w.long_closed) >= 1
                && total(windows, |w| w.short_reads) > 0
                && total(windows, |w| w.long_reads) > 0
        });
        assert_eq!(end.result, "done", "{end:?}");
        assert_eq!((end.cause.as_deref(), end.verified), (Some("stop"), true));
        let records = check::read(dir.path()).unwrap();
        let windows = &records.windows;
        let made = total(windows, |w| w.checkpoint_ms.count);
        assert!(made >= 3, "{made}");
        assert_eq!(total(windows, |w| w.checkpoints_verified), made - 2);
        let left = std::fs::read_dir(Layout::new(dir.path()).checkpoints()).unwrap();
        assert_eq!(left.count(), 2, "the last two checkpoints are kept");
        assert!(total(windows, |w| w.short_closed) >= 1 && total(windows, |w| w.long_closed) >= 1);
        assert!(total(windows, |w| w.short_reads) > 0 && total(windows, |w| w.long_reads) > 0);
        assert!(windows.iter().any(|w| w.long_closed_at_s.is_some()));
    }

    /// A stop file ends the run as done at the next sample.
    #[test]
    fn a_stop_file_ends_the_soak_as_done() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(Layout::new(dir.path()).stop(), b"").unwrap();
        let end = run(&short(dir.path()), |_| {}).unwrap();
        assert_eq!(end.result, "done");
        assert!(end.reason.contains("STOP was found"), "{end:?}");
        assert_eq!((end.cause.as_deref(), end.verified), (Some("stop"), true));
        let records = check::read(dir.path()).unwrap();
        assert_eq!(records.windows.len(), 1, "the window under way is written");
        let again = run(&short(dir.path()), |_| {}).unwrap_err();
        assert!(
            again.to_string().contains("holds a database already"),
            "{again}"
        );
        // The records of an earlier run alone are refused too.
        let other = tempfile::tempdir().unwrap();
        std::fs::write(Layout::new(other.path()).end(), b"{}").unwrap();
        let stale = run(&short(other.path()), |_| {}).unwrap_err().to_string();
        assert!(
            stale.contains("records of an earlier run") && stale.contains("end.json"),
            "{stale}"
        );
        assert!(!Layout::new(other.path()).db().exists());
    }

    /// A soak continues the churn an earlier one left on its database from
    /// the block after that run's last; a count of blocks that is not the
    /// database's ends the run before a block is made, and a directory
    /// without the database is refused. The runs are bound by their
    /// blocks and not by seconds: the first goes on until its windows hold
    /// two blocks, and a continued one until its windows hold one. A run
    /// that a stop file ends has every block that it made in a window, so
    /// the first run states the sum of its windows' blocks, and a
    /// continued one that sum and the count that it was given.
    #[test]
    fn a_soak_continues_the_churn_an_earlier_soak_left() {
        let first = tempfile::tempdir().unwrap();
        let blocks_of = |windows: &[Window]| total(windows, |w| w.blocks);
        let end = run_until(&short(first.path()), |windows| blocks_of(windows) >= 2);
        assert_eq!(end.result, "done", "{end:?}");
        assert_eq!(end.cause.as_deref(), Some("stop"), "{end:?}");
        let blocks = blocks_of(&check::read(first.path()).unwrap().windows);
        assert!(blocks >= 2);
        assert_eq!(end.churn_blocks, Some(blocks));
        let continued = |after: u64| continued(first.path(), after);
        let (dir, end) = continued(blocks);
        assert_eq!(end.result, "done", "{end:?}");
        let records = check::read(dir.path()).unwrap();
        assert_eq!(records.header.continued_after, Some(blocks));
        assert!(blocks_of(&records.windows) >= 1);
        assert!(records.windows.iter().all(|w| w.blocks > 0));
        assert_eq!(end.churn_blocks, Some(blocks + blocks_of(&records.windows)));
        let (report, _) = check::report(&records);
        assert!(
            report.contains(&format!("continued after {blocks} blocks")),
            "{report}"
        );
        for wrong in [blocks - 1, blocks + 1] {
            let (dir, end) = continued(wrong);
            assert_eq!(end.result, "failed", "{end:?}");
            assert_eq!(end.churn_blocks, None);
            assert!(check::read(dir.path()).unwrap().windows.is_empty());
            assert!(
                end.reason
                    .contains(&format!("continued after {wrong} blocks")),
                "{end:?}"
            );
        }
        let empty = tempfile::tempdir().unwrap();
        let settings = SoakSettings {
            continue_after: Some(blocks),
            ..short(empty.path())
        };
        let refused = run(&settings, |_| {}).unwrap_err().to_string();
        assert!(refused.contains("needs its database"), "{refused}");
        assert!(!Layout::new(empty.path()).checkpoints().exists());
    }

    /// A soak that ends as done states how many blocks of the churn its
    /// database holds, its report says so, and a soak that continues it is
    /// given that count. The windows of a run that ends at its duration
    /// can hold fewer blocks: what the run has gathered since its last
    /// window is written at the end only where a sample was taken in it,
    /// so blocks that were made behind the last window with no sample
    /// among them are in no window. The run here is set to end so where
    /// nothing delays it: a block every 50 milliseconds, a sample and a
    /// window every half second, the end 200 milliseconds behind such a
    /// time. Whether it does is the machine's: the test reads the two
    /// counts. Where the database holds more blocks than the windows, a
    /// soak that is given the sum of the windows is refused; where the
    /// counts are one, that part of the test is not run.
    #[test]
    fn a_soak_states_the_blocks_of_the_churn_that_its_database_holds() {
        let first = tempfile::tempdir().unwrap();
        let settings = SoakSettings {
            duration: Duration::from_millis(1200),
            blocks_per_second: 20.0,
            sample: Duration::from_millis(500),
            ..short(first.path())
        };
        let end = run(&settings, |_| {}).unwrap();
        assert_eq!(end.result, "done", "{end:?}");
        assert_eq!(end.cause.as_deref(), Some("duration"), "{end:?}");
        let records = check::read(first.path()).unwrap();
        let in_windows = total(&records.windows, |w| w.blocks);
        let held = end.churn_blocks.expect("a run that is done states it");
        assert!(held >= in_windows, "{held} {in_windows}");
        let (report, _) = check::report(&records);
        assert!(
            report.contains(&format!("the database holds {held} blocks of the churn")),
            "{report}"
        );
        if held == 0 {
            // The machine stalled through the whole duration before the
            // run's first block, and there is no churn to continue.
            return;
        }

        let (dir, end) = continued(first.path(), held);
        assert_eq!(end.result, "done", "{end:?}");
        let made = total(&check::read(dir.path()).unwrap().windows, |w| w.blocks);
        assert_eq!(end.churn_blocks, Some(held + made));

        println!("the database holds {held} blocks of the churn, and its windows {in_windows}");
        if held > in_windows {
            let (_, end) = continued(first.path(), in_windows);
            assert_eq!(end.result, "failed", "{end:?}");
            let refused = format!("continued after {in_windows} blocks");
            assert!(end.reason.contains(&refused), "{end:?}");
        }
    }

    /// More bytes on disk than the bound ends the run as failed, and the
    /// database stays as the failure left it.
    #[test]
    fn a_soak_past_its_disk_bound_fails_and_keeps_its_database() {
        let dir = tempfile::tempdir().unwrap();
        let settings = SoakSettings {
            max_disk_bytes: 1,
            ..short(dir.path())
        };
        let end = run(&settings, |_| {}).unwrap();
        assert_eq!(end.result, "failed");
        assert_eq!(
            (end.cause.as_deref(), end.verified, end.windows),
            (None, false, None)
        );
        assert!(
            end.reason.contains("more than the soak's bound of 1"),
            "{end:?}"
        );
        let layout = Layout::new(dir.path());
        assert!(std::fs::read_dir(layout.db()).unwrap().count() > 0);
        assert_eq!(check::read(dir.path()).unwrap().end, Some(end));
    }

    #[test]
    fn settings_the_soak_cannot_run_are_refused() {
        let dir = PathBuf::from("unused");
        let refused = |settings: SoakSettings| settings.check().unwrap_err().to_string();
        let base = SoakSettings::seven_days(dir);
        assert!(base.check().is_ok());
        let cases = [
            (
                SoakSettings {
                    documents: 0,
                    ..base.clone()
                },
                "--documents",
            ),
            (
                SoakSettings {
                    creates: 0,
                    updates: 0,
                    ..base.clone()
                },
                "needs a create",
            ),
            (
                SoakSettings {
                    documents: 6,
                    ..base.clone()
                },
                "--creates must be below",
            ),
            (
                SoakSettings {
                    creates: 0,
                    continue_after: Some(1),
                    ..base.clone()
                },
                "--continue-after-blocks needs a create",
            ),
            (
                SoakSettings {
                    blocks_per_second: -1.0,
                    ..base.clone()
                },
                "--blocks-per-second",
            ),
            (
                SoakSettings {
                    blocks_per_second: f64::NAN,
                    ..base.clone()
                },
                "--blocks-per-second",
            ),
            (
                SoakSettings {
                    window: Duration::ZERO,
                    ..base.clone()
                },
                "above 0",
            ),
            (
                SoakSettings {
                    sample: 2 * base.window,
                    ..base.clone()
                },
                "--sample at most",
            ),
            (
                SoakSettings {
                    short_hold: base.short_every,
                    ..base.clone()
                },
                "closed before",
            ),
            (
                SoakSettings {
                    long_hold: base.long_every,
                    ..base.clone()
                },
                "closed before",
            ),
            (
                SoakSettings {
                    long_every: Duration::from_secs(21_300),
                    ..base.clone()
                },
                "a whole number of --window-secs",
            ),
            (
                SoakSettings {
                    checkpoints_kept: 0,
                    ..base.clone()
                },
                "--checkpoints-kept",
            ),
        ];
        for (settings, said) in cases {
            let why = refused(settings);
            assert!(why.starts_with("soak: ") && why.contains(said), "{why}");
        }
        let mut paced = base.clone();
        paced.engine.set("pace=block").unwrap();
        assert!(refused(paced).contains("pace is the benchmark's"));
        let mut unknown = base;
        unknown.engine.set("no_such=1").unwrap();
        assert!(refused(unknown).contains("no setting"));
    }
}
