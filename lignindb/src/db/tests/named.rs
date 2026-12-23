//! Carried values that the log names (`log-format.md` LG23), and the holds
//! on the value-log files the names point into (LG24), under a cut of the
//! power after every change of a session to its files.
//!
//! A Merk whose values are out of line and placed takes, in one commit,
//! nodes with short values between its own: its pages split, and the cells
//! that are carried to other pages keep their values, which the commit's
//! group names by their places instead of repeating them. The cleaner then
//! moves what lives of the file those places are in, so that the names are
//! all it has left, and tries to drop it; write-back places the named
//! values; a table checkpoint covers the commit. Whatever a cut keeps, the
//! next open reads every value of every version it can land on.

use std::collections::BTreeMap;

use lignin_io::sim::{CrashImage, CrashPoint, SimConfig, SimVfs};
use lignin_store::{cleaner::CleanerConfig, flush::Checkpointed};

use super::{halt_background, open_at_rest, options};
use crate::{
    backup::tests::world::{self, batch, check_reads, first, height, key, value, Items, State},
    commit::Committed,
    txn::tests::model::{self, OwnedBatch, OwnedSubtree},
    Db, Options,
};

/// The Merk of these sessions.
const MERK: u8 = 4;

/// The number of the first node with a value out of line: there is room
/// below it.
const FIRST: u32 = 1_000_000;

/// The nodes with values out of line, 16 numbers apart.
const LONG: u32 = 40;

/// The cleaner of these sessions: it closes and cleans every file that has
/// anything dead.
fn eager_cleaner() -> CleanerConfig {
    CleanerConfig {
        seal_dead_percent: 0,
        value_dead_percent: 0,
        min_segment_len: 1,
        ..CleanerConfig::new()
    }
}

fn options_on(fs: &SimVfs) -> Options {
    Options {
        vfs: std::sync::Arc::new(fs.clone()),
        cleaner: Some(eager_cleaner()),
        ..options()
    }
}

/// What a session did, to the point where the power went.
#[derive(Default)]
struct Ran {
    /// What every published version holds.
    model: BTreeMap<u64, State>,
    /// What the commit that was under way when the power went would
    /// publish: its group can be in the log.
    under_way: Option<State>,
    /// The latest version that a flush or an installed table checkpoint
    /// made durable.
    durable: u64,
    /// The latest published version.
    latest: u64,
    /// Whether the whole session ran.
    whole: bool,
    /// The most named values whose files were held at once.
    named: usize,
    /// Value-log files that the cleaner dropped.
    value_files_dropped: u64,
    /// Table checkpoints that were installed.
    installed: u32,
    /// Named values whose files were still held when the session ended.
    named_at_end: usize,
    /// Named values whose files were held when the first table checkpoint
    /// was taken.
    named_at_checkpoint: Option<usize>,
}

/// A session's work, step by step on one thread, with the background
/// threads at rest. It stops where the file layer has no power.
struct Session<'d> {
    db: &'d Db,
    fs: &'d SimVfs,
    ran: Ran,
    state: State,
}

impl Session<'_> {
    fn on(&self) -> bool {
        !self.fs.is_powered_off()
    }

    fn look(&mut self) {
        let named = self.db.shared.store.values.named_held();
        self.ran.named = self.ran.named.max(named);
        self.ran.named_at_end = named;
        self.ran.value_files_dropped = self.db.stats().cleaner.value_files_dropped;
    }

    fn commit(&mut self, batch: &OwnedBatch) -> bool {
        let mut next = self.state.clone();
        next.commit(batch);
        self.ran.under_way = Some(next.clone());
        match world::commit(self.db, batch, false) {
            Ok(Committed::Published(published)) => {
                assert_eq!(published.version.get(), next.version());
                self.ran.latest = next.version();
                self.ran.model.insert(self.ran.latest, next.clone());
                self.state = next;
                self.ran.under_way = None;
                self.look();
                true
            }
            Ok(Committed::Empty) => panic!("the commit writes"),
            Err(error) => {
                assert!(!self.on(), "a commit failed with the power on: {error}");
                false
            }
        }
    }

    /// The commit of an edit of the Merk.
    fn edit(&mut self, edit: &dyn Fn(&mut Items)) -> bool {
        let enter = match self.state.has(MERK) {
            true => Vec::new(),
            false => vec![OwnedSubtree::Enter(model::subtree(MERK), None)],
        };
        let merk = self.state.merk(MERK, edit);
        let batch = batch(vec![merk], vec![height(self.state.version() + 1)], enter);
        self.commit(&batch)
    }

    /// The first commits: the subtrees of the world, and the Merk with its
    /// values out of line.
    fn begin(&mut self) -> bool {
        let first = first(&self.state);
        self.commit(&first)
            && self.edit(&|items| {
                for number in 0..LONG {
                    items.insert(key(b'm', FIRST + number * 16), value(number, 1, 700));
                }
            })
    }

    /// The commit that puts nodes with short values between those of the
    /// Merk, and carries cells with their values.
    fn between(&mut self) -> bool {
        self.edit(&|items| {
            for number in 0..LONG * 15 {
                let at = FIRST + number / 15 * 16 + number % 15 + 1;
                items.insert(key(b'm', at), value(at, 2, 8));
            }
        })
    }

    fn pass(&mut self) -> bool {
        let passed = self.db.shared.write_back().pass();
        self.look();
        match passed {
            Ok(_) => true,
            Err(error) => {
                assert!(!self.on(), "a pass failed with the power on: {error}");
                false
            }
        }
    }

    fn clean(&mut self) -> bool {
        let cleaned = self.db.clean();
        self.look();
        match cleaned {
            Ok(_) => true,
            Err(error) => {
                assert!(
                    !self.on(),
                    "a pass of the cleaner failed with the power on: {error}"
                );
                false
            }
        }
    }

    fn flush(&mut self) -> bool {
        let through = self.ran.latest;
        let flushed = self.db.flush();
        self.look();
        match flushed {
            Ok(_) => {
                self.ran.durable = through;
                true
            }
            Err(error) => {
                assert!(!self.on(), "a flush failed with the power on: {error}");
                false
            }
        }
    }

    fn checkpoint(&mut self) -> bool {
        let named = self.db.shared.store.values.named_held();
        self.ran.named_at_checkpoint.get_or_insert(named);
        let taken = self.db.shared.write_back().checkpoint();
        self.look();
        match taken {
            Ok(Checkpointed::Installed { .. }) => {
                self.ran.installed += 1;
                self.ran.durable = self.ran.latest;
                true
            }
            Ok(other) => panic!("a table checkpoint came to {other:?}"),
            Err(error) => {
                assert!(!self.on(), "a checkpoint failed with the power on: {error}");
                false
            }
        }
    }

    /// The Merk with its values placed, and its commit durable.
    fn placed(&mut self) -> bool {
        self.begin() && self.flush() && self.pass() && self.flush()
    }

    /// What follows the commit that named the carried values: the cleaner
    /// empties their file and tries to drop it, write-back places the
    /// values, a table checkpoint covers the commit, and the cleaner takes
    /// the file.
    fn after_naming(&mut self) -> bool {
        self.clean()
            && self.clean()
            && self.flush()
            && self.clean()
            && self.clean()
            && self.pass()
            && self.clean()
            && self.flush()
            && self.checkpoint()
            && self.clean()
            && self.clean()
            && self.pass()
    }
}

/// Runs `script` on the database in `fs` (a new one, or what an earlier
/// session left), with the power cut after `cut` more changes of the file
/// layer than the open made, if a cut is given.
fn ran(
    fs: &SimVfs,
    cut: Option<u64>,
    state: &State,
    script: &dyn Fn(&mut Session<'_>) -> bool,
) -> Ran {
    let db = open_at_rest("/db", &options_on(fs)).expect("the database opens");
    let mut session = Session {
        db: &db,
        fs,
        ran: Ran::default(),
        state: state.clone(),
    };
    assert_eq!(db.version().get(), state.version());
    session.ran.latest = state.version();
    session.ran.durable = session.ran.latest;
    session.ran.model.insert(session.ran.latest, state.clone());
    session.look();
    if let Some(cut) = cut {
        fs.crash_at(CrashPoint::AfterChange(fs.stats().changes + cut));
    }
    session.ran.whole = script(&mut session);
    let ran = session.ran;
    db.unchecked_at_close();
    drop(db);
    ran
}

/// The whole session: the Merk is made and placed, the commit that names
/// carried values, and what follows it.
fn whole(session: &mut Session<'_>) -> bool {
    session.placed() && session.between() && session.after_naming()
}

/// The power is cut after every change that the session `run` makes to
/// the files of what `start` gives, and each cut is recovered in four
/// states: nothing kept that was not synced, everything kept, and two
/// drawn from the seed. Each state opens on a version at or after the last
/// one that was made durable, and a reader finds every node and value that
/// version holds. The session goes on with a commit, and its close finds
/// the store sound. Returns the session with the power on, the number of
/// cuts, and the versions the states landed on.
fn sweep(
    start: &dyn Fn() -> SimVfs,
    run: &dyn Fn(&SimVfs, Option<u64>) -> Ran,
) -> (Ran, u32, BTreeMap<u64, u32>) {
    let whole = run(&start(), None);
    assert!(whole.whole);
    let mut cuts = 0;
    let mut landed_on: BTreeMap<u64, u32> = BTreeMap::new();
    for cut in 1.. {
        let fs = start();
        let ran = run(&fs, Some(cut));
        if ran.whole && !fs.is_powered_off() {
            break;
        }
        assert!(
            fs.is_powered_off(),
            "a cut after change {cut}: the power is on"
        );
        cuts += 1;
        let image = fs.crash_image();
        let plans = [
            image.lose_all(),
            image.keep_all(),
            image.sample(0),
            image.sample(1),
        ];
        for (index, plan) in plans.iter().enumerate() {
            let context = format!("a cut after change {cut}, crash plan {index}");
            let left = image
                .recover(plan)
                .unwrap_or_else(|error| panic!("{context}: no such state: {error:?}"));
            let db = Db::open("/db", &options_on(&left))
                .unwrap_or_else(|error| panic!("{context}: the next open: {error}"));
            let landed = db.version().get();
            assert!(
                ran.durable <= landed && landed <= ran.latest + 1,
                "{context}: landed on {landed}, durable {}, latest {}",
                ran.durable,
                ran.latest
            );
            let under_way = ran
                .under_way
                .as_ref()
                .filter(|state| state.version() == landed);
            let expected = (ran.model.get(&landed).or(under_way))
                .unwrap_or_else(|| panic!("{context}: no commit made {landed}"));
            check_reads(&db, expected, &context);
            *landed_on.entry(landed).or_default() += 1;
            halt_background(&db);
            let mut next = expected.clone();
            let then = world::next(expected);
            match world::commit(&db, &then, false) {
                Ok(Committed::Published(_)) => next.commit(&then),
                other => panic!("{context}: the next commit: {other:?}"),
            }
            check_reads(&db, &next, &context);
            let report = db
                .close_and_verify(None)
                .unwrap_or_else(|error| panic!("{context}: the close: {error}"));
            assert!(report.is_sound(), "{context}:\n{report}");
        }
    }
    println!("{cuts} cuts; versions landed on: {landed_on:?}");
    (whole, cuts, landed_on)
}

/// The session with the power on: its commit names carried values, the
/// cleaner empties the file they are in and does not take it while a name
/// is held, and takes it once the values are placed and covered.
#[test]
fn a_commit_that_carries_placed_values_names_them_and_their_file_is_held_until_they_are_placed() {
    let fs = SimVfs::new(SimConfig::new(71));
    let ran = ran(&fs, None, &State::new(), &whole);
    assert!(ran.whole);
    assert!(ran.named > 0, "no carried value was named");
    assert_eq!(
        ran.named_at_checkpoint,
        Some(0),
        "a name is held after its placing was made durable"
    );
    assert_eq!(
        ran.named_at_end, 0,
        "a name is held after its value was placed"
    );
    assert!(ran.value_files_dropped > 0, "no value-log file was dropped");
    assert_eq!(ran.installed, 1);
    println!(
        "{} changes of the file layer, {} versions, {} named values held at most, {} \
         value-log files dropped",
        fs.stats().changes,
        ran.latest,
        ran.named,
        ran.value_files_dropped
    );
}

/// A cut at any point of the session loses no value: also not one that the
/// log names in a file the cleaner had emptied.
#[test]
fn a_power_cut_at_any_point_of_a_session_that_names_carried_values_loses_none() {
    let start = || SimVfs::new(SimConfig::new(71));
    let (whole_run, cuts, landed_on) =
        sweep(&start, &|fs, cut| ran(fs, cut, &State::new(), &whole));
    assert!(cuts > 50, "{cuts} cuts");
    assert!(landed_on.contains_key(&whole_run.latest), "{landed_on:?}");
}

/// The first session of the second sweep: the commit that names carried
/// values, made durable by a flush before the power goes, with the values
/// not yet placed. What a crash then leaves, and the state of the commit.
fn named_then_cut(seed: u64) -> (CrashImage, State) {
    let fs = SimVfs::new(SimConfig::new(seed));
    let ran = ran(&fs, None, &State::new(), &|session| {
        let done = session.placed() && session.between() && session.flush();
        session.fs.power_off();
        done
    });
    assert!(ran.whole);
    assert!(ran.named > 0, "no carried value was named");
    (fs.crash_image(), ran.model[&ran.latest].clone())
}

/// A session that recovered a commit whose carried values the log names
/// holds their file again (LG24), and a cut after any change it then makes
/// to the files loses none of them.
#[test]
fn a_power_cut_after_a_recovery_of_named_values_loses_none() {
    let (image, state) = named_then_cut(73);
    let start = || {
        image
            .recover(&image.lose_all())
            .expect("the state the flush left")
    };
    let after = |session: &mut Session<'_>| session.after_naming();
    let recovered = ran(&start(), None, &state, &after);
    assert!(recovered.whole);
    assert!(
        recovered.named > 0,
        "the recovery holds no named value's file"
    );
    assert_eq!(recovered.named_at_checkpoint, Some(0));
    assert_eq!(recovered.named_at_end, 0);
    let (_, cuts, _) = sweep(&start, &|fs, cut| ran(fs, cut, &state, &after));
    assert!(cuts > 20, "{cuts} cuts");
}
