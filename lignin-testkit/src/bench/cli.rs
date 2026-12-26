//! The `lignin-bench` command.
//!
//! ```text
//! lignin-bench run [options]          measure, write the report as JSON
//! lignin-bench reads [options]        the warm read rows of a kept database
//! lignin-bench writes [options]       the write rows over a copy of a kept database
//! lignin-bench table REPORT           the rows of a report, beside the plan's values
//! lignin-bench compare FIRST SECOND   how far two runs' rows are apart
//! lignin-bench latency [options]      the commit of a block at a pace, on each engine
//! lignin-bench latency-table REPORT.. the rows of latency reports, and their ranges
//! lignin-bench score REPORT...        the rows of reports scored against the plan's table
//! lignin-bench age --steps N [options] age a kept database of each engine named
//! lignin-bench pair [options]         two engines in turns, for a machine that is shared
//! lignin-bench pair-table SITTING...  the rows of sittings, from their raw turns
//! lignin-bench repeats REPORT...      the rows of whole runs of both engines, made several times
//! lignin-bench turns [options]        one engine's process of a sitting (`pair` starts it)
//! ```
//!
//! `run` options: `--out FILE` (default: standard output), `--scratch DIR`
//! (default: `$TMPDIR/lignin-bench`), `--engine NAME` (`rocksdb` or
//! `lignindb`; repeatable, measured in the order named; default `rocksdb`),
//! `--set KEY=VALUE` (repeatable; a setting of LigninDB, as
//! `bench/lignindb.rs` lists them, in a run that measures it),
//! `--label TEXT`, `--commit SHA`, `--perf`, `--keep`, and the
//! sizes of [`Settings`]: `--seed`, `--documents`, `--owners`, `--churn`, `--creates`,
//! `--updates`, `--deletes`, `--point-reads`, `--reference-reads`,
//! `--warmup-reads`, `--cold-reads`, `--checkpoints`, `--reopens`.
//! `--sizes mixed` gives the documents bodies of a mix of sizes,
//! `--index owner-created` an index of the owner and the time of creation in
//! place of the owner's alone, `--read-seed N` draws what the timed reads
//! ask for from another seed than the workload's, and
//! `--copies DIR` makes the copy that `writes` or a sitting measures there;
//! `--every-ms N` starts the blocks of a write phase that far apart, on
//! every engine alike, whatever its background work does; without it they
//! are back to back.
//! `reads` takes the options of `run` and measures the point gets, the
//! point proofs and the proofs of 100 references, as rows of the phase
//! `settled`, over the databases that a
//! `run --keep` with the same `--scratch`, `--seed`, `--documents` and
//! `--owners` and with `--creates 0 --updates 0 --deletes 0` left there.
//! `writes` takes the options of `run` too, and applies its `--creates`,
//! `--updates` and `--deletes` to a copy of such a kept database, opened
//! with its `--set` settings: the rows of the phases `create`, `update`
//! and `delete`. With `--keep` the copy stays, in `<engine>-writes` beside
//! the kept database.
//! `pair` takes the options of `writes` but the numbers of writes, which
//! its plan gives: `--plan PHASE:UNITS:GROUPS` (repeatable, in order: the
//! phases `churn`, `create`, `update`, `delete`, or `step`, the next steps
//! of the run that aged the state, or a read, `point_get`,
//! `point_query_proof`, `references_proof` and the queries of
//! `bench/queries.rs`), the drop rule fixed before
//! the sitting (`--drop-load`, the most load a CPU, `--drop-steal`, and
//! `--drop-group cold` where the state is claimed to be in memory),
//! `--between N`, the steps by which each engine ages its state before every
//! group of reads, a flush behind them, so that the reads see every number of
//! files in RocksDB's level 0, with `--rewarm N`, the warm-up reads after
//! them (default 2,000), and `--unflushed`, which leaves the flushes to the
//! engines, for a sitting that sees whole cycles of them,
//! `--answer-within SECONDS`, after which a worker that has not answered fails
//! the sitting (default 7,200),
//! `--wrap "COMMAND ARGS"`, which each engine's process is started under
//! (a memory limit, a list of CPUs), and `--binary ENGINE=PATH`, another
//! build for one engine. See [`pair`]. `pair-table` takes `--pool`, which
//! adds the table of two sittings of one plan as one, `--measures`, the
//! names, with commas between them, of the measures it shows, and `--scored`,
//! the names of those it holds to a bar, or `none`.
//! `compare` takes `--tolerance FRACTION` (default 0.10). The options of
//! `latency` are those of [`latency`].

use std::{fmt::Write as _, path::PathBuf, time::Duration};

use grovedb_version::version::GroveVersion;

use super::{
    compare,
    latency::{self, LatencyReport},
    pair::{self, Between, DropRule, Plan, Sitting},
    reads, repeats,
    report::{self, ratio},
    run, score, writes, BenchError, EngineChoice, Report, RowKind, RunOptions, Settings,
};

use crate::workload::drive::{Index, Sizes};

const USAGE: &str = "usage: lignin-bench run [options] | reads [options] | writes [options] | \
                     table REPORT | compare FIRST SECOND [--tolerance F] | latency [options] | \
                     latency-table REPORT... | score REPORT... | age --steps N [options] | pair [options] | \
                     pair-table SITTING... | repeats [--times] REPORT... | turns [options]";

/// Runs the command with `args` (the program name excluded) and returns
/// what it prints.
pub fn main_with(args: &[String]) -> Result<String, BenchError> {
    let usage = || BenchError::Check(USAGE.to_string());
    let (command, rest) = args.split_first().ok_or_else(usage)?;
    match command.as_str() {
        "run" | "reads" | "writes" => {
            let (options, out) = parse_run(rest)?;
            let report = match command.as_str() {
                "run" => run(&options)?,
                "reads" => reads(&options)?,
                _ => writes(&options)?,
            };
            let json = report.to_json();
            match out {
                Some(path) => {
                    std::fs::write(&path, &json).map_err(|error| {
                        BenchError::io(format!("writing {}", path.display()), error)
                    })?;
                    Ok(table(&report))
                }
                None => Ok(json),
            }
        }
        "table" => match rest {
            [path] => Ok(table(&read_report(path)?)),
            _ => Err(usage()),
        },
        "score" if !rest.is_empty() => {
            let mut out = String::new();
            for path in rest {
                let report = read_report(path)?;
                let _ = writeln!(
                    out,
                    "{path}: {} {}, commit {}\n",
                    report.workload.name,
                    report.workload.documents,
                    report.commit.as_deref().unwrap_or("unknown"),
                );
                out.push_str(&score::score(&report));
                out.push('\n');
            }
            Ok(out)
        }
        "age" => {
            let at = rest.iter().position(|arg| arg == "--steps");
            let steps = at.and_then(|at| rest.get(at + 1)).ok_or_else(usage)?;
            let steps = parse_number("--steps", steps)?;
            // It makes no writes but those of the run.
            let none = ["--creates", "0", "--updates", "0", "--deletes", "0"].map(str::to_string);
            let given = (rest.iter().enumerate())
                .filter(|(index, _)| at.is_none_or(|at| *index != at && *index != at + 1))
                .map(|(_, arg)| arg.clone());
            let options: Vec<String> = none.into_iter().chain(given).collect();
            super::age(&parse_run(&options)?.0, steps)
        }
        "pair" => {
            let (request, out) = parse_pair(rest)?;
            paired(&request, &out)
        }
        "pair-table" if !rest.is_empty() => pair_tables(rest),
        "repeats" => {
            let (flags, paths): (Vec<_>, Vec<_>) =
                rest.iter().partition(|arg| arg.starts_with("--"));
            let times = match flags[..] {
                [] => false,
                [flag] if flag == "--times" => true,
                _ => return Err(usage()),
            };
            let reports: Vec<_> = (paths.iter())
                .map(|path| read_report(path))
                .collect::<Result<_, _>>()?;
            repeats::table(&reports, times)
        }
        "turns" => {
            let (options, _) = parse_run(rest)?;
            turns(&options)?;
            Ok(String::new())
        }
        "compare" => {
            let (paths, tolerance) = match rest {
                [first, second] => ([first, second], 0.10),
                [first, second, flag, value] if flag == "--tolerance" => {
                    ([first, second], parse_number(flag, value)?)
                }
                _ => return Err(usage()),
            };
            comparison(&read_report(paths[0])?, &read_report(paths[1])?, tolerance)
        }
        "latency" => {
            let (options, out) = latency::parse_options(rest)?;
            let report = latency::run(&options)?;
            match out {
                Some(path) => {
                    std::fs::write(&path, report.to_json()).map_err(|error| {
                        BenchError::io(format!("writing {}", path.display()), error)
                    })?;
                    Ok(latency::table(&report))
                }
                None => Ok(report.to_json()),
            }
        }
        "latency-table" if !rest.is_empty() => {
            let reports = rest
                .iter()
                .map(|path| {
                    let text = std::fs::read_to_string(path)
                        .map_err(|error| BenchError::io(format!("reading {path}"), error))?;
                    LatencyReport::from_json(&text)
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok(match &reports[..] {
                [one] => latency::table(one),
                several => latency::runs_table(several),
            })
        }
        _ => Err(usage()),
    }
}

/// The tables of sittings: of each, and with `--pool` of all of them as one
/// behind it. `--measures` names, with commas, the measures that are shown,
/// and `--scored` those that have a verdict, or `none`.
fn pair_tables(args: &[String]) -> Result<String, BenchError> {
    let (mut pool, mut paths) = (false, Vec::new());
    let (mut measures, mut scored) = (None, None);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--pool" => pool = true,
            "--measures" | "--scored" => {
                let named = (args.next())
                    .ok_or_else(|| BenchError::Check(format!("{arg} needs a value")))?;
                let none = arg == "--scored" && named == "none";
                let named: Vec<&str> = named.split(',').filter(|_| !none).collect();
                let known = |name: &&str| pair::MEASURES.iter().any(|one| one.name == *name);
                if let Some(other) = named.iter().find(|name| !known(name)) {
                    return Err(BenchError::Check(format!("no measure {other:?}")));
                }
                match arg.as_str() {
                    "--scored" => scored = Some(named),
                    _ => measures = Some(named),
                }
            }
            _ => paths.push(arg),
        }
    }
    let of = |chosen: &Option<Vec<&str>>, name: &str| {
        (chosen.as_ref()).is_none_or(|named| named.contains(&name))
    };
    let (shown, scored) = (
        |name: &str| of(&measures, name),
        |name: &str| of(&scored, name),
    );
    let (mut out, mut all) = (String::new(), None::<Sitting>);
    for path in paths {
        let text = std::fs::read_to_string(path)
            .map_err(|error| BenchError::io(format!("reading {path}"), error))?;
        let sitting: Sitting = serde_json::from_str(&text)
            .map_err(|error| BenchError::Check(format!("{path}: {error}")))?;
        let _ = writeln!(out, "{path}\n{}", pair::table_of(&sitting, &shown, &scored));
        all = Some(match all {
            Some(before) if pool => before.pooled(sitting)?,
            _ => sitting,
        });
    }
    if let Some(all) = all.filter(|_| pool) {
        let _ = writeln!(out, "pooled\n{}", pair::table_of(&all, &shown, &scored));
    }
    Ok(out)
}

/// The standard output for the answers of a worker alone: what anything else
/// in the process prints from now on goes to standard error. GroveDB prints
/// its proofs in a build with the feature `proof_debug`, and the driver would
/// take such a line for an answer.
fn answers_alone() -> std::io::Result<std::io::LineWriter<std::fs::File>> {
    let answers = std::os::fd::AsFd::as_fd(&std::io::stdout()).try_clone_to_owned()?;
    rustix::stdio::dup2_stdout(std::io::stderr())?;
    Ok(std::io::LineWriter::new(answers.into()))
}

/// Serves one engine's turns over the standard streams.
fn turns(options: &RunOptions) -> Result<(), BenchError> {
    let [engine] = options.engines[..] else {
        return Err(BenchError::Check(
            "`turns` is of one engine: --engine NAME, once".to_string(),
        ));
    };
    let (settings, version) = (options.settings.clone(), options.grove_version);
    let answers = answers_alone()
        .map_err(|error| BenchError::io("taking the standard output for the answers", error))?;
    std::thread::Builder::new()
        .name("lignin-turns".to_string())
        .stack_size(super::STACK_BYTES)
        .spawn(move || {
            let commands = std::io::stdin().lock();
            match engine {
                EngineChoice::RocksDb => {
                    pair::worker::<super::RocksDbEngine>(&settings, version, commands, answers)
                }
                #[cfg(grovedb_engine_seam)]
                EngineChoice::LigninDb => {
                    pair::worker::<super::LigninDbEngine>(&settings, version, commands, answers)
                }
            }
        })
        .map_err(|error| BenchError::io("starting the benchmark thread", error))?
        .join()
        .map_err(|_| BenchError::Check("the benchmark thread panicked".to_string()))?
}

/// What `pair` was asked.
#[derive(Debug, PartialEq)]
struct PairRequest {
    plan: Vec<Plan>,
    drop_rule: DropRule,
    /// What is done before each group of reads.
    between: Between,
    /// How long one answer of a worker may take.
    within: Duration,
    /// How many words of a command it is wrapped in.
    wrapped: usize,
    /// The command of each engine's process.
    commands: [Vec<String>; 2],
}

/// The engines of a sitting: RocksDB, and the one held against it.
const PAIR: [&str; 2] = ["rocksdb", "lignindb"];

/// The write phases of a plan, in the order the stream has them, and the
/// option that says how many transitions each has.
const WRITES: [(&str, &str); 4] = [
    ("churn", "--churn"),
    ("create", "--creates"),
    ("update", "--updates"),
    ("delete", "--deletes"),
];

fn parse_plan(text: &str) -> Option<Plan> {
    let [phase, units, groups] = text.split(':').collect::<Vec<_>>()[..] else {
        return None;
    };
    let known = WRITES.iter().any(|(name, _)| *name == phase)
        || phase == pair::STEP
        || pair::is_read(phase);
    let (units, groups) = (units.parse().ok()?, groups.parse().ok()?);
    (known && units > 0 && groups > 0).then(|| Plan {
        phase: phase.to_string(),
        units,
        groups,
    })
}

fn parse_pair(args: &[String]) -> Result<(PairRequest, PathBuf), BenchError> {
    let refused = |what: String| Err(BenchError::Check(what));
    let own = std::env::current_exe()
        .map_err(|error| BenchError::io("finding this program", error))?
        .display()
        .to_string();
    let (mut plan, mut drop_rule) = (Vec::<Plan>::new(), DropRule::default());
    let mut between = Between {
        steps: 0,
        reads: 2_000,
        unflushed: false,
    };
    let mut within = pair::ANSWER_WITHIN;
    let (mut binaries, mut wrap, mut out) = ([own.clone(), own], Vec::new(), None);
    let (mut shared, mut of_lignindb) = (Vec::new(), Vec::new());
    let mut args = args.iter().cloned();
    while let Some(flag) = args.next() {
        if flag == "--perf" || flag == "--keep" {
            shared.push(flag);
            continue;
        }
        if flag == "--unflushed" {
            between.unflushed = true;
            continue;
        }
        let value = args
            .next()
            .ok_or_else(|| BenchError::Check(format!("{flag} needs a value")))?;
        match flag.as_str() {
            "--out" => out = Some(PathBuf::from(value)),
            "--plan" => plan.push(parse_plan(&value).ok_or_else(|| {
                BenchError::Check(format!("--plan takes PHASE:UNITS:GROUPS, not {value:?}"))
            })?),
            "--drop-group" => match value.as_str() {
                "cold" => drop_rule.warm = true,
                _ => return refused(format!("--drop-group takes cold, not {value:?}")),
            },
            "--between" => between.steps = parse_number(&flag, &value)?,
            "--rewarm" => between.reads = parse_number(&flag, &value)?,
            "--answer-within" => match parse_number(&flag, &value)? {
                0 => return refused("--answer-within takes a number of seconds".to_string()),
                seconds => within = Duration::from_secs(seconds),
            },
            "--drop-load" => drop_rule.load_per_cpu = Some(parse_number(&flag, &value)?),
            "--drop-steal" => drop_rule.steal = Some(parse_number(&flag, &value)?),
            "--wrap" => wrap = value.split_whitespace().map(str::to_string).collect(),
            "--binary" => match value.split_once('=') {
                Some((name, path)) if PAIR.contains(&name) => {
                    binaries[usize::from(name == PAIR[1])] = path.to_string();
                }
                _ => return refused(format!("--binary takes ENGINE=PATH, not {value:?}")),
            },
            "--set" => of_lignindb.extend([flag, value]),
            "--engine" => return refused("`pair` is of both engines".to_string()),
            _ if WRITES.iter().any(|(_, option)| *option == flag) => {
                return refused(format!("{flag}: the plan says how much is written"));
            }
            _ => shared.extend([flag, value]),
        }
    }
    let Some(out) = out else {
        return refused("`pair` needs --out FILE".to_string());
    };
    if plan.is_empty() {
        return refused("`pair` needs --plan PHASE:UNITS:GROUPS".to_string());
    }
    if drop_rule.warm && plan.iter().any(|phase| pair::is_cold(&phase.phase)) {
        return refused("a plan of cold reads has no --drop-group cold".to_string());
    }
    let deletes = plan.iter().position(|phase| phase.phase == "delete");
    if deletes.is_some_and(|at| plan[at..].iter().any(|phase| pair::is_read(&phase.phase))) {
        // The reads ask for any document of the load.
        return refused("a plan reads before it deletes".to_string());
    }
    let beside = |phase: &Plan| pair::is_beside(&phase.phase);
    let changed = plan.iter().position(|phase| phase.phase == "update");
    if changed
        .or(deletes)
        .is_some_and(|at| plan[at..].iter().any(beside))
    {
        // The writer beside them makes the stream's next creates.
        return refused("reads beside commits come before the updates and deletes".to_string());
    }
    let changes = |phase: &Plan| matches!(phase.phase.as_str(), "update" | "delete");
    let steps = |phase: &Plan| phase.phase == pair::STEP;
    if (between.steps > 0 || plan.iter().any(steps)) && plan.iter().any(changes) {
        // They ask for documents of the load, some of which the steps delete.
        return refused("a plan with --between or steps has no updates and no deletes".to_string());
    }
    if (plan.iter().filter(|phase| steps(phase))).any(|phase| phase.units % 20 != 0) {
        return refused("step: a turn writes whole blocks of 20 transitions".to_string());
    }
    let creates_beside: u64 = (plan.iter().filter(|phase| beside(phase)))
        .map(|phase| phase.units * 20 * 2 * phase.groups as u64)
        .sum();
    let mut last = 0;
    for (at, (name, option)) in WRITES.iter().enumerate() {
        let mut of_phase = (0..plan.len()).filter(|index| plan[*index].phase == *name);
        let (first, again) = (of_phase.next(), of_phase.next());
        // A turn ends at a block's end, so a plan in whole blocks writes
        // what it says; each engine has two turns of a group.
        let total = first.map_or(0, |index| plan[index].units * 2 * plan[index].groups as u64);
        if again.is_some() || first.is_some_and(|index| at > 0 && index < last) {
            return refused("the write phases are churn, create, update, delete, once".to_string());
        }
        if first.is_some_and(|index| plan[index].units % 20 != 0) {
            return refused(format!(
                "{name}: a turn writes whole blocks of 20 transitions"
            ));
        }
        last = first.unwrap_or(last);
        let total = total + if *name == "create" { creates_beside } else { 0 };
        shared.extend([option.to_string(), total.to_string()]);
    }
    let command = |engine: usize| {
        let mut command = wrap.clone();
        command.extend([&binaries[engine], "turns", "--engine", PAIR[engine]].map(str::to_string));
        command.extend(shared.iter().cloned());
        if engine == 1 {
            command.extend(of_lignindb.iter().cloned());
        }
        command
    };
    let request = PairRequest {
        plan,
        drop_rule,
        between,
        within,
        wrapped: wrap.len(),
        commands: [command(0), command(1)],
    };
    // What a worker would refuse is refused before any is started.
    for command in &request.commands {
        let (options, _) = parse_run(&command[wrap.len() + 2..])?;
        for phase in &request.plan {
            pair::check_phase(&phase.phase, &options.settings)?;
        }
    }
    Ok((request, out))
}

/// The digest of what both engines are started with, less where the state and
/// the copies lie.
fn asked(request: &PairRequest) -> String {
    let mut digest = blake3::Hasher::new();
    for command in &request.commands {
        let mut args = command[request.wrapped + 1..].iter();
        while let Some(arg) = args.next() {
            if arg == "--scratch" || arg == "--copies" {
                args.next();
                continue;
            }
            digest.update(arg.as_bytes());
            digest.update(&[0]);
        }
    }
    digest.finalize().to_hex().to_string()
}

/// Runs a sitting, keeping each turn in a file beside `out` as it ends, and
/// returns its table.
fn paired(request: &PairRequest, out: &std::path::Path) -> Result<String, BenchError> {
    let io = |path: &std::path::Path| {
        let context = format!("writing {}", path.display());
        move |error| BenchError::io(context.clone(), error)
    };
    // What a worker would count nothing without is asked for first.
    let (options, _) = parse_run(&request.commands[1][request.wrapped + 2..])?;
    super::perf_counts_for(&options.settings)?;
    let raw_path = out.with_extension("turns.jsonl");
    let mut raw = std::fs::File::create(&raw_path).map_err(io(&raw_path))?;
    let json = |error| BenchError::Check(format!("writing a sitting: {error}"));
    let mut sitting = pair::drive(
        PAIR.map(str::to_string),
        request.commands.clone(),
        request.plan.clone(),
        request.drop_rule,
        request.between,
        request.within,
        |turn| {
            let line = serde_json::to_string(turn).map_err(json)?;
            std::io::Write::write_all(&mut raw, format!("{line}\n").as_bytes())
                .map_err(io(&raw_path))
        },
    )?;
    sitting.asked = asked(request);
    let text = serde_json::to_string(&sitting).map_err(json)?;
    std::fs::write(out, text).map_err(io(out))?;
    Ok(pair::table(&sitting))
}

fn read_report(path: &str) -> Result<Report, BenchError> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| BenchError::io(format!("reading {path}"), error))?;
    Report::from_json(&text)
}

fn parse_number<T: std::str::FromStr>(flag: &str, value: &str) -> Result<T, BenchError> {
    value
        .parse()
        .map_err(|_| BenchError::Check(format!("{flag} takes a number, not {value:?}")))
}

/// The options of `run`, and the file to write the report to.
pub fn parse_run(args: &[String]) -> Result<(RunOptions, Option<PathBuf>), BenchError> {
    let scratch = std::env::temp_dir().join("lignin-bench");
    let mut options = RunOptions {
        settings: Settings::reference(scratch),
        engines: Vec::new(),
        machine_label: None,
        commit: None,
        grove_version: GroveVersion::latest(),
    };
    let mut out = None;
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        let settings = &mut options.settings;
        match flag.as_str() {
            "--perf" => settings.perf = true,
            "--keep" => settings.keep = true,
            _ => {
                let value = args
                    .next()
                    .ok_or_else(|| BenchError::Check(format!("{flag} needs a value")))?;
                match flag.as_str() {
                    "--out" => out = Some(PathBuf::from(value)),
                    "--scratch" => settings.scratch = PathBuf::from(value),
                    "--copies" => settings.copies = Some(PathBuf::from(value)),
                    "--label" => options.machine_label = Some(value.clone()),
                    "--commit" => options.commit = Some(value.clone()),
                    "--engine" => options.engines.push(
                        EngineChoice::named(value)
                            .ok_or_else(|| BenchError::Check(format!("no engine {value:?}")))?,
                    ),
                    "--set" => settings.engine.set(value)?,
                    "--seed" => settings.seed = parse_number(flag, value)?,
                    "--documents" => settings.documents = parse_number(flag, value)?,
                    "--owners" => settings.owners = parse_number(flag, value)?,
                    "--every-ms" => settings.every_ms = parse_number(flag, value)?,
                    "--read-seed" => settings.read_seed = Some(parse_number(flag, value)?),
                    "--index" => {
                        settings.index = (Index::ALL.into_iter())
                            .find(|index| index.name() == value)
                            .ok_or_else(|| {
                                BenchError::Check(format!(
                                    "--index takes owner or owner-created, not {value:?}"
                                ))
                            })?
                    }
                    "--sizes" => {
                        settings.sizes = match value.as_str() {
                            "fixed" => Sizes::Fixed,
                            "mixed" => Sizes::Mixed,
                            _ => {
                                return Err(BenchError::Check(format!(
                                    "--sizes takes fixed or mixed, not {value:?}"
                                )))
                            }
                        }
                    }
                    "--churn" => settings.churn = parse_number(flag, value)?,
                    "--creates" => settings.measured_creates = parse_number(flag, value)?,
                    "--updates" => settings.updates = parse_number(flag, value)?,
                    "--deletes" => settings.deletes = parse_number(flag, value)?,
                    "--point-reads" => settings.point_reads = parse_number(flag, value)?,
                    "--reference-reads" => settings.reference_reads = parse_number(flag, value)?,
                    "--warmup-reads" => settings.warmup_reads = parse_number(flag, value)?,
                    "--cold-reads" => settings.cold_reads = parse_number(flag, value)?,
                    "--checkpoints" => settings.checkpoints = parse_number(flag, value)?,
                    "--reopens" => settings.reopens = parse_number(flag, value)?,
                    _ => return Err(BenchError::Check(format!("unknown option {flag}"))),
                }
            }
        }
    }
    if options.engines.is_empty() {
        options.engines.push(EngineChoice::RocksDb);
    }
    options.settings.check()?;
    options.check_engine_settings()?;
    Ok((options, out))
}

fn number(value: f64) -> String {
    if value.abs() >= 100.0 || value == value.trunc() {
        format!("{value:.0}")
    } else if value.abs() >= 10.0 {
        format!("{value:.1}")
    } else {
        format!("{value:.3}")
    }
}

fn percent(fraction: Option<f64>) -> String {
    fraction.map_or_else(
        || "-".to_string(),
        |fraction| format!("{:+.1}%", fraction * 100.0),
    )
}

/// What a table says under its first line where no row of it has a count
/// of instructions, so that the empty column is not read as a machine
/// without a counter: for a report that says its run counted none, and
/// for one that says `perf` was counting.
const NOT_COUNTED: &str =
    "instr/sample is empty: the run counted no instructions (`run --perf` counts them)";
const NOT_GIVEN: &str =
    "instr/sample is empty: the run asked for instructions (--perf) and `perf` gave no count";

fn no_counts(report: &Report) -> Option<&'static str> {
    let mut rows = report.engines.iter().flat_map(|engine| &engine.rows);
    if rows.any(|row| row.instructions_per_sample.is_some()) {
        return None;
    }
    Some(match report.method.perf_instructions {
        false => NOT_COUNTED,
        true => NOT_GIVEN,
    })
}

/// The rows of `report`, one line each, beside the plan's recorded values.
pub fn table(report: &Report) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{} {} on {} ({}), commit {}, load {:?} -> {:?}",
        report.workload.name,
        report.workload.documents,
        report
            .machine
            .label
            .as_deref()
            .unwrap_or(&report.machine.os),
        report.machine.cpu.as_deref().unwrap_or("unknown cpu"),
        report.commit.as_deref().unwrap_or("unknown"),
        report.load_average_before,
        report.load_average_after,
    );
    if let Some(no_counts) = no_counts(report) {
        let _ = writeln!(out, "{no_counts}");
    }
    if !report.method.engine_settings.is_empty() {
        let _ = writeln!(out, "settings: {}", report.method.engine_settings.join(" "));
    }
    for engine in &report.engines {
        let _ = writeln!(
            out,
            "{:<9} {:<8} {:<36} {:>14} {:<7} {:>12} {:>9} {:>14} {:>9}",
            "engine",
            "phase",
            "row",
            "value",
            "unit",
            "recorded",
            "vs plan",
            "instr/sample",
            "vs rocks"
        );
        for row in &engine.rows {
            let _ = writeln!(
                out,
                "{:<9} {:<8} {:<36} {:>14} {:<7} {:>12} {:>9} {:>14} {:>9}",
                engine.engine,
                row.phase,
                row.id,
                number(row.value),
                row.unit,
                row.recorded
                    .as_ref()
                    .map_or_else(|| "-".to_string(), |recorded| number(recorded.value)),
                percent(row.ratio_to_recorded.map(|ratio| ratio - 1.0)),
                row.instructions_per_sample
                    .map_or_else(|| "-".to_string(), number),
                row.ratio_to_rocksdb
                    .map_or_else(|| "-".to_string(), |ratio| format!("{ratio:.3}")),
            );
        }
    }
    out
}

/// How far the rows of two runs are apart, and how many agree within
/// `tolerance`.
pub fn comparison(first: &Report, second: &Report, tolerance: f64) -> Result<String, BenchError> {
    report::comparable(first, second)?;
    let mut out = String::new();
    for (engine, id, phase) in report::unmatched(first, second) {
        let _ = writeln!(
            out,
            "{engine:<9} {phase:<8} {id:<36} measured in one run only"
        );
    }
    let agreements = compare(first, second);
    let mut within = [0usize; 4];
    let mut total = [0usize; 4];
    let verdict = |agrees: bool| if agrees { "ok" } else { "APART" };
    for agreement in &agreements {
        let slot = match agreement.kind {
            RowKind::Count => 0,
            RowKind::Measured => 1,
            RowKind::Time => 2,
        };
        total[slot] += 1;
        let agrees = agreement.within(tolerance);
        within[slot] += usize::from(agrees);
        let instructions = agreement.instructions_within(tolerance);
        if let Some(agrees) = instructions {
            total[3] += 1;
            within[3] += usize::from(agrees);
        }
        let _ = writeln!(
            out,
            "{:<9} {:<8} {:<36} {:>14} {:>14} {:<7} {:>8} {:<5} {:>8} {}",
            agreement.engine,
            agreement.phase,
            agreement.id,
            number(agreement.first),
            number(agreement.second),
            agreement.unit,
            percent(agreement.change),
            verdict(agrees),
            percent(agreement.instructions_change),
            instructions.map_or("", verdict),
        );
    }
    let _ = writeln!(
        out,
        "within {}: {} of {} count rows, {} of {} measured rows, {} of {} time rows, \
         {} of {} time rows by instructions",
        percent(ratio(tolerance, 1.0)),
        within[0],
        total[0],
        within[1],
        total[1],
        within[2],
        total[2],
        within[3],
        total[3]
    );
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn run_options_parse() {
        let (options, out) = parse_run(&args(
            "--out r.json --scratch /s --label box --commit abc --engine rocksdb --perf --keep \
             --seed 7 --documents 2000 --owners 20 --churn 100 --creates 40 --updates 60 \
             --deletes 80 \
             --point-reads 1 --reference-reads 2 --warmup-reads 3 --cold-reads 4 \
             --checkpoints 5 --reopens 6",
        ))
        .unwrap();
        assert_eq!(out, Some(PathBuf::from("r.json")));
        assert_eq!(options.engines, vec![EngineChoice::RocksDb]);
        assert_eq!(options.machine_label.as_deref(), Some("box"));
        assert_eq!(options.commit.as_deref(), Some("abc"));
        let settings = &options.settings;
        assert_eq!(settings.scratch, PathBuf::from("/s"));
        assert!(settings.perf && settings.keep);
        assert_eq!(
            (
                settings.seed,
                settings.documents,
                settings.owners,
                settings.churn,
                settings.measured_creates,
                settings.updates,
                settings.deletes
            ),
            (7, 2000, 20, 100, 40, 60, 80)
        );
        assert_eq!(
            (
                settings.point_reads,
                settings.reference_reads,
                settings.warmup_reads,
                settings.cold_reads,
                settings.checkpoints,
                settings.reopens
            ),
            (1, 2, 3, 4, 5, 6)
        );

        let (defaults, out) = parse_run(&[]).unwrap();
        assert_eq!(out, None);
        assert_eq!(defaults.engines, vec![EngineChoice::RocksDb]);
        assert_eq!(defaults.settings.documents, 1_000_000);
    }

    #[cfg(grovedb_engine_seam)]
    #[test]
    fn engines_are_measured_in_the_order_they_are_named() {
        let (options, _) = parse_run(&args("--engine rocksdb --engine lignindb")).unwrap();
        assert_eq!(
            options.engines,
            vec![EngineChoice::RocksDb, EngineChoice::LigninDb]
        );
        let (alone, _) = parse_run(&args("--engine lignindb")).unwrap();
        assert_eq!(alone.engines, vec![EngineChoice::LigninDb]);
        assert!(alone.settings.engine.is_empty());
    }

    #[cfg(grovedb_engine_seam)]
    #[test]
    fn settings_parse_for_a_run_that_measures_lignindb() {
        let (options, _) = parse_run(&args(
            "--engine rocksdb --engine lignindb --set chain_deltas=4 --set pace=block",
        ))
        .unwrap();
        assert_eq!(
            options.settings.engine.list(),
            ["chain_deltas=4", "pace=block"]
        );
        let method = options
            .settings
            .method(crate::bench::ColdMethod::Reopen, false);
        assert_eq!(method.engine_settings, ["chain_deltas=4", "pace=block"]);
        for (line, message) in [
            (
                "--engine lignindb --set pace",
                "--set takes KEY=VALUE, not \"pace\"",
            ),
            (
                "--engine lignindb --set colour=red",
                "LigninDB has no setting \"colour\"",
            ),
            ("--engine lignindb --set", "--set needs a value"),
            (
                "--set pace=block",
                "--set: no engine of this run takes a setting",
            ),
            (
                "--engine rocksdb --set pace=block",
                "--set: no engine of this run takes a setting",
            ),
        ] {
            assert_eq!(parse_run(&args(line)).unwrap_err().to_string(), message);
        }
    }

    #[test]
    fn bad_arguments_are_refused() {
        for (line, message) in [
            ("--seed", "--seed needs a value"),
            ("--seed x", "--seed takes a number, not \"x\""),
            ("--engine sled", "no engine \"sled\""),
            ("--sizes odd", "--sizes takes fixed or mixed, not \"odd\""),
            (
                "--index odd",
                "--index takes owner or owner-created, not \"odd\"",
            ),
            (
                "--index owner-created",
                "--index owner-created: only creates are made over it",
            ),
            ("--frobnicate 1", "unknown option --frobnicate"),
            (
                "--documents 30",
                "documents (30) must be a multiple of 20, the transitions per block",
            ),
        ] {
            assert_eq!(parse_run(&args(line)).unwrap_err().to_string(), message);
        }
        for line in [
            "",
            "fly",
            "table",
            "score",
            "repeats --wall a",
            "compare a",
            "compare a b --tolerance",
        ] {
            assert_eq!(main_with(&args(line)).unwrap_err().to_string(), USAGE);
        }
        assert!(main_with(&args("table /nonexistent/report.json"))
            .unwrap_err()
            .to_string()
            .starts_with("reading /nonexistent/report.json"));
        assert!(main_with(&args("score /nonexistent/report.json"))
            .unwrap_err()
            .to_string()
            .starts_with("reading /nonexistent/report.json"));
        assert_eq!(
            main_with(&args("compare a b --tolerance x"))
                .unwrap_err()
                .to_string(),
            "--tolerance takes a number, not \"x\""
        );
    }

    #[test]
    fn the_latency_commands_make_a_report_and_table_it() {
        let dir = tempfile::tempdir().unwrap();
        let (scratch, out) = (dir.path().join("scratch"), dir.path().join("r.json"));
        let path = |path: &std::path::Path| path.display().to_string();
        let mut line = args(
            "latency --engine rocksdb --label head --documents 400 --owners 4 --warm-blocks 2 \
             --blocks 4 --pause-us 200 --scratch",
        );
        line.push(path(&scratch));
        // Without `--out` the command prints the report itself.
        let json = main_with(&line).unwrap();
        let report = LatencyReport::from_json(&json).unwrap();
        assert_eq!(report.engines[0].commit_ns.len(), 4);
        // With it the report is written there and its table is printed.
        line.extend(["--out".to_string(), path(&out)]);
        let text = main_with(&line).unwrap();
        assert!(text.contains("| head | rocksdb | default | 4 |"), "{text}");
        let written = std::fs::read_to_string(&out).unwrap();
        assert_eq!(LatencyReport::from_json(&written).unwrap().engines.len(), 1);
        // One report is tabled as the run printed it, and two of one run
        // as a row each and a row of both.
        let table = |reports: &[&std::path::Path]| {
            let mut line = args("latency-table");
            line.extend(reports.iter().map(|report| path(report)));
            main_with(&line)
        };
        assert_eq!(table(&[&out]).unwrap(), text);
        let both = table(&[&out, &out]).unwrap();
        assert!(both.contains("| rocksdb | default | 2 |"), "{both}");
        // No report, and a file that is none, are refused.
        assert_eq!(table(&[]).unwrap_err().to_string(), USAGE);
        let refused = table(&[&dir.path().join("none.json")]).unwrap_err();
        assert!(refused.to_string().contains("reading"), "{refused}");
    }

    #[test]
    fn a_plan_gives_each_worker_the_writes_of_its_turns() {
        let (request, out) = parse_pair(&args(
            "--out s.json --scratch /s --plan churn:40:1 --plan create:100:3 --plan point_get:5:2 \
             --drop-load 2.5 --drop-steal 0.1 --drop-group cold --copies /c --wrap taskset~-c~1 --binary lignindb=/b --perf",
        ))
        .unwrap();
        assert_eq!(out, PathBuf::from("s.json"));
        assert_eq!(request.plan.len(), 3);
        assert_eq!(request.drop_rule.load_per_cpu, Some(2.5));
        assert_eq!(request.drop_rule.steal, Some(0.1));
        assert!(request.drop_rule.warm);
        let lignindb = &request.commands[1];
        assert_eq!(
            lignindb[..5],
            ["taskset~-c~1", "/b", "turns", "--engine", "lignindb"]
        );
        let (options, _) = parse_run(&lignindb[3..]).unwrap();
        let (with_creates, _) = parse_pair(&args(
            "--out s --between 40 --rewarm 7 --unflushed --plan point_get:5:3 --plan beside_point_get:2:1 --plan create:20:1",
        ))
        .unwrap();
        assert_eq!(
            (with_creates.between.steps, with_creates.between.reads),
            (40, 7)
        );
        assert!(with_creates.between.unflushed);
        assert_eq!(request.within, pair::ANSWER_WITHIN);
        // The digest of a sitting is of its options, and not of its places.
        let of = |line: &str| asked(&parse_pair(&args(line)).unwrap().0);
        let one = of("--out s --plan point_get:5:3 --scratch /a --copies /b --wrap nice");
        assert_eq!(
            one,
            of("--out t --plan point_get:5:3 --copies /c --scratch /d")
        );
        let (short, _) =
            parse_pair(&args("--out s --plan point_get:5:3 --answer-within 9")).unwrap();
        assert_eq!(short.within, Duration::from_secs(9));
        assert_ne!(one, of("--out s --plan point_get:5:3 --read-seed 2"));
        assert_ne!(one, of("--out s --plan point_get:5:3 --set cache_mb=9"));
        // 80 beside the reads, and 40 of the phase.
        let (creating, _) = parse_run(&with_creates.commands[0][2..]).unwrap();
        assert_eq!(creating.settings.measured_creates, 80 + 40);
        // Two turns of a group are an engine's.
        assert_eq!(options.settings.churn, 80);
        assert_eq!(options.settings.copies, Some(PathBuf::from("/c")));
        assert_eq!(options.settings.measured_creates, 600);
        assert_eq!((options.settings.updates, options.settings.deletes), (0, 0));
        assert!(options.settings.perf);
        for (line, message) in [
            ("--plan create:20:1", "`pair` needs --out FILE"),
            ("--out s", "`pair` needs --plan PHASE:UNITS:GROUPS"),
            ("--out s --plan", "--plan needs a value"),
            (
                "--out s --answer-within 0",
                "--answer-within takes a number of seconds",
            ),
            (
                "--out s --plan fly:1:1",
                "--plan takes PHASE:UNITS:GROUPS, not \"fly:1:1\"",
            ),
            (
                "--out s --plan create:20",
                "--plan takes PHASE:UNITS:GROUPS, not \"create:20\"",
            ),
            (
                "--out s --plan create:30:1",
                "create: a turn writes whole blocks of 20 transitions",
            ),
            (
                "--out s --plan update:20:1 --plan create:20:1",
                "the write phases are churn, create, update, delete, once",
            ),
            (
                "--out s --plan create:20:1 --creates 20",
                "--creates: the plan says how much is written",
            ),
            (
                "--out s --plan delete:20:1 --plan point_get:1:1",
                "a plan reads before it deletes",
            ),
            (
                "--out s --plan dated_proof:1:1",
                "dated_query: the state has no such index (--index owner-created)",
            ),
            (
                "--out s --index owner-created --plan owner_query:1:1",
                "owner_query: the state has no such index (--index owner)",
            ),
            (
                "--out s --plan update:20:1 --plan beside_point_get:1:1",
                "reads beside commits come before the updates and deletes",
            ),
            (
                "--out s --between 20 --plan point_get:1:1 --plan update:20:1",
                "a plan with --between or steps has no updates and no deletes",
            ),
            (
                "--out s --plan step:20:1 --plan delete:20:1",
                "a plan with --between or steps has no updates and no deletes",
            ),
            (
                "--out s --plan step:30:1",
                "step: a turn writes whole blocks of 20 transitions",
            ),
            (
                "--out s --drop-group cold --plan cold_point_get:1:1",
                "a plan of cold reads has no --drop-group cold",
            ),
            ("--drop-group odd", "--drop-group takes cold, not \"odd\""),
            ("--engine rocksdb", "`pair` is of both engines"),
            (
                "--binary sled=/b",
                "--binary takes ENGINE=PATH, not \"sled=/b\"",
            ),
            (
                "--out s --plan create:20:1 --frobnicate 1",
                "unknown option --frobnicate",
            ),
        ] {
            assert_eq!(parse_pair(&args(line)).unwrap_err().to_string(), message);
        }
        assert_eq!(
            main_with(&args("turns --engine rocksdb --engine rocksdb"))
                .unwrap_err()
                .to_string(),
            "`turns` is of one engine: --engine NAME, once"
        );
    }

    #[test]
    fn numbers_print_to_their_precision() {
        assert_eq!(number(23_912.4), "23912");
        assert_eq!(number(58.84), "58.8");
        assert_eq!(number(8.9123), "8.912");
        assert_eq!(number(3.0), "3");
        assert_eq!(percent(Some(-0.0512)), "-5.1%");
        assert_eq!(percent(None), "-");
    }
}
