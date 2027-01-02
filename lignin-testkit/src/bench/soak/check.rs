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
//! **The cycle.** While the long snapshot is held, what it pins stays on
//! disk and in the segments' count, and the blocks are slower; when it
//! closes, all of that is freed at once (a trial run grew the store from
//! 0.95 to 5.9 GB in a hold of four minutes). It opens at the same offset
//! of every cycle of its interval, so a series is read **by bin**: a
//! judged window's bin is its number of windows from the start of the
//! churn, modulo the windows of a cycle (the long snapshot's interval over
//! the window's length, which the settings make a whole number). On the
//! defaults that is 36 bins of four windows a day each, and a bin holds
//! windows alike, held, recovering or neither.
//!
//! Figures of a series of window values:
//!
//! - its **rise**: the slope of the least-squares line through its
//!   **residuals** (each value less the mean of its bin over `E`, which
//!   takes the cycle out) against the windows' times, times the time from
//!   `E`'s first window to its last. A line through the values themselves
//!   would lean by a share of the pulses' height whenever `E` does not
//!   hold them whole in phase;
//! - its **spread**: the 90th percentile of the residuals less their 10th
//!   (nearest ranks): the band in which four windows in five lie;
//! - its **steps**, one a bin: for a size, the most of the bin's values
//!   after the first day less the most on the first day; for a latency,
//!   the mean on the last day over the mean on the first. A growth that
//!   shows in one phase alone (in the holds, after them), in the middle of
//!   the run or late in it in one window, shows in the step of its bin.
//!
//! A size, the resident memory and the descriptors are read on the median
//! of a window's samples: a reading on either side of a close of the long
//! snapshot, which falls a few seconds sooner in one cycle than in another
//! at a window's end, does not move it, and a leak or a backlog that lasts
//! the window does. A size's step can be found broken at any time, since
//! a later window only adds to it. A rise and a latency's step can still
//! come back, so they are decided once the run has ended, and are
//! reported before that.
//!
//! # The bounds
//!
//! **Dead space bounded**, all of:
//!
//! 1. The dead share of the segments, as the cleaner accounts it
//!    (`Space::dead_percent`), on the mean of a window's samples: at most
//!    [`DEAD_SHARE_MEAN`] in every judged window that is not recovering,
//!    and at most [`DEAD_SHARE_RECOVERING`] in every judged window. A
//!    window is recovering when the long snapshot closed within it, or
//!    when it begins less than one hold of the long snapshot after a
//!    close. 20 is the
//!    operator's bound (`docs/lignindb/operator/tuning.md`: 14 that the
//!    cleaner leaves and 4 that wait for a table checkpoint, read after a
//!    pass, with no reader on an old version). When the long snapshot
//!    closes, what it held is freed at once: the trial run's samples read
//!    up to 84% dead in the first seconds after each close, under 21%
//!    within a minute, and 19 to 21% for three minutes more after the first
//!    of its two closes. A pile of a longer hold may take longer. The
//!    windows of one hold after a close are judged at the higher bound;
//!    with windows of ten minutes the first seconds add about two points
//!    to a window's mean. The most of any sample is reported.
//! 2. The bytes of the database's files (the checkpoints not counted), the
//!    bytes of the value log's values, and the bytes allocated for the
//!    database and its checkpoints (each file once) do not grow: for each,
//!    the rise is at most [`SIZE_GROWTH`] of their median over `E`, and
//!    every bin's step at most [`SIZE_GROWTH`] of the bin's most on the
//!    first day. The live documents
//!    are as many at every block and of one size, so what the database
//!    holds does not change.
//! 3. The log that no table checkpoint covers is never above
//!    `max_log_held` by more than [`LOG_HELD_SLACK`]: a committer is made
//!    to wait at `max_log_held`, so one group can take it past.
//!
//! **No latency drift**, for the 99th percentile of the blocks' times
//! (their operations and their commit) and that of the commits' times,
//! each a series of one value a window, both of:
//!
//! 1. the rise over `E`, up or down, is within the spread, or within
//!    [`LATENCY_FLOOR`] of the values' median where that is more;
//! 2. every bin's last day is at most [`LATENCY_GROWTH`] above its first,
//!    on their means.
//!
//! These are the check's limits of detection: a PASS allows a drift whose
//! rise is within the larger of the spread and a tenth of the median and
//! whose last day is within a quarter of its first in every bin. The report gives both
//! figures as measured.
//!
//! And the load was held: in a run with a pace every judged window
//! committed at least [`PACE_KEPT`] of the blocks its length schedules;
//! in a run without one the blocks a second obey 1 and 2, with "above"
//! read as "below".
//!
//! **No leak**, all of:
//!
//! 1. The process's resident memory, as the sizes are, with
//!    [`RSS_ALLOWANCE`] bytes or [`RSS_GROWTH`] of the median (of the
//!    bin's most, for a step), whichever is more.
//! 2. Descriptors: in every sample of `E` the process holds no more than
//!    one for each segment, value-log file and log file and
//!    [`FD_ALLOWANCE`](super::record::FD_ALLOWANCE) more (no checkpoint is
//!    open at a sample); and as the sizes are, with [`FD_RISE`]
//!    descriptors or [`SIZE_GROWTH`], whichever is more.
//! 3. Threads: no sample of `E` has more than the most of the warm-up's
//!    windows in which every probe was read; with none, the bound is
//!    pending.
//!
//! **And the run itself**, all of:
//!
//! 1. It ended as done at its duration (`end.json`'s cause, not a stop
//!    file, not failed), and its store was verified (below).
//!    Its last step opens the store again by itself and closes it with
//!    the whole check of `lignin verify`, which must find it sound.
//! 2. Its records are whole: the windows are numbered from 0 in order,
//!    the first begins at 0 and each where the one before ended, each ends
//!    later than it begins, as many are read as the run says it wrote and
//!    no last line is cut, the judged ones cover at least [`COVERED`] of
//!    `E` (their time within `E`), and every judged window holds at least
//!    [`SAMPLES_KEPT`] of the samples its length schedules, each with
//!    every probe of the process and the disk read.
//! 3. The maintenance ran over `E`: at least [`SCHEDULE_KEPT`] of the
//!    checkpoints and of the short snapshots that its length schedules,
//!    the long snapshot as many times as its schedule fits in `E` less
//!    one, at least one checkpoint opened, checked and deleted, and every
//!    checkpoint made in `E` but the kept ones, and reads through both
//!    kinds of snapshot. A run whose settings
//!    schedule none of it cannot pass.
//!
//! A bound that the records do not yet decide (a run under way, or a bin
//! with no window on the first or the last day) is pending. The check
//! passes when every bound holds, fails when one does not, and is
//! incomplete otherwise.

use std::fmt::Write as _;

use super::{
    record::{End, Window},
    Header,
};
use crate::bench::BenchError;

/// The most dead share of the segments on a window's mean, in a hundred,
/// outside the recovery after the long snapshot.
pub const DEAD_SHARE_MEAN: f64 = 20.0;
/// The most dead share of the segments on any window's mean, in a hundred.
pub const DEAD_SHARE_RECOVERING: f64 = 30.0;
/// The most a size may grow over `E`, as a share of its median.
pub const SIZE_GROWTH: f64 = 0.10;
/// How far above `max_log_held` the log held may be read: one commit
/// group, which for the soak's blocks is a few hundred KiB.
pub const LOG_HELD_SLACK: f64 = 16.0 * 1024.0 * 1024.0;
/// The most the last day's median latency may be above the first day's,
/// as a share of the first day's.
pub const LATENCY_GROWTH: f64 = 0.25;
/// A latency's rise is within the noise up to this share of its median,
/// where its spread is smaller.
pub const LATENCY_FLOOR: f64 = 0.10;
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
/// The share of its scheduled samples a judged window must hold.
pub const SAMPLES_KEPT: f64 = 0.8;
/// The share of the scheduled checkpoints and short snapshots that must
/// have been made over `E`.
pub const SCHEDULE_KEPT: f64 = 0.9;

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
    /// Those after the first day.
    pub after_first_day: Vec<&'a Window>,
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
        let after_first_day = (judged.iter().copied())
            .filter(|w| w.start_s >= 2.0 * seventh)
            .collect();
        let last_day = (judged.iter().copied())
            .filter(|w| w.start_s >= 6.0 * seventh)
            .collect();
        Spans {
            warm_up,
            judged,
            first_day,
            after_first_day,
            last_day,
        }
    }
}

/// A series of one value a judged window, by the window's offset in the
/// long snapshot's cycle: its **bin**, the window's number of windows from
/// the start of the churn modulo the windows of a cycle. The long snapshot
/// opens and closes at the same offsets of every cycle, and so do the
/// checkpoints, so the windows of one bin are alike whatever phase it is.
struct Binned {
    bins: usize,
    /// Each judged window's time, value and bin.
    points: Vec<(f64, f64, usize)>,
    /// The values of the first day, of every judged window after it, and
    /// of the last day, by bin.
    first: Vec<Vec<f64>>,
    after: Vec<Vec<f64>>,
    last: Vec<Vec<f64>>,
    /// Whether the run has ended: what can still come back within a bound
    /// is decided only then.
    ended: bool,
}

impl Binned {
    fn of(spans: &Spans<'_>, header: &Header, ended: bool, value: impl Fn(&Window) -> f64) -> Self {
        let bins = bins_of(header);
        let bin = |w: &Window| ((w.start_s / header.window_s).round() as usize) % bins;
        let by_bin = |windows: &[&Window]| {
            let mut found = vec![Vec::new(); bins];
            for w in windows {
                found[bin(w)].push(value(w));
            }
            found
        };
        let time = |w: &Window| (w.start_s + w.end_s) / 2.0;
        Binned {
            bins,
            points: spans
                .judged
                .iter()
                .map(|w| (time(w), value(w), bin(w)))
                .collect(),
            first: by_bin(&spans.first_day),
            after: by_bin(&spans.after_first_day),
            last: by_bin(&spans.last_day),
            ended,
        }
    }

    fn values(&self) -> Vec<f64> {
        self.points.iter().map(|p| p.1).collect()
    }

    /// Whether every bin has a window on the first and on the last day.
    fn decidable(&self) -> bool {
        (0..self.bins).all(|bin| !self.first[bin].is_empty() && !self.last[bin].is_empty())
    }

    /// The points less the mean of their bin over `E`: the series with the
    /// cycle taken out.
    fn residuals(&self) -> Vec<(f64, f64)> {
        let mut sums = vec![(0.0, 0u32); self.bins];
        for &(_, value, bin) in &self.points {
            sums[bin].0 += value;
            sums[bin].1 += 1;
        }
        let mean = |bin: usize| sums[bin].0 / f64::from(sums[bin].1.max(1));
        (self.points.iter())
            .map(|&(time, value, bin)| (time, value - mean(bin)))
            .collect()
    }
}

/// The windows of a cycle of the long snapshot: its interval over the
/// window's length, at least one.
fn bins_of(header: &Header) -> usize {
    ((header.long_snapshot_s.0 / header.window_s).round() as usize).max(1)
}

fn mean(values: &[f64]) -> f64 {
    values.iter().sum::<f64>() / values.len().max(1) as f64
}

fn highest(values: &[f64]) -> f64 {
    values.iter().copied().fold(f64::NEG_INFINITY, f64::max)
}

fn pending(part: &'static str, name: &'static str, why: &str) -> Bound {
    Bound {
        part,
        name,
        holds: None,
        detail: why.to_string(),
    }
}

fn decided(part: &'static str, name: &'static str, holds: bool, detail: String) -> Bound {
    Bound {
        part,
        name,
        holds: Some(holds),
        detail,
    }
}

const IN_MIB: f64 = 1024.0 * 1024.0;
const DEAD: &str = "dead space bounded";
const DRIFT: &str = "no latency drift";
const LEAK: &str = "no leak";
const RUN: &str = "the run";
const TOO_FEW: &str = "a bin of the cycle has no window on the first or the last day so far";
const NO_WINDOW: &str = "no judged window yet";

/// Growth of a series: in every bin, every window after the first day
/// within `allowed` of the first day's most above it, which can be found
/// broken at any time; and, once the run has ended with every bin seen on
/// the last day, the rise of its residuals within `allowed` of its median
/// over `E`.
fn growth(
    part: &'static str,
    name: &'static str,
    series: &Binned,
    unit: &str,
    allowed: impl Fn(f64) -> f64,
) -> Bound {
    if !(0..series.bins).all(|bin| !series.first[bin].is_empty()) {
        return pending(part, name, TOO_FEW);
    }
    let middle = median(&series.values());
    let allowance = allowed(middle);
    let rise = rise(&series.residuals());
    // The bin whose windows go furthest past their allowance.
    let worst = (0..series.bins)
        .filter(|bin| !series.after[*bin].is_empty())
        .map(|bin| {
            let first = highest(&series.first[bin]);
            (bin, highest(&series.after[bin]) - first, allowed(first))
        })
        .max_by(|a, b| (a.1 - a.2).total_cmp(&(b.1 - b.2)));
    let stepped = worst.is_some_and(|(_, step, allowance)| step > allowance);
    let holds = match (stepped, series.ended && series.decidable()) {
        (true, _) => Some(false),
        (false, true) => Some(rise <= allowance),
        (false, false) => None,
    };
    Bound {
        part,
        name,
        holds,
        detail: format!(
            "rise {rise:.1}{unit} with the cycle taken out, at most {allowance:.1}{unit} (median \
             {middle:.1}{unit}{}); {}",
            if series.ended {
                ""
            } else {
                ", decided at the end"
            },
            worst.map_or_else(
                || "no window after the first day yet".to_string(),
                |(bin, step, allowance)| format!(
                    "the most of a window after the first day above the first day's most, in \
                     bin {bin} of {}, {step:.1}{unit}, at most {allowance:.1}{unit}",
                    series.bins
                )
            )
        ),
    }
}

/// Drift of a latency series: the rise of its residuals within their
/// spread or [`LATENCY_FLOOR`] of the median, and in every bin the last
/// day's mean at most [`LATENCY_GROWTH`] above the first day's. With
/// `lower_is_worse` "above" is read as "below".
fn drift(name: &'static str, series: &Binned, unit: &str, lower_is_worse: bool) -> Bound {
    if !series.decidable() {
        return pending(DRIFT, name, TOO_FEW);
    }
    let mut bound = drift_now(name, series, unit, lower_is_worse);
    if !series.ended {
        // The last day's means and the rise can still come back.
        bound.holds = None;
        bound.detail = format!("{}; decided at the end", bound.detail);
    }
    bound
}

fn drift_now(name: &'static str, series: &Binned, unit: &str, lower_is_worse: bool) -> Bound {
    let residuals = series.residuals();
    let values: Vec<f64> = residuals.iter().map(|p| p.1).collect();
    let middle = median(&series.values());
    let tolerance = spread(&values).max(LATENCY_FLOOR * middle);
    let rise = rise(&residuals);
    let change = |bin: usize| {
        mean(&series.last[bin]) / mean(&series.first[bin]).max(f64::MIN_POSITIVE) - 1.0
    };
    let worst = (0..series.bins)
        .map(|bin| (bin, change(bin)))
        .max_by(|a, b| match lower_is_worse {
            false => a.1.total_cmp(&b.1),
            true => b.1.total_cmp(&a.1),
        })
        .expect("a bin");
    let kept = match lower_is_worse {
        false => worst.1 <= LATENCY_GROWTH,
        true => worst.1 >= -LATENCY_GROWTH,
    };
    decided(
        DRIFT,
        name,
        rise.abs() <= tolerance && kept,
        format!(
            "rise {rise:+.3}{unit} with the cycle taken out, within {tolerance:.3}{unit} (the \
             spread, or a tenth of the median {middle:.3}{unit}); the last day's mean against \
             the first's in bin {} of {}, the furthest, {:+.1}% (at most {}{:.0}%)",
            worst.0,
            series.bins,
            100.0 * worst.1,
            if lower_is_worse { "-" } else { "+" },
            100.0 * LATENCY_GROWTH
        ),
    )
}

/// The most of `of` over `windows`.
fn most(windows: &[&Window], of: impl Fn(&Window) -> f64) -> f64 {
    windows
        .iter()
        .map(|w| of(w))
        .fold(f64::NEG_INFINITY, f64::max)
}

/// The sum of `of` over `windows`.
fn sum(windows: &[&Window], of: impl Fn(&Window) -> u64) -> u64 {
    windows.iter().map(|w| of(w)).sum()
}

/// The bounds of the run itself: how it ended, its records, its
/// maintenance.
fn run_bounds(
    header: &Header,
    windows: &[Window],
    spans: &Spans<'_>,
    end: Option<&End>,
    cut: bool,
) -> Vec<Bound> {
    let judged = &spans.judged;
    let mut found = vec![match end {
        None => pending(RUN, "ended as done at its duration", "under way"),
        Some(end) => decided(
            RUN,
            "ended as done at its duration",
            end.result == "done" && end.cause.as_deref() == Some("duration") && end.verified,
            format!(
                "{} ({}, {}): {}",
                end.result,
                end.cause.as_deref().unwrap_or("no cause"),
                if end.verified {
                    "verified"
                } else {
                    "not verified"
                },
                end.reason
            ),
        ),
    }];

    let seventh = header.duration_s / 7.0;
    let span_e = 6.0 * seventh;
    let within_e = |w: &Window| (w.end_s.min(header.duration_s) - w.start_s.max(seventh)).max(0.0);
    let covered: f64 = judged.iter().map(|w| within_e(w)).sum();
    let begun = windows.first().is_none_or(|w| w.start_s == 0.0);
    let onward = windows.iter().all(|w| w.end_s > w.start_s);
    let written = end.and_then(|end| end.windows);
    // Under way, a cut last line is an append that a read met half done.
    let all_read = match end {
        None => (!cut).then_some(true),
        Some(end) if end.result == "done" => Some(!cut && written == Some(windows.len() as u64)),
        Some(_) => Some(!cut),
    };
    let numbered = windows
        .iter()
        .enumerate()
        .all(|(at, w)| w.index == at as u64);
    let joined = windows
        .windows(2)
        .all(|pair| pair[1].start_s == pair[0].end_s);
    let per_window = |w: &Window| (w.end_s - w.start_s) / header.sample_s;
    let thin = judged
        .iter()
        .filter(|w| w.samples == 0 || (w.samples as f64) < SAMPLES_KEPT * per_window(w).floor())
        .count();
    let unprobed = sum(judged, |w| w.probes_missing);
    let whole = numbered && joined && begun && onward && thin == 0 && unprobed == 0;
    found.push(Bound {
        part: RUN,
        name: "the records are whole",
        holds: match (whole, all_read, covered >= COVERED * span_e, end) {
            (false, _, _, _) | (_, Some(false), _, _) => Some(false),
            (true, None, _, _) | (true, Some(true), false, None) => None,
            (true, Some(true), true, _) => Some(true),
            (true, Some(true), false, Some(_)) => Some(false),
        },
        detail: format!(
            "{:.1} h of {:.1} h judged ({} windows); numbered in order {numbered}, from 0 \
             {begun}, each from the end of the one before {joined} and onward {onward}; {} of {} \
             written read{}; {thin} judged windows with fewer samples than {:.0}% of their \
             schedule; {unprobed} samples without every probe",
            covered / 3600.0,
            span_e / 3600.0,
            judged.len(),
            windows.len(),
            written.map_or_else(|| "?".to_string(), |written| written.to_string()),
            if cut { ", the last line cut" } else { "" },
            100.0 * SAMPLES_KEPT
        ),
    });

    let ended = end.is_some();
    let scheduled = |every: f64| covered / every;
    let made = sum(judged, |w| w.checkpoint_ms.count);
    let verified = sum(judged, |w| w.checkpoints_verified);
    let short = sum(judged, |w| w.short_closed);
    let long = sum(judged, |w| w.long_closed);
    let reads = (
        sum(judged, |w| w.short_reads),
        sum(judged, |w| w.long_reads),
    );
    let (short_every, _) = header.short_snapshot_s;
    let (long_every, _) = header.long_snapshot_s;
    let long_wanted = (scheduled(long_every).floor() - 1.0).max(1.0);
    let kept = header.checkpoints_kept as u64;
    let ran = made as f64 >= SCHEDULE_KEPT * scheduled(header.checkpoint_every_s).floor()
        && made >= 1
        && verified >= 1
        && verified + kept >= made
        && short as f64 >= SCHEDULE_KEPT * scheduled(short_every).floor()
        && short >= 1
        && long as f64 >= long_wanted
        && reads.0 > 0
        && reads.1 > 0;
    found.push(Bound {
        part: RUN,
        name: "the maintenance ran",
        holds: match (ran, ended) {
            (true, _) => Some(true),
            (false, false) => None,
            (false, true) => Some(false),
        },
        detail: format!(
            "over the judged span: {made} checkpoints made of {:.0} scheduled, {verified} \
             verified; {short} short snapshots of {:.0}, {long} long of at least {long_wanted:.0}; \
             {} and {} reads through them",
            scheduled(header.checkpoint_every_s).floor(),
            scheduled(short_every).floor(),
            reads.0,
            reads.1
        ),
    });
    found
}

/// Every bound of the check over `windows`, with how the run ended where
/// it has (`end.json`), and whether the last line of the windows was cut.
pub fn bounds(header: &Header, windows: &[Window], end: Option<&End>, cut: bool) -> Vec<Bound> {
    let spans = Spans::new(windows, header.duration_s, header.window_s);
    let judged = &spans.judged;
    let mut found = run_bounds(header, windows, &spans, end, cut);

    let hold = header.long_snapshot_s.1;
    let recovering = |w: &Window| {
        w.long_closed_at_s
            .is_some_and(|closed| w.start_s < closed + hold)
    };
    let binned = |value: fn(&Window) -> f64| Binned::of(&spans, header, end.is_some(), value);
    found.push(match judged.is_empty() {
        true => pending(DEAD, "dead share of the segments", NO_WINDOW),
        false => {
            let steady: Vec<&Window> = judged.iter().copied().filter(|w| !recovering(w)).collect();
            let steady_most = most(&steady, |w| w.dead_percent.mean).max(0.0);
            let all_most = most(judged, |w| w.dead_percent.mean);
            decided(
                DEAD,
                "dead share of the segments",
                steady_most <= DEAD_SHARE_MEAN && all_most <= DEAD_SHARE_RECOVERING,
                format!(
                    "the most of the windows' means {steady_most:.2}% outside the recovery after \
                     the long snapshot (at most {DEAD_SHARE_MEAN}%, {} windows), {all_most:.2}% \
                     in all (at most {DEAD_SHARE_RECOVERING}%); the most of any sample {:.2}%",
                    steady.len(),
                    most(judged, |w| w.dead_percent.max)
                ),
            )
        }
    });
    let mib = 1024.0 * 1024.0;
    for (name, of) in [
        (
            "the database's files do not grow",
            (|w: &Window| w.db_bytes.median / IN_MIB) as fn(&Window) -> f64,
        ),
        ("the value log does not grow", |w: &Window| {
            w.value_bytes.median / IN_MIB
        }),
        (
            "the bytes allocated with the checkpoints do not grow",
            |w: &Window| w.disk_bytes.median / IN_MIB,
        ),
    ] {
        let series = binned(of);
        found.push(growth(DEAD, name, &series, " MiB", |middle| {
            SIZE_GROWTH * middle
        }));
    }
    found.push(match judged.is_empty() {
        true => pending(DEAD, "log held within max_log_held", NO_WINDOW),
        false => {
            let held = most(judged, |w| w.log_held.max);
            let bound = header.max_log_held as f64 + LOG_HELD_SLACK;
            decided(
                DEAD,
                "log held within max_log_held",
                held <= bound,
                format!(
                    "the most {:.1} MiB, at most {:.1} MiB (max_log_held and one group's slack)",
                    held / mib,
                    bound / mib
                ),
            )
        }
    });

    found.push(drift(
        "p99 of the blocks' times",
        &binned(|w| w.block_ms.p99),
        " ms",
        false,
    ));
    found.push(drift(
        "p99 of the commits' times",
        &binned(|w| w.commit_ms.p99),
        " ms",
        false,
    ));
    let rate = header.blocks_per_second;
    found.push(match (rate > 0.0, judged.is_empty()) {
        (_, true) => pending(DRIFT, "the load was held", NO_WINDOW),
        (true, false) => {
            let kept = (judged.iter())
                .map(|w| w.blocks as f64 / (rate * (w.end_s - w.start_s)))
                .fold(f64::INFINITY, f64::min);
            decided(
                DRIFT,
                "the load was held",
                kept >= PACE_KEPT,
                format!(
                    "the fewest blocks of a window {:.1}% of its schedule (at least {:.0}%)",
                    100.0 * kept,
                    100.0 * PACE_KEPT
                ),
            )
        }
        (false, false) => drift(
            "the load was held",
            &binned(|w| w.blocks as f64 / (w.end_s - w.start_s)),
            " blocks/s",
            true,
        ),
    });

    found.push(growth(
        LEAK,
        "resident memory",
        &binned(|w| w.rss_bytes.median / IN_MIB),
        " MiB",
        |middle| (RSS_ALLOWANCE / mib).max(RSS_GROWTH * middle),
    ));
    found.push(match judged.is_empty() {
        true => pending(LEAK, "descriptors", NO_WINDOW),
        false => {
            let least = judged
                .iter()
                .map(|w| w.fd_headroom.min)
                .fold(f64::INFINITY, f64::min);
            let series = binned(|w| w.fds.median);
            let mut trend = growth(LEAK, "descriptors", &series, "", |middle| {
                FD_RISE.max(SIZE_GROWTH * middle)
            });
            let within = least >= 0.0;
            trend.holds = match (within, trend.holds) {
                (false, _) => Some(false),
                (true, holds) => holds,
            };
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
            let probed: Vec<&Window> = (spans.warm_up.iter().copied())
                .filter(|w| w.probes_missing == 0 && w.samples > 0)
                .collect();
            let before = most(&probed, |w| w.threads.max);
            let after = most(judged, |w| w.threads.max);
            if probed.is_empty() {
                pending(LEAK, "threads", "no warm-up window with every probe read")
            } else {
                decided(
                    LEAK,
                    "threads",
                    after <= before,
                    format!("the most {after:.0}, the warm-up's most {before:.0}"),
                )
            }
        }
    });
    found
}

/// What a soak's directory holds: its header, its windows, how it ended,
/// whether the last line of the windows was cut (a run killed while it
/// wrote it), and how long ago the last sample was written.
pub struct Records {
    /// `soak.json`.
    pub header: Header,
    /// `windows.jsonl`, but for a last line that was cut.
    pub windows: Vec<Window>,
    /// `end.json`, once the run has ended.
    pub end: Option<super::record::End>,
    /// Whether the last line of `windows.jsonl` was cut.
    pub cut: bool,
    /// Seconds since `sample.json` was written, where it was.
    pub sample_age_s: Option<f64>,
}

/// Reads a soak's directory. A line of `windows.jsonl` that does not
/// decode is refused, unless it is the last and does not end its line.
pub fn read(dir: &std::path::Path) -> Result<Records, BenchError> {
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
    // The end first: a run writes it after its last window, so the windows
    // read after it are all the run wrote.
    let end_path = layout.end();
    let end = match end_path.exists() {
        false => None,
        true => Some(serde_json::from_str(&text(&end_path)?).map_err(|e| decode(&end_path, e))?),
    };
    let windows_path = layout.windows();
    let (mut windows, mut cut) = (Vec::new(), false);
    if windows_path.exists() {
        let all = text(&windows_path)?;
        let lines: Vec<&str> = all.split_inclusive('\n').collect();
        for (at, line) in lines.iter().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str(line) {
                Ok(window) => windows.push(window),
                Err(error) if error.is_eof() && at + 1 == lines.len() && !line.ends_with('\n') => {
                    cut = true
                }
                Err(error) => return Err(decode(&windows_path, error)),
            }
        }
    }

    let sample_age_s = std::fs::metadata(layout.latest())
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|written| written.elapsed().ok())
        .map(|age| age.as_secs_f64());
    Ok(Records {
        header,
        windows,
        end,
        cut,
        sample_age_s,
    })
}

/// The check's report over a soak's records: the run, its last window,
/// and every bound with the verdict.
pub fn report(records: &Records) -> (String, Verdict) {
    let Records {
        header,
        windows,
        end,
        cut,
        sample_age_s,
    } = records;
    let bounds = bounds(header, windows, end.as_ref(), *cut);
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
        "started {} (unix), load {}, duration {:.1} h, settings {:?}{}",
        header.started_at_unix,
        header
            .load_s
            .map_or_else(|| "under way".to_string(), |s| format!("{s:.0} s")),
        header.duration_s / 3600.0,
        header.engine,
        header
            .continued_after
            .map_or_else(String::new, |blocks| format!(
                "; no load: the churn of an earlier soak continued after {blocks} blocks"
            ))
    );
    match end {
        Some(end) => {
            let _ = writeln!(
                out,
                "ended {}: {} (unix {})",
                end.result, end.reason, end.at_unix
            );
            if let Some(blocks) = end.churn_blocks {
                // A soak with no create in a block is not continued: what
                // is live does not move, and no count is told from
                // another.
                let given = match header.creates {
                    0 => String::new(),
                    _ => format!(
                        ": a soak that continues it is given --continue-after-blocks {blocks}"
                    ),
                };
                let _ = writeln!(
                    out,
                    "the database holds {blocks} blocks of the churn{given}"
                );
            }
        }
        None => {
            let _ = writeln!(
                out,
                "under way; the last sample was written {}",
                sample_age_s.map_or_else(|| "never".to_string(), |age| format!("{age:.0} s ago"))
            );
        }
    }
    if *cut {
        let _ = writeln!(out, "the last line of windows.jsonl is cut and is not read");
    }
    if let Some(w) = windows.last() {
        let _ = writeln!(
            out,
            "last window {} at {:.2} h: {} blocks ({:.1}/s, {:.1} s behind), block p50/p99/max \
             {:.2}/{:.2}/{:.2} ms, commit p99 {:.2} ms, checkpoints {} (max {:.1} ms), dead {:.1}% \
             (values {:.1}%), db {:.0} MiB, values {:.0} MiB, disk {:.0} MiB, rss {:.0} MiB, fds \
             {:.0}, threads {:.0}, log held {:.1} MiB, long snapshot {}",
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
            mib(w.value_bytes.mean),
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
        soak::record::{End, Gauge, Percentiles},
    };

    const DAY: f64 = 86_400.0;
    const WINDOW: f64 = 3_600.0;
    const MIB: f64 = 1024.0 * 1024.0;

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
            continued_after: None,
        }
    }

    fn flat(value: f64) -> Gauge {
        Gauge {
            mean: value,
            median: value,
            min: value,
            max: value,
            last: value,
        }
    }

    /// Seven days of hourly windows of a run that holds every bound: flat
    /// values with a wobble that repeats every four windows, six
    /// checkpoints and 360 short snapshots an hour, the long snapshot
    /// opened at 3 h and every 6 h after and held for an hour.
    fn steady() -> Vec<Window> {
        (0..168u64)
            .map(|index| {
                let wobble = [0.0, 0.1, -0.1, 0.05][index as usize % 4];
                let p99 = 2.0 * (1.0 + wobble);
                let start_s = index as f64 * WINDOW;
                let closes = index % 6 == 3;
                let closed_at =
                    (index >= 3).then(|| ((index - 3) / 6 * 6 + 3) as f64 * WINDOW + 60.0);
                Window {
                    index,
                    start_s,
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
                    checkpoint_ms: Percentiles {
                        count: 6,
                        ..Percentiles::default()
                    },
                    checkpoints_verified: 6,
                    short_closed: 360,
                    short_reads: 900,
                    long_closed: u64::from(closes),
                    long_reads: 9_000,
                    long_closed_at_s: closed_at,
                    samples: 360,
                    dead_percent: Gauge {
                        max: 19.0,
                        ..flat(15.0 + wobble)
                    },
                    db_bytes: flat(1e9 * (1.0 + wobble / 10.0)),
                    value_bytes: flat(4e8),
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

    fn ended(result: &str, cause: Option<&str>, reason: &str) -> End {
        End {
            result: result.to_string(),
            cause: cause.map(str::to_string),
            verified: result == "done",
            reason: reason.to_string(),
            at_unix: 9,
            windows: (result == "done").then_some(168),
            // The blocks of the windows of `steady`.
            churn_blocks: (result == "done").then_some(168 * 25 * 3_600),
        }
    }

    fn done() -> Option<End> {
        Some(ended(
            "done",
            Some("duration"),
            "the duration of 604800s is reached; verified sound",
        ))
    }

    fn bounds_of(header: Header, windows: Vec<Window>) -> Vec<Bound> {
        bounds(&header, &windows, done().as_ref(), false)
    }

    fn broken(bounds: &[Bound]) -> Vec<&'static str> {
        (bounds.iter())
            .filter(|bound| bound.holds == Some(false))
            .map(|bound| bound.name)
            .collect()
    }

    /// The windows after the first day of judging, changed by `change`
    /// with the days since the judged span began.
    fn judged(windows: &mut [Window], change: &dyn Fn(f64, &mut Window)) {
        for window in windows.iter_mut().filter(|w| w.start_s >= DAY) {
            let days = (window.start_s - DAY) / DAY;
            change(days, window);
        }
    }

    #[test]
    fn a_steady_run_holds_every_bound() {
        let bounds = bounds(&header(25.0), &steady(), done().as_ref(), false);
        assert_eq!(bounds.len(), 14);
        assert!(
            bounds.iter().all(|bound| bound.holds == Some(true)),
            "{bounds:#?}"
        );
        assert_eq!(Verdict::of(&bounds), Verdict::Pass);
        let unpaced = bounds_of(header(0.0), steady());
        assert_eq!(Verdict::of(&unpaced), Verdict::Pass, "{unpaced:#?}");
    }

    /// Each bound is broken by a run that breaks it, and by nothing else.
    #[test]
    fn each_bound_is_broken_by_what_it_bounds() {
        type Change = Box<dyn Fn(f64, &mut Window)>;
        let last_hour = |w: &Window| w.start_s >= 7.0 * DAY - WINDOW;
        let cases: Vec<(&str, Change)> = vec![
            (
                "dead share of the segments",
                Box::new(|_, w| w.dead_percent.mean = 21.0),
            ),
            (
                "dead share of the segments",
                Box::new(|_, w| w.dead_percent.mean = 31.0),
            ),
            (
                "the database's files do not grow",
                Box::new(|days, w| w.db_bytes.median *= 1.0 + 0.04 * days),
            ),
            (
                "the database's files do not grow",
                Box::new(move |_, w| {
                    if last_hour(w) {
                        w.db_bytes.median += 200e6
                    }
                }),
            ),
            (
                "the value log does not grow",
                Box::new(|days, w| w.value_bytes.median *= 1.0 + 0.04 * days),
            ),
            (
                "the bytes allocated with the checkpoints do not grow",
                Box::new(|days, w| w.disk_bytes.median *= 1.0 + 0.04 * days),
            ),
            (
                "log held within max_log_held",
                Box::new(|_, w| w.log_held.max = 256.0 * MIB + 20.0 * MIB),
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
                Box::new(|days, w| w.rss_bytes.median += 40e6 * days),
            ),
            (
                "resident memory",
                Box::new(move |_, w| {
                    if last_hour(w) {
                        w.rss_bytes.median += 1024.0 * MIB
                    }
                }),
            ),
            ("descriptors", Box::new(|_, w| w.fd_headroom.min = -1.0)),
            (
                "descriptors",
                Box::new(|days, w| w.fds.median += 10.0 * days),
            ),
            (
                "descriptors",
                Box::new(move |_, w| {
                    if last_hour(w) {
                        w.fds.median += 30.0
                    }
                }),
            ),
            ("threads", Box::new(|_, w| w.threads.max = 7.0)),
            (
                "the records are whole",
                Box::new(|_, w| w.probes_missing = 1),
            ),
            ("the records are whole", Box::new(|_, w| w.samples = 100)),
            (
                "the maintenance ran",
                Box::new(|_, w| w.checkpoint_ms.count = 0),
            ),
            (
                "the maintenance ran",
                Box::new(|_, w| w.checkpoints_verified = 0),
            ),
            ("the maintenance ran", Box::new(|_, w| w.short_closed = 0)),
            ("the maintenance ran", Box::new(|_, w| w.long_closed = 0)),
            ("the maintenance ran", Box::new(|_, w| w.long_reads = 0)),
        ];
        for (name, change) in cases {
            let mut windows = steady();
            judged(&mut windows, &*change);
            let bounds = bounds_of(header(25.0), windows);
            assert_eq!(broken(&bounds), [name], "{bounds:#?}");
            assert_eq!(Verdict::of(&bounds), Verdict::Fail);
        }

        // A step on the last day alone: the medians of the first and the
        // last day tell it.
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

        // Windows out of order, or one missing, break the records.
        let mut windows = steady();
        windows.swap(50, 51);
        assert!(broken(&bounds_of(header(25.0), windows)).contains(&"the records are whole"));
        let mut windows = steady();
        windows.remove(80);
        assert!(broken(&bounds_of(header(25.0), windows)).contains(&"the records are whole"));
    }

    /// A backlog in the middle of the run is growth, at once; a sample at
    /// the steep drop after a close does not move a size; and what can
    /// still come back waits for the end.
    #[test]
    fn growth_in_the_middle_is_broken_and_what_can_come_back_waits() {
        let middle = |w: &Window| (3.0 * DAY..5.0 * DAY).contains(&w.start_s);
        let mut windows = steady();
        for window in windows.iter_mut().filter(|w| middle(w)) {
            window.value_bytes.median += 2e9;
            window.db_bytes.median += 2e9;
        }
        let broken_now = broken(&bounds(&header(25.0), &windows, done().as_ref(), false));
        assert_eq!(
            broken_now,
            [
                "the database's files do not grow",
                "the value log does not grow"
            ]
        );
        // Under way, before the last day, it is broken already.
        let live = bounds(&header(25.0), &windows[..130], None, false);
        assert!(broken(&live).contains(&"the database's files do not grow"));

        let mut windows = steady();
        let late = windows.iter_mut().find(|w| w.index == 160).unwrap();
        late.db_bytes.mean = 2e9;
        late.db_bytes.max = 12e9;
        late.db_bytes.min = 0.5e9;
        assert_eq!(
            Verdict::of(&bounds_of(header(25.0), windows)),
            Verdict::Pass
        );

        // A last day seen in part, with its slow window first, is pending
        // while the run is under way.
        let mut windows = steady();
        for window in windows
            .iter_mut()
            .filter(|w| w.start_s >= 6.0 * DAY && w.index % 6 == 1)
        {
            if window.start_s < 6.0 * DAY + 6.0 * WINDOW {
                window.block_ms.p99 = 9.0;
            }
        }
        let live = bounds(&header(25.0), &windows[..150], None, false);
        let blocks = live
            .iter()
            .find(|b| b.name == "p99 of the blocks' times")
            .unwrap();
        assert_eq!(blocks.holds, None, "{blocks:?}");
        assert!(blocks.detail.ends_with("decided at the end"), "{blocks:?}");
    }

    /// What a healthy engine does is not taken for a broken bound: one
    /// group past `max_log_held`, one slow window among flat ones, and the
    /// dead space the long snapshot frees when it closes, while the cleaner
    /// catches up.
    #[test]
    fn what_a_healthy_engine_does_holds() {
        let mut windows = steady();
        judged(&mut windows, &|_, w| {
            w.log_held.max = 256.0 * MIB + 0.5 * MIB
        });
        assert_eq!(
            Verdict::of(&bounds_of(header(25.0), windows)),
            Verdict::Pass
        );

        let mut windows = steady();
        for window in &mut windows {
            window.block_ms.p99 = 2.0;
        }
        windows[160].block_ms.p99 = 3.0;
        assert_eq!(
            Verdict::of(&bounds_of(header(25.0), windows)),
            Verdict::Pass
        );

        // A pile of 30 GB and slower blocks while the long snapshot is
        // held, an hour in six: a train of pulses whose line leans.
        let mut windows = steady();
        for window in &mut windows {
            if window.index % 6 == 2 {
                window.long_held = true;
                window.db_bytes.median = 30e9;
                window.disk_bytes.median = 31e9;
                window.rss_bytes.median = 700e6;
                window.fds.median = 600.0;
                window.block_ms.p99 = 4.0;
            }
        }
        let healthy = bounds_of(header(25.0), windows.clone());
        assert_eq!(Verdict::of(&healthy), Verdict::Pass, "{healthy:#?}");
        // The same line over every window would lean past the bound.
        let all: Vec<(f64, f64)> = (windows.iter().filter(|w| w.start_s >= DAY))
            .map(|w| ((w.start_s + w.end_s) / 2.0, w.db_bytes.median))
            .collect();
        assert!(rise(&all).abs() > SIZE_GROWTH * 1e9, "{}", rise(&all));
        // One close that falls past a window's end in one cycle gives
        // that window a little of the hold: alike in its bin.
        let mut shifted = windows.clone();
        let edge = shifted
            .iter_mut()
            .find(|w| w.index % 6 == 3 && w.start_s >= 6.0 * DAY);
        edge.unwrap().block_ms.p99 *= 1.15;
        assert_eq!(
            Verdict::of(&bounds_of(header(25.0), shifted)),
            Verdict::Pass
        );
        // Drift in the recovery after the close alone is drift.
        let mut recovery = windows.clone();
        for window in recovery
            .iter_mut()
            .filter(|w| w.index % 6 == 4 && w.start_s >= 6.0 * DAY)
        {
            window.commit_ms.p99 *= 5.0;
        }
        assert_eq!(
            broken(&bounds_of(header(25.0), recovery)),
            ["p99 of the commits' times"]
        );
        // A backlog after the close, under the peak of the hold, is growth.
        let mut backlog = windows.clone();
        for window in backlog
            .iter_mut()
            .filter(|w| w.index % 6 == 4 && w.start_s >= 6.0 * DAY)
        {
            window.db_bytes.median = 10e9;
        }
        assert_eq!(
            broken(&bounds_of(header(25.0), backlog)),
            ["the database's files do not grow"]
        );
        // A hold's peak above the first day's peaks is growth.
        let last_holds = |w: &&mut Window| w.long_held && w.start_s >= 6.0 * DAY;
        for window in windows.iter_mut().filter(last_holds) {
            window.db_bytes.median = 34e9;
        }
        assert_eq!(
            broken(&bounds_of(header(25.0), windows.clone())),
            ["the database's files do not grow"]
        );
        // So is a slower hold on the last day.
        for window in windows.iter_mut().filter(last_holds) {
            window.db_bytes.median = 30e9;
            window.block_ms.p99 = 6.0;
        }
        assert_eq!(
            broken(&bounds_of(header(25.0), windows)),
            ["p99 of the blocks' times"]
        );

        let mut windows = steady();
        judged(&mut windows, &|_, w| {
            if w.long_closed_at_s
                .is_some_and(|closed| w.start_s < closed + 3_600.0)
            {
                w.dead_percent.mean = 26.0;
            }
        });
        let changed = windows
            .iter()
            .filter(|w| w.dead_percent.mean == 26.0)
            .count();
        assert!(changed >= 20, "{changed} windows recover");
        // The seconds after a close, at 84% dead, are within the higher
        // bound of the window that holds it.
        let mut spiked = windows.clone();
        for window in spiked.iter_mut().filter(|w| w.index % 6 == 3) {
            window.dead_percent.mean = 22.0;
            window.dead_percent.max = 84.0;
        }
        assert_eq!(Verdict::of(&bounds_of(header(25.0), spiked)), Verdict::Pass);
        // Half a steady window at 80% dead is not.
        let mut half = steady();
        half[101].dead_percent.median = 16.0;
        half[101].dead_percent.mean = 48.0;
        assert_eq!(
            broken(&bounds_of(header(25.0), half)),
            ["dead share of the segments"]
        );
        assert_eq!(
            Verdict::of(&bounds_of(header(25.0), windows)),
            Verdict::Pass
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
            window.probes_missing = u64::from(window.index < 12);
            window.checkpoint_ms.count = 0;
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
        let under_way = bounds(&header(25.0), &windows[..30], None, false);
        assert_eq!(
            Verdict::of(&under_way),
            Verdict::Incomplete,
            "{under_way:#?}"
        );
        let early = bounds(&header(25.0), &windows[..10], None, false);
        assert!(early.iter().filter(|bound| bound.holds.is_none()).count() > 6);
        let stopped = bounds(
            &header(25.0),
            &windows[..100],
            Some(&ended("done", Some("stop"), "STOP was found")),
            false,
        );
        assert_eq!(
            broken(&stopped),
            ["ended as done at its duration", "the records are whole"]
        );
        let failed = bounds(
            &header(25.0),
            &windows,
            Some(&ended("failed", None, "a read found nothing")),
            false,
        );
        assert_eq!(broken(&failed), ["ended as done at its duration"]);
        // A cut last line, or fewer windows read than the run wrote, break
        // the records; and a run whose store was not verified did not end
        // as done.
        let cut = bounds(&header(25.0), &windows, done().as_ref(), true);
        assert_eq!(broken(&cut), ["the records are whole"]);
        let mut short = done().unwrap();
        short.windows = Some(169);
        assert_eq!(
            broken(&bounds(&header(25.0), &windows, Some(&short), false)),
            ["the records are whole"]
        );
        short.windows = Some(168);
        assert_eq!(
            Verdict::of(&bounds(&header(25.0), &windows, Some(&short), false)),
            Verdict::Pass
        );
        short.windows = None;
        assert_eq!(
            broken(&bounds(&header(25.0), &windows, Some(&short), false)),
            ["the records are whole"]
        );
        let mut unverified = done().unwrap();
        unverified.verified = false;
        assert_eq!(
            broken(&bounds(&header(25.0), &windows, Some(&unverified), false)),
            ["ended as done at its duration"]
        );
        // A stop file whose path reads like the duration is still a stop.
        let stop = ended(
            "done",
            Some("stop"),
            "the duration trial/STOP was found at 600000 s; verified sound",
        );
        assert_eq!(
            broken(&bounds(&header(25.0), &windows, Some(&stop), false)),
            ["ended as done at its duration"]
        );
        // Under way, a cut last line is an append met half done: pending.
        let live = bounds(&header(25.0), &windows[..100], None, true);
        let records = live
            .iter()
            .find(|b| b.name == "the records are whole")
            .unwrap();
        assert_eq!(records.holds, None, "{records:?}");
        // A short last window is not judged.
        let mut windows = steady();
        windows.push(Window {
            index: 168,
            start_s: 7.0 * DAY,
            end_s: 7.0 * DAY + 60.0,
            dead_percent: flat(90.0),
            ..Window::default()
        });
        let mut all = done().unwrap();
        all.windows = Some(169);
        assert_eq!(
            Verdict::of(&bounds(&header(25.0), &windows, Some(&all), false)),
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

    fn records(windows: &[Window], end: Option<End>) -> Records {
        Records {
            header: header(25.0),
            windows: windows.to_vec(),
            end,
            cut: false,
            sample_age_s: Some(4.0),
        }
    }

    /// The report names the run, its last window and every bound.
    #[test]
    fn the_report_says_every_bound_and_the_verdict() {
        let windows = steady();
        let end = done().unwrap();
        let (said, verdict) = report(&records(&windows, Some(end)));
        assert_eq!(verdict, Verdict::Pass);
        assert!(said.contains("commit c"), "{said}");
        assert!(said.contains("ended done: the duration"), "{said}");
        let continues = "the database holds 15120000 blocks of the churn: a soak that continues \
                         it is given --continue-after-blocks 15120000\n";
        assert!(said.contains(continues), "{said}");
        // A soak with no create in a block is not continued, and its
        // report names no option for that.
        let mut alone = records(&windows, done());
        alone.header.creates = 0;
        let (without, _) = report(&alone);
        let holds = "the database holds 15120000 blocks of the churn\n";
        assert!(without.contains(holds), "{without}");
        assert!(said.contains("last window 167 at 168.00 h"), "{said}");
        assert_eq!(said.matches("\nholds ").count(), 14, "{said}");
        assert!(said.ends_with("verdict: PASS\n"), "{said}");
        let (said, verdict) = report(&records(&windows[..20], None));
        assert_eq!(verdict, Verdict::Incomplete);
        assert!(
            said.contains("the last sample was written 4 s ago"),
            "{said}"
        );
        assert!(said.contains("pending"), "{said}");
        let mut cut = records(&[], None);
        cut.cut = true;
        cut.sample_age_s = None;
        let (said, _) = report(&cut);
        assert!(!said.contains("last window"), "{said}");
        assert!(said.contains("written never"), "{said}");
        assert!(said.contains("windows.jsonl is cut"), "{said}");
    }

    /// A last line that was cut is left out and said; a broken line before
    /// it is refused.
    #[test]
    fn a_cut_last_line_is_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let layout = super::super::record::Layout::new(dir.path());
        super::super::write_json(&layout.header(), &header(25.0)).unwrap();
        let line = serde_json::to_string(&steady()[0]).unwrap();
        std::fs::write(layout.windows(), format!("{line}\n{}", &line[..20])).unwrap();
        let found = read(dir.path()).unwrap();
        assert_eq!((found.windows.len(), found.cut, found.end), (1, true, None));
        assert_eq!(found.sample_age_s, None);
        std::fs::write(layout.windows(), format!("{}\n{line}\n", &line[..20])).unwrap();
        assert!(read(dir.path()).is_err());
    }
}
