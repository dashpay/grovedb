//! The `lignin-diff` command: fuzz two engines, plant a defect and require
//! the fuzzer to find it, or run one case again.

use std::{io::Write, path::PathBuf, time::Duration};

use super::{
    case::{Case, Rates, Shape, KINDS},
    engines::{
        hand_overs, keeping_nothing, over_a_store, over_a_store_handing_over,
        over_a_store_planting, Candidate, Fault, Reference, StandIn, REFUSED_ON_A_FILE,
    },
    families::Family,
    flat_scene,
    fuzz::{fuzz, CutShort, Finding, Progress, Settings},
    pair::{quoted, run, Run, Side, Stored, Tally},
    scenes::Scene,
    shrink::{shrink, Shrunk},
};
use crate::{
    golden::{record::on_a_deep_stack, Error},
    workload::StreamEngine,
};

/// How the command is used.
pub const USAGE: &str = "\
usage: lignin-diff <command> [options]

commands:
  fuzz      apply random operation streams to the reference engine and to
            the candidate, and compare them after every step, until they
            differ, the time is up or the run has had its cases (--cases)
  seeded    plant a defect in the stand-in engine and require the fuzzer to
            find it in time: the acceptance test of the fuzzer itself
  case      run the case of one seed again

options:
  --seed N            the seed of the run, or for case the seed of the case,
                      as a run reports it (default: 1)
  --duration SECONDS  how long the run lasts (default: 60)
  --cases N           fuzz: the most cases the run has. A run that is given
                      them has no duration unless it is given one; given
                      both, it ends at the first of the two
  --first-case N      fuzz: the number of the run's first case (default: 0).
                      The cases of the seed before it are not run. A run
                      that reports a divergence numbers the case it is in:
                      a run with the same seed and case options and the
                      number that follows goes on behind that case. With
                      more than one case at once the first run can have
                      compared cases behind that one, whole or in part
  --jobs N            how many cases run at once (default: one per
                      processor, four at most)
  --scratch DIR       where databases are created (default: the temporary
                      directory)
  --grove-version N   only cases of this grove version
  --workloads NAMES   only the workloads named, by the names a case reports
                      them with, with commas between: a case takes its
                      streams from them alone. A scene is no workload
  --max-ops N         the most operations a case takes from one workload
                      (default: 1500)
  --keep-the-drop-contract
                      leave out of a case every operation that makes an
                      element again at the path of a tree that was dropped
                      flat before the drain of its drop: for a debug build
                      on grove versions 4 and 5, where GroveDB asserts what
                      such a history breaks
  --no-put-contract   cases do not keep the contract of a put that every
                      caller keeps (no insert known not to replace over a
                      key that holds an element, no element put over a
                      tree that holds elements): for exploration. The
                      engines answer such a history's later writes
                      differently, and those fail the run
  --no-scenes         no case takes the stream of a scene beside its
                      workloads: the cases as their seeds gave them before
                      there were scenes
  --no-plain-delete-scene
                      no case takes the scene of a plain delete of a tree
                      that holds elements; the scene of a delete at the
                      root path is still taken
  --no-indexed-scene  with --over-a-store: no case takes the scene of an
                      indexed tree
  --no-first-touch-scene
                      with --over-a-store: no case takes the scene of a
                      tree that keeps flat records and is first touched
                      behind an open
  --no-undo-scopes    no case has undo scopes put around its writes: the
                      cases as their seeds gave them before there were
                      undo scopes
  --flat-records      the case takes the scene of trees that keep flat
                      records and have keyed children, whatever its seed
                      draws. fuzz gives that scene to the cases whose seed
                      draws it, one in four, and names this switch with
                      each such case that it lists; seeded and case take
                      it with this switch alone
  --no-flat-records   fuzz: no case takes that scene
  --under-record-keys fuzz, case: with --keeps-nothing, that scene also has
                      the rounds of a tree whose first child is under a key
                      that the tree writes a record of its own under
  --stored-every N    compare the records the engines store after every N
                      operations that are not reads, and after the last
                      (default: 32; 0 for after the last only)
  --fault FAULT       seeded, case: the defect planted in the stand-in
                      engine, which is then the candidate: added-byte:N,
                      loaded-byte:N, panic:N or unreclaimed (seeded:
                      added-byte:71 unless one is given)
  --plant RULE        seeded, case, with --over-a-store: the rule of
                      LigninDB's writer that is taken out of the candidate.
                      seeded runs until the engines differ and then runs
                      that case with the rule in: EntryLeftOut,
                      DropRecordLeftOut, UnlinkedToTheLog,
                      HostInPartToTheLog, NoWayToTheLog, AnewUnsaidToTheLog
                      or SaidOtherwiseToTheLog:THING. Only in a build of the
                      test kit with its feature `planted`
  --keeps-nothing     fuzz, case: the candidate is LigninDB written through
                      the writer that keeps nothing. Its answers are
                      compared as any candidate's. The check at the end of
                      a run reads its store, which holds none of what the
                      case wrote: it says nothing of those writes
  --over-a-store      fuzz, case, and seeded with --plant: the candidate is
                      LigninDB written through the writer over a page store
                      on a file. A case says behind which of its commits
                      the database is closed and opened again and behind
                      which operations a hand-over is asked for; an open is
                      not made while a snapshot is open, and RocksDB is not
                      closed. Where RocksDB takes an operation, the writer
                      refuses it by a name of its list and the answers are
                      of no named open difference, the case ends there and
                      is counted. Without --plant the writer tries the open
                      of its store behind the commits it takes, and a run
                      in which it tried none fails
  --opens-every N     with --over-a-store: a commit of a case draws a close
                      and an open behind it one time in N (default: 8; 1
                      for every commit, 0 for none). Unless N is 0, the
                      commit of a block that holds a write below the tree
                      of the scene of an indexed tree gets one whatever
                      was drawn
  --hand-overs-every N
                      with --over-a-store: a commit to which that draw gave
                      no open draws a hand-over behind it one time in N
                      (default: 8; 0 for none)
  --hand-overs-inside N
                      with --over-a-store: a write or a batch that changes
                      the transaction of an open block which has drawn no
                      hand-over yet draws one behind it: one time in two
                      where the case has none behind a write of its kind
                      yet or an operation that GroveDB commits by itself
                      stands in the block up to there, else one time in N;
                      one in sixteen of them draws a second behind the
                      next such operation of the block, where there is one
                      (default: 0, none)
  --looks-every N     with --over-a-store: readers beside the candidate's
                      open block, from an open that a case draws to the
                      next commit or the end of the case. One such open in
                      two is quiet: the walk of what is stored that is due
                      behind it is left to the end of its block. Behind
                      one in three a transaction is begun before the
                      block's. Behind a write or a batch that changes the
                      block's transaction, a reader that gives no
                      transaction and, while it is open, that transaction
                      read what is committed and are held to RocksDB: such
                      an operation draws it one time in two while the
                      block has drawn none and one time in N from then on,
                      and a rollback or an abandoning of a block that has
                      written one time in two. A case that took the scene
                      of a first touch has every such open quiet and a
                      look behind the first such operation behind each
                      (default: 4; 0 for no reader and no quiet open)
  --seldom-refused    with --over-a-store: a case takes no stream from the
                      workloads whose commits that writer refuses by name
                      most often (index-rekey, moves, index-aggregates,
                      wide-ranks, conditional-writes), and not the scene of
                      trees that keep flat records unless --flat-records
                      asks for it, so that most cases go to their end. Not
                      with --workloads
  --shrink-seconds N  how long the shrinking of a stream the engines differ
                      on may take (default: 300)
  --no-shrink         leave a stream the engines differ on as it is

With --over-a-store a case is a function as well of --opens-every,
--hand-overs-every, --hand-overs-inside, --looks-every, --seldom-refused,
--no-indexed-scene and --no-first-touch-scene.
A case is a function of its seed and of --grove-version, --workloads,
--max-ops, --keep-the-drop-contract, --no-put-contract, --no-scenes,
--no-plain-delete-scene and --no-undo-scopes, and, where it took the scene
of trees that keep flat records, of --under-record-keys, so `case` takes
them as the run had them. A case of fuzz that took that scene is the case of
its seed with --flat-records. A case
keeps the contract of a put unless --no-put-contract is given: an operation
that would break it, as the reference's grove stands before it, is left out
on both engines and counted. fuzz and case exit with 1 when the
engines differ at a step or in a stored record that is of no named open
difference, and with 0 when the run was made and found no such difference:
also where a case ended at an answer of a named open difference, which the
last line then says. fuzz exits with 1 as well, after all its cases, when a
case ended where the copy of the reference could not be told what left with
an element: the last line names the first such case. With --over-a-store
fuzz and case exit with 1 as well when the writer tried the open of its
store behind no commit of the run, unless a rule is taken out of it with
that trial left out. seeded exits with 0
when the defect was found in time
and with 1 when it was not. With --plant, seeded exits with 0 only when the
engines differed within the duration and the comparison of that case with
the rule in finds no divergence, is not cut short and goes past the step at
which they differed. A command that could not be run exits with 2.
";

/// The defect `seeded` plants unless another is named: one byte too many
/// for a write that adds 71 bytes. Of the writes the streams make, about
/// one in 4,600 adds as many (40 of 185,138, over the 240 cases of one
/// run).
pub const SEEDED_FAULT: Fault = Fault::AddedByte { when_added: 71 };

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Command {
    Fuzz,
    Seeded,
    Case,
}

#[derive(Clone, Debug)]
struct Invocation {
    command: Command,
    settings: Settings,
    fault: Option<Fault>,
    /// Whether the candidate is LigninDB written through the writer that
    /// keeps nothing.
    keeps_nothing: bool,
    /// Whether the candidate is LigninDB written through the writer
    /// over a page store on a file.
    over_a_store: bool,
    /// The rule of that writer which is taken out of the candidate.
    plant: Option<String>,
}

fn parse(arguments: &[String]) -> Result<Invocation, String> {
    let mut arguments = arguments.iter();
    let command = match arguments.next().map(String::as_str) {
        Some("fuzz") => Command::Fuzz,
        Some("seeded") => Command::Seeded,
        Some("case") => Command::Case,
        Some(other) => return Err(format!("`{other}` is not a command")),
        None => return Err("no command given".to_string()),
    };
    let mut settings = Settings::default();
    let mut fault = None;
    let mut keeps_nothing = false;
    let mut over_a_store = false;
    let mut opens_every = None;
    let mut hand_overs_every = None;
    let mut hand_overs_inside = None;
    let mut looks_every = None;
    let mut seldom_refused = false;
    let mut indexed_scene = true;
    let mut first_touch_scene = true;
    let mut plant = None;
    let mut flat_records = None;
    let mut under_record_keys = false;
    let mut grove_version = None;
    let mut workloads: Option<String> = None;
    let mut shrink_time = None;
    let mut first_case = None;
    while let Some(option) = arguments.next() {
        let mut value = || {
            arguments
                .next()
                .cloned()
                .ok_or_else(|| format!("`{option}` needs a value"))
        };
        let number = |value: String| {
            let parsed = match value.strip_prefix("0x") {
                Some(hex) => u64::from_str_radix(hex, 16),
                None => value.parse::<u64>(),
            };
            parsed.map_err(|_| format!("`{value}` is not a number"))
        };
        match option.as_str() {
            "--seed" => settings.seed = number(value()?)?,
            "--duration" => settings.duration = Some(Duration::from_secs(number(value()?)?)),
            "--cases" => settings.cases = Some(number(value()?)?),
            "--first-case" => first_case = Some(number(value()?)?),
            "--jobs" => settings.jobs = number(value()?)?.max(1) as usize,
            "--scratch" => settings.scratch = PathBuf::from(value()?),
            "--grove-version" => grove_version = Some(number(value()?)?),
            "--workloads" => workloads = Some(value()?),
            "--max-ops" => settings.shape.max_ops_per_stream = number(value()?)?.max(1) as usize,
            "--keep-the-drop-contract" => settings.shape.keeps_the_drop_contract = true,
            "--no-put-contract" => settings.shape.keeps_the_put_contract = false,
            "--no-scenes" => settings.shape.scenes = 0,
            "--no-undo-scopes" => settings.shape.scoped = 0,
            "--no-indexed-scene" => indexed_scene = false,
            "--no-first-touch-scene" => first_touch_scene = false,
            "--flat-records" => flat_records = Some(true),
            "--no-flat-records" => flat_records = Some(false),
            "--under-record-keys" => under_record_keys = true,
            "--no-plain-delete-scene" => {
                let kinds = &mut settings.shape.scene_kinds;
                kinds.retain(|scene| *scene != Scene::PlainDelete);
            }
            "--stored-every" => {
                settings.stored = match number(value()?)? {
                    0 => Stored::AtTheEnd,
                    every => Stored::Every(every),
                }
            }
            "--fault" => fault = Some(value()?.parse::<Fault>()?),
            "--keeps-nothing" => keeps_nothing = true,
            "--over-a-store" => over_a_store = true,
            "--opens-every" => opens_every = Some(number(value()?)?),
            "--hand-overs-every" => hand_overs_every = Some(number(value()?)?),
            "--hand-overs-inside" => hand_overs_inside = Some(number(value()?)?),
            "--looks-every" => looks_every = Some(number(value()?)?),
            "--seldom-refused" => seldom_refused = true,
            "--plant" => plant = Some(value()?),
            "--shrink-seconds" => shrink_time = Some(Duration::from_secs(number(value()?)?)),
            "--no-shrink" => settings.shrink = None,
            other => return Err(format!("`{other}` is not an option")),
        }
    }
    if let (Some(budget), Some(time)) = (settings.shrink.as_mut(), shrink_time) {
        budget.time = time;
    }
    // fuzz gives the scene of trees that keep flat records to the cases
    // that draw it. A case by itself is the case of its seed as it was
    // before there was the scene, unless the scene is asked for.
    settings.shape.flat_under_record_keys = under_record_keys;
    settings.shape.flat_scenes = match (flat_records, command) {
        (Some(true), _) => settings.shape.flat_scenes_out_of,
        (Some(false), _) => 0,
        (None, Command::Fuzz) if seldom_refused => 0,
        (None, Command::Fuzz) => 1,
        (None, Command::Seeded | Command::Case) => 0,
    };
    if let Some(number) = grove_version {
        let number =
            u32::try_from(number).map_err(|_| format!("`{number}` is no grove version"))?;
        settings.shape = settings.shape.for_grove_version(number)?;
    }
    if seldom_refused && !over_a_store {
        return Err("`--seldom-refused` is an option with `--over-a-store`".to_string());
    }
    if !indexed_scene && !over_a_store {
        return Err("`--no-indexed-scene` is an option with `--over-a-store`".to_string());
    }
    if !first_touch_scene && !over_a_store {
        return Err("`--no-first-touch-scene` is an option with `--over-a-store`".to_string());
    }
    if seldom_refused && workloads.is_some() {
        return Err(
            "`--seldom-refused` and `--workloads` both name the workloads: give one of \
                    them"
                .to_string(),
        );
    }
    if seldom_refused {
        // The scene of trees that keep flat records is as it was asked
        // for above.
        let flat_scenes = settings.shape.flat_scenes;
        settings.shape = settings.shape.seldom_refused();
        settings.shape.flat_scenes = flat_scenes;
    }
    if let Some(names) = workloads {
        let names: Vec<&str> = names.split(',').collect();
        settings.shape = settings.shape.of_workloads(&names)?;
    }
    if over_a_store {
        // Every call on an indexed tree behind an open: a scene that
        // the cases of this candidate can take.
        if indexed_scene {
            settings.shape.scene_kinds.push(Scene::IndexedBehindOpens);
        }
        // A tree that keeps flat records, first touched behind an open:
        // another.
        if first_touch_scene {
            settings.shape.scene_kinds.push(Scene::FlatBehindAnOpen);
        }
        settings.shape.behind = Rates {
            opens: opens_every.unwrap_or(OPENS_EVERY),
            hand_overs: hand_overs_every.unwrap_or(HAND_OVERS_EVERY),
            inside: hand_overs_inside.unwrap_or(HAND_OVERS_INSIDE),
        };
        settings.shape.looks = looks_every.unwrap_or(LOOKS_EVERY);
    }
    let behind = [
        opens_every,
        hand_overs_every,
        hand_overs_inside,
        looks_every,
    ];
    match command {
        _ if !over_a_store && behind.iter().any(Option::is_some) => {
            return Err(
                "`--opens-every`, `--hand-overs-every`, `--hand-overs-inside` and \
                 `--looks-every` are options with `--over-a-store`"
                    .to_string(),
            );
        }
        Command::Fuzz if plant.is_some() => {
            return Err(
                "`--plant` is an option of seeded and case: fuzz compares the engines as they are"
                    .to_string(),
            );
        }
        _ if plant.is_some() && !over_a_store => {
            return Err("`--plant` is an option with `--over-a-store`".to_string());
        }
        _ if plant.is_some() && fault.is_some() => {
            return Err(
                "`--plant` and `--fault` name two candidates: give one of them".to_string(),
            );
        }
        Command::Seeded if over_a_store && plant.is_none() => {
            return Err(
                "`--over-a-store` is an option of fuzz and case, and of seeded with `--plant`"
                    .to_string(),
            );
        }
        _ if over_a_store && keeps_nothing => {
            return Err(
                "`--over-a-store` and `--keeps-nothing` name two candidates: give one of them"
                    .to_string(),
            );
        }
        Command::Case if over_a_store && fault.is_some() => {
            return Err(
                "`--over-a-store` and `--fault` name two candidates: give one of them".to_string(),
            );
        }
        Command::Fuzz if fault.is_some() => {
            return Err(
                "`--fault` is an option of seeded and case: fuzz compares the engines as they are"
                    .to_string(),
            );
        }
        Command::Seeded if keeps_nothing => {
            return Err("`--keeps-nothing` is an option of fuzz and case".to_string());
        }
        _ if under_record_keys && !keeps_nothing => {
            return Err(
                "`--under-record-keys` is an option of fuzz and case with `--keeps-nothing`"
                    .to_string(),
            );
        }
        Command::Case if keeps_nothing && fault.is_some() => {
            return Err(
                "`--keeps-nothing` and `--fault` name two candidates: give one of them".to_string(),
            );
        }
        Command::Seeded | Command::Case if settings.cases.is_some() => {
            return Err("`--cases` is an option of fuzz".to_string());
        }
        Command::Seeded | Command::Case if first_case.is_some() => {
            return Err("`--first-case` is an option of fuzz".to_string());
        }
        Command::Case if settings.duration.is_some() => {
            return Err("`--duration` is an option of fuzz and seeded".to_string());
        }
        Command::Fuzz | Command::Seeded
            if settings.cases.is_none() && settings.duration.is_none() =>
        {
            settings.duration = Some(Duration::from_secs(60));
        }
        _ => {}
    }
    settings.first = first_case.unwrap_or(0);
    // A rule that this build cannot take out, or that is none, is
    // refused here.
    if let Some(plant) = &plant {
        over_a_store_planting(plant)?;
    }
    Ok(Invocation {
        command,
        settings,
        fault,
        keeps_nothing,
        over_a_store,
        plant,
    })
}

/// Of how many commits of a case one draws a close and an open of the
/// candidate over a store on a file, unless `--opens-every` says
/// otherwise.
const OPENS_EVERY: u64 = 8;

/// Of how many commits to which that draw gave no open one draws a
/// hand-over of that candidate's commits, unless `--hand-overs-every`
/// says otherwise.
const HAND_OVERS_EVERY: u64 = 8;

/// The rate at which an operation of an open block draws a hand-over
/// of that candidate's commits behind it
/// ([`drawn_behind`](super::case::drawn_behind)), unless
/// `--hand-overs-inside` says otherwise: none.
const HAND_OVERS_INSIDE: u64 = 0;

/// The rate at which an operation behind an open that a case draws,
/// before the next commit, draws a look of the readers beside the
/// block, once the block has drawn one
/// ([`drawn_beside`](super::case::drawn_beside)), unless
/// `--looks-every` says otherwise.
const LOOKS_EVERY: u64 = 4;

/// What a report says of a candidate over a store on a file: what the
/// run did to its database behind the operations, what its writer
/// tried and refused, and how many cases ended at a refusal by a name
/// of the list.
fn behind_lines(tally: &Tally) -> Vec<String> {
    let done = &tally.behind;
    let inside: Vec<String> = (KINDS.iter().zip(done.hand_overs_inside))
        .map(|(kind, count)| format!("{kind} {count}"))
        .collect();
    let names = |counts: &[u64], reasons: &[lignindb::writer::Unlogged]| {
        let named = reasons.iter().zip(counts);
        let named: Vec<String> = named
            .map(|(reason, count)| format!("{reason:?} {count}"))
            .collect();
        named.join(", ")
    };
    vec![
        format!(
            "the candidate's database was closed and opened again {} times, {} of them with \
             commits in the log of its store, {} commits in all, which the opens made into \
             pages; {} opens that the cases drew were not made, a snapshot being open. RocksDB \
             was not closed: the candidate is held to a database that ran on",
            done.opens, done.opens_with_commits, done.commits_made, done.opens_passed_over
        ),
        format!(
            "a hand-over of the candidate's commits was asked for behind {} commits; inside an \
             open block, by the kind of the write before: {}; {} of those in a block with an \
             operation up to there that GroveDB commits by itself; {} hand-overs were the second \
             of their block to make pages; {} of all of them found no commit to make",
            done.hand_overs,
            inside.join(", "),
            done.hand_overs_met_beside,
            done.second_hand_overs,
            done.hand_overs_of_nothing
        ),
        format!(
            "cases that ended at the commit of a transaction over two hand-overs, which \
             RocksDB takes and the writer refuses by name: {}",
            tally.read_before_two_hand_overs
        ),
        format!(
            "the writer tried the open of its store behind {} commits",
            done.dry_runs
        ),
        format!(
            "the writer refused for its log, as it counted: {}",
            names(&done.unlogged, &lignindb::writer::Unlogged::ALL)
        ),
        format!(
            "cases that ended at an operation which RocksDB takes and the writer over a store \
             on a file refuses by a name of its list: {}",
            names(&done.refused, &REFUSED_ON_A_FILE)
        ),
        format!(
            "readers beside the candidate's open block that give no transaction looked {} \
             times, {} of them behind a rollback or an abandoning of the block, and in {} of \
             them a transaction that was begun before the block's read as well; {} opens were \
             quiet, the walk of what is stored behind them left to the end of their block, and \
             behind {} opens such a transaction was begun",
            done.readers.looks,
            done.readers.behind_a_rollback,
            done.readers.through_older,
            done.readers.quiet_opens,
            done.readers.older
        ),
    ]
}

/// The name of an engine in a report: the name of its type.
fn engine_name<E>() -> &'static str {
    let name = std::any::type_name::<E>();
    name.rsplit("::").next().unwrap_or(name)
}

/// The most memory this process has held, where the system says.
fn peak_memory_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|line| line.starts_with("VmHWM:"))?;
    let kilobytes: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kilobytes * 1024)
}

fn mebibytes(bytes: u64) -> String {
    format!("{:.1} MiB", bytes as f64 / f64::from(1 << 20))
}

fn seconds(duration: Duration) -> String {
    format!("{:.1} s", duration.as_secs_f64())
}

fn progress_line(progress: &Progress) -> String {
    let tally = &progress.tally;
    let rate = tally.steps as f64 / progress.elapsed.as_secs_f64().max(0.001);
    format!(
        "{}: {} cases, {} steps ({rate:.0} a second), {} operations failed alike, {} proofs, {} \
         comparisons of {} stored records, {} cases cut short",
        seconds(progress.elapsed),
        progress.cases,
        tally.steps,
        tally.failed,
        tally.proofs,
        tally.walks,
        tally.records,
        tally.cut_short,
    )
}

/// What a report says of the contract of a put: whether the cases kept it,
/// and how many operations it left out. Nothing where they kept it and it
/// left none out.
fn left_out_line(tally: &Tally, shape: &Shape) -> Option<String> {
    match (shape.keeps_the_put_contract, tally.left_out) {
        (true, 0) => None,
        (true, left_out) => Some(format!(
            "{left_out} operations left out, which would have broken the contract of a put"
        )),
        (false, _) => Some(
            "the cases do not keep the contract of a put (--no-put-contract): a write after an \
             element put over a tree that held elements fails the run"
                .to_string(),
        ),
    }
}

/// What a report says of the cases that ended because the copy of the
/// reference could not be kept: how many. Nothing where there was none.
fn broken_line(tally: &Tally) -> Option<String> {
    let broken = tally.broken;
    (broken > 0).then(|| {
        format!(
            "{broken} cases broken in the instrument: the copy of the reference could not be kept"
        )
    })
}

/// What a report says of the answers that the candidate was held to:
/// how many steps were judged by the reference's answer, how many by
/// the one answer of the reference and of its copy that has lost what
/// leaves with an element, and how many by the copy's alone, where the
/// reference answered otherwise or its own database had ended; with
/// the cases that kept such a copy and what making the copies took. A
/// run prints it whatever the counts are, so that no step judged by
/// the copy alone is taken for one judged by the reference.
fn judged_line(tally: &Tally) -> String {
    let judged = &tally.judged;
    format!(
        "steps judged against the reference: {}; against the reference and its copy without \
         what leaves with an element, which answered alike: {}; against that copy alone: {} \
         ({} cases kept a copy, {} operations made again for the copies, the reference's own \
         database ended in {} cases)",
        judged.against_the_reference,
        judged.against_both,
        judged.against_the_copy,
        tally.copies,
        tally.copied,
        tally.reference_ended
    )
}

/// What a report says of the steps that a rule which computes the
/// answer took for its open difference: how many of them the candidate
/// answered as the copy of the reference that the case keeps.
fn computed_line(tally: &Tally) -> String {
    format!(
        "steps that a rule which computes the answer took, answered as the kept copy: {}",
        tally.computed_alike
    )
}

/// The schedule on which what the engines store is compared, in the
/// words of a report, with the option that asks for it where there is
/// one. A run can compare more often than its schedule says: a scene can
/// ask for a comparison of its own.
fn cadence(stored: Stored) -> String {
    match stored {
        Stored::Never => "never".to_string(),
        Stored::AtTheEnd => "after the last operation (--stored-every 0)".to_string(),
        // An interval of 0 operations is run as one of 1.
        Stored::Every(0 | 1) => "after every operation that is not a read and after the last \
                                 (--stored-every 1)"
            .to_string(),
        Stored::Every(every) => format!(
            "after every {every} operations that are not reads and after the last \
             (--stored-every {every})"
        ),
    }
}

/// Writes out a stream that was shrunk: every operation it is left with,
/// and how the engines differ on it. Where what the first run of the
/// shrinking left of the stream did not show the divergence on the
/// shrinker's own schedule, that is said first, with the schedule on
/// which the stream was shrunk.
fn write_shrunk(out: &mut dyn Write, shrunk: &Shrunk, reference: &str, candidate: &str) {
    if !shrunk.reproduced {
        let _ = writeln!(
            out,
            "the divergence did not show when the case was run again. Nothing was shrunk."
        );
        return;
    }
    if let Some(own) = shrunk.not_at {
        let _ = writeln!(
            out,
            "run again as the run compared, the case showed the divergence. What that run left \
             of the stream did not show it with what the engines store compared {}: the stream \
             was shrunk with it compared {}, as the run compared it",
            cadence(own),
            cadence(shrunk.stored)
        );
    }
    let _ = writeln!(
        out,
        "shrunk to {} operations in {} runs and {}{}:",
        shrunk.case.ops.len(),
        shrunk.runs,
        seconds(shrunk.took),
        if shrunk.minimal {
            "; none of them can be left out"
        } else {
            "; the budget of the shrinking was reached"
        }
    );
    for (index, op) in shrunk.case.ops.iter().enumerate() {
        let _ = writeln!(out, "  {index}: {}", quoted(op));
        if let Some(said) = shrunk.case.behind(index).said() {
            let _ = writeln!(out, "     {said}");
        }
        for said in shrunk.case.beside(index).said() {
            let _ = writeln!(out, "     {said}");
        }
    }
    for line in shrunk.divergence.report(&shrunk.case, reference, candidate) {
        let _ = writeln!(out, "{line}");
    }
}

fn write_finding(
    out: &mut dyn Write,
    finding: &Finding,
    (reference, candidate): (&str, &str),
    over_a_store: bool,
) {
    let _ = writeln!(
        out,
        "DIVERGENCE after {}, in case {} of the run:",
        seconds(finding.after),
        finding.index
    );
    for line in finding.case.recipe() {
        let _ = writeln!(out, "  {line}");
    }
    for line in finding
        .divergence
        .report(&finding.case, reference, candidate)
    {
        let _ = writeln!(out, "{line}");
    }
    if let Some(shrunk) = &finding.shrunk {
        write_shrunk(out, shrunk, reference, candidate);
    }
    if let Some(why) = &finding.not_shrunk {
        let _ = writeln!(out, "the stream was not shrunk: {why}");
    }
    write_again(out, &finding.case, over_a_store);
}

/// How to run `case` again: with `over_a_store`, as a case of the
/// candidate over a store on a file.
fn write_again(out: &mut dyn Write, case: &Case, over_a_store: bool) {
    let _ = writeln!(
        out,
        "to run the case again: lignin-diff case --seed {:#x} (with the --grove-version, \
         --workloads, --max-ops, --keep-the-drop-contract, --no-put-contract, --no-scenes, \
         --no-plain-delete-scene, --no-undo-scopes, --stored-every, --fault and \
         --keeps-nothing of this run)",
        case.seed
    );
    if over_a_store {
        let _ = writeln!(
            out,
            "the case is one of the candidate over a store on a file: with --over-a-store and \
             the --opens-every, --hand-overs-every, --hand-overs-inside, --looks-every, \
             --seldom-refused, --no-indexed-scene, --no-first-touch-scene and --plant of this \
             run"
        );
    }
    if case.flat_scene.is_some() {
        let under = match case.flat_under_record_keys {
            true => " --under-record-keys",
            false => "",
        };
        let _ = writeln!(
            out,
            "the case took the scene of trees that keep flat records: with --flat-records{under}"
        );
    }
}

/// The most characters of an operation that a case cut short is written
/// with.
const OPERATION_CHARS: usize = 400;

/// A case that was cut short, written as a stop is: its number in the
/// run, how it was put together, the operation it ended at, and how to
/// run it again.
fn write_cut_short(out: &mut dyn Write, cut: &CutShort, over_a_store: bool) {
    let _ = writeln!(
        out,
        "CUT SHORT in case {} of the run, {}:",
        cut.index, cut.why
    );
    for line in cut.case.recipe() {
        let _ = writeln!(out, "  {line}");
    }
    if let Some(op) = cut.step.and_then(|step| cut.case.ops.get(step)) {
        let text: String = format!("{op:?}").chars().take(OPERATION_CHARS).collect();
        let _ = writeln!(out, "  operation: {text}");
    }
    write_again(out, &cut.case, over_a_store);
}

/// What a report says at the end of a run in which a case ended where
/// the rule of what leaves with an element could not tell what left
/// ([`Family::WrittenOverAndInto`]): how many such cases there were,
/// and the seed and the step of the first of `apart`, which lists them
/// in the order of the seeds. The copy of the reference judges nothing
/// from there on in such a case, and no case has to come to it, so the
/// run fails for it at its end. Nothing where there was none.
fn untold_line<T>(apart: &[(Family, u64, usize, T)]) -> Option<String> {
    let mut untold = apart
        .iter()
        .filter(|(family, ..)| *family == Family::WrittenOverAndInto);
    let (_, seed, step, _) = untold.next()?;
    let cases = untold.count() + 1;
    Some(format!(
        "{cases} cases ended where the copy of the reference could not be told what left with \
         an element, which fails the run: the first is seed {seed:#x}, step {step}"
    ))
}

/// How a fuzzing run ended.
struct Fuzzed {
    /// After how long the engines differed, where they did.
    differed: Option<Duration>,
    /// The case that the engines differed on, where they did, and the
    /// step of it at which they did.
    case: Option<(Case, usize)>,
    /// Whether the writer of the candidate was to try the open of its
    /// store behind its commits and no trial ran ([`untried_line`]).
    untried: bool,
    /// Whether a case ended where the rule of what leaves with an
    /// element could not tell what left ([`untold_line`]).
    untold: bool,
}

/// Fuzzes the two engines and says what came of it. Returns whether the
/// engines differed, and after how long, and whether the run fails at
/// its end for a case that the copy of the reference could not judge.
fn fuzz_and_report<A: StreamEngine, B: StreamEngine>(
    reference: &Side<A>,
    candidate: &Side<B>,
    settings: &Settings,
    out: &mut dyn Write,
) -> Result<Fuzzed, Error> {
    let versions: Vec<String> = settings
        .shape
        .grove_versions
        .iter()
        .map(|grove_version| grove_version.protocol_version.to_string())
        .collect();
    // Where the run does not start at the first case of its seed.
    let from = match settings.first {
        0 => String::new(),
        first => format!(", from case {first} on"),
    };
    let _ = writeln!(
        out,
        "{} against {}: seed {:#x}, {} at once, grove versions {}, {}{from}",
        reference.name(),
        candidate.name(),
        settings.seed,
        settings.jobs,
        versions.join(" "),
        match (settings.cases, settings.duration) {
            (Some(cases), _) => format!("{cases} cases"),
            (None, Some(duration)) => format!("for {}", seconds(duration)),
            (None, None) => "until they differ".to_string(),
        }
    );
    let summary = fuzz(reference, candidate, settings, &mut |progress| {
        let _ = writeln!(out, "  {}", progress_line(progress));
        let _ = out.flush();
    })?;
    if let Some(line) = left_out_line(&summary.progress.tally, &settings.shape) {
        let _ = writeln!(out, "  {line}");
    }
    for line in summary.progress.tally.families.lines() {
        let _ = writeln!(out, "  {line}");
    }
    for line in summary.progress.tally.flat.lines() {
        let _ = writeln!(out, "  {line}");
    }
    let _ = writeln!(out, "  {}", summary.progress.tally.flat_over.line());
    if let Some(line) = summary.progress.tally.closes.line() {
        let _ = writeln!(out, "  {line}");
    }
    for (family, seed, step, check) in &summary.apart {
        let check = check.map(|check| {
            let said = check.said();
            format!("; the reference's own check with that write in its block {said}")
        });
        let check = check.unwrap_or_default();
        let name = family.name();
        let shape = &settings.shape;
        let flat = flat_scene::draw(*seed, shape.flat_scenes, shape.flat_scenes_out_of);
        let with = match (flat, shape.flat_under_record_keys) {
            (Some(_), true) => " with --flat-records --under-record-keys",
            (Some(_), false) => " with --flat-records",
            (None, _) => "",
        };
        let _ = writeln!(out, "  {name}: seed {seed:#x}{with}, step {step}{check}");
    }
    let tally = &summary.progress.tally;
    let _ = writeln!(
        out,
        "  of the cases: {} clean (met no named open difference and were compared to their \
         end), {} ended at an answer of one, {} with something of one passed over",
        tally.clean, tally.ended, tally.passed
    );
    if candidate.keeps_nothing() {
        let ended = tally.families.answers_of(Family::ChildBesideAChildTree);
        let cases = summary.progress.cases;
        let share = 100.0 * ended as f64 / cases.max(1) as f64;
        let _ = writeln!(
            out,
            "  of the cases of the writer that keeps nothing: {ended} of {cases} ended at its \
             refusal of a child beside a child tree that holds an element, grove versions 1 to \
             3 ({share:.1} in a hundred)"
        );
    }
    if candidate.sets_the_size() {
        let ended = tally.read_before_two_hand_overs;
        let cases = summary.progress.cases;
        let _ = writeln!(
            out,
            "  of the cases of the writer that keeps nothing: {ended} of {cases} ended at its \
             refusal of a commit whose transaction read before the last two hand-overs, which \
             RocksDB takes; an open difference only where the run sets the size of a hand-over"
        );
    }
    if candidate.keeps_nothing() {
        let [moved, above, behind] = tally.with_no_host;
        let cases = summary.progress.cases;
        let _ = writeln!(
            out,
            "  of the cases of the writer that keeps nothing: of {cases}, {moved} ended at its \
             refusal of a move that would leave a Merk which no element hosts under another \
             prefix, {above} at its refusal of a drop or a clear of a tree above such a Merk \
             before a hand-over, {behind} at its refusal of a node written into such a Merk \
             behind its hand-over, each of which RocksDB takes"
        );
    }
    if candidate.is_on_a_file() {
        for line in behind_lines(tally) {
            let _ = writeln!(out, "  {line}");
        }
    }
    let [nothing, places, failed] = tally.reference_checks;
    if nothing + places + failed > 0 {
        let _ = writeln!(
            out,
            "  the reference's own check with a write that it alone took in its block: \
             {nothing} found nothing, {places} reported places, {failed} failed"
        );
    }
    if let Some(line) = broken_line(tally) {
        let _ = writeln!(out, "  {line}");
    }
    let _ = writeln!(out, "  {}", judged_line(tally));
    let _ = writeln!(out, "  {}", computed_line(tally));
    let _ = writeln!(out, "  {}", progress_line(&summary.progress));
    if let Some(why) = &summary.first_cut_short {
        let _ = writeln!(out, "  the first case cut short: {why}");
    }
    for cut in &summary.cut_short {
        write_cut_short(out, cut, candidate.is_on_a_file());
    }
    let _ = writeln!(
        out,
        "  the databases held at most {} on disk{}",
        mebibytes(summary.progress.scratch_bytes),
        peak_memory_bytes().map_or(String::new(), |bytes| format!(
            ", the process at most {} of memory",
            mebibytes(bytes)
        ))
    );
    let differed = match &summary.finding {
        Some(finding) => {
            let names = (reference.name(), candidate.name());
            write_finding(out, finding, names, candidate.is_on_a_file());
            Some(finding.after)
        }
        None if summary.progress.tally.families.answer_differences() == 0 => {
            let _ = writeln!(out, "the engines answered the same");
            None
        }
        None => {
            let _ = writeln!(
                out,
                "the engines answered the same but for the answers of the open differences \
                 counted above"
            );
            None
        }
    };
    let untold = untold_line(&summary.apart);
    if let Some(line) = &untold {
        let _ = writeln!(out, "{line}");
    }
    let untried = untried_line(tally, candidate);
    if let Some(line) = &untried {
        let _ = writeln!(out, "{line}");
    }
    Ok(Fuzzed {
        differed,
        case: (summary.finding.as_ref())
            .map(|finding| (finding.case.clone(), finding.divergence.step)),
        untried: untried.is_some(),
        untold: untold.is_some(),
    })
}

/// When the engines differed, where that was within the duration of
/// the run: what a run found behind its deadline, `seeded` did not find
/// in time.
fn in_time(differed: Option<Duration>, duration: Option<Duration>) -> Option<Duration> {
    differed.filter(|after| duration.is_none_or(|limit| *after <= limit))
}

/// Whether `run`, the comparison of a case on the writer as it is,
/// shows that a rule taken out of the writer made the engines differ at
/// `step` of that case: it found no divergence, was not cut short or
/// interrupted, and went past that step ([`went_past`]). What the
/// comparison passes over in any run, it passes over here.
fn compared_past(run: &Run, step: usize) -> bool {
    let clean = run.divergence.is_none() && run.cut_short.is_none() && !run.interrupted;
    let ended = run.ended_at.is_some() || run.tally.ended_at_a_refusal();
    clean && went_past(run.last_ran, ended, step)
}

/// Whether a run went past `step`: the last operation that both engines
/// were given is behind it, or is the one at it where the case did not
/// end there (`ended`: at a named open difference or at a refusal by
/// name).
fn went_past(last_ran: Option<usize>, ended: bool, step: usize) -> bool {
    last_ran.is_some_and(|last| last > step || (last == step && !ended))
}

/// The line of a run in which the writer of the candidate was to try
/// the open of its store behind its commits and no trial ran: the run
/// fails for it.
fn untried_line<E: StreamEngine>(tally: &Tally, candidate: &Side<E>) -> Option<String> {
    tally.ran_no_trial(candidate).then(|| {
        "the writer tried the open of its store behind no commit of this run, which is what \
         shows a store that an open would make otherwise: the run fails"
            .to_string()
    })
}

/// Runs the case of the seed of `settings` once and says what came of it.
/// Returns whether the engines differed.
fn case_and_report<A: StreamEngine, B: StreamEngine>(
    reference: &Side<A>,
    candidate: &Side<B>,
    settings: &Settings,
    out: &mut dyn Write,
) -> Result<bool, Error> {
    let case = Case::generate(settings.seed, &settings.shape);
    let _ = writeln!(out, "{} against {}:", reference.name(), candidate.name());
    for line in case.recipe() {
        let _ = writeln!(out, "  {line}");
    }
    // A stream that cannot be shrunk is still one the engines differ on.
    let (ran, shrunk) = on_a_deep_stack(|| {
        let ran = run(
            &case,
            reference,
            candidate,
            &settings.scratch,
            settings.stored,
            &|| false,
        )?;
        let shrunk = match (&ran.divergence, settings.shrink) {
            (Some(divergence), Some(budget)) => Some(shrink(
                &case,
                divergence,
                reference,
                candidate,
                &settings.scratch,
                settings.stored,
                budget,
            )),
            _ => None,
        };
        Ok::<_, Error>((ran, shrunk))
    })?;
    let tally = ran.tally;
    let _ = writeln!(
        out,
        "  {} steps, {} operations failed alike, {} proofs, {} comparisons of {} stored records",
        tally.steps, tally.failed, tally.proofs, tally.walks, tally.records
    );
    if let Some(line) = left_out_line(&tally, &settings.shape) {
        let _ = writeln!(out, "  {line}");
    }
    if let Some(line) = broken_line(&tally) {
        let _ = writeln!(out, "  {line}");
    }
    let _ = writeln!(out, "  {}", judged_line(&tally));
    let _ = writeln!(out, "  {}", computed_line(&tally));
    if let Some(why) = ran.cut_short {
        let _ = writeln!(out, "  cut short {why}");
    }
    for line in tally.families.lines() {
        let _ = writeln!(out, "  {line}");
    }
    for line in tally.flat.lines() {
        let _ = writeln!(out, "  {line}");
    }
    if !tally.flat_over.is_empty() {
        let _ = writeln!(out, "  {}", tally.flat_over.line());
    }
    if let Some(line) = tally.closes.line() {
        let _ = writeln!(out, "  {line}");
    }
    if let Some(family) = ran.ended_at {
        let step = ran.ended_with.as_ref().map_or(0, |ended| ended.step);
        let _ = writeln!(
            out,
            "  the case ended at step {step}, at an answer of the open difference: {}",
            family.name()
        );
    }
    let over = tally.read_before_two_hand_overs > 0;
    if over {
        let _ = writeln!(
            out,
            "  the case ended at step {}, at the commit of a transaction that read before the \
             last two hand-overs, which RocksDB takes and the writer that keeps nothing refuses: \
             an open difference only where the run sets the size of a hand-over",
            tally.steps.saturating_sub(1)
        );
    }
    if tally.with_no_host != [0; 3] {
        let _ = writeln!(
            out,
            "  the case ended at step {}, at an operation that RocksDB takes and the writer that \
             keeps nothing refuses for a Merk that no element hosts: an open difference of that \
             writer",
            tally.steps.saturating_sub(1)
        );
    }
    if candidate.is_on_a_file() {
        for line in behind_lines(&tally) {
            let _ = writeln!(out, "  {line}");
        }
    }
    if let Some(check) = ran.reference_check {
        let _ = writeln!(
            out,
            "  the reference's own check with that write in its block {}",
            check.said()
        );
    }
    let passed_over = [
        (Family::KeptRecordsCost, "cost", &ran.passed_costs),
        (
            Family::RefusedBelowPlainDelete,
            "refusal",
            &ran.passed_refusals,
        ),
        (
            Family::PastTheLastKey,
            "read",
            &ran.passed_past_the_last_key,
        ),
        (Family::DumpedBesideNodes, "dump", &ran.passed_dumps),
    ];
    for (family, what, steps) in passed_over {
        for passed in steps {
            let _ = writeln!(
                out,
                "  the {what} at step {} was passed over, an answer of the open difference: {}",
                passed.step,
                family.name()
            );
            for line in passed.report(&case, reference.name(), candidate.name()) {
                let _ = writeln!(out, "    {line}");
            }
        }
    }
    let passed_reads = ran.tally.families.answers_of(Family::BelowPlainDelete) > 0;
    if passed_reads {
        let _ = writeln!(
            out,
            "  reads that the engines answered differently were passed over, answers of the \
             open difference: {}",
            Family::BelowPlainDelete.name()
        );
    }
    let passed = passed_reads
        || !ran.passed_costs.is_empty()
        || !ran.passed_refusals.is_empty()
        || !ran.passed_past_the_last_key.is_empty()
        || !ran.passed_dumps.is_empty();
    let refused = (REFUSED_ON_A_FILE.iter().zip(tally.behind.refused))
        .find(|(_, cases)| *cases > 0)
        .map(|(reason, _)| reason);
    if let Some(reason) = refused {
        let _ = writeln!(
            out,
            "  the case ended at step {}, at an operation that RocksDB takes and the writer \
             over a store on a file refuses by a name of its list ({reason:?})",
            ran.last_ran.unwrap_or(0)
        );
    }
    let Some(divergence) = ran.divergence else {
        let _ = match (ran.ended_at.is_some() || over || refused.is_some(), passed) {
            (false, true) => writeln!(
                out,
                "the engines answered the same but for the answers that were passed over"
            ),
            (false, false) => writeln!(out, "the engines answered the same"),
            (true, true) => writeln!(
                out,
                "the engines answered the same up to that answer but for the answers that were \
                 passed over, and the case was not run further"
            ),
            (true, false) => writeln!(
                out,
                "the engines answered the same up to that answer, and the case was not run further"
            ),
        };
        let untried = untried_line(&tally, candidate);
        if let Some(line) = &untried {
            let _ = writeln!(out, "{line}");
        }
        return Ok(untried.is_some());
    };
    for line in divergence.report(&case, reference.name(), candidate.name()) {
        let _ = writeln!(out, "{line}");
    }
    match shrunk {
        Some(Ok(shrunk)) => write_shrunk(out, &shrunk, reference.name(), candidate.name()),
        Some(Err(error)) => {
            let _ = writeln!(out, "the stream was not shrunk: {error}");
        }
        None => {}
    }
    Ok(true)
}

fn execute(invocation: &Invocation, out: &mut dyn Write) -> Result<u8, Error> {
    let Invocation {
        command,
        settings,
        fault,
        keeps_nothing,
        over_a_store: on_a_file,
        plant,
    } = invocation;
    let reference = Side::<Reference>::of(engine_name::<Reference>());
    // How many values that a batch stated over a node which hosts a Merk
    // the writer took to be met by a commit since the read of the batch,
    // over the cases of the run.
    let met = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let candidate = match (keeps_nothing, on_a_file) {
        (true, _) => {
            let met = std::sync::Arc::clone(&met);
            keeping_nothing().seen_at_the_end_by(move |db| {
                use std::sync::atomic::Ordering::Relaxed;
                if let Some(counts) = db.engine().unkept_counts() {
                    met.fetch_add(counts.stated_over_hosts.load(Relaxed), Relaxed);
                }
            })
        }
        (false, true) => match plant {
            Some(plant) => over_a_store_planting(plant).map_err(Error::Refused)?,
            None => over_a_store(),
        },
        (false, false) => Side::<Candidate>::of(engine_name::<Candidate>()),
    };
    match command {
        Command::Fuzz => {
            let fuzzed = fuzz_and_report(&reference, &candidate, settings, out)?;
            if *keeps_nothing {
                let (at, tried) = super::engines::hand_overs();
                let at = match at {
                    Some(at) => {
                        format!("{at} bytes of groups ({})", super::engines::HAND_OVER_AT)
                    }
                    None => format!("{} bytes of groups", super::engines::HANDS_OVER_AT),
                };
                let tried = match tried {
                    true => "a hand-over was tried behind every commit between".to_string(),
                    false => format!(
                        "no hand-over was tried between ({})",
                        super::engines::HAND_OVERS_ALONE
                    ),
                };
                let _ = writeln!(out, "the writer handed its commits over at {at}; {tried}");
                let met = met.load(std::sync::atomic::Ordering::Relaxed);
                let _ = writeln!(
                    out,
                    "the writer took {met} values stated over a node that hosts a Merk to be met \
                     by a commit since the read of their batch"
                );
            }
            Ok(u8::from(
                fuzzed.differed.is_some() || fuzzed.untold || fuzzed.untried,
            ))
        }
        Command::Case => {
            let differed = match fault {
                Some(fault) => case_and_report(&reference, &StandIn::side(*fault), settings, out)?,
                None => case_and_report(&reference, &candidate, settings, out)?,
            };
            Ok(u8::from(differed))
        }
        Command::Seeded if plant.is_some() => {
            let plant = plant.as_deref().unwrap_or_default();
            let found = fuzz_and_report(&reference, &candidate, settings, out)?;
            let within = settings.duration.map_or(String::new(), |duration| {
                format!(" within {}", seconds(duration))
            });
            let found = in_time(found.differed, settings.duration).zip(found.case);
            let Some((after, (case, step))) = found else {
                let _ = writeln!(
                    out,
                    "the rule {plant} that was taken out of the writer was NOT found \
                     missing{within}"
                );
                return Ok(1);
            };
            // The same case on the writer as it is, with the writer's
            // settings of this run: a case whose comparison with every
            // rule in does not go past that step, finds a divergence or
            // is cut short shows nothing of the rule that was taken out.
            let (at, tried) = hand_overs();
            let as_it_is = over_a_store_handing_over(at, tried);
            let with_the_rule = on_a_deep_stack(|| {
                let (scratch, stored) = (&settings.scratch, settings.stored);
                run(&case, &reference, &as_it_is, scratch, stored, &|| false)
            })?;
            Ok(match compared_past(&with_the_rule, step) {
                true => {
                    let _ = writeln!(
                        out,
                        "the rule {plant} that was taken out of the writer was found missing \
                         after {}: with the rule in, the comparison of that case goes past \
                         step {step} and finds no divergence",
                        seconds(after)
                    );
                    0
                }
                false => {
                    let _ = writeln!(
                        out,
                        "the rule {plant} that was taken out of the writer was NOT found \
                         missing: with the rule in, the comparison of that case finds a \
                         divergence, is cut short or does not go past step {step}"
                    );
                    1
                }
            })
        }
        Command::Seeded => {
            let fault = fault.unwrap_or(SEEDED_FAULT);
            let found = fuzz_and_report(&reference, &StandIn::side(fault), settings, out)?;
            let found = in_time(found.differed, settings.duration);
            let within = settings.duration.map_or(String::new(), |duration| {
                format!(" within {}", seconds(duration))
            });
            Ok(match found {
                Some(after) => {
                    let _ = writeln!(
                        out,
                        "the planted fault {fault} was found after {}",
                        seconds(after)
                    );
                    0
                }
                None => {
                    let _ = writeln!(out, "the planted fault {fault} was NOT found{within}");
                    1
                }
            })
        }
    }
}

/// Runs the command and returns its exit code: 0 and 1 as [`USAGE`] says,
/// 2 for a command that could not run.
pub fn run_command(arguments: &[String], out: &mut dyn Write) -> u8 {
    let invocation = match parse(arguments) {
        Ok(invocation) => invocation,
        Err(error) => {
            let _ = writeln!(out, "error: {error}\n\n{USAGE}");
            return 2;
        }
    };
    match execute(&invocation, out) {
        Ok(code) => code,
        Err(error) => {
            let _ = writeln!(out, "error: {error}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use grovedb_version::version::GroveVersion;

    use super::*;
    use crate::{
        diff::{
            engines::OFTEN_REFUSED_ON_A_FILE,
            fuzz::STORED_EVERY,
            pair::testing::{rocksdb, scratch, stand_in_that_opens},
            shrink::Budget,
            Divergence, Judged, Part, Tally,
        },
        workload::Op,
    };

    fn arguments(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_string).collect()
    }

    fn ran(line: &str, scratch: &std::path::Path) -> (u8, String) {
        let mut out = Vec::new();
        let line = format!("{line} --scratch {}", scratch.display());
        let code = run_command(&arguments(&line), &mut out);
        let text = String::from_utf8(out).expect("text");
        println!("{text}");
        (code, text)
    }

    #[test]
    fn the_options_are_parsed() {
        let invocation = parse(&arguments(
            "fuzz --seed 0x10 --duration 5 --jobs 0 --scratch /scratch --grove-version 3 \
             --max-ops 0 --stored-every 0 --no-shrink",
        ))
        .expect("an invocation");
        assert_eq!(invocation.command, Command::Fuzz);
        let settings = invocation.settings;
        assert_eq!(settings.seed, 16);
        assert_eq!(settings.duration, Some(Duration::from_secs(5)));
        assert_eq!(settings.cases, None);
        assert_eq!(settings.jobs, 1);
        assert_eq!(settings.scratch, PathBuf::from("/scratch"));
        assert_eq!(settings.shape.grove_versions.len(), 1);
        assert_eq!(settings.shape.grove_versions[0].protocol_version, 3);
        assert_eq!(settings.shape.max_ops_per_stream, 1);
        assert_eq!(settings.stored, Stored::AtTheEnd);
        assert_eq!(settings.shrink, None);
        assert_eq!(invocation.fault, None);

        let cases = parse(&arguments("fuzz --cases 7 --stored-every 4")).expect("an invocation");
        assert_eq!(
            (cases.settings.cases, cases.settings.duration),
            (Some(7), None)
        );
        assert_eq!(cases.settings.stored, Stored::Every(4));
        assert_eq!(cases.settings.shrink, Some(Budget::default()));
        assert_eq!(cases.settings.first, 0);
        let taken_up = parse(&arguments("fuzz --cases 7 --first-case 3")).expect("an invocation");
        assert_eq!(
            (taken_up.settings.first, taken_up.settings.cases),
            (3, Some(7))
        );
        let patient = parse(&arguments("fuzz --shrink-seconds 7")).expect("an invocation");
        assert_eq!(
            patient.settings.shrink,
            Some(Budget {
                time: Duration::from_secs(7),
                ..Budget::default()
            })
        );
        let neither =
            parse(&arguments("fuzz --shrink-seconds 7 --no-shrink")).expect("an invocation");
        assert_eq!(neither.settings.shrink, None);

        let aimed =
            parse(&arguments("fuzz --workloads indexed-writes,wide-ranks")).expect("an invocation");
        assert_eq!(
            aimed.settings.shape.workloads,
            ["indexed-writes", "wide-ranks"]
        );
        let unknown = parse(&arguments("case --workloads none-such")).map(|_| ());
        assert_eq!(unknown, Err("there is no workload `none-such`".to_string()));
        // The workloads are named beside the rounds under a key of a
        // record, in a run and in the case of a run.
        let both = "fuzz --keeps-nothing --under-record-keys --workloads wide-ranks,conversions";
        let both = parse(&arguments(both)).expect("an invocation");
        assert!(both.keeps_nothing && both.settings.shape.flat_under_record_keys);
        assert_eq!(both.settings.shape.workloads, ["wide-ranks", "conversions"]);
        let again = "case --seed 9 --workloads wide-ranks --flat-records --under-record-keys \
                     --keeps-nothing";
        let again = parse(&arguments(again)).expect("an invocation");
        let case = Case::generate(again.settings.seed, &again.settings.shape);
        assert!(case.flat_scene.is_some() && case.flat_under_record_keys);
        let scenes = usize::from(case.scene.is_some()) + 1;
        let of_workloads = &case.sources[..case.sources.len() - scenes];
        assert!(!of_workloads.is_empty());
        assert!(of_workloads
            .iter()
            .all(|source| source.workload == "wide-ranks"));

        let fuzz = parse(&arguments("fuzz")).expect("an invocation");
        assert_eq!(fuzz.settings.duration, Some(Duration::from_secs(60)));
        assert!(fuzz.settings.shape.workloads.is_empty());
        assert_eq!(fuzz.settings.stored, Stored::Every(STORED_EVERY));
        let seeded = parse(&arguments("seeded --fault loaded-byte:9")).expect("an invocation");
        assert_eq!(seeded.command, Command::Seeded);
        assert_eq!(seeded.settings.duration, Some(Duration::from_secs(60)));
        assert_eq!(seeded.fault, Some(Fault::LoadedByte { when_loaded: 9 }));
        let case = parse(&arguments("case --seed 9")).expect("an invocation");
        assert_eq!(case.command, Command::Case);
        assert_eq!((case.settings.seed, case.settings.duration), (9, None));
        // The contract of a put is kept unless it is turned off.
        assert!(case.settings.shape.keeps_the_put_contract);
        assert!(fuzz.settings.shape.keeps_the_put_contract);
        let exploring = parse(&arguments("fuzz --no-put-contract")).expect("an invocation");
        assert!(!exploring.settings.shape.keeps_the_put_contract);
        let again = parse(&arguments("case --seed 9 --no-put-contract")).expect("an invocation");
        assert!(!again.settings.shape.keeps_the_put_contract);
        // The rounds under a key of a record are taken with the writer
        // that keeps nothing, where they are asked for.
        assert!(!fuzz.settings.shape.flat_under_record_keys);
        let kept = parse(&arguments("fuzz --keeps-nothing")).expect("an invocation");
        assert!(!kept.settings.shape.flat_under_record_keys);
        let under =
            parse(&arguments("fuzz --keeps-nothing --under-record-keys")).expect("an invocation");
        assert!(under.keeps_nothing && under.settings.shape.flat_under_record_keys);
        let again = "case --seed 9 --flat-records --under-record-keys --keeps-nothing";
        let again = parse(&arguments(again)).expect("an invocation");
        assert!(again.settings.shape.flat_under_record_keys);
        let shape = &again.settings.shape;
        assert_eq!(shape.flat_scenes, shape.flat_scenes_out_of);
        // Without the scene the switch is taken and changes no case.
        let alone = "case --seed 9 --under-record-keys --keeps-nothing";
        let alone = parse(&arguments(alone)).expect("an invocation");
        assert!(alone.settings.shape.flat_under_record_keys);
        assert_eq!(alone.settings.shape.flat_scenes, 0);
        let plain = parse(&arguments("case --seed 9 --keeps-nothing")).expect("an invocation");
        let with = Case::generate(alone.settings.seed, &alone.settings.shape);
        let without = Case::generate(plain.settings.seed, &plain.settings.shape);
        assert!(with.flat_scene.is_none() && !with.flat_under_record_keys);
        assert_eq!(with.ops, without.ops);
    }

    /// The candidate over a store on a file comes with what a case does
    /// behind its operations, at rates that the command line can set.
    /// A case that cannot take the scene of an indexed tree has the
    /// operations that its seed gives without the switch, in a shape
    /// that is the same otherwise.
    #[test]
    fn the_candidate_over_a_store_draws_what_is_done_behind_the_operations() {
        let plain = parse(&arguments("fuzz")).expect("an invocation");
        assert!(!plain.over_a_store && plain.settings.shape.behind.none());
        let over = parse(&arguments("fuzz --over-a-store")).expect("an invocation");
        assert!(over.over_a_store && !over.keeps_nothing);
        let rates = over.settings.shape.behind;
        assert_eq!(
            (rates.opens, rates.hand_overs),
            (OPENS_EVERY, HAND_OVERS_EVERY)
        );
        assert_eq!(rates.inside, HAND_OVERS_INSIDE);
        let told = "case --seed 9 --over-a-store --opens-every 1 --hand-overs-every 0 \
                    --hand-overs-inside 4";
        let told = parse(&arguments(told)).expect("an invocation");
        let rates = told.settings.shape.behind;
        assert_eq!((rates.opens, rates.hand_overs, rates.inside), (1, 0, 4));
        let case = Case::generate(told.settings.seed, &told.settings.shape);
        let commits = case.ops.iter().filter(|op| matches!(op, Op::Commit));
        let opens = case.behind.iter().filter(|behind| behind.opens());
        let (commits, opens) = (commits.count(), opens.count());
        assert!(commits > 0);
        assert_eq!(opens, commits);
        let without = parse(&arguments("case --seed 9")).expect("an invocation");
        let as_it_was = Case::generate(without.settings.seed, &without.settings.shape);
        assert!(as_it_was.behind.is_empty());
        for seed in 0..32 {
            let over = format!(
                "case --seed {seed} --over-a-store --no-indexed-scene --no-first-touch-scene"
            );
            let over = parse(&arguments(&over)).expect("an invocation");
            let plain = parse(&arguments(&format!("case --seed {seed}"))).expect("an invocation");
            let over = Case::generate(seed, &over.settings.shape);
            let plain = Case::generate(seed, &plain.settings.shape);
            assert_eq!(over.ops, plain.ops, "seed {seed}");
            assert_eq!(over.behind.len(), over.ops.len(), "seed {seed}");
        }
        // The shape that seldom comes to a refusal by name has every
        // workload but those of the list.
        let seldom =
            parse(&arguments("fuzz --over-a-store --seldom-refused")).expect("an invocation");
        let names = &seldom.settings.shape.workloads;
        let suite = crate::workload::Workload::suite(crate::workload::Features::ALL);
        assert_eq!(names.len() + OFTEN_REFUSED_ON_A_FILE.len(), suite.len());
        for (often, _) in OFTEN_REFUSED_ON_A_FILE {
            assert!(!names.contains(&often), "{often}");
            assert!(
                suite.iter().any(|workload| workload.name() == often),
                "{often}"
            );
        }
        assert!(over.settings.shape.workloads.is_empty());
        // No case of that shape takes the scene of trees that keep flat
        // records, unless the scene is asked for.
        assert_eq!(seldom.settings.shape.flat_scenes, 0);
        assert_eq!(over.settings.shape.flat_scenes, 1);
        // The scene of an indexed tree is one that the cases over a
        // store can take, unless the run leaves it out.
        let indexed = |shape: &Shape| shape.scene_kinds.contains(&Scene::IndexedBehindOpens);
        assert!(indexed(&over.settings.shape) && indexed(&seldom.settings.shape));
        let without =
            "fuzz --over-a-store --seldom-refused --no-indexed-scene --no-first-touch-scene";
        let without = parse(&arguments(without)).expect("an invocation");
        assert!(!indexed(&without.settings.shape));
        assert_eq!(without.settings.shape.scene_kinds, Scene::ALL);
        let alone = parse(&arguments("fuzz --no-indexed-scene"));
        let alone = alone
            .map(|_| ())
            .expect_err("an option of another candidate");
        assert_eq!(
            alone,
            "`--no-indexed-scene` is an option with `--over-a-store`"
        );
        let asked = "fuzz --over-a-store --seldom-refused --flat-records";
        let asked = parse(&arguments(asked)).expect("an invocation");
        let shape = &asked.settings.shape;
        assert_eq!(shape.flat_scenes, shape.flat_scenes_out_of);
        assert_eq!(Shape::default().seldom_refused().flat_scenes, 0);
    }

    /// A rule is taken out of the writer only in a build of the test kit
    /// with its feature `planted`, and only a rule of the list.
    #[test]
    fn a_rule_is_taken_out_of_the_writer_only_where_the_build_can() {
        let named = |rule: &str| {
            let line = format!("seeded --over-a-store --plant {rule}");
            parse(&arguments(&line)).map(|invocation| invocation.plant)
        };
        if cfg!(feature = "planted") {
            for rule in ["EntryLeftOut", "SaidOtherwiseToTheLog:Removal"] {
                assert_eq!(named(rule), Ok(Some(rule.to_string())));
            }
            for rule in [
                "NoSuchRule",
                "SaidOtherwiseToTheLog:Nothing",
                "StampIgnored",
            ] {
                let refused = named(rule).unwrap_err();
                let begins = format!("`{rule}` is no rule of the writer that a run takes out: ");
                assert!(refused.starts_with(&begins), "{refused}");
            }
        } else {
            assert_eq!(
                named("EntryLeftOut").unwrap_err(),
                "this build takes no rule out of the writer: `--plant EntryLeftOut` needs the \
                 test kit built with its feature `planted`"
            );
        }
    }

    #[test]
    fn a_report_of_the_candidate_over_a_store_says_every_count() {
        let mut tally = Tally {
            read_before_two_hand_overs: 2,
            ..Tally::default()
        };
        let done = &mut tally.behind;
        (done.opens, done.opens_with_commits, done.commits_made) = (3, 2, 7);
        done.opens_passed_over = 1;
        done.hand_overs = 4;
        done.hand_overs_inside = [1, 0, 0, 2, 0, 0];
        (done.hand_overs_met_beside, done.second_hand_overs) = (1, 2);
        done.hand_overs_of_nothing = 5;
        done.dry_runs = 11;
        done.unlogged = [6, 0, 1, 0, 0, 0];
        done.refused = [1, 0, 0, 0];
        (done.readers.looks, done.readers.behind_a_rollback) = (9, 2);
        (
            done.readers.through_older,
            done.readers.quiet_opens,
            done.readers.older,
        ) = (3, 4, 5);
        let lines = behind_lines(&tally);
        assert_eq!(lines.len(), 7);
        assert!(lines[6].starts_with(
            "readers beside the candidate's open block that give no transaction looked 9 \
             times, 2 of them behind a rollback or an abandoning of the block, and in 3 of them"
        ));
        assert!(lines[6].ends_with(
            "4 opens were quiet, the walk of what is stored behind them left to the end of \
             their block, and behind 5 opens such a transaction was begun"
        ));
        assert!(lines[0].starts_with(
            "the candidate's database was closed and opened again 3 times, 2 of them with \
             commits in the log of its store, 7 commits in all"
        ));
        assert!(lines[0].contains("1 opens that the cases drew were not made"));
        assert!(lines[0].ends_with("the candidate is held to a database that ran on"));
        let made = "a hand-over of the candidate's commits was asked for behind 4 commits";
        assert!(lines[1].starts_with(made));
        assert!(lines[1].contains(
            "Write 1, Batch 0, PartialBatch 0, FlagsBatch 2, FlagsPartialBatch 0, \
             FlagsHandoverBatch 0"
        ));
        assert!(lines[1].contains(
            "; 1 of those in a block with an operation up to there that GroveDB commits by itself; "
        ));
        assert!(lines[1].contains("2 hand-overs were the second of their block to make pages"));
        assert!(lines[1].ends_with("5 of all of them found no commit to make"));
        assert!(lines[2].ends_with("the writer refuses by name: 2"));
        assert_eq!(
            lines[3],
            "the writer tried the open of its store behind 11 commits"
        );
        assert!(
            lines[4].ends_with("Rows 6, Host 0, Unlinked 1, UnderNoTree 0, Unhosted 0, NoWay 0")
        );
        assert!(lines[5].ends_with("Rows 1, Unlinked 0, Unhosted 0, Host 0"));
    }

    #[test]
    fn a_command_line_that_makes_no_sense_is_refused() {
        for (line, error) in [
            ("", "no command given"),
            ("check", "`check` is not a command"),
            ("fuzz --quick", "`--quick` is not an option"),
            ("fuzz --seed", "`--seed` needs a value"),
            ("fuzz --seed x", "`x` is not a number"),
            ("fuzz --seed 0xzz", "`0xzz` is not a number"),
            ("fuzz --grove-version 99", "there is no grove version 99"),
            (
                "fuzz --grove-version 4294967296",
                "`4294967296` is no grove version",
            ),
            (
                "fuzz --fault panic:1",
                "`--fault` is an option of seeded and case: fuzz compares the engines as they are",
            ),
            (
                "fuzz --under-record-keys",
                "`--under-record-keys` is an option of fuzz and case with `--keeps-nothing`",
            ),
            (
                "case --seed 9 --flat-records --under-record-keys",
                "`--under-record-keys` is an option of fuzz and case with `--keeps-nothing`",
            ),
            (
                "seeded --under-record-keys",
                "`--under-record-keys` is an option of fuzz and case with `--keeps-nothing`",
            ),
            (
                "fuzz --opens-every 2",
                "`--opens-every`, `--hand-overs-every`, `--hand-overs-inside` and `--looks-every` \
                 are options with `--over-a-store`",
            ),
            (
                "case --keeps-nothing --hand-overs-inside 4",
                "`--opens-every`, `--hand-overs-every`, `--hand-overs-inside` and `--looks-every` \
                 are options with `--over-a-store`",
            ),
            (
                "seeded --over-a-store",
                "`--over-a-store` is an option of fuzz and case, and of seeded with `--plant`",
            ),
            (
                "fuzz --over-a-store --plant EntryLeftOut",
                "`--plant` is an option of seeded and case: fuzz compares the engines as they are",
            ),
            (
                "seeded --plant EntryLeftOut",
                "`--plant` is an option with `--over-a-store`",
            ),
            (
                "case --over-a-store --plant EntryLeftOut --fault panic:1",
                "`--plant` and `--fault` name two candidates: give one of them",
            ),
            (
                "fuzz --seldom-refused",
                "`--seldom-refused` is an option with `--over-a-store`",
            ),
            (
                "fuzz --over-a-store --seldom-refused --workloads moves",
                "`--seldom-refused` and `--workloads` both name the workloads: give one of them",
            ),
            (
                "fuzz --over-a-store --keeps-nothing",
                "`--over-a-store` and `--keeps-nothing` name two candidates: give one of them",
            ),
            (
                "case --over-a-store --fault panic:1",
                "`--over-a-store` and `--fault` name two candidates: give one of them",
            ),
            ("seeded --cases 3", "`--cases` is an option of fuzz"),
            ("case --cases 3", "`--cases` is an option of fuzz"),
            (
                "seeded --first-case 3",
                "`--first-case` is an option of fuzz",
            ),
            ("case --first-case 3", "`--first-case` is an option of fuzz"),
            (
                "seeded --first-case 0",
                "`--first-case` is an option of fuzz",
            ),
            ("case --first-case 0", "`--first-case` is an option of fuzz"),
            (
                "case --duration 3",
                "`--duration` is an option of fuzz and seeded",
            ),
            (
                "seeded --fault wrong",
                "`wrong` is not a fault: none, added-byte:N, loaded-byte:N, panic:N or \
                 unreclaimed are faults",
            ),
        ] {
            assert_eq!(parse(&arguments(line)).unwrap_err(), error, "{line}");
        }
        let mut out = Vec::new();
        assert_eq!(run_command(&arguments("check"), &mut out), 2);
        let text = String::from_utf8(out).expect("text");
        assert!(text.starts_with("error: `check` is not a command\n\nusage: lignin-diff"));
    }

    #[test]
    fn a_fuzzing_run_that_finds_nothing_exits_with_zero() {
        let scratch = scratch();
        let (code, text) = ran("fuzz --cases 3 --jobs 2 --max-ops 60", scratch.path());
        assert_eq!(code, 0, "{text}");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines[0],
            "RocksDbEngine against LigninEngine: seed 0x1, 2 at once, grove versions 1 2 3 4 5, 3 cases"
        );
        let [.., run, held, verdict] = lines[..] else {
            panic!("{text}")
        };
        assert!(run.contains(": 3 cases, ") && run.contains(" steps ("));
        assert!(run.ends_with(", 0 cases cut short"));
        assert!(held.starts_with("  the databases held at most "));
        assert_eq!(verdict, "the engines answered the same");

        // A run that is taken up says from which case on, and has the
        // cases it was given.
        let taken_up = "fuzz --cases 2 --first-case 3 --jobs 2 --max-ops 60";
        let (code, text) = ran(taken_up, scratch.path());
        assert_eq!(code, 0, "{text}");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines[0],
            "RocksDbEngine against LigninEngine: seed 0x1, 2 at once, grove versions 1 2 3 4 5, \
             2 cases, from case 3 on"
        );
        let [.., run, _, verdict] = lines[..] else {
            panic!("{text}")
        };
        assert!(run.contains(": 2 cases, "), "{run}");
        // Its two cases are others than the three above, and whether
        // one of them met an open difference is theirs.
        assert!(
            verdict.starts_with("the engines answered the same"),
            "{verdict}"
        );
    }

    #[test]
    fn a_planted_fault_that_is_found_is_reported_shrunk_and_exits_with_zero() {
        let scratch = scratch();
        let (code, text) = ran(
            "seeded --fault added-byte:0 --duration 600 --shrink-seconds 1000000 --jobs 2 \
             --max-ops 60",
            scratch.path(),
        );
        assert_eq!(code, 0, "{text}");
        assert!(text.contains("RocksDbEngine against StandIn with added-byte:0: seed 0x1"));
        assert!(text.contains("\nDIVERGENCE after "));
        assert!(text.contains(": the engines differ in cost\n"));
        assert!(text.contains("\nshrunk to "));
        assert!(text.contains("; none of them can be left out:\n  0: "));
        assert!(text.contains("\nto run the case again: lignin-diff case --seed 0x"));
        assert!(text.contains("\nthe planted fault added-byte:0 was found after "));

        // The case again, from the seed the run reported.
        let seed = text
            .split("lignin-diff case --seed ")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .expect("the seed of the case");
        let again = format!("case --seed {seed} --fault added-byte:0 --max-ops 60");
        let (code, case) = ran(&again, scratch.path());
        assert_eq!(code, 1, "{case}");
        assert!(case.starts_with("RocksDbEngine against StandIn with added-byte:0:\n  seed 0x"));
        assert!(case.contains(": the engines differ in cost\n"));
        assert!(case.contains("\nshrunk to "));
        let (code, unshrunk) = ran(&format!("{again} --no-shrink"), scratch.path());
        assert_eq!(code, 1);
        assert!(!unshrunk.contains("shrunk to"));
        // Without the fault the engines answer that case the same.
        let (code, clean) = ran(&format!("case --seed {seed} --max-ops 60"), scratch.path());
        assert_eq!(code, 0, "{clean}");
        assert!(clean.starts_with("RocksDbEngine against LigninEngine:\n  seed 0x"));
        assert!(clean.ends_with("the engines answered the same\n"));
    }

    #[test]
    fn a_planted_fault_that_is_not_found_exits_with_one() {
        let scratch = scratch();
        // No batch adds four thousand million bytes.
        let (code, text) = ran(
            "seeded --fault added-byte:4000000000 --duration 1 --jobs 1 --max-ops 40",
            scratch.path(),
        );
        assert_eq!(code, 1, "{text}");
        assert!(text.contains("the engines answered the same\n"));
        assert!(
            text.ends_with("the planted fault added-byte:4000000000 was NOT found within 1.0 s\n")
        );
    }

    /// What a run found behind its deadline, `seeded` did not find in
    /// time, with a planted defect as with a rule taken out.
    #[test]
    fn a_finding_behind_the_deadline_is_not_one_in_time() {
        let (limit, late) = (Duration::from_secs(60), Duration::from_millis(60_001));
        assert_eq!(in_time(Some(limit), Some(limit)), Some(limit));
        assert_eq!(in_time(Some(late), Some(limit)), None);
        assert_eq!(in_time(Some(late), None), Some(late));
        assert_eq!(in_time(None, Some(limit)), None);
    }

    /// A rule taken out of the writer is shown missing by a case only
    /// where the writer as it is goes past the step of the finding: a
    /// case that ends at that step or before it says nothing of what
    /// the rule holds behind it.
    #[test]
    fn a_case_on_the_writer_as_it_is_has_to_go_past_the_step_of_the_finding() {
        assert!(went_past(Some(5), false, 4) && went_past(Some(5), true, 4));
        assert!(went_past(Some(4), false, 4) && !went_past(Some(4), true, 4));
        assert!(!went_past(Some(3), false, 4) && !went_past(Some(3), true, 4));
        assert!(!went_past(None, false, 0));
    }

    #[test]
    fn a_run_that_cannot_start_exits_with_two() {
        let scratch = scratch();
        let missing = scratch.path().join("missing");
        for line in ["fuzz --cases 1", "case --seed 3", "seeded --duration 1"] {
            let (code, text) = ran(line, &missing);
            assert_eq!(code, 2, "{text}");
            assert!(
                text.contains("\nerror: ") && text.contains("missing"),
                "{text}"
            );
        }
    }

    #[test]
    fn a_case_the_candidate_panics_on_says_so() {
        let scratch = scratch();
        let (code, text) = ran(
            "case --seed 3 --fault panic:0 --max-ops 60 --stored-every 0 --no-undo-scopes",
            scratch.path(),
        );
        assert_eq!(code, 1, "{text}");
        assert!(text.contains(": the engines differ in panic\n"), "{text}");
        assert!(text.contains("  StandIn with panic:0: panicked: "));
    }

    fn cost_divergence() -> Divergence {
        Divergence {
            step: 0,
            parts: vec![Part::Cost],
            reference: vec!["cost 1".to_string()],
            candidate: vec!["cost 2".to_string()],
            family: None,
            at_no_operation: false,
        }
    }

    #[test]
    fn a_shrinking_that_does_not_reproduce_or_runs_out_says_so() {
        let mut shrunk = Shrunk {
            case: Case::of(0, GroveVersion::latest(), Vec::new()),
            divergence: cost_divergence(),
            runs: 1,
            took: Duration::from_millis(1500),
            reproduced: false,
            stored: Stored::Never,
            not_at: None,
            minimal: false,
        };
        let written = |shrunk: &Shrunk| {
            let mut out = Vec::new();
            write_shrunk(&mut out, shrunk, "one", "two");
            String::from_utf8(out).expect("text")
        };
        assert_eq!(
            written(&shrunk),
            "the divergence did not show when the case was run again. Nothing was shrunk.\n"
        );
        shrunk.reproduced = true;
        assert_eq!(
            written(&shrunk),
            "shrunk to 0 operations in 1 runs and 1.5 s; the budget of the shrinking was \
             reached:\nstep 0 of 0: the engines differ in cost\n  one: cost 1\n  two: cost 2\n"
        );
        // A stream that was shrunk as the run compared says so first.
        (shrunk.stored, shrunk.not_at) = (Stored::Every(32), Some(Stored::Every(1)));
        let said = written(&shrunk);
        let first = said.lines().next().expect("a line");
        assert_eq!(
            first,
            "run again as the run compared, the case showed the divergence. What that run left \
             of the stream did not show it with what the engines store compared after every \
             operation that is not a read and after the last (--stored-every 1): the stream was \
             shrunk with it compared after every 32 operations that are not reads and after the \
             last (--stored-every 32), as the run compared it"
        );
        assert!(said
            .lines()
            .nth(1)
            .expect("a line")
            .starts_with("shrunk to 0 operations"));
        assert_eq!(cadence(Stored::Never), "never");
        assert_eq!(
            cadence(Stored::AtTheEnd),
            "after the last operation (--stored-every 0)"
        );
        assert_eq!(cadence(Stored::Every(0)), cadence(Stored::Every(1)));
    }

    /// The engines differ on a stream whether or not it can be shrunk.
    #[test]
    fn a_stream_that_cannot_be_shrunk_is_reported_all_the_same() {
        let finding = Finding {
            index: 4,
            case: Case::of(9, GroveVersion::latest(), vec![Op::Commit]),
            divergence: cost_divergence(),
            after: Duration::from_secs(2),
            shrunk: None,
            not_shrunk: Some("no database any more".to_string()),
        };
        let mut out = Vec::new();
        write_finding(&mut out, &finding, ("one", "two"), true);
        let text = String::from_utf8(out).expect("text");
        assert!(text.ends_with(
            "--keeps-nothing of this run)\nthe case is one of the candidate over a store on a \
             file: with --over-a-store and the --opens-every, --hand-overs-every, \
             --hand-overs-inside, --looks-every, --seldom-refused, --no-indexed-scene, \
             --no-first-touch-scene and --plant of this run\n"
        ));
        let mut out = Vec::new();
        write_finding(&mut out, &finding, ("one", "two"), false);
        let text = String::from_utf8(out).expect("text");
        assert!(text.starts_with("DIVERGENCE after 2.0 s, in case 4 of the run:\n  seed 0x9, "));
        assert!(text.contains("\nthe stream was not shrunk: no database any more\n"));
        assert!(text.ends_with(
            "to run the case again: lignin-diff case --seed 0x9 (with the --grove-version, \
             --workloads, --max-ops, --keep-the-drop-contract, --no-put-contract, --no-scenes, \
             --no-plain-delete-scene, --no-undo-scopes, --stored-every, --fault and \
             --keeps-nothing of this run)\n"
        ));

        // The case command: a candidate that opens once, for the run that
        // shows the divergence, and not again for the shrinking.
        let scratch = scratch();
        let settings = Settings {
            seed: 3,
            scratch: scratch.path().to_path_buf(),
            ..Settings::default()
        };
        let once = stand_in_that_opens(1, Fault::AddedByte { when_added: 0 });
        let mut out = Vec::new();
        let differed = case_and_report(&rocksdb(), &once, &settings, &mut out).expect("the case");
        let text = String::from_utf8(out).expect("text");
        assert!(differed, "{text}");
        assert!(text.contains(": the engines differ in cost\n"), "{text}");
        assert!(
            text.ends_with("the stream was not shrunk: the engine failed opening a database of worn out: invalid input: no database any more\n"),
            "{text}"
        );
    }

    #[test]
    fn the_numbers_of_a_report_are_readable() {
        assert_eq!(engine_name::<Reference>(), "RocksDbEngine");
        assert_eq!(engine_name::<StandIn>(), "StandIn");
        assert_eq!(engine_name::<Candidate>(), "LigninEngine");
        assert_eq!(engine_name::<u8>(), "u8");
        assert_eq!(mebibytes(3 << 19), "1.5 MiB");
        assert_eq!(seconds(Duration::from_millis(2540)), "2.5 s");
        if cfg!(target_os = "linux") {
            assert!(peak_memory_bytes().expect("the system says") > 1 << 20);
        }
        let line = progress_line(&Progress {
            elapsed: Duration::from_secs(2),
            cases: 3,
            tally: Tally {
                steps: 400,
                failed: 5,
                proofs: 6,
                walks: 7,
                records: 8,
                cut_short: 9,
                families: crate::diff::Counts::default(),
                closes: crate::diff::close::Closes::default(),
                ..Tally::default()
            },
            scratch_bytes: 0,
        });
        assert_eq!(
            line,
            "2.0 s: 3 cases, 400 steps (200 a second), 5 operations failed alike, 6 proofs, 7 \
             comparisons of 8 stored records, 9 cases cut short"
        );
        // What a report says of the contract of a put.
        let kept = Shape::default();
        let mut left_out = Tally::default();
        assert_eq!(left_out_line(&left_out, &kept), None);
        left_out.left_out = 4;
        assert_eq!(
            left_out_line(&left_out, &kept).as_deref(),
            Some("4 operations left out, which would have broken the contract of a put")
        );
        let broken = Shape {
            keeps_the_put_contract: false,
            ..Shape::default()
        };
        let said = left_out_line(&Tally::default(), &broken).expect("a line");
        assert!(said.starts_with("the cases do not keep the contract of a put"));
        // What a report says of the answers that the candidate was held to.
        let judged = Tally {
            judged: Judged {
                against_the_reference: 900,
                against_both: 70,
                against_the_copy: 5,
            },
            copies: 3,
            copied: 1_200,
            reference_ended: 1,
            ..Tally::default()
        };
        assert_eq!(
            judged_line(&judged),
            "steps judged against the reference: 900; against the reference and its copy \
             without what leaves with an element, which answered alike: 70; against that copy \
             alone: 5 (3 cases kept a copy, 1200 operations made again for the copies, the \
             reference's own database ended in 1 cases)"
        );
        assert!(
            judged_line(&Tally::default()).starts_with("steps judged against the reference: 0;")
        );
        // What a report says of the cases that the copy could not judge.
        let moved = (Family::MovedFlatHost, 5_u64, 40_usize, ());
        let untold = |seed: u64, step: usize| (Family::WrittenOverAndInto, seed, step, ());
        assert_eq!(untold_line::<()>(&[]), None);
        assert_eq!(untold_line(&[moved]), None);
        assert_eq!(
            untold_line(&[moved, untold(0x1f, 7), untold(0x20, 3)]).as_deref(),
            Some(
                "2 cases ended where the copy of the reference could not be told what left \
                 with an element, which fails the run: the first is seed 0x1f, step 7"
            )
        );
        let computed = Tally {
            computed_alike: 12,
            ..Tally::default()
        };
        assert_eq!(
            computed_line(&computed),
            "steps that a rule which computes the answer took, answered as the kept copy: 12"
        );
        // What a report says of the cases whose copy could not be kept.
        assert_eq!(broken_line(&Tally::default()), None);
        let one = Tally {
            broken: 1,
            ..Tally::default()
        };
        assert_eq!(
            broken_line(&one).as_deref(),
            Some("1 cases broken in the instrument: the copy of the reference could not be kept")
        );
    }
}
