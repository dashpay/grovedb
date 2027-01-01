//! The `lignin-soak` command.
//!
//! ```text
//! lignin-soak run --dir DIR [options]   the soak, in the empty directory DIR
//! lignin-soak status DIR                the run, its last window, every bound
//! lignin-soak check DIR                 the same; exit 0 pass, 1 fail, 2 incomplete
//! ```
//!
//! `run` options, with the seven-day soak's values as defaults
//! ([`SoakSettings::seven_days`]): `--hours H` (168), `--seed`,
//! `--documents`, `--owners`, `--creates`, `--updates`, `--reads`,
//! `--blocks-per-second R` (0: back to back), `--window-secs`,
//! `--sample-secs`, `--checkpoint-secs`, `--checkpoints-kept`,
//! `--short-every-secs`, `--short-hold-secs`, `--long-every-secs`,
//! `--long-hold-secs`, `--max-disk-gib`, `--set KEY=VALUE` (repeatable; a
//! setting of LigninDB as `bench/lignindb.rs` lists them, `pace`
//! excepted), `--label TEXT`, `--commit SHA`, `--continue-after-blocks N`
//! (DIR holds `db`, the database an earlier soak with the same workload
//! left after N blocks of its churn, and no record of a run; N is what
//! that soak's `end.json` states as `churn_blocks` where it ended as
//! done, and its report prints; see [`SoakSettings::continue_after`]).
//! `run` prints a line for every window and exits 0 when the run ends as
//! done, 1 when it fails.

use std::{
    io::Write as _,
    path::{Path, PathBuf},
    time::Duration,
};

use super::{check, run, SoakSettings};
use crate::bench::BenchError;

const USAGE: &str = "usage: lignin-soak run --dir DIR [options] | status DIR | check DIR";

/// Runs the command with `args` (the program name excluded): what it
/// prints last, and the exit code.
pub fn main_with(args: &[String]) -> Result<(String, i32), BenchError> {
    let usage = || BenchError::Check(USAGE.to_string());
    let (command, rest) = args.split_first().ok_or_else(usage)?;
    match (command.as_str(), rest) {
        ("run", _) => {
            let settings = parse_run(rest)?;
            let end = run(&settings, |window| {
                let line = format!(
                    "window {} at {:.2} h: {} blocks, block p99 {:.2} ms, commit p99 {:.2} ms, \
                     dead {:.1}%, db {:.0} MiB, rss {:.0} MiB, fds {:.0}",
                    window.index,
                    window.end_s / 3600.0,
                    window.blocks,
                    window.block_ms.p99,
                    window.commit_ms.p99,
                    window.dead_percent.mean,
                    window.db_bytes.mean / (1 << 20) as f64,
                    window.rss_bytes.mean / (1 << 20) as f64,
                    window.fds.mean,
                );
                let mut out = std::io::stdout().lock();
                let _ = writeln!(out, "{line}");
                let _ = out.flush();
            })?;
            let code = i32::from(end.result != "done");
            Ok((format!("soak {}: {}\n", end.result, end.reason), code))
        }
        ("status" | "check", [dir]) => {
            let (report, verdict) = check::report(&check::read(Path::new(dir))?);
            let code = match (command.as_str(), verdict) {
                ("status", _) | (_, check::Verdict::Pass) => 0,
                (_, check::Verdict::Fail) => 1,
                (_, check::Verdict::Incomplete) => 2,
            };
            Ok((report, code))
        }
        _ => Err(usage()),
    }
}

fn number<T: std::str::FromStr>(flag: &str, value: &str) -> Result<T, BenchError> {
    value
        .parse()
        .map_err(|_| BenchError::Check(format!("{flag} takes a number, not {value:?}")))
}

fn seconds(flag: &str, value: &str) -> Result<Duration, BenchError> {
    let seconds: f64 = number(flag, value)?;
    Duration::try_from_secs_f64(seconds)
        .map_err(|_| BenchError::Check(format!("{flag} takes seconds, not {value:?}")))
}

/// The settings of `run`.
pub fn parse_run(args: &[String]) -> Result<SoakSettings, BenchError> {
    let mut settings = SoakSettings::seven_days(PathBuf::new());
    let mut dir = None;
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        let value = args
            .next()
            .ok_or_else(|| BenchError::Check(format!("{flag} needs a value")))?;
        match flag.as_str() {
            "--dir" => dir = Some(PathBuf::from(value)),
            "--hours" => {
                let hours: f64 = number(flag, value)?;
                settings.duration = Duration::try_from_secs_f64(hours * 3600.0)
                    .map_err(|_| BenchError::Check(format!("{flag} takes hours, not {value:?}")))?
            }
            "--seed" => settings.seed = number(flag, value)?,
            "--documents" => settings.documents = number(flag, value)?,
            "--owners" => settings.owners = number(flag, value)?,
            "--creates" => settings.creates = number(flag, value)?,
            "--updates" => settings.updates = number(flag, value)?,
            "--reads" => settings.reads = number(flag, value)?,
            "--blocks-per-second" => settings.blocks_per_second = number(flag, value)?,
            "--window-secs" => settings.window = seconds(flag, value)?,
            "--sample-secs" => settings.sample = seconds(flag, value)?,
            "--checkpoint-secs" => settings.checkpoint_every = seconds(flag, value)?,
            "--checkpoints-kept" => settings.checkpoints_kept = number(flag, value)?,
            "--short-every-secs" => settings.short_every = seconds(flag, value)?,
            "--short-hold-secs" => settings.short_hold = seconds(flag, value)?,
            "--long-every-secs" => settings.long_every = seconds(flag, value)?,
            "--long-hold-secs" => settings.long_hold = seconds(flag, value)?,
            "--max-disk-gib" => {
                settings.max_disk_bytes = number::<u64>(flag, value)?.saturating_mul(1 << 30)
            }
            "--set" => settings.engine.set(value)?,
            "--label" => settings.label = Some(value.clone()),
            "--commit" => settings.commit = Some(value.clone()),
            "--continue-after-blocks" => settings.continue_after = Some(number(flag, value)?),
            _ => return Err(BenchError::Check(format!("unknown option {flag}"))),
        }
    }
    settings.dir = dir.ok_or_else(|| BenchError::Check("run needs --dir DIR".to_string()))?;
    settings.check()?;
    Ok(settings)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn run_options_reach_their_settings() {
        let settings = parse_run(&args(
            "--dir /tmp/soak --hours 1.5 --seed 9 --documents 500 --owners 7 --creates 2 \
             --updates 3 --reads 1 --blocks-per-second 12.5 --window-secs 60 --sample-secs 5 \
             --checkpoint-secs 120 --checkpoints-kept 4 --short-every-secs 8 --short-hold-secs 1 \
             --long-every-secs 1200 --long-hold-secs 600 --max-disk-gib 50 --set cache_mb=64 \
             --label droplet --commit abc --continue-after-blocks 77",
        ))
        .unwrap();
        let secs = Duration::from_secs;
        assert_eq!(settings.dir, PathBuf::from("/tmp/soak"));
        assert_eq!(settings.duration, secs(5400));
        assert_eq!(
            (settings.seed, settings.documents, settings.owners),
            (9, 500, 7)
        );
        assert_eq!(
            (settings.creates, settings.updates, settings.reads),
            (2, 3, 1)
        );
        assert_eq!(settings.blocks_per_second, 12.5);
        assert_eq!((settings.window, settings.sample), (secs(60), secs(5)));
        assert_eq!(
            (settings.checkpoint_every, settings.checkpoints_kept),
            (secs(120), 4)
        );
        assert_eq!(
            (settings.short_every, settings.short_hold),
            (secs(8), secs(1))
        );
        assert_eq!(
            (settings.long_every, settings.long_hold),
            (secs(1200), secs(600))
        );
        assert_eq!(settings.max_disk_bytes, 50 << 30);
        assert_eq!(settings.engine.list(), ["cache_mb=64"]);
        assert_eq!(settings.label.as_deref(), Some("droplet"));
        assert_eq!(settings.commit.as_deref(), Some("abc"));
        assert_eq!(settings.continue_after, Some(77));
        let defaults = parse_run(&args("--dir d")).unwrap();
        assert_eq!(defaults, SoakSettings::seven_days(PathBuf::from("d")));
    }

    #[test]
    fn a_command_or_an_option_that_is_wrong_is_refused() {
        let refused = |line: &str| main_with(&args(line)).unwrap_err().to_string();
        assert_eq!(refused(""), USAGE);
        assert_eq!(refused("soak"), USAGE);
        assert_eq!(refused("status"), USAGE);
        assert_eq!(refused("check a b"), USAGE);
        assert_eq!(refused("run --hours 1"), "run needs --dir DIR");
        assert_eq!(refused("run --dir"), "--dir needs a value");
        assert_eq!(refused("run --dir d --what 1"), "unknown option --what");
        assert_eq!(
            refused("run --dir d --seed x"),
            "--seed takes a number, not \"x\""
        );
        assert_eq!(
            refused("run --dir d --hours -1"),
            "--hours takes hours, not \"-1\""
        );
        assert_eq!(
            refused("run --dir d --window-secs -1"),
            "--window-secs takes seconds, not \"-1\""
        );
        assert!(refused("run --dir d --set pace=block").contains("pace is the benchmark's"));
        assert!(refused("run --dir d --set pace").starts_with("--set takes KEY=VALUE"));
        let missing = refused("status /no/such/soak");
        assert!(
            missing.starts_with("reading /no/such/soak/soak.json"),
            "{missing}"
        );
    }

    /// `status` prints the report and exits 0 whatever the verdict;
    /// `check` exits by the verdict. A short run that ended at a stop file
    /// fails the check. The runs here end at their first sample, one by
    /// the stop file and one past its disk bound: their twelve minutes
    /// are a guard, and a run that the soak ends at them fails the test.
    #[test]
    fn status_and_check_read_the_records() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_str().unwrap();
        std::fs::write(dir.path().join("STOP"), b"").unwrap();
        let (said, code) = main_with(&args(&format!(
            "run --dir {path} --documents 40 --owners 4 --hours 0.2 --window-secs 1 \
             --sample-secs 0.5 --blocks-per-second 0"
        )))
        .unwrap();
        assert_eq!(code, 0, "{said}");
        assert!(said.starts_with("soak done: "), "{said}");
        let (status, code) = main_with(&args(&format!("status {path}"))).unwrap();
        assert_eq!(code, 0);
        assert!(
            status.contains("ended done") && status.contains("verdict: FAIL"),
            "{status}"
        );
        assert!(status.contains("STOP was found"), "{status}");
        let (check, code) = main_with(&args(&format!("check {path}"))).unwrap();
        assert_eq!((check, code), (status, 1));
        std::fs::remove_file(dir.path().join("end.json")).unwrap();
        let (check, code) = main_with(&args(&format!("check {path}"))).unwrap();
        assert_eq!(code, 2, "a run under way is incomplete: {check}");

        let failing = tempfile::tempdir().unwrap();
        let path = failing.path().to_str().unwrap();
        let (said, code) = main_with(&args(&format!(
            "run --dir {path} --documents 40 --owners 4 --hours 0.2 --window-secs 1 \
             --sample-secs 0.5 --max-disk-gib 0"
        )))
        .unwrap();
        assert_eq!(code, 1, "{said}");
        assert!(said.starts_with("soak failed: "), "{said}");
    }
}
