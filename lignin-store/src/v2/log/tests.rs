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

/// Turns `log` to another file, as a manifest's replacement does.
fn turn(vfs: &SimVfs, log: &mut Log) {
    let mut next = log.next_file().expect("a file of the log");
    durable(vfs, &mut next);
    log.turned(next);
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
fn the_log_turns_to_another_file_and_drops_what_is_covered() {
    let vfs = sim(2);
    let mut log = log_after(&vfs, 0);
    for raw in 1..=3 {
        append(&mut log, raw).expect("an append");
    }
    log.sync().expect("a sync");
    let mut next = log.next_file().expect("a file of the log");
    assert_eq!((next.id(), log.last_id()), (file_id(2), file_id(2)));
    // The manifest of the turn names the file before closed, at its whole
    // length, and the next one open.
    let files = log.live(Some(&next)).expect("the files");
    let states: Vec<_> = files
        .iter()
        .map(|file| (file.number(), file.state()))
        .collect();
    assert_eq!(states, [(1, FileState::Closed), (2, FileState::Open)]);
    durable(&vfs, &mut next);
    log.turned(next);
    assert_eq!(log.first(), (FileId::MIN, version(0)));
    for raw in 4..=6 {
        append(&mut log, raw).expect("an append");
    }
    log.sync().expect("a sync");
    let files = log.live(None).expect("the files");
    assert_eq!(
        versions(&read(&vfs, &files, 2).expect("the log")),
        [3, 4, 5, 6]
    );

    // A closed file all of whose groups are covered is dropped.
    assert_eq!(
        (
            log.covered(version(2), false),
            log.covered(version(3), false)
        ),
        (0, 1)
    );
    // A turn closes the file that takes groups: it is covered with the
    // others once a record covers its last commit.
    let last = log.last();
    assert_eq!(log.covered(last, false), 1);
    assert_eq!(log.covered(last, true), 2);
    assert_eq!(log.covered(version(3), true), 1);
    log.dropped(1);
    assert_eq!(log.first(), (file_id(2), version(3)));
    let first = (dir().join(LOG_DIR)).join(numbered_name(FileId::MIN, "log"));
    assert!(vfs.open(&first, OpenMode::Read).is_err());
    let files = log.live(None).expect("the files");
    assert_eq!(files.len(), 1);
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

#[test]
fn every_state_a_crash_can_leave_of_long_sessions() {
    // Sessions of sixty steps, drawn: appends, syncs, turns to another
    // file, and the dropping of files that are covered.
    let mut counts = [0usize; 4];
    for seed in 0..24u64 {
        let vfs = sim(100 + seed);
        let mut log = log_after(&vfs, 0);
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut draw = |bound: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % bound
        };
        let (mut last, mut first) = (0, FileId::MIN);
        for _ in 0..60 {
            match draw(10) {
                0..=5 => {
                    last += 1;
                    append(&mut log, last).expect("an append");
                    counts[0] += 1;
                }
                6 | 7 => {
                    assert_eq!(log.sync().expect("a sync"), version(last));
                    counts[1] += 1;
                }
                8 => {
                    turn(&vfs, &mut log);
                    counts[2] += 1;
                }
                _ => {
                    // What a record covers is named no more, and removed.
                    let covered = log.covered(version(last / 2), false);
                    log.dropped(covered);
                    first = log.first().0;
                    counts[3] += covered;
                }
            }
            // In every state a crash can leave now, the log reads as the
            // groups up to one that is durable or later, in their order.
            let durable = log.durable().get();
            let files = log.live(None).expect("the files");
            let from = log.first().1.get();
            for after in crash_states(&vfs) {
                let read_back = read_log(
                    &after,
                    &dir(),
                    &files,
                    start_of(first),
                    version(from),
                    Rules::ALL,
                )
                .expect("the log");
                let read_versions = versions(&read_back);
                let reached = read_versions.last().copied().unwrap_or(from);
                assert!(reached >= durable && reached <= last, "{seed}: {reached}");
                assert_eq!(
                    read_versions,
                    (from + 1..=reached).collect::<Vec<_>>(),
                    "{seed}"
                );
            }
        }
    }
    eprintln!(
        "long sessions: {} appends, {} syncs, {} turns, {} files dropped",
        counts[0], counts[1], counts[2], counts[3]
    );
    assert!(counts.iter().all(|count| *count >= 20), "{counts:?}");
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
    // The start of the file is refused: the file that was made is removed.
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
    // The start of the file is refused, and so is the removal of the file
    // that was made for it.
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
