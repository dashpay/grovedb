//! The log of the store: groups appended, made durable and read back, a
//! turn to another file, and what a failed append, a failed sync and a
//! crash leave.

use std::{path::PathBuf, sync::Arc};

use lignin_format::{
    v2::{
        log::{GroupWriter, LogStart, FIRST_ITEM_OFFSET},
        manifest::{FileState, LiveFile, Position},
        Adopted, Counter, Identity, PageNumber, Place,
    },
    CommitVersion, FileId,
};
use lignin_io::{
    sim::{Fault, FaultRule, OpKind, SimConfig},
    OpenMode, SimVfs, Vfs,
};

use super::{group_facts, read_log, Log, LogFile, LogRead, NotAppended};
use crate::v2::{
    error::Error,
    files::{numbered_name, LOG_DIR},
    rules::{Rule, Rules},
};

fn sim(seed: u64) -> SimVfs {
    SimVfs::new(SimConfig::new(seed))
}

fn dir() -> PathBuf {
    PathBuf::from("/db")
}

fn version(raw: u64) -> CommitVersion {
    CommitVersion::new(raw).expect("a version")
}

fn counter(raw: u64) -> Counter {
    Counter::at(Identity::new(raw).expect("an identity"))
}

fn file_id(raw: u32) -> FileId {
    FileId::new(raw).expect("a file id")
}

/// The group of the commit `raw`: its counter, and the pages it adopts.
/// What else a group holds is not the store's to read.
fn group(raw: u64, adopted: &[(u32, u32)]) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut writer = GroupWriter::new(version(raw), counter(raw + 100), &mut bytes);
    for &(page, place) in adopted {
        writer
            .adopted(Adopted {
                page: PageNumber::new(page).expect("a page number"),
                place: Place::new(1, place).expect("a place"),
            })
            .expect("an adopted page");
    }
    writer.finish().expect("a group");
    bytes
}

/// The directory of a store with its log, which goes on in file 1 after
/// the commit `after`. The file and its name are durable.
fn log_after(vfs: &SimVfs, after: u64) -> Log {
    vfs.create_dir(&dir()).expect("a directory");
    vfs.create_dir(&dir().join(LOG_DIR)).expect("a directory");
    let start = LogStart {
        base: 0,
        after: version(after),
    };
    let mut file = LogFile::create(vfs, &dir(), FileId::MIN, start, &[], version(after))
        .expect("a file of the log");
    durable(vfs, &mut file);
    vfs.sync_dir(&dir()).expect("a sync");
    vfs.sync_dir(std::path::Path::new("/")).expect("a sync");
    Log::new(Arc::new(vfs.clone()), &dir(), file, counter(after + 100), 0)
}

/// Makes a file of the log and its name durable, as the manifest's
/// replacement that names it does.
fn durable(vfs: &SimVfs, file: &mut LogFile) {
    file.handle().sync_data().expect("a sync");
    file.synced();
    vfs.sync_dir(&dir().join(LOG_DIR)).expect("a sync");
}

fn append(log: &mut Log, raw: u64) -> Result<(), NotAppended> {
    let bytes = group(raw, &[]);
    let facts = group_facts(&bytes, log.last()).expect("a group");
    log.append_settled(&bytes, &facts)
}

/// Makes the file that `log` turns to next, durable with its name, as
/// the manifest's replacement that names it does.
fn make_ready(vfs: &SimVfs, log: &mut Log) {
    let mut next = log.next_file().expect("a file of the log");
    durable(vfs, &mut next);
    log.ready(next);
}

/// Turns `log` to another file: the file is made ready, and the turn is
/// its one append. Nothing of the turn is made durable.
fn turn(vfs: &SimVfs, log: &mut Log) {
    make_ready(vfs, log);
    log.turn_now().expect("a turn");
}

/// The position of the first group of the file `file` of a log.
fn start_of(file: FileId) -> Position {
    Position {
        file,
        offset: super::FIRST_ITEM_OFFSET,
    }
}

fn read(vfs: &SimVfs, files: &[LiveFile], covered: u64) -> Result<LogRead, Error> {
    read_log(
        vfs,
        &dir(),
        files,
        start_of(FileId::MIN),
        version(covered),
        Rules::ALL,
    )
}

fn versions(read: &LogRead) -> Vec<u64> {
    (read.facts.iter())
        .map(|facts| facts.version.get())
        .collect()
}

fn damaged(result: Result<LogRead, Error>) -> &'static str {
    match result {
        Err(Error::Damaged { what }) => what,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_group_is_the_one_whole_group_of_the_commit_after_the_last() {
    let bytes = group(8, &[(2, 20), (3, 30)]);
    let facts = group_facts(&bytes, version(7)).expect("the group of commit 8");
    assert_eq!((facts.version, facts.counter), (version(8), counter(108)));
    let adopted: Vec<_> = (facts.adopted.iter())
        .map(|adopted| (adopted.page.get(), adopted.place.index()))
        .collect();
    assert_eq!(adopted, [(2, 20), (3, 30)]);

    // The group of another commit than the next.
    for after in [6, 8] {
        assert!(matches!(
            group_facts(&bytes, version(after)),
            Err(Error::Group(Some(_)))
        ));
    }
    // A group that is cut, and no bytes at all.
    assert!(matches!(
        group_facts(&bytes[..bytes.len() - 1], version(7)),
        Err(Error::Group(Some(_)))
    ));
    assert!(matches!(
        group_facts(&[], version(7)),
        Err(Error::Group(None))
    ));
    // Two groups, and a group with a byte behind it.
    let mut two = bytes.clone();
    two.extend(group(9, &[]));
    assert!(matches!(
        group_facts(&two, version(7)),
        Err(Error::Group(None))
    ));
    let mut more = bytes;
    more.push(0);
    assert!(matches!(
        group_facts(&more, version(7)),
        Err(Error::Group(None))
    ));
}

#[test]
fn groups_are_appended_made_durable_and_read_back() {
    let vfs = sim(1);
    let mut log = log_after(&vfs, 4);
    for raw in 5..=9 {
        append(&mut log, raw).expect("an append");
    }
    assert_eq!(
        (log.last(), log.durable(), log.counter()),
        (version(9), version(4), counter(109))
    );
    // A manifest that is made now names the file open, at the length that
    // is durable.
    let files = log.live(None).expect("the files");
    assert_eq!(files.len(), 1);
    assert_eq!(
        (files[0].state(), files[0].valid_len()),
        (FileState::Open, FIRST_ITEM_OFFSET)
    );
    assert_eq!(log.sync().expect("a sync"), version(9));
    assert_eq!(log.durable(), version(9));
    // A sync with nothing to make durable is no call of the file layer.
    let syncs = vfs.stats().syncs;
    assert_eq!(log.sync().expect("a sync"), version(9));
    assert_eq!(vfs.stats().syncs, syncs);

    // An open reads the groups of the commits above the covered one.
    let files = log.live(None).expect("the files");
    let read_back = read(&vfs, &files, 6).expect("the log");
    assert_eq!(versions(&read_back), [7, 8, 9]);
    assert_eq!(
        read_back.groups,
        [group(7, &[]), group(8, &[]), group(9, &[])].concat()
    );
    assert_eq!(read_back.last, Some((version(9), counter(109))));
    let all: usize = (5..=9).map(|raw| group(raw, &[]).len()).sum();
    assert_eq!(read_back.address, FIRST_ITEM_OFFSET + all as u64);
    // Every group is covered: none is given, and the last is known.
    let covered = read(&vfs, &files, 9).expect("the log");
    assert!(covered.groups.is_empty() && covered.facts.is_empty());
    assert_eq!(covered.last, Some((version(9), counter(109))));

    // The pages cover a commit below the log's first, or above its last.
    assert!(damaged(read(&vfs, &files, 3)).contains("begins above"));
    assert!(damaged(read(&vfs, &files, 10)).contains("does not have"));
    // No file of the log where it is to go on.
    assert!(damaged(read(&vfs, &[], 4)).contains("names no file"));
}

#[test]
fn a_sample_of_the_log_gives_the_groups_above_a_commit_up_to_its_moment() {
    let vfs = sim(21);
    let mut log = log_after(&vfs, 4);
    for raw in 5..=7 {
        append(&mut log, raw).expect("an append");
    }
    turn(&vfs, &mut log);
    for raw in 8..=9 {
        append(&mut log, raw).expect("an append");
    }
    let sample = log.sample();
    assert_eq!(sample.last(), version(9));
    // What is appended behind the sample is none of it.
    append(&mut log, 10).expect("an append");
    let up_to_nine =
        |from: u64| -> Vec<u8> { (from..=9).flat_map(|raw| group(raw, &[])).collect() };
    let before = vfs.stats();
    // Every group above a commit, from the file the log turned from on,
    // from its middle, and from the file it turned to alone.
    assert_eq!(
        sample.groups_above(version(4)).expect("groups"),
        up_to_nine(5)
    );
    assert_eq!(
        sample.groups_above(version(6)).expect("groups"),
        up_to_nine(7)
    );
    assert_eq!(
        sample.groups_above(version(7)).expect("groups"),
        up_to_nine(8)
    );
    assert!(sample.groups_above(version(9)).expect("none").is_empty());
    // It reads, and changes and syncs nothing.
    let after = vfs.stats();
    assert_eq!((after.changes, after.syncs), (before.changes, before.syncs));

    // The log is cut of the file it turned from. The sample reads that
    // file through the handle that wrote it.
    log.sync().expect("a sync");
    assert_eq!(log.covered(version(7)), 1);
    log.dropped(1);
    let first = dir().join(LOG_DIR).join(numbered_name(FileId::MIN, "log"));
    assert!(vfs.open(&first, OpenMode::Read).is_err());
    assert_eq!(
        sample.groups_above(version(4)).expect("groups"),
        up_to_nine(5)
    );

    // A sample that is taken now is of the log as it is now: up to the
    // tenth commit, and with no group of the file that is gone. Whoever
    // asks it for one is told, and is given no part of the log.
    let later = log.sample();
    assert_eq!(later.last(), version(10));
    assert_eq!(
        later.groups_above(version(7)).expect("groups"),
        [group(8, &[]), group(9, &[]), group(10, &[])].concat()
    );
    assert!(matches!(
        later.groups_above(version(4)),
        Err(Error::Damaged { what }) if what.contains("does not hold the group")
    ));
}

#[test]
fn the_log_turns_to_another_file_and_drops_what_is_covered() {
    let vfs = sim(2);
    let mut log = log_after(&vfs, 0);
    for raw in 1..=3 {
        append(&mut log, raw).expect("an append");
    }
    log.sync().expect("a sync");
    let states = |files: &[LiveFile]| -> Vec<_> {
        (files.iter())
            .map(|file| (file.number(), file.state(), file.valid_len()))
            .collect()
    };
    let (header, first_item) = (20, super::FIRST_ITEM_OFFSET);
    let whole = log.active_len();
    let mut next = log.next_file().expect("a file of the log");
    assert_eq!((next.id(), log.last_id()), (file_id(2), file_id(2)));
    assert!(!log.has_ready());
    // The manifest that names the file to turn to: both open, the file
    // to turn to with its header alone.
    let files = log.live(Some(&next)).expect("the files");
    assert_eq!(
        states(&files),
        [(1, FileState::Open, whole), (2, FileState::Open, header)]
    );
    durable(&vfs, &mut next);
    log.ready(next);
    assert!(log.has_ready());
    assert_eq!(states(&log.live(None).expect("the files")), states(&files));
    // The turn. The file before is durable to its end and so is named
    // closed; of the file that takes groups now nothing but the header
    // is durable, and the log is not cut to it.
    log.turn_now().expect("a turn");
    assert!(!log.has_ready() && log.turned_from_are_durable());
    assert_eq!(log.first(), (FileId::MIN, version(0)));
    assert_eq!(
        states(&log.live(None).expect("the files")),
        [(1, FileState::Closed, whole), (2, FileState::Open, header)]
    );
    assert_eq!(log.covered(version(3)), 0);
    // The next file is made ready before the groups come that fill this
    // one, as a store does it: every group is durable by then, and with
    // it the start record of this file, so the file before it can go.
    make_ready(&vfs, &mut log);
    assert_eq!(log.covered(version(3)), 1);
    for raw in 4..=6 {
        append(&mut log, raw).expect("an append");
    }
    // The turn is one append and no sync. A file that the log turned
    // from and that is not durable to its end stays open, with what is
    // durable of it, and no file to turn to is named behind it.
    log.turn_now().expect("a turn");
    assert!(!log.has_ready() && !log.turned_from_are_durable());
    let files = log.live(None).expect("the files");
    assert_eq!(
        states(&files)[1..],
        [
            (2, FileState::Open, first_item),
            (3, FileState::Open, header)
        ]
    );
    log.sync().expect("a sync");
    assert!(log.turned_from_are_durable());
    let files = log.live(None).expect("the files");
    assert_eq!(
        (states(&files)[1].1, states(&files)[2]),
        (FileState::Closed, (3, FileState::Open, first_item))
    );
    assert_eq!(
        versions(&read(&vfs, &files, 2).expect("the log")),
        [3, 4, 5, 6]
    );

    // A file that the log turned from, all of whose groups are covered,
    // is dropped, once the file behind it is durable up to its start.
    assert_eq!(
        (
            log.covered(version(2)),
            log.covered(version(3)),
            log.covered(version(6))
        ),
        (0, 1, 2)
    );
    log.dropped(1);
    assert_eq!(log.first(), (file_id(2), version(3)));
    let first = (dir().join(LOG_DIR)).join(numbered_name(FileId::MIN, "log"));
    assert!(vfs.open(&first, OpenMode::Read).is_err());
    let files = log.live(None).expect("the files");
    assert_eq!(files.len(), 2);
    let from_two = |covered| {
        read_log(
            &vfs,
            &dir(),
            &files,
            start_of(file_id(2)),
            version(covered),
            Rules::ALL,
        )
    };
    assert_eq!(versions(&from_two(3).expect("the log")), [4, 5, 6]);
    assert!(damaged(from_two(2)).contains("begins above"));
}

/// Every state a crash can leave of `vfs`, or a sample where they are too
/// many.
fn crash_states(vfs: &SimVfs) -> Vec<SimVfs> {
    let image = vfs.crash_image();
    let mut plans = vec![image.lose_all(), image.keep_all()];
    match image.every_plan(64) {
        Some(every) => plans.extend(every),
        None => {
            plans.extend(image.prefixes());
            plans.extend(image.holes());
            plans.extend((0..8).map(|draw| image.sample(draw)));
        }
    }
    (plans.iter())
        .map(|plan| image.recover(plan).expect("a plan of the image"))
        .collect()
}

/// Pages for a group to adopt, so that the group is longer than two
/// sectors of the simulated device and an append can leave a part of it.
fn many() -> Vec<(u32, u32)> {
    (1..=120).map(|page| (page, 1_000 + page)).collect()
}

#[test]
fn a_group_whose_append_failed_is_not_in_the_log_and_never_will_be() {
    // What an append that fails leaves of its group: nothing; a part, or
    // bytes of its length that are not the group; or all of it.
    let (mut nothing, mut part, mut all) = (0, 0, 0);
    for seed in 0..64 {
        let fault = [Fault::Eio, Fault::Enospc][seed as usize % 2];
        let vfs = sim(seed);
        let mut log = log_after(&vfs, 0);
        for raw in 1..=2 {
            append(&mut log, raw).expect("an append");
        }
        let third = group(3, &many());
        assert!(third.len() > 1_024);
        let facts = group_facts(&third, log.last()).expect("a group");
        vfs.add_rule(FaultRule::new(fault).on(OpKind::Append).times(1));
        match log.append_settled(&third, &facts) {
            // The whole group is in the file as it was given: the commit
            // has happened, whatever the file layer answered. The file
            // takes no group behind it: its handle may append no more.
            Ok(()) => {
                all += 1;
                assert!(log.needs_turn());
                let next = group(4, &[]);
                let facts = group_facts(&next, log.last()).expect("a group");
                assert!(matches!(
                    log.append_settled(&next, &facts),
                    Err(NotAppended::NeedsTurn)
                ));
                assert_eq!(log.last(), version(3), "{seed}");
                log.sync().expect("a sync");
                let files = log.live(None).expect("the files");
                for after in crash_states(&vfs) {
                    assert_eq!(
                        versions(&read(&after, &files, 0).expect("the log")),
                        [1, 2, 3],
                        "{seed}"
                    );
                }
                continue;
            }
            Err(NotAppended::Failed(_)) => {}
            Err(other) => panic!("{seed}: {other:?}"),
        }
        assert!(log.needs_turn());
        assert_eq!(log.last(), version(2), "{seed}");
        // Where nothing of the group stays, the file was made durable as
        // it is.
        if log.durable() == version(2) {
            nothing += 1;
        } else {
            part += 1;
        }
        // No group is taken until the log has turned to another file.
        assert!(matches!(
            log.append_settled(&third, &facts),
            Err(NotAppended::NeedsTurn)
        ));
        // No crash brings the group back, whatever it keeps.
        let files = log.live(None).expect("the files");
        for after in crash_states(&vfs) {
            let read_back = read(&after, &files, 0).expect("the log");
            assert!(
                versions(&read_back).iter().all(|version| *version <= 2),
                "{seed}"
            );
        }
        // The turn makes the groups of the file durable and names it
        // closed at their length, and the commit that failed is taken.
        turn(&vfs, &mut log);
        assert_eq!(log.durable(), version(2));
        log.append_settled(&third, &facts).expect("an append");
        log.sync().expect("a sync");
        let files = log.live(None).expect("the files");
        for after in crash_states(&vfs) {
            assert_eq!(
                versions(&read(&after, &files, 0).expect("the log")),
                [1, 2, 3],
                "{seed}"
            );
        }
    }
    eprintln!("an append that failed left nothing {nothing} times, a part {part}, all {all}");
    assert!(nothing > 0 && part > 0 && all > 0);
}

#[test]
fn an_append_that_cannot_be_settled_ends_the_log() {
    // The append fails with nothing of its group left, and the sync that
    // is to make the file durable as it is fails as well.
    let mut met = 0;
    for seed in 0..24 {
        let vfs = sim(seed);
        let mut log = log_after(&vfs, 0);
        append(&mut log, 1).expect("an append");
        vfs.add_rule(FaultRule::new(Fault::Eio).on(OpKind::Append).times(1));
        vfs.add_rule(FaultRule::new(Fault::Eio).on(OpKind::SyncData).times(1));
        match append(&mut log, 2) {
            Err(NotAppended::Unsettled(_)) => met += 1,
            // The group is there after all, or a part of it stays: no
            // sync was asked for.
            Ok(()) | Err(NotAppended::Failed(_)) => continue,
            other => panic!("{seed}: {other:?}"),
        }
        assert!(log.ended().is_some());
        assert!(matches!(append(&mut log, 2), Err(NotAppended::Ended(_))));
        assert!(matches!(log.sync(), Err(Error::Ended { .. })));
    }
    assert!(met > 0);
}

#[test]
fn a_sync_that_failed_ends_the_log() {
    let vfs = sim(3);
    let mut log = log_after(&vfs, 0);
    for raw in 1..=2 {
        append(&mut log, raw).expect("an append");
    }
    vfs.add_rule(FaultRule::new(Fault::Eio).on(OpKind::SyncData).times(1));
    assert!(matches!(log.sync(), Err(Error::Io { .. })));
    // What was not durable is not known from then on: the log makes
    // nothing durable and takes nothing in this session.
    assert_eq!(log.durable(), version(0));
    assert_eq!(log.ended(), Some("a sync of the log failed"));
    assert!(matches!(log.sync(), Err(Error::Ended { .. })));
    assert!(matches!(append(&mut log, 3), Err(NotAppended::Ended(_))));
    assert_eq!(log.last(), version(2));
}

#[test]
fn every_state_a_crash_leaves_reads_as_the_first_groups_and_all_that_were_durable() {
    let vfs = sim(4);
    let mut log = log_after(&vfs, 0);
    for raw in 1..=3 {
        append(&mut log, raw).expect("an append");
    }
    log.sync().expect("a sync");
    for raw in 4..=6 {
        append(&mut log, raw).expect("an append");
    }
    let files = log.live(None).expect("the files");
    let mut lengths = std::collections::BTreeSet::new();
    for after in crash_states(&vfs) {
        let read_back = read(&after, &files, 0).expect("the log");
        let read_versions = versions(&read_back);
        // The groups that are read are the first of those that were
        // appended, in their order, and those that were durable are among
        // them.
        assert!(read_versions.len() >= 3, "{read_versions:?}");
        assert_eq!(
            read_versions,
            (1..=read_versions.len() as u64).collect::<Vec<_>>()
        );
        lengths.insert(read_versions.len());
    }
    assert_eq!(
        lengths.into_iter().collect::<Vec<_>>(),
        [3, 4, 5, 6],
        "every count of groups that a crash can leave was met"
    );
}

#[test]
fn a_torn_end_is_the_end_of_the_log_and_a_fault_in_whole_frames_is_none() {
    let vfs = sim(5);
    let mut log = log_after(&vfs, 0);
    for raw in 1..=2 {
        append(&mut log, raw).expect("an append");
    }
    log.sync().expect("a sync");
    let files = log.live(None).expect("the files");
    // The session ends: its handle is the one writer of the file.
    drop(log);
    let path = (dir().join(LOG_DIR)).join(numbered_name(FileId::MIN, "log"));
    let tail = |bytes: &[u8]| {
        let file = (vfs.open(&path, OpenMode::Append(lignin_io::Create::IfMissing)))
            .expect("the file of the log");
        file.append(bytes).expect("an append");
    };
    // A group that is cut, behind the groups of the log: the end.
    let third = group(3, &[]);
    tail(&third[..third.len() - 3]);
    assert_eq!(versions(&read(&vfs, &files, 0).expect("the log")), [1, 2]);
    // The same in a file that the manifest names closed is read only up
    // to the length it is closed at.
    let closed: Vec<LiveFile> = (files.iter())
        .map(|file| {
            let len = FIRST_ITEM_OFFSET + (group(1, &[]).len() + group(2, &[]).len()) as u64;
            LiveFile::new(file.kind(), FileState::Closed, file.number(), len).expect("a file")
        })
        .collect();
    assert_eq!(versions(&read(&vfs, &closed, 0).expect("the log")), [1, 2]);

    // A whole group of another commit than the next, behind them: its
    // frames hold, so it is no end, and the store is refused.
    let vfs = sim(5);
    let mut log = log_after(&vfs, 0);
    append(&mut log, 1).expect("an append");
    log.sync().expect("a sync");
    let files = log.live(None).expect("the files");
    drop(log);
    let file = (vfs.open(&path, OpenMode::Append(lignin_io::Create::IfMissing)))
        .expect("the file of the log");
    file.append(&group(5, &[])).expect("an append");
    assert!(matches!(read(&vfs, &files, 0), Err(Error::File(_))));
}

#[test]
fn a_record_of_a_kind_that_is_not_given_refuses_the_store_and_is_no_end() {
    let vfs = sim(6);
    let mut log = log_after(&vfs, 0);
    append(&mut log, 1).expect("an append");
    log.sync().expect("a sync");
    let files = log.live(None).expect("the files");
    drop(log);
    // A record of the kind 9 in a frame whose checksum holds, and the
    // group of the next commit behind it.
    let path = (dir().join(LOG_DIR)).join(numbered_name(FileId::MIN, "log"));
    let file =
        (vfs.open(&path, OpenMode::Append(lignin_io::Create::Never))).expect("the file of the log");
    let mut later = Vec::new();
    lignin_format::header::write_record(&[9, 0xAA], &mut later).expect("a frame");
    file.append(&later).expect("an append");
    file.append(&group(2, &[])).expect("an append");
    let before = vfs.fingerprint();
    match read(&vfs, &files, 0) {
        Err(Error::LaterVersion { what }) => assert_eq!(what, "a record or an entry of the log"),
        other => panic!("{other:?}"),
    }
    assert_eq!(vfs.fingerprint(), before);
    // A reader without the rule takes it for the end, and the commit
    // behind it is lost.
    let without = Rules::ALL.without(Rule::KnownKinds);
    let read_back = read_log(
        &vfs,
        &dir(),
        &files,
        start_of(FileId::MIN),
        version(0),
        without,
    );
    assert_eq!(versions(&read_back.expect("the log")), [1]);
}

/// Sessions of sixty steps, drawn: appends, syncs, the making of the
/// file to turn to where none is ready, turns to it that are one append
/// and no sync, and the dropping of files that are covered. The log keeps
/// `kept`, and an open reads with `read_with`. After every step, every
/// state a crash can leave is read as an open reads it, twice: with the
/// files as a manifest of that moment names them, and as the last
/// manifest of the session named them, which is one that named the file
/// to turn to or dropped files. Answers the first state that does not
/// read as the groups up to one that is durable or later, in their
/// order; and what was counted.
///
/// A session here has a manifest at once, whole. What a store leaves
/// between the making of a file and the manifest that names it, and a
/// replacement of the manifest that is left in doubt, are the store's to
/// show: the tests of `write` crash it at every change of its cuts and
/// of a turn, and leave the replacement of a cut in doubt.
fn long_sessions(kept: Rules, read_with: Rules) -> (Option<String>, [usize; 4]) {
    let mut counts = [0usize; 4];
    for seed in 0..24u64 {
        let vfs = sim(100 + seed);
        let mut log = log_after(&vfs, 0).keeping(kept);
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut draw = |bound: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % bound
        };
        // What a manifest names: the files, the first of them, and the
        // version of the last group before it.
        let names = |log: &Log| {
            let (first, after) = log.first();
            (log.live(None).expect("the files"), first, after.get())
        };
        let mut last = 0;
        let mut named = names(&log);
        for _ in 0..60 {
            match draw(10) {
                0..=4 => {
                    last += 1;
                    append(&mut log, last).expect("an append");
                    counts[0] += 1;
                }
                5 | 6 => {
                    assert_eq!(log.sync().expect("a sync"), version(last));
                    counts[1] += 1;
                }
                7 => {
                    // The file to turn to is made where none is ready,
                    // and a manifest names it: every group is durable by
                    // then.
                    if !log.has_ready() {
                        make_ready(&vfs, &mut log);
                        named = names(&log);
                    }
                }
                8 => {
                    // The turn, where a file is ready: one append.
                    if log.has_ready() {
                        log.turn_now().expect("a turn");
                        counts[2] += 1;
                    }
                }
                _ => {
                    // What a record covers is named no more, and removed.
                    let covered = log.covered(version(last / 2));
                    log.dropped(covered);
                    named = names(&log);
                    counts[3] += covered;
                }
            }
            // In every state a crash can leave now, the log reads as the
            // groups up to one that is durable or later, in their order.
            let durable = log.durable().get();
            let now = names(&log);
            for after in crash_states(&vfs) {
                for (files, first, from) in [&now, &named] {
                    let from = *from;
                    let read_back = read_log(
                        &after,
                        &dir(),
                        files,
                        start_of(*first),
                        version(from),
                        read_with,
                    );
                    let read_versions = match read_back {
                        Ok(read_back) => versions(&read_back),
                        Err(error) => return (Some(format!("{seed}: {error:?}")), counts),
                    };
                    let reached = read_versions.last().copied().unwrap_or(from);
                    let in_order = read_versions == (from + 1..=reached).collect::<Vec<_>>();
                    if !(in_order && reached >= durable && reached <= last) {
                        let what =
                            format!("{seed}: {read_versions:?}, durable {durable} of {last}");
                        return (Some(what), counts);
                    }
                }
            }
        }
    }
    (None, counts)
}

#[test]
fn every_state_a_crash_can_leave_of_long_sessions() {
    let (failed, counts) = long_sessions(Rules::ALL, Rules::ALL);
    assert_eq!(failed, None);
    eprintln!(
        "long sessions: {} appends, {} syncs, {} turns, {} files dropped",
        counts[0], counts[1], counts[2], counts[3]
    );
    assert!(counts.iter().all(|count| *count >= 20), "{counts:?}");
}

/// Each rule of the turn is what keeps those sessions whole (L7, L8):
/// with one taken out, a state that a crash leaves does not read as the
/// log. A sync that leaves out the file the log turned from loses a group
/// that was durable; a file that is named closed before it is durable to
/// its end is shorter than its manifest says; and an open that follows a
/// start record which does not go on reads groups with others missing
/// before them.
#[test]
fn the_lack_of_each_rule_of_the_turn_fails_a_long_session() {
    let without = |rule| Rules::ALL.without(rule);
    let (failed, _) = long_sessions(without(Rule::BeforeFirst), Rules::ALL);
    let failed = failed.expect("a sync that leaves out the file before");
    assert!(failed.contains("durable"), "{failed}");
    let (failed, _) = long_sessions(without(Rule::ClosedOnceDurable), Rules::ALL);
    let failed = failed.expect("a file that is named closed too early");
    assert!(
        failed.contains("shorter than the manifest says"),
        "{failed}"
    );
    let (failed, _) = long_sessions(Rules::ALL, without(Rule::StartGoesOn));
    let failed = failed.expect("a start record that does not go on is followed");
    assert!(failed.contains("durable"), "{failed}");
}

/// With no file ready the log does not turn. A file that is full goes on
/// taking groups; one that takes none any more says that the log has to
/// turn first, and the group is taken as soon as a file is ready, by the
/// turn's one append and its own.
#[test]
fn with_no_file_ready_the_log_does_not_turn_and_says_so() {
    let vfs = sim(21);
    let mut log = log_after(&vfs, 0);
    append(&mut log, 1).expect("an append");
    assert!(!log.has_ready());
    // Nothing asks for a turn, and nothing is ready: no turn.
    assert!(!log.is_due() && !log.turn_where_due());
    assert!(matches!(log.turn_now(), Err(NotAppended::NeedsTurn)));
    append(&mut log, 2).expect("the log goes on in the file it has");
    // An append fails: the file takes no group any more.
    vfs.add_rule(
        FaultRule::new(Fault::Enospc)
            .on(OpKind::Append)
            .times(1)
            .torn_append(false),
    );
    assert!(matches!(append(&mut log, 3), Err(NotAppended::Failed(_))));
    assert!(log.needs_turn());
    assert!(matches!(append(&mut log, 3), Err(NotAppended::NeedsTurn)));
    assert_eq!(log.last(), version(2));
    // A file is ready: the next append turns the log and is taken.
    make_ready(&vfs, &mut log);
    // Two calls of the file layer, both appends, and no sync.
    let before = vfs.stats();
    append(&mut log, 3).expect("an append behind a turn");
    let made = vfs.stats();
    assert_eq!((made.ops - before.ops, made.syncs - before.syncs), (2, 0));
    assert!(!log.needs_turn() && !log.has_ready());
    assert_eq!(log.turned_from(), 1);
    log.sync().expect("a sync");
    let files = log.live(None).expect("the files");
    assert_eq!(
        versions(&read(&vfs, &files, 0).expect("the log")),
        [1, 2, 3]
    );
}

/// A turn whose append fails leaves a file that is ready no more. The
/// log stays in the file it has; a manifest names the file that was
/// spoiled no more; and an open that still finds it named takes nothing
/// from it, whatever of the start record is there.
#[test]
fn a_turn_whose_append_fails_leaves_no_file_ready() {
    for torn in [false, true] {
        let vfs = sim(22);
        let mut log = log_after(&vfs, 0);
        append(&mut log, 1).expect("an append");
        make_ready(&vfs, &mut log);
        let named = log.live(None).expect("the files");
        assert_eq!(named.len(), 2);
        vfs.add_rule(
            FaultRule::new(Fault::Enospc)
                .on(OpKind::Append)
                .times(1)
                .torn_append(torn),
        );
        assert!(matches!(log.turn_now(), Err(NotAppended::NeedsTurn)));
        assert!(!log.has_ready() && log.turned_from() == 0);
        // The log goes on in its file.
        append(&mut log, 2).expect("an append");
        log.sync().expect("a sync");
        assert_eq!(log.live(None).expect("the files").len(), 1);
        // An open that finds the spoiled file named takes the groups of
        // the file before it, in every state a crash can leave.
        for after in crash_states(&vfs) {
            let read_back = read(&after, &named, 0).expect("the log");
            assert_eq!(versions(&read_back), [1, 2], "torn: {torn}");
        }
        // The next file is another, and the spoiled one is removed once
        // no manifest names it.
        turn(&vfs, &mut log);
        assert_eq!(log.last_id(), file_id(3));
        log.cleared();
        let spoiled = (dir().join(LOG_DIR)).join(numbered_name(file_id(2), "log"));
        assert!(vfs.open(&spoiled, OpenMode::Read).is_err());
        append(&mut log, 3).expect("an append");
        log.sync().expect("a sync");
        let files = log.live(None).expect("the files");
        assert_eq!(
            versions(&read(&vfs, &files, 0).expect("the log")),
            [1, 2, 3]
        );
    }
}

/// A turn that was given up can leave its whole start record in the
/// file: the append was answered as failed with every byte written. The
/// log went on in the file before. An open that finds both files named
/// reads the file before to its end and takes nothing of the other,
/// whose start record does not go on (L8): the log ends where it ends
/// with the file before named alone. A reader without the rule follows
/// that start record, and has the log end at another address.
#[test]
fn a_start_record_of_a_turn_that_was_given_up_ends_the_log_in_the_file_before() {
    let (mut whole, mut less) = (0, 0);
    for seed in 0..40 {
        let vfs = sim(300 + seed);
        let mut log = log_after(&vfs, 0);
        append(&mut log, 1).expect("an append");
        make_ready(&vfs, &mut log);
        let named = log.live(None).expect("the files");
        vfs.add_rule(
            FaultRule::new(Fault::Enospc)
                .on(OpKind::Append)
                .times(1)
                .torn_append(true),
        );
        assert!(matches!(log.turn_now(), Err(NotAppended::NeedsTurn)));
        // The log goes on in its file, and that is made durable.
        append(&mut log, 2).expect("an append");
        log.sync().expect("a sync");
        let path = (dir().join(LOG_DIR)).join(numbered_name(file_id(2), "log"));
        let left = (vfs.open(&path, OpenMode::Read))
            .and_then(|file| file.len())
            .expect("a length");
        for after in crash_states(&vfs) {
            let read_back = read(&after, &named, 0).expect("the log");
            assert_eq!(versions(&read_back), [1, 2], "{seed}: {left} bytes");
            let alone = read(&after, &named[..1], 0).expect("the log");
            assert_eq!(read_back.address, alone.address, "{seed}: {left} bytes");
        }
        if left != FIRST_ITEM_OFFSET {
            less += 1;
            continue;
        }
        whole += 1;
        // The start record is whole and says the end of the file before
        // as it was when the turn was tried. Followed, it puts the end of
        // the log behind itself.
        let alone = read(&vfs, &named[..1], 0).expect("the log");
        let followed = read_log(
            &vfs,
            &dir(),
            &named,
            start_of(FileId::MIN),
            version(0),
            Rules::ALL.without(Rule::StartGoesOn),
        )
        .expect("the log");
        assert_ne!(followed.address, alone.address, "{seed}");
    }
    eprintln!("a turn that was given up: the start record whole {whole} times, less {less}");
    assert!(whole > 0 && less > 0, "{whole} {less}");
}

/// A start record goes on where both the commit that it comes after and
/// the address that it begins at are those of the end of the file
/// before. One that differs in either alone is not followed behind a
/// file that is open, where the log ends as with the file before named
/// alone, and is damage behind a file that is closed (L8).
#[test]
fn a_start_record_that_differs_in_the_commit_or_in_the_address_alone_does_not_go_on() {
    use lignin_format::v2::file::FileKind;
    for (commit, address) in [(0, 0), (1, 0), (0, 1)] {
        let vfs = sim(13);
        let mut log = log_after(&vfs, 0);
        append(&mut log, 1).expect("an append");
        append(&mut log, 2).expect("an append");
        log.sync().expect("a sync");
        let first = log.live(None).expect("the files");
        let alone = read(&vfs, &first, 0).expect("the log");
        let after = version(2 + commit);
        let start = LogStart {
            base: alone.address + address,
            after,
        };
        let mut made = LogFile::create(&vfs, &dir(), file_id(2), start, &[], after)
            .expect("a file of the log");
        durable(&vfs, &mut made);
        drop(made);
        let named =
            |state, number, len| LiveFile::new(FileKind::Log, state, number, len).expect("a file");
        let second = named(FileState::Open, 2, FIRST_ITEM_OFFSET);
        let behind_open = read(&vfs, &[first[0], second], 0).expect("the log");
        let closed = named(FileState::Closed, 1, log.active_len());
        let behind_closed = read(&vfs, &[closed, second], 0);
        assert_eq!(versions(&behind_open), [1, 2], "{commit} {address}");
        if (commit, address) == (0, 0) {
            // The start record goes on: the log ends behind it.
            assert_eq!(behind_open.address, alone.address + FIRST_ITEM_OFFSET);
            assert_eq!(versions(&behind_closed.expect("the log")), [1, 2]);
            continue;
        }
        assert_eq!(behind_open.address, alone.address, "{commit} {address}");
        assert!(
            matches!(
                &behind_closed,
                Err(Error::Damaged { what })
                    if what.contains("does not go on where the file before it ends")
            ),
            "{commit} {address}: {behind_closed:?}"
        );
    }
}

#[test]
fn a_file_that_cannot_be_made_leaves_the_log_as_it_was_and_uses_up_no_id() {
    let vfs = sim(7);
    let mut log = log_after(&vfs, 0);
    append(&mut log, 1).expect("an append");
    // The creation is refused, again and again.
    for _ in 0..3 {
        vfs.add_rule(FaultRule::new(Fault::Enospc).on(OpKind::Open).times(1));
        assert!(matches!(log.next_file(), Err(Error::Io { .. })));
        assert_eq!(log.last_id(), FileId::MIN);
    }
    // The header of the file is refused: the file that was made is
    // removed.
    vfs.add_rule(
        FaultRule::new(Fault::Enospc)
            .on(OpKind::Append)
            .times(1)
            .torn_append(false),
    );
    assert!(matches!(log.next_file(), Err(Error::Io { .. })));
    let second = (dir().join(LOG_DIR)).join(numbered_name(file_id(2), "log"));
    assert!(vfs.open(&second, OpenMode::Read).is_err());
    assert_eq!(log.last_id(), FileId::MIN);
    // The log is as it was: it takes groups, and turns once a file can be
    // made.
    append(&mut log, 2).expect("an append");
    turn(&vfs, &mut log);
    assert_eq!(log.last_id(), file_id(2));
    append(&mut log, 3).expect("an append");
    log.sync().expect("a sync");
    let files = log.live(None).expect("the files");
    assert_eq!(
        versions(&read(&vfs, &files, 0).expect("the log")),
        [1, 2, 3]
    );
    // A file that a manifest did not come to name is removed, and its id
    // is not given again.
    let next = log.next_file().expect("a file of the log");
    assert_eq!(next.id(), file_id(3));
    log.unmade(next);
    let third = (dir().join(LOG_DIR)).join(numbered_name(file_id(3), "log"));
    assert!(vfs.open(&third, OpenMode::Read).is_err());
    assert_eq!(log.next_file().expect("a file of the log").id(), file_id(4));
}

#[test]
fn a_file_that_a_failed_creation_could_not_remove_uses_up_its_id() {
    let vfs = sim(8);
    let mut log = log_after(&vfs, 0);
    append(&mut log, 1).expect("an append");
    // The header of the file is refused, and so is the removal of the
    // file that was made for it.
    vfs.add_rule(
        FaultRule::new(Fault::Enospc)
            .on(OpKind::Append)
            .times(1)
            .torn_append(false),
    );
    vfs.add_rule(FaultRule::new(Fault::Eio).on(OpKind::RemoveFile).times(1));
    assert!(matches!(log.next_file(), Err(Error::Io { .. })));
    let second = (dir().join(LOG_DIR)).join(numbered_name(file_id(2), "log"));
    assert!(vfs.open(&second, OpenMode::Read).is_ok());
    // No file is made under that name again in this session: the log
    // turns to the file after it.
    assert_eq!(log.last_id(), file_id(2));
    turn(&vfs, &mut log);
    assert_eq!(log.last_id(), file_id(3));
    append(&mut log, 2).expect("an append");
    log.sync().expect("a sync");
    let files = log.live(None).expect("the files");
    assert_eq!(versions(&read(&vfs, &files, 0).expect("the log")), [1, 2]);
}

#[test]
fn the_log_is_read_from_the_position_of_its_base_and_from_no_other_place() {
    let vfs = sim(9);
    let mut log = log_after(&vfs, 0);
    let mut ends = vec![super::FIRST_ITEM_OFFSET];
    for raw in 1..=3 {
        append(&mut log, raw).expect("an append");
        ends.push(log.active_len());
    }
    turn(&vfs, &mut log);
    append(&mut log, 4).expect("an append");
    log.sync().expect("a sync");
    let files = log.live(None).expect("the files");
    let read_from = |file: u32, offset: u64, files: &[LiveFile]| {
        let from = Position {
            file: file_id(file),
            offset,
        };
        read_log(&vfs, &dir(), files, from, version(0), Rules::ALL)
    };
    let damaged = |read: Result<LogRead, Error>| match read {
        Err(Error::Damaged { what }) => what,
        other => panic!("{other:?}"),
    };
    // From the first group, from behind each group, and from the end of
    // the file: the groups before the position are not taken.
    for (taken, offset) in ends.iter().enumerate() {
        let read = read_from(1, *offset, &files).expect("the log");
        let want: Vec<u64> = (taken as u64 + 1..=4).collect();
        assert_eq!(versions(&read), want, "{taken}");
    }
    // No group begins inside a group or behind the end, and none before
    // the first: at nothing, in the header of the file, in its start.
    let header = lignin_format::v2::file::FileHeader::ENCODED_LEN as u64;
    for offset in [ends[1] + 1, ends[3] + 1, 0, header, ends[0] - 1] {
        let what = damaged(read_from(1, offset, &files));
        assert!(what.contains("no group begins there"), "{offset}: {what}");
    }
    // A file with no group ends at its first group's place, and is read
    // from there and from nowhere else.
    let empty = sim(10);
    let log = log_after(&empty, 0);
    let none = log.live(None).expect("the files");
    for (offset, reads) in [(ends[0], true), (header, false), (ends[0] + 1, false)] {
        let from = Position {
            file: file_id(1),
            offset,
        };
        let read = read_log(&empty, &dir(), &none, from, version(0), Rules::ALL);
        assert_eq!(read.is_ok(), reads, "{offset}");
    }
    // The file of the position is the first that is read: a manifest that
    // does not name it names no log.
    assert!(damaged(read_from(1, ends[0], &files[1..])).contains("names no file"));
    assert!(damaged(read_from(3, ends[0], &files)).contains("names no file"));
    // The file after it is read from its first group, for a store whose
    // pages cover the commits before it.
    let second = Position {
        file: file_id(2),
        offset: ends[0],
    };
    let read = read_log(&vfs, &dir(), &files[1..], second, version(3), Rules::ALL);
    assert_eq!(versions(&read.expect("the log")), [4]);
    assert!(damaged(read_from(2, ends[0], &files[1..])).contains("begins above"));
}

#[test]
fn a_log_whose_files_are_not_what_the_manifest_names_is_refused() {
    use lignin_format::v2::file::FileKind;
    let vfs = sim(11);
    let mut log = log_after(&vfs, 0);
    append(&mut log, 1).expect("an append");
    let first_end = log.active_len();
    append(&mut log, 2).expect("an append");
    turn(&vfs, &mut log);
    append(&mut log, 3).expect("an append");
    log.sync().expect("a sync");
    let files = log.live(None).expect("the files");
    assert_eq!(
        versions(&read(&vfs, &files, 0).expect("the log")),
        [1, 2, 3]
    );
    let damaged = |files: &[LiveFile]| match read(&vfs, files, 0) {
        Err(Error::Damaged { what }) => what,
        other => panic!("{other:?}"),
    };
    let closed =
        |len: u64| LiveFile::new(FileKind::Log, FileState::Closed, 1, len).expect("a file");
    // A file that the manifest closed at a length it does not have.
    let longer = [closed(files[0].valid_len() + 1), files[1]];
    assert!(damaged(&longer).contains("shorter than the manifest says"));
    // A file that the manifest closed before its last group: the file
    // behind it begins after a commit that the log has not reached.
    let shorter = [closed(first_end), files[1]];
    assert!(damaged(&shorter).contains("does not go on where the file before it ends"));
    // A file under the name of another: its header says which it is.
    let path = |number: u32| {
        dir()
            .join(LOG_DIR)
            .join(numbered_name(file_id(number), "log"))
    };
    let second = vfs.open(&path(2), OpenMode::Read).expect("the file");
    let mut bytes = vec![0; second.len().expect("a length") as usize];
    second.read_exact_at(&mut bytes, 0).expect("a read");
    let copy = (vfs.open(&path(3), OpenMode::Write(lignin_io::Create::New))).expect("a file");
    copy.write_at(&bytes, 0).expect("a write");
    let third =
        LiveFile::new(FileKind::Log, FileState::Open, 3, bytes.len() as u64).expect("a file");
    let renamed = [files[0], third];
    assert!(damaged(&renamed).contains("the header of another file"));
}

/// What an open takes of a file with no whole start record (L8), and how
/// many files a manifest may name open (L7). A file that the manifest
/// names with its header alone holds nothing, behind a file that is open
/// and behind one that is closed, whatever a crash left of the turn to
/// it. Where the manifest says that more of it is durable, a start
/// record that is not whole is refused.
#[test]
fn a_file_with_no_whole_start_record_holds_nothing_where_the_manifest_names_its_header_alone() {
    use lignin_format::v2::file::FileKind;
    let vfs = sim(24);
    let mut log = log_after(&vfs, 0);
    for raw in 1..=2 {
        append(&mut log, raw).expect("an append");
    }
    // The file to turn to is ready, and the first is durable to its end.
    make_ready(&vfs, &mut log);
    let file = |state: FileState, number: u32, len: u64| {
        LiveFile::new(FileKind::Log, state, number, len).expect("a file")
    };
    let said = |files: &[LiveFile]| -> Vec<_> {
        (files.iter())
            .map(|file| (file.number(), file.state(), file.valid_len()))
            .collect()
    };
    let header = 20;
    let ready = log.live(None).expect("the files");
    let first = ready[0].valid_len();
    // The two files as a manifest names them where the first is open,
    // and as one names them that is made behind a turn and before a sync
    // of the log, where the first is durable to its end and closed. The
    // second has its header alone in both.
    let named = [
        [
            file(FileState::Open, 1, first),
            file(FileState::Open, 2, header),
        ],
        [
            file(FileState::Closed, 1, first),
            file(FileState::Open, 2, header),
        ],
    ];
    assert_eq!(said(&ready), said(&named[0]));
    for files in &named {
        assert_eq!(versions(&read(&vfs, files, 0).expect("the log")), [1, 2]);
    }
    // The turn and a group behind it, with nothing of them durable: in
    // every state a crash leaves, the log reads up to the second group
    // or up to the third, by either manifest, and is never refused.
    log.turn_now().expect("a turn");
    append(&mut log, 3).expect("an append");
    let mut met = std::collections::BTreeSet::new();
    for after in crash_states(&vfs) {
        for files in &named {
            met.insert(versions(&read(&after, files, 0).expect("the log")));
        }
    }
    assert_eq!(
        met.into_iter().collect::<Vec<_>>(),
        [vec![1, 2], vec![1, 2, 3]]
    );
    // A manifest that says the start record of the second is durable:
    // one that is not whole is refused there, and is no end of the log.
    // By a manifest that names the header alone the file holds nothing.
    log.sync().expect("a sync");
    // The file layer gives a file one writer: the log lets go of its own.
    drop(log);
    let whole = [named[1][0], file(FileState::Open, 2, FIRST_ITEM_OFFSET)];
    assert_eq!(
        versions(&read(&vfs, &whole, 0).expect("the log")),
        [1, 2, 3]
    );
    let path = (dir().join(LOG_DIR)).join(numbered_name(file_id(2), "log"));
    let second = (vfs.open(&path, OpenMode::Write(lignin_io::Create::Never))).expect("the file");
    second.write_at(&[0xFF], header + 10).expect("a write");
    assert!(matches!(read(&vfs, &whole, 0), Err(Error::File(_))));
    assert_eq!(
        versions(&read(&vfs, &named[1], 0).expect("the log")),
        [1, 2]
    );
    // A first record that is whole, in a frame that holds its checksum,
    // and is longer than a start record: no crash leaves that of a turn.
    // It is refused, and is no end of the log (L6).
    let mut other = Vec::new();
    lignin_format::header::write_record(&[9; 18], &mut other).expect("a record");
    second.write_at(&other, header).expect("a write");
    assert!(matches!(read(&vfs, &named[1], 0), Err(Error::File(_))));
    // The same frame cut in the middle is what a crash leaves: nothing.
    second.set_len(header + 12).expect("a length");
    assert_eq!(
        versions(&read(&vfs, &named[1], 0).expect("the log")),
        [1, 2]
    );
    // A file that is named with its header alone is the last: one with a
    // file behind it is damage, whatever that file holds.
    let behind = [
        named[1][0],
        named[1][1],
        file(FileState::Open, 3, FIRST_ITEM_OFFSET),
    ];
    assert!(damaged(read(&vfs, &behind, 0)).contains("has a file behind it"));
    // More than the last two files open: no manifest of a store says so.
    let three = [
        file(FileState::Open, 1, first),
        file(FileState::Open, 2, header),
        file(FileState::Open, 3, header),
    ];
    assert!(damaged(read(&vfs, &three, 0)).contains("more than the last two"));
}
