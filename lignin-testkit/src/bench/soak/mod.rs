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
//!    the reference shape, 20 a block, back to back ([`stream`]).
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
//!    pins; and per window the percentiles of the blocks' and the commits'
//!    times and of the checkpoints' times.
//!
//! **What ends the run.** Its duration, or a file `<dir>/STOP`: both end it
//! as done. An error of GroveDB or of the engine, a turn of the background
//! work that failed, a read that does not find its document, a root hash
//! that is not the one it should be, and more than `max_disk_bytes`
//! allocated: each ends it as failed. Either way the run writes
//! `<dir>/end.json`, and nothing it wrote is removed: a failed run leaves
//! its database as the failure left it.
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
}

const HOUR: Duration = Duration::from_secs(3600);
const GIB: u64 = 1 << 30;

impl SoakSettings {
    /// The seven-day soak of the reference state in `dir`: a million
    /// documents over ten thousand owners, 20 transitions a block (6
    /// creates, 6 deletes, 8 replacements), 25 blocks a second, two reads
    /// a block; a window every 10 minutes, a sample every 10 seconds; a
    /// checkpoint every 10 minutes, three kept; a short snapshot every 10
    /// seconds for 2 seconds, the long one every 6 hours for an hour; at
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
            blocks_per_second: 25.0,
            window: Duration::from_secs(600),
            sample: Duration::from_secs(10),
            checkpoint_every: Duration::from_secs(600),
            checkpoints_kept: 3,
            short_every: Duration::from_secs(10),
            short_hold: Duration::from_secs(2),
            long_every: 6 * HOUR,
            long_hold: HOUR,
            max_disk_bytes: 200 * GIB,
            engine: EngineSettings::default(),
            label: None,
            commit: None,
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
/// also in `end.json`.
pub fn run(
    settings: &SoakSettings,
    progress: impl FnMut(&Window) + Send,
) -> Result<End, BenchError> {
    settings.check()?;
    let layout = Layout::new(&settings.dir);
    if layout.db().exists() {
        return Err(BenchError::Check(format!(
            "soak: {} holds a database already; a soak starts on an empty directory",
            layout.db().display()
        )));
    }
    for dir in [layout.db(), layout.checkpoints()] {
        std::fs::create_dir_all(&dir)
            .map_err(|error| BenchError::io(format!("creating {}", dir.display()), error))?;
    }
    let settings = settings.clone();
    let ended = std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("lignin-soak".to_string())
            .stack_size(STACK_BYTES)
            .spawn_scoped(scope, || soak(&settings, &layout, progress))
            .map_err(|error| BenchError::io("starting the soak's thread", error))?
            .join()
            .map_err(|_| BenchError::Check("the soak's thread panicked".to_string()))
    })?;
    let end = match ended {
        Ok(reason) => End {
            result: "done".to_string(),
            reason,
            at_unix: super::run::unix_now(),
        },
        Err(error) => End {
            result: "failed".to_string(),
            reason: error.to_string(),
            at_unix: super::run::unix_now(),
        },
    };
    write_json(&layout.end(), &end)?;
    Ok(end)
}

/// A snapshot that is held.
struct Held<'db> {
    transaction: Transaction<'db, LigninEngine>,
    opened_s: f64,
    live: Range<u64>,
    root: [u8; 32],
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
    snapshots_closed: u64,
    snapshot_reads: u64,
    latest_reads: u64,
    samples: Vec<Sample>,
}

impl Gathering {
    fn window(&mut self, index: u64, end_s: f64, behind_s: f64, long: Option<f64>) -> Window {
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
            snapshots_closed: self.snapshots_closed,
            snapshot_reads: self.snapshot_reads,
            latest_reads: self.latest_reads,
            long_snapshot_age_s: long,
            samples: samples.len() as u64,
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
    })
}

/// Reads the document `index` of `churn` through `transaction` (the latest
/// state where it is `None`): it must be there, an item of the documents'
/// size.
fn read_document(
    grove: &GroveDb<LigninEngine>,
    churn: &Churn,
    primary: &GrovePath,
    index: u64,
    transaction: Option<&Transaction<'_, LigninEngine>>,
    what: &str,
    grove_version: &GroveVersion,
) -> Result<(), BenchError> {
    let documents = churn.documents();
    let id = documents.document_id(churn.seed(), index);
    let found = grove
        .get(primary.as_slice(), &id, transaction, grove_version)
        .value;
    match found {
        Ok(Element::Item(body, _)) if body.len() == documents.document_size as usize => Ok(()),
        other => Err(BenchError::Check(format!(
            "a read through {what} of document {index}, which it holds, found {other:?}"
        ))),
    }
}

/// Applies `ops` in one transaction and commits it: the time of the whole
/// block and of its commit, in milliseconds.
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
    let commit = committing.elapsed();
    no_failure(&grove.engine().database().stats())?;
    Ok((ms(began.elapsed()), ms(commit)))
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1e3
}

/// The soak itself, on its thread: returns why it ended as done.
fn soak(
    settings: &SoakSettings,
    layout: &Layout,
    mut progress: impl FnMut(&Window),
) -> Result<String, BenchError> {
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
    apply_block(&grove, &churn.setup(), grove_version)?;
    while let Some(block) = churn.load_block() {
        apply_block(&grove, &block, grove_version)?;
    }
    header.load_s = Some(loading.elapsed().as_secs_f64());
    header.churn_started_at_unix = Some(super::run::unix_now());
    write_json(&layout.header(), &header)?;

    let mut windows = OpenOptions::new()
        .create(true)
        .append(true)
        .open(layout.windows())
        .map_err(|error| BenchError::io("opening windows.jsonl", error))?;
    let started = Instant::now();
    let now_s = || started.elapsed().as_secs_f64();
    let secs = |duration: Duration| duration.as_secs_f64();
    let rate = settings.blocks_per_second;
    let interval = (rate > 0.0).then(|| 1.0 / rate);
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
    let mut kept: VecDeque<(PathBuf, [u8; 32])> = VecDeque::new();
    let mut checkpoints_made = 0u64;
    let mut blocks = 0u64;
    let mut behind_s = 0.0;

    let reason = loop {
        let at = now_s();
        if at >= secs(settings.duration) {
            break format!("the duration of {:?} is reached", settings.duration);
        }
        if let Some(interval) = interval {
            let due = blocks as f64 * interval;
            match due - at {
                wait if wait > 0.0 => {
                    std::thread::sleep(Duration::from_secs_f64(wait));
                    behind_s = 0.0;
                }
                late => behind_s = -late,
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
            read_document(
                &grove,
                &churn,
                &primary,
                index,
                None,
                "the latest state",
                grove_version,
            )?;
            gathering.latest_reads += 1;
        }
        for (held, what) in [(&short, "a short snapshot"), (&long, "the long snapshot")] {
            if let Some(held) = held {
                let index = churn.pick(&held.live);
                read_document(
                    &grove,
                    &churn,
                    &primary,
                    index,
                    Some(&held.transaction),
                    what,
                    grove_version,
                )?;
                gathering.snapshot_reads += 1;
            }
        }

        let at = now_s();
        for (slot, every, hold, due, what) in [
            (
                &mut short,
                settings.short_every,
                settings.short_hold,
                &mut next.short,
                "a short snapshot",
            ),
            (
                &mut long,
                settings.long_every,
                settings.long_hold,
                &mut next.long,
                "the long snapshot",
            ),
        ] {
            match slot {
                Some(held) if at - held.opened_s >= secs(hold) => {
                    let held = slot.take().expect("a held snapshot");
                    let root = grove
                        .root_hash(Some(&held.transaction), grove_version)
                        .value?;
                    if root != held.root {
                        return Err(BenchError::Check(format!(
                            "{what} opened at {:.0} s read the root hash {} at its open and {} at \
                             its close",
                            held.opened_s,
                            hex::encode(held.root),
                            hex::encode(root)
                        )));
                    }
                    gathering.snapshots_closed += 1;
                }
                None if at >= *due => {
                    let transaction = grove.start_snapshot_read_transaction();
                    let root = grove.root_hash(Some(&transaction), grove_version).value?;
                    *slot = Some(Held {
                        transaction,
                        opened_s: at,
                        live: live.clone(),
                        root,
                    });
                    *due += secs(every);
                }
                _ => {}
            }
        }

        if at >= next.checkpoint {
            next.checkpoint += secs(settings.checkpoint_every);
            let root = grove.root_hash(None, grove_version).value?;
            let path = layout.checkpoints().join(format!("{checkpoints_made:08}"));
            checkpoints_made += 1;
            let made = Instant::now();
            grove.create_checkpoint(&path)?;
            gathering.checkpoint_ms.push(ms(made.elapsed()));
            kept.push_back((path, root));
            while kept.len() > settings.checkpoints_kept {
                let (path, root) = kept.pop_front().expect("a kept checkpoint");
                verify_checkpoint(&path, root, grove_version)?;
                GroveDb::<LigninEngine>::delete_checkpoint_with_engine(&path)?;
                gathering.checkpoints_verified += 1;
            }
        }

        if at >= next.sample {
            next.sample += secs(settings.sample);
            let taken = sample(&grove, layout, at)?;
            write_json(&layout.latest(), &taken)?;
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
            if layout.stop().exists() {
                break format!("{} was found at {at:.0} s", layout.stop().display());
            }
        }

        if at >= next.window {
            next.window += secs(settings.window);
            let age = long.as_ref().map(|held| at - held.opened_s);
            let window = gathering.window(window_index, at, behind_s, age);
            window_index += 1;
            append_window(&mut windows, &window)?;
            progress(&window);
        }
    };
    // The window under way, if it holds a sample.
    if !gathering.samples.is_empty() {
        let at = now_s();
        let age = long.as_ref().map(|held| at - held.opened_s);
        let window = gathering.window(window_index, at, behind_s, age);
        append_window(&mut windows, &window)?;
        progress(&window);
    }
    drop((short, long));
    drop(grove);
    Ok(reason)
}

/// When each thing is due next, in seconds since the churn began.
struct Due {
    window: f64,
    sample: f64,
    checkpoint: f64,
    short: f64,
    long: f64,
}

fn append_window(windows: &mut File, window: &Window) -> Result<(), BenchError> {
    let line = serde_json::to_string(window)
        .map_err(|error| BenchError::Check(format!("encoding a window: {error}")))?;
    writeln!(windows, "{line}")
        .and_then(|()| windows.flush())
        .map_err(|error| BenchError::io("writing windows.jsonl", error))
}

/// Opens the checkpoint in `path` and checks that its root hash is `root`.
fn verify_checkpoint(
    path: &Path,
    root: [u8; 32],
    grove_version: &GroveVersion,
) -> Result<(), BenchError> {
    let checkpoint = GroveDb::<LigninEngine>::open_checkpoint_with_engine(path)?;
    let found = checkpoint.root_hash(None, grove_version).value?;
    drop(checkpoint);
    match found == root {
        true => Ok(()),
        false => Err(BenchError::Check(format!(
            "the checkpoint {} has the root hash {}, and the database had {} when it was made",
            path.display(),
            hex::encode(found),
            hex::encode(root)
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A soak of seconds: 200 documents, a window every half second.
    fn short(dir: &Path) -> SoakSettings {
        SoakSettings {
            duration: Duration::from_secs(14),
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
            long_every: Duration::from_secs(4),
            long_hold: Duration::from_millis(1500),
            commit: Some("test".to_string()),
            ..SoakSettings::seven_days(dir.to_path_buf())
        }
    }

    /// A short soak runs to its duration and records what the check needs:
    /// every window has samples and blocks, checkpoints were made, opened
    /// and deleted, snapshots were held, read through and closed, and the
    /// check decides every bound over the records.
    #[test]
    fn a_short_soak_runs_to_its_duration_and_records_every_window() {
        let dir = tempfile::tempdir().unwrap();
        let settings = short(dir.path());
        let mut seen = 0;
        let end = run(&settings, |_| seen += 1).unwrap();
        assert_eq!(end.result, "done", "{end:?}");
        assert!(end.reason.starts_with("the duration"), "{end:?}");
        let (header, windows, read_end) = check::read(dir.path()).unwrap();
        assert_eq!(read_end, Some(end));
        assert_eq!(seen, windows.len());
        assert_eq!(header.documents, 200);
        assert!(header.load_s.is_some() && header.churn_started_at_unix.is_some());
        assert!(windows.len() >= 20, "{} windows", windows.len());
        for (index, window) in windows.iter().enumerate() {
            assert_eq!(window.index, index as u64);
            assert!(window.samples > 0 && window.blocks > 0, "{window:?}");
            assert_eq!(window.transitions, 10 * window.blocks);
            assert_eq!(window.latest_reads, 2 * window.blocks);
            assert_eq!(window.block_ms.count, window.blocks);
            assert!(window.db_bytes.mean > 0.0 && window.last.segment_bytes > 0);
            assert!((0.0..=100.0).contains(&window.dead_percent.max));
        }
        let total = |of: fn(&Window) -> u64| windows.iter().map(of).sum::<u64>();
        assert!(total(|w| w.checkpoint_ms.count) >= 20);
        assert!(total(|w| w.checkpoints_verified) >= 18);
        assert!(total(|w| w.snapshots_closed) >= 20);
        assert!(total(|w| w.snapshot_reads) > 0);
        assert!(windows.iter().any(|w| w.long_snapshot_age_s.is_some()));
        assert!(windows.iter().any(|w| w.long_snapshot_age_s.is_none()));
        let kept = std::fs::read_dir(Layout::new(dir.path()).checkpoints()).unwrap();
        assert_eq!(kept.count(), 2, "the last two checkpoints are kept");
        let bounds = check::bounds(&header, &windows, Some(("done", "the duration")));
        let pending: Vec<_> = bounds
            .iter()
            .filter(|bound| bound.holds.is_none())
            .collect();
        assert!(pending.is_empty(), "{pending:?}");
        let (report, _) = check::report(&header, &windows, read_end.as_ref());
        assert!(
            report.contains("last window") && report.contains("verdict: "),
            "{report}"
        );
    }

    /// A stop file ends the run as done at the next sample.
    #[test]
    fn a_stop_file_ends_the_soak_as_done() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(Layout::new(dir.path()).stop(), b"").unwrap();
        let end = run(&short(dir.path()), |_| {}).unwrap();
        assert_eq!(end.result, "done");
        assert!(end.reason.contains("STOP was found"), "{end:?}");
        let (_, windows, _) = check::read(dir.path()).unwrap();
        assert_eq!(windows.len(), 1, "the window under way is written");
        let again = run(&short(dir.path()), |_| {}).unwrap_err();
        assert!(
            again.to_string().contains("holds a database already"),
            "{again}"
        );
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
        assert!(
            end.reason.contains("more than the soak's bound of 1"),
            "{end:?}"
        );
        let layout = Layout::new(dir.path());
        assert!(std::fs::read_dir(layout.db()).unwrap().count() > 0);
        let (_, _, read_end) = check::read(dir.path()).unwrap();
        assert_eq!(read_end, Some(end));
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
