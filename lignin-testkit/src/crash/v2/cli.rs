//! `lignin-crash v2`: run the campaign of the page store of 4 KiB pages,
//! run one seed again, or plant a defect and require the campaign to
//! find it.

use std::{collections::BTreeMap, io::Write, time::Duration};

use lignin_store::v2::rules::Rule;

use super::{
    campaign::{campaign, Faults, Planted, Report, RunReport, Settings, Shape},
    life::Kind,
    watch::Sabotage,
};

/// How the command is used.
pub const USAGE: &str = "\
usage: lignin-crash v2 <command> [options]

commands:
  run       run random lives of the page store of 4 KiB pages: commits,
            loads, write-backs, hand-overs, bases, cuts of the log, views
            that are held, pins that are made and released, holes that
            are made of free places, and checkpoints that are made, of
            the store and of one another, opened, written in and removed;
            take a crash image at every write boundary, recover every
            state the crash plans leave and hold each to the model, until
            a violation is found or an end that the options name is
            reached
  seed      make the run of one seed again
  planted   take a rule of the store out, or have the file layer lie, and
            require the campaign to find it: the acceptance test of the
            campaign itself

options:
  --seed N            the seed of the first run (default: 1)
  --runs N            how many runs, each with the seed after the one before
                      (default: 1, or no bound with --points or --duration;
                      planted: how many runs a defect may take, default 24)
  --points N          run: end with the run that brings the distinct crash
                      states recovered to N
  --duration SECONDS  run: begin no run after this long
  --jobs N            how many runs are made at once (default: 1)
  --faults KIND       the faults every run injects into the file layer:
                      none, syncs or all (default: by the seed, none for two
                      seeds in four, then syncs, then all)
  --ops N             the operations of one lineage (default: 40)
  --lineages N        the most lineages of one run: the first, and those
                      that go on from a state a crash left (default: 4)
  --depth N           how many crashes deep a lineage can be (default: 2)
  --again N           one state in N goes on behind its recovery and is
                      opened once more; 0 for none (default: 8)
  --writes N          how many writes of a write-back the stores have in
                      flight at most (default: 1, the store's default)
  --stores N          the most stores of a lineage: the first, and the
                      checkpoints that are made of it and of one another;
                      with 1 no checkpoint is made (default: 5)
  --defect NAME       planted: the one defect to plant (default: each in
                      turn); `lignin-crash v2 planted --defect list` names
                      them
  --quiet             print no line for a run

A run is a function of its seed and of --faults, --ops, --lineages, --depth,
--again and --stores, so `seed` takes them as the campaign had them. With --writes
above 1 it is not: threads of the store write the images of a write-back,
the order in which their writes come to the file layer is theirs, and a
crash image is taken behind a write that another write has not overtaken.
What a run is held to is the same. run and seed
exit with 0 when nothing was found and with 1 when a violation was. planted
exits with 0 when every defect was found and with 1 when one was not. A
defect is found by a violation of a kind it makes, in a run whose seed
gives no violation with no defect planted, and for a defect of the file
layer in a run in which the file layer lied.
";

/// A defect that `planted` plants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Defect {
    /// Its name on the command line.
    pub name: &'static str,
    /// What is planted.
    pub planted: Planted,
    /// The kinds of violation that the defect makes: one of another kind
    /// is not its finding.
    pub kinds: &'static [Kind],
}

/// What a state that a crash left can be found to be.
const CRASH: &[Kind] = &[Kind::NotRecovered, Kind::Inconsistent, Kind::NotCommitted];
/// A store that is wrong before any crash, or behind one.
const ANY: &[Kind] = &[
    Kind::NotRecovered,
    Kind::Inconsistent,
    Kind::NotCommitted,
    Kind::NotTheSame,
    Kind::Session,
    Kind::Shared,
];

const fn rule(rule: Rule, kinds: &'static [Kind]) -> Defect {
    Defect {
        name: rule.name(),
        planted: Planted::Rule(rule),
        kinds,
    }
}

const fn file(name: &'static str, sabotage: Sabotage) -> Defect {
    Defect {
        name,
        planted: Planted::File(sabotage),
        kinds: CRASH,
    }
}

const fn lost(part: &'static str, after: u64) -> Sabotage {
    Sabotage::LostSync { part, after }
}

/// The defects `planted` knows: every rule of the store that can be taken
/// out but one, and the syncs that the file layer can report and not
/// make.
///
/// `Rule::FromPosition` is not among them. A store begins a file of the
/// journal with each base, so no state of the campaign has a record
/// before the position of its base; the rule is shown by the test of the
/// journal that reads from a position inside a file.
///
/// | Name | The defect |
/// | --- | --- |
/// | `reserved` | A place that a session was given is given to another. |
/// | `free-places` | A place is given out where it is not free. |
/// | `held-tables` | A place that a held view still names is free once the newest table names it no more. |
/// | `manifest-last` | The manifest of a making is durable before the pages it names. |
/// | `known-kinds` | A record of a kind this version does not give is taken for the end of the log or of the journal. |
/// | `log-first` | The record of a write-back is appended before the log is durable up to the commit it covers. |
/// | `pages-first` | The record of a write-back is appended before its images are durable. |
/// | `load-first` | A commit adopts the images of a load before they are durable. |
/// | `file-named-first` | The record of a write-back names a place in a page file that no durable manifest names yet. |
/// | `base-as-recorded` | The table of a base has the pages that commits adopted since its last record. |
/// | `clean-free-map` | The free map of a base is the account of the running store. |
/// | `base-pages-first` | The manifest of a base is replaced before the pages of the base are durable. |
/// | `above-covered` | The commits at and below the covered one bring the pages they adopted once more. |
/// | `log-cut` | A file of the log is named no more although no durable record covers its commits. |
/// | `journal-cut` | The file of the journal before a base is removed before the manifest of the base is durable. |
/// | `base-kept` | The places of the directory and the free map of the base in force are given to the next base. |
/// | `ready-named` | The log turns to a file that no durable manifest names yet. |
/// | `before-first` | A sync of the log leaves out the file that the log turned from. |
/// | `closed-once-durable` | A manifest names a file that the log turned from closed before it is durable to its end. |
/// | `start-goes-on` | An open follows a start record that does not say the end of the file before it. |
/// | `pinned-kept` | A write-back frees a place that the table of a pin names. |
/// | `taken-back` | A pin takes back no place that its table names and that a record has freed. |
/// | `release-alone` | The release of a pin frees what the table of the store or of another pin still names. |
/// | `pin-pages-first` | The record of a pin is appended before the pages of its table are durable. |
/// | `pin-log-first` | The record of a pin is appended before the log is durable up to the commit of its state. |
/// | `release-durable` | What the release of a pin frees is free before the record of the release is durable. |
/// | `punch-free` | A hole is made of a place that is held for another. |
/// | `marker-first` | The record of a checkpoint's pin is appended before the marker of the pin is durable. |
/// | `names-last` | A checkpoint has the names of its markers before its manifest. |
/// | `one-name` | A look releases the pin of a checkpoint whose marker has two names and says held. |
/// | `guard-asked` | A look releases the pin of a checkpoint beside whoever holds the guard of its marker. |
/// | `released-first` | The record of a release is appended before the marker says that the pin is released. |
/// | `markers-hold` | The store of a checkpoint opens with a marker that says that its pin is released. |
/// | `groups-copied` | A checkpoint is made without the groups of the commits that no record covers. |
/// | `copy-synced` | The manifest of a checkpoint that is made of copies is durable before its pages. |
/// | `log-sync` | A sync of a file of the log after its first does nothing: commits are reported durable that are not. |
/// | `journal-sync` | The same, of a file of the journal: a write-back is in force whose record is not durable. |
/// | `pages-sync` | No sync of a page file does anything. |
/// | `manifest-sync` | No sync of the manifest's temporary file does anything. |
/// | `dir-sync` | No sync of the store's directory does anything: a manifest that was replaced can come back. |
pub const DEFECTS: [Defect; 40] = [
    rule(Rule::Reserved, ANY),
    rule(Rule::FreePlaces, ANY),
    rule(Rule::HeldTables, ANY),
    rule(Rule::ManifestLast, CRASH),
    rule(Rule::KnownKinds, &[Kind::NotRefused]),
    rule(Rule::LogFirst, CRASH),
    rule(Rule::PagesFirst, CRASH),
    rule(Rule::LoadFirst, CRASH),
    rule(Rule::FileNamedFirst, CRASH),
    rule(Rule::BaseAsRecorded, CRASH),
    rule(Rule::CleanFreeMap, ANY),
    rule(Rule::BasePagesFirst, CRASH),
    rule(Rule::AboveCovered, ANY),
    rule(Rule::LogCut, ANY),
    rule(Rule::JournalCut, CRASH),
    rule(Rule::BaseKept, CRASH),
    rule(Rule::ReadyNamed, ANY),
    rule(Rule::BeforeFirst, CRASH),
    rule(Rule::ClosedOnceDurable, CRASH),
    rule(Rule::StartGoesOn, CRASH),
    rule(Rule::PinnedKept, ANY),
    rule(Rule::TakenBack, ANY),
    rule(Rule::ReleaseAlone, ANY),
    rule(Rule::PinPagesFirst, CRASH),
    rule(Rule::PinLogFirst, CRASH),
    rule(Rule::ReleaseDurable, CRASH),
    rule(Rule::PunchFree, ANY),
    rule(Rule::MarkerFirst, CRASH),
    rule(Rule::NamesLast, CRASH),
    rule(Rule::OneName, ANY),
    rule(Rule::GuardAsked, &[Kind::Session]),
    rule(Rule::ReleasedFirst, CRASH),
    rule(Rule::MarkersHold, CRASH),
    rule(Rule::GroupsCopied, ANY),
    rule(Rule::CopySynced, CRASH),
    file("log-sync", lost("/log/", 1)),
    file("journal-sync", lost("/journal/", 1)),
    file("pages-sync", lost("/pages/", 0)),
    file("manifest-sync", lost("MANIFEST", 0)),
    file("dir-sync", Sabotage::LostDirSync("db")),
];

/// How many runs a planted defect may take.
const PLANTED_RUNS: u64 = 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Command {
    Run,
    Seed,
    Planted,
}

#[derive(Clone, Debug)]
struct Invocation {
    command: Command,
    settings: Settings,
    defect: Option<Defect>,
    list: bool,
    quiet: bool,
}

fn parse(arguments: &[String]) -> Result<Invocation, String> {
    let mut arguments = arguments.iter();
    let command = match arguments.next().map(String::as_str) {
        Some("run") => Command::Run,
        Some("seed") => Command::Seed,
        Some("planted") => Command::Planted,
        Some(other) => return Err(format!("`{other}` is not a command")),
        None => return Err("no command given".to_string()),
    };
    let mut settings = Settings {
        runs: None,
        ..Settings::default()
    };
    let mut shape = Shape::default();
    let (mut defect, mut list, mut quiet) = (None, false, false);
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
            "--runs" => settings.runs = Some(number(value()?)?.max(1)),
            "--points" => settings.points = Some(number(value()?)?),
            "--duration" => settings.duration = Some(Duration::from_secs(number(value()?)?)),
            "--jobs" => settings.jobs = number(value()?)?.max(1) as usize,
            "--faults" => {
                let named = value()?;
                let all = [Faults::None, Faults::Syncs, Faults::All];
                let faults = all.into_iter().find(|faults| faults.name() == named);
                shape.faults = Some(faults.ok_or(format!("`{named}` is no kind of faults"))?);
            }
            "--ops" => shape.ops = number(value()?)?.max(1) as usize,
            "--lineages" => shape.lineages = number(value()?)?.max(1) as usize,
            "--depth" => shape.depth = number(value()?)? as usize,
            "--again" => shape.again_one_in = number(value()?)?,
            "--writes" => shape.writes = number(value()?)?.max(1) as usize,
            "--stores" => shape.stores = number(value()?)?.max(1) as usize,
            "--defect" => {
                let named = value()?;
                if named == "list" {
                    list = true;
                } else {
                    let known = DEFECTS.into_iter().find(|defect| defect.name == named);
                    defect = Some(known.ok_or(format!("`{named}` is no defect"))?);
                }
            }
            "--quiet" => quiet = true,
            other => return Err(format!("`{other}` is not an option")),
        }
    }
    let bounded = settings.points.is_some() || settings.duration.is_some();
    match command {
        Command::Run if settings.runs.is_none() && !bounded => settings.runs = Some(1),
        Command::Seed => {
            if bounded || settings.runs.is_some() {
                return Err(
                    "seed makes one run: it takes no --runs, --points or --duration".to_string(),
                );
            }
            settings.runs = Some(1);
        }
        Command::Planted if bounded => {
            return Err("planted takes --runs, not --points or --duration".to_string());
        }
        Command::Planted if shape.faults.is_some() => {
            return Err("planted injects no fault".to_string());
        }
        _ => {}
    }
    if (defect.is_some() || list) && command != Command::Planted {
        return Err("`--defect` is an option of planted".to_string());
    }
    settings.shape = shape;
    Ok(Invocation {
        command,
        settings,
        defect,
        list,
        quiet,
    })
}

/// The command that makes the run of `seed` again as a campaign of
/// `shape` made it.
fn again(seed: u64, shape: &Shape) -> String {
    let usual = Shape::default();
    let mut line = format!("lignin-crash v2 seed --seed {seed}");
    if let Some(faults) = shape.faults {
        line += &format!(" --faults {}", faults.name());
    }
    for (option, value, usual) in [
        ("--ops", shape.ops as u64, usual.ops as u64),
        ("--lineages", shape.lineages as u64, usual.lineages as u64),
        ("--depth", shape.depth as u64, usual.depth as u64),
        ("--again", shape.again_one_in, usual.again_one_in),
        ("--writes", shape.writes as u64, usual.writes as u64),
        ("--stores", shape.stores as u64, usual.stores as u64),
    ] {
        if value != usual {
            line += &format!(" {option} {value}");
        }
    }
    line
}

fn report(out: &mut dyn Write, report: &Report, shape: &Shape) {
    let _ = write!(out, "{report}");
    let seconds = report.elapsed.as_secs_f64().max(1e-9);
    let _ = writeln!(
        out,
        "{:.0} distinct crash states a second",
        report.points as f64 / seconds
    );
    if let Some(found) = report.violations.first() {
        let _ = writeln!(out, "to make that run again: {}", again(found.seed, shape));
    }
}

/// What `planted` says of `defect`, and whether it was found. `done` is
/// its campaign, `lies` how often the file layer lied in the run that
/// found something, and `control` says whether the run of a seed is clean
/// with no defect planted.
fn verdict(
    defect: &Defect,
    done: &Report,
    lies: u64,
    control: &mut dyn FnMut(u64) -> bool,
) -> (bool, String) {
    let name = defect.name;
    let Some(found) = done.violations.first() else {
        return (false, format!("{name}: NOT FOUND in {} runs", done.runs));
    };
    let acted = lies > 0 || matches!(defect.planted, Planted::Rule(_));
    let why = if !acted {
        "the file layer did not lie in that run"
    } else if !defect.kinds.contains(&found.failure.kind) {
        "that is not what the defect does"
    } else if !control(found.seed) {
        "the run of that seed finds a violation with no defect planted"
    } else {
        return (true, format!("{name}: found. {found}"));
    };
    (false, format!("{name}: NOT FOUND: {why}. {found}"))
}

/// Runs the command that `arguments` name, writes what it has to say to
/// `out`, and answers the exit code.
pub fn run_command(arguments: &[String], out: &mut dyn Write) -> u8 {
    let invocation = match parse(arguments) {
        Ok(invocation) => invocation,
        Err(error) => {
            let _ = writeln!(out, "lignin-crash v2: {error}\n\n{USAGE}");
            return 2;
        }
    };
    let Invocation {
        command,
        mut settings,
        defect,
        list,
        quiet,
    } = invocation;
    if list {
        for defect in DEFECTS {
            let _ = writeln!(out, "{}", defect.name);
        }
        return 0;
    }
    match command {
        Command::Run | Command::Seed => {
            let done = campaign(&settings, &mut |run: &RunReport, points: u64| {
                if !quiet {
                    let _ = writeln!(
                        out,
                        "seed {}: {} crash states, {} violations; {points} distinct states so far",
                        run.seed,
                        run.fingerprints.len(),
                        run.violations.len()
                    );
                }
            });
            report(out, &done, &settings.shape);
            u8::from(!done.clean())
        }
        Command::Planted => {
            let defects: Vec<_> = match defect {
                Some(defect) => vec![defect],
                None => DEFECTS.to_vec(),
            };
            settings.runs = Some(settings.runs.unwrap_or(PLANTED_RUNS));
            // A planted defect is to be found by a store that meets
            // nothing but what the defect needs: every other error is
            // then the defect's.
            settings.shape.faults = Some(Faults::None);
            let mut controls: BTreeMap<u64, bool> = BTreeMap::new();
            let mut missed = 0;
            for defect in defects {
                settings.shape.planted = None;
                let clean = Settings {
                    runs: Some(1),
                    jobs: 1,
                    ..settings.clone()
                };
                let mut control = |seed| {
                    let run = || {
                        let alone = Settings {
                            seed,
                            ..clean.clone()
                        };
                        campaign(&alone, &mut |_, _| {}).clean()
                    };
                    *controls.entry(seed).or_insert_with(run)
                };
                settings.shape.planted = Some(defect.planted);
                let mut lies = 0;
                let done = campaign(&settings, &mut |run, _| {
                    if !run.violations.is_empty() && lies == 0 {
                        lies = run.lies;
                    }
                });
                let (found, line) = verdict(&defect, &done, lies, &mut control);
                missed += u32::from(!found);
                let _ = writeln!(out, "{line}");
            }
            let _ = match missed {
                0 => writeln!(out, "every planted defect was found"),
                missed => writeln!(out, "{missed} planted defects were NOT FOUND"),
            };
            u8::from(missed > 0)
        }
    }
}
