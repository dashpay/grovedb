//! What the soak records: a [`Sample`] of the engine, the process and the
//! disk every sampling interval, and a [`Window`] of the samples and the
//! latencies of a fixed span of time, one JSON line each in
//! `windows.jsonl`.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

/// Nearest-rank percentiles of a window's latencies, in milliseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Percentiles {
    /// How many values the window had.
    pub count: u64,
    /// The median.
    pub p50: f64,
    /// The 90th percentile.
    pub p90: f64,
    /// The 99th percentile.
    pub p99: f64,
    /// The 99.9th percentile.
    pub p999: f64,
    /// The largest value.
    pub max: f64,
}

impl Percentiles {
    /// The percentiles of `values`, which are sorted here. Every field is 0
    /// for no value.
    pub fn of(values: &mut [f64]) -> Self {
        values.sort_by(f64::total_cmp);
        let rank = |share: f64| -> f64 {
            match values.len() {
                0 => 0.0,
                len => {
                    let at = (share * len as f64).ceil() as usize;
                    values[at.clamp(1, len) - 1]
                }
            }
        };
        Percentiles {
            count: values.len() as u64,
            p50: rank(0.50),
            p90: rank(0.90),
            p99: rank(0.99),
            p999: rank(0.999),
            max: values.last().copied().unwrap_or(0.0),
        }
    }
}

/// A quantity read at every sample of a window: the mean, the median, the
/// least and the most of the readings, and the last.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Gauge {
    /// The mean of the readings.
    pub mean: f64,
    /// The median of the readings (nearest rank): one reading on either
    /// side of a change within the window does not move it.
    #[serde(default)]
    pub median: f64,
    /// The least reading.
    pub min: f64,
    /// The most reading.
    pub max: f64,
    /// The last reading.
    pub last: f64,
}

impl Gauge {
    /// The gauge of `readings`, all 0 for none.
    pub fn of(readings: impl IntoIterator<Item = f64>) -> Self {
        let mut gauge = Gauge {
            min: f64::INFINITY,
            max: f64::NEG_INFINITY,
            ..Gauge::default()
        };
        let mut count = 0u64;
        let mut all = Vec::new();
        for reading in readings {
            count += 1;
            all.push(reading);
            gauge.mean += reading;
            gauge.min = gauge.min.min(reading);
            gauge.max = gauge.max.max(reading);
            gauge.last = reading;
        }
        match count {
            0 => Gauge::default(),
            count => Gauge {
                mean: gauge.mean / count as f64,
                median: Percentiles::of(&mut all).p50,
                ..gauge
            },
        }
    }
}

/// The files of one directory: how many, and their bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Files {
    /// Regular files in it, in its subdirectories too.
    pub files: u64,
    /// The sum of their lengths.
    pub bytes: u64,
}

/// One reading of the engine, the process and the disk.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    /// Seconds since the load ended.
    pub at_s: f64,
    /// The dead share of the segments' block bytes, in a hundred, as the
    /// cleaner accounts it (`Space::dead_percent`).
    pub dead_percent: f64,
    /// The segments' block bytes.
    pub segment_bytes: u64,
    /// Those a link of the page table points to.
    pub segment_live_bytes: u64,
    /// Those of the live bytes that a version pin alone keeps.
    pub pinned_bytes: u64,
    /// The bytes of the segments that only wait to be deleted.
    pub retired_bytes: u64,
    /// The bytes of the value log's values.
    pub value_bytes: u64,
    /// Those a cell of the latest version points to.
    pub value_live_bytes: u64,
    /// The bytes of closed value files that hold no live value and wait.
    pub value_waiting_bytes: u64,
    /// The dead share of the value log's bytes, in a hundred.
    pub value_dead_percent: f64,
    /// The database's directories by name (`wal`, `seg`, `val`, `table`,
    /// and `other` for every other file), and `checkpoints` for the
    /// checkpoints that are kept.
    pub dirs: BTreeMap<String, Files>,
    /// The bytes the file system has allocated for the database and the
    /// checkpoints, each file counted once however many links it has.
    /// `None` where the system does not say.
    pub disk_bytes: Option<u64>,
    /// The process's resident memory (Linux: `VmRSS`).
    pub rss_bytes: Option<u64>,
    /// The process's open file descriptors (Linux: `/proc/self/fd`).
    pub fds: Option<u64>,
    /// The process's threads (Linux: `Threads`).
    pub threads: Option<u64>,
    /// The log that no table checkpoint covers (`Watch::log_held`).
    pub log_held: u64,
    /// The page versions that wait for write-back (`Watch::unwritten`).
    pub unwritten: u64,
    /// What the buffer pool holds (`Memory::held`).
    pub pool_held: u64,
    /// Version pins and operation guards held, and the subtree
    /// directories kept for readers (`DbStats::pins`, `guards`,
    /// `directories`).
    pub pins: u64,
    /// See [`Self::pins`].
    pub guards: u64,
    /// See [`Self::pins`].
    pub directories: u64,
    /// Running totals of the session: commits made to wait for room,
    /// table checkpoints put off and failed, segment syncs that failed.
    pub room_waits: u64,
    /// See [`Self::room_waits`].
    pub checkpoints_put_off: u64,
    /// See [`Self::room_waits`].
    pub checkpoints_failed: u64,
    /// See [`Self::room_waits`].
    pub segment_syncs_failed: u64,
    /// Running totals of the bytes logged, written back and moved by the
    /// cleaner.
    pub log_bytes: u64,
    /// See [`Self::log_bytes`].
    pub flush_bytes: u64,
    /// See [`Self::log_bytes`].
    pub cleaner_bytes: u64,
    /// Every count of the engine at the reading: `Db::stats` in its `Debug`
    /// form, each part and each field by name, so a reader takes from it
    /// what the totals above leave out (write-back by kind of block, the
    /// reads, the cleaner's moves and how dead what it took was). `None`
    /// where a record does not carry it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<String>,
}

impl Sample {
    /// Whether the system gave every probe that the check needs.
    pub fn probed(&self) -> bool {
        self.disk_bytes.is_some()
            && self.rss_bytes.is_some()
            && self.fds.is_some()
            && self.threads.is_some()
    }

    /// The bytes of the files in the database's directory `name`, 0 where
    /// it was not read.
    pub fn dir_bytes(&self, name: &str) -> u64 {
        self.dirs.get(name).map_or(0, |files| files.bytes)
    }

    /// The files in the database's directory `name`.
    pub fn dir_files(&self, name: &str) -> u64 {
        self.dirs.get(name).map_or(0, |files| files.files)
    }

    /// The bytes of the database's own files, the checkpoints not counted.
    pub fn db_bytes(&self) -> u64 {
        (self.dirs.iter())
            .filter(|(name, _)| name.as_str() != CHECKPOINTS)
            .map(|(_, files)| files.bytes)
            .sum()
    }

    /// The descriptors the process may hold for the database: one for each
    /// segment, value-log file and log file, and [`FD_ALLOWANCE`] for
    /// everything else. No checkpoint is open when a sample is taken: the
    /// soak closes the one it verifies before it samples. Less what it
    /// holds: below 0, the process holds more than that.
    pub fn fd_headroom(&self) -> Option<i64> {
        let files = self.dir_files("seg") + self.dir_files("val");
        let bound = files + self.dir_files("wal") + FD_ALLOWANCE;
        self.fds.map(|fds| bound as i64 - fds as i64)
    }
}

/// The descriptors [`Sample::fd_headroom`] allows beside the database's
/// files: standard streams, the lock, the directories, the soak's own
/// files, the one that reads `/proc/self/fd`, and the system's own.
pub const FD_ALLOWANCE: u64 = 64;

/// The name of the checkpoints' entry in [`Sample::dirs`].
pub const CHECKPOINTS: &str = "checkpoints";

/// What one window of the soak saw.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Window {
    /// The window's number, from 0.
    pub index: u64,
    /// When it began and ended, in seconds since the load ended.
    pub start_s: f64,
    /// See [`Self::start_s`].
    pub end_s: f64,
    /// Blocks committed in the window.
    pub blocks: u64,
    /// State transitions applied in them.
    pub transitions: u64,
    /// How far the blocks were behind their schedule when the window ended,
    /// in seconds; 0 for a run without a pace.
    pub behind_s: f64,
    /// The time of each block: its operations applied and its commit.
    pub block_ms: Percentiles,
    /// The time of each block's commit alone.
    pub commit_ms: Percentiles,
    /// The checkpoints made in the window, by their time.
    pub checkpoint_ms: Percentiles,
    /// Checkpoints opened and found to hold the root hash and the
    /// documents they were made with, then deleted.
    pub checkpoints_verified: u64,
    /// Short snapshots closed in the window, each with the root hash and
    /// the documents it had at its open.
    pub short_closed: u64,
    /// Reads made through short snapshots, each of which found its
    /// document as the snapshot holds it.
    pub short_reads: u64,
    /// The long snapshot's closes in the window, as for the short ones.
    pub long_closed: u64,
    /// Reads made through the long snapshot.
    pub long_reads: u64,
    /// When the long snapshot was last closed, in seconds since the load
    /// ended, up to the end of the window.
    pub long_closed_at_s: Option<f64>,
    /// Whether the long snapshot was open at some time in the window.
    #[serde(default)]
    pub long_held: bool,
    /// Reads of the latest state, each of which found its document.
    pub latest_reads: u64,
    /// Whether the long snapshot was open when the window ended, and for
    /// how long it had been, in seconds.
    pub long_snapshot_age_s: Option<f64>,
    /// The samples taken in the window.
    pub samples: u64,
    /// Those in which the system did not give one of the disk's allocated
    /// bytes, the resident memory, the descriptors or the threads.
    pub probes_missing: u64,
    /// The gauges of those samples.
    pub dead_percent: Gauge,
    /// See [`Sample::value_dead_percent`].
    pub value_dead_percent: Gauge,
    /// See [`Sample::segment_bytes`].
    pub segment_bytes: Gauge,
    /// See [`Sample::segment_live_bytes`].
    pub segment_live_bytes: Gauge,
    /// See [`Sample::pinned_bytes`].
    pub pinned_bytes: Gauge,
    /// See [`Sample::value_bytes`].
    pub value_bytes: Gauge,
    /// See [`Sample::value_live_bytes`].
    pub value_live_bytes: Gauge,
    /// See [`Sample::db_bytes`].
    pub db_bytes: Gauge,
    /// See [`Sample::disk_bytes`].
    pub disk_bytes: Gauge,
    /// See [`Sample::rss_bytes`].
    pub rss_bytes: Gauge,
    /// See [`Sample::fds`].
    pub fds: Gauge,
    /// See [`Sample::fd_headroom`].
    pub fd_headroom: Gauge,
    /// See [`Sample::threads`].
    pub threads: Gauge,
    /// See [`Sample::log_held`].
    pub log_held: Gauge,
    /// See [`Sample::unwritten`].
    pub unwritten: Gauge,
    /// See [`Sample::pool_held`].
    pub pool_held: Gauge,
    /// See [`Sample::pins`].
    pub pins: Gauge,
    /// The last sample of the window: the directories and the running
    /// totals.
    pub last: Sample,
}

/// How the run ended: `end.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct End {
    /// `done` when the run reached its duration or found its stop file
    /// and its store was verified sound, `failed` otherwise.
    pub result: String,
    /// For a run that is done, why: `duration` or `stop`.
    #[serde(default)]
    pub cause: Option<String>,
    /// Whether the store was opened again after the run, at the root hash
    /// it was left with, and verified sound.
    #[serde(default)]
    pub verified: bool,
    /// Why it ended.
    pub reason: String,
    /// When, in seconds since the Unix epoch.
    pub at_unix: u64,
    /// How many windows the run wrote, where it ended as done.
    #[serde(default)]
    pub windows: Option<u64>,
    /// How many blocks of the churn the database holds, where the run
    /// ended as done: those that an earlier soak left, where the run
    /// continued one, and every block that this run made. The blocks of
    /// the run's windows can add up to fewer than it made: what a run has
    /// gathered since its last window is written when it ends only where
    /// a sample was taken in it, so blocks that it made behind its last
    /// window with no sample among them are in no window. It is the count
    /// that a soak which continues this one is given
    /// (`--continue-after-blocks`). A record that was written before
    /// there was this count has none.
    #[serde(default)]
    pub churn_blocks: Option<u64>,
}

/// The paths of a soak's directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    /// The directory.
    pub dir: PathBuf,
}

impl Layout {
    /// The layout of `dir`.
    pub fn new(dir: &Path) -> Self {
        Layout {
            dir: dir.to_path_buf(),
        }
    }

    /// The database.
    pub fn db(&self) -> PathBuf {
        self.dir.join("db")
    }

    /// The checkpoints that are kept.
    pub fn checkpoints(&self) -> PathBuf {
        self.dir.join(CHECKPOINTS)
    }

    /// The settings and the machine, written at the start.
    pub fn header(&self) -> PathBuf {
        self.dir.join("soak.json")
    }

    /// One window a line.
    pub fn windows(&self) -> PathBuf {
        self.dir.join("windows.jsonl")
    }

    /// One sample a line.
    pub fn samples(&self) -> PathBuf {
        self.dir.join("samples.jsonl")
    }

    /// The last sample, written anew at every sample.
    pub fn latest(&self) -> PathBuf {
        self.dir.join("sample.json")
    }

    /// How the run ended.
    pub fn end(&self) -> PathBuf {
        self.dir.join("end.json")
    }

    /// A file whose presence ends the run at the next block, as a run that
    /// is done.
    pub fn stop(&self) -> PathBuf {
        self.dir.join("STOP")
    }
}

/// The resident memory, the open descriptors and the threads of this
/// process, where the system says them: on Linux, from `/proc/self`.
pub fn process() -> (Option<u64>, Option<u64>, Option<u64>) {
    let status = std::fs::read_to_string("/proc/self/status").ok();
    let field = |name: &str| status.as_deref().and_then(|text| status_field(text, name));
    // An entry that cannot be read leaves the count unknown, not short.
    let fds = std::fs::read_dir("/proc/self/fd")
        .ok()
        .and_then(|mut entries| {
            entries.try_fold(0u64, |count, entry| entry.ok().map(|_| count + 1))
        });
    (field("VmRSS").map(|kib| kib * 1024), fds, field("Threads"))
}

/// The number of the line `name:` of a `/proc/<pid>/status` text: kB for
/// a size, a count for `Threads`.
pub fn status_field(text: &str, name: &str) -> Option<u64> {
    text.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        (key == name).then(|| value.split_whitespace().next()?.parse().ok())?
    })
}

/// The files under `dir` by the name of the entry of `dir` they are under:
/// `wal`, `seg`, `val` and `table` by their names, every other file as
/// `other`. A directory that is missing has no files.
pub fn database_files(dir: &Path) -> std::io::Result<BTreeMap<String, Files>> {
    let mut by_dir = BTreeMap::new();
    for name in ["wal", "seg", "val", "table", "other"] {
        by_dir.insert(name.to_string(), Files::default());
    }
    for (path, len) in files_under(dir)? {
        let top = path
            .strip_prefix(dir)
            .ok()
            .and_then(|relative| relative.components().next())
            .and_then(|first| first.as_os_str().to_str())
            .filter(|_| path.parent() != Some(dir))
            .filter(|name| ["wal", "seg", "val", "table"].contains(name))
            .unwrap_or("other");
        let files = by_dir.entry(top.to_string()).or_default();
        files.files += 1;
        files.bytes += len;
    }
    Ok(by_dir)
}

/// Every regular file under `dir` with its length. A file that goes while
/// the walk is under way is left out; a directory that is missing has
/// none.
pub fn files_under(dir: &Path) -> std::io::Result<Vec<(PathBuf, u64)>> {
    let mut found = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        for entry in entries {
            let entry = entry?;
            let metadata = match entry.metadata() {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            if metadata.is_dir() {
                dirs.push(entry.path());
            } else if metadata.is_file() {
                found.push((entry.path(), metadata.len()));
            }
        }
    }
    found.sort();
    Ok(found)
}

/// The bytes the file system has allocated for the files under `dirs`,
/// each file counted once however many of its links are there: where the
/// system says (Unix), else `None`.
pub fn allocated_once(dirs: &[PathBuf]) -> std::io::Result<Option<u64>> {
    #[cfg(unix)]
    {
        use std::{collections::BTreeSet, os::unix::fs::MetadataExt};
        let mut seen = BTreeSet::new();
        let mut bytes = 0;
        for dir in dirs {
            for (path, _) in files_under(dir)? {
                let metadata = match std::fs::symlink_metadata(&path) {
                    Ok(metadata) => metadata,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(error) => return Err(error),
                };
                if seen.insert((metadata.dev(), metadata.ino())) {
                    bytes += metadata.blocks() * 512;
                }
            }
        }
        Ok(Some(bytes))
    }
    #[cfg(not(unix))]
    {
        let _ = dirs;
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_are_nearest_ranks() {
        let mut values: Vec<f64> = (1..=1000).rev().map(f64::from).collect();
        let found = Percentiles::of(&mut values);
        assert_eq!(
            found,
            Percentiles {
                count: 1000,
                p50: 500.0,
                p90: 900.0,
                p99: 990.0,
                p999: 999.0,
                max: 1000.0,
            }
        );
        assert_eq!(Percentiles::of(&mut []), Percentiles::default());
        let one = Percentiles::of(&mut [7.0]);
        assert_eq!((one.count, one.p50, one.p999, one.max), (1, 7.0, 7.0, 7.0));
    }

    #[test]
    fn a_gauge_is_the_mean_the_least_the_most_and_the_last() {
        let gauge = Gauge::of([3.0, 1.0, 8.0, 4.0]);
        assert_eq!(
            gauge,
            Gauge {
                mean: 4.0,
                median: 3.0,
                min: 1.0,
                max: 8.0,
                last: 4.0
            }
        );
        assert_eq!(Gauge::of([]), Gauge::default());
    }

    /// A window that a close of the long snapshot ends on either side of
    /// its last sample has the same median: one reading at either edge
    /// does not move it, a change that lasts the window does.
    #[test]
    fn one_reading_at_an_edge_does_not_move_the_median() {
        let held = |last: f64| Gauge::of((0..59).map(|_| 10.0).chain([last]));
        assert_eq!(held(8.0).median, held(10.0).median);
        assert_ne!(held(8.0).min, held(10.0).min);
        let recovering = |first: f64| Gauge::of([first].into_iter().chain((0..59).map(|_| 1.2)));
        assert_eq!(recovering(12.0).median, recovering(1.2).median);
        assert_ne!(recovering(12.0).mean, recovering(1.2).mean);
        let backlog = Gauge::of((0..60).map(|_| 3.0));
        assert!(backlog.median > recovering(12.0).median);
    }

    #[test]
    fn status_fields_are_read_by_their_names() {
        let text = "Name:\tlignin-soak\nVmHWM:\t  2048 kB\nVmRSS:\t  1024 kB\nThreads:\t9\n";
        assert_eq!(status_field(text, "VmRSS"), Some(1024));
        assert_eq!(status_field(text, "Threads"), Some(9));
        assert_eq!(status_field(text, "VmSwap"), None);
        assert_eq!(status_field("VmRSS:\tlots kB\n", "VmRSS"), None);
    }

    /// On Linux the process is read from `/proc/self`; elsewhere nothing
    /// is said.
    #[test]
    fn the_process_is_read_where_the_system_says() {
        let (rss, fds, threads) = process();
        #[cfg(target_os = "linux")]
        {
            assert!(rss.is_some_and(|rss| rss > 0));
            assert!(fds.is_some_and(|fds| fds >= 3));
            assert!(threads.is_some_and(|threads| threads >= 1));
        }
        #[cfg(not(target_os = "linux"))]
        assert_eq!((rss, fds, threads), (None, None, None));
    }

    #[test]
    fn files_are_counted_by_the_directory_they_are_under() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for (path, len) in [
            ("wal/00000001.log", 10),
            ("seg/00000002.seg", 20),
            ("seg/00000003.seg", 30),
            ("table/00000004.pt", 5),
            ("MANIFEST", 7),
            ("LOCK", 0),
            ("seg/nested/x", 1),
            ("wal.txt", 2),
        ] {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, vec![0u8; len]).unwrap();
        }
        let found = database_files(root).unwrap();
        let files = |name: &str| found[name];
        assert_eq!(
            files("wal"),
            Files {
                files: 1,
                bytes: 10
            }
        );
        assert_eq!(
            files("seg"),
            Files {
                files: 3,
                bytes: 51
            }
        );
        assert_eq!(files("val"), Files::default());
        assert_eq!(files("table"), Files { files: 1, bytes: 5 });
        assert_eq!(files("other"), Files { files: 3, bytes: 9 });
        let missing = database_files(&root.join("none")).unwrap();
        assert!(missing.values().all(|files| *files == Files::default()));

        let sample = Sample {
            dirs: found,
            fds: Some(20),
            ..Sample::default()
        };
        assert_eq!(sample.dir_bytes("seg"), 51);
        assert_eq!(sample.dir_bytes("none"), 0);
        assert_eq!(sample.db_bytes(), 75);
        assert_eq!(sample.fd_headroom(), Some(3 + 1 + 64 - 20));
        assert_eq!(Sample::default().fd_headroom(), None);
    }

    /// A sample that does not carry the engine's counts is written and read
    /// without them.
    #[test]
    fn a_sample_without_the_engines_counts_is_read() {
        let line = serde_json::to_string(&Sample::default()).unwrap();
        assert!(!line.contains("\"stats\""), "{line}");
        assert_eq!(
            serde_json::from_str::<Sample>(&line).unwrap(),
            Sample::default()
        );
    }

    /// A file with two links is allocated once.
    #[test]
    fn allocated_bytes_count_each_file_once() {
        let dir = tempfile::tempdir().unwrap();
        let (one, two) = (dir.path().join("one"), dir.path().join("two"));
        std::fs::create_dir_all(&one).unwrap();
        std::fs::create_dir_all(&two).unwrap();
        std::fs::write(one.join("a"), vec![1u8; 100_000]).unwrap();
        let alone = allocated_once(std::slice::from_ref(&one)).unwrap();
        std::fs::hard_link(one.join("a"), two.join("a")).unwrap();
        let linked = allocated_once(&[one.clone(), two.clone()]).unwrap();
        assert_eq!(alone, linked);
        #[cfg(unix)]
        assert!(alone.is_some_and(|bytes| bytes >= 100_000));
        std::fs::write(two.join("b"), vec![2u8; 100_000]).unwrap();
        let more = allocated_once(&[one, two]).unwrap();
        #[cfg(unix)]
        assert!(more > linked);
        let _ = more;
    }
}
