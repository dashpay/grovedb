//! Commits, loads and the sync of the log, and what an open finds of
//! them, after a clean end, a failure and a crash.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
};

use lignin_format::{
    header::write_record,
    v2::{
        file::FileKind, flat::FlatLeafBuilder, log::GroupWriter, long_page, manifest::FileState,
        Adopted, Counter, EntryValue, Identity, LongPage, PageNumber, Place,
    },
    CommitVersion,
};
use lignin_io::{
    sim::{CrashPoint, Fault, FaultRule, OpKind, SimConfig},
    Create, OpenMode, SimVfs, Vfs,
};

mod backup;
mod copied;
mod file_systems;
mod flight;
mod full;
mod held;
mod holes;
mod inherit;
mod marks;
mod pins;
mod spare;
mod written;

use flight::{Flight, Meeting};
use held::{Done, Gate, Holding, Opened};

use crate::v2::{
    error::{Error, Refusal},
    files::{numbered_name, read_manifest, JOURNAL_DIR, LOG_DIR, PAGES_DIR},
    make::First,
    rules::{Rule, Rules},
    seam::{Load, Pages, Places, WriteBack},
    store::{Options, Store},
    table::RANGE,
    write::{LoadSession, Loaded, Made},
};

/// The version a store of these tests is made at, and its counter.
const MADE_AT: u64 = 41;
const COUNTER: u64 = 9_000;
/// The pages a store of these tests is made with.
const PAGES: u32 = 12;

fn sim(seed: u64) -> SimVfs {
    SimVfs::new(SimConfig::new(seed))
}

/// The options of these tests: the writes of a write-back are made one
/// behind the other, so that a seed gives one order of the operations of
/// the file layer.
fn in_order() -> Options {
    Options {
        writes_in_flight: 1,
        ..Options::default()
    }
}

fn dir() -> PathBuf {
    PathBuf::from("/db")
}

fn version(raw: u64) -> CommitVersion {
    CommitVersion::new(raw).expect("a version")
}

fn page(number: u32) -> PageNumber {
    PageNumber::new(number).expect("a page number")
}

fn payload(number: u32, salt: u8) -> Vec<u8> {
    (0..200u32)
        .map(|at| (at.wrapping_mul(number).wrapping_add(u32::from(salt))) as u8)
        .collect()
}

/// A store of `PAGES` long pages, made in `vfs`. Its directory's name is
/// durable.
fn made(vfs: &SimVfs, options: Options) -> Store {
    made_through(Arc::new(vfs.clone()), vfs, options)
}

/// As `made`, through a file layer over `sim`.
fn made_through(vfs: Arc<dyn Vfs>, sim: &SimVfs, options: Options) -> Store {
    let mut making = Store::make(vfs, &dir(), options).expect("a making");
    for _ in 0..PAGES {
        let number = making.number().expect("a number");
        let place = making.place().expect("a place");
        let image = long_page(number, &payload(number.get(), 0), place).expect("a long page");
        making.write(number, place, &image).expect("a write");
    }
    let store = (making.finish(First {
        covers: version(MADE_AT),
        counter: Counter::at(Identity::new(COUNTER).expect("an identity")),
        flat_root: None,
    }))
    .expect("a store");
    sim.sync_dir(Path::new("/")).expect("a sync");
    store
}

fn open(vfs: &SimVfs, options: Options) -> Result<Store, Error> {
    Store::open(Arc::new(vfs.clone()), &dir(), options)
}

/// The group of the commit `raw`, which adopts `adopted`.
fn group(raw: u64, adopted: &[Adopted]) -> Vec<u8> {
    let counter = Counter::at(Identity::new(COUNTER + raw).expect("an identity"));
    let mut bytes = Vec::new();
    let mut writer = GroupWriter::new(version(raw), counter, &mut bytes);
    for adopted in adopted {
        writer.adopted(*adopted).expect("an adopted page");
    }
    writer.finish().expect("a group");
    bytes
}

/// Writes `count` long pages into `load`, with `salt` in their bytes, and
/// answers what a commit that adopts them names.
fn fill(load: &mut LoadSession<'_>, count: u32, salt: u8) -> Vec<Adopted> {
    (0..count)
        .map(|_| {
            let number = load.number().expect("a number");
            let place = load.place().expect("a place");
            let image = long_page(number, &payload(number.get(), salt), place).expect("a page");
            load.write(number, place, &image).expect("a write");
            Adopted {
                page: number,
                place,
            }
        })
        .collect()
}

fn loaded<'s>(store: &'s Store, count: u32, salt: u8) -> (Loaded<'s>, Vec<Adopted>) {
    let mut load = store.load().expect("a load");
    let adopted = fill(&mut load, count, salt);
    (load.finish().expect("a load that ended"), adopted)
}

/// Holds the pages `numbers` of `store` to the bytes they were written
/// with.
fn reads(store: &Store, numbers: &[(u32, u8)]) -> Result<(), String> {
    let view = store.view();
    let have: Vec<u32> = view.numbers().map(PageNumber::get).collect();
    let want: Vec<u32> = numbers.iter().map(|(number, _)| *number).collect();
    if have != want {
        return Err(format!("the store has the pages {have:?}, not {want:?}"));
    }
    for &(number, salt) in numbers {
        let pin = view.page(page(number)).map_err(|error| error.to_string())?;
        let long = LongPage::from_opened(&pin).map_err(|error| error.to_string())?;
        if long.bytes() != payload(number, salt) {
            return Err(format!("page {number} holds other bytes than were written"));
        }
    }
    store.verify().map_err(|error| error.to_string())
}

/// The pages a store of these tests is made with, and `more` behind them.
fn pages(more: &[(u32, u8)]) -> Vec<(u32, u8)> {
    (1..=PAGES)
        .map(|number| (number, 0))
        .chain(more.iter().copied())
        .collect()
}

#[test]
fn a_commit_is_in_the_log_and_an_open_finds_it() {
    let vfs = sim(1);
    let store = made(&vfs, in_order());
    assert_eq!(store.versions(), (version(MADE_AT), version(MADE_AT)));
    for raw in MADE_AT + 1..=MADE_AT + 3 {
        let committed = store.commit(&group(raw, &[]), None).expect("a commit");
        assert_eq!(committed.version, version(raw));
    }
    // A commit makes nothing durable; the sync of the log does.
    assert_eq!(store.versions(), (version(MADE_AT + 3), version(MADE_AT)));
    assert_eq!(store.sync_log().expect("a sync"), version(MADE_AT + 3));
    assert_eq!(
        store.versions(),
        (version(MADE_AT + 3), version(MADE_AT + 3))
    );
    // The group of another commit than the next is none.
    for raw in [MADE_AT + 3, MADE_AT + 5] {
        assert!(matches!(
            store.commit(&group(raw, &[]), None),
            Err(Error::Group(_))
        ));
    }
    drop(store);

    // The open goes on where the log ends, in files of its own, twice.
    for _ in 0..2 {
        let store = open(&vfs, in_order()).expect("the store");
        assert_eq!(
            store.versions(),
            (version(MADE_AT + 3), version(MADE_AT + 3))
        );
        assert_eq!(reads(&store, &pages(&[])), Ok(()));
    }
    let store = open(&vfs, in_order()).expect("the store");
    store
        .commit(&group(MADE_AT + 4, &[]), None)
        .expect("a commit");
    drop(store);
    let store = open(&vfs, in_order()).expect("the store");
    assert_eq!(store.versions().0, version(MADE_AT + 4));
}

#[test]
fn a_commit_adopts_the_pages_of_its_load_and_an_open_finds_them() {
    let vfs = sim(2);
    let store = made(&vfs, in_order());
    let before = store.view();
    let (load, adopted) = loaded(&store, 3, 7);
    assert_eq!(load.pages(), 3);
    assert_eq!(
        adopted
            .iter()
            .map(|adopted| adopted.page.get())
            .collect::<Vec<_>>(),
        [PAGES + 1, PAGES + 2, PAGES + 3]
    );
    // Until the commit the pages are in no state of the table.
    assert_eq!(reads(&store, &pages(&[])), Ok(()));
    let committed = (store.commit(&group(MADE_AT + 1, &adopted), Some(&load))).expect("a commit");
    assert_eq!(load.pages(), 0);
    let more = [(PAGES + 1, 7), (PAGES + 2, 7), (PAGES + 3, 7)];
    assert_eq!(reads(&store, &pages(&more)), Ok(()));
    assert_eq!(committed.view.numbers().count(), PAGES as usize + 3);
    // A view that was taken before reads the state it was taken of.
    assert_eq!(before.numbers().count(), PAGES as usize);
    // The load is spent: a second commit adopts nothing with it.
    assert!(matches!(
        store.commit(&group(MADE_AT + 2, &adopted), Some(&load)),
        Err(Error::NoSession)
    ));
    store.sync_log().expect("a sync");
    drop(load);
    drop((before, committed, store));

    let store = open(&vfs, in_order()).expect("the store");
    assert_eq!(reads(&store, &pages(&more)), Ok(()));
    // The places of the adopted pages are given to no later load.
    let (_, later) = loaded(&store, 2, 9);
    let taken: BTreeSet<Place> = adopted.iter().map(|adopted| adopted.place).collect();
    assert!(later.iter().all(|adopted| !taken.contains(&adopted.place)));
    assert_eq!(
        later
            .iter()
            .map(|adopted| adopted.page.get())
            .collect::<Vec<_>>(),
        [PAGES + 4, PAGES + 5]
    );
}

#[test]
fn a_group_adopts_what_its_load_wrote_and_nothing_else() {
    let vfs = sim(3);
    let store = made(&vfs, in_order());
    let (load, adopted) = loaded(&store, 3, 1);
    let refused = |group: &[u8], load: Option<&Loaded<'_>>| match store.commit(group, load) {
        Err(Error::Refused(Refusal::Adopted)) => {}
        other => panic!("{other:?}"),
    };
    // Pages with no load, a load with no page of it, fewer, and one at
    // another place.
    refused(&group(MADE_AT + 1, &adopted), None);
    refused(&group(MADE_AT + 1, &[]), Some(&load));
    refused(&group(MADE_AT + 1, &adopted[..2]), Some(&load));
    let mut moved = adopted.clone();
    moved[1].place = Place::new(1, 4_000).expect("a place");
    refused(&group(MADE_AT + 1, &moved), Some(&load));
    // Nothing was written, and the load is whole: the commit is taken.
    assert_eq!(store.versions().0, version(MADE_AT));
    assert_eq!(load.pages(), 3);
    (store.commit(&group(MADE_AT + 1, &adopted), Some(&load))).expect("a commit");
    let more = [(PAGES + 1, 1), (PAGES + 2, 1), (PAGES + 3, 1)];
    assert_eq!(reads(&store, &pages(&more)), Ok(()));
}

#[test]
fn a_load_writes_what_it_was_given_once_and_no_page_of_the_flat_tree() {
    let vfs = sim(4);
    let store = made(&vfs, in_order());
    let mut load = store.load().expect("a load");
    let other = store.load().expect("a load");
    let (number, place) = (
        load.number().expect("a number"),
        load.place().expect("a place"),
    );
    let spare = load.place().expect("a place");
    let image = long_page(number, b"a page", place).expect("a long page");
    let refusal = |result: Result<(), Error>| match result {
        Err(Error::Refused(refusal)) => refusal,
        other => panic!("{other:?}"),
    };
    // An image that is sealed for another place, a number and a place
    // that the load was not given.
    assert!(matches!(
        refusal(load.write(number, spare, &image)),
        Refusal::Image { .. }
    ));
    let foreign = page(number.get() + 50);
    let far = Place::new(1, 9_000).expect("a place");
    assert_eq!(
        refusal(load.write(
            foreign,
            place,
            &long_page(foreign, b"x", place).expect("a page")
        )),
        Refusal::ForeignPage { page: foreign }
    );
    assert_eq!(
        refusal(load.write(number, far, &long_page(number, b"x", far).expect("a page"))),
        Refusal::ForeignPlace { place: far }
    );
    // A page of the flat tree.
    let mut leaf = FlatLeafBuilder::new(number, b"").expect("a leaf");
    leaf.push(b"a key", &EntryValue::Whole(b"a value"))
        .expect("a row");
    let leaf = leaf.finish(place).expect("an image");
    assert_eq!(
        refusal(load.write(number, place, &leaf)),
        Refusal::FlatInLoad { page: number }
    );
    // A page and a place twice, before the images are written and after.
    load.write(number, place, &image).expect("a write");
    let again = long_page(number, b"a page", spare).expect("a long page");
    assert_eq!(
        refusal(load.write(number, spare, &again)),
        Refusal::PageTwice { page: number }
    );
    let second = load.number().expect("a number");
    assert_eq!(
        refusal(load.write(
            second,
            place,
            &long_page(second, b"x", place).expect("a page")
        )),
        Refusal::PlaceTwice { place }
    );
    let load = load.finish().expect("a load that ended");
    assert_eq!(load.pages(), 1);
    // A load that is dropped leaves nothing: its places are given again.
    drop((load, other));
    let mut next = store.load().expect("a load");
    assert_eq!(next.place().expect("a place"), place);
    assert_eq!(next.number().expect("a number"), number);
}

#[test]
fn a_page_file_that_a_load_fills_is_named_before_its_pages_are_adopted() {
    let vfs = sim(5);
    let options = Options {
        file_places: 16,
        ..in_order()
    };
    let store = made(&vfs, options);
    let (load, adopted) = loaded(&store, 40, 3);
    let files: BTreeSet<u8> = adopted.iter().map(|adopted| adopted.place.file()).collect();
    assert!(files.len() >= 3, "{files:?}");
    (store.commit(&group(MADE_AT + 1, &adopted), Some(&load))).expect("a commit");
    store.sync_log().expect("a sync");
    drop(load);
    drop(store);
    let store = open(&vfs, options).expect("the store");
    let more: Vec<(u32, u8)> = (PAGES + 1..=PAGES + 40).map(|number| (number, 3)).collect();
    assert_eq!(reads(&store, &pages(&more)), Ok(()));
}

#[test]
fn a_commit_that_failed_has_not_happened_and_the_next_is_taken_after_a_turn() {
    let (mut failed, mut happened) = (0, 0);
    for seed in 0..40 {
        let vfs = sim(seed);
        let store = made(&vfs, in_order());
        store
            .commit(&group(MADE_AT + 1, &[]), None)
            .expect("a commit");
        // A group that is longer than two sectors.
        let (load, adopted) = loaded(&store, 150, 2);
        let bytes = group(MADE_AT + 2, &adopted);
        assert!(bytes.len() > 1_024);
        vfs.add_rule(FaultRule::new(Fault::Enospc).on(OpKind::Append).times(1));
        match store.commit(&bytes, Some(&load)) {
            // The whole group is in the file as it was given.
            Ok(_) => {
                happened += 1;
                assert_eq!(store.versions().0, version(MADE_AT + 2), "{seed}");
                continue;
            }
            Err(Error::CommitFailed { .. }) => failed += 1,
            Err(other) => panic!("{seed}: {other:?}"),
        }
        assert_eq!(store.versions().0, version(MADE_AT + 1), "{seed}");
        assert_eq!(store.ended(), None);
        assert_eq!(load.pages(), 150);
        // The file takes no group any more, and no file is ready for the
        // log to turn to: the commit is not taken, and says so by an
        // error of its own. It has changed nothing that a reader or a
        // later commit sees: the store is at the commit before, its
        // newest view reads as before, the load is whole, and the
        // session goes on.
        let unchanged = |store: &Store, load: &Loaded<'_>, refused: u64| {
            assert_eq!(store.versions().0, version(MADE_AT + 1), "{seed}");
            assert_eq!(reads(store, &expected(&made_pages())), Ok(()), "{seed}");
            assert_eq!((store.ended(), load.pages()), (None, 150), "{seed}");
            assert_eq!(store.stats().no_file_ready, refused, "{seed}");
        };
        no_file_ready(store.commit(&bytes, Some(&load)));
        unchanged(&store, &load, 1);
        // A cut makes the file and turns to it. It cannot while the
        // device refuses the manifest's replacement, and nothing is
        // taken.
        vfs.add_rule(FaultRule::new(Fault::Enospc).on(OpKind::Write).times(1));
        let why = not_ready(store.cut_log());
        assert!(why.contains("turn"), "{seed}: {why}");
        no_file_ready(store.commit(&bytes, Some(&load)));
        unchanged(&store, &load, 2);
        // With room the log turns, and it takes groups again in this
        // session: the commit is taken, and what it adopted is read.
        store.cut_log().expect("a cut");
        store.commit(&bytes, Some(&load)).expect("a commit");
        let mut pages = made_pages();
        pages.extend(adopted.iter().map(|adopted| (adopted.page.get(), 2)));
        assert_eq!(pages.len(), PAGES as usize + 150);
        assert_eq!(store.versions().0, version(MADE_AT + 2), "{seed}");
        assert_eq!(reads(&store, &expected(&pages)), Ok(()), "{seed}");
        // And the one behind it.
        (store.commit(&group(MADE_AT + 3, &[]), None)).expect("a commit");
        store.sync_log().expect("a sync");
        drop(load);
        drop(store);
        let store = open(&vfs, in_order()).expect("the store");
        assert_eq!(store.versions().0, version(MADE_AT + 3), "{seed}");
        assert_eq!(reads(&store, &expected(&pages)), Ok(()), "{seed}");
    }
    eprintln!("a commit whose append failed: failed {failed} times, happened {happened}");
    assert!(failed > 0);
}

#[test]
fn a_sync_of_the_log_that_failed_ends_the_session_for_every_write() {
    let vfs = sim(6);
    let store = made(&vfs, in_order());
    store
        .commit(&group(MADE_AT + 1, &[]), None)
        .expect("a commit");
    vfs.add_rule(FaultRule::new(Fault::Eio).on(OpKind::SyncData).times(1));
    assert!(matches!(store.sync_log(), Err(Error::Io { .. })));
    assert_eq!(store.ended(), Some("a sync of the log failed"));
    assert!(matches!(store.sync_log(), Err(Error::Ended { .. })));
    assert!(matches!(
        store.commit(&group(MADE_AT + 2, &[]), None),
        Err(Error::Ended { .. })
    ));
    assert!(matches!(store.load(), Err(Error::Ended { .. })));
    // Reads go on.
    assert_eq!(reads(&store, &pages(&[])), Ok(()));
    assert_eq!(store.versions(), (version(MADE_AT + 1), version(MADE_AT)));
    drop(store);
    // The open settles it: with no crash the commit is there.
    let store = open(&vfs, in_order()).expect("the store");
    assert_eq!(store.versions().0, version(MADE_AT + 1));
    assert_eq!(store.ended(), None);
}

#[test]
fn a_sync_of_a_page_file_that_failed_ends_the_session() {
    let vfs = sim(7);
    let store = made(&vfs, in_order());
    let mut load = store.load().expect("a load");
    fill(&mut load, 3, 1);
    vfs.add_rule(FaultRule::new(Fault::Eio).on(OpKind::SyncData).times(1));
    assert!(matches!(load.finish(), Err(Error::Io { .. })));
    assert_eq!(store.ended(), Some("a sync of a page file failed"));
    assert!(matches!(
        store.commit(&group(MADE_AT + 1, &[]), None),
        Err(Error::Ended { .. })
    ));
    assert_eq!(reads(&store, &pages(&[])), Ok(()));
}

/// Every state a crash can leave of `vfs`, or a sample where they are too
/// many.
fn crash_states(vfs: &SimVfs) -> Vec<SimVfs> {
    let image = vfs.crash_image();
    let mut plans = vec![image.lose_all(), image.keep_all()];
    match image.every_plan(32) {
        Some(every) => plans.extend(every),
        None => {
            plans.extend(image.prefixes());
            plans.extend(image.holes());
            plans.extend((0..4).map(|draw| image.sample(draw)));
        }
    }
    (plans.iter())
        .map(|plan| image.recover(plan).expect("a plan of the image"))
        .collect()
}

/// A life of a store: commits, a load that a commit adopts, syncs of the
/// log, and a load that is dropped. Answers the version that was known to
/// be durable when it ended or the power went, and the commits that
/// happened.
fn life(store: &Store) -> (u64, u64) {
    let mut durable = MADE_AT;
    let mut last = MADE_AT;
    let mut step = || -> Result<(), Error> {
        store.commit(&group(MADE_AT + 1, &[]), None)?;
        last = MADE_AT + 1;
        let mut load = store.load()?;
        let adopted = fill_or(&mut load, 3, 5)?;
        let load = load.finish()?;
        store.commit(&group(MADE_AT + 2, &adopted), Some(&load))?;
        last = MADE_AT + 2;
        durable = store.sync_log()?.get();
        let mut dropped = store.load()?;
        fill_or(&mut dropped, 2, 6)?;
        drop(dropped);
        store.commit(&group(MADE_AT + 3, &[]), None)?;
        last = MADE_AT + 3;
        Ok(())
    };
    let _ = step();
    (durable, last)
}

/// As `fill`, in a file system whose power can go.
fn fill_or(load: &mut LoadSession<'_>, count: u32, salt: u8) -> Result<Vec<Adopted>, Error> {
    let mut adopted = Vec::new();
    for _ in 0..count {
        let number = load.number()?;
        let place = load.place()?;
        let image = long_page(number, &payload(number.get(), salt), place).expect("a page");
        load.write(number, place, &image)?;
        adopted.push(Adopted {
            page: number,
            place,
        });
    }
    Ok(adopted)
}

/// Opens what a crash left and holds it to the life before it: the store
/// is at a version from `durable` to `last`, and has the pages of the
/// load exactly where the commit that adopted them is there.
fn settle(after: &SimVfs, durable: u64, last: u64) -> Result<u64, String> {
    let store = open(after, in_order()).map_err(|error| format!("an open: {error}"))?;
    let at = store.versions().0.get();
    if !(durable..=last).contains(&at) {
        return Err(format!(
            "the store is at {at}, not from {durable} to {last}"
        ));
    }
    let more: &[(u32, u8)] = if at >= MADE_AT + 2 {
        &[(PAGES + 1, 5), (PAGES + 2, 5), (PAGES + 3, 5)]
    } else {
        &[]
    };
    reads(&store, &pages(more))?;
    // It goes on: the next commit is taken, and an open finds it.
    (store.commit(&group(at + 1, &[]), None)).map_err(|error| format!("a commit: {error}"))?;
    store
        .sync_log()
        .map_err(|error| format!("a sync: {error}"))?;
    drop(store);
    let store = open(after, in_order()).map_err(|error| format!("an open: {error}"))?;
    if store.versions().0.get() != at + 1 {
        return Err(format!(
            "after a commit the store is at {}",
            store.versions().0
        ));
    }
    reads(&store, &pages(more))?;
    Ok(at)
}

#[test]
fn a_crash_at_any_moment_of_commits_and_loads_leaves_a_store_at_a_commit_that_happened() {
    let mut met = BTreeSet::new();
    let mut states = 0;
    for point in 1.. {
        let vfs = sim(8);
        let store = made(&vfs, in_order());
        vfs.crash_at(CrashPoint::AfterChange(vfs.stats().changes + point));
        let (durable, last) = life(&store);
        let ended = !vfs.is_powered_off();
        drop(store);
        for after in crash_states(&vfs) {
            let at = settle(&after, durable, last)
                .unwrap_or_else(|error| panic!("after change {point}: {error}"));
            met.insert(at);
            states += 1;
        }
        if ended {
            break;
        }
    }
    eprintln!("commits and loads: {states} states settled, at the versions {met:?}");
    assert_eq!(
        met.into_iter().collect::<Vec<_>>(),
        [MADE_AT, MADE_AT + 1, MADE_AT + 2, MADE_AT + 3]
    );
}

#[test]
fn a_crash_at_any_moment_of_an_open_leaves_what_the_next_open_takes() {
    let mut states = 0;
    for point in 1.. {
        let vfs = sim(9);
        let store = made(&vfs, in_order());
        let (durable, last) = life(&store);
        assert_eq!((durable, last), (MADE_AT + 2, MADE_AT + 3));
        store.sync_log().expect("a sync");
        drop(store);
        vfs.crash_at(CrashPoint::AfterChange(vfs.stats().changes + point));
        let opened = open(&vfs, in_order());
        let ended = !vfs.is_powered_off();
        drop(opened);
        for after in crash_states(&vfs) {
            let at = settle(&after, last, last)
                .unwrap_or_else(|error| panic!("after change {point} of an open: {error}"));
            assert_eq!(at, last);
            states += 1;
        }
        if ended {
            break;
        }
    }
    eprintln!("an open: {states} states settled");
    assert!(states > 20);
}

#[test]
fn a_log_that_holds_what_a_later_version_wrote_refuses_the_store_and_nothing_is_cut() {
    let vfs = sim(10);
    let store = made(&vfs, in_order());
    store
        .commit(&group(MADE_AT + 1, &[]), None)
        .expect("a commit");
    store.sync_log().expect("a sync");
    let (_, log_id) = (store.versions(), 2);
    drop(store);
    // A record of the kind 9 in a frame whose checksum holds, and the
    // group of the next commit behind it.
    let name = numbered_name(lignin_format::FileId::new(log_id).expect("an id"), "log");
    let path = dir().join(LOG_DIR).join(name);
    let file = (vfs.open(&path, OpenMode::Append(Create::Never))).expect("the file of the log");
    let mut later = Vec::new();
    write_record(&[9, 0xAA], &mut later).expect("a frame");
    file.append(&later).expect("an append");
    file.append(&group(MADE_AT + 2, &[])).expect("an append");
    drop(file);
    let before = vfs.fingerprint();
    match open(&vfs, in_order()) {
        Err(Error::LaterVersion { what }) => assert!(what.contains("log"), "{what}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(vfs.fingerprint(), before, "nothing was cut or changed");
    // A store without the rule takes it for the end of the log, and the
    // commit behind it is gone for good.
    let without = Options {
        rules: Rules::ALL.without(Rule::KnownKinds),
        ..in_order()
    };
    let store = open(&vfs, without).expect("the store");
    assert_eq!(store.versions().0, version(MADE_AT + 1));
    drop(store);
    assert_ne!(vfs.fingerprint(), before);
    let store = open(&vfs, in_order()).expect("the store");
    assert_eq!(store.versions().0, version(MADE_AT + 1));
}

// The write-back.

/// A write-back of `store` that covers the commit `covers`: it writes the
/// pages `rewrite` again and `new` new pages, all with `salt` in their
/// bytes, and gives `give_up` up. Page 1 is its top. Answers the
/// write-back in force and the numbers of its new pages.
fn write_back<'s>(
    store: &'s Store,
    covers: u64,
    rewrite: &[u32],
    new: u32,
    give_up: &[u32],
    salt: u8,
) -> Result<(Made<'s>, Vec<u32>), Error> {
    let mut session = store.write_back()?;
    let counter = Counter::at(Identity::new(COUNTER + covers).expect("an identity"));
    let mut value = WriteBack::new(version(covers), counter);
    for &number in rewrite {
        let place = session.place()?;
        let image = long_page(page(number), &payload(number, salt), place).expect("a page");
        value.image(page(number), place, image);
    }
    let mut numbers = Vec::new();
    for _ in 0..new {
        let number = session.number()?;
        let place = session.place()?;
        let image = long_page(number, &payload(number.get(), salt), place).expect("a page");
        value.image(number, place, image);
        numbers.push(number.get());
    }
    for &number in give_up {
        value.give_up(page(number));
    }
    value.top(page(1), 1);
    Ok((session.carry_out(&value)?, numbers))
}

/// The pages of a store, by number, with the salt of their bytes.
type Expected = std::collections::BTreeMap<u32, u8>;

fn expected(pages: &Expected) -> Vec<(u32, u8)> {
    pages
        .iter()
        .map(|(number, salt)| (*number, *salt))
        .collect()
}

fn made_pages() -> Expected {
    (1..=PAGES).map(|number| (number, 0)).collect()
}

#[test]
fn a_write_back_keeps_the_images_of_its_top_from_what_it_was_given() {
    let vfs = sim(19);
    let store = made(&vfs, in_order());
    store
        .commit(&group(MADE_AT + 1, &[]), None)
        .expect("a commit");
    // The page 1 is in the pool: the write-back names it in its top and
    // writes no image of it.
    (store.view().page(page(1))).expect("a page");

    // A write-back of four pages, two of them of its top, which it names
    // in another order than that of their numbers.
    let mut session = store.write_back().expect("a session");
    let counter = Counter::at(Identity::new(COUNTER + MADE_AT + 1).expect("an identity"));
    let mut value = WriteBack::new(version(MADE_AT + 1), counter);
    let mut places = Vec::new();
    for number in [2, 3, 5, 7] {
        let place = session.place().expect("a place");
        let image = long_page(page(number), &payload(number, 1), place).expect("a page");
        value.image(page(number), place, image);
        places.push((number, place));
    }
    for (number, level) in [(7, 2), (1, 1), (3, 2)] {
        value.top(page(number), level);
    }
    let made = session.carry_out(&value).expect("a write-back");

    // The hand-over keeps the top with no read: the images of the pages
    // 3 and 7 are those that the write-back was given. The pool has
    // their frames, and none of the pages that are not of the top.
    let before = store.stats().brought_in;
    let view = made.hand_over().expect("a hand-over");
    assert_eq!(store.stats().brought_in, before);
    for (number, place) in &places {
        let of_the_top = [3, 7].contains(number);
        assert_eq!(store.core.pool.holds(*place), of_the_top, "page {number}");
    }
    for number in [1, 3, 7] {
        (view.page(page(number))).expect("a page of the top");
    }
    assert_eq!(store.stats().brought_in, before);
    // A page that is not of the top is read from its file.
    (view.page(page(5))).expect("a page");
    assert_eq!(store.stats().brought_in, before + 1);
    let mut all = made_pages();
    all.extend([(2, 1), (3, 1), (5, 1), (7, 1)]);
    assert_eq!(reads(&store, &expected(&all)), Ok(()));
}

#[test]
fn a_write_back_is_in_force_once_its_record_is_durable_and_an_open_applies_it() {
    let vfs = sim(11);
    let store = made(&vfs, in_order());
    store
        .commit(&group(MADE_AT + 1, &[]), None)
        .expect("a commit");
    let older = store.view();
    let epoch = older.epoch();
    let (made, new) = write_back(&store, MADE_AT + 1, &[2, 5], 1, &[7], 1).expect("a write-back");
    assert_eq!(new, [PAGES + 1]);
    // The log was made durable up to the commit it covers.
    assert_eq!(store.versions().1, version(MADE_AT + 1));
    // Until the hand-over the newest state is the one before.
    assert_eq!(reads(&store, &pages(&[])), Ok(()));
    let view = made.hand_over().expect("a hand-over");
    let mut after = made_pages();
    after.remove(&7);
    after.extend([(2, 1), (5, 1), (PAGES + 1, 1)]);
    assert_eq!(reads(&store, &expected(&after)), Ok(()));
    assert_eq!(view.epoch(), epoch.next().expect("an epoch"));
    assert_eq!(view.kept(), 1, "the page of the top");
    // A view that was taken before reads the state it was taken of.
    assert_eq!(older.numbers().count(), PAGES as usize);
    let old = older.page(page(2)).expect("page 2 as it was");
    assert_eq!(
        LongPage::from_opened(&old).map(|long| long.bytes().to_vec()),
        Ok(payload(2, 0))
    );
    drop(old);
    drop((older, view));
    drop(store);

    let store = open(&vfs, in_order()).expect("the store");
    assert_eq!(reads(&store, &expected(&after)), Ok(()));
    assert_eq!(store.view().epoch(), epoch.next().expect("an epoch"));
    // The number that was given up is given out again, and the places
    // that the write-back replaced are free for the next one.
    let mut session = store.write_back().expect("a write-back");
    assert_eq!(session.number().expect("a number"), page(7));
}

#[test]
fn a_write_back_covers_no_commit_that_has_not_happened_and_one_at_a_time_waits() {
    let vfs = sim(12);
    let store = made(&vfs, in_order());
    match write_back(&store, MADE_AT + 1, &[2], 0, &[], 1) {
        Err(Error::Refused(Refusal::Ahead { covers, last })) => {
            assert_eq!((covers, last), (version(MADE_AT + 1), version(MADE_AT)));
        }
        other => panic!("{:?}", other.map(|(_, new)| new)),
    }
    // Its places are free again: the next is given the same.
    let (first, _) = write_back(&store, MADE_AT, &[2], 0, &[], 1).expect("a write-back");
    // The next write-back waits for the hand-over of the one before.
    assert!(matches!(
        write_back(&store, MADE_AT, &[3], 0, &[], 2),
        Err(Error::NotReady { .. })
    ));
    first.hand_over().expect("a hand-over");
    let (second, _) = write_back(&store, MADE_AT, &[3], 0, &[], 2).expect("a write-back");
    second.hand_over().expect("a hand-over");
    let mut after = made_pages();
    after.extend([(2, 1), (3, 2)]);
    assert_eq!(reads(&store, &expected(&after)), Ok(()));
}

#[test]
fn a_write_back_that_could_not_be_written_is_not_made_and_is_made_again() {
    let vfs = sim(13);
    let store = made(&vfs, in_order());
    // The write of its images is refused: nothing names them, the session
    // goes on, and the same write-back is then made.
    vfs.add_rule(FaultRule::new(Fault::Enospc).on(OpKind::Write).times(1));
    assert!(matches!(
        write_back(&store, MADE_AT, &[2, 3], 1, &[], 1),
        Err(Error::Io { .. })
    ));
    assert_eq!(store.ended(), None);
    assert_eq!(reads(&store, &pages(&[])), Ok(()));
    let (made, new) = write_back(&store, MADE_AT, &[2, 3], 1, &[], 1).expect("a write-back");
    made.hand_over().expect("a hand-over");
    let mut after = made_pages();
    after.extend([(2, 1), (3, 1), (new[0], 1)]);
    assert_eq!(reads(&store, &expected(&after)), Ok(()));
    drop(store);
    let store = open(&vfs, in_order()).expect("the store");
    assert_eq!(reads(&store, &expected(&after)), Ok(()));

    // A sync of its page file that is refused ends the session.
    vfs.add_rule(FaultRule::new(Fault::Eio).on(OpKind::SyncData).times(1));
    assert!(matches!(
        write_back(&store, MADE_AT, &[4], 0, &[], 2),
        Err(Error::Io { .. })
    ));
    assert_eq!(store.ended(), Some("a sync of a page file failed"));
    assert!(matches!(store.write_back(), Err(Error::Ended { .. })));
    assert_eq!(reads(&store, &expected(&after)), Ok(()));
    drop(store);

    // A sync of the journal that is refused: whether the write-back is in
    // force is not known, and the session has ended. The open settles it.
    let store = open(&vfs, in_order()).expect("the store");
    vfs.add_rule(
        FaultRule::new(Fault::Eio)
            .on(OpKind::SyncData)
            .skip(1)
            .times(1),
    );
    assert!(matches!(
        write_back(&store, MADE_AT, &[4], 0, &[], 2),
        Err(Error::Unsettled { .. })
    ));
    assert!(store.ended().is_some());
    drop(store);
    let store = open(&vfs, in_order()).expect("the store");
    let mut settled = after.clone();
    settled.insert(4, 2);
    assert_eq!(reads(&store, &expected(&settled)), Ok(()));
}

/// A life of a store with two write-backs: a commit, a write-back of it, a
/// commit that adopts a load, a write-back that covers it and writes one
/// of the adopted pages again, and a commit. What it reached is in `at`.
#[derive(Debug, Default)]
struct Reached {
    /// The version that was known to be durable, and the last commit.
    durable: u64,
    last: u64,
    /// The write-backs that were answered as in force.
    in_force: u32,
    /// The pages the load wrote, once it had them.
    adopted: Vec<u32>,
}

fn life_with_write_backs(store: &Store, reached: &mut Reached) -> Result<(), Error> {
    (reached.durable, reached.last) = (MADE_AT, MADE_AT);
    store.commit(&group(MADE_AT + 1, &[]), None)?;
    reached.last = MADE_AT + 1;
    let (first, _) = write_back(store, MADE_AT + 1, &[2, 5], 1, &[7], 1)?;
    (reached.in_force, reached.durable) = (1, MADE_AT + 1);
    first.hand_over()?;
    let mut load = store.load()?;
    let adopted = fill_or(&mut load, 2, 5)?;
    reached.adopted = adopted.iter().map(|adopted| adopted.page.get()).collect();
    let load = load.finish()?;
    store.commit(&group(MADE_AT + 2, &adopted), Some(&load))?;
    reached.last = MADE_AT + 2;
    let (second, _) = write_back(
        store,
        MADE_AT + 2,
        &[reached.adopted[0], PAGES + 1],
        0,
        &[],
        2,
    )?;
    (reached.in_force, reached.durable) = (2, MADE_AT + 2);
    second.hand_over()?;
    store.commit(&group(MADE_AT + 3, &[]), None)?;
    reached.last = MADE_AT + 3;
    Ok(())
}

/// The pages of the store after `records` write-backs of the life, at
/// the version `at`.
fn pages_of_the_life(records: u64, at: u64, adopted: &[u32]) -> Expected {
    let mut pages = made_pages();
    if records >= 1 {
        pages.remove(&7);
        pages.extend([(2, 1), (5, 1), (PAGES + 1, 1)]);
    }
    if at >= MADE_AT + 2 {
        pages.extend(adopted.iter().map(|number| (*number, 5)));
    }
    if records >= 2 {
        pages.extend([(adopted[0], 2), (PAGES + 1, 2)]);
    }
    pages
}

/// Opens what a crash left of the life and holds it to what the life
/// reached. Answers the write-backs that the open found and its version.
fn settle_life(after: &SimVfs, reached: &Reached, first: u64) -> Result<(u64, u64), String> {
    let store = open(after, in_order()).map_err(|error| format!("an open: {error}"))?;
    let at = store.versions().0.get();
    let records = store.view().epoch().get() - first;
    if !(reached.durable..=reached.last).contains(&at) {
        return Err(format!(
            "the store is at {at}, not from {} to {}",
            reached.durable, reached.last
        ));
    }
    if records < u64::from(reached.in_force) || records > 2 {
        return Err(format!(
            "{records} write-backs are there, and {} were in force",
            reached.in_force
        ));
    }
    // A record covers no commit that the log does not have.
    if at < MADE_AT + records {
        return Err(format!("{records} write-backs at the version {at}"));
    }
    let pages = pages_of_the_life(records, at, &reached.adopted);
    reads(&store, &expected(&pages))?;
    // It goes on: a commit, a write-back of it, and an open finds both.
    (store.commit(&group(at + 1, &[]), None)).map_err(|error| format!("a commit: {error}"))?;
    let (made, _) = write_back(&store, at + 1, &[1], 0, &[], 9)
        .map_err(|error| format!("a write-back: {error}"))?;
    made.hand_over()
        .map_err(|error| format!("a hand-over: {error}"))?;
    drop(store);
    let store = open(after, in_order()).map_err(|error| format!("an open: {error}"))?;
    let mut pages = pages;
    pages.insert(1, 9);
    reads(&store, &expected(&pages))?;
    Ok((records, at))
}

#[test]
fn a_crash_at_any_moment_of_write_backs_leaves_the_state_of_the_records_that_are_durable() {
    let mut met = BTreeSet::new();
    let mut states = 0;
    for point in 1.. {
        let vfs = sim(14);
        let store = made(&vfs, in_order());
        let first = store.view().epoch().get();
        vfs.crash_at(CrashPoint::AfterChange(vfs.stats().changes + point));
        let mut reached = Reached::default();
        let lived = life_with_write_backs(&store, &mut reached);
        let ended = !vfs.is_powered_off();
        drop(store);
        for after in crash_states(&vfs) {
            let found = settle_life(&after, &reached, first)
                .unwrap_or_else(|error| panic!("after change {point}: {error}\n{reached:?}"));
            met.insert(found);
            states += 1;
        }
        if ended {
            lived.expect("a life with no crash");
            break;
        }
    }
    eprintln!("write-backs: {states} states settled, as (write-backs, version): {met:?}");
    let records: BTreeSet<u64> = met.iter().map(|(records, _)| *records).collect();
    assert_eq!(records.into_iter().collect::<Vec<_>>(), [0, 1, 2]);
    assert!(met.contains(&(2, MADE_AT + 3)));
}

// The base.

fn manifest_of(vfs: &SimVfs) -> lignin_format::v2::manifest::Manifest {
    (read_manifest(vfs, &dir()).expect("a manifest")).expect("a manifest")
}

fn journal_files(vfs: &SimVfs) -> Vec<u32> {
    (manifest_of(vfs).files.iter())
        .filter(|file| file.kind() == FileKind::Journal)
        .map(|file| file.number())
        .collect()
}

#[test]
fn a_base_is_the_table_as_its_last_record_left_it() {
    let vfs = sim(15);
    let store = made(&vfs, in_order());
    let first = store.view().epoch();
    store
        .commit(&group(MADE_AT + 1, &[]), None)
        .expect("a commit");
    let (made, _) = write_back(&store, MADE_AT + 1, &[2, 5], 1, &[7], 1).expect("a write-back");
    // A base waits for the hand-over of a write-back that is in force.
    assert!(matches!(store.base(), Err(Error::NotReady { .. })));
    made.hand_over().expect("a hand-over");
    let (load, adopted) = loaded(&store, 2, 5);
    (store.commit(&group(MADE_AT + 2, &adopted), Some(&load))).expect("a commit");
    drop(load);
    let journal_before = journal_files(&vfs);
    store.base().expect("a base");
    store.verify().expect("a whole store");

    // The manifest names the epoch and the commit of the last record. The
    // pages that the commit after it adopted are not in the base.
    let manifest = manifest_of(&vfs);
    assert_eq!(manifest.base.epoch, first.next().expect("an epoch"));
    assert_eq!(manifest.base.covers, version(MADE_AT + 1));
    assert_eq!(manifest.base.pages, Some(page(PAGES + 1)));
    // The journal goes on in a file of its own, and the one before is
    // gone.
    let journal_after = journal_files(&vfs);
    assert_eq!(journal_after.len(), 1);
    assert!(journal_after[0] > journal_before[0]);
    assert_eq!(manifest.base.journal.file.get(), journal_after[0]);
    let mut pages = made_pages();
    pages.remove(&7);
    pages.extend([(2, 1), (5, 1), (PAGES + 1, 1)]);
    pages.extend(adopted.iter().map(|adopted| (adopted.page.get(), 5)));
    assert_eq!(reads(&store, &expected(&pages)), Ok(()));
    store.sync_log().expect("a sync");
    drop(store);

    // An open reads the base and no record, and the group brings the
    // adopted pages.
    let store = open(&vfs, in_order()).expect("the store");
    assert_eq!(store.view().epoch(), first.next().expect("an epoch"));
    assert_eq!(store.versions().0, version(MADE_AT + 2));
    assert_eq!(reads(&store, &expected(&pages)), Ok(()));
    // Write-backs and bases go on, and the places of the bases before
    // are used again.
    for round in 0..4 {
        let covers = MADE_AT + 2;
        let (made, _) =
            write_back(&store, covers, &[3, 4], 0, &[], 10 + round).expect("a write-back");
        made.hand_over().expect("a hand-over");
        store.base().expect("a base");
        pages.extend([(3, 10 + round), (4, 10 + round)]);
    }
    assert_eq!(reads(&store, &expected(&pages)), Ok(()));
    let extent = (manifest_of(&vfs).files.iter())
        .find(|file| file.kind() == FileKind::Pages)
        .expect("a page file")
        .valid_len();
    assert!(
        extent < 60 * 4_096,
        "five bases and their pages lie in {extent} bytes: places are used again"
    );
    drop(store);
    let store = open(&vfs, in_order()).expect("the store");
    assert_eq!(reads(&store, &expected(&pages)), Ok(()));
}

#[test]
fn a_record_whose_append_failed_waits_for_the_file_that_a_base_begins() {
    let vfs = sim(16);
    let store = made(&vfs, in_order());
    vfs.add_rule(
        FaultRule::new(Fault::Enospc)
            .on(OpKind::Append)
            .times(1)
            .torn_append(false),
    );
    assert!(matches!(
        write_back(&store, MADE_AT, &[2], 0, &[], 1),
        Err(Error::Io { .. })
    ));
    // The write-back was not made, and the session goes on.
    assert_eq!(store.ended(), None);
    assert_eq!(reads(&store, &pages(&[])), Ok(()));
    // The journal takes no record in the file whose append failed.
    assert!(matches!(
        write_back(&store, MADE_AT, &[2], 0, &[], 1),
        Err(Error::NotReady { .. })
    ));
    store.base().expect("a base");
    let (made, _) = write_back(&store, MADE_AT, &[2], 0, &[], 1).expect("a write-back");
    made.hand_over().expect("a hand-over");
    let mut after = made_pages();
    after.insert(2, 1);
    assert_eq!(reads(&store, &expected(&after)), Ok(()));
    drop(store);
    let store = open(&vfs, in_order()).expect("the store");
    assert_eq!(reads(&store, &expected(&after)), Ok(()));
}

#[test]
fn a_base_that_was_not_installed_leaves_the_one_before_in_force() {
    for op in [OpKind::Write, OpKind::Rename, OpKind::SyncAll] {
        let vfs = sim(17);
        let store = made(&vfs, in_order());
        let (made, _) = write_back(&store, MADE_AT, &[2], 0, &[], 1).expect("a write-back");
        made.hand_over().expect("a hand-over");
        let before = manifest_of(&vfs);
        vfs.add_rule(FaultRule::new(Fault::Eio).on(op).times(1));
        let refused = store.base();
        let said = match op {
            // A rename that was refused leaves the replacement in doubt:
            // the next call settles it, and finds the base before in
            // force.
            OpKind::Rename => matches!(refused, Err(Error::NotReady { .. })),
            _ => matches!(refused, Err(Error::Io { .. })),
        };
        assert!(said, "{op:?}: {refused:?}");
        assert_eq!(manifest_of(&vfs), before, "{op:?}");
        let mut after = made_pages();
        after.insert(2, 1);
        assert_eq!(reads(&store, &expected(&after)), Ok(()), "{op:?}");
        if store.ended().is_none() {
            // The session goes on, and the base is made at the next turn.
            store.base().expect("a base");
            assert_ne!(manifest_of(&vfs), before, "{op:?}");
            store.verify().expect("a whole store");
        }
        drop(store);
        let store = open(&vfs, in_order()).expect("the store");
        assert_eq!(reads(&store, &expected(&after)), Ok(()), "{op:?}");
    }
}

fn life_with_bases(store: &Store, reached: &mut Reached) -> Result<(), Error> {
    (reached.durable, reached.last) = (MADE_AT, MADE_AT);
    store.commit(&group(MADE_AT + 1, &[]), None)?;
    reached.last = MADE_AT + 1;
    let (first, _) = write_back(store, MADE_AT + 1, &[2, 5], 1, &[7], 1)?;
    (reached.in_force, reached.durable) = (1, MADE_AT + 1);
    first.hand_over()?;
    store.base()?;
    let mut load = store.load()?;
    let adopted = fill_or(&mut load, 2, 5)?;
    reached.adopted = adopted.iter().map(|adopted| adopted.page.get()).collect();
    let load = load.finish()?;
    store.commit(&group(MADE_AT + 2, &adopted), Some(&load))?;
    reached.last = MADE_AT + 2;
    let (second, _) = write_back(
        store,
        MADE_AT + 2,
        &[reached.adopted[0], PAGES + 1],
        0,
        &[],
        2,
    )?;
    (reached.in_force, reached.durable) = (2, MADE_AT + 2);
    second.hand_over()?;
    store.base()?;
    store.commit(&group(MADE_AT + 3, &[]), None)?;
    reached.last = MADE_AT + 3;
    Ok(())
}

#[test]
fn a_crash_at_any_moment_of_bases_leaves_the_state_of_the_records_that_are_durable() {
    let mut met = BTreeSet::new();
    let mut states = 0;
    for point in 1.. {
        let vfs = sim(18);
        let store = made(&vfs, in_order());
        let first = store.view().epoch().get();
        vfs.crash_at(CrashPoint::AfterChange(vfs.stats().changes + point));
        let mut reached = Reached::default();
        let lived = life_with_bases(&store, &mut reached);
        let ended = !vfs.is_powered_off();
        drop(store);
        for after in crash_states(&vfs) {
            let found = settle_life(&after, &reached, first)
                .unwrap_or_else(|error| panic!("after change {point}: {error}\n{reached:?}"));
            met.insert(found);
            states += 1;
        }
        if ended {
            lived.expect("a life with no crash");
            break;
        }
    }
    eprintln!("bases: {states} states settled, as (write-backs, version): {met:?}");
    let records: BTreeSet<u64> = met.iter().map(|(records, _)| *records).collect();
    assert_eq!(records.into_iter().collect::<Vec<_>>(), [0, 1, 2]);
    assert!(met.contains(&(2, MADE_AT + 3)));
}

// The numbers of the store's own, and the fillers.

/// Whether the table of the newest state of `store` has a page under
/// `number`, shown to a reader or not.
fn in_table(store: &Store, number: u32) -> bool {
    store.view().table().place(page(number)).is_some()
}

/// A load of `store` that is given every number up to the first border
/// of a directory range and two beyond it. Answers it with the last two.
fn load_over_the_border(store: &Store) -> (LoadSession<'_>, [u32; 2]) {
    let mut load = store.load().expect("a load");
    let mut last = [0; 2];
    for _ in PAGES + 1..RANGE + 2 {
        let number = load.number().expect("a number").get();
        assert_ne!(number, RANGE, "the border's own number is given to nobody");
        last = [last[1], number];
    }
    (load, last)
}

#[test]
fn a_write_back_that_crosses_a_directory_range_writes_the_filler_below_it() {
    let vfs = sim(19);
    let store = made(&vfs, in_order());
    let (load, last) = load_over_the_border(&store);
    assert_eq!(last, [RANGE + 1, RANGE + 2]);
    // The write-back's new page lies beyond the border: the range below
    // it is given its filler in the same record.
    let (made, new) = write_back(&store, MADE_AT, &[], 1, &[], 1).expect("a write-back");
    assert_eq!(new, [RANGE + 3]);
    made.hand_over().expect("a hand-over");
    // The new page is in the pool from the hand-over on (W16). The
    // filler is the store's own, and no frame of it is.
    let lies = |number: u32| (store.view().table().place(page(number))).expect("a place");
    assert!(store.core.pool.holds(lies(RANGE + 3)));
    assert!(!store.core.pool.holds(lies(RANGE)));
    let above = pages(&[(RANGE + 3, 1)]);
    assert_eq!(reads(&store, &above), Ok(()));
    assert!(in_table(&store, RANGE), "the filler");
    // No reader is shown it.
    assert!(matches!(
        store.view().page(page(RANGE)),
        Err(Error::NoPage { .. })
    ));
    assert!(matches!(
        store.keep_top(&[(page(RANGE), 1)]),
        Err(Error::NoPage { .. })
    ));
    // The load that held the numbers is dropped: they are given again.
    drop(load);
    let mut session = store.write_back().expect("a write-back");
    assert_eq!(session.number().expect("a number"), page(PAGES + 1));
    drop(session);
    // The base of that table has two directory pages.
    store.base().expect("a base");
    let manifest = manifest_of(&vfs);
    assert_eq!(manifest.base.directory.len(), 2);
    assert_eq!(manifest.base.pages, Some(page(RANGE + 3)));
    drop(store);
    let store = open(&vfs, in_order()).expect("the store");
    assert_eq!(reads(&store, &above), Ok(()));
    assert!(in_table(&store, RANGE));

    // No maker's write-back takes or gives up the number.
    for refused in [
        write_back(&store, MADE_AT, &[RANGE], 0, &[], 3).map(|_| ()),
        write_back(&store, MADE_AT, &[], 0, &[RANGE], 3).map(|_| ()),
    ] {
        match refused {
            Err(Error::Refused(Refusal::ForeignPage { page: refused })) => {
                assert_eq!(refused, page(RANGE));
            }
            other => panic!("{other:?}"),
        }
    }
    // The write-back that brings the highest page back below the border
    // gives the filler up, and the base has one directory page again.
    let (made, _) = write_back(&store, MADE_AT, &[], 0, &[RANGE + 3], 2).expect("a write-back");
    made.hand_over().expect("a hand-over");
    assert_eq!(reads(&store, &pages(&[])), Ok(()));
    assert!(!in_table(&store, RANGE));
    store.base().expect("a base");
    assert_eq!(manifest_of(&vfs).base.directory.len(), 1);
    drop(store);
    let store = open(&vfs, in_order()).expect("the store");
    assert_eq!(reads(&store, &pages(&[])), Ok(()));
}

#[test]
fn a_commit_that_adopts_a_page_beyond_the_border_is_given_its_filler_by_the_write_back_that_covers_it(
) {
    let vfs = sim(20);
    let store = made(&vfs, in_order());
    let (mut load, last) = load_over_the_border(&store);
    // The load writes one page, under its last number.
    let place = load.place().expect("a place");
    let number = page(last[1]);
    let image = long_page(number, &payload(last[1], 4), place).expect("a page");
    load.write(number, place, &image).expect("a write");
    let load = load.finish().expect("a load that ended");
    let adopted = [Adopted {
        page: number,
        place,
    }];
    (store.commit(&group(MADE_AT + 1, &adopted), Some(&load))).expect("a commit");
    drop(load);
    let above = pages(&[(last[1], 4)]);
    assert_eq!(reads(&store, &above), Ok(()));
    // No record covers the commit yet: the base is of the table without
    // the page, and has no filler.
    assert!(!in_table(&store, RANGE));
    store.base().expect("a base");
    assert_eq!(manifest_of(&vfs).base.directory.len(), 1);
    // A write-back that does not cover the commit writes none either.
    let (made, _) = write_back(&store, MADE_AT, &[2], 0, &[], 1).expect("a write-back");
    made.hand_over().expect("a hand-over");
    assert!(!in_table(&store, RANGE));
    // The one that covers it does, and the base has two directory pages.
    let (made, _) = write_back(&store, MADE_AT + 1, &[3], 0, &[], 1).expect("a write-back");
    made.hand_over().expect("a hand-over");
    assert!(in_table(&store, RANGE));
    store.base().expect("a base");
    assert_eq!(manifest_of(&vfs).base.directory.len(), 2);
    let mut after = made_pages();
    after.extend([(2, 1), (3, 1), (last[1], 4)]);
    assert_eq!(reads(&store, &expected(&after)), Ok(()));
    drop(store);
    let store = open(&vfs, in_order()).expect("the store");
    assert_eq!(reads(&store, &expected(&after)), Ok(()));
}

#[test]
fn a_crash_while_a_write_back_crosses_a_directory_range_leaves_no_range_without_a_page() {
    let mut met = BTreeSet::new();
    let mut states = 0;
    for point in 1.. {
        let vfs = sim(21);
        let store = made(&vfs, in_order());
        // As if a load held every number up to the border, which
        // `a_write_back_that_crosses_a_directory_range_writes_the_filler_below_it`
        // does in full: the next numbers lie at the border.
        (store.state().ledger).begin_numbers_at(page(RANGE - 1));
        vfs.crash_at(CrashPoint::AfterChange(vfs.stats().changes + point));
        let lived = (|| -> Result<(), Error> {
            let (made, new) = write_back(&store, MADE_AT, &[], 2, &[], 1)?;
            assert_eq!(new, [RANGE - 1, RANGE + 1]);
            made.hand_over()?;
            store.base()?;
            let (made, _) = write_back(&store, MADE_AT, &[], 0, &[RANGE + 1], 2)?;
            made.hand_over()?;
            store.base()
        })();
        let ended = !vfs.is_powered_off();
        drop(store);
        for after in crash_states(&vfs) {
            let settle = || -> Result<bool, String> {
                let store = open(&after, in_order()).map_err(|error| error.to_string())?;
                let below = in_table(&store, RANGE - 1);
                let above = in_table(&store, RANGE + 1);
                // The filler is there exactly where the page beyond the
                // border is.
                if in_table(&store, RANGE) != above {
                    return Err(format!(
                        "the filler is not where the page above is: {above}"
                    ));
                }
                let more: Vec<(u32, u8)> = [(RANGE - 1, below), (RANGE + 1, above)]
                    .into_iter()
                    .filter(|(_, there)| *there)
                    .map(|(number, _)| (number, 1))
                    .collect();
                let more = &more[..];
                reads(&store, &pages(more))?;
                // A base of what was found is written, and read again.
                store.base().map_err(|error| format!("a base: {error}"))?;
                drop(store);
                let store = open(&after, in_order()).map_err(|error| error.to_string())?;
                reads(&store, &pages(more))?;
                Ok(above)
            };
            met.insert(settle().unwrap_or_else(|error| panic!("after change {point}: {error}")));
            states += 1;
        }
        if ended {
            lived.expect("a life with no crash");
            break;
        }
    }
    eprintln!("a crossing of a directory range: {states} states settled");
    assert_eq!(met.into_iter().collect::<Vec<_>>(), [false, true]);
}

#[test]
fn a_making_whose_pages_lie_beyond_a_border_writes_the_filler_below_them() {
    for point in 0.. {
        let vfs = sim(22);
        let lived = (|| -> Result<Store, Error> {
            let mut making = Store::make(Arc::new(vfs.clone()), &dir(), in_order())?;
            vfs.sync_dir(Path::new("/")).map_err(|error| Error::Io {
                doing: "syncing the root",
                error,
            })?;
            if point > 0 {
                vfs.crash_at(CrashPoint::AfterChange(vfs.stats().changes + point));
            }
            // It asks for a number beyond the border, and writes only the
            // page of that one.
            let mut number = making.number()?;
            while number.get() <= RANGE {
                assert_ne!(number.get(), RANGE);
                number = making.number()?;
            }
            let place = making.place()?;
            let image = long_page(number, &payload(number.get(), 3), place).expect("a page");
            making.write(number, place, &image)?;
            making.finish(First {
                covers: version(MADE_AT),
                counter: Counter::at(Identity::new(COUNTER).expect("an identity")),
                flat_root: None,
            })
        })();
        let whole = |store: &Store| -> Result<(), String> {
            reads(store, &[(RANGE + 1, 3)])?;
            if !in_table(store, RANGE) {
                return Err("the range below the page has no filler".to_owned());
            }
            store.base().map_err(|error| format!("a base: {error}"))
        };
        if point == 0 {
            // With no crash: the store, its filler, and two directory
            // pages.
            let store = lived.expect("a store");
            assert_eq!(whole(&store), Ok(()));
            assert_eq!(manifest_of(&vfs).base.directory.len(), 2);
            continue;
        }
        let ended = !vfs.is_powered_off();
        drop(lived);
        for after in crash_states(&vfs) {
            match open(&after, in_order()) {
                Ok(store) => assert_eq!(whole(&store), Ok(()), "after change {point}"),
                Err(Error::Unfinished | Error::NoStore) => {}
                Err(other) => panic!("after change {point}: {other}"),
            }
        }
        if ended {
            break;
        }
    }
}

// What an open refuses.

/// Appends `bytes` to the file `number` of the log or of the journal by
/// hand, as no session of the store does.
fn tail(vfs: &SimVfs, sub: &str, extension: &str, number: u32, bytes: &[u8]) {
    let name = numbered_name(
        lignin_format::FileId::new(number).expect("an id"),
        extension,
    );
    let file = (vfs.open(&dir().join(sub).join(name), OpenMode::Append(Create::Never)))
        .expect("a file of the store");
    file.append(bytes).expect("an append");
}

fn log_file(vfs: &SimVfs) -> u32 {
    (manifest_of(vfs).files.iter())
        .rev()
        .find(|file| file.kind() == FileKind::Log)
        .expect("a file of the log")
        .number()
}

#[test]
fn a_journal_that_holds_what_a_later_version_wrote_refuses_the_store_and_nothing_is_cut() {
    let vfs = sim(23);
    let store = made(&vfs, in_order());
    let (made, _) = write_back(&store, MADE_AT, &[2], 0, &[], 1).expect("a write-back");
    made.hand_over().expect("a hand-over");
    drop(store);
    // A record of the kind 9 in a frame whose checksum holds.
    let mut later = Vec::new();
    write_record(&[9, 1, 0, 0, 0, 0, 0xAA], &mut later).expect("a frame");
    tail(&vfs, JOURNAL_DIR, "jnl", journal_files(&vfs)[0], &later);
    let before = vfs.fingerprint();
    match open(&vfs, in_order()) {
        Err(Error::LaterVersion { what }) => assert_eq!(what, "a record of the journal"),
        other => panic!("{other:?}"),
    }
    assert_eq!(vfs.fingerprint(), before, "nothing was cut or changed");
    // A store without the rule takes it for the end of the journal.
    let without = Options {
        rules: Rules::ALL.without(Rule::KnownKinds),
        ..in_order()
    };
    let store = open(&vfs, without).expect("the store");
    let mut after = made_pages();
    after.insert(2, 1);
    assert_eq!(reads(&store, &expected(&after)), Ok(()));
    drop(store);
    assert_ne!(vfs.fingerprint(), before);
}

#[test]
fn a_commit_that_adopts_what_the_table_has_otherwise_is_damage() {
    let place_of = |store: &Store, number: u32| {
        (store.view().table().place(page(number))).expect("a page of the store")
    };
    // The same number at the same place: nothing new, and the store
    // opens.
    let vfs = sim(24);
    let store = made(&vfs, in_order());
    let agrees = Adopted {
        page: page(3),
        place: place_of(&store, 3),
    };
    let taken = place_of(&store, 4);
    drop(store);
    tail(
        &vfs,
        LOG_DIR,
        "log",
        log_file(&vfs),
        &group(MADE_AT + 1, &[agrees]),
    );
    let store = open(&vfs, in_order()).expect("the store");
    assert_eq!(store.versions().0, version(MADE_AT + 1));
    assert_eq!(reads(&store, &pages(&[])), Ok(()));
    drop(store);

    // The same number at another place, and the same place under another
    // number.
    for (adopted, what) in [
        (
            Adopted {
                page: page(3),
                place: Place::new(1, 500).expect("a place"),
            },
            "has at another place",
        ),
        (
            Adopted {
                page: page(77),
                place: taken,
            },
            "a place that another page has",
        ),
    ] {
        let vfs = sim(24);
        drop(made(&vfs, in_order()));
        tail(
            &vfs,
            LOG_DIR,
            "log",
            log_file(&vfs),
            &group(MADE_AT + 1, &[adopted]),
        );
        let before = vfs.fingerprint();
        match open(&vfs, in_order()) {
            Err(Error::Damaged { what: found }) => assert!(found.contains(what), "{found}"),
            other => panic!("{what}: {other:?}"),
        }
        assert_eq!(vfs.fingerprint(), before, "{what}");
    }
    // Two commits that adopt one place.
    let vfs = sim(24);
    drop(made(&vfs, in_order()));
    let at = Place::new(1, 500).expect("a place");
    for (raw, number) in [(MADE_AT + 1, 70), (MADE_AT + 2, 71)] {
        let adopted = Adopted {
            page: page(number),
            place: at,
        };
        tail(
            &vfs,
            LOG_DIR,
            "log",
            log_file(&vfs),
            &group(raw, &[adopted]),
        );
    }
    match open(&vfs, in_order()) {
        Err(Error::Damaged { what }) => assert!(what.contains("two commits adopt"), "{what}"),
        other => panic!("{other:?}"),
    }
}

// No lock is held over a sync.

/// A store of these tests, made through a file layer whose syncs can be
/// held.
fn made_holding(seed: u64) -> (Store, Arc<Gate>) {
    let sim = sim(seed);
    let gate = Arc::new(Gate::default());
    let store = made_through(Holding::new(&sim, &gate), &sim, in_order());
    (store, gate)
}

/// Runs `work` on a thread of its own and holds each of its syncs; at
/// each, `look` is run on this thread with the count of the syncs that
/// were held before. Answers what `work` answered and how many syncs
/// were held.
///
/// A look that fails ends the test, and so does a panic in the work: the
/// sync that is held is let go where the looks end by a panic, and the
/// looks wait for no sync of a thread that has ended so.
fn at_each_sync<T: Send>(
    gate: &Gate,
    work: impl FnOnce() -> T + Send,
    mut look: impl FnMut(usize),
) -> (T, usize) {
    std::thread::scope(|scope| {
        gate.arm();
        let working = scope.spawn(|| {
            let _done = Done(gate);
            work()
        });
        // Dropped when the looks have ended, however they end: the syncs
        // of this thread come by from there on, and a sync that a failed
        // look left held goes on, before the scope waits for its thread.
        let _open = Opened(gate);
        let mut held = 0;
        while gate.held() {
            look(held);
            held += 1;
            gate.arm();
            gate.go();
        }
        let answer = working.join().expect("no panic in the work");
        (answer, held)
    })
}

#[test]
fn a_look_that_fails_at_a_held_sync_lets_the_sync_go_and_ends_its_test() {
    let (store, gate) = made_holding(27);
    store
        .commit(&group(MADE_AT + 1, &[]), None)
        .expect("a commit");
    let looked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        at_each_sync(&gate, || store.sync_log(), |_| panic!("the look fails"))
    }));
    // The panic of the look comes out of the call, which waited for the
    // thread of the sync: the sync that was held went on.
    let panic = looked.expect_err("the look failed");
    assert_eq!(panic.downcast_ref::<&str>(), Some(&"the look fails"));
    assert_eq!(
        store.versions(),
        (version(MADE_AT + 1), version(MADE_AT + 1))
    );
    // The gate is used again as it was: the next sync is held once.
    store
        .commit(&group(MADE_AT + 2, &[]), None)
        .expect("a commit");
    let (synced, held) = at_each_sync(&gate, || store.sync_log(), |_| ());
    assert_eq!((synced.expect("a sync"), held), (version(MADE_AT + 2), 1));
}

#[test]
fn a_work_that_panics_before_a_sync_ends_the_looks_and_its_test() {
    let (store, gate) = made_holding(28);
    let worked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        at_each_sync(&gate, || panic!("the work fails"), |_: usize| ())
    }));
    assert!(worked.is_err());
    // The gate is used again as it was: the next sync is held once.
    store
        .commit(&group(MADE_AT + 1, &[]), None)
        .expect("a commit");
    let (synced, held) = at_each_sync(&gate, || store.sync_log(), |_| ());
    assert_eq!((synced.expect("a sync"), held), (version(MADE_AT + 1), 1));
}

#[test]
fn no_lock_of_the_store_is_held_over_a_sync_of_the_log() {
    let (store, gate) = made_holding(25);
    store
        .commit(&group(MADE_AT + 1, &[]), None)
        .expect("a commit");
    let (synced, held) = at_each_sync(
        &gate,
        || store.sync_log(),
        |_| {
            // The sync is under way: neither lock is held, a commit is
            // taken, and a view reads.
            assert!(store.log.try_lock().is_ok());
            assert!(store.state.try_lock().is_ok());
            store
                .commit(&group(MADE_AT + 2, &[]), None)
                .expect("a commit");
            assert!(store.view().page(page(2)).is_ok());
        },
    );
    assert_eq!(held, 1);
    // The sync covers what was in the log when it began.
    assert_eq!(synced.expect("a sync"), version(MADE_AT + 1));
    assert_eq!(
        store.versions(),
        (version(MADE_AT + 2), version(MADE_AT + 1))
    );
    assert_eq!(store.sync_log().expect("a sync"), version(MADE_AT + 2));
}

#[test]
fn no_lock_that_a_commit_or_a_reader_takes_is_held_over_the_syncs_of_a_write_back_and_of_a_base() {
    let (store, gate) = made_holding(26);
    store
        .commit(&group(MADE_AT + 1, &[]), None)
        .expect("a commit");
    let mut next = MADE_AT + 2;
    let mut look = |store: &Store| {
        assert!(store.log.try_lock().is_ok());
        assert!(store.state.try_lock().is_ok());
        // The turn is taken: whoever asks for it is told so, and does not
        // wait for it.
        assert!(store.turn.try_lock().is_err());
        assert!(matches!(store.base(), Err(Error::NotReady { .. })));
        assert!(matches!(
            write_back(store, MADE_AT, &[3], 0, &[], 7),
            Err(Error::NotReady { .. })
        ));
        // Commits are taken and views read.
        store.commit(&group(next, &[]), None).expect("a commit");
        next += 1;
        assert!(store.view().page(page(2)).is_ok());
    };
    // A write-back: the log up to the covered commit, the page file, the
    // journal.
    let (made, held) = at_each_sync(
        &gate,
        || write_back(&store, MADE_AT + 1, &[2], 0, &[], 1).map(|(made, _)| made),
        |_| look(&store),
    );
    assert_eq!(held, 3);
    made.expect("a write-back")
        .hand_over()
        .expect("a hand-over");
    // A base: the page file, the journal's next file, the manifest and
    // its directory.
    let (based, held) = at_each_sync(&gate, || store.base(), |_| look(&store));
    based.expect("a base");
    assert!(held >= 4, "{held} syncs of a base were held");
    let mut after = made_pages();
    after.insert(2, 1);
    assert_eq!(reads(&store, &expected(&after)), Ok(()));
    assert_eq!(store.versions().0, version(next - 1));
}

// What a fault leaves, and what the session is told of it.

/// What a life under faults was told.
#[derive(Debug, Default)]
struct Told {
    /// What the life reached, as it was answered.
    reached: Reached,
    /// A commit was answered as unsettled: it has happened, or it has not.
    commit_unsettled: bool,
    /// A write-back was answered as unsettled: it is in force, or it is
    /// not.
    write_back_unsettled: bool,
}

/// Makes the commit `raw` until it is taken: a commit that failed has not
/// happened, and one that is not ready took nothing (W2). `false` where
/// the session has ended or the commit stays refused.
fn commit_until_taken(
    store: &Store,
    told: &mut Told,
    raw: u64,
    adopted: &[Adopted],
    load: Option<&Loaded<'_>>,
) -> bool {
    for _ in 0..4 {
        match store.commit(&group(raw, adopted), load) {
            Ok(_) => {
                told.reached.last = raw;
                return true;
            }
            Err(Error::CommitFailed { .. } | Error::NotReady { .. }) => {}
            Err(Error::Unsettled { .. }) => {
                told.commit_unsettled = true;
                return false;
            }
            Err(_) => return false,
        }
    }
    false
}

/// Makes a write-back until it is in force: one that could not be written
/// is not made (W8), and one that waits for a file of the journal is made
/// after a base.
fn write_back_until_made(
    store: &Store,
    told: &mut Told,
    covers: u64,
    rewrite: &[u32],
    new: u32,
    give_up: &[u32],
    salt: u8,
) -> bool {
    for _ in 0..4 {
        match write_back(store, covers, rewrite, new, give_up, salt) {
            Ok((made, _)) => {
                told.reached.in_force += 1;
                told.reached.durable = told.reached.durable.max(covers);
                // The hand-over reads the pages of the top: a read that is
                // refused leaves the epoch published.
                let _ = made.hand_over();
                return true;
            }
            Err(Error::Unsettled { .. }) => {
                told.write_back_unsettled = true;
                return false;
            }
            Err(Error::NotReady { .. }) => {
                let _ = store.base();
            }
            Err(_) => {}
        }
        if store.ended().is_some() {
            return false;
        }
    }
    false
}

/// The life of `life_with_bases`, by a caller that goes on as the answers
/// of the store allow.
fn life_under_faults(store: &Store, told: &mut Told) {
    (told.reached.durable, told.reached.last) = (MADE_AT, MADE_AT);
    if !commit_until_taken(store, told, MADE_AT + 1, &[], None)
        || !write_back_until_made(store, told, MADE_AT + 1, &[2, 5], 1, &[7], 1)
    {
        return;
    }
    let _ = store.base();
    let mut finished = None;
    for _ in 0..3 {
        let load = store.load().and_then(|mut load| {
            let adopted = fill_or(&mut load, 2, 5)?;
            Ok((load.finish()?, adopted))
        });
        if let Ok(load) = load {
            finished = Some(load);
            break;
        }
    }
    let Some((load, adopted)) = finished else {
        return;
    };
    told.reached.adopted = adopted.iter().map(|adopted| adopted.page.get()).collect();
    if !commit_until_taken(store, told, MADE_AT + 2, &adopted, Some(&load)) {
        return;
    }
    drop(load);
    let rewrite = [told.reached.adopted[0], PAGES + 1];
    if !write_back_until_made(store, told, MADE_AT + 2, &rewrite, 0, &[], 2) {
        return;
    }
    let _ = store.base();
    commit_until_taken(store, told, MADE_AT + 3, &[], None);
}

#[test]
fn a_fault_at_any_operation_of_a_life_leaves_a_store_that_agrees_with_what_it_was_told() {
    for fault in [Fault::Eio, Fault::Enospc] {
        let (mut lives, mut ended, mut whole) = (0, 0, 0);
        for op in 1.. {
            let vfs = sim(27);
            let store = made(&vfs, in_order());
            let first = store.view().epoch().get();
            let before = vfs.stats();
            vfs.add_rule(FaultRule::new(fault).from_op(before.ops + op).times(1));
            let mut told = Told::default();
            life_under_faults(&store, &mut told);
            let fell = vfs.stats().faults > before.faults;
            ended += usize::from(store.ended().is_some());
            whole += usize::from(told.reached.last == MADE_AT + 3);
            drop(store);
            vfs.clear_rules();
            if !fell {
                // The life had fewer operations: every one of them was
                // met by a fault.
                assert_eq!(told.reached.last, MADE_AT + 3);
                break;
            }
            lives += 1;
            // What an open finds agrees with what was told, with no crash
            // and in every state a crash can leave: a commit and a
            // write-back that were answered are there, one that was
            // answered as failed is not, and one that was left unsettled
            // is there or is not.
            let mut reached = told.reached;
            let answered = reached.last;
            reached.last += u64::from(told.commit_unsettled);
            let states = crash_states(&vfs);
            for (plan, after) in states.iter().enumerate() {
                let (records, at) = settle_life(after, &reached, first).unwrap_or_else(|error| {
                    panic!("{fault:?} at operation {op}, plan {plan}: {error}\n{reached:?}")
                });
                let in_force = u64::from(reached.in_force);
                assert!(
                    records <= in_force + u64::from(told.write_back_unsettled),
                    "{fault:?} at operation {op}: {records} write-backs, {in_force} were in force"
                );
                // With nothing lost, every commit that was answered is
                // there.
                if plan == 1 {
                    assert!(at >= answered, "{fault:?} at operation {op}: at {at}");
                }
            }
        }
        eprintln!(
            "{fault:?} at each operation: {lives} lives, {ended} of them ended the session, \
             {whole} reached the last commit"
        );
        // A sync that is refused ends the session, whatever it is
        // refused with; every other refusal leaves it going.
        assert!(lives >= 40 && ended > 0 && whole > 0, "{fault:?}");
    }
}

#[test]
fn a_commit_whose_append_cannot_be_settled_ends_the_session() {
    let mut met = 0;
    for seed in 0..24 {
        let vfs = sim(seed);
        let store = made(&vfs, in_order());
        store
            .commit(&group(MADE_AT + 1, &[]), None)
            .expect("a commit");
        // The append fails and leaves nothing, and the sync that is to
        // make the file durable as it is fails as well.
        vfs.add_rule(
            FaultRule::new(Fault::Eio)
                .on(OpKind::Append)
                .times(1)
                .torn_append(false),
        );
        vfs.add_rule(FaultRule::new(Fault::Eio).on(OpKind::SyncData).times(1));
        match store.commit(&group(MADE_AT + 2, &[]), None) {
            Err(Error::Unsettled { .. }) => met += 1,
            other => panic!("{seed}: {other:?}"),
        }
        // Whether the commit happened is not known: the store says so,
        // and takes no write any more.
        assert!(store.ended().is_some());
        assert!(matches!(
            store.commit(&group(MADE_AT + 2, &[]), None),
            Err(Error::Ended { .. })
        ));
        assert!(matches!(store.write_back(), Err(Error::Ended { .. })));
        assert!(matches!(store.base(), Err(Error::Ended { .. })));
        assert_eq!(reads(&store, &pages(&[])), Ok(()));
        drop(store);
        // The open settles it, in every state a crash can leave.
        for after in crash_states(&vfs) {
            let store = open(&after, in_order()).expect("the store");
            let at = store.versions().0.get();
            assert!((MADE_AT..=MADE_AT + 2).contains(&at), "{seed}: at {at}");
            assert_eq!(store.ended(), None);
        }
    }
    assert_eq!(met, 24);
}

#[test]
fn what_a_sync_that_failed_left_is_written_again_by_the_next_session_and_is_durable_then() {
    let vfs = sim(28);
    let store = made(&vfs, in_order());
    for raw in MADE_AT + 1..=MADE_AT + 3 {
        store.commit(&group(raw, &[]), None).expect("a commit");
    }
    vfs.add_rule(FaultRule::new(Fault::Eio).on(OpKind::SyncData).times(1));
    assert!(matches!(store.sync_log(), Err(Error::Io { .. })));
    // The session makes nothing durable any more: a crash now can lose
    // every commit of it.
    assert!(matches!(store.sync_log(), Err(Error::Ended { .. })));
    drop(store);
    let lost: BTreeSet<u64> = (crash_states(&vfs).iter())
        .map(|after| {
            let store = open(after, in_order()).expect("the store");
            store.versions().0.get()
        })
        .collect();
    assert!(lost.contains(&MADE_AT), "{lost:?}");
    // The next session writes the groups it finds into a file of its own
    // and makes that durable through its own handle: once it is open, no
    // crash loses them.
    let store = open(&vfs, in_order()).expect("the store");
    assert_eq!(
        store.versions(),
        (version(MADE_AT + 3), version(MADE_AT + 3))
    );
    drop(store);
    for after in crash_states(&vfs) {
        let store = open(&after, in_order()).expect("the store");
        assert_eq!(store.versions().0, version(MADE_AT + 3));
    }
}

#[test]
fn a_crash_at_any_moment_of_a_turn_of_the_log_leaves_a_log_that_reads() {
    // With a file ready, the commit behind a failed append turns the log
    // itself, by one append. With none it is not taken until a roll has
    // made the file and turned to it.
    for ready in [true, false] {
        let mut met = BTreeSet::new();
        for point in 1.. {
            let vfs = sim(29);
            let store = made(&vfs, in_order());
            if ready {
                store.cut_log().expect("a cut");
            }
            store
                .commit(&group(MADE_AT + 1, &[]), None)
                .expect("a commit");
            vfs.add_rule(
                FaultRule::new(Fault::Enospc)
                    .on(OpKind::Append)
                    .times(1)
                    .torn_append(false),
            );
            assert!(matches!(
                store.commit(&group(MADE_AT + 2, &[]), None),
                Err(Error::CommitFailed { .. })
            ));
            vfs.crash_at(CrashPoint::AfterChange(vfs.stats().changes + point));
            let rolled = ready || {
                no_file_ready(store.commit(&group(MADE_AT + 2, &[]), None));
                store.cut_log().is_ok()
            };
            let taken = rolled && store.commit(&group(MADE_AT + 2, &[]), None).is_ok();
            let synced = taken && store.sync_log().is_ok();
            let ended = !vfs.is_powered_off();
            drop(store);
            for after in crash_states(&vfs) {
                let store = open(&after, in_order())
                    .unwrap_or_else(|error| panic!("{ready}, after change {point}: {error}"));
                let at = store.versions().0.get();
                // The commit before the turn was made durable by the
                // append that failed, and the one behind it is there once
                // it is synced.
                let least = if synced { MADE_AT + 2 } else { MADE_AT + 1 };
                assert!(
                    (least..=MADE_AT + 2).contains(&at),
                    "{ready}, after change {point}: at {at}"
                );
                met.insert(at);
                store.commit(&group(at + 1, &[]), None).expect("a commit");
            }
            if ended {
                break;
            }
        }
        assert_eq!(
            met.into_iter().collect::<Vec<_>>(),
            [MADE_AT + 1, MADE_AT + 2],
            "{ready}"
        );
    }
}

#[test]
fn a_store_goes_on_through_one_crash_after_another() {
    let mut vfs = sim(30);
    drop(made(&vfs, in_order()));
    let mut draws = 0x51CE_u64;
    let mut draw = |bound: u64| {
        draws ^= draws << 13;
        draws ^= draws >> 7;
        draws ^= draws << 17;
        draws % bound
    };
    let (mut least, mut most) = (MADE_AT, MADE_AT);
    let mut crashes = 0;
    for round in 0..40u64 {
        let store = open(&vfs, in_order())
            .unwrap_or_else(|error| panic!("round {round}: an open: {error}"));
        let at = store.versions().0.get();
        assert!(
            (least..=most).contains(&at),
            "round {round}: at {at}, not {least} to {most}"
        );
        store
            .verify()
            .unwrap_or_else(|error| panic!("round {round}: {error}"));
        assert_eq!(
            store.view().numbers().count(),
            PAGES as usize,
            "round {round}"
        );
        // The session: commits, a write-back of every other one, a base
        // now and then, until the power goes.
        (least, most) = (at, at);
        vfs.crash_at(CrashPoint::AfterChange(vfs.stats().changes + 1 + draw(60)));
        let _ = (|| -> Result<(), Error> {
            for step in 0..6 {
                store.commit(&group(most + 1, &[]), None)?;
                most += 1;
                if step % 2 == 1 {
                    let pages = [1 + draw(u64::from(PAGES)) as u32];
                    let (made, _) = write_back(&store, most, &pages, 0, &[], round as u8)?;
                    least = most;
                    made.hand_over()?;
                }
                if step == 3 {
                    store.base()?;
                }
            }
            least = store.sync_log()?.get();
            Ok(())
        })();
        crashes += u64::from(vfs.is_powered_off());
        drop(store);
        // What the crash leaves is the file system of the next round.
        let image = vfs.crash_image();
        let plan = image.sample(draw(1 << 20));
        vfs = image.recover(&plan).expect("a plan of the image");
    }
    eprintln!("one crash after another: {crashes} of 40 sessions ended in a crash, at {most}");
    assert!(crashes >= 20 && most > MADE_AT + 20);
}

#[test]
fn a_page_file_that_no_manifest_names_is_removed_by_the_open_and_made_again() {
    let options = Options {
        file_places: 16,
        ..in_order()
    };
    let mut met = BTreeSet::new();
    let mut states = 0;
    for point in 1.. {
        let vfs = sim(34);
        let store = made(&vfs, options);
        vfs.crash_at(CrashPoint::AfterChange(vfs.stats().changes + point));
        // A load that fills page files the store did not have, and the
        // commit that adopts it.
        let durable = (|| -> Result<(), Error> {
            let mut load = store.load()?;
            let adopted = fill_or(&mut load, 12, 3)?;
            let load = load.finish()?;
            store.commit(&group(MADE_AT + 1, &adopted), Some(&load))?;
            store.sync_log()?;
            Ok(())
        })()
        .is_ok();
        let ended = !vfs.is_powered_off();
        drop(store);
        for after in crash_states(&vfs) {
            let store = open(&after, options)
                .unwrap_or_else(|error| panic!("after change {point}: an open: {error}"));
            let at = store.versions().0.get();
            assert!(!durable || at == MADE_AT + 1, "after change {point}: {at}");
            let mut had: Vec<(u32, u8)> = Vec::new();
            if at == MADE_AT + 1 {
                had.extend((PAGES + 1..=PAGES + 12).map(|number| (number, 3)));
            }
            assert_eq!(reads(&store, &pages(&had)), Ok(()), "after change {point}");
            // It goes on: a load that needs the places of those files,
            // which the session before may have made and never named.
            let mut load = store.load().expect("a load");
            let again = fill_or(&mut load, 12, 9)
                .unwrap_or_else(|error| panic!("after change {point}: a load: {error}"));
            let load = load
                .finish()
                .unwrap_or_else(|error| panic!("after change {point}: a load: {error}"));
            (store.commit(&group(at + 1, &again), Some(&load))).expect("a commit");
            store.sync_log().expect("a sync");
            drop(load);
            drop(store);
            let store = open(&after, options).expect("the store");
            had.extend(again.iter().map(|adopted| (adopted.page.get(), 9)));
            had.sort_unstable();
            assert_eq!(reads(&store, &pages(&had)), Ok(()), "after change {point}");
            met.insert(at);
            states += 1;
        }
        if ended {
            break;
        }
    }
    eprintln!("a load that fills page files: {states} states settled, at {met:?}");
    assert_eq!(met.into_iter().collect::<Vec<_>>(), [MADE_AT, MADE_AT + 1]);
}

// The cut of the log.

fn log_files(vfs: &SimVfs) -> Vec<u32> {
    (manifest_of(vfs).files.iter())
        .filter(|file| file.kind() == FileKind::Log)
        .map(|file| file.number())
        .collect()
}

/// Options with which every cut of the log turns it to another file,
/// once one is ready.
fn turning() -> Options {
    Options {
        log_file_bytes: 1,
        ..in_order()
    }
}

#[test]
fn the_log_is_cut_up_to_what_a_durable_record_covers() {
    // The first cut of a session makes the file that the log turns to
    // next, and a manifest names it. With that file ready, room in the
    // file that takes groups and no file that a record covers, a cut
    // makes no call of the file layer.
    let vfs = sim(31);
    let store = made(&vfs, in_order());
    store
        .commit(&group(MADE_AT + 1, &[]), None)
        .expect("a commit");
    assert_eq!(log_files(&vfs).len(), 1);
    store.cut_log().expect("a cut");
    assert_eq!(log_files(&vfs).len(), 2);
    let ops = vfs.stats().ops;
    store.cut_log().expect("a cut");
    assert_eq!(vfs.stats().ops, ops);
    drop(store);

    let states = |vfs: &SimVfs| -> Vec<FileState> {
        (manifest_of(vfs).files.iter())
            .filter(|file| file.kind() == FileKind::Log)
            .map(|file| file.state())
            .collect()
    };
    let (named_open, closed) = (FileState::Open, FileState::Closed);
    let vfs = sim(31);
    let store = made(&vfs, turning());
    let first = log_files(&vfs);
    assert_eq!(first.len(), 1);
    for raw in [MADE_AT + 1, MADE_AT + 2] {
        store.commit(&group(raw, &[]), None).expect("a commit");
    }
    // The first cut of a session finds a turn due and no file ready. It
    // makes the file, has a manifest name it, turns to it and makes the
    // next: every commit is durable, the file before the turn is durable
    // at its whole length and named closed, and a third file is ready.
    // No record covers the commits of the first, so it stays.
    store.cut_log().expect("a cut");
    assert_eq!(
        store.versions(),
        (version(MADE_AT + 2), version(MADE_AT + 2))
    );
    let three = log_files(&vfs);
    assert_eq!((three.len(), three[0]), (3, first[0]));
    assert_eq!(states(&vfs), [closed, named_open, named_open]);
    assert_eq!(manifest_of(&vfs).base.log.file.get(), first[0]);

    // A record covers them: the file is named no more, and is removed.
    // The log goes on at the first group of the file behind it.
    store
        .commit(&group(MADE_AT + 3, &[]), None)
        .expect("a commit");
    let (made, _) = write_back(&store, MADE_AT + 2, &[2], 0, &[], 1).expect("a write-back");
    made.hand_over().expect("a hand-over");
    store.cut_log().expect("a cut");
    let four = log_files(&vfs);
    assert_eq!((four.len(), four[..2].to_vec()), (3, three[1..].to_vec()));
    assert_eq!(states(&vfs), [closed, named_open, named_open]);
    assert_eq!(manifest_of(&vfs).base.log.file.get(), three[1]);
    let gone = dir().join(LOG_DIR).join(numbered_name(
        lignin_format::FileId::new(first[0]).expect("an id"),
        "log",
    ));
    assert!(vfs.open(&gone, OpenMode::Read).is_err());

    // A record that is durable and not handed over covers as well: the
    // file with the commit behind the first record goes, and so does the
    // file behind it, which holds no commit. What is left is the file
    // that takes groups and the one that is ready.
    let (pending, _) = write_back(&store, MADE_AT + 3, &[5], 0, &[], 2).expect("a write-back");
    store.cut_log().expect("a cut");
    assert_eq!(states(&vfs), [named_open, named_open]);
    drop(pending);
    drop(store);

    let store = open(&vfs, turning()).expect("the store");
    assert_eq!(store.versions().0, version(MADE_AT + 3));
    let mut pages = made_pages();
    pages.extend([(2, 1), (5, 2)]);
    assert_eq!(reads(&store, &expected(&pages)), Ok(()));
}

#[test]
fn a_file_of_the_log_that_no_record_covers_is_kept() {
    // The store without the rule names the file no more at its first cut,
    // with two commits in it that no record covers, and does not open
    // again: the log begins above the commit that the pages cover.
    for (rules, opens) in [
        (Rules::ALL, true),
        (Rules::ALL.without(Rule::LogCut), false),
    ] {
        let vfs = sim(32);
        let options = Options { rules, ..turning() };
        let store = made(&vfs, options);
        for raw in [MADE_AT + 1, MADE_AT + 2] {
            store.commit(&group(raw, &[]), None).expect("a commit");
        }
        store.cut_log().expect("a cut");
        drop(store);
        // The file with the two commits, the one that takes groups and
        // the one that is ready; without the rule, the last two.
        assert_eq!(log_files(&vfs).len(), if opens { 3 } else { 2 });
        match open(&vfs, in_order()) {
            Ok(store) => {
                assert!(opens);
                assert_eq!(store.versions().0, version(MADE_AT + 2));
            }
            Err(Error::Damaged { what }) => {
                assert!(!opens && what.contains("begins above"), "{what}");
            }
            Err(other) => panic!("{other}"),
        }
    }
}

/// A life of a store whose log is cut: a commit, a cut, a commit, a
/// write-back of it that writes the page 2 again, a cut, a commit, a cut.
fn life_with_cuts(store: &Store, reached: &mut Reached) -> Result<(), Error> {
    (reached.durable, reached.last) = (MADE_AT, MADE_AT);
    store.commit(&group(MADE_AT + 1, &[]), None)?;
    reached.last = MADE_AT + 1;
    store.cut_log()?;
    reached.durable = MADE_AT + 1;
    store.commit(&group(MADE_AT + 2, &[]), None)?;
    reached.last = MADE_AT + 2;
    let (made, _) = write_back(store, MADE_AT + 2, &[2], 0, &[], 1)?;
    (reached.in_force, reached.durable) = (1, MADE_AT + 2);
    made.hand_over()?;
    store.cut_log()?;
    store.commit(&group(MADE_AT + 3, &[]), None)?;
    reached.last = MADE_AT + 3;
    store.cut_log()?;
    reached.durable = MADE_AT + 3;
    Ok(())
}

#[test]
fn a_crash_at_any_moment_of_cuts_of_the_log_loses_no_commit_that_was_durable() {
    let mut met = BTreeSet::new();
    let mut states = 0;
    for point in 1.. {
        let vfs = sim(33);
        let store = made(&vfs, turning());
        let first = store.view().epoch().get();
        vfs.crash_at(CrashPoint::AfterChange(vfs.stats().changes + point));
        let mut reached = Reached::default();
        let lived = life_with_cuts(&store, &mut reached);
        let ended = !vfs.is_powered_off();
        drop(store);
        for after in crash_states(&vfs) {
            let found = (|| -> Result<(u64, u64), String> {
                let store = open(&after, turning()).map_err(|error| format!("an open: {error}"))?;
                let at = store.versions().0.get();
                let records = store.view().epoch().get() - first;
                if !(reached.durable..=reached.last).contains(&at) {
                    return Err(format!(
                        "at {at}, not from {} to {}",
                        reached.durable, reached.last
                    ));
                }
                if records < u64::from(reached.in_force) || records > 1 {
                    return Err(format!("{records} write-backs"));
                }
                if records == 1 && at < MADE_AT + 2 {
                    return Err(format!("a write-back of a commit above {at}"));
                }
                let mut pages = made_pages();
                pages.insert(2, records as u8);
                reads(&store, &expected(&pages))?;
                // It goes on: a commit, a cut, and an open finds the commit.
                (store.commit(&group(at + 1, &[]), None))
                    .map_err(|error| format!("a commit: {error}"))?;
                (store.cut_log()).map_err(|error| format!("a cut: {error}"))?;
                drop(store);
                let store = open(&after, turning()).map_err(|error| format!("an open: {error}"))?;
                if store.versions().0.get() != at + 1 {
                    return Err("the commit behind the crash is gone".to_string());
                }
                reads(&store, &expected(&pages))?;
                Ok((records, at))
            })()
            .unwrap_or_else(|error| panic!("after change {point}: {error}\n{reached:?}"));
            met.insert(found);
            states += 1;
        }
        if ended {
            lived.expect("a life with no crash");
            // The file with the commit that no record covers, the one
            // that takes groups, and the one that is ready.
            assert_eq!(log_files(&vfs).len(), 3);
            break;
        }
    }
    eprintln!("cuts of the log: {states} states settled, as (write-backs, version): {met:?}");
    assert!(met.contains(&(0, MADE_AT)) && met.contains(&(1, MADE_AT + 3)));
    assert!(states > 100);
}

// Several writes in flight.

/// A store of these tests through a file layer whose writes to the page
/// files meet, with `flight` writes in flight at most: the pages 2, 4, 6,
/// 8 and 10 are given up, so that five places with a page between each
/// two are free.
fn made_with_gaps(seed: u64, flight: usize) -> (SimVfs, Arc<Meeting>, Store) {
    let vfs = sim(seed);
    let meeting = Arc::new(Meeting::default());
    let options = Options {
        writes_in_flight: flight,
        ..Options::default()
    };
    let store = made_through(Flight::new(&vfs, &meeting), &vfs, options);
    let (made, _) =
        write_back(&store, MADE_AT, &[], 0, &[2, 4, 6, 8, 10], 0).expect("a write-back");
    made.hand_over().expect("a hand-over");
    (vfs, meeting, store)
}

#[test]
fn the_writes_of_a_write_back_are_in_flight_together_up_to_the_limit() {
    for (flight, most) in [(1, 1), (2, 2), (4, 4), (9, 5)] {
        let (vfs, meeting, store) = made_with_gaps(40, flight);
        // Five pages are written again, into the five places that became
        // free: five writes, of which as many meet as may be in flight.
        meeting.of(most);
        let (made, _) =
            write_back(&store, MADE_AT, &[1, 3, 5, 7, 9], 0, &[], 4).expect("a write-back");
        assert_eq!(meeting.seen(), (most, 5), "{flight} in flight");
        meeting.of(0);
        made.hand_over().expect("a hand-over");
        let mut pages = made_pages();
        for gone in [2, 4, 6, 8, 10] {
            pages.remove(&gone);
        }
        pages.extend([(1, 4), (3, 4), (5, 4), (7, 4), (9, 4)]);
        assert_eq!(reads(&store, &expected(&pages)), Ok(()), "{flight}");
        drop(store);
        let store = open(&vfs, in_order()).expect("the store");
        assert_eq!(reads(&store, &expected(&pages)), Ok(()), "{flight}");
    }
}

#[test]
fn a_write_in_flight_that_is_refused_is_the_answer_and_the_write_back_is_made_again() {
    for skip in 0..5 {
        let (vfs, meeting, store) = made_with_gaps(41, 4);
        meeting.of(0);
        vfs.add_rule(
            FaultRule::new(Fault::Eio)
                .on(OpKind::Write)
                .skip(skip)
                .times(1),
        );
        let refused = write_back(&store, MADE_AT, &[1, 3, 5, 7, 9], 0, &[], 4);
        assert!(
            matches!(refused, Err(Error::Io { doing, .. }) if doing.contains("write-back")),
            "{skip}"
        );
        assert_eq!(store.ended(), None);
        let mut pages = made_pages();
        for gone in [2, 4, 6, 8, 10] {
            pages.remove(&gone);
        }
        assert_eq!(reads(&store, &expected(&pages)), Ok(()), "{skip}");
        // Its places are free again, and it is made again.
        let (made, _) =
            write_back(&store, MADE_AT, &[1, 3, 5, 7, 9], 0, &[], 4).expect("a write-back");
        made.hand_over().expect("a hand-over");
        pages.extend([(1, 4), (3, 4), (5, 4), (7, 4), (9, 4)]);
        assert_eq!(reads(&store, &expected(&pages)), Ok(()), "{skip}");
        drop(store);
        let store = open(&vfs, in_order()).expect("the store");
        assert_eq!(reads(&store, &expected(&pages)), Ok(()), "{skip}");
    }
}

// A replacement of the manifest that is left in doubt.

/// Has the next replacement of the manifest left in doubt: its rename is
/// refused, or the sync of its name.
fn in_doubt(vfs: &SimVfs, rename: bool) {
    let rule = match rename {
        true => FaultRule::new(Fault::Eio).on(OpKind::Rename),
        false => refused_name_sync(),
    };
    vfs.add_rule(rule.times(1));
}

/// A sync of the store's directory that is refused.
fn refused_name_sync() -> FaultRule {
    FaultRule::new(Fault::Eio).on(OpKind::SyncDir).at(dir())
}

fn not_ready<T: std::fmt::Debug>(result: Result<T, Error>) -> &'static str {
    match result {
        Err(Error::NotReady { why }) => why,
        other => panic!("{other:?}"),
    }
}

/// The answer to a commit that found a file which takes no group and no
/// file to turn to.
fn no_file_ready<T: std::fmt::Debug>(result: Result<T, Error>) {
    assert!(matches!(result, Err(Error::NoFileReady)), "{result:?}");
}

#[test]
fn a_base_that_is_left_in_doubt_is_settled_by_the_next_call_and_ends_no_session() {
    for rename in [true, false] {
        let vfs = sim(50);
        let store = made(&vfs, in_order());
        store
            .commit(&group(MADE_AT + 1, &[]), None)
            .expect("a commit");
        let (made, _) = write_back(&store, MADE_AT + 1, &[2], 0, &[], 1).expect("a write-back");
        made.hand_over().expect("a hand-over");
        let journal = journal_files(&vfs);

        in_doubt(&vfs, rename);
        assert!(not_ready(store.base()).contains("in doubt"), "{rename}");
        assert_eq!(store.ended(), None);
        // The files of both are there: the journal's of the base in force
        // and the one the new base begins.
        let listed = |vfs: &SimVfs| {
            (vfs.read_dir(&dir().join(JOURNAL_DIR)))
                .expect("the directory of the journal")
                .len()
        };
        assert_eq!(listed(&vfs), 2);
        let syncs = vfs.stats().syncs;
        // While it cannot be settled nothing is taken, and nothing is
        // appended: each call asks once more.
        for _ in 0..2 {
            vfs.add_rule(refused_name_sync().times(1));
            let why = not_ready(store.commit(&group(MADE_AT + 2, &[]), None));
            assert!(why.contains("in doubt"), "{rename}");
        }
        vfs.add_rule(refused_name_sync().times(1));
        assert!(not_ready(store.cut_log()).contains("in doubt"));
        vfs.add_rule(refused_name_sync().times(1));
        assert!(not_ready(store.base()).contains("in doubt"));
        vfs.add_rule(refused_name_sync().times(1));
        assert!(not_ready(write_back(&store, MADE_AT + 1, &[3], 0, &[], 2)).contains("in doubt"));
        assert_eq!(vfs.stats().syncs, syncs + 5, "one sync a call that asks");
        assert_eq!(store.versions().0, version(MADE_AT + 1));
        // Reads go on.
        let mut pages = made_pages();
        pages.insert(2, 1);
        assert_eq!(reads(&store, &expected(&pages)), Ok(()));

        // The next call settles it: the base whose rename was refused was
        // not made, the one whose name was not synced is in force.
        (store.commit(&group(MADE_AT + 2, &[]), None)).expect("a commit");
        let after = journal_files(&vfs);
        assert_eq!(listed(&vfs), 1);
        assert_eq!(after != journal, !rename, "{rename}");
        // The session goes on: a base, a write-back, and an open.
        store.base().expect("a base");
        let (made, _) = write_back(&store, MADE_AT + 2, &[3], 0, &[], 2).expect("a write-back");
        made.hand_over().expect("a hand-over");
        pages.insert(3, 2);
        assert_eq!(reads(&store, &expected(&pages)), Ok(()));
        drop(store);
        let store = open(&vfs, in_order()).expect("the store");
        assert_eq!(store.versions().0, version(MADE_AT + 2));
        assert_eq!(reads(&store, &expected(&pages)), Ok(()));
    }
}

#[test]
fn a_turn_whose_file_cannot_be_named_is_given_up_and_the_log_takes_groups_as_before() {
    let vfs = sim(75);
    let store = made(&vfs, turning());
    store
        .commit(&group(MADE_AT + 1, &[]), None)
        .expect("a commit");
    let before = log_files(&vfs);
    assert_eq!(before.len(), 1);
    // The file that the log turns to is made, and its name cannot be made
    // durable: the turn is given up. The file is removed, the manifest
    // before stays, and the log takes groups in the file it had.
    vfs.add_rule(
        FaultRule::new(Fault::Eio)
            .on(OpKind::SyncDir)
            .at(dir().join(LOG_DIR))
            .times(1),
    );
    assert!(not_ready(store.cut_log()).contains("turn"));
    assert_eq!(store.ended(), None);
    assert!(!store.log().needs_turn());
    assert_eq!(log_files(&vfs), before);
    let file = |number: u32| {
        let id = lignin_format::FileId::new(number).expect("an id");
        dir().join(LOG_DIR).join(numbered_name(id, "log"))
    };
    assert!(vfs.open(&file(before[0] + 1), OpenMode::Read).is_err());
    (store.commit(&group(MADE_AT + 2, &[]), None)).expect("a commit");
    // The next cut makes the file, turns the log to it and makes the
    // next. The id of the file that was made and removed is used up.
    store.cut_log().expect("a cut");
    assert_eq!(log_files(&vfs), [before[0], before[0] + 2, before[0] + 3]);
    (store.commit(&group(MADE_AT + 3, &[]), None)).expect("a commit");
    store.sync_log().expect("a sync");
    drop(store);
    let store = open(&vfs, turning()).expect("the store");
    assert_eq!(store.versions().0, version(MADE_AT + 3));
}

#[test]
fn a_turn_of_the_log_that_is_left_in_doubt_is_settled_before_the_next_commit_is_appended() {
    for rename in [true, false] {
        let vfs = sim(51);
        let store = made(&vfs, turning());
        store
            .commit(&group(MADE_AT + 1, &[]), None)
            .expect("a commit");
        in_doubt(&vfs, rename);
        assert!(not_ready(store.cut_log()).contains("in doubt"), "{rename}");
        assert_eq!(store.ended(), None);
        // The commit settles it first, and its group goes to the file
        // that the manifest in force has open.
        (store.commit(&group(MADE_AT + 2, &[]), None)).expect("a commit");
        assert_eq!(log_files(&vfs).len(), 1 + usize::from(!rename), "{rename}");
        store.sync_log().expect("a sync");
        drop(store);
        let store = open(&vfs, turning()).expect("the store");
        assert_eq!(store.versions().0, version(MADE_AT + 2), "{rename}");
    }
}

/// No commit waits for a turn (W14). Where the file that takes groups
/// takes none any more and a file is ready, the commit turns the log
/// itself: two appends and no sync. Where none is ready the commit is
/// not taken, says so, and is counted, and a cut makes the file and
/// turns to it.
#[test]
fn a_commit_turns_the_log_itself_where_a_file_is_ready_and_says_so_where_none_is() {
    let refuse_an_append = |vfs: &SimVfs| {
        vfs.add_rule(
            FaultRule::new(Fault::Enospc)
                .on(OpKind::Append)
                .times(1)
                .torn_append(false),
        );
    };
    let vfs = sim(74);
    let store = made(&vfs, in_order());
    store
        .commit(&group(MADE_AT + 1, &[]), None)
        .expect("a commit");
    // An append fails: the file takes no group any more, and no file is
    // ready.
    refuse_an_append(&vfs);
    let failed = store.commit(&group(MADE_AT + 2, &[]), None);
    assert!(
        matches!(failed, Err(Error::CommitFailed { .. })),
        "{failed:?}"
    );
    assert_eq!((store.ended(), store.stats().no_file_ready), (None, 0));
    for refused in 1..=2 {
        no_file_ready(store.commit(&group(MADE_AT + 2, &[]), None));
        assert_eq!(store.stats().no_file_ready, refused);
    }
    assert_eq!(store.versions().0, version(MADE_AT + 1));
    // The cut makes the file, turns the log to it and makes the next:
    // the commit is taken, by its one append.
    store.cut_log().expect("a cut");
    assert_eq!(log_files(&vfs).len(), 3);
    let before = vfs.stats();
    (store.commit(&group(MADE_AT + 2, &[]), None)).expect("a commit");
    let made = vfs.stats();
    assert_eq!((made.ops - before.ops, made.syncs - before.syncs), (1, 0));
    // With a file ready beforehand no commit is refused: the commit
    // behind an append that failed turns the log itself, by the one
    // append of the turn and its own, and no sync.
    refuse_an_append(&vfs);
    let failed = store.commit(&group(MADE_AT + 3, &[]), None);
    assert!(
        matches!(failed, Err(Error::CommitFailed { .. })),
        "{failed:?}"
    );
    let before = vfs.stats();
    (store.commit(&group(MADE_AT + 3, &[]), None)).expect("a commit behind a turn");
    let made = vfs.stats();
    assert_eq!((made.ops - before.ops, made.syncs - before.syncs), (2, 0));
    assert_eq!(store.stats().no_file_ready, 2);
    // That turn used the file up, and the next cut makes another.
    store.cut_log().expect("a cut");
    assert_eq!(log_files(&vfs).len(), 4);
    store.sync_log().expect("a sync");
    drop(store);
    let store = open(&vfs, in_order()).expect("the store");
    assert_eq!(store.versions().0, version(MADE_AT + 3));
}

/// With no file ready, a file of the log that is full goes on taking
/// groups past its size (W14): no commit is refused for it, and none
/// waits or makes another call of the file layer than its one append.
#[test]
fn a_full_file_goes_on_taking_groups_while_no_file_is_ready() {
    let vfs = sim(76);
    let store = made(&vfs, turning());
    let calls = |vfs: &SimVfs, commit: &dyn Fn()| {
        let before = vfs.stats();
        commit();
        let made = vfs.stats();
        (made.ops - before.ops, made.syncs - before.syncs)
    };
    let commit = |raw: u64| {
        calls(&vfs, &|| {
            store.commit(&group(raw, &[]), None).expect("a commit");
        })
    };
    for raw in MADE_AT + 1..=MADE_AT + 20 {
        assert_eq!(commit(raw), (1, 0), "{raw}");
        assert!(store.log().is_due() && !store.log().has_ready());
    }
    assert_eq!((log_files(&vfs).len(), store.stats().no_file_ready), (1, 0));
    assert_eq!(store.stats().log_turns, 0);
    // A cut makes the file, turns the log to it and makes the next. From
    // then on the commit whose group fills the file turns the log, by
    // one more append.
    store.cut_log().expect("a cut");
    assert_eq!(log_files(&vfs).len(), 3);
    assert!(!store.log().is_due() && store.log().has_ready());
    assert_eq!(store.stats().log_turns, 1);
    assert_eq!(commit(MADE_AT + 21), (2, 0));
    assert!(!store.log().has_ready());
    assert_eq!(store.stats().log_turns, 2);
    // With none ready again, the next goes on in the file the log has.
    assert_eq!(commit(MADE_AT + 22), (1, 0));
    let counted = store.stats();
    assert_eq!((counted.no_file_ready, counted.log_turns), (0, 2));
    store.sync_log().expect("a sync");
    drop(store);
    let store = open(&vfs, turning()).expect("the store");
    assert_eq!(store.versions().0, version(MADE_AT + 22));
}

/// A turn whose append is refused is given up (L3): the commit whose
/// group filled the file has happened all the same, the log goes on in
/// the file it has, and the file that was ready is named no more by the
/// next manifest and is removed. Whatever of its start record is in it,
/// an open takes nothing from it.
#[test]
fn a_turn_whose_append_is_refused_leaves_the_commit_and_the_log_as_they_are() {
    for torn in [false, true] {
        let vfs = sim(77);
        let store = made(&vfs, turning());
        store.cut_log().expect("a cut");
        let named = log_files(&vfs);
        assert_eq!(named.len(), 2);
        let file = |number: u32| {
            let id = lignin_format::FileId::new(number).expect("an id");
            dir().join(LOG_DIR).join(numbered_name(id, "log"))
        };
        vfs.add_rule(
            FaultRule::new(Fault::Enospc)
                .on(OpKind::Append)
                .at(file(named[1]))
                .times(1)
                .torn_append(torn),
        );
        // The group fills the file, and the append of the turn is refused.
        (store.commit(&group(MADE_AT + 1, &[]), None)).expect("a commit");
        assert_eq!(store.versions().0, version(MADE_AT + 1), "{torn}");
        assert!(store.log().is_due() && !store.log().has_ready(), "{torn}");
        assert_eq!((store.ended(), store.stats().no_file_ready), (None, 0));
        // The next commit goes on in the file the log has.
        (store.commit(&group(MADE_AT + 2, &[]), None)).expect("a commit");
        store.sync_log().expect("a sync");
        // In every state a crash leaves now, an open takes nothing from
        // the file that was to be turned to, which the manifest names.
        for after in crash_states(&vfs) {
            let store = open(&after, turning()).expect("the store");
            assert_eq!(store.versions().0, version(MADE_AT + 2), "{torn}");
        }
        // The next cut names that file no more and removes it, makes
        // another, turns the log to it and makes the next.
        store.cut_log().expect("a cut");
        assert_eq!(
            log_files(&vfs),
            [named[0], named[1] + 1, named[1] + 2],
            "{torn}"
        );
        assert!(vfs.open(&file(named[1]), OpenMode::Read).is_err(), "{torn}");
        (store.commit(&group(MADE_AT + 3, &[]), None)).expect("a commit");
        store.sync_log().expect("a sync");
        drop(store);
        let store = open(&vfs, turning()).expect("the store");
        assert_eq!(store.versions().0, version(MADE_AT + 3), "{torn}");
    }
}

/// A commit that turns the log while a cut is under way takes the file
/// that was ready, and leaves a file that is not durable, behind which
/// no file is made. The cut goes round again, and ends with a file to
/// turn to (W11).
#[test]
fn a_cut_that_a_commit_turns_the_log_under_ends_with_a_file_to_turn_to() {
    // A file is full at its second group.
    let one = group(MADE_AT + 1, &[]).len() as u64;
    let options = Options {
        log_file_bytes: lignin_format::v2::log::FIRST_ITEM_OFFSET + one + 1,
        ..in_order()
    };
    let (sim, store, gate) = made_holding_with(80, options);
    store.cut_log().expect("a cut");
    // The second commit fills the file and turns the log; a cut makes the
    // next file to turn to; and a write-back covers the two commits, so
    // that the next cut has the first file to name no more.
    for raw in [MADE_AT + 1, MADE_AT + 2] {
        store.commit(&group(raw, &[]), None).expect("a commit");
    }
    store.cut_log().expect("a cut");
    let (made, _) = write_back(&store, MADE_AT + 2, &[2], 0, &[], 1).expect("a write-back");
    made.hand_over().expect("a hand-over");
    (store.commit(&group(MADE_AT + 3, &[]), None)).expect("a commit");
    let before = log_files(&sim);
    assert_eq!(before.len(), 3);
    assert!(store.log().has_ready() && !store.log().is_due());
    // The cut enters with a file ready and nothing due. At its first
    // sync a commit fills the file and turns the log.
    let (cut, held) = at_each_sync(
        &gate,
        || store.cut_log(),
        |at| {
            if at == 0 {
                (store.commit(&group(MADE_AT + 4, &[]), None)).expect("a commit");
                assert!(!store.log().has_ready());
                assert_eq!(store.log().turned_from(), 2);
            }
        },
    );
    cut.expect("a cut");
    assert!(held > 1, "{held}");
    // The log takes groups and has a file to turn to; the covered file
    // is gone, the file that the commit turned from is closed, and the
    // manifest names the file to turn to next.
    assert!(store.log().has_ready() && !store.log().needs_turn());
    let after = log_files(&sim);
    assert_eq!(after[..2], before[1..]);
    assert_eq!(after.len(), 3);
    let states: Vec<FileState> = (manifest_of(&sim).files.iter())
        .filter(|file| file.kind() == FileKind::Log)
        .map(|file| file.state())
        .collect();
    assert_eq!(
        states,
        [FileState::Closed, FileState::Open, FileState::Open]
    );
    store.sync_log().expect("a sync");
    drop(store);
    let store = open(&sim, options).expect("the store");
    assert_eq!(store.versions().0, version(MADE_AT + 4));
}

/// A turn is counted where the commit that made it fails behind it: the
/// log has turned, by the one append, and the group of the commit did
/// not reach the file it turned to.
#[test]
fn a_turn_is_counted_where_the_commit_behind_it_fails() {
    let vfs = sim(81);
    let store = made(&vfs, in_order());
    store.cut_log().expect("a cut");
    let named = log_files(&vfs);
    assert_eq!(named.len(), 2);
    store
        .commit(&group(MADE_AT + 1, &[]), None)
        .expect("a commit");
    let refuse =
        |rule: FaultRule| vfs.add_rule(rule.on(OpKind::Append).times(1).torn_append(false));
    // An append is refused: the file takes no group any more.
    refuse(FaultRule::new(Fault::Enospc));
    let failed = store.commit(&group(MADE_AT + 2, &[]), None);
    assert!(
        matches!(failed, Err(Error::CommitFailed { .. })),
        "{failed:?}"
    );
    assert_eq!(store.stats().log_turns, 0);
    // The next commit turns the log, and the append of its group, the
    // second to the file it turned to, is refused.
    let id = lignin_format::FileId::new(named[1]).expect("an id");
    let turned_to = dir().join(LOG_DIR).join(numbered_name(id, "log"));
    refuse(FaultRule::new(Fault::Enospc).at(turned_to).skip(1));
    let failed = store.commit(&group(MADE_AT + 2, &[]), None);
    assert!(
        matches!(failed, Err(Error::CommitFailed { .. })),
        "{failed:?}"
    );
    let counted = store.stats();
    assert_eq!((counted.log_turns, counted.no_file_ready), (1, 0));
    assert_eq!(store.versions().0, version(MADE_AT + 1));
    assert!(store.log().needs_turn() && !store.log().has_ready());
    // The file it turned to takes no group either, and none is ready.
    no_file_ready(store.commit(&group(MADE_AT + 2, &[]), None));
    store.cut_log().expect("a cut");
    (store.commit(&group(MADE_AT + 2, &[]), None)).expect("a commit");
    let counted = store.stats();
    assert_eq!((counted.log_turns, counted.no_file_ready), (2, 1));
    store.sync_log().expect("a sync");
    drop(store);
    let store = open(&vfs, in_order()).expect("the store");
    assert_eq!(store.versions().0, version(MADE_AT + 2));
}

/// A base that is made between a turn and the next sync of the log
/// names the file that the log turned from closed, where it is durable
/// to its end, and the file that takes groups with its header alone:
/// its start record is not durable. In every state a crash leaves then,
/// an open ends the log in the file before, or follows the turn (L8); it
/// refuses none of them.
#[test]
fn a_base_between_a_turn_and_a_sync_leaves_a_log_that_reads() {
    let vfs = sim(79);
    let store = made(&vfs, in_order());
    store.cut_log().expect("a cut");
    store
        .commit(&group(MADE_AT + 1, &[]), None)
        .expect("a commit");
    // An append is refused and taken back: the file is made durable as
    // it is, and takes no group any more.
    vfs.add_rule(
        FaultRule::new(Fault::Enospc)
            .on(OpKind::Append)
            .times(1)
            .torn_append(false),
    );
    assert!(matches!(
        store.commit(&group(MADE_AT + 2, &[]), None),
        Err(Error::CommitFailed { .. })
    ));
    // The next commit turns the log before its group, and nothing of the
    // turn is durable.
    (store.commit(&group(MADE_AT + 2, &[]), None)).expect("a commit behind a turn");
    assert_eq!(
        store.versions(),
        (version(MADE_AT + 2), version(MADE_AT + 1))
    );
    store.base().expect("a base");
    let named: Vec<(FileState, u64)> = (manifest_of(&vfs).files.iter())
        .filter(|file| file.kind() == FileKind::Log)
        .map(|file| (file.state(), file.valid_len()))
        .collect();
    assert_eq!(named.len(), 2);
    assert_eq!(
        (named[0].0, named[1]),
        (FileState::Closed, (FileState::Open, 20))
    );
    drop(store);
    let mut met = BTreeSet::new();
    for after in crash_states(&vfs) {
        let store = open(&after, in_order()).expect("the store");
        met.insert(store.versions().0.get());
    }
    assert_eq!(
        met.into_iter().collect::<Vec<_>>(),
        [MADE_AT + 1, MADE_AT + 2]
    );
}

/// The log turns only to a file that a durable manifest names (L3). The
/// store without the rule turns to a file as soon as it is made: the
/// group in it is made durable, and no open finds it.
#[test]
fn a_file_that_the_log_turns_to_is_named_by_a_durable_manifest_first() {
    for (rules, kept) in [
        (Rules::ALL, true),
        (Rules::ALL.without(Rule::ReadyNamed), false),
    ] {
        let vfs = sim(78);
        let store = made(&vfs, Options { rules, ..turning() });
        store.cut_log().expect("a cut");
        // With the rule the cut's manifest names the file. Without it no
        // manifest is made, and the file is the log's as soon as it is
        // made: no durable manifest names it.
        assert_eq!(log_files(&vfs).len(), if kept { 2 } else { 1 });
        assert!(store.log().has_ready());
        // The first group fills the file and the log turns; the second
        // lies in the file it turned to. Both are made durable.
        for raw in [MADE_AT + 1, MADE_AT + 2] {
            store.commit(&group(raw, &[]), None).expect("a commit");
        }
        assert_eq!(store.sync_log().expect("a sync"), version(MADE_AT + 2));
        drop(store);
        let found = open(&vfs, turning()).expect("the store").versions().0;
        assert_eq!(found, version(MADE_AT + if kept { 2 } else { 1 }), "{kept}");
    }
}

#[test]
fn page_files_whose_naming_is_left_in_doubt_are_named_before_a_load_ends() {
    for rename in [true, false] {
        let vfs = sim(52);
        let options = Options {
            file_places: 16,
            ..in_order()
        };
        let store = made(&vfs, options);
        let mut load = store.load().expect("a load");
        fill(&mut load, 12, 3);
        in_doubt(&vfs, rename);
        assert!(
            not_ready(load.finish().map(|_| ())).contains("in doubt"),
            "{rename}"
        );
        assert_eq!(store.ended(), None);
        // The load is gone with what it wrote. The next one settles the
        // replacement first, and a commit adopts its pages.
        let (load, adopted) = loaded(&store, 12, 9);
        (store.commit(&group(MADE_AT + 1, &adopted), Some(&load))).expect("a commit");
        store.sync_log().expect("a sync");
        drop(load);
        drop(store);
        let store = open(&vfs, options).expect("the store");
        let more: Vec<(u32, u8)> = (adopted.iter())
            .map(|adopted| (adopted.page.get(), 9))
            .collect();
        assert_eq!(reads(&store, &pages(&more)), Ok(()), "{rename}");
    }
}

#[test]
fn a_crash_while_a_base_is_in_doubt_or_is_settled_leaves_a_base_that_reads() {
    let mut met = BTreeSet::new();
    let mut states = 0;
    for rename in [true, false] {
        for point in 1.. {
            let vfs = sim(53);
            let store = made(&vfs, in_order());
            store
                .commit(&group(MADE_AT + 1, &[]), None)
                .expect("a commit");
            let (made, _) = write_back(&store, MADE_AT + 1, &[2], 0, &[], 1).expect("a write-back");
            made.hand_over().expect("a hand-over");
            vfs.crash_at(CrashPoint::AfterChange(vfs.stats().changes + point));
            in_doubt(&vfs, rename);
            let mut last = MADE_AT + 1;
            let _ = (|| -> Result<(), Error> {
                let _ = store.base();
                store.commit(&group(MADE_AT + 2, &[]), None)?;
                last = MADE_AT + 2;
                store.base()?;
                store.commit(&group(MADE_AT + 3, &[]), None)?;
                last = MADE_AT + 3;
                Ok(())
            })();
            let ended = !vfs.is_powered_off();
            drop(store);
            for after in crash_states(&vfs) {
                let found = (|| -> Result<u64, String> {
                    let step = |error: Error| format!("{error}");
                    let store = open(&after, in_order()).map_err(step)?;
                    let at = store.versions().0.get();
                    if !(MADE_AT + 1..=last).contains(&at) {
                        return Err(format!("at {at}, not from {} to {last}", MADE_AT + 1));
                    }
                    let mut pages = made_pages();
                    pages.insert(2, 1);
                    reads(&store, &expected(&pages))?;
                    // It goes on: a commit, a base, and an open.
                    (store.commit(&group(at + 1, &[]), None)).map_err(step)?;
                    store.base().map_err(step)?;
                    drop(store);
                    let store = open(&after, in_order()).map_err(step)?;
                    reads(&store, &expected(&pages))?;
                    Ok(at)
                })()
                .unwrap_or_else(|error| panic!("{rename}, after change {point}: {error}"));
                met.insert((rename, found));
                states += 1;
            }
            if ended {
                assert_eq!(last, MADE_AT + 3);
                break;
            }
        }
    }
    eprintln!("a base in doubt: {states} states settled, as (rename refused, version): {met:?}");
    assert!(met.contains(&(true, MADE_AT + 3)) && met.contains(&(false, MADE_AT + 3)));
    assert!(states > 100);
}

// How many syncs a call makes.

#[test]
fn a_commit_makes_no_sync_and_every_other_call_as_many_as_its_order_asks_for() {
    let vfs = sim(60);
    let store = made(&vfs, turning());
    let syncs = |vfs: &SimVfs| vfs.stats().syncs;
    let mut before = syncs(&vfs);
    let mut made_since = |vfs: &SimVfs| {
        let now = syncs(vfs);
        let made = now - before;
        before = now;
        made
    };

    // A commit, with a load or without, and a hand-over: none.
    for raw in [MADE_AT + 1, MADE_AT + 2] {
        store.commit(&group(raw, &[]), None).expect("a commit");
    }
    assert_eq!(made_since(&vfs), 0);
    // The end of a load: the page file its images lie in.
    let (load, adopted) = loaded(&store, 3, 5);
    assert_eq!(made_since(&vfs), 1);
    (store.commit(&group(MADE_AT + 3, &adopted), Some(&load))).expect("a commit");
    assert_eq!(made_since(&vfs), 0);
    // The sync of the log: one, and none where nothing is to be made
    // durable.
    store.sync_log().expect("a sync");
    assert_eq!(made_since(&vfs), 1);
    store.sync_log().expect("a sync");
    assert_eq!(made_since(&vfs), 0);
    // A write-back of commits that are durable: the page file and the
    // journal. One more where the log is not durable up to its commit.
    let (made, _) = write_back(&store, MADE_AT + 3, &[2], 0, &[], 1).expect("a write-back");
    assert_eq!(made_since(&vfs), 2);
    made.hand_over().expect("a hand-over");
    assert_eq!(made_since(&vfs), 0);
    (store.commit(&group(MADE_AT + 4, &[]), None)).expect("a commit");
    let (made, _) = write_back(&store, MADE_AT + 4, &[3], 0, &[], 1).expect("a write-back");
    assert_eq!(made_since(&vfs), 3);
    made.hand_over().expect("a hand-over");
    // The first cut of a session, with a turn due and no file ready:
    // the file to turn to and its name, the manifest that names it and
    // its name; then, behind the turn, the start of the file that takes
    // groups now, the next file to turn to and its name, the manifest
    // and its name. The log was durable.
    store.cut_log().expect("a cut");
    assert_eq!(made_since(&vfs), 9);
    // With a file ready, nothing to turn and nothing to cut: none.
    store.cut_log().expect("a cut");
    assert_eq!(made_since(&vfs), 0);
    // A commit whose group fills the file turns the log itself: none.
    (store.commit(&group(MADE_AT + 5, &[]), None)).expect("a commit");
    assert_eq!(made_since(&vfs), 0);
    // The cut behind it: the file that the log turned from and the one
    // that takes groups now, the next file to turn to and its name, the
    // manifest and its name.
    store.cut_log().expect("a cut");
    assert_eq!(made_since(&vfs), 6);
    // A base: its pages, the file its journal goes on in and that file's
    // name, the new manifest and its name.
    store.base().expect("a base");
    assert_eq!(made_since(&vfs), 5);
    // A view, a read and the store's check of itself: none.
    let mut pages = made_pages();
    pages.extend([
        (2, 1),
        (3, 1),
        (PAGES + 1, 5),
        (PAGES + 2, 5),
        (PAGES + 3, 5),
    ]);
    assert_eq!(reads(&store, &expected(&pages)), Ok(()));
    assert_eq!(made_since(&vfs), 0);
    // A pin: the page file that the pages of its table lie in, and the
    // journal. Its release: the journal. Holes: none.
    let pin = store.pin_epoch(&store.view()).expect("a pin");
    assert_eq!(made_since(&vfs), 2);
    let (made, _) = write_back(&store, MADE_AT + 4, &[4], 0, &[], 2).expect("a write-back");
    made.hand_over().expect("a hand-over");
    assert_eq!(made_since(&vfs), 2);
    store.release_pin(pin.id).expect("a release");
    assert_eq!(made_since(&vfs), 1);
    assert!(store.give_back(usize::MAX).expect("holes").places > 0);
    assert_eq!(made_since(&vfs), 0);
    // A pin behind a commit that is not durable: the log first, one
    // sync for each of its files that is not durable. They are two
    // here, since the commit turned the log.
    let last = store.versions().0.get();
    (store.commit(&group(last + 1, &[]), None)).expect("a commit");
    assert_eq!(made_since(&vfs), 0);
    let pin = store.pin_epoch(&store.view()).expect("a pin");
    assert_eq!(made_since(&vfs), 4);
    assert_eq!(store.versions().1, version(last + 1));
    store.release_pin(pin.id).expect("a release");
    assert_eq!(made_since(&vfs), 1);
}

#[test]
fn a_page_file_that_a_failed_creation_could_not_remove_is_made_again() {
    let vfs = sim(61);
    let options = Options {
        file_places: 16,
        ..in_order()
    };
    let store = made(&vfs, options);
    // The header of the second page file is refused, and so is the
    // removal of the file that was made for it.
    let second = dir().join(PAGES_DIR).join("02.pg");
    vfs.add_rule(
        FaultRule::new(Fault::Eio)
            .on(OpKind::Write)
            .at(&second)
            .times(1),
    );
    vfs.add_rule(FaultRule::new(Fault::Eio).on(OpKind::RemoveFile).times(1));
    let mut load = store.load().expect("a load");
    fill(&mut load, 12, 3);
    assert!(matches!(load.finish(), Err(Error::Io { .. })));
    assert!(vfs.open(&second, OpenMode::Read).is_ok());
    assert_eq!(store.ended(), None);
    // The store has no such file: what lies under its name is removed,
    // and the file is made again.
    let (load, adopted) = loaded(&store, 12, 9);
    (store.commit(&group(MADE_AT + 1, &adopted), Some(&load))).expect("a commit");
    store.sync_log().expect("a sync");
    drop(load);
    drop(store);
    let store = open(&vfs, options).expect("the store");
    let more: Vec<(u32, u8)> = (adopted.iter())
        .map(|adopted| (adopted.page.get(), 9))
        .collect();
    assert_eq!(reads(&store, &pages(&more)), Ok(()));
}

// What a second thread meets while the manifest is being replaced.

/// As `made_holding`, with the options and the simulated file system.
fn made_holding_with(seed: u64, options: Options) -> (SimVfs, Store, Arc<Gate>) {
    let sim = sim(seed);
    let gate = Arc::new(Gate::default());
    let store = made_through(Holding::new(&sim, &gate), &sim, options);
    (sim, store, gate)
}

#[test]
fn a_commit_that_comes_while_the_log_is_rolled_is_taken_and_none_is_lost() {
    let (sim, store, gate) = made_holding_with(70, turning());
    let mut last = MADE_AT + 1;
    store.commit(&group(last, &[]), None).expect("a commit");
    // Three rolls, with a commit at every sync of each. A file is full at
    // its first group, so a commit turns the log as soon as a file is
    // ready: the commits take each file that a round makes, and a roll
    // that they outrun through all its rounds says that it has no file
    // to turn to yet. One that answers `Ok` has left one.
    let mut syncs = Vec::new();
    let mut outrun = 0;
    for _ in 0..3 {
        let (cut, held) = at_each_sync(
            &gate,
            || store.cut_log(),
            |_| {
                // The roll is under way. No lock that a commit or a
                // reader takes is held over its syncs: at each of them a
                // commit is taken, and a view reads.
                assert!(store.log.try_lock().is_ok());
                assert!(store.state.try_lock().is_ok());
                last += 1;
                (store.commit(&group(last, &[]), None)).expect("a commit");
                assert!(store.view().page(page(2)).is_ok());
            },
        );
        match cut {
            Ok(()) => assert!(store.log().has_ready() && !store.log().needs_turn()),
            Err(Error::NotReady { why }) => {
                assert!(why.contains("no file to turn to yet"), "{why}");
                assert!(!store.log().has_ready() && !store.log().needs_turn());
                outrun += 1;
            }
            Err(other) => panic!("{other}"),
        }
        syncs.push(held);
    }
    eprintln!("a commit at each sync of three rolls: {syncs:?} syncs, {outrun} rolls outrun");
    // The log, the file to turn to with its name, the manifest and its
    // name, at the least in one of them.
    assert!(syncs.iter().all(|held| *held >= 1), "{syncs:?}");
    assert!(syncs.iter().any(|held| *held >= 4), "{syncs:?}");
    assert!(outrun > 0);
    assert_eq!(store.versions().0, version(last));
    // No commit was refused, and the log turned behind commits.
    let counted = store.stats();
    assert_eq!(counted.no_file_ready, 0);
    assert!(counted.log_turns >= 3, "{}", counted.log_turns);
    // With no commit under it, a cut ends with a file to turn to.
    store.cut_log().expect("a cut");
    assert!(store.log().has_ready() && !store.log().needs_turn());
    // An open finds every commit.
    store.sync_log().expect("a sync");
    drop(store);
    let store = open(&sim, turning()).expect("the store");
    assert_eq!(store.versions().0, version(last));
}

#[test]
fn a_cut_that_one_commit_meets_in_each_round_ends_with_a_file_ready_and_a_turn_due() {
    let (sim, store, gate) = made_holding_with(71, turning());
    let mut last = MADE_AT + 1;
    store.commit(&group(last, &[]), None).expect("a commit");
    // A file is full at its first group. In each round that turns the
    // log, one commit comes behind the turn and before the manifest that
    // names the next file is durable: it fills the file that the log
    // turned to and finds none to turn to. So every round ends with a
    // file ready and a turn due, and the cut ends its four rounds so.
    let mut met = 0;
    let (cut, held) = at_each_sync(
        &gate,
        || store.cut_log(),
        |_| {
            let turned = !store.log().is_due();
            if turned {
                last += 1;
                (store.commit(&group(last, &[]), None)).expect("a commit");
                met += 1;
            }
        },
    );
    // It says `Ok`: the log takes groups and has a file to turn to. The
    // first round had no file to turn to and made one; the other three
    // turned.
    cut.expect("a cut");
    assert_eq!(met, 3, "{held} syncs");
    {
        let log = store.log();
        assert!(log.has_ready() && log.is_due() && !log.needs_turn());
    }
    let counted = store.stats();
    assert_eq!((counted.log_turns, counted.no_file_ready), (3, 0));
    // The next commit turns the log itself, behind its group.
    last += 1;
    (store.commit(&group(last, &[]), None)).expect("a commit");
    assert_eq!(store.stats().log_turns, 4);
    assert_eq!(store.versions().0, version(last));
    // An open finds every commit.
    store.sync_log().expect("a sync");
    drop(store);
    let store = open(&sim, turning()).expect("the store");
    assert_eq!(store.versions().0, version(last));
}

#[test]
fn a_cut_whose_turn_is_refused_in_each_round_says_that_the_log_has_to_turn_first() {
    let vfs = sim(78);
    let store = made(&vfs, in_order());
    let last = MADE_AT + 1;
    store.commit(&group(last, &[]), None).expect("a commit");
    store.sync_log().expect("a sync");
    // The append of a group is refused and leaves nothing: the file
    // takes no group any more, and no file is ready to turn to.
    let refused = || {
        FaultRule::new(Fault::Enospc)
            .on(OpKind::Append)
            .times(1)
            .torn_append(false)
    };
    vfs.add_rule(refused());
    assert!(matches!(
        store.commit(&group(last + 1, &[]), None),
        Err(Error::CommitFailed { .. })
    ));
    assert!(store.log().needs_turn() && !store.log().has_ready());

    // The first round of a cut makes the file to turn to. Each round
    // behind it turns to the file that the round before made, by one
    // append, and makes the next. The file layer takes the header of
    // each file and refuses the append of the turn, in the fourth round
    // as in the two before.
    let first = log_files(&vfs).last().expect("a file of the log") + 1;
    let file = |number: u32| {
        let id = lignin_format::FileId::new(number).expect("an id");
        dir().join(LOG_DIR).join(numbered_name(id, "log"))
    };
    for number in first..first + 3 {
        vfs.add_rule(refused().at(file(number)).skip(1));
    }
    // The cut ends its four rounds with the log still to be turned, and
    // says so: nothing is lost, and the session goes on.
    assert_eq!(not_ready(store.cut_log()), super::NOT_TURNED);
    {
        let log = store.log();
        assert!(log.needs_turn() && log.has_ready());
    }
    let counted = store.stats();
    assert_eq!((counted.log_turns, counted.no_file_ready), (0, 0));
    assert_eq!(store.ended(), None);
    assert_eq!(store.versions().0, version(last));
    // Each file whose turn was refused is named no more and is gone, and
    // the file that the fourth round made is there to turn to.
    assert_eq!(log_files(&vfs).last(), Some(&(first + 3)));
    for number in first..first + 3 {
        assert!(vfs.open(&file(number), OpenMode::Read).is_err(), "{number}");
    }

    // The commit that was refused is made again: it turns the log itself,
    // by one append, and is taken. An open finds it, in every state that
    // a crash leaves.
    (store.commit(&group(last + 1, &[]), None)).expect("a commit");
    assert_eq!(store.stats().log_turns, 1);
    store.sync_log().expect("a sync");
    for after in crash_states(&vfs) {
        let store = open(&after, in_order()).expect("the store");
        assert_eq!(store.versions().0, version(last + 1));
    }
    store.cut_log().expect("a cut");
}

#[test]
fn a_commit_whose_append_was_taken_back_is_settled_with_no_lock_of_the_log_held() {
    let (sim, store, gate) = made_holding_with(73, in_order());
    store
        .commit(&group(MADE_AT + 1, &[]), None)
        .expect("a commit");
    store.sync_log().expect("a sync");
    // A file is ready for the log to turn to.
    store.cut_log().expect("a cut");
    // The append is refused and leaves nothing: the file is made durable
    // as it is before the failure is answered.
    sim.add_rule(
        FaultRule::new(Fault::Enospc)
            .on(OpKind::Append)
            .times(1)
            .torn_append(false),
    );
    let (failed, held) = at_each_sync(
        &gate,
        || store.commit(&group(MADE_AT + 2, &[]), None),
        |_| {
            assert!(store.log.try_lock().is_ok());
            assert!(store.state.try_lock().is_ok());
            assert!(store.sync_turn.try_lock().is_err());
            assert_eq!(store.versions().0, version(MADE_AT + 1));
        },
    );
    assert_eq!(held, 1);
    assert!(matches!(failed, Err(Error::CommitFailed { .. })));
    // The next commit turns the log itself, by one append, and is taken.
    (store.commit(&group(MADE_AT + 2, &[]), None)).expect("a commit");
    assert_eq!(store.versions().0, version(MADE_AT + 2));
    assert_eq!(store.stats().no_file_ready, 0);
    // Where the sync is refused too, whether a crash brings the group
    // back is not known: the commit says so, and the session has ended.
    sim.add_rule(
        FaultRule::new(Fault::Enospc)
            .on(OpKind::Append)
            .times(1)
            .torn_append(false),
    );
    sim.add_rule(FaultRule::new(Fault::Eio).on(OpKind::SyncData).times(1));
    assert!(matches!(
        store.commit(&group(MADE_AT + 3, &[]), None),
        Err(Error::Unsettled { .. })
    ));
    assert!(store.ended().is_some());
    drop(store);
    let store = open(&sim, in_order()).expect("the store");
    assert_eq!(store.versions().0, version(MADE_AT + 2));
}

#[test]
fn a_call_that_comes_while_a_doubt_is_settled_takes_nothing() {
    let (sim, store, gate) = made_holding_with(71, in_order());
    store
        .commit(&group(MADE_AT + 1, &[]), None)
        .expect("a commit");
    let (made, _) = write_back(&store, MADE_AT + 1, &[2], 0, &[], 1).expect("a write-back");
    made.hand_over().expect("a hand-over");
    in_doubt(&sim, false);
    assert!(not_ready(store.base()).contains("in doubt"));
    // A commit settles the doubt first. While it is in the sync of the
    // directory the doubt is there for everyone else: a commit, a load and
    // a write-back that come then take nothing.
    let (committed, held) = at_each_sync(
        &gate,
        || store.commit(&group(MADE_AT + 2, &[]), None),
        |_| {
            assert!(store.state.try_lock().is_ok());
            let why = not_ready(store.commit(&group(MADE_AT + 2, &[]), None));
            assert!(why.contains("in doubt"), "{why}");
            assert!(not_ready(store.load().map(|_| ())).contains("in doubt"));
            assert!(not_ready(store.write_back().map(|_| ())).contains("in doubt"));
            assert!(not_ready(store.cut_log()).contains("turn"));
            assert_eq!(store.versions().0, version(MADE_AT + 1));
            assert!(store.view().page(page(2)).is_ok());
        },
    );
    assert_eq!(held, 1);
    assert_eq!(committed.expect("a commit").version, version(MADE_AT + 2));
    // The base is in force, and the session goes on.
    store.base().expect("a base");
    drop(store);
    let store = open(&sim, in_order()).expect("the store");
    assert_eq!(store.versions().0, version(MADE_AT + 2));
}

#[test]
fn a_doubt_whose_manifest_cannot_be_read_stays_and_one_that_does_not_read_ends_the_session() {
    let vfs = sim(72);
    let store = made(&vfs, in_order());
    store
        .commit(&group(MADE_AT + 1, &[]), None)
        .expect("a commit");
    in_doubt(&vfs, false);
    assert!(not_ready(store.base()).contains("in doubt"));
    // A read of the manifest that is refused is a refusal like that of the
    // sync: the doubt stays, and the next call asks once more.
    let manifest = dir().join(crate::v2::files::MANIFEST);
    vfs.add_rule(
        FaultRule::new(Fault::Eio)
            .on(OpKind::Open)
            .at(&manifest)
            .times(1),
    );
    let why = not_ready(store.commit(&group(MADE_AT + 2, &[]), None));
    assert!(why.contains("in doubt"), "{why}");
    assert_eq!(store.ended(), None);
    // A manifest that does not read is no doubt: the name is durable, and
    // what has it is damaged. The session has ended, and says why.
    let file = (vfs.open(&manifest, OpenMode::Write(Create::Never))).expect("the manifest");
    file.set_len(11).expect("a cut");
    drop(file);
    match store.commit(&group(MADE_AT + 2, &[]), None) {
        Err(Error::Manifest(_)) => {}
        other => panic!("{other:?}"),
    }
    assert!(store
        .ended()
        .is_some_and(|why| why.contains("does not read")));
    assert!(matches!(
        store.commit(&group(MADE_AT + 2, &[]), None),
        Err(Error::Ended { .. })
    ));
}

#[test]
fn a_doubt_whose_manifest_is_neither_of_the_two_ends_the_session() {
    let vfs = sim(77);
    let store = made(&vfs, in_order());
    store
        .commit(&group(MADE_AT + 1, &[]), None)
        .expect("a commit");
    in_doubt(&vfs, false);
    assert!(not_ready(store.base()).contains("in doubt"));
    // Another manifest lies under the name: not the one that was replaced
    // and not its replacement. That is no doubt, it is damage.
    let mut other = manifest_of(&vfs);
    other.stands_on = Some(7);
    assert!(crate::v2::files::install_manifest(&vfs, &dir(), &other).is_ok());
    match store.commit(&group(MADE_AT + 2, &[]), None) {
        Err(Error::Damaged { what }) => assert!(what.contains("neither"), "{what}"),
        other => panic!("{other:?}"),
    }
    assert!(store.ended().is_some_and(|why| why.contains("neither")));
    assert!(matches!(store.load(), Err(Error::Ended { .. })));
    assert_eq!(store.versions().0, version(MADE_AT + 1));
}

#[test]
fn the_end_of_a_load_that_finds_the_turn_taken_names_no_page_file_and_takes_nothing() {
    let vfs = sim(78);
    let options = Options {
        file_places: 16,
        ..in_order()
    };
    let store = made(&vfs, options);
    let before = manifest_of(&vfs);
    let mut load = store.load().expect("a load");
    fill(&mut load, 12, 3);
    // Another call has the turn, as a write-back, a base or a cut has it:
    // the page file that the load filled is not named, and the load does
    // not end.
    let turn = store.turn.lock().expect("the turn");
    let why = not_ready(load.finish().map(|_| ()));
    assert!(why.contains("page file"), "{why}");
    drop(turn);
    assert_eq!(manifest_of(&vfs), before);
    assert_eq!(store.ended(), None);
    // The load is gone with what it wrote. The next one ends, and a commit
    // adopts its pages.
    let (load, adopted) = loaded(&store, 12, 9);
    (store.commit(&group(MADE_AT + 1, &adopted), Some(&load))).expect("a commit");
    assert_eq!(manifest_of(&vfs).files.len(), before.files.len() + 1);
}

#[test]
fn the_groups_that_an_open_read_are_given_out_once_and_are_what_its_log_begins_with() {
    let vfs = sim(151);
    let store = made(&vfs, in_order());
    // A store that was made has read no group.
    assert_eq!(store.take_replayed(), Some(Vec::new()));
    assert_eq!(store.take_replayed(), None);

    // Three commits, of which the second adopts pages, and a write-back
    // that covers the first. No commit of a session is given out by it.
    let first = group(MADE_AT + 1, &[]);
    store.commit(&first, None).expect("a commit");
    let (load, adopted) = loaded(&store, 2, 5);
    let second = group(MADE_AT + 2, &adopted);
    store.commit(&second, Some(&load)).expect("a commit");
    drop(load);
    let (made, _) = write_back(&store, MADE_AT + 1, &[2], 0, &[], 1).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    let third = group(MADE_AT + 3, &[]);
    store.commit(&third, None).expect("a commit");
    store.sync_log().expect("a sync");
    assert_eq!(store.take_replayed(), None);
    drop(store);

    // The log ends with a group that is not whole: the half of the
    // fourth commit's.
    let fourth = group(MADE_AT + 4, &[]);
    tail(
        &vfs,
        LOG_DIR,
        "log",
        log_file(&vfs),
        &fourth[..fourth.len() / 2],
    );

    // The open reads the groups above the covered commit, the second and
    // the third, and not the one that is not whole. They are given out
    // as they were committed, one behind the other, once.
    let store = open(&vfs, in_order()).expect("the store");
    assert_eq!(store.versions().0, version(MADE_AT + 3));
    assert_eq!(store.view().table().head().covers, version(MADE_AT + 1));
    let groups = [second.as_slice(), third.as_slice()].concat();
    let replayed = store.take_replayed().expect("the first call");
    assert_eq!(replayed, groups);
    // They are what the file of the log of this session begins with, and
    // all that it holds.
    let first_item = lignin_format::v2::log::FIRST_ITEM_OFFSET;
    let in_file = |vfs: &SimVfs| {
        let id = lignin_format::FileId::new(log_file(vfs)).expect("an id");
        let path = dir().join(LOG_DIR).join(numbered_name(id, "log"));
        let file = vfs.open(&path, OpenMode::Read).expect("the file");
        let mut bytes = vec![0; (file.len().expect("a length") - first_item) as usize];
        (file.read_exact_at(&mut bytes, first_item)).expect("its groups");
        bytes
    };
    assert_eq!(in_file(&vfs), groups);
    // A commit of this session is in the file and is not given out.
    (store.commit(&fourth, None)).expect("a commit");
    assert_eq!(
        in_file(&vfs),
        [groups.as_slice(), fourth.as_slice()].concat()
    );
    assert_eq!(store.take_replayed(), None);

    // An open behind a write-back that covers every commit reads no
    // group, and says so with no byte.
    let (made, _) = write_back(&store, MADE_AT + 4, &[3], 0, &[], 2).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    drop(store);
    let store = open(&vfs, in_order()).expect("the store");
    assert_eq!(store.take_replayed(), Some(Vec::new()));
    assert_eq!(store.take_replayed(), None);
}

#[test]
fn the_figures_of_a_base_are_the_bytes_of_the_journal_behind_it_and_the_pages_it_lies_in() {
    let vfs = sim(157);
    let store = made(&vfs, in_order());
    // The bytes of the records in the file of the journal that the
    // manifest names, as the file has them.
    let in_file = |vfs: &SimVfs| {
        let files = journal_files(vfs);
        assert_eq!(files.len(), 1);
        let id = lignin_format::FileId::new(files[0]).expect("an id");
        let path = dir().join(JOURNAL_DIR).join(numbered_name(id, "jnl"));
        let len = (vfs.open(&path, OpenMode::Read).expect("the file"))
            .len()
            .expect("a length");
        len - lignin_format::v2::file::FileHeader::ENCODED_LEN as u64
    };
    // The places that are taken and that the newest state does not name:
    // with no pin they are the pages of the base.
    let beside_the_state = |store: &Store| {
        let taken = (store.state().ledger.space())
            .places(crate::v2::space::PlaceState::Taken)
            .count();
        (taken - store.view().numbers().count()) as u64
    };

    // A store that was made: the journal holds nothing, and the base is
    // a page of the table, one of the directory and one of the free map.
    let made_at = store.base_figures();
    assert_eq!((made_at.journal_bytes, in_file(&vfs)), (0, 0));
    assert_eq!(made_at.base_pages, 3);
    assert_eq!(made_at.base_pages, beside_the_state(&store));

    // A write-back is a record behind the base, which stays the base.
    (store.commit(&group(MADE_AT + 1, &[]), None)).expect("a commit");
    let (made, _) = write_back(&store, MADE_AT + 1, &[2, 5], 1, &[7], 1).expect("a write-back");
    let recorded = store.base_figures();
    assert!(recorded.journal_bytes > 0);
    assert_eq!(recorded.journal_bytes, in_file(&vfs));
    drop(made.hand_over().expect("a hand-over"));
    assert_eq!(store.base_figures(), recorded);
    assert_eq!(recorded.base_pages, made_at.base_pages);
    assert_eq!(recorded.base_pages, beside_the_state(&store));

    // A pin and its release are records too.
    let pin = store.pin_epoch(&store.view()).expect("a pin");
    let pinned = store.base_figures();
    assert!(pinned.journal_bytes > recorded.journal_bytes);
    assert_eq!(pinned.journal_bytes, in_file(&vfs));
    store.release_pin(pin.id).expect("a release");
    let released = store.base_figures();
    assert!(released.journal_bytes > pinned.journal_bytes);
    assert_eq!(released.journal_bytes, in_file(&vfs));
    assert_eq!(released.base_pages, made_at.base_pages);

    // An open writes the records that no base holds into the file of
    // its session: they are behind the base as before.
    drop(store);
    let store = open(&vfs, in_order()).expect("the store");
    let opened = store.base_figures();
    assert!(opened.journal_bytes > 0);
    assert_eq!(opened.journal_bytes, in_file(&vfs));
    assert_eq!(opened.base_pages, made_at.base_pages);

    // A base begins the journal anew, and the pages are its own.
    store.base().expect("a base");
    let based = store.base_figures();
    assert_eq!((based.journal_bytes, in_file(&vfs)), (0, 0));
    assert_eq!(based.base_pages, beside_the_state(&store));
    (store.commit(&group(MADE_AT + 2, &[]), None)).expect("a commit");
    let (made, _) = write_back(&store, MADE_AT + 2, &[3], 0, &[], 2).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    let after = store.base_figures();
    assert_eq!(after.journal_bytes, in_file(&vfs));
    assert!(after.journal_bytes > 0 && after.journal_bytes < released.journal_bytes);
    assert_eq!(after.base_pages, based.base_pages);
    // An open behind the base finds the same figures.
    drop(store);
    let store = open(&vfs, in_order()).expect("the store");
    assert_eq!(store.base_figures(), after);
}
