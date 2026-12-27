//! The golden files of the new store, in `fuzz/golden/v2/`.
//!
//! One page of each kind, a journal, a manifest and a log, written from
//! fixed contents with the crate's writers (`tests/v2_pages`). The test
//! holds each committed file to the bytes the writers still write and to
//! its contents when it is read, and every stored checksum to a CRC32C
//! computed bit by bit here: of a page over its place and the page, of a
//! file over its header and over each of its frames.
//!
//! The files are also the seeds of the fuzz targets (`fuzz/seed.sh`).
//!
//! Format version 2 is frozen (`docs/lignindb/v2-format.md`, section 7). A
//! file that is committed is never written again, and a change of a byte
//! that the writers write under a code of this version fails here.
//! `LIGNIN_WRITE_GOLDEN=1 cargo test -p lignin-format --test
//! v2_golden_files` writes a file of the fixtures that is not there, and
//! no other: with every file committed it writes nothing. It is how the
//! file of a kind comes to be that a later version adds to the fixtures.

mod v2_pages;

use std::{env, fs, path::PathBuf};

use lignin_format::v2::{
    check_row,
    journal::{self, Record},
    kind_at, log,
    log::{Entry, MerkEntry},
    long::LONG_ROOM,
    manifest::Manifest,
    Column, EntryValue, Epoch, Error, FileKind, FlatBranch, FlatLeaf, Found, FreeMapPage, Hosting,
    Image, LongIndexPage, LongPage, MerkLen, PageKind, PagePlace, Place, Row, SpinePage,
    TableDirectoryPage, TablePage, Value, ValueKind, ValuePage, PAGE_SIZE,
};
use v2_pages::*;

fn directory() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fuzz/golden/v2")
}

fn writing() -> bool {
    env::var_os("LIGNIN_WRITE_GOLDEN").is_some()
}

fn committed_file(name: &str) -> Vec<u8> {
    let path = directory().join(name);
    fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn committed(name: &str) -> Image {
    (committed_file(name).try_into()).expect("a golden file of a page is one page")
}

#[test]
fn the_writers_write_the_golden_files() {
    if writing() {
        fs::create_dir_all(directory()).expect("the golden directory");
    }
    let pages = (pages().into_iter()).map(|(name, _, image)| (name, image.to_vec()));
    let written: Vec<(&str, Vec<u8>)> = pages.chain(files()).collect();
    for (name, bytes) in &written {
        let path = directory().join(name);
        // A file that is there is never written again.
        if writing() && !path.exists() {
            fs::write(&path, bytes).expect("a golden file");
        }
        assert!(
            committed_file(name) == *bytes,
            "{name} is not what the writers write"
        );
    }
    let mut names: Vec<_> = fs::read_dir(directory())
        .expect("the golden directory")
        .map(|entry| {
            (entry.expect("an entry").file_name())
                .into_string()
                .expect("a name")
        })
        .collect();
    names.sort();
    let mut expected: Vec<_> = written.iter().map(|(name, _)| name.to_string()).collect();
    expected.sort();
    assert_eq!(names, expected, "a golden file without a writer here");
}

/// CRC32C, one bit at a time, and the mask of `format.md` C2: computed
/// here, not with the crate's own checksum.
fn reference_checksum(parts: &[&[u8]]) -> u32 {
    let mut crc = u32::MAX;
    for &byte in parts.iter().flat_map(|part| part.iter()) {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0x82F6_3B78 & 0u32.wrapping_sub(crc & 1));
        }
    }
    (!crc).rotate_right(15).wrapping_add(0xA282_EAD8)
}

#[test]
fn every_stored_checksum_is_the_reference_crc32c_of_the_place_and_the_page() {
    for (name, place, _) in pages() {
        let image = committed(name);
        let (body, stored) = image.split_at(PAGE_SIZE - 4);
        assert_eq!(
            u32::from_le_bytes(stored.try_into().expect("four bytes")),
            reference_checksum(&[&place.encode(), body]),
            "{name}"
        );
    }
}

#[test]
fn a_golden_page_is_of_its_kind_at_its_place_and_no_page_at_another() {
    let kinds = [
        PageKind::Spine,
        PageKind::ValueOwn,
        PageKind::ValueShared,
        PageKind::Long,
        PageKind::LongIndex,
        PageKind::Table,
        PageKind::TableDirectory,
        PageKind::FlatLeaf,
        PageKind::FlatLeaf,
        PageKind::FlatBranch,
        PageKind::FreeMap,
    ];
    let pages = pages();
    assert_eq!(pages.len(), kinds.len());
    for ((name, place, _), kind) in pages.into_iter().zip(kinds) {
        let image = committed(name);
        assert_eq!(kind_at(&image, place), Ok(kind), "{name}");
        let other = Place::new(place.file(), place.index() + 1).expect("a place");
        assert!(
            matches!(kind_at(&image, other), Err(Error::Checksum { .. })),
            "{name}"
        );
    }
}

#[test]
fn the_spine_page_reads_to_its_contents() {
    let image = committed("spine_page");
    let (page_number, place) = (number(SPINE), place_of(number(SPINE)));
    let page = SpinePage::open(&image, page_number, place).expect("the page opens");
    page.check().expect("in its one form");
    assert_eq!(page.slots(), 6);
    let merk = hosted_merk();
    let value = outside_value();
    let nodes = spine_nodes(&merk, [value[0], value[1]]);
    for (index, node) in &nodes {
        assert_eq!(page.node(slot(*index)), Ok(Some(*node)), "slot {index}");
    }
    assert_eq!(page.node(slot(2)), Ok(None));
    assert_eq!(page.nodes().count(), nodes.len());
    // The record in slot 1 leaves its value hash out; the one in slot 4
    // names the page its value lies in and hangs something under itself.
    let record = |index| page.record(slot(index)).expect("reads").expect("a record");
    assert_eq!(record(1).value_hash(), Ok(None));
    assert_eq!(record(4).hosting(), Ok(Hosting::Under));
    assert_eq!(
        record(4).value(),
        Ok(Value::Outside {
            page: number(VALUES_OWN),
            len: 300,
            kind: ValueKind([value[0], value[1]]),
        })
    );
    // Merk's record of the root: two links with keys of 1 and 4 bytes.
    assert_eq!(
        record(0).merk_record_len(),
        Ok(2 + (35 + 1 + 1) + (35 + 4 + 1) + 1 + 64 + 8)
    );
    assert_eq!(page.find(slot(0), b"f"), Ok(Found::Here(slot(1))));
    assert_eq!(page.find(slot(0), b"z"), Ok(Found::Elsewhere(at(9, 3))));
}

#[test]
fn the_value_pages_read_to_their_contents() {
    let image = committed("value_page_own");
    let page_number = number(VALUES_OWN);
    let page = ValuePage::open(&image, page_number, place_of(page_number)).expect("opens");
    page.check().expect("in its one form");
    assert!(page.is_own());
    assert_eq!(page.next(), Some(number(VALUES_OWN + 1)));
    assert_eq!(page.before(), Some(number(VALUES_OWN - 1)));
    assert_eq!(page.count(), 3);
    let (position, entry) = page.find(identity(4)).expect("reads").expect("found");
    assert_eq!((position, entry.key), (0, &b"r"[..]));
    assert_eq!(entry.value, EntryValue::Whole(&outside_value()));
    // The entry states the length that the spine page's record of the
    // node states, and each entry its own.
    let spine = committed("spine_page");
    let spine = SpinePage::open(&spine, number(SPINE), place_of(number(SPINE))).expect("opens");
    let record = spine.record(slot(4)).expect("reads").expect("a record");
    assert_eq!(record.identity(), Ok(identity(4)));
    assert_eq!(record.merk_record_len(), Ok(367));
    assert_eq!(entry.merk_len.get(), Some(367));
    let stated: Vec<_> = (page.entries())
        .map(|entry| entry.expect("an entry").merk_len.get())
        .collect();
    assert_eq!(stated, [Some(367), Some(9_104), None]);
    assert_eq!(own_merk_lens().map(MerkLen::get), stated[..]);
    let (position, entry) = page.find(identity(9)).expect("reads").expect("found");
    assert_eq!((position, entry.key), (1, &b"s"[..]));
    let long = long_value();
    let EntryValue::Long {
        len,
        level,
        list,
        tail,
    } = entry.value
    else {
        panic!("a long value");
    };
    assert_eq!((len as usize, level), (long.len(), 0));
    assert_eq!(tail, &long[2 * LONG_ROOM..]);
    let listed: Vec<_> = list.iter().map(|page| page.expect("a number")).collect();
    assert_eq!(listed, LONG.map(number));
    // The longer value: its record has more than 65,535 bytes, which the
    // entry says with `FF FF`.
    let (position, entry) = page.find(identity(10)).expect("reads").expect("found");
    assert_eq!((position, entry.key), (2, &b"t"[..]));
    assert_eq!(entry.merk_len, MerkLen::BY_ARITHMETIC);
    assert_eq!(entry.merk_len.encode(), [0xFF, 0xFF]);
    let longer = longer_value();
    let EntryValue::Long {
        len,
        level,
        list,
        tail,
    } = entry.value
    else {
        panic!("a long value");
    };
    assert_eq!((len, level), (70_000, 0));
    assert_eq!(tail, &longer[LONGER.len() * LONG_ROOM..]);
    let listed: Vec<_> = list.iter().map(|page| page.expect("a number")).collect();
    assert_eq!(listed, LONGER.map(number).collect::<Vec<_>>());
    assert_eq!(page.find(identity(5)), Ok(None));

    let image = committed("value_page_shared");
    let page_number = number(VALUES_SHARED);
    let page = ValuePage::open(&image, page_number, place_of(page_number)).expect("opens");
    page.check().expect("in its one form");
    assert!(!page.is_own());
    assert_eq!((page.next(), page.before()), (None, None));
    let keys: Vec<_> = (page.entries())
        .map(|entry| entry.expect("an entry").key)
        .collect();
    assert_eq!(keys, [&b"zeta"[..], b"alpha"]);
    let stated: Vec<_> = (page.entries())
        .map(|entry| entry.expect("an entry").merk_len.get())
        .collect();
    assert_eq!(stated, [Some(267), Some(277)]);
    assert_eq!(SHARED_MERK_LENS, [267, 277]);
    let (_, entry) = page.find(identity(5)).expect("reads").expect("found");
    assert_eq!(entry.value, EntryValue::Whole(&bytes(129, 6)));
}

#[test]
fn a_value_page_under_a_code_that_is_withdrawn_is_refused_by_name() {
    // The golden value pages with the codes that the value pages had
    // before their entries held the length of Merk's record, each sealed
    // again at its place: neither opens, as a value page or as any page.
    for (name, page_number, kind, code) in [
        ("value_page_own", VALUES_OWN, PageKind::ValueOwn, 17),
        (
            "value_page_shared",
            VALUES_SHARED,
            PageKind::ValueShared,
            18,
        ),
    ] {
        let place = place_of(number(page_number));
        let mut image = committed(name);
        assert_eq!(kind_at(&image, place), Ok(kind), "{name}");
        image[0] = code;
        let body = &image[..PAGE_SIZE - 4];
        let checksum = reference_checksum(&[&place.encode(), body]);
        image[PAGE_SIZE - 4..].copy_from_slice(&checksum.to_le_bytes());
        let refused = Error::WithdrawnPageKind { code };
        assert_eq!(kind_at(&image, place), Err(refused), "{name}");
        assert_eq!(
            ValuePage::open(&image, number(page_number), place).map(|_| ()),
            Err(refused),
            "{name}"
        );
        assert_eq!(
            SpinePage::open(&image, number(page_number), place).map(|_| ()),
            Err(refused),
            "{name}"
        );
    }
    assert_eq!(PageKind::WITHDRAWN, [17, 18]);
}

#[test]
fn the_pages_of_a_long_value_read_to_their_contents() {
    let image = committed("long_page");
    let page_number = number(LONG[0]);
    let page = LongPage::open(&image, page_number, place_of(page_number)).expect("opens");
    page.check().expect("in its one form");
    assert_eq!(page.bytes(), &long_value()[..LONG_ROOM]);

    let image = committed("long_index_page");
    let page_number = number(LONG_INDEX);
    let page = LongIndexPage::open(&image, page_number, place_of(page_number)).expect("opens");
    page.check().expect("in its one form");
    assert_eq!(page.level(), 1);
    let listed: Vec<_> = (page.pages().iter())
        .map(|page| page.expect("a number"))
        .collect();
    assert_eq!(listed, LONG.map(number));
}

#[test]
fn the_pages_of_the_table_read_to_their_contents() {
    let image = committed("table_page");
    let page = TablePage::open(&image, 0, table_place(0)).expect("opens");
    page.check().expect("in its one form");
    assert_eq!((page.index(), page.count()), (0, 7));
    for (position, place) in table_places().into_iter().enumerate() {
        assert_eq!(page.place(position), Ok(place), "position {position}");
    }
    assert_eq!(page.place(7), Ok(None));

    let image = committed("table_directory_page");
    let page = TableDirectoryPage::open(&image, 0, table_place(1)).expect("opens");
    page.check().expect("in its one form");
    assert_eq!((page.index(), page.count()), (0, 1));
    assert_eq!(page.place(0), Ok(Some(table_place(0))));
}

#[test]
fn the_checksums_of_a_file_are_the_reference_crc32c_of_its_header_and_its_frames() {
    for (name, _) in files() {
        let file = committed_file(name);
        let stored = |at: usize| u32::from_le_bytes(file[at..at + 4].try_into().expect("four"));
        assert_eq!(stored(16), reference_checksum(&[&file[..16]]), "{name}");
        // A frame: the payload's length, the checksum of the length and
        // the payload, the payload.
        let (mut at, mut frames) = (20, 0);
        while at < file.len() {
            let end = at + 8 + stored(at) as usize;
            let checksum = reference_checksum(&[&file[at..at + 4], &file[at + 8..end]]);
            assert_eq!(stored(at + 4), checksum, "{name} at {at}");
            (at, frames) = (end, frames + 1);
        }
        assert!(at == file.len() && frames >= 1, "{name}");
    }
}

#[test]
fn the_flat_pages_read_to_their_contents() {
    let image = committed("flat_leaf");
    let page_number = number(FLAT_LEAF);
    let leaf = FlatLeaf::open(&image, page_number, place_of(page_number)).expect("opens");
    leaf.check().expect("in its one form");
    assert_eq!((leaf.count(), leaf.prefix()), (2, &flat_prefix()[..]));
    let key = |own: &[u8]| [&flat_prefix()[..], own].concat();
    assert_eq!(
        leaf.get(&key(b"alice")),
        Ok(Some(EntryValue::Whole(b"a value")))
    );
    let Ok(Some(EntryValue::Long {
        len, level, tail, ..
    })) = leaf.get(&key(b"bob"))
    else {
        panic!("a long value");
    };
    assert_eq!(
        (len as usize, level, tail),
        (2 * LONG_ROOM + 5, 0, &b"tail!"[..])
    );
    assert_eq!(leaf.get(&key(b"carol")), Ok(None));
    assert!(matches!(
        Row::of(&key(b"alice")),
        Ok(Row::Record {
            column: Column::Aux,
            key: b"user/alice",
            ..
        })
    ));

    // One row of each kind, in the order of their keys.
    let image = committed("flat_rows");
    let page_number = number(FLAT_ROWS);
    let leaf = FlatLeaf::open(&image, page_number, place_of(page_number)).expect("opens");
    leaf.check().expect("in its one form");
    let rows = rows();
    assert_eq!(leaf.count(), rows.len());
    for ((key, value), entry) in rows.iter().zip(leaf.entries()) {
        let entry = entry.expect("an entry");
        assert_eq!(entry.suffix, &key[..]);
        assert_eq!(entry.value, EntryValue::Whole(value));
        check_row(key, value).expect("a row");
    }
    let columns: Vec<u8> = rows.iter().map(|(key, _)| key[0]).collect();
    assert_eq!(columns, [4, 16, 17, 18, 18, 19]);

    let image = committed("flat_branch");
    let page_number = number(FLAT_BRANCH);
    let branch = FlatBranch::open(&image, page_number, place_of(page_number)).expect("opens");
    branch.check().expect("in its one form");
    assert_eq!((branch.level(), branch.count()), (1, 1));
    assert_eq!(branch.child_for(&key(b"alice")), Ok(number(FLAT_LEAF)));
    for (key, _) in &rows {
        assert_eq!(branch.child_for(key), Ok(number(FLAT_ROWS)));
    }
}

#[test]
fn the_page_of_the_free_map_reads_to_its_contents() {
    let image = committed("free_map_page");
    let page = FreeMapPage::open(&image, 1, 1, table_place(2)).expect("opens");
    page.check().expect("in its one form");
    assert_eq!((page.file(), page.first(), page.free()), (1, 1, 3));
    let free: Vec<u32> = page.places().map(|place| place.index()).collect();
    assert_eq!(free, [2, 9, 4000]);
    assert_eq!(page.is_free(3), Some(false));
}

#[test]
fn the_files_read_to_their_contents() {
    let journal = committed_file("journal");
    let (header, scan) = journal::scan(&journal).expect("a journal");
    assert_eq!((header.kind(), header.sequence()), (FileKind::Journal, 4));
    let records: Vec<_> = scan.clone().map(|(_, framed)| framed).collect();
    let kinds: Vec<&str> = (records.iter())
        .map(|framed| match framed.record().expect("a record") {
            Record::WriteBack(_) => "write-back",
            Record::PinMade(_) => "pin made",
            Record::PinReleased(_) => "pin released",
        })
        .collect();
    assert_eq!(kinds, ["write-back", "pin made", "pin released"]);
    let Ok(Record::WriteBack(write_back)) = records[0].record() else {
        panic!("a write-back record");
    };
    assert_eq!(write_back.epoch, Epoch::new(31));
    // The number of the second page is given up.
    let given_up = PagePlace {
        page: number(VALUES_OWN),
        place: None,
    };
    assert_eq!(write_back.pages.get(1), Some(given_up));
    assert_eq!(
        write_back.moved.find(11).map(|moved| moved.place),
        Some(at(SPINE, 0))
    );

    let manifest = committed_file("manifest");
    let read = Manifest::decode(&manifest).expect("a manifest");
    assert_eq!((read.stands_on, read.files.len()), (Some(0x0A0B), 5));
    assert_eq!(read.base.covers, version(6200));
    assert_eq!(read.encode(), Ok(manifest));

    let log = committed_file("log");
    let (header, start, mut scan) = log::scan(&log).expect("a log");
    assert_eq!((header.kind(), header.sequence()), (FileKind::Log, 9));
    assert_eq!(start.after, version(6199));
    let (at, group) = scan.next().expect("a group");
    assert_eq!(at, log::FIRST_ITEM_OFFSET);
    assert_eq!(group.version(), version(6200));
    let entries: Vec<&str> = (group.entries())
        .map(|entry| match entry {
            Entry::Counter(_) => "counter",
            Entry::Merk(MerkEntry::Hosted(_)) => "hosted merk",
            Entry::Merk(MerkEntry::Base(_)) => "base merk",
            Entry::Merk(MerkEntry::Unhosted(..)) => "unhosted merk",
            Entry::Record(_) => "record",
            Entry::Change(_) => "change",
            Entry::Removed { .. } => "removed",
            Entry::ValueBytes(_) => "value bytes",
            Entry::FlatPut { .. } => "flat put",
            Entry::FlatRemove(_) => "flat remove",
            Entry::Adopted(_) => "adopted",
            Entry::Namespace(_) => "namespace",
            Entry::Dropped(_) => "drop record",
        })
        .collect();
    assert_eq!(
        entries,
        [
            "counter",
            "unhosted merk",
            "record",
            "record",
            "change",
            "removed",
            "hosted merk",
            "change",
            "base merk",
            "change",
            "flat put",
            "flat put",
            "flat put",
            "flat put",
            "flat remove",
            "namespace",
            "drop record",
            "adopted",
        ]
    );
    assert!(scan.next().is_none() && scan.failure().is_none());
    assert_eq!(scan.valid_len(), log.len() as u64);
}

/// An example of a document: the golden file it is, where the document
/// gives bytes of it and those bytes, and where it says the file is zeros.
struct Example {
    file: &'static str,
    pieces: &'static [(usize, &'static str)],
    zeros: std::ops::Range<usize>,
}

/// The examples of `docs/lignindb/v2-spine-page.md`, `v2-value-page.md` and
/// `v2-table-page.md`, section 3 of each, as the documents give them: taken
/// from their text, and not from the crate's writers. A byte is two hex
/// digits, and `xx*N` is the byte N times.
///
/// The spine page and the two pages of the table are given whole. Of the
/// shared value page the documents give the header, the directory, the
/// front of the first entry and the checksum, and of a Merk's own value
/// page the fronts of the entries of its two long values.
const EXAMPLES: &[Example] = &[
    Example {
        file: "spine_page",
        pieces: &[
            (0, "10 06 07 00 00 00 80 0f 6f 0f 00 00 07 0f d4 0e 5a 0e"),
            (
                3968,
                "09 01 01 00 00 00 00 98 00 6d 01 00 01 a1*32 09 00 00 00 03 09 04 \
                 b2*32 c3*32 00 05 76 61 6c 75 65 00",
            ),
            (3951, "20 01 02 00 00 00 00 4a 00 66 00 04 6c 65 61 66 00"),
            (
                3847,
                "c2 04 03 00 00 00 00 71 00 74 72 65 65 09 00 00 00 00 04 02 a1*32 \
                 02 01 2a 02 01 54 c3*32 49 01 06 00 00 00 00 04 04 01 01 72 54 00",
            ),
            (
                3796,
                "90 01 04 00 00 00 00 6f 01 72 c3*32 80 14 00 00 00 ac 02 04 0b",
            ),
            (
                3674,
                "03 04 05 00 00 00 00 8f 00 64 65 65 70 09 01 05 03 01 a1*32 09 00 \
                 00 00 04 00 00 03 b2*32 c3*32",
            ),
            (4092, "09 f6 7d 66"),
        ],
        zeros: 18..3674,
    },
    Example {
        file: "value_page_shared",
        pieces: &[
            (0, "1b 02 16 00 00 00 28 0f 9a 0e"),
            (3880, "06 00 00 00 00 0b 01 04 7a 65 74 61 05 0c 13"),
            (4092, "dc d2 48 b3"),
        ],
        zeros: 10..3738,
    },
    Example {
        file: "value_page_own",
        pieces: &[
            (
                2930,
                "09 00 00 00 00 90 23 01 73 28 23 00 00 02 00 1e 00 00 00 1f 00 00 00 de \
                 e5 ec",
            ),
            (
                2292,
                "0a 00 00 00 00 ff ff 01 74 70 11 01 00 11 00 32 00 00 00",
            ),
        ],
        zeros: 0..0,
    },
    Example {
        file: "table_page",
        pieces: &[
            (
                0,
                "17 00 07 00 00 00 00 00 01 00 00 04 00 00 00 00 03 00 00 04 00*12 \
                 07 00 00 04",
            ),
            (4092, "a1 46 2f d5"),
        ],
        zeros: 36..4092,
    },
    Example {
        file: "table_directory_page",
        pieces: &[
            (0, "18 00 01 00 00 00 00 00 01 00 00 08"),
            (4092, "88 74 81 6d"),
        ],
        zeros: 12..4092,
    },
];

/// The bytes that an example's text stands for.
fn example_bytes(text: &str) -> Vec<u8> {
    let mut bytes = Vec::new();
    for word in text.split_whitespace() {
        let (byte, times) = match word.split_once('*') {
            Some((byte, times)) => (byte, times.parse().expect("a count")),
            None => (word, 1),
        };
        let byte = u8::from_str_radix(byte, 16).expect("two hex digits");
        bytes.extend(std::iter::repeat_n(byte, times));
    }
    bytes
}

#[test]
fn the_examples_of_the_documents_are_the_golden_pages() {
    let mut whole = 0;
    for example in EXAMPLES {
        let image = committed(example.file);
        let mut given = example.zeros.len();
        assert!(
            image[example.zeros.clone()].iter().all(|byte| *byte == 0),
            "{}: zeros",
            example.file
        );
        for (at, text) in example.pieces {
            let bytes = example_bytes(text);
            assert_eq!(
                image[*at..*at + bytes.len()],
                bytes[..],
                "{} at {at}",
                example.file
            );
            given += bytes.len();
        }
        whole += usize::from(given == PAGE_SIZE);
    }
    // The spine page and the two pages of the table, byte for byte.
    assert_eq!((EXAMPLES.len(), whole), (5, 3));
}
