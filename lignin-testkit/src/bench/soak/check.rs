//! The soak's acceptance check: "dead space bounded", "no latency drift"
//! and "no leak" decided from the records alone, in numbers stated before
//! the run.
//!
//! # The spans
//!
//! The run's duration `D` (seven days for the register's soak) is cut in
//! sevenths. The first seventh is the **warm-up** and is judged by
//! nothing: the cleaner and write-back reach their steady state in it.
//! Everything after it is the **judged span** `E` (days two to seven).
//! The **first day** is the second seventh and the **last day** the
//! seventh, of `E`'s windows those that begin in it. A window is judged
//! where it lasted at least half of the window's length (a run's last
//! window can be shorter). A window's time is its middle.
//!
//! Two figures of a series of window values over `E`:
//!
//! - its **rise**: the slope of the least-squares line through the
//!   values against the windows' times, times the time from `E`'s first
//!   window to its last;
//! - its **spread**: the 90th percentile of the values less their 10th
//!   (nearest ranks): the band in which four windows in five lie.
//!
//! # The bounds
//!
//! **Dead space bounded**, all of:
//!
//! 1. The dead share of the segments, as the cleaner accounts it
//!    (`Space::dead_percent`), is at most [`DEAD_SHARE_MEAN`] in every
//!    window of `E` on the mean of its samples, and at most
//!    [`DEAD_SHARE_SAMPLE`] in every sample. 20 is the operator's bound
//!    (`docs/lignindb/operator/tuning.md`: 14 that the cleaner leaves and
//!    4 that wait for a table checkpoint, read after a pass); a sample is
//!    read at any moment, also before a pass has caught up with a burst,
//!    hence the second bound.
//! 2. The bytes of the database's files (the checkpoints not counted)
//!    and the bytes allocated for the database and its checkpoints, each
//!    file once, do not grow: for each, the rise of the windows' means is
//!    at most [`SIZE_GROWTH`] of their median over `E`, and the median of
//!    the last day at most that much above the median of the first day.
//!    The live documents are as many at every block and of one size, so
//!    what the database holds does not change.
//! 3. The log that no table checkpoint covers is never above
//!    `max_log_held`, the bound at which committers are made to wait.
//!
//! **No latency drift**, for the 99th percentile of the blocks' times
//! (their operations and their commit) and that of the commits' times,
//! each a series of one value a window, both of:
//!
//! 1. the rise over `E` is within the spread of the series over `E`, up or
//!    down;
//! 2. the median of the last day is at most [`LATENCY_GROWTH`] above the
//!    median of the first day.
//!
//! And the load was held: in a run with a pace every judged window
//! committed at least [`PACE_KEPT`] of the blocks its length schedules;
//! in a run without one the blocks a second obey 1 and 2, with "above"
//! read as "below".
//!
//! **No leak**, all of:
//!
//! 1. The process's resident memory: the rise of the windows' means over
//!    `E` and the median of the last day less the median of the first day
//!    are each at most [`RSS_ALLOWANCE`] bytes or [`RSS_GROWTH`] of the
//!    median over `E`, whichever is more.
//! 2. Descriptors: in every sample of `E` the process holds no more than
//!    one for each segment, value-log file and log file, the segments and
//!    value-log files twice over (a checkpoint can hold them beside the
//!    live database), and [`FD_ALLOWANCE`](super::record::FD_ALLOWANCE)
//!    more; and the rise of the windows' means over `E` is at most
//!    [`FD_RISE`] descriptors or [`SIZE_GROWTH`] of their median,
//!    whichever is more.
//! 3. Threads: no sample of `E` has more than the most of the warm-up.
//!
//! **And the run itself**: it ended as done at its duration (not at a
//! stop file, not failed), and its judged windows cover at least
//! [`COVERED`] of `E`.
//!
//! A bound that the records do not yet decide (a run under way, or a
//! span with fewer than [`MIN_WINDOWS`] windows) is pending. The check
//! passes when every bound holds, fails when one does not, and is
//! incomplete otherwise.

use std::fmt::Write as _;

use super::{record::Window, Header};
use crate::bench::BenchError;

/// The most dead share of the segments on a window's mean, in a hundred.
pub const DEAD_SHARE_MEAN: f64 = 20.0;
/// The most dead share of the segments in any sample, in a hundred.
pub const DEAD_SHARE_SAMPLE: f64 = 30.0;
/// The most a size may grow over `E`, as a share of its median.
pub const SIZE_GROWTH: f64 = 0.10;
/// The most the last day's median latency may be above the first day's,
/// as a share of the first day's.
pub const LATENCY_GROWTH: f64 = 0.25;
/// The share of its scheduled blocks a paced window must commit.
pub const PACE_KEPT: f64 = 0.95;
/// Resident memory may grow by this many bytes over `E`, or by
/// [`RSS_GROWTH`] of its median where that is more.
pub const RSS_ALLOWANCE: f64 = 64.0 * 1024.0 * 1024.0;
/// See [`RSS_ALLOWANCE`].
pub const RSS_GROWTH: f64 = 0.05;
/// Descriptors may grow by this many over `E`, or by [`SIZE_GROWTH`] of
/// their median where that is more.
pub const FD_RISE: f64 = 16.0;
/// The share of `E` the judged windows must cover.
pub const COVERED: f64 = 0.95;
/// The fewest windows a span needs for a bound over it to be decided.
pub const MIN_WINDOWS: usize = 3;

/// One bound and whether it holds.
#[derive(Clone, Debug, PartialEq)]
pub struct Bound {
    /// Which "Done when" it belongs to.
    pub part: &'static str,
    /// What it is.
    pub name: &'static str,
    /// `Some(true)` holds, `Some(false)` is broken, `None` is pending.
    pub holds: Option<bool>,
    /// The numbers it was decided by.
    pub detail: String,
}

/// What the check decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Every bound holds.
    Pass,
    /// A bound is broken.
    Fail,
    /// No bound is broken and one is pending.
    Incomplete,
}

impl Verdict {
    /// The verdict of `bounds`.
    pub fn of(bounds: &[Bound]) -> Self {
        if bounds.iter().any(|bound| bound.holds == Some(false)) {
            Verdict::Fail
        } else if bounds.iter().any(|bound| bound.holds.is_none()) {
            Verdict::Incomplete
        } else {
            Verdict::Pass
        }
    }

    /// The word a report gives it.
    pub fn word(self) -> &'static str {
        match self {
            Verdict::Pass => "PASS",
            Verdict::Fail => "FAIL",
            Verdict::Incomplete => "INCOMPLETE",
        }
    }
}

/// The least-squares slope of `points` (time, value), times the span of
/// their times. 0 for fewer than two distinct times.
pub fn rise(points: &[(f64, f64)]) -> f64 {
    let n = points.len() as f64;
    if points.len() < 2 {
        return 0.0;
    }
    let mean_x = points.iter().map(|p| p.0).sum::<f64>() / n;
    let mean_y = points.iter().map(|p| p.1).sum::<f64>() / n;
    let (mut sxy, mut sxx) = (0.0, 0.0);
    for (x, y) in points {
        sxy += (x - mean_x) * (y - mean_y);
        sxx += (x - mean_x) * (x - mean_x);
    }
    if sxx == 0.0 {
        return 0.0;
    }
    let first = points.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
    let last = points.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
    sxy / sxx * (last - first)
}

/// The nearest-rank `share` percentile of `values`, 0 for none.
pub fn percentile(values: &[f64], share: f64) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    match sorted.len() {
        0 => 0.0,
        len => sorted[((share * len as f64).ceil() as usize).clamp(1, len) - 1],
    }
}

/// The median of `values`.
pub fn median(values: &[f64]) -> f64 {
    percentile(values, 0.5)
}

/// The spread: the 90th percentile less the 10th.
pub fn spread(values: &[f64]) -> f64 {
    percentile(values, 0.9) - percentile(values, 0.1)
}

/// The windows of a run, cut into the spans of the module documentation.
pub struct Spans<'a> {
    /// The windows of the warm-up.
    pub warm_up: Vec<&'a Window>,
    /// The judged windows.
    pub judged: Vec<&'a Window>,
    /// Those of the first day.
    pub first_day: Vec<&'a Window>,
    /// Those of the last day.
    pub last_day: Vec<&'a Window>,
}

impl<'a> Spans<'a> {
    /// The spans of `windows` for a run of `duration_s` with windows of
    /// `window_s`.
    pub fn new(windows: &'a [Window], duration_s: f64, window_s: f64) -> Self {
        let seventh = duration_s / 7.0;
        let full: Vec<&Window> = (windows.iter())
            .filter(|window| window.end_s - window.start_s >= window_s / 2.0)
            .collect();
        let warm_up = full
            .iter()
            .copied()
            .filter(|w| w.start_s < seventh)
            .collect();
        let judged: Vec<&Window> = full
            .iter()
            .copied()
            .filter(|w| w.start_s >= seventh)
            .collect();
        let first_day = (judged.iter().copied())
            .filter(|w| w.start_s < 2.0 * seventh)
            .collect();
        let last_day = (judged.iter().copied())
            .filter(|w| w.start_s >= 6.0 * seventh)
            .collect();
        Spans {
            warm_up,
            judged,
            first_day,
            last_day,
        }
    }
}

/// A series over the spans: its points over `E`, and its values on the
/// first and the last day.
struct Series {
    points: Vec<(f64, f64)>,
    first: Vec<f64>,
    last: Vec<f64>,
}

impl Series {
    fn of(spans: &Spans<'_>, value: impl Fn(&Window) -> f64) -> Self {
        let time = |w: &Window| (w.start_s + w.end_s) / 2.0;
        Series {
            points: spans.judged.iter().map(|w| (time(w), value(w))).collect(),
            first: spans.first_day.iter().map(|w| value(w)).collect(),
            last: spans.last_day.iter().map(|w| value(w)).collect(),
        }
    }

    fn values(&self) -> Vec<f64> {
        self.points.iter().map(|p| p.1).collect()
    }

    fn decidable(&self) -> bool {
        self.first.len() >= MIN_WINDOWS && self.last.len() >= MIN_WINDOWS
    }
}

fn pending(part: &'static str, name: &'static str, why: &str) -> Bound {
    Bound {
        part,
        name,
        holds: None,
        detail: why.to_string(),
    }
}

const DEAD: &str = "dead space bounded";
const DRIFT: &str = "no latency drift";
const LEAK: &str = "no leak";
const RUN: &str = "the run";
const TOO_FEW: &str = "fewer than 3 windows on the first or the last day so far";

/// Growth of a series: its rise and its last day's median over its first
/// day's, each within `allowed` (a function of the series' median over
/// `E`).
fn growth(
    part: &'static str,
    name: &'static str,
    series: &Series,
    unit: &str,
    allowed: impl Fn(f64) -> f64,
) -> Bound {
    if !series.decidable() {
        return pending(part, name, TOO_FEW);
    }
    let middle = median(&series.values());
    let allowance = allowed(middle);
    let rise = rise(&series.points);
    let step = median(&series.last) - median(&series.first);
    Bound {
        part,
        name,
        holds: Some(rise <= allowance && step <= allowance),
        detail: format!(
            "rise {rise:.1}{unit}, last day's median less the first's {step:.1}{unit}, each at \
             most {allowance:.1}{unit} (median {middle:.1}{unit})"
        ),
    }
}

/// Drift of a latency series: its rise within its spread, and its last
/// day's median at most [`LATENCY_GROWTH`] above its first day's. With
/// `lower_is_worse` the second is read the other way round.
fn drift(name: &'static str, series: &Series, unit: &str, lower_is_worse: bool) -> Bound {
    if !series.decidable() {
        return pending(DRIFT, name, TOO_FEW);
    }
    let values = series.values();
    let (rise, spread) = (rise(&series.points), spread(&values));
    let (first, last) = (median(&series.first), median(&series.last));
    let kept = match lower_is_worse {
        false => last <= first * (1.0 + LATENCY_GROWTH),
        true => last >= first * (1.0 - LATENCY_GROWTH),
    };
    Bound {
        part: DRIFT,
        name,
        holds: Some(rise.abs() <= spread && kept),
        detail: format!(
            "rise {rise:+.3}{unit} within the spread {spread:.3}{unit}; median {first:.3}{unit} on \
             the first day, {last:.3}{unit} on the last ({:+.1}%, at most {}{:.0}%)",
            100.0 * (last / first.max(f64::MIN_POSITIVE) - 1.0),
            if lower_is_worse { "-" } else { "+" },
            100.0 * LATENCY_GROWTH
        ),
    }
}

/// Every bound of the check over `windows`, with how the run ended where
/// it has (`end`: the result and the reason of `end.json`).
pub fn bounds(header: &Header, windows: &[Window], end: Option<(&str, &str)>) -> Vec<Bound> {
    let spans = Spans::new(windows, header.duration_s, header.window_s);
    let judged = &spans.judged;
    let mut found = Vec::new();

    found.push(match end {
        None => pending(RUN, "ended as done at its duration", "under way"),
        Some((result, reason)) => Bound {
            part: RUN,
            name: "ended as done at its duration",
            holds: Some(result == "done" && reason.starts_with("the duration")),
            detail: format!("{result}: {reason}"),
        },
    });
    let span_e = header.duration_s * 6.0 / 7.0;
    let covered: f64 = judged.iter().map(|w| w.end_s - w.start_s).sum();
    found.push(Bound {
        part: RUN,
        name: "the judged windows cover the judged span",
        holds: match (end, covered >= COVERED * span_e) {
            (_, true) => Some(true),
            (None, false) => None,
            (Some(_), false) => Some(false),
        },
        detail: format!(
            "{:.1} h of {:.1} h ({} windows)",
            covered / 3600.0,
            span_e / 3600.0,
            judged.len()
        ),
    });

    found.push(match judged.is_empty() {
        true => pending(DEAD, "dead share of the segments", "no judged window yet"),
        false => {
            let mean = judged
                .iter()
                .map(|w| w.dead_percent.mean)
                .fold(0.0, f64::max);
            let most = judged
                .iter()
                .map(|w| w.dead_percent.max)
                .fold(0.0, f64::max);
            Bound {
                part: DEAD,
                name: "dead share of the segments",
                holds: Some(mean <= DEAD_SHARE_MEAN && most <= DEAD_SHARE_SAMPLE),
                detail: format!(
                    "the most of the windows' means {mean:.2}% (at most {DEAD_SHARE_MEAN}%), the \
                     most of any sample {most:.2}% (at most {DEAD_SHARE_SAMPLE}%)"
                ),
            }
        }
    });
    let mib = 1024.0 * 1024.0;
    found.push(growth(
        DEAD,
        "the database's files do not grow",
        &Series::of(&spans, |w| w.db_bytes.mean / mib),
        " MiB",
        |middle| SIZE_GROWTH * middle,
    ));
    found.push(growth(
        DEAD,
        "the bytes allocated with the checkpoints do not grow",
        &Series::of(&spans, |w| w.disk_bytes.mean / mib),
        " MiB",
        |middle| SIZE_GROWTH * middle,
    ));
    found.push(match judged.is_empty() {
        true => pending(DEAD, "log held within max_log_held", "no judged window yet"),
        false => {
            let most = judged.iter().map(|w| w.log_held.max).fold(0.0, f64::max);
            let bound = header.max_log_held as f64;
            Bound {
                part: DEAD,
                name: "log held within max_log_held",
                holds: Some(most <= bound),
                detail: format!(
                    "the most {:.1} MiB, at most {:.1} MiB",
                    most / mib,
                    bound / mib
                ),
            }
        }
    });

    found.push(drift(
        "p99 of the blocks' times",
        &Series::of(&spans, |w| w.block_ms.p99),
        " ms",
        false,
    ));
    found.push(drift(
        "p99 of the commits' times",
        &Series::of(&spans, |w| w.commit_ms.p99),
        " ms",
        false,
    ));
    let rate = header.blocks_per_second;
    found.push(match (rate > 0.0, judged.is_empty()) {
        (_, true) => pending(DRIFT, "the load was held", "no judged window yet"),
        (true, false) => {
            let kept = (judged.iter())
                .map(|w| w.blocks as f64 / (rate * (w.end_s - w.start_s)))
                .fold(f64::INFINITY, f64::min);
            Bound {
                part: DRIFT,
                name: "the load was held",
                holds: Some(kept >= PACE_KEPT),
                detail: format!(
                    "the fewest blocks of a window {:.1}% of its schedule (at least {:.0}%)",
                    100.0 * kept,
                    100.0 * PACE_KEPT
                ),
            }
        }
        (false, false) => {
            let mut bound = drift(
                "the load was held",
                &Series::of(&spans, |w| w.blocks as f64 / (w.end_s - w.start_s)),
                " blocks/s",
                true,
            );
            bound.part = DRIFT;
            bound
        }
    });

    found.push(growth(
        LEAK,
        "resident memory",
        &Series::of(&spans, |w| w.rss_bytes.mean / mib),
        " MiB",
        |middle| (RSS_ALLOWANCE / mib).max(RSS_GROWTH * middle),
    ));
    found.push(match judged.is_empty() {
        true => pending(LEAK, "descriptors", "no judged window yet"),
        false => {
            let least = judged
                .iter()
                .map(|w| w.fd_headroom.min)
                .fold(f64::INFINITY, f64::min);
            let series = Series::of(&spans, |w| w.fds.mean);
            let mut trend = growth(LEAK, "descriptors", &series, "", |middle| {
                FD_RISE.max(SIZE_GROWTH * middle)
            });
            let within = least >= 0.0;
            trend.holds = trend
                .holds
                .map(|holds| holds && within)
                .or((!within).then_some(false));
            trend.detail = format!(
                "the least headroom under the bound of the files {least:.0}; {}",
                trend.detail
            );
            trend
        }
    });
    found.push(match (spans.warm_up.is_empty(), judged.is_empty()) {
        (true, _) | (_, true) => pending(LEAK, "threads", "no warm-up or no judged window yet"),
        (false, false) => {
            let before = spans
                .warm_up
                .iter()
                .map(|w| w.threads.max)
                .fold(0.0, f64::max);
            let after = judged.iter().map(|w| w.threads.max).fold(0.0, f64::max);
            Bound {
                part: LEAK,
                name: "threads",
                holds: Some(after <= before),
                detail: format!("the most {after:.0}, the warm-up's most {before:.0}"),
            }
        }
    });
    found
}

/// Reads a soak's directory: its header, its windows and how it ended.
pub fn read(
    dir: &std::path::Path,
) -> Result<(Header, Vec<Window>, Option<super::record::End>), BenchError> {
    let layout = super::record::Layout::new(dir);
    let text = |path: &std::path::Path| {
        std::fs::read_to_string(path)
            .map_err(|error| BenchError::io(format!("reading {}", path.display()), error))
    };
    let decode = |path: &std::path::Path, error: serde_json::Error| {
        BenchError::Check(format!("{}: {error}", path.display()))
    };
    let header_path = layout.header();
    let header: Header =
        serde_json::from_str(&text(&header_path)?).map_err(|e| decode(&header_path, e))?;
    let windows_path = layout.windows();
    let windows = match windows_path.exists() {
        false => Vec::new(),
        true => (text(&windows_path)?.lines())
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).map_err(|e| decode(&windows_path, e)))
            .collect::<Result<_, _>>()?,
    };
    let end_path = layout.end();
    let end = match end_path.exists() {
        false => None,
        true => Some(serde_json::from_str(&text(&end_path)?).map_err(|e| decode(&end_path, e))?),
    };
    Ok((header, windows, end))
}

/// The check's report over a soak's records: the run, its last window,
/// and every bound with the verdict.
pub fn report(
    header: &Header,
    windows: &[Window],
    end: Option<&super::record::End>,
) -> (String, Verdict) {
    let bounds = bounds(
        header,
        windows,
        end.map(|end| (end.result.as_str(), end.reason.as_str())),
    );
    let verdict = Verdict::of(&bounds);
    let mut out = String::new();
    let mib = |bytes: f64| bytes / (1024.0 * 1024.0);
    let _ = writeln!(
        out,
        "soak of {} documents ({} creates, {} deletes, {} replacements a block, {} blocks/s), \
         commit {}, on {} ({})",
        header.documents,
        header.creates,
        header.creates,
        header.updates,
        header.blocks_per_second,
        header.commit.as_deref().unwrap_or("unknown"),
        header
            .machine
            .label
            .as_deref()
            .unwrap_or(&header.machine.os),
        header.machine.cpu.as_deref().unwrap_or("unknown cpu"),
    );
    let _ = writeln!(
        out,
        "started {} (unix), load {}, duration {:.1} h, settings {:?}",
        header.started_at_unix,
        header
            .load_s
            .map_or_else(|| "under way".to_string(), |s| format!("{s:.0} s")),
        header.duration_s / 3600.0,
        header.engine
    );
    match end {
        Some(end) => {
            let _ = writeln!(
                out,
                "ended {}: {} (unix {})",
                end.result, end.reason, end.at_unix
            );
        }
        None => {
            let _ = writeln!(out, "under way");
        }
    }
    if let Some(w) = windows.last() {
        let _ = writeln!(
            out,
            "last window {} at {:.2} h: {} blocks ({:.1}/s, {:.1} s behind), block p50/p99/max \
             {:.2}/{:.2}/{:.2} ms, commit p99 {:.2} ms, checkpoints {} (max {:.1} ms), dead {:.1}% \
             (values {:.1}%), db {:.0} MiB, disk {:.0} MiB, rss {:.0} MiB, fds {:.0}, threads \
             {:.0}, log held {:.1} MiB, long snapshot {}",
            w.index,
            w.end_s / 3600.0,
            w.blocks,
            w.blocks as f64 / (w.end_s - w.start_s).max(f64::MIN_POSITIVE),
            w.behind_s,
            w.block_ms.p50,
            w.block_ms.p99,
            w.block_ms.max,
            w.commit_ms.p99,
            w.checkpoint_ms.count,
            w.checkpoint_ms.max,
            w.dead_percent.mean,
            w.value_dead_percent.mean,
            mib(w.db_bytes.mean),
            mib(w.disk_bytes.mean),
            mib(w.rss_bytes.mean),
            w.fds.mean,
            w.threads.max,
            mib(w.log_held.max),
            w.long_snapshot_age_s
                .map_or_else(|| "closed".to_string(), |age| format!("open {:.0} s", age)),
        );
    }
    for bound in &bounds {
        let word = match bound.holds {
            Some(true) => "holds",
            Some(false) => "BROKEN",
            None => "pending",
        };
        let _ = writeln!(
            out,
            "{word:8} {}: {}: {}",
            bound.part, bound.name, bound.detail
        );
    }
    let _ = writeln!(out, "verdict: {}", verdict.word());
    (out, verdict)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bench::{
        machine::Machine,
        soak::record::{Gauge, Percentiles},
    };

    const DAY: f64 = 86_400.0;
    const WINDOW: f64 = 3_600.0;

    fn header(rate: f64) -> Header {
        Header {
            commit: Some("c".to_string()),
            machine: Machine::default(),
            started_at_unix: 0,
            load_s: Some(1.0),
            churn_started_at_unix: Some(1),
            duration_s: 7.0 * DAY,
            window_s: WINDOW,
            sample_s: 10.0,
            seed: 1,
            documents: 10,
            owners: 1,
            creates: 6,
            updates: 8,
            reads: 2,
            blocks_per_second: rate,
            checkpoint_every_s: 600.0,
            checkpoints_kept: 3,
            short_snapshot_s: (10.0, 2.0),
            long_snapshot_s: (21_600.0, 3_600.0),
            max_disk_bytes: 1 << 40,
            engine: Vec::new(),
            max_log_held: 256 << 20,
        }
    }

    fn flat(value: f64) -> Gauge {
        Gauge {
            mean: value,
            min: value,
            max: value,
            last: value,
        }
    }

    /// Seven days of hourly windows of a run that holds every bound: flat
    /// values with a wobble that repeats every four windows.
    fn steady() -> Vec<Window> {
        (0..168u64)
            .map(|index| {
                let wobble = [0.0, 0.1, -0.1, 0.05][index as usize % 4];
                let p99 = 2.0 * (1.0 + wobble);
                Window {
                    index,
                    start_s: index as f64 * WINDOW,
                    end_s: (index + 1) as f64 * WINDOW,
                    blocks: 25 * 3_600,
                    block_ms: Percentiles {
                        count: 90_000,
                        p99,
                        ..Percentiles::default()
                    },
                    commit_ms: Percentiles {
                        count: 90_000,
                        p99: p99 / 2.0,
                        ..Percentiles::default()
                    },
                    samples: 360,
                    dead_percent: Gauge {
                        max: 19.0,
                        ..flat(15.0 + wobble)
                    },
                    db_bytes: flat(1e9 * (1.0 + wobble / 10.0)),
                    disk_bytes: flat(1.5e9),
                    rss_bytes: flat(600e6 * (1.0 + wobble / 10.0)),
                    fds: flat(90.0),
                    fd_headroom: flat(40.0),
                    threads: flat(6.0),
                    log_held: flat(80e6),
                    ..Window::default()
                }
            })
            .collect()
    }

    fn done() -> Option<(&'static str, &'static str)> {
        Some(("done", "the duration of 604800s is reached"))
    }

    fn broken(bounds: &[Bound]) -> Vec<&'static str> {
        (bounds.iter())
            .filter(|bound| bound.holds == Some(false))
            .map(|bound| bound.name)
            .collect()
    }

    #[test]
    fn a_steady_run_holds_every_bound() {
        let bounds = bounds(&header(25.0), &steady(), done());
        assert_eq!(bounds.len(), 12);
        assert!(
            bounds.iter().all(|bound| bound.holds == Some(true)),
            "{bounds:#?}"
        );
        assert_eq!(Verdict::of(&bounds), Verdict::Pass);
        let unpaced = bounds_of(header(0.0), steady());
        assert_eq!(Verdict::of(&unpaced), Verdict::Pass, "{unpaced:#?}");
    }

    fn bounds_of(header: Header, windows: Vec<Window>) -> Vec<Bound> {
        bounds(&header, &windows, done())
    }

    /// Each bound is broken by a run that breaks it, and by nothing else.
    #[test]
    fn each_bound_is_broken_by_what_it_bounds() {
        let judged = |windows: &mut Vec<Window>, change: &dyn Fn(f64, &mut Window)| {
            for window in windows.iter_mut().filter(|w| w.start_s >= DAY) {
                let days = (window.start_s - DAY) / DAY;
                change(days, window);
            }
        };
        type Change = Box<dyn Fn(f64, &mut Window)>;
        let cases: Vec<(&str, Change)> = vec![
            (
                "dead share of the segments",
                Box::new(|_, w| w.dead_percent.mean = 21.0),
            ),
            (
                "dead share of the segments",
                Box::new(|_, w| w.dead_percent.max = 31.0),
            ),
            (
                "the database's files do not grow",
                Box::new(|days, w| w.db_bytes.mean *= 1.0 + 0.04 * days),
            ),
            (
                "the bytes allocated with the checkpoints do not grow",
                Box::new(|days, w| w.disk_bytes.mean *= 1.0 + 0.04 * days),
            ),
            (
                "log held within max_log_held",
                Box::new(|_, w| w.log_held.max = 300e6),
            ),
            (
                "p99 of the blocks' times",
                Box::new(|days, w| w.block_ms.p99 *= 1.0 + 0.1 * days),
            ),
            (
                "p99 of the commits' times",
                Box::new(|days, w| w.commit_ms.p99 *= 1.0 + 0.1 * days),
            ),
            ("the load was held", Box::new(|_, w| w.blocks = 80_000)),
            (
                "resident memory",
                Box::new(|days, w| w.rss_bytes.mean += 40e6 * days),
            ),
            ("descriptors", Box::new(|_, w| w.fd_headroom.min = -1.0)),
            ("descriptors", Box::new(|days, w| w.fds.mean += 10.0 * days)),
            ("threads", Box::new(|_, w| w.threads.max = 7.0)),
        ];
        for (name, change) in cases {
            let mut windows = steady();
            judged(&mut windows, &*change);
            let bounds = bounds_of(header(25.0), windows);
            assert_eq!(broken(&bounds), [name], "{bounds:#?}");
            assert_eq!(Verdict::of(&bounds), Verdict::Fail);
        }

        // A step on the last day alone, within the line's fit: the
        // medians of the first and the last day tell it.
        let mut windows = steady();
        for window in windows.iter_mut().filter(|w| w.start_s >= 6.0 * DAY) {
            window.block_ms.p99 *= 1.3;
        }
        assert!(broken(&bounds_of(header(25.0), windows)).contains(&"p99 of the blocks' times"));

        // Without a pace, fewer blocks a second is the drift.
        let mut windows = steady();
        judged(&mut windows, &|days, w| {
            w.blocks = (90_000.0 * (1.0 - 0.1 * days)) as u64
        });
        assert_eq!(
            broken(&bounds_of(header(0.0), windows)),
            ["the load was held"]
        );
    }

    /// The warm-up is judged by nothing.
    #[test]
    fn the_warm_up_is_not_judged() {
        let mut windows = steady();
        for window in windows.iter_mut().filter(|w| w.start_s < DAY) {
            window.dead_percent = flat(60.0);
            window.rss_bytes = flat(5e9);
            window.block_ms.p99 = 100.0;
            window.threads.max = 9.0;
        }
        assert_eq!(
            Verdict::of(&bounds_of(header(25.0), windows)),
            Verdict::Pass
        );
    }

    /// A run under way is incomplete until it ends; one that ended early,
    /// at a stop file or by a failure, fails.
    #[test]
    fn a_run_is_judged_whole() {
        let windows = steady();
        let under_way = bounds(&header(25.0), &windows[..30], None);
        assert_eq!(
            Verdict::of(&under_way),
            Verdict::Incomplete,
            "{under_way:#?}"
        );
        let early = bounds(&header(25.0), &windows[..10], None);
        assert!(early.iter().filter(|bound| bound.holds.is_none()).count() > 6);
        let stopped = bounds(
            &header(25.0),
            &windows[..100],
            Some(("done", "STOP was found")),
        );
        assert_eq!(
            broken(&stopped),
            [
                "ended as done at its duration",
                "the judged windows cover the judged span"
            ]
        );
        let failed = bounds(
            &header(25.0),
            &windows,
            Some(("failed", "a read found nothing")),
        );
        assert_eq!(broken(&failed), ["ended as done at its duration"]);
        // A short last window is not judged.
        let mut windows = steady();
        windows.push(Window {
            start_s: 7.0 * DAY,
            end_s: 7.0 * DAY + 60.0,
            dead_percent: flat(90.0),
            ..Window::default()
        });
        assert_eq!(
            Verdict::of(&bounds_of(header(25.0), windows)),
            Verdict::Pass
        );
    }

    #[test]
    fn rise_spread_and_percentiles() {
        let line: Vec<(f64, f64)> = (0..11).map(|x| (x as f64, 3.0 + 2.0 * x as f64)).collect();
        assert!((rise(&line) - 20.0).abs() < 1e-9);
        assert_eq!(rise(&line[..1]), 0.0);
        assert_eq!(rise(&[(1.0, 1.0), (1.0, 5.0)]), 0.0);
        let values: Vec<f64> = (1..=10).map(f64::from).collect();
        assert_eq!(percentile(&values, 0.9), 9.0);
        assert_eq!(percentile(&values, 0.1), 1.0);
        assert_eq!(spread(&values), 8.0);
        assert_eq!(median(&values), 5.0);
        assert_eq!(percentile(&[], 0.5), 0.0);
        assert_eq!(Verdict::Pass.word(), "PASS");
        assert_eq!(Verdict::Fail.word(), "FAIL");
        assert_eq!(Verdict::Incomplete.word(), "INCOMPLETE");
    }

    /// The report names the run, its last window and every bound.
    #[test]
    fn the_report_says_every_bound_and_the_verdict() {
        let windows = steady();
        let end = super::super::record::End {
            result: "done".to_string(),
            reason: "the duration of 604800s is reached".to_string(),
            at_unix: 9,
        };
        let (report, verdict) = report(&header(25.0), &windows, Some(&end));
        assert_eq!(verdict, Verdict::Pass);
        assert!(report.contains("commit c"), "{report}");
        assert!(report.contains("ended done: the duration"), "{report}");
        assert!(report.contains("last window 167 at 168.00 h"), "{report}");
        assert_eq!(report.matches("\nholds ").count(), 12, "{report}");
        assert!(report.ends_with("verdict: PASS\n"), "{report}");
        let (report, verdict) = report_of(&windows[..20]);
        assert_eq!(verdict, Verdict::Incomplete);
        assert!(
            report.contains("under way") && report.contains("pending"),
            "{report}"
        );
        let (report, _) = report_of(&[]);
        assert!(!report.contains("last window"), "{report}");
    }

    fn report_of(windows: &[Window]) -> (String, Verdict) {
        report(&header(25.0), windows, None)
    }
}
