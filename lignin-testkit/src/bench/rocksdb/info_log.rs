//! Reads the events RocksDB writes to its info log.
//!
//! RocksDB records every table file it writes, and every flush and
//! compaction, as an `EVENT_LOG_v1` line of JSON in the `LOG` file of the
//! database directory. Those lines give the background writes that GroveDB
//! cannot see: a `table_file_creation` event carries the size of the file
//! written, and a `compaction_finished` event the bytes its compaction
//! wrote. Whatever a table file holds that no compaction wrote came from a
//! flush.

use serde::{Deserialize, Serialize};
use serde_json::Value;

const EVENT_MARKER: &str = "EVENT_LOG_v1 ";

/// Totals over the events read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventTotals {
    /// Table files written, by flushes and compactions.
    pub table_files: u64,
    /// Their bytes.
    pub table_file_bytes: u64,
    /// Flushes started.
    pub flushes_started: u64,
    /// Flushes finished.
    pub flushes: u64,
    /// Compactions started.
    pub compactions_started: u64,
    /// Compactions finished.
    pub compactions: u64,
    /// Bytes the finished compactions wrote.
    pub compaction_bytes: u64,
}

impl EventTotals {
    /// Whether every flush and compaction that started has finished.
    pub fn idle(&self) -> bool {
        self.flushes_started <= self.flushes && self.compactions_started <= self.compactions
    }

    /// Bytes written by flushes: table files no compaction wrote.
    pub fn flush_bytes(&self) -> u64 {
        self.table_file_bytes.saturating_sub(self.compaction_bytes)
    }
}

/// How far the info log has been read.
#[derive(Clone, Debug, Default)]
pub struct InfoLogTail {
    offset: u64,
    levels: Option<Vec<u64>>,
    block_cache: Option<u64>,
}

impl InfoLogTail {
    /// Where the next read starts.
    pub fn offset(&self) -> u64 {
        self.offset
    }

    /// The files of each level of the default column family, which holds the
    /// nodes, after the last flush or compaction that was read of.
    pub fn levels(&self) -> Option<&[u64]> {
        self.levels.as_deref()
    }

    /// The capacity of the block cache of the default column family, whose
    /// options RocksDB writes first when it opens.
    pub fn block_cache(&self) -> Option<u64> {
        self.block_cache
    }

    /// Reads the complete lines of `data`, the file's bytes from
    /// [`InfoLogTail::offset`] on, into `totals`. A line not finished yet
    /// is left for the next call.
    pub fn read(&mut self, data: &[u8], totals: &mut EventTotals) {
        let Some(last_newline) = data.iter().rposition(|byte| *byte == b'\n') else {
            return;
        };
        for line in data[..last_newline].split(|byte| *byte == b'\n') {
            read_line(line, totals);
            self.levels = levels_of(line).or(self.levels.take());
            self.block_cache = self.block_cache.or_else(|| block_cache_of(line));
        }
        self.offset += last_newline as u64 + 1;
    }
}

/// The files by level that a line gives of the default column family, as
/// `files[3 0 0 0 0 4 14]`, behind a flush or a compaction.
fn levels_of(line: &[u8]) -> Option<Vec<u64>> {
    let line = std::str::from_utf8(line).ok()?;
    let summed = line.contains("Level summary: ") || line.contains("compacted to: ");
    if !summed || !line.contains("[default]") {
        return None;
    }
    let (_, files) = line.split_once("files[")?;
    let (files, _) = files.split_once(']')?;
    (files.split_whitespace())
        .map(|count| count.parse().ok())
        .collect()
}

/// The bytes of a line `    capacity : 33554432` of the options of a block
/// cache.
fn block_cache_of(line: &[u8]) -> Option<u64> {
    let line = std::str::from_utf8(line).ok()?;
    line.trim().strip_prefix("capacity : ")?.parse().ok()
}

fn read_line(line: &[u8], totals: &mut EventTotals) {
    let Ok(line) = std::str::from_utf8(line) else {
        return;
    };
    let Some(start) = line.find(EVENT_MARKER) else {
        return;
    };
    let Ok(event) = serde_json::from_str::<Value>(&line[start + EVENT_MARKER.len()..]) else {
        return;
    };
    let number = |field: &str| event.get(field).and_then(Value::as_u64).unwrap_or(0);
    match event.get("event").and_then(Value::as_str) {
        Some("table_file_creation") => {
            totals.table_files += 1;
            totals.table_file_bytes += number("file_size");
        }
        Some("flush_started") => totals.flushes_started += 1,
        Some("flush_finished") => totals.flushes += 1,
        Some("compaction_started") => totals.compactions_started += 1,
        Some("compaction_finished") => {
            totals.compactions += 1;
            totals.compaction_bytes += number("total_output_size");
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = "\
2026/11/18-10:00:00.000001 7f00 [db/flush_job.cc:900] [default] [JOB 2] Flushing memtable\n\
2026/11/18-10:00:00.000001 7f00 EVENT_LOG_v1 {\"time_micros\": 0, \"job\": 2, \"event\": \"flush_started\", \"num_memtables\": 1}\n\
2026/11/18-10:00:00.000002 7f00 EVENT_LOG_v1 {\"time_micros\": 1, \"cf_name\": \"default\", \"job\": 2, \"event\": \"table_file_creation\", \"file_number\": 9, \"file_size\": 1000}\n\
2026/11/18-10:00:00.000003 7f00 EVENT_LOG_v1 {\"time_micros\": 2, \"job\": 2, \"event\": \"flush_finished\", \"output_compression\": \"Snappy\"}\n\
2026/11/18-10:00:00.000003 7f00 EVENT_LOG_v1 {\"time_micros\": 2, \"job\": 3, \"event\": \"compaction_started\"}\n\
2026/11/18-10:00:00.000004 7f00 EVENT_LOG_v1 {\"time_micros\": 3, \"job\": 3, \"event\": \"table_file_creation\", \"file_number\": 10, \"file_size\": 700}\n\
2026/11/18-10:00:00.000005 7f00 EVENT_LOG_v1 {\"time_micros\": 4, \"job\": 3, \"event\": \"compaction_finished\", \"total_output_size\": 700}\n\
2026/11/18-10:00:00.000006 7f00 EVENT_LOG_v1 {not json}\n\
2026/11/18-10:00:00.000007 7f00 EVENT_LOG_v1 {\"event\": \"table_file_deletion\", \"file_number\": 9}\n";

    #[test]
    fn table_files_flushes_and_compactions_are_counted() {
        let mut totals = EventTotals::default();
        let mut tail = InfoLogTail::default();
        tail.read(LOG.as_bytes(), &mut totals);
        assert_eq!(tail.offset(), LOG.len() as u64);
        assert_eq!(
            totals,
            EventTotals {
                table_files: 2,
                table_file_bytes: 1700,
                flushes_started: 1,
                flushes: 1,
                compactions_started: 1,
                compactions: 1,
                compaction_bytes: 700,
            }
        );
        assert_eq!(totals.flush_bytes(), 1000);
        assert!(totals.idle());
        let busy = EventTotals {
            compactions_started: 2,
            ..totals
        };
        assert!(!busy.idle());
    }

    #[test]
    fn the_files_of_each_level_are_those_of_the_last_line_of_the_nodes() {
        let (mut totals, mut tail) = (EventTotals::default(), InfoLogTail::default());
        tail.read(LOG.as_bytes(), &mut totals);
        assert_eq!((tail.levels(), tail.block_cache()), (None, None));
        let options = "  block_cache_options:\n    capacity : 33554432\n    capacity : 8\n";
        tail.read(options.as_bytes(), &mut totals);
        assert_eq!(tail.block_cache(), Some(32 << 20));
        let lines = "\
            1 [db_impl.cc:1031] [default] Level summary: base level 5 files[3 0 0 0 0 4 14] max score 0.83\n\
            2 [db_impl.cc:1031] [roots] Level summary: base level 6 files[4 0 0 0 0 0 1] max score 1.00\n\
            3 [db_impl.cc:1031] [default] Level summary: no files\n";
        tail.read(lines.as_bytes(), &mut totals);
        assert_eq!(tail.levels(), Some(&[3, 0, 0, 0, 0, 4, 14][..]));
        let line = "4 [compaction_job.cc:1238] [default] compacted to: base level 5 \
                    files[0 0 0 0 0 4 14] max score 0.08, MB/sec: 1.0\n";
        tail.read(line.as_bytes(), &mut totals);
        assert_eq!(tail.levels(), Some(&[0, 0, 0, 0, 0, 4, 14][..]));
    }

    #[test]
    fn an_unfinished_line_is_left_for_later() {
        let mut totals = EventTotals::default();
        let mut tail = InfoLogTail::default();
        let cut = LOG.find("\"file_size\": 1000").unwrap();
        tail.read(&LOG.as_bytes()[..cut], &mut totals);
        assert_eq!(totals.table_files, 0);
        assert_eq!(tail.offset(), LOG[..cut].rfind('\n').unwrap() as u64 + 1);
        let offset = tail.offset() as usize;
        tail.read(&LOG.as_bytes()[offset..], &mut totals);
        assert_eq!(totals.table_file_bytes, 1700);
        tail.read(&[0xFF, 0xFE, b'\n'], &mut totals);
        tail.read(b"no newline", &mut totals);
        assert_eq!(totals.table_files, 2);
        assert_eq!(tail.offset(), LOG.len() as u64 + 3);
    }
}
