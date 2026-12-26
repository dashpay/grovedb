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

use lignin_format::{manifest::FileState, PageSize};
use lignin_io::sim::{CrashImage, CrashPoint, SimConfig, SimVfs};
use lignin_store::{
    cleaner::CleanerConfig,
    flush::{Checkpointed, FlushConfig},
};
use lignin_tree::value::ValueBuf;

use super::{halt_background, open_at_rest, options};
use crate::{
    backup::tests::world::{self, batch, check_reads, first, height, key, value, Items, State},
    commit::Committed,
    snapshot::Snapshot,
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
        self.edit_of(MERK, edit)
    }

    /// The commit of an edit of the Merk `name`.
    fn edit_of(&mut self, name: u8, edit: &dyn Fn(&mut Items)) -> bool {
        let enter = match self.state.has(name) {
            true => Vec::new(),
            false => vec![OwnedSubtree::Enter(model::subtree(name), None)],
        };
        let merk = self.state.merk(name, edit);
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

/// The Merk that the sessions of a held snapshot leave alone for many
/// versions and then write anew.
const COLD: u8 = 5;

/// The nodes of that Merk.
const COLD_NODES: u32 = 300;

/// The commits between its two writings, each of one node of the Merk
/// with the long values.
const TICKS: u32 = 60;

/// The long values that a commit replaces before the one that carries
/// cells with their values.
const REPLACED: u32 = 10;

/// The options of sessions whose every block is a base image: a page that
/// every commit changes then has a chain much younger than the chains of
/// the pages that were left alone, as soon as those are written anew, and
/// write-back fills its second segment.
fn options_of_images(fs: &SimVfs) -> Options {
    let mut flush = FlushConfig::new(PageSize::MIN);
    flush.max_chain_deltas = 0;
    Options {
        flush: Some(flush),
        ..options_on(fs)
    }
}

/// What a session keeps, as the cleaner counts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Kept {
    /// The named values whose files are held.
    named: usize,
    /// The segments in the store, and those of them that are being filled.
    segments: (usize, usize),
    /// The bytes of the blocks that a link points to, and those of them
    /// that only a pinned version reads.
    blocks: (u64, u64),
    /// The value-log files, the bytes of their values, the bytes of those
    /// that a cell of the latest version holds, and the bytes of the files
    /// with no such value that are still in the store.
    values: (u64, u64, u64, u64),
    /// The value-log files that the cleaner dropped.
    dropped: u64,
    /// The values that the cleaner moved.
    moved: u64,
}

impl Kept {
    fn of(db: &Db) -> Self {
        let (segments, values) = db.space().expect("the space");
        let extents = db.shared.store.segments.extents();
        let filled = extents.iter().filter(|extent| extent.has_writer).count();
        Self {
            named: db.shared.store.values.named_held(),
            segments: (extents.len(), filled),
            blocks: (segments.live_bytes(), segments.pinned_bytes()),
            values: (
                values.files,
                values.bytes,
                values.live_bytes,
                values.waiting_bytes,
            ),
            dropped: db.stats().cleaner.value_files_dropped,
            moved: db.stats().cleaner.values_moved,
        }
    }

    /// The bytes of the blocks that the latest version reads.
    fn read_by_the_latest(&self) -> u64 {
        self.blocks.0 - self.blocks.1
    }

    /// The bytes of the files that hold no value of the latest version.
    fn waiting(&self) -> u64 {
        self.values.3
    }
}

/// What `snapshot` reads of the Merk `name`: each node of `expected` has
/// its value there.
fn snapshot_reads(
    snapshot: &Snapshot<'_>,
    name: u8,
    expected: &[(Vec<u8>, Vec<u8>)],
    context: &str,
) {
    let operation = snapshot.operation();
    let opened = operation.open(model::subtree(name)).expect("a lookup");
    let opened = opened.expect("the Merk is in use");
    for (key, value) in expected {
        let read = opened
            .node(key, None, |view| {
                view.map(|view| {
                    let mut buf = ValueBuf::new();
                    view.value(&mut buf).map(<[u8]>::to_vec)
                })
            })
            .expect("a read");
        let read = read.expect("the node is there").expect("its value");
        assert_eq!(&read, value, "{context}: the value of {key:?}");
    }
}

/// Three sessions are given the same commits and the same turns of
/// write-back and of the cleaner. The first holds no snapshot. The second
/// holds one that was taken before the file of the long values was given
/// its first value. The third holds one that reads the long values in
/// that file.
///
/// A commit replaces some of the long values, the next carries cells with
/// their values and names them, and the cleaner then moves out of the file
/// what the latest version still holds there: it passes over the values
/// that were released, which the counts list, and the file is left with no
/// value of the latest version. From there:
///
/// - While a name is held the file is in all three stores. In the first
///   two no pinned version reaches it, and the hold alone keeps it.
/// - Once the placing of the named values is durable the first two drop
///   the file, the second with its snapshot still held: that snapshot
///   keeps no value-log file at any step. The third keeps the file, and
///   nothing else of the value log, for as long as its snapshot is held,
///   and that snapshot reads every long value as it was, the replaced and
///   the carried ones too.
/// - Write-back fills two segments at once in each session, and the pass
///   of the cleaner that copies what a snapshot is given fills no segment
///   more than the pass of the session with no snapshot does: those
///   copies go with the others. At every step each store with a snapshot
///   holds, beyond what the cleaner counts as kept for it, the bytes that
///   the store with none holds.
/// - With the snapshots gone the three stores hold the same.
#[test]
fn a_snapshot_held_across_named_and_released_values_keeps_what_it_reads_and_no_more() {
    const FREE: usize = 0;
    const BEFORE: usize = 1;
    const ACROSS: usize = 2;
    let fss: Vec<SimVfs> = (0..3).map(|_| SimVfs::new(SimConfig::new(79))).collect();
    let dbs: Vec<Db> = fss
        .iter()
        .map(|fs| open_at_rest("/db", &options_of_images(fs)).expect("the database opens"))
        .collect();
    let mut sessions: Vec<Session<'_>> = dbs
        .iter()
        .zip(&fss)
        .map(|(db, fs)| Session {
            db,
            fs,
            ran: Ran::default(),
            state: State::new(),
        })
        .collect();
    fn each(sessions: &mut [Session<'_>], step: &dyn Fn(&mut Session<'_>) -> bool) {
        for session in sessions.iter_mut() {
            assert!(step(session), "a step failed with the power on");
        }
    }
    let kept = |dbs: &[Db]| -> Vec<Kept> { dbs.iter().map(Kept::of).collect() };
    // What both snapshots leave to the latest version, and to the value
    // log of the session with none but for `more` bytes of files that
    // wait, in one file more where that is not 0.
    let bounded = |kept: &[Kept], more: [u64; 3], step: &str| {
        for which in [BEFORE, ACROSS] {
            assert_eq!(
                kept[which].read_by_the_latest(),
                kept[FREE].read_by_the_latest(),
                "{step}: the blocks of the latest version, session {which}"
            );
            assert_eq!(kept[which].named, kept[FREE].named, "{step}: the names");
            let (files, bytes, live, waiting) = kept[which].values;
            let (free_files, free_bytes, free_live, free_waiting) = kept[FREE].values;
            assert_eq!(live, free_live, "{step}: session {which}");
            assert_eq!(
                (bytes - waiting, waiting - free_waiting),
                (free_bytes - free_waiting, more[which]),
                "{step}: the value log of session {which}: {files} files, and {free_files} \
                 with no snapshot"
            );
            assert_eq!(
                files - free_files,
                u64::from(more[which] > 0),
                "{step}: the files of session {which}"
            );
        }
        assert_eq!(kept[FREE].blocks.1, 0, "{step}");
    };

    // The world, with its values placed in a file that takes no more.
    each(&mut sessions, &|session| {
        let first = first(&session.state);
        session.commit(&first) && session.flush() && session.pass() && session.flush()
    });
    for db in &dbs {
        let files = db.shared.store.values.files_named().expect("the files");
        for file in files.iter().filter(|file| file.state() == FileState::Open) {
            (db.shared.write_back().close_value_file(file.id())).expect("the file is closed");
        }
    }
    let world_bytes = Kept::of(&dbs[FREE]).values.1;
    let before = dbs[BEFORE].snapshot();
    let world: Vec<(Vec<u8>, Vec<u8>)> = (0..12)
        .map(|number| (key(b'b', number), value(number, 1, 3000)))
        .collect();
    snapshot_reads(&before, 2, &world, "taken");

    // The Merk with its long values, placed in the file of the names.
    each(&mut sessions, &|session| {
        session.edit(&|items| {
            for number in 0..LONG {
                items.insert(key(b'm', FIRST + number * 16), value(number, 1, 700));
            }
        }) && session.flush()
            && session.pass()
            && session.flush()
    });
    let long_bytes = Kept::of(&dbs[FREE]).values.1 - world_bytes;
    assert!(long_bytes >= u64::from(LONG) * 700);
    each(&mut sessions, &|session| {
        session.edit_of(COLD, &|items| {
            for number in 0..COLD_NODES {
                items.insert(key(b'k', number), value(number, 1, 40));
            }
        }) && session.pass()
            && session.flush()
    });
    let across = dbs[ACROSS].snapshot();
    let long: Vec<(Vec<u8>, Vec<u8>)> = (0..LONG)
        .map(|number| (key(b'm', FIRST + number * 16), value(number, 1, 700)))
        .collect();
    let cold: Vec<(Vec<u8>, Vec<u8>)> = (0..COLD_NODES)
        .map(|number| (key(b'k', number), value(number, 1, 40)))
        .collect();
    let reads = |step: &str| {
        snapshot_reads(&before, 2, &world, step);
        snapshot_reads(&across, MERK, &long, step);
        snapshot_reads(&across, COLD, &cold, step);
    };
    reads("taken");
    bounded(&kept(&dbs), [0; 3], "at rest");

    // The page of the long values is written with every commit, the pages
    // of the other Merk after all of them.
    for tick in 0..TICKS {
        each(&mut sessions, &|session| {
            session.edit(&|items| {
                items.insert(key(b'm', 7), value(tick, 3, 8));
            }) && session.pass()
        });
    }
    each(&mut sessions, &|session| {
        session.edit_of(COLD, &|items| {
            for number in 0..COLD_NODES {
                items.insert(key(b'k', number), value(number, 2, 40));
            }
        }) && session.pass()
    });
    let aged = kept(&dbs);
    bounded(&aged, [0; 3], "the other Merk written anew");
    assert!(aged[BEFORE].blocks.1 > 0 && aged[ACROSS].blocks.1 > aged[BEFORE].blocks.1);

    // The values that are released, and those that are named.
    each(&mut sessions, &|session| {
        session.edit(&|items| {
            for number in 0..REPLACED {
                items.insert(key(b'm', FIRST + number * 16), value(number, 2, 700));
            }
        }) && session.between()
    });
    let named = kept(&dbs);
    bounded(&named, [0; 3], "named");
    assert!(named[FREE].named > 0, "no carried value was named");

    // The cleaner empties the file of the names. Every store keeps it:
    // the first two for the names alone.
    each(&mut sessions, &|session| session.clean() && session.clean());
    let emptied = kept(&dbs);
    bounded(&emptied, [0; 3], "emptied");
    for (which, kept) in emptied.iter().enumerate() {
        assert_eq!(kept.named, named[FREE].named, "session {which}");
        assert_eq!(kept.dropped, 0, "session {which}");
        assert_eq!(kept.waiting(), long_bytes, "session {which}");
        let left = u64::from(LONG - REPLACED) - kept.named as u64;
        assert_eq!(kept.moved, left, "session {which}: the values moved");
    }
    assert_eq!(emptied[BEFORE].segments, emptied[FREE].segments);
    assert_eq!(emptied[ACROSS].segments, emptied[FREE].segments);
    reads("emptied");

    // Write-back places the named values, and begins two segments.
    each(&mut sessions, &|session| {
        session.flush() && session.clean() && session.clean()
    });
    let filled: Vec<usize> = kept(&dbs).iter().map(|kept| kept.segments.1).collect();
    each(&mut sessions, &|session| session.pass());
    let placed = kept(&dbs);
    bounded(&placed, [0; 3], "placed");
    for (which, kept) in placed.iter().enumerate() {
        assert_eq!(
            kept.segments.1,
            filled[which] + 2,
            "session {which}: {kept:?}"
        );
        assert_eq!(kept.named, named[FREE].named, "session {which}");
        assert_eq!(kept.dropped, 0, "session {which}");
    }
    reads("placed");

    // The placing is made durable and a table checkpoint covers it: the
    // file goes where no snapshot reads it.
    each(&mut sessions, &|session| {
        session.clean()
            && session.flush()
            && session.checkpoint()
            && session.clean()
            && session.clean()
            && session.pass()
    });
    let covered = kept(&dbs);
    bounded(&covered, [0, 0, long_bytes], "covered");
    for (which, kept) in covered.iter().enumerate() {
        assert_eq!(kept.named, 0, "session {which}");
        let gone = u64::from(which != ACROSS);
        assert_eq!(kept.dropped, gone, "session {which}: {kept:?}");
        assert_eq!(kept.values.0, covered[FREE].values.0 + 1 - gone);
    }
    assert_eq!(covered[BEFORE].values, covered[FREE].values);
    reads("covered");

    // The cleaner trims what the snapshots kept, and a table checkpoint
    // lets the segments go that it left with no block.
    drop(before);
    drop(across);
    for _ in 0..4 {
        each(&mut sessions, &|session| session.clean() && session.pass());
    }
    each(&mut sessions, &|session| {
        session.checkpoint() && session.clean()
    });
    let freed = kept(&dbs);
    for which in [BEFORE, ACROSS] {
        assert_eq!(freed[which], freed[FREE], "session {which}");
    }
    assert_eq!(freed[FREE].blocks.1, 0);
    for session in &sessions {
        check_reads(session.db, &session.state, "the snapshots gone");
    }
    println!(
        "{} named values, {long_bytes} bytes of long values; blocks kept for the snapshots \
         {} and {} bytes; with the snapshots gone {:?}",
        named[FREE].named, aged[BEFORE].blocks.1, aged[ACROSS].blocks.1, freed[FREE]
    );
    drop(sessions);
    for db in dbs {
        db.close().expect("closed");
    }
}
