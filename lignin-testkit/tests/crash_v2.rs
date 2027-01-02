//! The crash campaign of the page store of 4 KiB pages
//! (`lignin_testkit::crash::v2`): its runs are clean with every kind of
//! faults, they make pins, release them and make holes, they make
//! checkpoints, live in them and remove them, a run is a function of its
//! seed, the command says what it did, and a defect that is planted is
//! found where the same seed is clean without it.

use lignin_store::v2::rules::Rule;
use lignin_testkit::crash::v2::{
    campaign::{campaign, run, Faults, Planted, Settings, Shape},
    cli::{run_command, DEFECTS, USAGE},
    life::Kind,
    watch::Sabotage,
};

/// A small run of one store: no checkpoint is made in it.
fn quick() -> Shape {
    Shape {
        ops: 16,
        lineages: 2,
        stores: 1,
        ..Shape::default()
    }
}

/// A run of two lineages that make checkpoints.
fn with_checkpoints() -> Shape {
    Shape {
        ops: 40,
        stores: 5,
        ..quick()
    }
}

fn campaign_of(seed: u64, runs: u64, shape: Shape) -> lignin_testkit::crash::v2::campaign::Report {
    let settings = Settings {
        seed,
        runs: Some(runs),
        shape,
        ..Settings::default()
    };
    campaign(&settings, &mut |_, _| {})
}

#[test]
fn runs_with_every_kind_of_faults_are_clean() {
    // The log turns in these runs, behind a commit and in a cut.
    let mut turns = [0, 0];
    for (seed, faults) in [(5, Faults::None), (6, Faults::Syncs), (7, Faults::All)] {
        assert_eq!(Faults::of_seed(seed), faults);
        let report = campaign_of(seed, 2, quick());
        assert!(report.clean(), "{report}");
        assert!(report.points > 300, "{report}");
        assert_eq!(report.runs, 2);
        for name in ["commits", "write-backs", "crash images", "crash states"] {
            assert!(
                report.tally.get(name).is_some_and(|count| *count > 0),
                "{name}\n{report}"
            );
        }
        let counted = |name: &str| report.tally.get(name).copied().unwrap_or(0);
        turns[0] += counted("commits that turned the log");
        turns[1] += counted("turns of the log by a cut");
    }
    eprintln!(
        "the log turned behind {} commits and in cuts {} times",
        turns[0], turns[1]
    );
    assert!(turns.iter().all(|count| *count > 0), "{turns:?}");
}

#[test]
fn runs_make_pins_of_new_and_of_held_states_release_them_and_make_holes() {
    let report = campaign_of(4, 2, quick());
    assert!(report.clean(), "{report}");
    for name in [
        "pins",
        "pins of a state that was held",
        "pins released",
        "crash states in which a pin stood",
        "punches",
        "holes",
    ] {
        assert!(
            report.tally.get(name).is_some_and(|count| *count > 0),
            "{name}\n{report}"
        );
    }
}

#[test]
fn runs_make_checkpoints_of_stores_and_of_checkpoints_live_in_them_and_remove_them() {
    // Two runs with no fault, which between them make each of these.
    let mut tally = std::collections::BTreeMap::new();
    for seed in [13, 17] {
        let report = campaign_of(seed, 1, with_checkpoints());
        assert!(report.clean(), "{report}");
        for (name, count) in &report.tally {
            *tally.entry(*name).or_insert(0) += count;
        }
    }
    for name in [
        "checkpoints",
        "checkpoints of a checkpoint",
        "checkpoints made of copies",
        "checkpoints entered",
        "checkpoints removed",
        "checkpoints removed under their open store",
        "checkpoints that waited for a hand-over",
        "looks beside a removal",
        "removals made durable",
        "checkpoints that opened in a crash state",
        "crash states whose stores were opened the last first",
        "crash states in which the pin of a checkpoint stood",
        "checkpoints read behind a store that went on",
    ] {
        assert!(
            tally.get(name).is_some_and(|count| *count > 0),
            "{name}\n{tally:?}"
        );
    }
}

#[test]
fn runs_with_checkpoints_are_clean_with_every_kind_of_faults_and_writes_in_flight() {
    let mut failed = 0;
    for (seed, faults, writes) in [
        (2, Faults::Syncs, 1),
        (7, Faults::All, 1),
        (12, Faults::None, 4),
    ] {
        assert_eq!(Faults::of_seed(seed), faults);
        let shape = Shape {
            writes,
            ..with_checkpoints()
        };
        let report = campaign_of(seed, 1, shape);
        assert!(report.clean(), "{report}");
        let counted = |name: &str| report.tally.get(name).copied().unwrap_or(0);
        assert!(counted("checkpoints") > 0, "{report}");
        failed += counted("checkpoints that a fault failed");
    }
    // A making that a fault failed leaves a directory that is a
    // checkpoint or is none, and the run goes on with it.
    assert!(failed > 0);
}

#[test]
fn a_rule_of_checkpoints_that_is_taken_out_is_found_and_its_seed_is_clean_with_the_rule() {
    for (rule, kinds) in [
        // The checkpoint is at the commit that the pages cover.
        (Rule::GroupsCopied, &[Kind::Session][..]),
        // A checkpoint that was made does not open, or its pin is
        // released while it stands.
        (Rule::OneName, &[Kind::NotRecovered, Kind::Session][..]),
    ] {
        let shape = Shape {
            planted: Some(Planted::Rule(rule)),
            faults: Some(Faults::None),
            ops: 16,
            ..with_checkpoints()
        };
        let report = campaign_of(1, 12, shape);
        let first = report.violations.first();
        let first = first.unwrap_or_else(|| panic!("{rule} was not found\n{report}"));
        assert!(kinds.contains(&first.failure.kind), "{rule}: {first}");
        let clean = Shape {
            faults: Some(Faults::None),
            ops: 16,
            ..with_checkpoints()
        };
        assert!(
            run(first.seed, &clean).violations.is_empty(),
            "{rule}: seed {}",
            first.seed
        );
    }
}

#[test]
fn runs_whose_stores_have_four_writes_in_flight_are_clean() {
    let shape = Shape {
        writes: 4,
        ..quick()
    };
    let report = campaign_of(7, 3, shape);
    assert!(report.clean(), "{report}");
    assert!(report.points > 300, "{report}");
    assert!(report.tally["write-backs"] > 0, "{report}");
}

#[test]
fn a_run_is_a_function_of_its_seed() {
    let (first, second) = (run(5, &quick()), run(5, &quick()));
    assert!(first.violations.is_empty(), "{:?}", first.violations);
    assert_eq!(first.fingerprints, second.fingerprints);
    assert_eq!(first.tally, second.tally);
    assert_ne!(first.fingerprints, run(6, &quick()).fingerprints);
}

#[test]
fn a_state_that_a_crash_left_goes_on_as_a_lineage_of_its_own() {
    let shape = Shape {
        ops: 12,
        lineages: 4,
        depth: 2,
        ..Shape::default()
    };
    let report = campaign_of(1, 3, shape);
    assert!(report.clean(), "{report}");
    assert!(report.tally["lineages"] > 3, "{report}");
    assert!(report.tally["crash states that went on"] > 0, "{report}");
}

/// The first seed from 1 on whose run finds something with `planted`, and
/// what it finds.
fn found(planted: Planted, runs: u64) -> (u64, Kind, String) {
    let shape = Shape {
        planted: Some(planted),
        faults: Some(Faults::None),
        stores: 1,
        ..Shape::default()
    };
    let report = campaign_of(1, runs, shape);
    let first = report.violations.first();
    let first = first.unwrap_or_else(|| panic!("{planted:?} was not found\n{report}"));
    (first.seed, first.failure.kind, first.failure.what.clone())
}

#[test]
fn a_rule_that_is_taken_out_is_found_and_its_seed_is_clean_with_the_rule() {
    for (rule, kinds) in [
        (Rule::FreePlaces, &[Kind::Session, Kind::NotTheSame][..]),
        (
            Rule::LogFirst,
            &[Kind::NotRecovered, Kind::NotCommitted, Kind::Inconsistent][..],
        ),
        // A pin that was released stands in what a crash leaves.
        (Rule::ReleaseDurable, &[Kind::NotCommitted][..]),
        // A pin stands of a commit that the crash took back.
        (Rule::PinLogFirst, &[Kind::NotCommitted][..]),
    ] {
        let (seed, kind, _) = found(Planted::Rule(rule), 12);
        assert!(kinds.contains(&kind), "{rule}: {kind:?}");
        let clean = Shape {
            faults: Some(Faults::None),
            stores: 1,
            ..Shape::default()
        };
        assert!(
            run(seed, &clean).violations.is_empty(),
            "{rule}: seed {seed}"
        );
    }
}

#[test]
fn a_sync_that_the_file_layer_reports_and_does_not_make_is_found() {
    let lost = Sabotage::LostSync {
        part: "/log/",
        after: 1,
    };
    let (_, kind, what) = found(Planted::File(lost), 12);
    // A commit that was reported durable is gone, or a file of the log,
    // open or closed, is shorter than the length that a manifest says is
    // durable of it.
    match kind {
        Kind::NotCommitted => {}
        Kind::NotRecovered => assert!(what.contains("shorter than the manifest says"), "{what}"),
        other => panic!("{other:?}: {what}"),
    }
}

fn command(arguments: &[&str]) -> (u8, String) {
    let arguments: Vec<String> = arguments.iter().map(|text| (*text).to_string()).collect();
    let mut out = Vec::new();
    let code = run_command(&arguments, &mut out);
    (code, String::from_utf8(out).expect("text"))
}

#[test]
fn the_command_makes_a_run_and_says_what_it_did() {
    let (code, said) = command(&["seed", "--seed", "4", "--ops", "8", "--lineages", "1"]);
    assert_eq!(code, 0, "{said}");
    assert!(said.contains("seed 4: "), "{said}");
    assert!(said.contains("1 runs from the seed 4, "), "{said}");
    assert!(
        said.contains(" distinct crash states recovered, 0 violations"),
        "{said}"
    );

    let planted = ["planted", "--defect", "free-places", "--runs", "6"];
    let (code, said) = command(&[&planted[..], &["--stores", "1"]].concat());
    assert_eq!(code, 0, "{said}");
    assert!(said.contains("free-places: found. seed "), "{said}");
    assert!(said.contains("every planted defect was found"), "{said}");

    let (code, said) = command(&["planted", "--defect", "list"]);
    assert_eq!(code, 0);
    assert_eq!(said.lines().count(), DEFECTS.len());
}

#[test]
fn the_command_refuses_what_it_does_not_know() {
    for arguments in [
        &[][..],
        &["walk"],
        &["run", "--often"],
        &["run", "--seed"],
        &["run", "--seed", "x"],
        &["run", "--faults", "some"],
        &["run", "--writes"],
        &["run", "--stores"],
        &["run", "--defect", "log-sync"],
        &["seed", "--runs", "2"],
        &["planted", "--points", "9"],
        &["planted", "--faults", "all"],
        &["planted", "--defect", "no-such"],
    ] {
        let (code, said) = command(arguments);
        assert_eq!(code, 2, "{arguments:?}");
        assert!(said.contains(USAGE), "{arguments:?}");
    }
}

#[test]
fn every_rule_that_a_campaign_state_can_meet_is_a_defect_the_command_plants() {
    let planted: Vec<Rule> = (DEFECTS.iter())
        .filter_map(|defect| match defect.planted {
            Planted::Rule(rule) => Some(rule),
            Planted::File(_) => None,
        })
        .collect();
    for rule in Rule::ALL {
        assert_eq!(
            planted.contains(&rule),
            rule != Rule::FromPosition,
            "{rule}"
        );
    }
    let mut names: Vec<&str> = DEFECTS.iter().map(|defect| defect.name).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), DEFECTS.len());
}
