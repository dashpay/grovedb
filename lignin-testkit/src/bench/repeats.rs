//! The rows of whole runs of both engines, made several times
//! (`lignin-bench repeats REPORT...`): the load, its bytes and those of long
//! write phases, the size, the checkpoint, the reopen and the cold reads, which a sitting of short turns
//! cannot take in turns.
//!
//! Each run measures both engines and gives one ratio of a row. The row is
//! the mean of the ratios with Student's 95% interval of the mean, and is
//! held to the bar as a paired row is ([`Verdict::of`]). Its controls are
//! each engine against itself from run to run: the noise floor is the most
//! that two runs of one engine are apart, as a share of the smaller.

use super::{
    machine::ColdMethod,
    pair::{Bar, Verdict, LATE_ALLOWED},
    report::{self, Report, Row},
    run::LATE_SHARE,
    BenchError,
};

/// What of a row is compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// Its value: bytes, a size, or a time.
    Value,
    /// The instructions of one sample.
    Instructions,
    /// The cycles of one sample.
    Cycles,
    /// The bytes a cold read read from storage.
    ColdBytes,
}

impl Part {
    /// The bar of a row of this part: the reads' for the bytes of a cold
    /// read.
    fn bar(self) -> Bar {
        match self {
            Part::ColdBytes => Bar::READ,
            _ => Bar::OTHER,
        }
    }

    fn of(self, row: &Row) -> Option<f64> {
        match self {
            Part::Value => Some(row.value),
            Part::Instructions => row.instructions_per_sample,
            Part::Cycles => row.cycles_per_sample,
            Part::ColdBytes => row.storage_read_bytes_per_sample,
        }
    }
}

/// A row of the card: its name there, the id and the phase of the report's
/// row, the part, and whether it is a time.
pub type CardRow = (&'static str, &'static str, &'static str, Part, bool);

/// The rows, a time last of its kind. The times are the full card's.
pub const ROWS: &[CardRow] = &[
    (
        "load: bytes logged",
        "bytes_logged_per_transition",
        "load",
        Part::Value,
        false,
    ),
    (
        "load: physical bytes",
        "physical_bytes_per_transition",
        "load",
        Part::Value,
        false,
    ),
    (
        "load: instructions",
        "wall_per_transition",
        "load",
        Part::Instructions,
        false,
    ),
    (
        "load: cycles",
        "wall_per_transition",
        "load",
        Part::Cycles,
        false,
    ),
    (
        "load: commit cycles",
        "block_commit",
        "load",
        Part::Cycles,
        false,
    ),
    (
        "load: whole block cycles",
        "bulk_load",
        "load",
        Part::Cycles,
        false,
    ),
    ("load: wall", "bulk_load", "load", Part::Value, true),
    (
        "create: bytes logged",
        "bytes_logged_per_transition",
        "create",
        Part::Value,
        false,
    ),
    (
        "create: physical bytes",
        "physical_bytes_per_transition",
        "create",
        Part::Value,
        false,
    ),
    (
        "create: size at its end",
        "size_on_disk_at_end",
        "create",
        Part::Value,
        false,
    ),
    (
        "update: bytes logged",
        "bytes_logged_per_transition",
        "update",
        Part::Value,
        false,
    ),
    (
        "update: physical bytes",
        "physical_bytes_per_transition",
        "update",
        Part::Value,
        false,
    ),
    (
        "update: size at its end",
        "size_on_disk_at_end",
        "update",
        Part::Value,
        false,
    ),
    (
        "delete: bytes logged",
        "bytes_logged_per_transition",
        "delete",
        Part::Value,
        false,
    ),
    (
        "delete: physical bytes",
        "physical_bytes_per_transition",
        "delete",
        Part::Value,
        false,
    ),
    (
        "delete: size at its end",
        "size_on_disk_at_end",
        "delete",
        Part::Value,
        false,
    ),
    (
        "size, right after the load",
        "size_on_disk",
        "at-size",
        Part::Value,
        false,
    ),
    (
        "size, flushed",
        "size_on_disk",
        "flushed",
        Part::Value,
        false,
    ),
    (
        "checkpoint: instructions",
        "checkpoint",
        "flushed",
        Part::Instructions,
        false,
    ),
    (
        "checkpoint: wall",
        "checkpoint",
        "flushed",
        Part::Value,
        true,
    ),
    (
        "reopen: instructions",
        "reopen",
        "flushed",
        Part::Instructions,
        false,
    ),
    ("reopen: wall", "reopen", "flushed", Part::Value, true),
    (
        "cold point get: bytes read",
        "point_get",
        "cold",
        Part::ColdBytes,
        false,
    ),
    (
        "cold point get: wall",
        "point_get",
        "cold",
        Part::Value,
        true,
    ),
    (
        "cold point proof: bytes read",
        "point_query_proof",
        "cold",
        Part::ColdBytes,
        false,
    ),
    (
        "cold point proof: wall",
        "point_query_proof",
        "cold",
        Part::Value,
        true,
    ),
    (
        "cold 100 references: bytes read",
        "references_proof",
        "cold",
        Part::ColdBytes,
        false,
    ),
    (
        "cold 100 references: wall",
        "references_proof",
        "cold",
        Part::Value,
        true,
    ),
];

/// The fewest runs an interval is read from.
pub const LEAST_RUNS: usize = 3;

/// A row over the runs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Repeated {
    /// The mean of the runs' ratios.
    pub ratio: f64,
    /// Student's 95% interval of that mean.
    pub interval: (f64, f64),
    /// How far apart the runs of RocksDB and of LigninDB are.
    pub apart: [f64; 2],
    /// The means of the two engines.
    pub values: [f64; 2],
}

/// Student's 97.5th percentile at `runs - 1` degrees of freedom.
fn student(runs: usize) -> f64 {
    const AT: [f64; 9] = [
        12.706, 4.303, 3.182, 2.776, 2.571, 2.447, 2.365, 2.306, 2.262,
    ];
    // Past ten runs that of ten, which is the larger.
    AT[(runs.max(2) - 2).min(AT.len() - 1)]
}

impl Repeated {
    /// The row of `runs`, each RocksDB's value and LigninDB's. None for
    /// fewer than [`LEAST_RUNS`] and for a value that is not above 0.
    pub fn of(runs: &[(f64, f64)]) -> Option<Repeated> {
        let positive = runs.iter().all(|run| run.0 > 0.0 && run.1 > 0.0);
        if runs.len() < LEAST_RUNS || !positive {
            return None;
        }
        let n = runs.len() as f64;
        let mean = |values: &[f64]| values.iter().sum::<f64>() / n;
        let ratios: Vec<f64> = runs.iter().map(|run| run.1 / run.0).collect();
        let ratio = mean(&ratios);
        let squares: f64 = ratios.iter().map(|one| (one - ratio).powi(2)).sum();
        let half = student(runs.len()) * (squares / (n - 1.0) / n).sqrt();
        let engines = [
            runs.iter().map(|run| run.0).collect::<Vec<_>>(),
            runs.iter().map(|run| run.1).collect::<Vec<_>>(),
        ];
        let apart = |values: &Vec<f64>| {
            let most = values.iter().copied().fold(f64::MIN, f64::max);
            let least = values.iter().copied().fold(f64::MAX, f64::min);
            most / least - 1.0
        };
        Some(Repeated {
            ratio,
            interval: (ratio - half, ratio + half),
            apart: [apart(&engines[0]), apart(&engines[1])],
            values: [mean(&engines[0]), mean(&engines[1])],
        })
    }

    /// The noise floor.
    pub fn floor(&self) -> f64 {
        self.apart[0].max(self.apart[1])
    }

    /// The row against `bar`.
    pub fn verdict(&self, bar: Bar) -> Verdict {
        Verdict::of(bar, self.ratio, self.interval, self.floor())
    }
}

/// The table of `reports`, runs of one workload and one method on both
/// engines, that end on one root hash. `times` adds the rows of times.
pub fn table(reports: &[Report], times: bool) -> Result<String, BenchError> {
    use std::fmt::Write as _;
    let refused = |what: &str| Err(BenchError::Check(what.to_string()));
    let Some(first) = reports.first() else {
        return refused("no report");
    };
    let mut runs = Vec::new();
    for one in reports {
        report::comparable(first, one)?;
        if one.method != first.method {
            return refused("the runs were not made by one method");
        }
        let engine = |name: &str| one.engines.iter().find(|engine| engine.engine == name);
        let (Some(rocksdb), Some(lignindb)) = (engine("rocksdb"), engine("lignindb")) else {
            return refused("a run is not of both engines");
        };
        if rocksdb.root_hash_at_end != lignindb.root_hash_at_end {
            return refused("the engines of a run do not end on one root hash");
        }
        runs.push((rocksdb, lignindb));
    }
    let mut out = format!(
        "lignindb over rocksdb, {} runs, settings {:?}\n{:<32} {:>7} {:>16} {:>13} {:>13} {:>8} {:>8} {:>6} {:>5} verdict\n",
        runs.len(),
        first.method.engine_settings,
        "row",
        "ratio",
        "interval",
        "rocksdb",
        "lignindb",
        "R apart",
        "L apart",
        "floor",
        "bar",
    );
    for (name, id, phase, part, _) in ROWS.iter().filter(|row| times || !row.4) {
        let of_run = |(rocksdb, lignindb): &(&report::EngineReport, &report::EngineReport)| {
            Some((
                part.of(rocksdb.row(id, phase)?)?,
                part.of(lignindb.row(id, phase)?)?,
            ))
        };
        let values: Vec<_> = runs.iter().filter_map(of_run).collect();
        // The blocks of a phase had a time each, and an engine fell behind.
        let behind = runs.iter().flat_map(|run| [run.0, run.1]).find(|engine| {
            let late = engine.row(LATE_SHARE, phase);
            late.is_some_and(|late| late.value > LATE_ALLOWED)
        });
        // What no run measured is no row of these runs.
        if values.is_empty() {
            continue;
        }
        let dropped = first.method.cold_method == ColdMethod::ReopenAndDropFileCache;
        if *phase == "cold" && !dropped {
            let _ = writeln!(
                out,
                "{name:<32} no row: the database was opened again, and its files were not \
                 dropped from the page cache"
            );
            continue;
        }
        let row = Repeated::of(&values).filter(|_| values.len() == runs.len());
        let Some(row) = row else {
            let _ = writeln!(out, "{name:<32} no row: too few runs, or a run without it");
            continue;
        };
        let _ = writeln!(
            out,
            "{name:<32} {:>7.3} {:>16} {:>13.1} {:>13.1} {:>8.4} {:>8.4} {:>6.3} {:>5} {}",
            row.ratio,
            format!("{:.3} to {:.3}", row.interval.0, row.interval.1),
            row.values[0],
            row.values[1],
            row.apart[0],
            row.apart[1],
            row.floor(),
            part.bar().ratio,
            match behind {
                Some(late) => format!("no verdict: {} did not hold the pace", late.engine),
                None => row.verdict(part.bar()).to_string(),
            },
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bench::report::tests::{engine, report, row};

    #[test]
    fn a_repeated_row_is_the_mean_of_its_runs_with_students_interval() {
        // Ratios 0.5, 0.6 and 0.7: a mean of 0.6, a deviation of 0.1.
        let row = Repeated::of(&[(10.0, 5.0), (10.0, 6.0), (10.0, 7.0)]).unwrap();
        let half = 4.303 * 0.1 / 3f64.sqrt();
        assert!((row.ratio - 0.6).abs() < 1e-12);
        assert!((row.interval.0 - (0.6 - half)).abs() < 1e-9, "{row:?}");
        assert!((row.interval.1 - (0.6 + half)).abs() < 1e-9, "{row:?}");
        assert_eq!(row.values, [10.0, 6.0]);
        assert_eq!(row.apart[0], 0.0);
        assert!((row.floor() - 0.4).abs() < 1e-12);
        assert_eq!(row.verdict(Bar::READ), Verdict::NotResolved);
        assert_eq!(row.verdict(Part::Value.bar()), Verdict::NotResolved);
        assert_eq!(Part::ColdBytes.bar(), Bar::READ);
        assert_eq!(Repeated::of(&[(1.0, 1.0); 2]), None);
        assert_eq!(Repeated::of(&[(0.0, 1.0); 3]), None);
        assert!(student(3) > student(10) && student(40) == student(10));
    }

    #[test]
    fn the_rows_of_repeated_runs_are_held_to_the_bar() {
        let run = |rocksdb: f64, lignindb: f64| {
            let of = |name: &str, bytes: f64, seconds: f64| {
                let mut load = row("bulk_load", "load", seconds);
                load.cycles_per_sample = Some(seconds * 1e9);
                let logged = row("bytes_logged_per_transition", "load", bytes);
                engine(name, vec![logged, load])
            };
            report(vec![
                of("rocksdb", rocksdb, 10.0),
                of("lignindb", lignindb, 20.0),
            ])
        };
        let runs = [run(100.0, 20.0), run(100.0, 21.0), run(100.0, 20.0)];
        let quick = table(&runs, false).unwrap();
        let line = |text: &str, name: &str| {
            let found = text.lines().find(|line| line.starts_with(name));
            found.unwrap().to_string()
        };
        assert!(
            line(&quick, "load: bytes logged").ends_with(" 1.1 met"),
            "{quick}"
        );
        assert!(
            line(&quick, "load: whole block cycles").ends_with(" 1.1 missed"),
            "{quick}"
        );
        // Of rows that no run has nothing is said, and of one that only some
        // have, that it is none.
        assert!(!quick.contains("size, flushed"), "{quick}");
        let mut lacking = run(100.0, 20.0);
        lacking.engines[1].rows.remove(0);
        let some = table(&[run(100.0, 20.0), run(100.0, 20.0), lacking], false).unwrap();
        assert!(
            line(&some, "load: bytes logged").contains("no row"),
            "{some}"
        );
        assert!(!quick.contains("load: wall"), "{quick}");
        assert!(line(&table(&runs, true).unwrap(), "load: wall").ends_with(" missed"));

        // A read behind an opening alone may be of the page cache.
        let cold = |method: ColdMethod| {
            let of = |name: &str| {
                let mut get = row("point_get", "cold", 10.0);
                get.storage_read_bytes_per_sample = Some(4_096.0);
                engine(name, vec![get])
            };
            let mut one = report(vec![of("rocksdb"), of("lignindb")]);
            one.method.cold_method = method;
            line(
                &table(&[one.clone(), one.clone(), one], false).unwrap(),
                "cold point get",
            )
        };
        assert!(cold(ColdMethod::Reopen).contains("no row"));
        assert!(!cold(ColdMethod::ReopenAndDropFileCache).contains("no row"));

        // Of an engine that started too many blocks late nothing is judged.
        let mut behind = run(100.0, 20.0);
        behind.engines[0].rows.push(row(LATE_SHARE, "load", 0.2));
        let some = table(&[run(100.0, 20.0), run(100.0, 20.0), behind], false).unwrap();
        assert!(
            line(&some, "load: bytes logged")
                .ends_with("no verdict: rocksdb did not hold the pace"),
            "{some}"
        );

        let says = |runs: &[Report]| table(runs, false).unwrap_err().to_string();
        assert_eq!(says(&[]), "no report");
        let mut other = run(100.0, 20.0);
        other.method.reopens = 9;
        assert!(says(&[run(1.0, 1.0), other]).contains("one method"));
        let mut parted = run(100.0, 20.0);
        parted.engines[1].root_hash_at_end = "ff".to_string();
        assert!(says(&[parted]).contains("one root hash"));
        let mut alone = run(100.0, 20.0);
        alone.engines.pop();
        assert!(says(&[alone]).contains("both engines"));
    }
}
