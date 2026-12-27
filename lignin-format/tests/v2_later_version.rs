//! The room a later version of the new store's formats has
//! (`docs/lignindb/v2-format.md`, section 7).
//!
//! Format version 2 is frozen. A later version adds kinds under codes that
//! this one does not give, or writes its files under another format
//! version. A build of this version refuses each such code by name where
//! it meets it: it does not skip what stands under the code, does not read
//! it as a kind it knows, and does not take it for the torn end of a file.
//!
//! One test for each place a code lies: the format version and the kind in
//! a file's header, the kind of a page, of a record of a log file, of an
//! entry of the log and of a record of the journal, and the column of a row
//! of the flat tree. And one for the manifest, which has no code of its own
//! and so changes only with the format version.

mod v2_pages;

use lignin_format::{
    header::{read_record, write_record, RecordHeader},
    v2::{
        check_row,
        file::OLD_FORMAT_VERSION,
        journal::{self, Record},
        kind_at,
        log::{self, GroupWriter, MerkEntry},
        manifest::Manifest,
        Counter, Error, Fault, FileHeader, FileKind, FlatBranch, FlatLeaf, FreeMapPage, Image,
        LongIndexPage, LongPage, PageKind, Place, Row, SpinePage, TableDirectoryPage, TablePage,
        ValuePage, FORMAT_VERSION, PAGE_SIZE,
    },
    Checksum, FormatError,
};
use v2_pages::*;

/// The file of the fixtures with this name.
fn file(name: &str) -> Vec<u8> {
    let found = files().into_iter().find(|(of, _)| *of == name);
    found.expect("a file of the fixtures").1
}

/// `bytes` with `kind` and `version` in the fields of its file header, and
/// the header's checksum made again: a header that is whole.
fn with_header(bytes: &[u8], kind: u16, version: u16) -> Vec<u8> {
    let mut bytes = bytes.to_vec();
    bytes[8..10].copy_from_slice(&kind.to_le_bytes());
    bytes[10..12].copy_from_slice(&version.to_le_bytes());
    let checksum = Checksum::of(&[&bytes[..16]]).encode();
    bytes[16..20].copy_from_slice(&checksum);
    bytes
}

/// `front` and behind it `payload` in a frame of its own, with the frame's
/// checksum: a record that is whole.
fn framed_behind(front: &[u8], payload: &[u8]) -> Vec<u8> {
    let mut out = front.to_vec();
    write_record(payload, &mut out).expect("a frame");
    out
}

/// The payload of the frame that begins at `at` in `bytes`, and where the
/// frame ends.
fn frame_at(bytes: &[u8], at: usize) -> (Vec<u8>, usize) {
    let (payload, rest) =
        read_record(&bytes[at..], RecordHeader::MAX_PAYLOAD_LEN).expect("a frame");
    (payload.to_vec(), bytes.len() - rest.len())
}

/// `bytes` with the byte `at` of the payload of the frame that begins at
/// `frame` set to `code`, and the frame's checksum made again.
fn with_code(bytes: &[u8], frame: usize, at: usize, code: u8) -> Vec<u8> {
    let (mut payload, end) = frame_at(bytes, frame);
    payload[at] = code;
    let mut out = framed_behind(&bytes[..frame], &payload);
    out.extend_from_slice(&bytes[end..]);
    out
}

#[test]
fn a_file_of_a_format_version_that_is_not_given_is_refused_by_name() {
    let (journal, manifest, log) = (file("journal"), file("manifest"), file("log"));
    let mut refused = 0;
    for version in 0..=u16::MAX {
        let expected = match version {
            FORMAT_VERSION => continue,
            OLD_FORMAT_VERSION => Error::OldStore,
            version => Error::UnknownVersion { version },
        };
        // The version is read before the kind: a later version may have
        // kinds of file that this one has not, and its file is refused as
        // a file of that version, not as one of no kind.
        for kind in [FileKind::Manifest.code(), 9, u16::MAX] {
            let header = with_header(&manifest[..FileHeader::ENCODED_LEN], kind, version);
            assert_eq!(FileHeader::decode(&header), Err(expected));
        }
        refused += 1;
    }
    assert_eq!(refused, usize::from(u16::MAX));

    // Every reader of a file refuses it by its header, before it reads a
    // record of it.
    for version in [0, 3, 4, 0x0200, u16::MAX] {
        let expected = Err(Error::UnknownVersion { version });
        let later = |bytes: &[u8], kind: FileKind| with_header(bytes, kind.code(), version);
        let scanned = journal::scan(&later(&journal, FileKind::Journal)).map(|_| ());
        assert_eq!(scanned, expected);
        let scanned = log::scan(&later(&log, FileKind::Log)).map(|_| ());
        assert_eq!(scanned, expected);
        let read = Manifest::decode(&later(&manifest, FileKind::Manifest)).map(|_| ());
        assert_eq!(read, expected);
    }
}

#[test]
fn a_file_of_a_kind_that_is_not_given_is_refused_by_name() {
    let (journal, manifest, log) = (file("journal"), file("manifest"), file("log"));
    let mut given = 0;
    for code in 0..=u16::MAX {
        if FileKind::ALL.iter().any(|kind| kind.code() == code) {
            given += 1;
            continue;
        }
        let expected = Error::UnknownFileKind { code };
        let header = with_header(&manifest[..FileHeader::ENCODED_LEN], code, FORMAT_VERSION);
        assert_eq!(FileHeader::decode(&header), Err(expected));
        // Asked for as a file of a kind, it is still named as what it is.
        for kind in FileKind::ALL {
            assert_eq!(FileHeader::decode_as(&header, kind), Err(expected));
        }
    }
    assert_eq!(given, FileKind::ALL.len());

    for code in [0, 3, 4, 5, 8, u16::MAX] {
        let expected = Err(Error::UnknownFileKind { code });
        let other = |bytes: &[u8]| with_header(bytes, code, FORMAT_VERSION);
        assert_eq!(journal::scan(&other(&journal)).map(|_| ()), expected);
        assert_eq!(log::scan(&other(&log)).map(|_| ()), expected);
        assert_eq!(Manifest::decode(&other(&manifest)).map(|_| ()), expected);
    }
}

/// `image` with `code` as its kind and the checksum of what it then holds
/// at `place`: a page that is whole.
fn with_kind(image: &Image, code: u8, place: Place) -> Image {
    let mut image = *image;
    image[0] = code;
    let checksum = Checksum::of(&[&place.encode(), &image[..PAGE_SIZE - 4]]).encode();
    image[PAGE_SIZE - 4..].copy_from_slice(&checksum);
    image
}

/// What the reader of the page with this name answers when it opens
/// `image`, read from `place`.
fn opened(name: &str, image: &Image, place: Place) -> Result<(), Error> {
    match name {
        "spine_page" => SpinePage::open(image, number(SPINE), place).map(|_| ()),
        "value_page_own" => ValuePage::open(image, number(VALUES_OWN), place).map(|_| ()),
        "value_page_shared" => ValuePage::open(image, number(VALUES_SHARED), place).map(|_| ()),
        "long_page" => LongPage::open(image, number(LONG[0]), place).map(|_| ()),
        "long_index_page" => LongIndexPage::open(image, number(LONG_INDEX), place).map(|_| ()),
        "table_page" => TablePage::open(image, 0, place).map(|_| ()),
        "table_directory_page" => TableDirectoryPage::open(image, 0, place).map(|_| ()),
        "flat_leaf" => FlatLeaf::open(image, number(FLAT_LEAF), place).map(|_| ()),
        "flat_rows" => FlatLeaf::open(image, number(FLAT_ROWS), place).map(|_| ()),
        "flat_branch" => FlatBranch::open(image, number(FLAT_BRANCH), place).map(|_| ()),
        "free_map_page" => FreeMapPage::open(image, 1, 1, place).map(|_| ()),
        other => panic!("no reader for {other}"),
    }
}

#[test]
fn a_page_of_a_kind_that_is_not_given_is_refused_by_name() {
    let pages = pages();
    assert_eq!(pages.len(), 11);
    for (name, place, image) in &pages {
        assert_eq!(opened(name, image, *place), Ok(()), "{name}");
        let mut given = 0;
        for code in 0..=u8::MAX {
            let other = with_kind(image, code, *place);
            if let Some(kind) = PageKind::ALL.into_iter().find(|kind| kind.code() == code) {
                // A code that is given names its kind, whatever lies behind it.
                assert_eq!(kind_at(&other, *place), Ok(kind));
                given += 1;
                continue;
            }
            // The kinds of the store before have a name of their own, and
            // so have the two codes that are withdrawn.
            let expected = match code {
                1..=3 => Error::OldPageKind { code },
                17 | 18 => Error::WithdrawnPageKind { code },
                code => Error::UnknownPageKind { code },
            };
            assert_eq!(kind_at(&other, *place), Err(expected), "{name}");
            assert_eq!(opened(name, &other, *place), Err(expected), "{name}");
        }
        assert_eq!(given, PageKind::ALL.len());
    }
}

/// The codes of the entries of the log that this version gives.
const ENTRIES: std::ops::RangeInclusive<u8> = 16..=28;
/// The fields of a part of a group before its entries: kind, flags, the
/// commit's version, the part's number, the length of the entries.
const PART_FIELDS: usize = 1 + 1 + 8 + 4 + 4;
/// The entry behind the counter, which is six bytes.
const SECOND_ENTRY: usize = PART_FIELDS + 6;

/// The groups a scan of `log` gives, where it stands at its end, and why it
/// ended.
fn scanned(log: &[u8]) -> (usize, u64, Option<Error>) {
    let (_, _, mut scan) = log::scan(log).expect("the start of a log");
    let groups = scan.by_ref().count();
    (groups, scan.valid_len(), scan.failure())
}

#[test]
fn an_entry_of_the_log_of_a_kind_that_is_not_given_is_refused_by_name() {
    let log = file("log");
    let first = log::FIRST_ITEM_OFFSET as usize;
    assert_eq!(scanned(&log), (1, log.len() as u64, None));
    let (payload, end) = frame_at(&log, first);
    assert_eq!(end, log.len());
    // The group's first entry is the counter, and the one behind it names
    // a Merk.
    assert_eq!((payload[PART_FIELDS], payload[SECOND_ENTRY]), (16, 28));

    let unknown = Some(Error::Body(Fault::RecordKind));
    let mut given = 0;
    for code in 0..=u8::MAX {
        if ENTRIES.contains(&code) {
            given += 1;
            continue;
        }
        // The group is not given, the scan stands where the group begins,
        // and it says why: the frame is whole, and an entry in it is of no
        // kind this version has.
        for at in [PART_FIELDS, SECOND_ENTRY] {
            let later = with_code(&log, first, at, code);
            assert_eq!(scanned(&later), (0, first as u64, unknown), "{code}");
        }
    }
    assert_eq!(given, 13);

    // Behind a group that is whole: the group is given, and the scan stops
    // at the one with the entry it does not know. It skips neither the
    // entry nor the group.
    let mut two = log.clone();
    let mut writer = GroupWriter::new(version(6201), Counter::at(identity(901)), &mut two);
    writer
        .merk(MerkEntry::Base(generation(1)))
        .expect("an entry");
    writer.removed(identity(2), None, b"k").expect("an entry");
    writer.finish().expect("a group");
    assert_eq!(scanned(&two), (2, two.len() as u64, None));
    for code in [0, 15, 29, 30, 64, 128, u8::MAX] {
        let later = with_code(&two, log.len(), SECOND_ENTRY, code);
        assert_eq!(scanned(&later), (1, log.len() as u64, unknown), "{code}");
    }

    // The end a crash leaves is another: a frame that is cut, or whose
    // checksum does not hold. A reader tells the two apart by the name.
    let torn = &two[..two.len() - 1];
    let (groups, at, failure) = scanned(torn);
    assert_eq!((groups, at), (1, log.len() as u64));
    assert!(matches!(
        failure,
        Some(Error::Frame(FormatError::Truncated { .. }))
    ));
    let mut damaged = two.clone();
    damaged[log.len() + RecordHeader::ENCODED_LEN + SECOND_ENTRY] = 29;
    let (groups, at, failure) = scanned(&damaged);
    assert_eq!((groups, at), (1, log.len() as u64));
    assert!(matches!(
        failure,
        Some(Error::Frame(FormatError::ChecksumMismatch { .. }))
    ));

    // The name speaks of the frame that holds the kind and of no frame
    // behind it. The first group again in two parts, the counter in the
    // first and the other entries in the second: the first part alone is a
    // torn end, and with a counter of a kind that is not given it is
    // refused by that kind, though its second part is missing too.
    let part = |number: u32, last: u8, entries: &[u8]| {
        let mut part = payload[..PART_FIELDS].to_vec();
        part[1] = last;
        part[10..14].copy_from_slice(&number.to_le_bytes());
        part[14..18].copy_from_slice(&(entries.len() as u32).to_le_bytes());
        part.extend_from_slice(entries);
        part
    };
    let front = framed_behind(
        &log[..first],
        &part(0, 0, &payload[PART_FIELDS..SECOND_ENTRY]),
    );
    let whole = framed_behind(&front, &part(1, 1, &payload[SECOND_ENTRY..]));
    assert_eq!(scanned(&whole), (1, whole.len() as u64, None));
    let (groups, at, failure) = scanned(&front);
    assert_eq!((groups, at), (0, first as u64));
    assert!(matches!(
        failure,
        Some(Error::Frame(FormatError::Truncated { .. }))
    ));
    let later = with_code(&front, first, PART_FIELDS, 29);
    assert_eq!(scanned(&later), (0, first as u64, unknown));
}

#[test]
fn a_record_of_a_log_file_of_a_kind_that_is_not_given_is_refused_by_name() {
    let log = file("log");
    let first = log::FIRST_ITEM_OFFSET as usize;
    let unknown = Error::Body(Fault::RecordKind);
    for code in 0..=u8::MAX {
        // The first record of the file is the start record, kind 1, in a
        // frame of its length.
        let later = with_code(&log, FileHeader::ENCODED_LEN, 0, code);
        match code {
            1 => assert!(log::scan(&later).is_ok()),
            _ => assert_eq!(log::scan(&later).map(|_| ()), Err(unknown), "{code}"),
        }
        // Every record behind it is a part of a group, kind 4.
        let later = with_code(&log, first, 0, code);
        match code {
            4 => assert_eq!(scanned(&later), (1, log.len() as u64, None)),
            _ => assert_eq!(scanned(&later), (0, first as u64, Some(unknown)), "{code}"),
        }
    }

    // The first record is read under the limit of a start record's length.
    // A longer frame in its place, as a part of a group is, is refused as
    // a frame before its first byte is read: the start record has no room
    // for another layout under this format version.
    let mut part_first = log[..FileHeader::ENCODED_LEN].to_vec();
    part_first.extend_from_slice(&log[first..]);
    assert!(matches!(
        log::scan(&part_first).map(|_| ()),
        Err(Error::Frame(FormatError::RecordTooLong { .. }))
    ));
}

/// The records a scan of `journal` gives, where it stands at its end, and
/// why it ended.
fn scanned_journal(journal: &[u8]) -> (usize, u64, Option<Error>) {
    let (_, mut scan) = journal::scan(journal).expect("the header of a journal");
    let records = scan.by_ref().count();
    (records, scan.valid_len(), scan.failure())
}

#[test]
fn a_record_of_the_journal_of_a_kind_that_is_not_given_is_refused_by_name() {
    let journal = file("journal");
    let first = FileHeader::ENCODED_LEN;
    assert_eq!(scanned_journal(&journal), (3, journal.len() as u64, None));
    let (payload, second) = frame_at(&journal, first);
    // A write-back record, and a record of a pin behind it.
    assert_eq!(payload[0], 1);
    assert_eq!(frame_at(&journal, second).0[0], 2);

    let unknown = Error::Body(Fault::RecordKind);
    let mut given = 0;
    for code in 0..=u8::MAX {
        if (1..=3).contains(&code) {
            given += 1;
            continue;
        }
        // The body of a record under a code that is not given is not read
        // as a record of a kind this version has.
        let read = Record::decode(code, &payload[6..]).map(|_| ());
        assert_eq!(read, Err(unknown), "{code}");
        // The scan stands where the record begins and says why.
        let later = with_code(&journal, first, 0, code);
        let expected = (0, first as u64, Some(unknown));
        assert_eq!(scanned_journal(&later), expected, "{code}");
        // Behind a record that is whole, that record is given.
        let later = with_code(&journal, second, 0, code);
        let expected = (1, second as u64, Some(unknown));
        assert_eq!(scanned_journal(&later), expected, "{code}");
    }
    assert_eq!(given, 3);

    // The end a crash leaves has another name.
    let (records, at, failure) = scanned_journal(&journal[..journal.len() - 1]);
    assert_eq!(records, 2);
    assert!(at > second as u64);
    assert!(matches!(
        failure,
        Some(Error::Frame(FormatError::Truncated { .. }))
    ));
}

#[test]
fn the_manifest_changes_only_with_the_format_version() {
    let manifest = file("manifest");
    assert!(Manifest::decode(&manifest).is_ok());
    let first = FileHeader::ENCODED_LEN;
    let (body, end) = frame_at(&manifest, first);
    assert_eq!(end, manifest.len());

    // It has no kind and no version of its own: its layout is that of its
    // file's format version, and a later layout comes under a later one.
    let later = with_header(&manifest, FileKind::Manifest.code(), FORMAT_VERSION + 1);
    assert_eq!(
        Manifest::decode(&later).map(|_| ()),
        Err(Error::UnknownVersion {
            version: FORMAT_VERSION + 1
        })
    );

    // Under this version it has no room for a field more: a byte behind
    // its last list is refused, and so is a second record behind the one.
    let mut longer = body.clone();
    longer.push(0);
    let longer = framed_behind(&manifest[..first], &longer);
    assert_eq!(
        Manifest::decode(&longer).map(|_| ()),
        Err(Error::Body(Fault::Trailing))
    );
    let twice = framed_behind(&manifest, &body);
    assert_eq!(
        Manifest::decode(&twice).map(|_| ()),
        Err(Error::Body(Fault::Trailing))
    );

    // The files are its last list, sixteen bytes each: the kind's code in
    // two bytes, then the state. A file of a kind or in a state that this
    // version does not give is refused.
    let last = body.len() - 16;
    let kind = u16::from_le_bytes([body[last], body[last + 1]]);
    assert!(FileKind::from_code(kind).is_ok());
    for code in [0u16, 3, 8, u16::MAX] {
        let mut other = body.clone();
        other[last..last + 2].copy_from_slice(&code.to_le_bytes());
        let other = framed_behind(&manifest[..first], &other);
        assert_eq!(
            Manifest::decode(&other).map(|_| ()),
            Err(Error::Body(Fault::File)),
            "{code}"
        );
    }
    for state in [0u8, 4, u8::MAX] {
        let other = with_code(&manifest, first, last + 2, state);
        assert_eq!(
            Manifest::decode(&other).map(|_| ()),
            Err(Error::Body(Fault::File)),
            "{state}"
        );
    }
}

#[test]
fn a_row_of_a_column_that_is_not_given_is_refused_by_name() {
    // A key as a record of a column has it: the column, the prefix, the
    // generation with its highest byte first, and the record's own key.
    let mut key = vec![0];
    key.extend_from_slice(&PREFIX);
    key.extend_from_slice(&[0, 0, 0, 0, 7]);
    key.extend_from_slice(b"key");

    let mut given = 0;
    for code in 0..=u8::MAX {
        key[0] = code;
        if matches!(code, 1..=4 | 16..=19) {
            // A column of records takes the key as a record's.
            assert_eq!(Row::of(&key).is_ok(), code <= 4, "{code}");
            given += 1;
            continue;
        }
        // Whatever stands behind the first byte, and however long it is.
        for len in [1, 2, 3, 34, 35, 38, key.len()] {
            assert_eq!(Row::of(&key[..len]).err(), Some(Fault::Column), "{code}");
        }
        assert_eq!(check_row(&key, b"value").err(), Some(Fault::Column));
        // The log does not carry such a row either: the group is refused.
        let mut out = Vec::new();
        let mut writer = GroupWriter::new(version(1), Counter::NONE, &mut out);
        let refused = Err(Error::Body(Fault::Column));
        assert_eq!(writer.flat_put(&key, b"value"), refused);
        assert_eq!(writer.flat_remove(&key), refused);
        assert_eq!(writer.finish().map(|_| ()), refused);
        assert!(out.is_empty());
    }
    assert_eq!(given, 8);
}
