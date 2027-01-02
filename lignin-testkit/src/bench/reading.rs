//! How a turn of reads is made: one behind another on an open database,
//! each on a database just opened ([`cold`]), or beside a writer that
//! commits a block at a pace ([`beside`]).

use std::{
    path::Path,
    thread,
    time::{Duration, Instant},
};

use grovedb_version::version::GroveVersion;
use serde::{Deserialize, Serialize};

use super::{
    engine::{timed, Block, Engine},
    machine::{self, StorageReads},
    run::{next_block, Meter, Request, Settings},
    BenchError, STACK_BYTES,
};
use crate::workload::{Op, Stream};

/// The time between the starts of two blocks of the writer beside reads.
pub const BLOCK_EVERY: Duration = Duration::from_millis(250);

/// The reads that are prepared for a turn beside a writer, which makes them
/// again from the first where it has time for more.
pub const PREPARED: u64 = 4_000;

/// What a turn keeps of the times of its reads: this many, evenly by rank.
const KEPT: usize = 1_000;

/// What a turn of cold reads has beside its reads.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Cold {
    /// The bytes that each read caused the reading thread to read from
    /// storage. The other threads' are in [`Turn::reads`](super::pair::Turn::reads) too.
    pub read_bytes: Vec<u64>,
    /// How long each opening took, µs.
    pub open_us: Vec<f64>,
    /// The bytes the process read from storage in all of them.
    pub open_bytes: u64,
    /// The instructions of the opening thread in all of them.
    pub open_instructions: Option<u64>,
}

/// What a turn of reads beside a writer has beside its reads.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Beside {
    /// Every block from its first apply to the end of its commit, µs.
    pub block_us: Vec<f64>,
    /// How long the reads ran, µs.
    pub reading_us: f64,
    /// The CPU of every thread of the process meanwhile, µs.
    pub process_cpu_us: f64,
}

/// The reads of a turn.
#[derive(Default)]
pub(super) struct Made {
    /// The time of each, µs, or of [`KEPT`] of them.
    pub(super) unit_us: Vec<f64>,
    /// How many there were.
    pub(super) units: u64,
    /// The bytes the reading thread read from storage for them.
    pub(super) read_bytes: Option<u64>,
}

fn micros(time: Duration) -> f64 {
    time.as_secs_f64() * 1e6
}

fn thread_bytes() -> Option<u64> {
    machine::thread_io("read_bytes")
}

/// Makes `requests` one behind another.
pub(super) fn warm<E: Engine>(
    engine: &E,
    requests: &[Request],
    meter: &mut Meter,
    grove_version: &GroveVersion,
) -> Result<Made, BenchError> {
    let before = thread_bytes();
    let mut unit_us = Vec::with_capacity(requests.len());
    let mark = meter.start();
    for request in requests {
        let (elapsed, _) = request.make(engine, grove_version)?;
        unit_us.push(micros(elapsed));
    }
    meter.stop(mark);
    meter.check()?;
    Ok(Made {
        units: unit_us.len() as u64,
        unit_us,
        read_bytes: thread_bytes().zip(before).map(|(now, then)| now - then),
    })
}

/// Makes each of `requests` on `engine` closed, its files dropped from the
/// page cache, and opened again. Gives the engine as the last opening left
/// it, the reads, what the openings took, what the system counted over the
/// reads alone, and the pages the engine read in for them.
#[allow(clippy::type_complexity)]
pub(super) fn cold<E: Engine>(
    mut engine: E,
    dir: &Path,
    requests: &[Request],
    meter: &mut Meter,
    settings: &Settings,
    grove_version: &GroveVersion,
) -> Result<(E, Made, Cold, StorageReads, Option<u64>), BenchError> {
    let (mut made, mut cold) = (Made::default(), Cold::default());
    let mut opening = Meter::new(settings, &format!("{}-openings", E::NAME));
    let (mut seen, mut pages) = (StorageReads::nothing(), Some(0));
    for request in requests {
        drop(engine);
        if !machine::drop_dir_cache(dir) {
            return Err(BenchError::Check(
                "the page cache could not be dropped for a cold read".to_string(),
            ));
        }
        let bytes = || {
            machine::process_io("read_bytes")
                .ok_or_else(|| BenchError::Check("no count of a process's reads here".to_string()))
        };
        let (began, mark) = (bytes()?, opening.start());
        let (opened, elapsed) = timed(|| E::open_with(dir, &settings.engine));
        opening.stop(mark);
        opening.check()?;
        engine = opened?;
        engine.settle()?;
        cold.open_us.push(micros(elapsed));
        cold.open_bytes += bytes()? - began;
        let counted = engine.counters()?.page_reads;
        let (own, process) = (thread_bytes(), StorageReads::now());
        let mark = meter.start();
        let (elapsed, _) = request.make(&engine, grove_version)?;
        meter.stop(mark);
        meter.check()?;
        let read = thread_bytes().zip(own).map(|(now, then)| now - then);
        seen = seen.and(&StorageReads::now().since(&process));
        cold.read_bytes.push(
            read.ok_or_else(|| BenchError::Check("no count of a thread's reads here".to_string()))?,
        );
        made.unit_us.push(micros(elapsed));
        let read_in = engine.counters()?.page_reads.zip(counted);
        pages = pages
            .zip(read_in)
            .map(|(sum, (now, then))| sum + now - then);
    }
    made.units = requests.len() as u64;
    made.read_bytes = Some(cold.read_bytes.iter().sum());
    cold.open_instructions = opening.finish()?.perf.map(|perf| perf.instructions);
    Ok((engine, made, cold, seen, pages))
}

/// Makes `requests` over and over while a second thread applies and commits
/// the next `blocks` blocks of `stream`, one every [`BLOCK_EVERY`]. The
/// reads are of the committed state, and go on for as long as the last
/// block's time. Gives the reads, the times of the commits, the blocks whose
/// time came before the one before them had ended, and the rest.
pub(super) fn beside<E: Engine + Sync>(
    engine: &mut E,
    stream: &mut Stream,
    blocks: u64,
    requests: &[Request],
    meter: &mut Meter,
    grove_version: &GroveVersion,
) -> Result<(Made, Vec<f64>, u64, Beside), BenchError> {
    let (mut times, mut commit_us) = (Vec::new(), Vec::new());
    let (mut beside, before) = (Beside::default(), thread_bytes());
    let mut requests = requests.iter().cycle();
    let began = Instant::now();
    let (mut ended, mut late) = (began, 0);
    for block in 0..blocks {
        let ops = next_block(stream);
        let Some((Op::Commit, ops)) = ops.split_last() else {
            return Err(BenchError::Check(
                "the stream ended beside the reads".to_string(),
            ));
        };
        let due = began + BLOCK_EVERY * block as u32;
        thread::sleep(due.saturating_duration_since(Instant::now()));
        late += u64::from(ended > due);
        let end = due + BLOCK_EVERY;
        let (reading, cpu) = (Instant::now(), machine::CpuClocks::now());
        let (committed, block_time, written) = {
            let engine = &*engine;
            thread::scope(
                |scope| -> Result<(Duration, Duration, Instant), BenchError> {
                    let writer = thread::Builder::new()
                        .name("lignin-writer".to_string())
                        .stack_size(STACK_BYTES)
                        .spawn_scoped(
                            scope,
                            || -> Result<(Duration, Duration, Instant), BenchError> {
                                let started = Instant::now();
                                let mut transaction = engine.begin_block();
                                for op in ops {
                                    transaction.apply(op, grove_version)?;
                                }
                                let (committed, commit) = timed(|| transaction.commit());
                                committed?;
                                Ok((commit, started.elapsed(), Instant::now()))
                            },
                        )
                        .map_err(|error| BenchError::io("starting the writer", error))?;
                    let mark = meter.start();
                    let mut read = Ok(());
                    while read.is_ok() && (Instant::now() < end || !writer.is_finished()) {
                        let request = requests.next().expect("a turn prepares reads");
                        read = (request.make(engine, grove_version))
                            .map(|(elapsed, _)| times.push(micros(elapsed)));
                    }
                    meter.stop(mark);
                    meter.check()?;
                    let written = (writer.join())
                        .map_err(|_| BenchError::Check("the writer panicked".to_string()))?;
                    read.and(written)
                },
            )?
        };
        // Of the write: the reads go on until the next block is due.
        ended = written;
        beside.reading_us += micros(reading.elapsed());
        beside.process_cpu_us += machine::CpuClocks::now()
            .process
            .saturating_sub(cpu.process) as f64
            / 1e3;
        commit_us.push(micros(committed));
        beside.block_us.push(micros(block_time));
        // Between two blocks, since it needs the engine for itself.
        engine.settle()?;
    }
    let made = Made {
        units: times.len() as u64,
        unit_us: by_rank(times),
        read_bytes: thread_bytes().zip(before).map(|(now, then)| now - then),
    };
    Ok((made, commit_us, late, beside))
}

/// `times` in their order, or [`KEPT`] of them that stand at even distances
/// in it, so that a median and a 99th percentile are read from them.
fn by_rank(mut times: Vec<f64>) -> Vec<f64> {
    times.sort_by(f64::total_cmp);
    if times.len() <= KEPT {
        return times;
    }
    let step = times.len() as f64 / KEPT as f64;
    (0..KEPT)
        .map(|rank| times[((rank as f64 + 0.5) * step) as usize])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_times_that_are_kept_have_the_quantiles_of_all() {
        let all: Vec<f64> = (0..20_000).rev().map(f64::from).collect();
        let kept = by_rank(all);
        assert_eq!(kept.len(), KEPT);
        assert!((kept[500] - 10_000.0).abs() <= 20.0, "{}", kept[500]);
        assert!((kept[990] - 19_800.0).abs() <= 20.0, "{}", kept[990]);
        assert_eq!(by_rank(vec![3.0, 1.0, 2.0]), [1.0, 2.0, 3.0]);
    }
}
