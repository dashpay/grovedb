//! The harness's engine over LigninDB: `GroveDb` on `LigninEngine`, as
//! `Engine::open` sets it up, with the options a node gets by default
//! unless the run sets one.
//!
//! Every count comes from one reading of the engine's stats, taken
//! where a phase begins and ends: [`Counters::from`] of
//! `lignin_store::stats::StoreStats`, but for the cleaner's bytes, which
//! are the sum of the cleaner's own counts in that reading (the details
//! below say why). After a commit the harness reads the two
//! gauges below, and with [`Pace::Block`] it reads the stats while it
//! waits; nothing else is collected between the commits of a phase.
//!
//! The background work counts as idle once a turn of write-back that
//! began after the wait did has ended, no value waits for its place, and
//! fifty readings, each at least a fiftieth of the quiet time after the one
//! before, found no turn of write-back under way from its beginning to its
//! end, while no reading since the
//! first of them found another count of what write-back, the cleaner and the
//! reclaimer have written, moved and given back. Write-back takes a turn
//! every idle time also where nothing is left to do, so a reading that meets
//! one is not of the fifty and does not begin them anew: only what the turn
//! has done says whether it was work (`Quiet`). How often a reading meets
//! one is not the share of the time that turns take: macOS wakes threads
//! whose sleeps end at about the same time together, and 38 in 1,000 readings
//! met a turn there, where 2 in 1,000 did that were made 3 ms after waking.
//! The quiet time is a second, or three idle times of
//! the engine's loops where that is longer. That is a sample of those
//! counts and no more: the one turn the harness witnesses is
//! write-back's, and it cannot tell whether the cleaner or the reclaimer
//! ran in that time, nor that nothing is left for them. Pages that
//! write-back leaves for a later turn ([`FlushConfig::max_deferred`])
//! wait on: they are written in a later phase, at a table checkpoint or
//! when the database is closed, and counted where they are written.
//!
//! **A turn of the background work that failed ends the run.** A session
//! counts the failed turns of write-back, the cleaner and the reclaimer
//! from 0 (`DbStats::background`), and write-back tells a turn's failure
//! in one step with its end (`Watch::turns_failed`). The harness refuses
//! a reading in which one of those counts is not 0, where it reads the
//! stats: after every commit ([`Engine::settle`]), at each look of its
//! two waits, and where it reads the counters. A failure after the last
//! such reading of a session is not seen.
//!
//! # Details
//!
//! [`Engine::details`] says where the bytes of the [`Counters`] went
//! ([`DETAIL_IDS`]), from the reading [`Engine::counters`] took last, so
//! the two are of one moment:
//!
//! - `log_group_bytes`, `log_page_step_bytes` and `log_mark_bytes` add up
//!   to the bytes logged;
//! - `segment_bytes`, `value_log_bytes`, `regroup_bytes` and
//!   `table_checkpoint_bytes` add up to the flush bytes. `segment_bytes`
//!   is every block that write-back appended, also one whose link the
//!   page table then refused;
//! - `cleaner_block_bytes` and `cleaner_value_bytes` add up to the
//!   compaction bytes, which the harness takes as their sum and not from
//!   `StoreStats::cleaner_bytes`. The store counts a block when the
//!   cleaner appends it. The cleaner counts it once it has pointed the
//!   page at the copy or found the link gone, and the values of a file
//!   once its pass over the file has ended. A copy that is appended and
//!   not counted so yet is in no row until it is, in however many
//!   readings, and the store's count can be ahead of the rows by it.
//!
//! [`Engine::gauges`] says what stood after the commits of a phase
//! ([`GAUGE_IDS`]), read once after every commit, before anything is
//! waited for, each as the mean and the most over the phase's commits:
//! the log that no table checkpoint covers (`Watch::log_held`), which is
//! about what a recovery after a crash at that moment replays (it also
//! reads the headers of the log's files, and what a file holds before
//! the first group that is not covered), and the page versions that wait
//! to be written back as write-back tells them (`Watch::unwritten`,
//! which a pass that is under way has not brought up to date).
//!
//! **What no count holds.** The engine also writes its manifest anew
//! whenever the files it names or their lengths change, a footer at the
//! end of each sealed segment, and a header at the start of each log
//! file, segment and value-log file. None of them is in
//! [`Counters::physical_bytes`] (a table-checkpoint file is counted
//! whole, its header with it). On Linux the
//! `process_write_bytes_per_transition` row is another count of what the
//! process wrote, with them in it. It is a check beside the engine's
//! counts and not their sum plus those bytes: the file system counts the
//! pages it writes, not the appends.
//!
//! # Settings
//!
//! A run hands its [`EngineSettings`] (`--set KEY=VALUE`) to
//! [`Tuning::new`], which makes the [`Options`] the database is opened
//! with. A key that is not given leaves the engine's default. The
//! thresholds of write-back are those of a store with pages of the
//! default size, which is what the harness creates.
//!
//! | Key | What it sets |
//! | --- | --- |
//! | `cache_mb` | [`Options::cache_size`] |
//! | `log_file_mb` | [`Options::log_file_len`] |
//! | `chain_deltas` | [`FlushConfig::max_chain_deltas`] |
//! | `chain_bytes` | [`FlushConfig::max_chain_bytes`] |
//! | `segment_mb` | [`FlushConfig::segment_len`] |
//! | `deferred` | [`FlushConfig::max_deferred`] |
//! | `unwritten` | [`FlushConfig::max_unwritten`] |
//! | `log_held_mb` | [`FlushConfig::max_log_held`] |
//! | `checkpoint_log_mb` | [`FlushConfig::checkpoint_log_bytes`] |
//! | `flush_idle_ms` | [`FlushConfig::idle`] |
//! | `cleaner_target` | [`CleanerConfig::target_dead_percent`] |
//! | `cleaner_value_target` | [`CleanerConfig::value_dead_percent`] |
//! | `cleaner_value_floor` | [`CleanerConfig::value_min_file_dead_percent`] |
//! | `cleaner_value_ceiling` | [`CleanerConfig::value_ceiling_dead_percent`] |
//! | `cleaner_checkpoint_dead` | [`CleanerConfig::checkpoint_dead_percent`] |
//! | `cleaner_seal_dead` | [`CleanerConfig::seal_dead_percent`] |
//! | `cleaner_max_segment` | [`CleanerConfig::max_segment_percent`] |
//! | `cleaner_min_segment_kb` | [`CleanerConfig::min_segment_len`] |
//! | `cleaner_pass_mb` | [`CleanerConfig::max_pass_bytes`] |
//! | `cleaner_segment_mb` | [`CleanerConfig::segment_len`] |
//! | `cleaner_idle_ms` | [`CleanerConfig::idle`] |
//! | `pace` | [`Pace`]: `free` (the default) or `block` |
//!
//! A share is at most 100, and a length or a time is not 0. An idle time
//! is a minute at most, so that the wait for the background work stays
//! within its bound. `chain_deltas` and `deferred` can be 0.
//!
//! # Pace
//!
//! Write-back is woken by every commit, and a turn of it writes the pages
//! that are due as one block each. A harness that applies blocks back to
//! back commits faster than blocks arrive in use, so how many commits a
//! turn finds follows the machine. With [`Pace::Block`],
//! [`Engine::settle`] waits after every commit, outside every timed
//! region, until a turn of write-back that began after the commit has
//! ended and no value waits for its place: write-back has then had a turn
//! for each block by itself, in which it wrote the pages it did not leave
//! for a later turn. The cleaner and the reclaimer are not waited for, so
//! what they write still follows their timing.

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use grovedb::{GroveDb, LigninEngine, PathQuery, Transaction};
use grovedb_costs::{CostContext, OperationCost};
use grovedb_version::version::GroveVersion;
use lignin_format::PageSize;
use lignin_store::{cleaner::CleanerConfig, flush::FlushConfig};
use lignindb::{db::DbStats, Options};

use super::{
    engine::{Block, Counters, Detail, Engine, EngineSettings, Space},
    machine::CpuClocks,
    BenchError,
};
use crate::workload::{apply, Op, Outcome, TransactionOp};

/// GroveDB on LigninDB, as `GroveDb::open_with_engine` sets it up, or as
/// the run's settings ask.
pub struct LigninDbEngine {
    db: GroveDb<LigninEngine>,
    dir: PathBuf,
    /// The bytes of the pool.
    cache_size: usize,
    pace: Pace,
    /// How long the background work must have done nothing to be idle.
    quiet: Duration,
    /// The reading [`Engine::counters`] took last.
    read: Option<DbStats>,
    /// What stood after each commit since the gauges were last read.
    stood: Stood,
}

/// What stood after the commits that were looked at: the bytes of log that
/// no table checkpoint covered, and the page versions that waited.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Stood {
    looks: u64,
    log_held: (u128, u64),
    waiting: (u128, u64),
}

impl Stood {
    fn look(&mut self, log_held: u64, waiting: u64) {
        self.looks += 1;
        self.log_held = (
            self.log_held.0 + u128::from(log_held),
            self.log_held.1.max(log_held),
        );
        self.waiting = (
            self.waiting.0 + u128::from(waiting),
            self.waiting.1.max(waiting),
        );
    }

    /// The mean and the most of each, in the order of [`GAUGE_IDS`].
    fn gauges(&self) -> Vec<Detail> {
        const SOURCE: &str = "lignindb engine: read after every commit of the phase";
        let mean =
            |sum: u128| u64::try_from(sum / u128::from(self.looks.max(1))).unwrap_or(u64::MAX);
        let read = [
            ("B", mean(self.log_held.0)),
            ("B", self.log_held.1),
            ("versions", mean(self.waiting.0)),
            ("versions", self.waiting.1),
        ];
        GAUGE_IDS
            .into_iter()
            .zip(read)
            .map(|(id, (unit, total))| Detail {
                id,
                unit,
                total,
                source: SOURCE,
            })
            .collect()
    }
}

/// The ids of the gauges, in the order [`Engine::gauges`] gives them.
pub const GAUGE_IDS: [&str; 4] = [
    "log_held_mean",
    "log_held_max",
    "page_versions_waiting_mean",
    "page_versions_waiting_max",
];

/// How long [`Engine::wait_for_background`] and a paced commit wait at most.
const BACKGROUND_TIMEOUT: Duration = Duration::from_secs(1800);
/// Readings of the stats between two turns of write-back, a fiftieth of the
/// quiet time apart or more, before which nothing may have been done.
const IDLE_POLLS: u32 = 50;
/// The shortest quiet time.
const QUIET: Duration = Duration::from_secs(1);
/// How long a paced commit sleeps between two looks at write-back.
const PACE_POLL_INTERVAL: Duration = Duration::from_micros(250);
/// The longest idle time a setting can give a loop of the engine: the
/// quiet time is three of them, well within [`BACKGROUND_TIMEOUT`].
const MAX_IDLE: Duration = Duration::from_secs(60);

/// When the harness lets the next block begin.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pace {
    /// At once: blocks are applied back to back.
    #[default]
    Free,
    /// Once write-back has had a turn that began after the block's
    /// commit.
    Block,
}

/// What a run's [`EngineSettings`] ask of LigninDB.
#[derive(Clone, Debug)]
pub struct Tuning {
    /// How the database is opened.
    pub options: Options,
    /// When the next block begins.
    pub pace: Pace,
}

fn refused(key: &str, what: &str, value: &str) -> BenchError {
    BenchError::Check(format!("the setting {key} takes {what}, not {value:?}"))
}

/// A count or a length, which is not 0.
fn number<T: std::str::FromStr + Default + PartialEq>(
    key: &str,
    value: &str,
) -> Result<T, BenchError> {
    value
        .parse()
        .ok()
        .filter(|number| *number != T::default())
        .ok_or_else(|| refused(key, "a number above 0", value))
}

/// A length given in units of `unit` bytes.
fn bytes(key: &str, value: &str, unit: u64) -> Result<u64, BenchError> {
    number::<u64>(key, value)?
        .checked_mul(unit)
        .ok_or_else(|| refused(key, "a length that fits 64 bits", value))
}

fn in_memory(key: &str, value: &str, unit: u64) -> Result<usize, BenchError> {
    usize::try_from(bytes(key, value, unit)?)
        .map_err(|_| refused(key, "a length that fits this machine's memory", value))
}

/// A share in a hundred.
fn percent(key: &str, value: &str) -> Result<u8, BenchError> {
    value
        .parse()
        .ok()
        .filter(|percent| *percent <= 100)
        .ok_or_else(|| refused(key, "a share from 0 to 100", value))
}

/// An idle time, which is not 0 and at most [`MAX_IDLE`].
fn millis(key: &str, value: &str) -> Result<Duration, BenchError> {
    (value.parse().ok().map(Duration::from_millis))
        .filter(|idle| !idle.is_zero() && *idle <= MAX_IDLE)
        .ok_or_else(|| refused(key, "a time from 1 to 60000 ms", value))
}

const MIB: u64 = 1 << 20;

impl Tuning {
    /// The options `settings` give. A key that names no setting of
    /// LigninDB, and a value its setting cannot take, are refused.
    pub fn new(settings: &EngineSettings) -> Result<Self, BenchError> {
        let mut options = Options::default();
        let mut flush = FlushConfig::new(PageSize::DEFAULT);
        let mut cleaner = CleanerConfig::new();
        let mut pace = Pace::Free;
        let (mut flush_set, mut cleaner_set) = (false, false);
        for (key, value) in settings.pairs() {
            match key {
                "cache_mb" => options.cache_size = in_memory(key, value, MIB)?,
                "log_file_mb" => options.log_file_len = Some(bytes(key, value, MIB)?),
                "pace" => {
                    pace = match value {
                        "free" => Pace::Free,
                        "block" => Pace::Block,
                        _ => return Err(refused(key, "free or block", value)),
                    }
                }
                "chain_deltas" | "chain_bytes" | "segment_mb" | "deferred" | "unwritten"
                | "log_held_mb" | "checkpoint_log_mb" | "flush_idle_ms" => {
                    flush_set = true;
                    // No delta at all, and no page left for a later turn,
                    // are thresholds of write-back.
                    let count = || value.parse().map_err(|_| refused(key, "a number", value));
                    match key {
                        "chain_deltas" => flush.max_chain_deltas = count()?,
                        "deferred" => flush.max_deferred = count()?,
                        "chain_bytes" => flush.max_chain_bytes = number(key, value)?,
                        "segment_mb" => flush.segment_len = bytes(key, value, MIB)?,
                        "unwritten" => flush.max_unwritten = number(key, value)?,
                        "log_held_mb" => flush.max_log_held = bytes(key, value, MIB)?,
                        "checkpoint_log_mb" => flush.checkpoint_log_bytes = bytes(key, value, MIB)?,
                        _ => flush.idle = millis(key, value)?,
                    }
                }
                "cleaner_target"
                | "cleaner_value_target"
                | "cleaner_value_floor"
                | "cleaner_value_ceiling"
                | "cleaner_checkpoint_dead"
                | "cleaner_seal_dead"
                | "cleaner_max_segment"
                | "cleaner_min_segment_kb"
                | "cleaner_pass_mb"
                | "cleaner_segment_mb"
                | "cleaner_idle_ms" => {
                    cleaner_set = true;
                    match key {
                        "cleaner_target" => cleaner.target_dead_percent = percent(key, value)?,
                        "cleaner_value_target" => cleaner.value_dead_percent = percent(key, value)?,
                        "cleaner_value_floor" => {
                            cleaner.value_min_file_dead_percent = percent(key, value)?
                        }
                        "cleaner_value_ceiling" => {
                            cleaner.value_ceiling_dead_percent = percent(key, value)?
                        }
                        "cleaner_checkpoint_dead" => {
                            cleaner.checkpoint_dead_percent = percent(key, value)?
                        }
                        "cleaner_seal_dead" => cleaner.seal_dead_percent = percent(key, value)?,
                        "cleaner_max_segment" => cleaner.max_segment_percent = percent(key, value)?,
                        "cleaner_min_segment_kb" => {
                            cleaner.min_segment_len = bytes(key, value, 1 << 10)?
                        }
                        "cleaner_pass_mb" => cleaner.max_pass_bytes = bytes(key, value, MIB)?,
                        "cleaner_segment_mb" => cleaner.segment_len = bytes(key, value, MIB)?,
                        _ => cleaner.idle = millis(key, value)?,
                    }
                }
                _ => {
                    return Err(BenchError::Check(format!(
                        "LigninDB has no setting {key:?}"
                    )));
                }
            }
        }
        options.flush = flush_set.then_some(flush);
        options.cleaner = cleaner_set.then_some(cleaner);
        Ok(Tuning { options, pace })
    }

    /// How long the background work must have done nothing to be idle:
    /// [`QUIET`], or three of the longest idle time of its loops where
    /// that is longer, which is time enough for a turn of a loop that
    /// its idle time wakes.
    fn quiet(&self) -> Duration {
        let flush = self.options.flush.map(|flush| flush.idle);
        let cleaner = self.options.cleaner.map(|cleaner| cleaner.idle);
        let idle = [
            flush.unwrap_or(FlushConfig::new(PageSize::DEFAULT).idle),
            cleaner.unwrap_or(CleanerConfig::new().idle),
            self.options.idle,
        ];
        QUIET.max(3 * idle.into_iter().max().unwrap_or_default())
    }
}

/// What of the stats moves while the background work has something to
/// do: the values that wait for their place, and everything that write-back,
/// the cleaner and the reclaimer have written, moved and given back. How
/// often the reclaimer
/// found a page that the latest commit wrote is not in it: it frees such a
/// page after the next commit, and until then it looks again and again and
/// does nothing. What else held a page back passes without a commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Background {
    pending_value_bytes: usize,
    written: [u64; 4],
    cleaned: [u64; 9],
    reclaimed: (lignindb::db::ReclaimStats, u64),
}

impl Background {
    fn of(stats: &DbStats) -> Self {
        let (store, cleaner) = (&stats.store, &stats.cleaner);
        Background {
            pending_value_bytes: store.watch.pending_value_bytes,
            written: [
                store.log_bytes,
                store.flush_bytes,
                store.cleaner_bytes,
                store.flush.log_files_dropped,
            ],
            cleaned: [
                cleaner.links_trimmed,
                cleaner.bytes_moved,
                cleaner.bytes_lost,
                cleaner.segments_retired,
                cleaner.segments_dropped,
                cleaner.segments_sealed,
                cleaner.value_bytes_copied,
                cleaner.value_files_closed,
                cleaner.value_files_dropped,
            ],
            reclaimed: (work_of(stats.reclaimed), stats.ids_released),
        }
    }
}

/// The numbers of the turns of write-back that began and ended last.
fn turns(stats: &DbStats) -> (u64, u64) {
    (stats.store.watch.turns_begun, stats.store.watch.turns_ended)
}

/// Whether a turn of write-back was under way at some time from the reading
/// that found the turns `before` to the end of the one that found those
/// `after`. One reading does not tell: it takes the counts first and the
/// turns last, so a turn that it shows as ended may have written behind the
/// counts. Where no turn was met, the counts of the second reading have
/// everything that turns have written up to its end.
fn met_a_turn(before: (u64, u64), after: (u64, u64)) -> bool {
    before.0 != before.1 || after != before
}

/// What the readings of a wait for the background work have found, one
/// after another. It has no clock, so what it says of a row of readings
/// depends on nothing else.
#[derive(Debug)]
struct Quiet {
    last: Background,
    /// The readings with no turn under way since something moved.
    readings: u32,
    /// The two readings between which something moved last.
    moved: Option<(Background, Background)>,
}

impl Quiet {
    fn since(first: Background) -> Quiet {
        Quiet {
            last: first,
            readings: 0,
            moved: None,
        }
    }

    /// Takes the next reading, and returns whether it found work.
    ///
    /// Counts that changed, or a value that waits, are work, also while a
    /// turn is `under_way` ([`met_a_turn`]). Such a turn by itself is neither
    /// work nor rest: it may be one that finds nothing to do, and it may
    /// write at its end. So its reading counts for nothing where nothing
    /// changed, and what it writes later is found by a later one.
    fn read(&mut self, under_way: bool, now: Background) -> bool {
        let work = now != self.last || now.pending_value_bytes > 0;
        if work {
            self.moved = Some((self.last, now));
            self.readings = 0;
        } else if !under_way {
            self.readings += 1;
        }
        self.last = now;
        work
    }

    /// Whether the background work is idle.
    fn is_idle(&self) -> bool {
        self.readings >= IDLE_POLLS
    }
}

/// What of `reclaimed` was work.
fn work_of(reclaimed: lignindb::db::ReclaimStats) -> lignindb::db::ReclaimStats {
    lignindb::db::ReclaimStats {
        blocked_by_newborn: 0,
        ..reclaimed
    }
}

/// Refuses a reading of the stats in which a turn of the background
/// work has failed in the session. The session counts from 0, and
/// write-back's own count is told with the end of the turn that failed.
pub(crate) fn no_failure(stats: &DbStats) -> Result<(), BenchError> {
    let background = &stats.background;
    let failed = [
        background.write_back_errors,
        background.reclaim_errors,
        background.cleaner_errors,
        stats.store.watch.turns_failed,
    ];
    match failed == [0; 4] {
        true => Ok(()),
        false => Err(BenchError::Check(format!(
            "LigninDB's background work failed during the run: {} turns of write-back, {:?}",
            stats.store.watch.turns_failed, background
        ))),
    }
}

/// The bytes of the copies whose outcome the cleaner has counted: the
/// blocks it moved, those whose link was gone when their copy was made,
/// and the values it copied.
fn cleaner_copied(stats: &DbStats) -> u64 {
    let cleaner = &stats.cleaner;
    cleaner.bytes_moved + cleaner.bytes_lost + cleaner.value_bytes_copied
}

/// The ids of the details, in the order [`Engine::details`] gives them.
pub const DETAIL_IDS: [&str; 53] = [
    "log_group_bytes",
    "log_page_step_bytes",
    "log_page_steps",
    "log_mark_bytes",
    "log_inserts",
    "log_insert_bytes",
    "log_removes",
    "log_values",
    "log_value_bytes",
    "log_values_carried",
    "log_value_bytes_carried",
    "segment_bytes",
    "base_blocks",
    "base_payload_bytes",
    "delta_blocks",
    "delta_payload_bytes",
    "consolidations",
    "flat_blocks",
    "flat_block_bytes",
    "runs_refused",
    "chains_read",
    "chain_blocks_read",
    "versions_held_for_readers",
    "value_log_bytes",
    "values_appended",
    "value_payload_bytes",
    "regroup_bytes",
    "values_regrouped",
    "regroup_copies_left",
    "regroup_left_bytes",
    "values_given_up",
    "table_checkpoint_bytes",
    "table_checkpoints",
    "log_files_dropped",
    "room_waits",
    "cleaner_block_bytes",
    "cleaner_blocks_moved",
    "cleaner_value_bytes",
    "cleaner_values_moved",
    "cleaner_bytes_trimmed",
    "cleaner_bytes_dropped",
    "cleaner_segments_dropped",
    "cleaner_value_files_dropped",
    "cleaner_checkpoints",
    "pages_freed",
    "value_reads",
    "block_reads",
    "block_read_bytes",
    "pool_evictions",
    "pool_overflows",
    "pool_releases",
    "pool_loads_overtaken",
    "pool_misses",
];

/// Where the bytes of [`Counters`] went, and what the background work did
/// for them, as running totals.
fn details(stats: &DbStats) -> Vec<Detail> {
    let (log, flush, cleaner) = (&stats.store.log, &stats.store.flush, &stats.cleaner);
    const LOG: &str = "lignindb engine counters: the log's appends by kind";
    const GROUPS: &str = "lignindb engine counters: what the commit groups carry";
    const FLUSH: &str = "lignindb engine counters: write-back";
    const CLEANER: &str = "lignindb engine counters: the cleaner";
    const RECLAIMER: &str = "lignindb engine counters: the reclaimer";
    const VALUES: &str = "lignindb engine counters: values read from the value log";
    const BLOCKS: &str = "lignindb engine counters: blocks read from segments by their locations";
    const POOL: &str = "lignindb engine counters: the buffer pool's frames";
    let totals = [
        ("B", log.group_bytes, LOG),
        ("B", log.change_bytes, LOG),
        ("records", log.changes, LOG),
        ("B", log.mark_bytes, LOG),
        ("records", flush.insert_records, GROUPS),
        ("B", flush.insert_record_bytes, GROUPS),
        ("records", flush.remove_records, GROUPS),
        ("values", flush.values_logged, GROUPS),
        ("B", flush.value_logged_bytes, GROUPS),
        ("values", stats.commits.values_carried, GROUPS),
        ("B", stats.commits.value_bytes_carried, GROUPS),
        ("B", flush.appended_bytes, FLUSH),
        ("blocks", flush.base_blocks, FLUSH),
        ("B", flush.base_bytes, FLUSH),
        ("blocks", flush.delta_blocks, FLUSH),
        ("B", flush.delta_bytes, FLUSH),
        ("blocks", flush.consolidations, FLUSH),
        ("blocks", flush.flat_blocks, FLUSH),
        ("B", flush.flat_stored_bytes, FLUSH),
        ("blocks", flush.runs_refused, FLUSH),
        ("pages", flush.chains_read, FLUSH),
        ("blocks", flush.chain_blocks_read, FLUSH),
        ("versions", flush.held_for_readers, FLUSH),
        ("B", flush.value_stored_bytes, FLUSH),
        ("values", flush.values_appended, FLUSH),
        ("B", flush.value_bytes, FLUSH),
        ("B", flush.regroup_stored_bytes, FLUSH),
        ("values", flush.values_regrouped, FLUSH),
        ("values", flush.regroup_copies_left, FLUSH),
        ("B", flush.regroup_left_bytes, FLUSH),
        ("values", flush.values_given_up, FLUSH),
        ("B", flush.checkpoint_bytes, FLUSH),
        ("checkpoints", flush.checkpoints, FLUSH),
        ("files", flush.log_files_dropped, FLUSH),
        ("waits", flush.room_waits, FLUSH),
        ("B", cleaner.bytes_moved + cleaner.bytes_lost, CLEANER),
        ("blocks", cleaner.blocks_moved, CLEANER),
        ("B", cleaner.value_bytes_copied, CLEANER),
        ("values", cleaner.values_moved, CLEANER),
        ("B", cleaner.bytes_trimmed, CLEANER),
        ("B", cleaner.bytes_dropped, CLEANER),
        ("files", cleaner.segments_dropped, CLEANER),
        ("files", cleaner.value_files_dropped, CLEANER),
        ("checkpoints", cleaner.checkpoints, CLEANER),
        ("pages", stats.reclaimed.pages_freed, RECLAIMER),
        ("values", stats.store.value_reads, VALUES),
        ("blocks", stats.store.block_reads, BLOCKS),
        ("B", stats.store.block_read_bytes, BLOCKS),
        ("frames", stats.store.pool.evictions, POOL),
        ("frames", stats.store.pool.overflows, POOL),
        ("frames", stats.store.pool.releases, POOL),
        ("loads", stats.store.pool.overtaken, POOL),
        ("asks", stats.store.pool.misses, POOL),
    ];
    DETAIL_IDS
        .into_iter()
        .zip(totals)
        .map(|(id, (unit, total, source))| Detail {
            id,
            unit,
            total,
            source,
        })
        .collect()
}

/// Whether the bench writes LigninDB through the writer that keeps
/// nothing (`lignindb::writer`): `LIGNIN_BENCH_KEEPS_NOTHING=1`.
fn keeps_nothing() -> bool {
    std::env::var_os("LIGNIN_BENCH_KEEPS_NOTHING").is_some_and(|value| value == "1")
}

/// Whether a block was begun in this process through the writer that
/// keeps nothing.
static BEGAN_KEEPING_NOTHING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// What `what` is refused with under the switch of the writer that
/// keeps nothing: a part of the bench that needs what it wrote kept.
fn kept_none(what: &str) -> BenchError {
    BenchError::Check(format!(
        "LIGNIN_BENCH_KEEPS_NOTHING=1 keeps nothing of what is written, and {what} needs it \
         kept. The switch is for rows over a kept database that is opened once"
    ))
}

/// Refuses `what` under the switch of the writer that keeps nothing
/// ([`kept_none`]), before any of it is run.
pub(super) fn needs_its_writes_kept(what: &str) -> Result<(), BenchError> {
    match keeps_nothing() {
        true => Err(kept_none(what)),
        false => Ok(()),
    }
}

/// The names of the writer's counts, in the order [`counted`] gives them.
const COUNTED: [&str; 51] = [
    "hits",
    "misses",
    "by_key",
    "page_reads_at_writes",
    "hashes",
    "records",
    "made",
    "removed",
    "stated",
    "same",
    "applications",
    "by_key_applications",
    "by_key_lost",
    "by_key_root",
    "by_key_unplaced",
    "roots",
    "roots_by_host",
    "groups",
    "group_bytes",
    "entered",
    "taken_out",
    "found",
    "among_namespaces",
    "through_hosts",
    "directory_read",
    "directory_entry",
    "directory_cursor",
    "directory_statement",
    "directory_write",
    "directory_claim",
    "directory_move",
    "lookup_node",
    "lookup_root",
    "lookup_subtree",
    "lookup_record",
    "lookup_records",
    "lookup_cursor",
    "lookup_entry",
    "lookup_below",
    "lookup_host",
    "lookup_reader",
    "hosts_unsaid",
    "hosts_by_place",
    "hosts_by_search",
    "hosts_none",
    "hosts_absent",
    "nodes_asked",
    "nodes_worked_out",
    "hosts_brought",
    "groups_without_rows",
    "groups_without_hosts",
];

/// What the writer that keeps nothing has counted so far.
fn counted(db: &GroveDb<LigninEngine>) -> Option<[u64; 51]> {
    use std::sync::atomic::Ordering::Relaxed;
    let counts = db.engine().unkept_counts()?;
    let directory =
        |who: lignindb::writer::Asker| counts.directory_asks[who as usize].load(Relaxed);
    let lookups = db.engine().unkept_lookups().unwrap_or_default();
    let hosts = db.engine().unkept_hosts_found().unwrap_or_default();
    let [read, entry, cursor, statement, write, claim, moved] =
        lignindb::writer::Asker::ALL.map(directory);
    Some([
        counts.hits.load(Relaxed),
        counts.misses.load(Relaxed),
        counts.by_key.load(Relaxed),
        counts.base_reads_at_writes.load(Relaxed),
        counts.hashes.load(Relaxed),
        counts.records.load(Relaxed),
        counts.made.load(Relaxed),
        counts.removed.load(Relaxed),
        counts.stated.load(Relaxed),
        counts.same.load(Relaxed),
        counts.applications.load(Relaxed),
        counts.by_key_applications.load(Relaxed),
        counts.by_key_lost.load(Relaxed),
        counts.by_key_root.load(Relaxed),
        counts.by_key_unplaced.load(Relaxed),
        counts.roots.load(Relaxed),
        counts.roots_by_host.load(Relaxed),
        counts.groups.load(Relaxed),
        counts.group_bytes.load(Relaxed),
        counts.entered.load(Relaxed),
        counts.taken_out.load(Relaxed),
        counts.found.load(Relaxed),
        counts.among_namespaces.load(Relaxed),
        counts.through_hosts.load(Relaxed),
        read,
        entry,
        cursor,
        statement,
        write,
        claim,
        moved,
        lookups[0],
        lookups[1],
        lookups[2],
        lookups[3],
        lookups[4],
        lookups[5],
        lookups[6],
        lookups[7],
        lookups[8],
        lookups[9],
        counts.unsaid_hosts.load(Relaxed),
        hosts.0,
        hosts.1,
        counts.hosts_none.load(Relaxed),
        counts.hosts_absent.load(Relaxed),
        counts.nodes_asked.load(Relaxed),
        counts.nodes_worked_out.load(Relaxed),
        counts.hosts_brought.load(Relaxed),
        counts.groups_without_rows.load(Relaxed),
        counts.groups_without_hosts.load(Relaxed),
    ])
}

/// The writer's counts as each block found them when it began and left
/// them when it was committed, in the order of the blocks: kept in memory
/// and printed when the engine is dropped, so that a block prints
/// nothing.
static BLOCKS: std::sync::Mutex<Vec<(bool, [u64; 51])>> = std::sync::Mutex::new(Vec::new());

fn count_block(db: &GroveDb<LigninEngine>, committed: bool) {
    if let Some(counts) = counted(db) {
        let mut blocks = BLOCKS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        blocks.push((committed, counts));
    }
}

/// What the bench does beside the workload on the writer that keeps
/// nothing, by `LIGNIN_BENCH_DROPS`: it measures what a subtree that was
/// dropped costs the transitions that come after it. With `each` and
/// with `item`, RocksDB's block makes the same calls, so that the two
/// engines are measured over the same work.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Beside {
    Nothing,
    /// `once`: before the first block, one commit enters a small tree
    /// under the root and a second drops it ([`write_beside`]).
    DropOnce,
    /// `each`: in each transition, before its batch, a small tree is
    /// entered under the root and dropped.
    DropEach,
    /// `item`: in each transition, before its batch, an item is put
    /// under the root three times and deleted: as many calls as `each`
    /// makes, and no subtree.
    ItemEach,
}

pub(super) fn beside() -> Beside {
    let asked = std::env::var_os("LIGNIN_BENCH_DROPS");
    match asked.as_ref().and_then(|value| value.to_str()) {
        Some("once") => Beside::DropOnce,
        Some("each") => Beside::DropEach,
        Some("item") => Beside::ItemEach,
        _ => Beside::Nothing,
    }
}

/// The key under the root that [`Beside`] writes at.
const BESIDE_KEY: &[u8] = b"\xfe beside the workload";

/// How often a subtree was dropped, or an item deleted, beside the
/// workload.
static BESIDE_MADE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How often RocksDB's block made the calls beside the workload.
pub(super) static BESIDE_MADE_ON_ROCKSDB: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Says how often RocksDB's block made the calls beside the workload,
/// where it made them: the engines of a pair run in a process each, and
/// this one tells it where a phase of it ends.
pub(super) fn report_beside_on_rocksdb() {
    let beside = BESIDE_MADE_ON_ROCKSDB.load(std::sync::atomic::Ordering::Relaxed);
    if beside > 0 {
        eprintln!("ROCKSDB beside the workload: {beside}");
    }
}

/// How many calls [`write_beside`] makes.
pub(super) const BESIDE_CALLS: usize = 4;

/// Makes, through `transaction`, those of the calls beside the workload
/// that `calls` names. With `tree` they enter a small tree under the root
/// and drop it: the tree is put with nothing in it, an item is put into
/// it, an item is put over the tree, with which its subtree leaves, and
/// that item is deleted. Without, an item is put under the root three
/// times and deleted: as many calls, and no subtree. A tree is not
/// deleted here: the delete of a tree asks for a cursor over the nodes of
/// its Merk, which the writer that keeps nothing does not take. What the
/// calls cost is not counted for the workload.
pub(super) fn write_beside<'db, E: grovedb::Engine>(
    db: &'db GroveDb<E>,
    transaction: &Transaction<'db, E>,
    tree: bool,
    calls: std::ops::Range<usize>,
    grove_version: &GroveVersion,
) -> Result<(), BenchError> {
    use grovedb::{operations::insert::InsertOptions, BackwardsReferences, Element};

    use crate::workload::apply::{DELETE_OPTIONS, INSERT_OPTIONS};
    let over = InsertOptions {
        validate_insertion_does_not_override_tree: false,
        backwards_references: BackwardsReferences::DontCheck,
        ..INSERT_OPTIONS
    };
    let item = |bytes: &[u8]| Element::new_item(bytes.to_vec());
    let (root, under): (Vec<Vec<u8>>, _) = (Vec::new(), vec![BESIDE_KEY.to_vec()]);
    let put = |path: &[Vec<u8>], key: &[u8], element, options| {
        db.insert(
            path,
            key,
            element,
            Some(options),
            Some(transaction),
            grove_version,
        )
    };
    for call in calls {
        let made = match (call, tree) {
            (0, true) => put(&root, BESIDE_KEY, Element::empty_tree(), INSERT_OPTIONS),
            (0, false) => put(&root, BESIDE_KEY, item(b"u"), INSERT_OPTIONS),
            (1, true) => put(&under, b"k", item(b"v"), INSERT_OPTIONS),
            (1, false) => put(&root, BESIDE_KEY, item(b"v"), INSERT_OPTIONS),
            (2, _) => put(&root, BESIDE_KEY, item(b"w"), over.clone()),
            _ => db.delete(
                root.as_slice(),
                BESIDE_KEY,
                Some(DELETE_OPTIONS),
                Some(transaction),
                grove_version,
            ),
        };
        made.value?;
    }
    Ok(())
}

/// Whether the bench holds a view of the writer that keeps nothing
/// across every commit, as a reader that answers queries does:
/// `LIGNIN_BENCH_HOLDS_VIEW=1`. A commit then finds the view before it
/// held, and writes to one that shares with it.
fn holds_view() -> bool {
    std::env::var_os("LIGNIN_BENCH_HOLDS_VIEW").is_some_and(|value| value == "1")
}

impl Drop for LigninDbEngine {
    fn drop(&mut self) {
        let Some(counts) = counted(&self.db) else {
            return;
        };
        eprintln!("KEEPS NOTHING columns: {}", COUNTED.join(" "));
        let beside = BESIDE_MADE.load(std::sync::atomic::Ordering::Relaxed);
        eprintln!("KEEPS NOTHING beside the workload: {beside}");
        let blocks = BLOCKS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let row = |counts: &[u64; 51]| {
            let row: Vec<String> = counts.iter().map(u64::to_string).collect();
            row.join(" ")
        };
        for (committed, counts) in blocks.iter() {
            let what = match committed {
                true => "commit",
                false => "begin",
            };
            eprintln!("KEEPS NOTHING {what}: {}", row(counts));
        }
        eprintln!("KEEPS NOTHING end: {}", row(&counts));
    }
}

impl LigninDbEngine {
    /// The database underneath.
    pub fn grove(&self) -> &GroveDb<LigninEngine> {
        &self.db
    }

    fn stats(&self) -> DbStats {
        self.db.engine().database().stats()
    }

    /// Opens the database in `dir` as `tuning` says.
    pub(super) fn open_tuned(dir: &Path, tuning: Tuning) -> Result<Self, BenchError> {
        // A database that is opened after a block was written through
        // the writer that keeps nothing is as it was before the block.
        if keeps_nothing() && BEGAN_KEEPING_NOTHING.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(kept_none(
                "a database that is opened again after it was written",
            ));
        }
        let engine = match keeps_nothing() {
            true => LigninEngine::open_keeping_nothing(dir, &tuning.options),
            false => LigninEngine::open_with(dir, &tuning.options),
        }
        .map_err(grovedb::Error::StorageError)?;
        // How many bytes of groups the commits of the writer that keeps
        // nothing leave outstanding before they are handed over to its
        // pages, where a measurement names another number than the
        // engine's: `LIGNIN_BENCH_HAND_OVER_AT=BYTES`.
        if let Some(bytes) = std::env::var_os("LIGNIN_BENCH_HAND_OVER_AT") {
            let bytes = bytes.to_str().and_then(|bytes| bytes.parse::<usize>().ok());
            let bytes = bytes.ok_or_else(|| {
                BenchError::Check("LIGNIN_BENCH_HAND_OVER_AT takes a number of bytes".to_string())
            })?;
            if !keeps_nothing() {
                return Err(BenchError::Check(
                    "LIGNIN_BENCH_HAND_OVER_AT is of the writer that keeps nothing \
                     (LIGNIN_BENCH_KEEPS_NOTHING=1)"
                        .to_string(),
                ));
            }
            engine.unkept_hand_over_at(bytes);
            eprintln!("lignin-bench: a hand-over at {bytes} bytes of groups");
        }
        Ok(LigninDbEngine {
            db: GroveDb::from_engine(engine),
            dir: dir.to_path_buf(),
            cache_size: tuning.options.cache_size,
            pace: tuning.pace,
            quiet: tuning.quiet(),
            read: None,
            stood: Stood::default(),
        })
    }

    /// Waits until a turn of write-back that began after this call has
    /// ended, no pending value is held and no turn of the background work
    /// has failed: the turn has seen every commit that was published
    /// before the call, has placed their values and has written the
    /// pages that it did not leave for a later turn.
    fn wait_for_write_back(&self, deadline: Instant) -> Result<(), BenchError> {
        let first = self.stats();
        no_failure(&first)?;
        let begun = first.store.watch.turns_begun;
        loop {
            let stats = self.stats();
            no_failure(&stats)?;
            let watch = stats.store.watch;
            if watch.turns_ended > begun && watch.pending_value_bytes == 0 {
                return Ok(());
            }
            if watch.failing_pages > 0 || Instant::now() > deadline {
                return Err(BenchError::Check(format!(
                    "LigninDB's write-back has not had its turn: {} bytes of values wait \
                     for their place, {} pages fail",
                    watch.pending_value_bytes, watch.failing_pages
                )));
            }
            std::thread::sleep(PACE_POLL_INTERVAL);
        }
    }
}

impl Engine for LigninDbEngine {
    type Block<'a> = LigninDbBlock<'a>;

    const NAME: &'static str = "lignindb";

    fn open(dir: &Path) -> Result<Self, BenchError> {
        Self::open_with(dir, &EngineSettings::default())
    }

    fn open_with(dir: &Path, settings: &EngineSettings) -> Result<Self, BenchError> {
        Self::open_tuned(dir, Tuning::new(settings)?)
    }

    fn dir(&self) -> &Path {
        &self.dir
    }

    fn begin_block(&self) -> LigninDbBlock<'_> {
        // One commit enters a small tree and a second drops it, before
        // the first block of the sitting.
        static ONCE: std::sync::Once = std::sync::Once::new();
        if keeps_nothing() {
            BEGAN_KEEPING_NOTHING.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        if keeps_nothing() && beside() == Beside::DropOnce {
            ONCE.call_once(|| {
                let version = GroveVersion::latest();
                for calls in [0..2, 2..BESIDE_CALLS] {
                    let transaction = self.db.start_transaction();
                    let made = write_beside(&self.db, &transaction, true, calls, version);
                    made.expect("the calls beside the workload");
                    let committed = self.db.commit_transaction(transaction).value;
                    committed.expect("a commit beside the workload");
                }
                BESIDE_MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            });
        }
        count_block(&self.db, false);
        LigninDbBlock {
            db: &self.db,
            transaction: self.db.start_transaction(),
            snapshot: None,
        }
    }

    fn settle(&mut self) -> Result<(), BenchError> {
        let stats = self.stats();
        no_failure(&stats)?;
        let watch = stats.store.watch;
        self.stood.look(watch.log_held, watch.unwritten as u64);
        match self.pace {
            Pace::Free => Ok(()),
            // Nothing is written back where nothing is kept.
            Pace::Block if keeps_nothing() => Ok(()),
            Pace::Block => self.wait_for_write_back(Instant::now() + BACKGROUND_TIMEOUT),
        }
    }

    fn read(&self, op: &Op, grove_version: &GroveVersion) -> Result<OperationCost, BenchError> {
        let CostContext { value, cost } = apply(&self.db, op, None, grove_version);
        value?;
        Ok(cost)
    }

    fn query(
        &self,
        query: &PathQuery,
        grove_version: &GroveVersion,
    ) -> Result<(Vec<Vec<u8>>, OperationCost), BenchError> {
        let CostContext { value, cost } =
            (self.db).query_item_value(query, false, true, true, None, grove_version);
        Ok((value?.0, cost))
    }

    fn prove(
        &self,
        query: &PathQuery,
        grove_version: &GroveVersion,
    ) -> Result<(Vec<u8>, OperationCost), BenchError> {
        let CostContext { value, cost } = self.db.prove_query(query, None, grove_version);
        Ok((value?, cost))
    }

    fn root_hash(&self, grove_version: &GroveVersion) -> Result<[u8; 32], BenchError> {
        Ok(self.db.root_hash(None, grove_version).value?)
    }

    fn checkpoint(&self, target: &Path) -> Result<(), BenchError> {
        Ok(self.db.create_checkpoint(target)?)
    }

    fn flush(&self) -> Result<(), BenchError> {
        Ok(self.db.flush()?)
    }

    fn cache_capacity(&mut self) -> Result<Option<u64>, BenchError> {
        Ok(Some(self.cache_size as u64))
    }

    fn wait_for_background(&mut self) -> Result<CpuClocks, BenchError> {
        let deadline = Instant::now() + BACKGROUND_TIMEOUT;
        // A turn of write-back first, so that what the last commit left
        // to do is not taken for nothing to do before a loop has seen it.
        self.wait_for_write_back(deadline)?;
        let mut ended = CpuClocks::now();
        let first = self.stats();
        no_failure(&first)?;
        let mut quiet = Quiet::since(Background::of(&first));
        // A reading counts for the quiet time only after a whole interval,
        // so the wait ends where the bound leaves no room for one.
        let interval = self.quiet / IDLE_POLLS;
        while !quiet.is_idle() {
            if deadline.saturating_duration_since(Instant::now()) < interval {
                return Err(BenchError::Check(format!(
                    "LigninDB's background work did not go idle in {BACKGROUND_TIMEOUT:?}: \
                     {quiet:?}"
                )));
            }
            std::thread::sleep(interval);
            let before = turns(&self.stats());
            let stats = self.stats();
            no_failure(&stats)?;
            let under_way = met_a_turn(before, turns(&stats));
            if quiet.read(under_way, Background::of(&stats)) {
                ended = CpuClocks::now();
            }
        }
        Ok(ended)
    }

    fn counters(&mut self) -> Result<Counters, BenchError> {
        let stats = self.stats();
        no_failure(&stats)?;
        let mut counters = Counters::from(&stats.store);
        // The store's own count of the cleaner's bytes and the cleaner's
        // counts of what it copied are told at different moments. The
        // rows are of the cleaner's counts, and so is the headline, so
        // that the two are of one observation.
        counters.compaction_bytes = cleaner_copied(&stats);
        self.read = Some(stats);
        Ok(counters)
    }

    fn gauges(&mut self) -> Result<Vec<Detail>, BenchError> {
        Ok(std::mem::take(&mut self.stood).gauges())
    }

    fn space(&mut self) -> Result<Option<Space>, BenchError> {
        let (segments, values) = self.db.engine().database().space().map_err(|error| {
            BenchError::Check(format!("reading the space of the store: {error}"))
        })?;
        Ok(Some(Space {
            segment_bytes: segments.block_bytes(),
            segment_live_bytes: segments.live_bytes(),
            value_bytes: values.bytes,
            value_live_bytes: values.live_bytes,
        }))
    }

    fn details(&mut self) -> Result<Vec<Detail>, BenchError> {
        let read = self.read.take();
        let stats = read.unwrap_or_else(|| self.stats());
        let details = details(&stats);
        self.read = Some(stats);
        Ok(details)
    }
}

/// The write transaction of one block on [`LigninDbEngine`], and a snapshot
/// read transaction while the block holds one open, as
/// [`RocksDbBlock`](super::rocksdb::RocksDbBlock) keeps them.
pub struct LigninDbBlock<'a> {
    db: &'a GroveDb<LigninEngine>,
    transaction: Transaction<'a, LigninEngine>,
    snapshot: Option<Transaction<'a, LigninEngine>>,
}

impl Block for LigninDbBlock<'_> {
    fn apply(
        &mut self,
        op: &Op,
        grove_version: &GroveVersion,
    ) -> Result<OperationCost, BenchError> {
        let transaction = match op {
            Op::Transaction(TransactionOp::SnapshotRead(_)) => {
                self.snapshot.as_ref().ok_or_else(|| {
                    BenchError::Check("a snapshot read needs an open snapshot".to_string())
                })?
            }
            _ => &self.transaction,
        };
        if matches!(op, Op::Batch(_)) && keeps_nothing() {
            let tree = match beside() {
                Beside::DropEach => Some(true),
                Beside::ItemEach => Some(false),
                Beside::Nothing | Beside::DropOnce => None,
            };
            if let Some(tree) = tree {
                write_beside(self.db, transaction, tree, 0..BESIDE_CALLS, grove_version)?;
                BESIDE_MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
        let CostContext { value, cost } = apply(self.db, op, Some(transaction), grove_version);
        match value? {
            Outcome::Abandoned => self.transaction = self.db.start_transaction(),
            Outcome::SnapshotOpens => {
                self.snapshot = Some(self.db.start_snapshot_read_transaction())
            }
            Outcome::SnapshotCloses => self.snapshot = None,
            _ => {}
        }
        Ok(cost)
    }

    fn commit(self) -> Result<(), BenchError> {
        if self.snapshot.is_some() {
            return Err(BenchError::Check(
                "a snapshot read transaction is open at the end of the block; the harness \
                 keeps one only within a block"
                    .to_string(),
            ));
        }
        let held = match holds_view() {
            true => self.db.engine().unkept_view(),
            false => None,
        };
        let committed = self.db.commit_transaction(self.transaction).value;
        drop(held);
        count_block(self.db, true);
        Ok(committed?)
    }
}

#[cfg(test)]
mod tests {
    use grovedb::Element;

    use super::*;
    use crate::workload::{Path as GrovePath, Read, Write};

    fn insert(path: GrovePath, key: &[u8], element: Element) -> Op {
        Op::Write(Write::Insert {
            path,
            key: key.to_vec(),
            element,
        })
    }

    /// A page that waits for the next commit is looked at again and again,
    /// which is no work: the wait for the background work ends. A page that
    /// anything else held back is one the reclaimer can still free.
    #[test]
    fn a_page_that_waits_for_the_next_commit_is_no_work() {
        let before = lignindb::db::ReclaimStats {
            waiting: 1,
            ..Default::default()
        };
        let stands_still = |change: fn(&mut lignindb::db::ReclaimStats)| {
            let mut stats = before;
            change(&mut stats);
            work_of(stats) == work_of(before)
        };
        assert!(stands_still(|stats| stats.blocked_by_newborn += 1));
        assert!(!stands_still(|stats| stats.blocked_by_copies += 1));
        assert!(!stands_still(|stats| stats.blocked_by_contention += 1));
        assert!(!stands_still(|stats| stats.merks += 1));
        assert!(!stands_still(|stats| stats.waiting += 1));
    }

    fn written(log_bytes: u64) -> Background {
        Background {
            pending_value_bytes: 0,
            written: [log_bytes, 0, 0, 0],
            cleaned: [0; 9],
            reclaimed: Default::default(),
        }
    }

    /// Readings until the background work is idle, each `(under way, now)`.
    fn readings_until_idle(
        quiet: &mut Quiet,
        readings: impl Iterator<Item = (bool, Background)>,
    ) -> usize {
        let mut taken = 0;
        for (under_way, now) in readings {
            assert!(!quiet.read(under_way, now), "nothing moved");
            taken += 1;
            if quiet.is_idle() {
                assert!(!under_way, "it ended with a turn under way");
                return taken;
            }
        }
        panic!("not idle after {taken} readings: {quiet:?}");
    }

    /// However much of the time turns that do nothing are under way, the
    /// wait ends, with the fiftieth reading between two of them.
    #[test]
    fn turns_that_do_nothing_do_not_keep_the_background_from_being_idle() {
        let of_a_period = |met: usize, period: usize| {
            (0..).map(move |reading| (reading % period < met, written(7)))
        };
        let polls = IDLE_POLLS as usize;
        for (met, period) in [(0, 1), (1, 50), (1, 10), (1, 2), (9, 10), (999, 1_000)] {
            let mut quiet = Quiet::since(written(7));
            let taken = readings_until_idle(&mut quiet, of_a_period(met, period));
            let clear = period - met;
            assert_eq!(
                taken,
                (polls - 1) / clear * period + met + (polls - 1) % clear + 1,
                "{met} of {period}"
            );
            assert_eq!(quiet.moved, None);
        }
    }

    /// A turn that is under way for long and writes at its end is waited
    /// for, also where all but one of the readings had been taken, and the
    /// quiet time begins anew behind it.
    #[test]
    fn a_long_turn_that_writes_at_its_end_is_waited_for() {
        let mut quiet = Quiet::since(written(7));
        for _ in 1..IDLE_POLLS {
            assert!(!quiet.read(false, written(7)));
        }
        for _ in 0..10 * IDLE_POLLS {
            assert!(!quiet.read(true, written(7)));
            assert!(!quiet.is_idle());
        }
        assert!(quiet.read(false, written(8)));
        assert_eq!(quiet.moved, Some((written(7), written(8))));
        let rest = std::iter::repeat((false, written(8)));
        assert_eq!(readings_until_idle(&mut quiet, rest), IDLE_POLLS as usize);
        // Work is work where the turn that did it is still under way, and a
        // value that waits for its place is work to come.
        assert!(quiet.read(true, written(9)) && !quiet.is_idle());
        let waits = Background {
            pending_value_bytes: 1,
            ..written(9)
        };
        assert!(quiet.read(false, waits) && quiet.read(false, waits));
        assert_eq!(quiet.readings, 0);
    }

    /// A reading is between two turns only where none was under way at its
    /// beginning and none began before its end, whether it ended or not.
    #[test]
    fn a_turn_that_begins_within_a_reading_is_met() {
        assert!(!met_a_turn((7, 7), (7, 7)));
        for (before, after) in [
            ((8, 7), (8, 7)),
            ((8, 7), (8, 8)),
            ((7, 7), (8, 7)),
            ((7, 7), (8, 8)),
        ] {
            assert!(met_a_turn(before, after), "{before:?} {after:?}");
        }
    }

    #[test]
    fn counters_come_from_the_stats_of_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let grove_version = GroveVersion::latest();
        let mut engine = LigninDbEngine::open(dir.path()).unwrap();
        engine.settle().unwrap();
        let opened = engine.counters().unwrap();

        let mut block = engine.begin_block();
        block
            .apply(
                &insert(vec![], b"tree", Element::empty_tree()),
                grove_version,
            )
            .unwrap();
        block
            .apply(
                &insert(
                    vec![b"tree".to_vec()],
                    b"key",
                    Element::new_item(b"value".to_vec()),
                ),
                grove_version,
            )
            .unwrap();
        block.commit().unwrap();
        engine.flush().unwrap();
        engine.wait_for_background().unwrap();

        let written = engine.counters().unwrap().since(&opened);
        assert_eq!(written.log_groups, 1);
        assert!(written.node_records > 0 && written.log_bytes > 0);
        assert!(written.keyed_lookups.is_some() && written.hashes.is_some());
        assert_eq!(engine.dir(), dir.path());

        // A reading in which a turn of the background work has failed is
        // refused, whichever count tells of it. The cleaner's bytes are
        // those of the copies it has told of, whatever the store has
        // counted of an append since.
        let mut read = engine.stats();
        assert!(no_failure(&read).is_ok());
        let copied = cleaner_copied(&read);
        read.store.cleaner_bytes += 1;
        assert_eq!(cleaner_copied(&read), copied);
        read.cleaner.bytes_lost += 1;
        read.cleaner.bytes_moved += 2;
        read.cleaner.value_bytes_copied += 4;
        assert_eq!(cleaner_copied(&read), copied + 7);
        for failed in 0..4 {
            let mut read = engine.stats();
            match failed {
                0 => read.background.write_back_errors += 1,
                1 => read.background.reclaim_errors += 1,
                2 => read.background.cleaner_errors += 1,
                _ => read.store.watch.turns_failed += 1,
            }
            let error = no_failure(&read).unwrap_err().to_string();
            assert!(error.contains("background work failed"), "{error}");
        }

        let root = engine.root_hash(grove_version).unwrap();
        let read = engine.grove().root_hash(None, grove_version).unwrap();
        assert_eq!(read.unwrap(), root);
        let query = PathQuery::new_single_key(vec![b"tree".to_vec()], b"key".to_vec());
        let (proof, _) = engine.prove(&query, grove_version).unwrap();
        let (proved, _) = GroveDb::verify_query(&proof, &query, grove_version).unwrap();
        assert_eq!(proved, root);
        let target = dir.path().join("checkpoint");
        engine.checkpoint(&target).unwrap();
        assert!(target.is_dir());
    }

    #[test]
    fn a_block_keeps_a_snapshot_only_within_itself() {
        let dir = tempfile::tempdir().unwrap();
        let grove_version = GroveVersion::latest();
        let engine = LigninDbEngine::open(dir.path()).unwrap();
        let mut block = engine.begin_block();
        let read = Read::Get {
            path: vec![],
            key: b"key".to_vec(),
        };
        let refused = block.apply(
            &Op::Transaction(TransactionOp::SnapshotRead(read)),
            grove_version,
        );
        assert!(matches!(refused, Err(BenchError::Check(_))));
        block
            .apply(&Op::Transaction(TransactionOp::OpenSnapshot), grove_version)
            .unwrap();
        assert!(matches!(block.commit(), Err(BenchError::Check(_))));
    }
}

#[cfg(test)]
mod settings_tests {
    use grovedb::Element;

    use super::*;
    use crate::workload::Write;

    fn settings(pairs: &[&str]) -> EngineSettings {
        let mut settings = EngineSettings::default();
        for pair in pairs {
            settings.set(pair).unwrap();
        }
        settings
    }

    #[test]
    fn every_setting_reaches_its_option() {
        let defaults = Tuning::new(&EngineSettings::default()).unwrap();
        assert_eq!(defaults.pace, Pace::Free);
        assert_eq!(defaults.options.cache_size, Options::default().cache_size);
        assert_eq!(defaults.options.log_file_len, None);
        assert_eq!(
            (defaults.options.flush, defaults.options.cleaner),
            (None, None)
        );
        assert_eq!(defaults.quiet(), QUIET);

        let tuning = Tuning::new(&settings(&[
            "cache_mb=3",
            "log_file_mb=5",
            "chain_deltas=0",
            "chain_bytes=9000",
            "segment_mb=11",
            "deferred=0",
            "unwritten=13",
            "log_held_mb=17",
            "checkpoint_log_mb=19",
            "flush_idle_ms=23",
            "cleaner_target=29",
            "cleaner_value_target=0",
            "cleaner_value_floor=31",
            "cleaner_value_ceiling=43",
            "cleaner_checkpoint_dead=37",
            "cleaner_seal_dead=41",
            "cleaner_max_segment=100",
            "cleaner_min_segment_kb=47",
            "cleaner_pass_mb=53",
            "cleaner_segment_mb=59",
            "cleaner_idle_ms=700",
            "pace=block",
            "pace=free",
            "pace=block",
        ]))
        .unwrap();
        assert_eq!(tuning.pace, Pace::Block);
        assert_eq!(tuning.options.cache_size, 3 << 20);
        assert_eq!(tuning.options.log_file_len, Some(5 << 20));
        assert_eq!(
            tuning.options.flush,
            Some(FlushConfig {
                max_chain_deltas: 0,
                max_chain_bytes: 9000,
                segment_len: 11 << 20,
                max_deferred: 0,
                max_unwritten: 13,
                max_log_held: 17 << 20,
                checkpoint_log_bytes: 19 << 20,
                idle: Duration::from_millis(23),
                ..FlushConfig::new(PageSize::DEFAULT)
            })
        );
        assert_eq!(
            tuning.options.cleaner,
            Some(CleanerConfig {
                target_dead_percent: 29,
                value_dead_percent: 0,
                value_min_file_dead_percent: 31,
                value_ceiling_dead_percent: 43,
                checkpoint_dead_percent: 37,
                seal_dead_percent: 41,
                max_segment_percent: 100,
                min_segment_len: 47 << 10,
                max_pass_bytes: 53 << 20,
                segment_len: 59 << 20,
                idle: Duration::from_millis(700),
            })
        );
        // Three turns of the slowest loop, the cleaner's here.
        assert_eq!(tuning.quiet(), Duration::from_millis(2100));

        // A setting of one part leaves the other part the engine's own.
        let one = Tuning::new(&settings(&["cleaner_target=20"])).unwrap();
        assert_eq!(one.options.flush, None);
        assert_eq!(
            one.options
                .cleaner
                .map(|cleaner| cleaner.target_dead_percent),
            Some(20)
        );
    }

    #[test]
    fn a_key_or_a_value_that_no_setting_takes_is_refused() {
        for (pair, message) in [
            (
                "compression=zstd",
                "LigninDB has no setting \"compression\"",
            ),
            (
                "chain_deltas=many",
                "the setting chain_deltas takes a number, not \"many\"",
            ),
            (
                "chain_bytes=0",
                "the setting chain_bytes takes a number above 0, not \"0\"",
            ),
            (
                "segment_mb=0",
                "the setting segment_mb takes a number above 0, not \"0\"",
            ),
            (
                "flush_idle_ms=soon",
                "the setting flush_idle_ms takes a time from 1 to 60000 ms, not \"soon\"",
            ),
            (
                "flush_idle_ms=0",
                "the setting flush_idle_ms takes a time from 1 to 60000 ms, not \"0\"",
            ),
            (
                "cleaner_idle_ms=86400000",
                "the setting cleaner_idle_ms takes a time from 1 to 60000 ms, not \"86400000\"",
            ),
            (
                "cleaner_target=101",
                "the setting cleaner_target takes a share from 0 to 100, not \"101\"",
            ),
            (
                "cleaner_seal_dead=-1",
                "the setting cleaner_seal_dead takes a share from 0 to 100, not \"-1\"",
            ),
            (
                "cache_mb=99999999999999999",
                "the setting cache_mb takes a length that fits 64 bits, not \
                 \"99999999999999999\"",
            ),
            (
                "cleaner_min_segment_kb=99999999999999999",
                "the setting cleaner_min_segment_kb takes a length that fits 64 bits, not \
                 \"99999999999999999\"",
            ),
            (
                "pace=slow",
                "the setting pace takes free or block, not \"slow\"",
            ),
        ] {
            assert_eq!(
                Tuning::new(&settings(&[pair])).unwrap_err().to_string(),
                message
            );
        }
        let dir = tempfile::tempdir().unwrap();
        assert!(LigninDbEngine::open_with(dir.path(), &settings(&["pace=slow"])).is_err());
    }

    /// The details are of the reading the counters took, also where the
    /// engine has done more since, in the order of their ids, and add up
    /// to the counters they split (the cleaner has moved nothing here, so
    /// its rows add up as 0). A paced engine has settled once a turn of
    /// write-back that began after the commit has ended: with no page
    /// left for a later turn, nothing waits to be written back then.
    #[test]
    fn details_split_the_counters_of_one_reading() {
        let dir = tempfile::tempdir().unwrap();
        let grove_version = GroveVersion::latest();
        let paced = settings(&["pace=block", "deferred=0"]);
        let mut engine = LigninDbEngine::open_with(dir.path(), &paced).unwrap();
        // Before any reading of the counters the details take their own.
        let fresh = engine.details().unwrap();
        assert_eq!(
            fresh.iter().map(|detail| detail.id).collect::<Vec<_>>(),
            DETAIL_IDS
        );
        engine.settle().unwrap();
        let before = engine.counters().unwrap();
        let details_before = engine.details().unwrap();

        let insert = |path: Vec<Vec<u8>>, key: &[u8], element| {
            Op::Write(Write::Insert {
                path,
                key: key.to_vec(),
                element,
            })
        };
        let mut block = engine.begin_block();
        block
            .apply(
                &insert(vec![], b"tree", Element::empty_tree()),
                grove_version,
            )
            .unwrap();
        block
            .apply(
                &insert(
                    vec![b"tree".to_vec()],
                    b"key",
                    Element::new_item(vec![7; 1000]),
                ),
                grove_version,
            )
            .unwrap();
        block.commit().unwrap();
        let begun = engine.stats().store.watch.turns_begun;
        engine.settle().unwrap();
        let watch = engine.stats().store.watch;
        assert!(
            watch.turns_ended > begun,
            "a turn that began after the commit"
        );
        assert_eq!((watch.unwritten, watch.pending_value_bytes), (0, 0));

        // One look after the open and one after the commit, whose group
        // stood in the log then: no table checkpoint was due.
        let gauges = engine.gauges().unwrap();
        assert_eq!(
            gauges.iter().map(|gauge| gauge.id).collect::<Vec<_>>(),
            GAUGE_IDS
        );
        let (held_mean, held_max) = (gauges[0].total, gauges[1].total);
        assert!(held_max > 1000 && held_mean <= held_max, "{gauges:?}");
        assert!(gauges[2].total <= gauges[3].total, "{gauges:?}");
        assert!(engine
            .gauges()
            .unwrap()
            .iter()
            .all(|gauge| gauge.total == 0));

        let after = engine.counters().unwrap().since(&before);
        // A block between the reading and the details: they are of the
        // reading all the same.
        let mut block = engine.begin_block();
        let more = Element::new_item(vec![9; 2000]);
        block
            .apply(
                &insert(vec![b"tree".to_vec()], b"more", more),
                grove_version,
            )
            .unwrap();
        block.commit().unwrap();
        engine.settle().unwrap();
        let details = engine.details().unwrap();
        let grown = |id: &str| {
            let total = |details: &[Detail]| {
                details
                    .iter()
                    .find(|detail| detail.id == id)
                    .unwrap_or_else(|| panic!("no detail {id}"))
                    .total
            };
            total(&details) - total(&details_before)
        };
        // The value of 1,000 bytes went to the value log with its record
        // header, and its page was written as an image.
        assert_eq!(grown("values_appended"), 1);
        assert!(grown("value_payload_bytes") >= 1000);
        assert!(grown("value_log_bytes") > grown("value_payload_bytes"));
        assert!(grown("log_group_bytes") > 1000);
        assert!(grown("base_blocks") >= 1 && grown("segment_bytes") > 0);
        assert_eq!(
            after.log_bytes,
            grown("log_group_bytes") + grown("log_page_step_bytes") + grown("log_mark_bytes")
        );
        assert_eq!(
            after.flush_bytes,
            grown("segment_bytes")
                + grown("value_log_bytes")
                + grown("regroup_bytes")
                + grown("table_checkpoint_bytes")
        );
        assert_eq!(
            after.compaction_bytes,
            grown("cleaner_block_bytes") + grown("cleaner_value_bytes")
        );
    }

    /// The gauges are the mean and the most of what was looked at.
    #[test]
    fn gauges_are_the_mean_and_the_most_of_the_looks() {
        let mut stood = Stood::default();
        for (log_held, waiting) in [(10, 1), (20, 5), (60, 3)] {
            stood.look(log_held, waiting);
        }
        let read: Vec<(&str, u64)> = (stood.gauges().iter())
            .map(|gauge| (gauge.id, gauge.total))
            .collect();
        assert_eq!(
            read,
            [
                ("log_held_mean", 30),
                ("log_held_max", 60),
                ("page_versions_waiting_mean", 3),
                ("page_versions_waiting_max", 5),
            ]
        );
        assert!(Stood::default()
            .gauges()
            .iter()
            .all(|gauge| gauge.total == 0));
    }
}
