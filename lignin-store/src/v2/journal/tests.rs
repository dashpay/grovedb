//! The journal of the store: records appended, made durable and read back
//! from a position, another file, and what a failed append, a failed sync,
//! a crash and a record of a later version leave.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use lignin_format::{
    header::write_record,
    v2::{
        file::FileHeader,
        journal::write_pin_released,
        manifest::{LiveFile, Position},
        Adopted, Counter, Epoch, Identity, Moved, NodePlace, PageNumber, PagePlace, Place, Slot,
    },
    CommitVersion, FileId,
};
use lignin_io::{
    sim::{CrashPoint, Fault, FaultRule, OpKind, SimConfig},
    Create, OpenMode, SimVfs, Vfs,
};

use super::{read_entries, read_journal, Entry, Journal, JournalFile, NotRecorded, Recorded};
use crate::v2::{
    error::Error,
    files::{numbered_name, JOURNAL_DIR},
    rules::{Rule, Rules},
};

fn sim(seed: u64) -> SimVfs {
    SimVfs::new(SimConfig::new(seed))
}

fn dir() -> PathBuf {
    PathBuf::from("/db")
}

fn page(number: u32) -> PageNumber {
    PageNumber::new(number).expect("a page number")
}

fn place(index: u32) -> Place {
    Place::new(1, index).expect("a place")
}

fn file_id(raw: u32) -> FileId {
    FileId::new(raw).expect("a file id")
}

/// The record of the write-back that makes the epoch `epoch`: `pages`
/// pages written at places from `at` on, and every list with something
/// in it.
fn record(epoch: u64, pages: u32, at: u32) -> Recorded {
    Recorded {
        epoch: Epoch::new(epoch),
        covers: CommitVersion::new(epoch * 10).expect("a version"),
        counter: Counter::at(Identity::new(epoch * 100).expect("an identity")),
        flat_root: Some(page(1)),
        pages: (1..=pages)
            .map(|number| PagePlace {
                page: page(number),
                place: (number != 2).then(|| place(at + number)),
            })
            .collect(),
        freed: vec![place(at), place(at + 500)],
        adopted: vec![Adopted {
            page: page(900),
            place: place(at + 900),
        }],
        moved: vec![Moved {
            identity: Identity::new(epoch).expect("an identity"),
            place: NodePlace::new(page(1), Slot::MIN),
        }],
    }
}

/// The directory of a store with its journal, which goes on in file 1.
/// The file and its name are durable.
fn journal(vfs: &SimVfs) -> Journal {
    vfs.create_dir(&dir()).expect("a directory");
    vfs.create_dir(&dir().join(JOURNAL_DIR))
        .expect("a directory");
    let file = JournalFile::create(vfs, &dir(), FileId::MIN, &[]).expect("a file of the journal");
    durable(vfs, &file);
    vfs.sync_dir(&dir()).expect("a sync");
    vfs.sync_dir(Path::new("/")).expect("a sync");
    Journal::new(Arc::new(vfs.clone()), &dir(), file)
}

/// Makes a file of the journal and its name durable, as the manifest's
/// replacement that names it does.
fn durable(vfs: &SimVfs, file: &JournalFile) {
    file.handle().sync_data().expect("a sync");
    vfs.sync_dir(&dir().join(JOURNAL_DIR)).expect("a sync");
}

fn start(file: u32) -> Position {
    Position {
        file: file_id(file),
        offset: FileHeader::ENCODED_LEN as u64,
    }
}

fn read(vfs: &SimVfs, files: &[LiveFile], from: Position) -> Result<Vec<Recorded>, Error> {
    read_journal(vfs, &dir(), files, from, Rules::ALL)
}

fn damaged(result: Result<Vec<Recorded>, Error>) -> &'static str {
    match result {
        Err(Error::Damaged { what }) => what,
        other => panic!("{other:?}"),
    }
}

fn path_of(file: u32) -> PathBuf {
    (dir().join(JOURNAL_DIR)).join(numbered_name(file_id(file), "jnl"))
}

#[test]
fn records_are_made_durable_one_by_one_and_read_back_from_a_position() {
    let vfs = sim(1);
    let mut journal = journal(&vfs);
    assert_eq!(journal.active().position(), start(1));
    let records = [record(1, 3, 10), record(2, 700, 2_000), record(3, 1, 9_000)];
    let mut positions = vec![start(1)];
    for record in &records {
        let syncs = vfs.stats().syncs;
        (journal.record(&record.encode().expect("a record"))).expect("a record in force");
        assert_eq!(vfs.stats().syncs, syncs + 1, "one sync a record");
        positions.push(journal.active().position());
    }
    let files = [journal.active().live().expect("the file")];
    assert_eq!(files[0].valid_len(), positions[3].offset);

    // From the start, and from behind each record.
    for (from, position) in positions.iter().enumerate() {
        assert_eq!(
            read(&vfs, &files, *position).expect("the journal"),
            records[from..],
            "{from}"
        );
    }
    // Without the rule the records before the position are read as well:
    // the planted defect. The store begins a file of the journal with
    // each base, so no store of the campaign has a record before its
    // position, and this is the test that finds it.
    let planted = Rules::ALL.without(Rule::FromPosition);
    assert_eq!(
        read_journal(&vfs, &dir(), &files, positions[2], planted).expect("the journal"),
        records
    );
    // No record begins inside a record, or behind the end.
    for offset in [positions[1].offset + 1, positions[3].offset + 1] {
        let inside = Position {
            file: file_id(1),
            offset,
        };
        assert!(damaged(read(&vfs, &files, inside)).contains("no record begins there"));
    }
    // The manifest names no file where the journal is to go on.
    assert!(damaged(read(&vfs, &files, start(2))).contains("names no file"));
    assert!(damaged(read(&vfs, &[], start(1))).contains("names no file"));
}

#[test]
fn a_base_begins_another_file_and_the_one_before_is_removed() {
    let vfs = sim(2);
    let mut journal = journal(&vfs);
    (journal.record(&record(1, 2, 10).encode().expect("a record"))).expect("a record in force");
    // A file that no manifest came to name is removed, and the journal is
    // where it was.
    let next = journal.next_file().expect("a file of the journal");
    assert_eq!((next.id(), journal.last_id()), (file_id(2), file_id(2)));
    journal.not_begun(next);
    assert!(vfs.open(&path_of(2), OpenMode::Read).is_err());
    assert_eq!(journal.active().id(), file_id(1));
    // The next one has another id, and once a manifest names it the file
    // before is removed.
    let next = journal.next_file().expect("a file of the journal");
    assert_eq!(next.id(), file_id(3));
    durable(&vfs, &next);
    journal.began(next);
    assert!(vfs.open(&path_of(1), OpenMode::Read).is_err());
    assert_eq!(journal.active().position(), start(3));
    (journal.record(&record(2, 2, 40).encode().expect("a record"))).expect("a record in force");
    let files = [journal.active().live().expect("the file")];
    assert_eq!(
        read(&vfs, &files, start(3)).expect("the journal"),
        [record(2, 2, 40)]
    );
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

#[test]
fn a_record_whose_append_failed_is_not_in_the_journal_and_never_will_be() {
    // What an append that fails leaves of its record: nothing; a part, or
    // bytes of its length that are not the record; or all of it.
    let (mut nothing, mut part, mut all) = (0, 0, 0);
    let first = record(1, 2, 10);
    let second = record(2, 300, 2_000);
    let bytes = second.encode().expect("a record");
    assert!(bytes.len() > 1_024);
    for seed in 0..64 {
        let fault = [Fault::Eio, Fault::Enospc][seed as usize % 2];
        let vfs = sim(seed);
        let mut journal = journal(&vfs);
        (journal.record(&first.encode().expect("a record"))).expect("a record in force");
        let before = journal.active().position();
        let syncs = vfs.stats().syncs;
        vfs.add_rule(FaultRule::new(fault).on(OpKind::Append).times(1));
        let files = [journal.active().live().expect("the file")];
        match journal.record(&bytes) {
            // The whole record is in the file as it was given, and was
            // made durable: the write-back is in force. The file takes no
            // record behind it: its handle may append no more.
            Ok(()) => {
                all += 1;
                assert!(journal.needs_file());
                for after in crash_states(&vfs) {
                    assert_eq!(
                        read(&after, &files, start(1)).expect("the journal"),
                        [first.clone(), second.clone()],
                        "{seed}"
                    );
                }
                continue;
            }
            Err(NotRecorded::Failed(_)) => {}
            Err(other) => panic!("{seed}: {other:?}"),
        }
        if vfs.stats().syncs > syncs {
            nothing += 1;
        } else {
            part += 1;
        }
        assert!(journal.needs_file());
        assert_eq!(journal.active().position(), before, "{seed}");
        // No record is taken until a base has begun another file.
        assert!(matches!(
            journal.record(&bytes),
            Err(NotRecorded::NeedsFile)
        ));
        // No crash brings the record back, whatever it keeps.
        for after in crash_states(&vfs) {
            assert_eq!(
                read(&after, &files, start(1)).expect("the journal"),
                std::slice::from_ref(&first),
                "{seed}"
            );
        }
        // In the file that the next base begins the record is taken.
        let next = journal.next_file().expect("a file of the journal");
        durable(&vfs, &next);
        journal.began(next);
        journal.record(&bytes).expect("a record in force");
        let files = [journal.active().live().expect("the file")];
        assert_eq!(
            read(&vfs, &files, start(2)).expect("the journal"),
            std::slice::from_ref(&second)
        );
    }
    eprintln!("an append that failed left nothing {nothing} times, a part {part}, all {all}");
    assert!(nothing > 0 && part > 0 && all > 0);
}

#[test]
fn a_sync_that_failed_leaves_the_record_unsettled_and_ends_the_journal() {
    let vfs = sim(3);
    let mut journal = journal(&vfs);
    let bytes = record(1, 2, 10).encode().expect("a record");
    vfs.add_rule(FaultRule::new(Fault::Eio).on(OpKind::SyncData).times(1));
    assert!(matches!(
        journal.record(&bytes),
        Err(NotRecorded::Unsettled(_))
    ));
    assert_eq!(journal.ended(), Some("a sync of the journal failed"));
    assert!(matches!(journal.record(&bytes), Err(NotRecorded::Ended(_))));
    // The record is in the file and was not made durable: an open after a
    // crash finds it, or does not.
    let files = [journal.active().live().expect("the file")];
    let counts: std::collections::BTreeSet<usize> = (crash_states(&vfs).iter())
        .map(|after| read(after, &files, start(1)).expect("the journal").len())
        .collect();
    assert_eq!(counts.into_iter().collect::<Vec<_>>(), [0, 1]);

    // An append that fails, and the sync that is to make the file durable
    // as it is fails as well.
    let mut met = 0;
    for seed in 0..24 {
        let vfs = sim(seed);
        let mut journal = self::journal(&vfs);
        vfs.add_rule(FaultRule::new(Fault::Eio).on(OpKind::Append).times(1));
        vfs.add_rule(FaultRule::new(Fault::Eio).on(OpKind::SyncData).times(1));
        match journal.record(&bytes) {
            Err(NotRecorded::Unsettled(_)) => {
                met += 1;
                assert!(journal.ended().is_some(), "{seed}");
            }
            // A part of the record stays: no sync was asked for.
            Err(NotRecorded::Failed(_)) => {}
            other => panic!("{seed}: {other:?}"),
        }
    }
    assert!(met > 0);
}

#[test]
fn a_crash_while_a_record_is_made_durable_leaves_it_whole_or_not_at_all() {
    let records = [record(1, 2, 10), record(2, 300, 2_000)];
    let mut lengths = std::collections::BTreeSet::new();
    for point in 1.. {
        let vfs = sim(4);
        let mut journal = journal(&vfs);
        (journal.record(&records[0].encode().expect("a record"))).expect("a record in force");
        let files = [journal.active().live().expect("the file")];
        vfs.crash_at(CrashPoint::AfterChange(vfs.stats().changes + point));
        let in_force = journal.record(&records[1].encode().expect("a record"));
        let ended = !vfs.is_powered_off();
        for after in crash_states(&vfs) {
            let read_back = read(&after, &files, start(1)).expect("the journal");
            assert_eq!(read_back, records[..read_back.len()], "{point}");
            assert!(!read_back.is_empty(), "{point}");
            // A record that was answered as in force is in every state.
            assert!(in_force.is_err() || read_back.len() == 2, "{point}");
            lengths.insert(read_back.len());
        }
        if ended {
            in_force.expect("a record in force");
            break;
        }
    }
    assert_eq!(lengths.into_iter().collect::<Vec<_>>(), [1, 2]);
}

/// Appends `bytes` to the journal file 1 by hand, as no session of the
/// store does.
fn tail(vfs: &SimVfs, bytes: &[u8]) {
    let file =
        (vfs.open(&path_of(1), OpenMode::Append(Create::Never))).expect("the file of the journal");
    file.append(bytes).expect("an append");
}

/// A journal of one record whose session has ended, and what a manifest
/// names of it.
fn one_record(vfs: &SimVfs) -> [LiveFile; 1] {
    let mut journal = journal(vfs);
    (journal.record(&record(1, 2, 10).encode().expect("a record"))).expect("a record in force");
    [journal.active().live().expect("the file")]
}

#[test]
fn a_cut_record_is_the_end_of_the_journal() {
    let bytes = record(2, 300, 2_000).encode().expect("a record");
    // A record of several parts, the last of them cut, and then cut
    // inside its first part.
    for keep in [bytes.len() - 3, 40] {
        let vfs = sim(5);
        let files = one_record(&vfs);
        tail(&vfs, &bytes[..keep]);
        assert_eq!(
            read(&vfs, &files, start(1)).expect("the journal"),
            [record(1, 2, 10)],
            "{keep}"
        );
    }
}

#[test]
fn a_record_of_a_kind_that_is_not_given_refuses_the_store_and_is_no_end() {
    let vfs = sim(6);
    let files = one_record(&vfs);
    // A record of the kind 9 in a frame whose checksum holds: its kind,
    // the flag of a last part, the number of the part, and a byte of a
    // body. A record that this version knows lies behind it.
    let mut later = Vec::new();
    write_record(&[9, 1, 0, 0, 0, 0, 0xAA], &mut later).expect("a frame");
    tail(&vfs, &later);
    tail(&vfs, &record(2, 2, 40).encode().expect("a record"));
    let before = vfs.fingerprint();
    match read(&vfs, &files, start(1)) {
        Err(Error::LaterVersion { what }) => assert_eq!(what, "a record of the journal"),
        other => panic!("{other:?}"),
    }
    assert_eq!(vfs.fingerprint(), before);
    // A reader without the rule takes it for the end, and what lies
    // behind it is lost.
    let without = Rules::ALL.without(Rule::KnownKinds);
    assert_eq!(
        read_journal(&vfs, &dir(), &files, start(1), without).expect("the journal"),
        [record(1, 2, 10)]
    );
}

#[test]
fn what_whole_frames_hold_and_is_no_record_refuses_the_store() {
    // A part with a flag that is not given.
    let vfs = sim(7);
    let files = one_record(&vfs);
    let mut bytes = Vec::new();
    write_record(&[1, 2, 0, 0, 0, 0, 0xAA], &mut bytes).expect("a frame");
    tail(&vfs, &bytes);
    assert!(matches!(read(&vfs, &files, start(1)), Err(Error::File(_))));
    // The record of a pin is a record like that of a write-back, and
    // is read behind it.
    let vfs = sim(7);
    let files = one_record(&vfs);
    let mut bytes = Vec::new();
    write_pin_released(4, &[place(7)], &mut bytes).expect("a record");
    tail(&vfs, &bytes);
    let entries = read_entries(&vfs, &dir(), &files, start(1), Rules::ALL).expect("the journal");
    assert_eq!(entries.len(), 2);
    assert_eq!(
        entries[1],
        Entry::PinReleased {
            id: 4,
            freed: vec![place(7)]
        }
    );
    // The file of another journal file's header.
    let vfs = sim(7);
    let files = one_record(&vfs);
    vfs.rename(&path_of(1), &path_of(2)).expect("a rename");
    let two = [
        LiveFile::new(files[0].kind(), files[0].state(), 2, files[0].valid_len()).expect("a file"),
    ];
    assert!(damaged(read(&vfs, &two, start(2))).contains("the header of another file"));
    // A file that is shorter than the manifest says.
    let vfs = sim(7);
    let files = one_record(&vfs);
    let longer = [LiveFile::new(
        files[0].kind(),
        files[0].state(),
        1,
        files[0].valid_len() + 1,
    )
    .expect("a file")];
    assert!(damaged(read(&vfs, &longer, start(1))).contains("shorter than the manifest says"));
}

#[test]
fn a_file_that_a_failed_creation_could_not_remove_uses_up_its_id() {
    let vfs = sim(9);
    let mut journal = journal(&vfs);
    // The start of the file is refused, and so is the removal of the file
    // that was made for it.
    vfs.add_rule(
        FaultRule::new(Fault::Enospc)
            .on(OpKind::Append)
            .times(1)
            .torn_append(false),
    );
    vfs.add_rule(FaultRule::new(Fault::Eio).on(OpKind::RemoveFile).times(1));
    assert!(matches!(journal.next_file(), Err(Error::Io { .. })));
    assert!(vfs.open(&path_of(2), OpenMode::Read).is_ok());
    // No file is made under that name again in this session: the next
    // base begins the file after it.
    assert_eq!(journal.last_id(), file_id(2));
    let next = journal.next_file().expect("a file of the journal");
    assert_eq!(next.id(), file_id(3));
}
