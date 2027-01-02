//! Crashes, on the simulated file system.
//!
//! A test runs its workload once for every operation after which a crash
//! can leave something new, with the power going off after that operation.
//! It then recovers the states that crash can leave, all of them where they
//! can be counted, and checks each one against the model.

use lignin_io::sim::{CrashPoint, SimConfig};

use super::{
    model::{check_recovered, Run, Step, PINNED_TRIMS, RECOVERIES},
    *,
};
use crate::segment::tests::sim::{
    crash_states, sim_fs, OnFailure, Plans, EVERY_STATE, SOME_STATES,
};

/// Every step in the life of a table and its checkpoints: links of every
/// kind, a first checkpoint and later ones, a checkpoint that is discarded,
/// blocks moved to another segment and the old segment dropped, in one
/// session and across a restart. Then pages that are freed and trimmed out
/// of the table while the log is not durable through the commits that freed
/// them, one of them with a change that was never written back and one
/// whose id is used again, each followed by a checkpoint that covers no
/// more than the log has. Page steps of background work come in between:
/// one that only a later session's replay brings to its page, one that a
/// checkpoint holds whose sample was taken before it, with the log not
/// durable through its record, and one on a page that is freed and trimmed
/// away. The blocks are small enough for every state of every crash to be
/// counted.
pub(super) const TABLE_LIFE: [Step; 47] = [
    Step::Base(1),
    Step::Base(2),
    Step::Delta(1),
    Step::Checkpoint,
    Step::Delta(2),
    Step::Free(1),
    Step::Consolidate(2),
    Step::Checkpoint,
    Step::Segment,
    Step::Trim(2),
    Step::Relocate(2),
    Step::Trim(1),
    Step::Base(3),
    Step::Abandon,
    Step::Checkpoint,
    Step::DropUnused,
    Step::Restart,
    Step::Delta(3),
    Step::Checkpoint,
    Step::Sync,
    Step::Base(1),
    Step::Delta(1),
    Step::Background(1),
    Step::Checkpoint,
    Step::Background(2),
    Step::Restart,
    Step::Free(3),
    Step::Trim(3),
    Step::Checkpoint,
    Step::Background(2),
    Step::CheckpointBehind,
    Step::Delta(2),
    Step::Background(2),
    Step::Free(2),
    Step::Trim(2),
    Step::CheckpointBehind,
    Step::Change(1),
    Step::Free(1),
    Step::Trim(1),
    Step::Base(1),
    Step::CheckpointBehind,
    Step::Change(1),
    Step::SyncLog,
    Step::Delta(3),
    Step::Background(3),
    Step::CheckpointBehind,
    Step::WriteBack(1),
];

/// The life of four pages under two readers that stay, and what a trim
/// leaves of each chain while they do.
///
/// The first reader is on version 4, where each page has its first image,
/// and the second on version 11. Between them page 1 gets an image and
/// page 2 a run that are superseded before the second reader comes: no
/// reader is given them. Page 3 is freed and made again between the two,
/// and page 4 is freed there, made again after the second reader and freed
/// once more. A checkpoint is written before the trims, with the log
/// durable through every commit, and one after them that covers no more
/// than the log has, with the newest free link that the trims removed
/// above it. Then the first reader lets go, and what it alone was given
/// goes; a third comes; and a later session, which has no reader, trims
/// what the last two were given.
pub(super) const TWO_READERS: [Step; 54] = [
    Step::Base(1),
    Step::Base(2),
    Step::Base(3),
    Step::Base(4),
    Step::Sync,
    Step::Pin,
    Step::Base(1),
    Step::Delta(2),
    Step::Free(3),
    Step::Free(4),
    Step::Base(1),
    Step::Delta(2),
    Step::Sync,
    Step::Consolidate(2),
    Step::Base(3),
    Step::Pin,
    Step::Base(4),
    Step::Free(4),
    Step::Delta(1),
    Step::Base(2),
    Step::Sync,
    Step::Checkpoint,
    Step::Free(3),
    Step::Base(3),
    Step::Trim(1),
    Step::Trim(2),
    Step::Trim(3),
    Step::Trim(4),
    Step::CheckpointBehind,
    Step::Unpin,
    Step::Trim(1),
    Step::Trim(2),
    Step::Trim(3),
    Step::Trim(4),
    Step::CheckpointBehind,
    Step::Delta(1),
    Step::Pin,
    Step::Base(1),
    Step::Free(2),
    Step::Trim(1),
    Step::Trim(2),
    Step::Checkpoint,
    Step::DropUnused,
    Step::Free(1),
    Step::Trim(1),
    Step::CheckpointBehind,
    Step::Restart,
    Step::Trim(1),
    Step::Trim(2),
    Step::Trim(3),
    Step::Base(2),
    Step::CheckpointBehind,
    Step::DropUnused,
    Step::Checkpoint,
];

/// What the crashes of one workload came to.
#[derive(Debug, Default)]
struct Tally {
    /// Operations a crash was taken after.
    crash_points: usize,
    /// How many of them had every one of their states checked.
    exhaustive: usize,
    /// Crash plans recovered from.
    plans: usize,
    /// Distinct states among them, each of which was checked.
    states: usize,
    /// States that had the checkpoint of the last installation that
    /// returned.
    old: usize,
    /// States that had the checkpoint an installation was naming.
    new: usize,
}

/// Checks every state in `plans` that a crash of `fs` can leave now against
/// the model of `run`.
fn check_crash(
    fs: &SimVfs,
    run: &Run,
    plans: &Plans,
    tally: &mut Tally,
    place: &dyn Fn() -> String,
) {
    let image = fs.crash_image();
    let crash = crash_states(&image, plans);
    tally.crash_points += 1;
    tally.exhaustive += usize::from(crash.exhaustive);
    tally.plans += crash.plans;
    tally.states += crash.states.len();
    for (plan, state) in crash.states {
        let context = || format!("{}\n{image:?}\n{plan:?}", place());
        let _context = OnFailure(&context);
        if check_recovered(&state, &run.model) {
            tally.new += 1;
        } else {
            tally.old += 1;
        }
    }
}

/// Runs `workload` on a new file system once for every operation of it
/// after which a crash can leave something new. The power goes off after
/// that operation, and every state in `plans` that the crash can leave is
/// checked against the model of the run.
fn crash_everywhere(
    config: &SimConfig,
    seed: u64,
    plans: &Plans,
    workload: impl Fn(&mut Run) -> Result<(), PageTableError>,
) -> Tally {
    let mut tally = Tally::default();
    for point in 0.. {
        let fs = sim_fs(config.clone());
        fs.crash_at(CrashPoint::AfterChange(fs.stats().changes + point));
        let mut run = Run::new(&fs, seed);
        let result = workload(&mut run);
        if !fs.is_powered_off() {
            result.expect("the workload runs with the power on");
            run.check_session();
            break;
        }
        if let Err(error) = result {
            assert!(is_power_loss(&error), "crash point {point}: {error}");
        }
        check_crash(&fs, &run, plans, &mut tally, &|| {
            format!(
                "seed {seed}, crash point {point}, after {} steps",
                run.steps
            )
        });
    }
    tally
}

#[test]
fn every_state_of_a_crash_at_any_step_of_a_tables_life_has_a_checkpoint_and_its_blocks() {
    let tally = crash_everywhere(&SimConfig::new(11), 11, &EVERY_STATE, |run| {
        run.script(&TABLE_LIFE)
    });
    let met = RECOVERIES.get();
    println!("{tally:?}, {met:?}");
    assert!(tally.crash_points >= 180, "{tally:?}");
    assert_eq!(tally.exhaustive, tally.crash_points, "{tally:?}");
    assert!(tally.old > 0 && tally.new > 0, "{tally:?}");
    assert!(
        met.forgotten > 0 && met.dropped > 0 && met.steps > 0,
        "{met:?}"
    );
}

/// The kinds of the links of `raw_page` in the model of `run`, from the
/// oldest, each with its version: `B` a base image, `d` a delta, `F` a
/// free link.
fn chain_in(run: &Run, raw_page: u32) -> String {
    let links = run.model.table.chain(raw_page).iter().map(|link| {
        let kind = match link.kind {
            LinkKind::Base(_) => 'B',
            LinkKind::Delta(_) => 'd',
            LinkKind::Free => 'F',
        };
        format!("{kind}{}", link.version.get())
    });
    links.collect::<Vec<_>>().join(" ")
}

/// With two readers that stay, a trim removes the links of the versions
/// between them that neither is given, and leaves each what it is given.
/// Whatever crash comes, before such a trim, in the checkpoint that
/// follows it or after, recovery has every page as the log left it.
#[test]
fn a_crash_at_any_step_of_trims_between_two_readers_recovers_every_page() {
    // What the script holds, step by step, with the power on.
    let fs = sim_fs(SimConfig::new(13));
    let mut run = Run::new(&fs, 13);
    let mut trims = Vec::new();
    for step in TWO_READERS {
        let before = match step {
            Step::Trim(raw_page) => Some((raw_page, chain_in(&run, raw_page))),
            _ => None,
        };
        run.take(step).expect("the script runs with the power on");
        if let Some((raw_page, before)) = before {
            trims.push(format!(
                "{raw_page}: {before} -> {}",
                chain_in(&run, raw_page)
            ));
        }
    }
    run.check_session();
    let expected = [
        // Readers on 4 and 11. The image of version 5 is between them.
        "1: B1 B5 B9 d14 -> B1 B9 d14",
        // The runs of versions 6 and 10 go: the second reader is given
        // the image that was made of them.
        "2: B2 d6 d10 B10 B15 -> B2 B10 B15",
        // Both free links go from between images that stay.
        "3: B3 F7 B11 F16 B17 -> B3 B11 B17",
        // The second reader finds the page free, and the first an image
        // below that: both free links stay, and the image between them.
        "4: B4 F8 B12 F13 -> B4 F8 B12 F13",
        // The reader on 11 alone.
        "1: B1 B9 d14 -> B9 d14",
        "2: B2 B10 B15 -> B10 B15",
        "3: B3 B11 B17 -> B11 B17",
        "4: B4 F8 B12 F13 -> ",
        // Readers on 11 and 18.
        "1: B9 d14 d18 B19 -> B9 d14 d18 B19",
        "2: B10 B15 F20 -> B10 B15 F20",
        "1: B9 d14 d18 B19 F21 -> B9 d14 d18 F21",
        // A later session, with no reader.
        "1: B9 d14 d18 F21 -> ",
        "2: B10 B15 F20 -> ",
        "3: B11 B17 -> B17",
    ];
    assert_eq!(trims, expected);

    let tally = crash_everywhere(&SimConfig::new(13), 13, &EVERY_STATE, |run| {
        run.script(&TWO_READERS)
    });
    let met = RECOVERIES.get();
    let (pinned, left_for_a_pin) = PINNED_TRIMS.get();
    println!("{tally:?}, {met:?}, {pinned} trims under a reader, {left_for_a_pin} that left a link for one");
    assert!(
        tally.crash_points >= 140 && tally.exhaustive >= 140,
        "{tally:?}"
    );
    assert!(tally.old > 0 && tally.new > 0, "{tally:?}");
    assert!(met.pages > 15_000, "{met:?}");
    assert!(
        pinned > 800 && left_for_a_pin > 600,
        "{pinned}, {left_for_a_pin}"
    );
}

#[test]
fn a_crash_tears_writes_at_any_sixteen_bytes_of_a_tables_life() {
    let config = SimConfig {
        sector_size: 16,
        ..SimConfig::new(12)
    };
    let tally = crash_everywhere(&config, 12, &SOME_STATES, |run| run.script(&TABLE_LIFE));
    println!("{tally:?}");
    assert!(tally.old > 0 && tally.new > 0, "{tally:?}");
}

#[test]
fn a_crash_at_any_operation_of_a_drawn_workload_leaves_what_the_model_allows() {
    let mut all = Tally::default();
    for seed in [33, 40, 41] {
        let tally = crash_everywhere(&SimConfig::new(seed), seed, &SOME_STATES, |run| run.run(90));
        println!("seed {seed}: {tally:?}");
        assert!(tally.crash_points >= 100, "{tally:?}");
        all.old += tally.old;
        all.new += tally.new;
    }
    let met = RECOVERIES.get();
    let (pinned, left_for_a_pin) = PINNED_TRIMS.get();
    println!("{met:?}, {pinned} trims under a reader, {left_for_a_pin} that left a link for one");
    assert!(all.old > 0 && all.new > 0, "{all:?}");
    assert!(
        met.forgotten > 0 && met.dropped > 0 && met.steps > 0,
        "{met:?}"
    );
    assert!(
        pinned > 0 && left_for_a_pin > 0,
        "{pinned}, {left_for_a_pin}"
    );
}

#[test]
fn a_database_goes_on_through_one_crash_after_another() {
    let mut tally = Tally::default();
    let mut installed = 0;
    let mut lost_commits = 0;
    // Seeds whose workloads, between them, crash where a checkpoint has
    // no link of a page that is in use, which the last assertions ask
    // for: where the crashes fall depends on how many changes of names
    // and files an open makes.
    for seed in [34, 35, 36, 37] {
        let mut fs = sim_fs(SimConfig::new(seed));
        let mut run = Run::new(&fs, seed);
        for crash in 0..25 {
            let more = 1 + (seed + 7 * crash) % 61;
            fs.crash_at(CrashPoint::AfterChange(fs.stats().changes + more));
            let target = run.steps + 400;
            if let Err(error) = run.run(target) {
                assert!(is_power_loss(&error), "seed {seed}, crash {crash}: {error}");
            }
            assert!(fs.is_powered_off());
            check_crash(&fs, &run, &SOME_STATES, &mut tally, &|| {
                format!("seed {seed}, crash {crash}")
            });

            let image = fs.crash_image();
            let plan = image.sample(crash);
            let new = check_recovered(&image.recover(&plan).unwrap(), &run.model);
            let left = image.recover(&plan).unwrap();
            let lost = run.model.items.len() - run.model.durable_items;
            let landing = run.model.durable_items + (seed + 3 * crash) as usize % (lost + 1);
            lost_commits += usize::from(run.model.version_at(landing) < run.model.version);
            run.crashed(&left, new, landing);
            installed += usize::from(run.model.acked.is_some());
            fs = left;
        }
        let target = run.steps + 60;
        run.run(target).expect("the workload goes on");
        run.check_session();
    }
    let met = RECOVERIES.get();
    let (pinned, left_for_a_pin) = PINNED_TRIMS.get();
    println!(
        "{tally:?}, {installed} crashes with a checkpoint in force, {lost_commits} that lost \
         commits, {met:?}, {pinned} trims under a reader, {left_for_a_pin} that left a link for one"
    );
    assert!(
        pinned > 0 && left_for_a_pin > 0,
        "{pinned}, {left_for_a_pin}"
    );
    assert!(met.forgotten > 0, "{met:?}");
    assert_eq!(tally.crash_points, 100);
    assert!(lost_commits >= 20, "{lost_commits}");
    assert!(tally.old > 0 && tally.new > 0, "{tally:?}");
    assert!(installed >= 50, "{installed}");
}
