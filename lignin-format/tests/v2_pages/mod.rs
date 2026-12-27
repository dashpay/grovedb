//! The pages and the files of the new store that the tests of the crate
//! share: one of each kind, written from fixed contents with the crate's
//! own writers.

#![allow(dead_code)]

use lignin_format::{
    v2::{
        flat::name_head,
        journal::{self, PinMadeParts, PinParts, WriteBackParts},
        log::{
            self, Change, GroupWriter, LogHosting, LogLink, LogMerk, LogMerks, LogNamespace,
            LogRecord, LogStart, LogUnhosted, LogValue, MerkEntry,
        },
        long::LONG_ROOM,
        long_index_page, long_page,
        manifest::{Base, FileState, LiveFile, Manifest, ManifestPin, Position},
        table_directory_page, table_page, Adopted, Column, Columns, Counter, Dropped, End,
        EntryValue, Epoch, FileHeader, FileKind, FlatBranchBuilder, FlatLeafBuilder,
        FreeMapBuilder, Generation, Generations, Heights, HostedMerk, HostedMerks, Hosting,
        Identity, Image, Link, MerkLen, Moved, NamespaceEntry, Node, NodePlace, PageList,
        PageNumber, PagePlace, Place, Row, Slot, SpineBuilder, Unhosted, Value, ValueBuilder,
        ValueEntry, ValueKind,
    },
    CommitVersion, FileId,
};

pub fn number(raw: u32) -> PageNumber {
    PageNumber::new(raw).expect("a page number")
}

pub fn slot(index: usize) -> Slot {
    Slot::new(index).expect("a slot")
}

pub fn identity(raw: u64) -> Identity {
    Identity::new(raw).expect("an identity")
}

pub fn at(page: u32, index: usize) -> NodePlace {
    NodePlace::new(number(page), slot(index))
}

/// Every page lies in file 1 at the index of its number, but the pages of
/// the table, which have no number: they lie in file 2.
pub fn place_of(page: PageNumber) -> Place {
    Place::new(1, page.get()).expect("a place")
}

pub fn table_place(index: u32) -> Place {
    Place::new(2, index + 1).expect("a place")
}

/// The number of the spine page.
pub const SPINE: u32 = 7;
/// The number of the value page of a Merk's own.
pub const VALUES_OWN: u32 = 20;
/// The number of the shared value page.
pub const VALUES_SHARED: u32 = 22;
/// The numbers of the two long pages of the long value.
pub const LONG: [u32; 2] = [30, 31];
/// The numbers of the 17 long pages of the longer value, of which there is
/// no golden file.
pub const LONGER: std::ops::Range<u32> = 50..67;
/// The number of the index page that names them.
pub const LONG_INDEX: u32 = 40;

pub const HASH_A: [u8; 32] = [0xA1; 32];
pub const HASH_B: [u8; 32] = [0xB2; 32];
pub const HASH_C: [u8; 32] = [0xC3; 32];

/// `len` bytes that are no run of one byte.
pub fn bytes(len: usize, seed: u32) -> Vec<u8> {
    (0..len as u32)
        .map(|i| (i.wrapping_mul(7).wrapping_add(seed) % 251) as u8)
        .collect()
}

/// The value of 300 bytes of the node in slot 4, which lies in the value
/// page of its Merk.
pub fn outside_value() -> Vec<u8> {
    bytes(300, 4)
}

/// The long value of the value page: two full long pages and a tail.
pub fn long_value() -> Vec<u8> {
    bytes(2 * LONG_ROOM + 830, 9)
}

/// The longer value of the value page, 70,000 bytes: 17 full long pages
/// and a tail. Merk's record of its node has more than 65,535 bytes.
pub fn longer_value() -> Vec<u8> {
    bytes(LONGER.len() * LONG_ROOM + 555, 11)
}

/// The lengths of Merk's records that the entries of the value page of a
/// Merk's own state, in the order of the entries.
///
/// The first is that of the node in slot 4 of the spine page, as its
/// record there has it: 367 bytes. The second is of a node that links one
/// child with a key of one byte, 9,104 bytes. The third is of a record of
/// 70,067 bytes, which two bytes do not hold.
pub fn own_merk_lens() -> [MerkLen; 3] {
    let merk = hosted_merk();
    let (_, node) = (spine_nodes(&merk, [0; 2]).into_iter())
        .find(|(index, _)| *index == 4)
        .expect("the node in slot 4");
    [
        MerkLen::of(node.lengths().merk_record_len()),
        MerkLen::of(2 + (35 + 1 + 1) + 1 + 64 + long_value().len() as u64),
        MerkLen::of(2 + 1 + 64 + longer_value().len() as u64),
    ]
}

/// The lengths of Merk's records that the entries of the shared value page
/// state: of a node that links no child, 267 bytes, and of one that links
/// two children with keys of four and five bytes, 277 bytes.
pub const SHARED_MERK_LENS: [u64; 2] = [
    2 + 1 + 64 + 200,
    2 + (35 + 4 + 1) + (35 + 5 + 1) + 1 + 64 + 129,
];

/// The bytes of a tree element as a hosting record keeps them: they are
/// only a value here.
pub const TREE_VALUE: &[u8] = &[4, 1, 1, b'r', 0x54, 0];

/// The spine page: a root with a child in the page and one in another, an
/// item without its value hash, a free slot, a host with its feature and an
/// aggregate written out and the root of its Merk in the page, a node with
/// its value outside under which something hangs, and a record whose
/// heights are written out.
pub fn spine_nodes<'a>(merk: &'a [HostedMerk], kind: [u8; 2]) -> Vec<(usize, Node<'a>)> {
    let plain = &[0u8][..];
    let link = |child, left, right, key_len, hash, aggregate| Link {
        child,
        heights: Heights { left, right },
        key_len,
        hash,
        aggregate,
    };
    let leaf = |raw, key, value| Node {
        identity: identity(raw),
        key,
        left: None,
        right: None,
        feature: plain,
        value_hash: Some(&HASH_C),
        hosting: Hosting::Nothing,
        value,
    };
    vec![
        (
            0,
            Node {
                left: Some(link(at(SPINE, 1), 0, 0, 1, &HASH_A, plain)),
                right: Some(link(at(9, 3), 2, 1, 4, &HASH_B, plain)),
                ..leaf(1, b"m", Value::Inline(b"\x00\x05value\x00"))
            },
        ),
        (
            1,
            Node {
                value_hash: None,
                ..leaf(2, b"f", Value::Inline(b"\x00\x04leaf\x00"))
            },
        ),
        (
            3,
            Node {
                left: Some(link(at(9, 0), 1, 1, 2, &HASH_A, &[1, 0x2A])),
                feature: &[1, 0x54],
                hosting: Hosting::Merks(HostedMerks::new(merk).expect("one Merk")),
                ..leaf(3, b"tree", Value::Inline(TREE_VALUE))
            },
        ),
        (
            4,
            Node {
                hosting: Hosting::Under,
                ..leaf(
                    4,
                    b"r",
                    Value::Outside {
                        page: number(VALUES_OWN),
                        len: 300,
                        kind: ValueKind(kind),
                    },
                )
            },
        ),
        (
            5,
            Node {
                left: Some(link(at(SPINE, 1), 5, 3, 1, &HASH_A, plain)),
                right: Some(link(at(9, 4), 0, 0, 3, &HASH_B, plain)),
                ..leaf(5, b"deep", Value::Inline(b""))
            },
        ),
    ]
}

/// The Merk that the node in slot 3 hosts: its root is the node in slot 4.
pub fn hosted_merk() -> [HostedMerk; 1] {
    [HostedMerk {
        tree_type: 1,
        generation: Generation::new(6).expect("a generation"),
        root: Some(at(SPINE, 4)),
        unlinked: false,
        own_value_pages: true,
    }]
}

pub fn spine_page() -> Image {
    let merk = hosted_merk();
    let value = outside_value();
    let mut builder = SpineBuilder::new(number(SPINE));
    for (index, node) in spine_nodes(&merk, [value[0], value[1]]) {
        builder.push(slot(index), &node).expect("the records fit");
    }
    builder
        .finish(place_of(number(SPINE)))
        .expect("a spine page")
}

/// The value page of a Merk's own: the value of the node in slot 4 whole,
/// a long value with the numbers of its two pages and its tail, and a
/// longer one whose record's length two bytes do not hold. Each entry
/// states the length of Merk's record of its node.
pub fn value_page_own() -> Image {
    let (whole, long, longer) = (outside_value(), long_value(), longer_value());
    let list = PageList::encode(&LONG.map(number));
    let longer_list = PageList::encode(&LONGER.map(number).collect::<Vec<_>>());
    let [whole_len, long_len, longer_len] = own_merk_lens();
    let mut builder = ValueBuilder::own(
        number(VALUES_OWN),
        Some(number(VALUES_OWN + 1)),
        Some(number(VALUES_OWN - 1)),
    )
    .expect("a value page");
    for entry in [
        ValueEntry {
            identity: identity(4),
            merk_len: whole_len,
            key: b"r",
            value: EntryValue::Whole(&whole),
        },
        ValueEntry {
            identity: identity(9),
            merk_len: long_len,
            key: b"s",
            value: EntryValue::Long {
                len: long.len() as u32,
                level: 0,
                list: PageList::new(&list).expect("whole numbers"),
                tail: &long[2 * LONG_ROOM..],
            },
        },
        ValueEntry {
            identity: identity(10),
            merk_len: longer_len,
            key: b"t",
            value: EntryValue::Long {
                len: longer.len() as u32,
                level: 0,
                list: PageList::new(&longer_list).expect("whole numbers"),
                tail: &longer[LONGER.len() * LONG_ROOM..],
            },
        },
    ] {
        builder.push(&entry).expect("the entries fit");
    }
    (builder.finish(place_of(number(VALUES_OWN)))).expect("a value page")
}

/// The shared value page: two values of two Merks, in no order of keys,
/// each with the length of Merk's record of its node.
pub fn value_page_shared() -> Image {
    let (first, second) = (bytes(200, 5), bytes(129, 6));
    let mut builder = ValueBuilder::shared(number(VALUES_SHARED));
    let entries = [(6, &b"zeta"[..], &first), (5, &b"alpha"[..], &second)];
    for ((raw, key, value), merk_len) in entries.into_iter().zip(SHARED_MERK_LENS) {
        let entry = ValueEntry {
            identity: identity(raw),
            merk_len: MerkLen::of(merk_len),
            key,
            value: EntryValue::Whole(value),
        };
        builder.push(&entry).expect("the entries fit");
    }
    (builder.finish(place_of(number(VALUES_SHARED)))).expect("a value page")
}

/// The long page `index` of the long value: a full one.
pub fn long_page_of(index: usize) -> Image {
    let value = long_value();
    let page = number(LONG[index]);
    long_page(
        page,
        &value[index * LONG_ROOM..(index + 1) * LONG_ROOM],
        place_of(page),
    )
    .expect("a long page")
}

/// An index page of level 1 that names the two long pages.
pub fn long_index() -> Image {
    let page = number(LONG_INDEX);
    long_index_page(page, 1, &LONG.map(number), place_of(page)).expect("an index page")
}

/// The places of the table page 0: of the page numbers 1, 3 and 7.
pub fn table_places() -> Vec<Option<Place>> {
    let mut places = vec![None; 7];
    for page in [1, 3, 7] {
        places[page as usize - 1] = Some(place_of(number(page)));
    }
    places
}

pub fn table() -> Image {
    table_page(0, &table_places(), table_place(0)).expect("a table page")
}

/// The directory page 0: it names the table page 0.
pub fn table_directory() -> Image {
    table_directory_page(0, &[Some(table_place(0))], table_place(1)).expect("a directory page")
}

/// The number of the leaf of the flat tree that holds records.
pub const FLAT_LEAF: u32 = 50;
/// The number of the branch above the two leaves.
pub const FLAT_BRANCH: u32 = 51;
/// The number of the leaf that holds the rows of the store's own.
pub const FLAT_ROWS: u32 = 52;
/// The prefix of the namespace of every row.
pub const PREFIX: [u8; 32] = [8; 32];

pub fn generation(raw: u64) -> Generation {
    Generation::new(raw).expect("a generation")
}

pub fn version(raw: u64) -> CommitVersion {
    CommitVersion::new(raw).expect("a version")
}

/// What all keys of the leaf of records begin with: the aux column, the
/// namespace, its generation, and `user/`.
pub fn flat_prefix() -> Vec<u8> {
    let mut prefix = name_head(Column::Aux.code(), &PREFIX, generation(7)).to_vec();
    prefix.extend_from_slice(b"user/");
    prefix
}

/// A leaf of the flat tree: two aux records of one namespace, one whose
/// value lies whole in the leaf, and one whose value is two long pages
/// and a tail of five bytes.
pub fn flat_leaf() -> Image {
    let page = number(FLAT_LEAF);
    let mut builder = FlatLeafBuilder::new(page, &flat_prefix()).expect("a builder");
    builder
        .push_suffix(b"alice", &EntryValue::Whole(b"a value"))
        .expect("room");
    let list = LONG.map(|page| number(page).encode()).concat();
    let long = EntryValue::Long {
        len: (2 * LONG_ROOM + 5) as u32,
        level: 0,
        list: PageList::new(&list).expect("whole numbers"),
        tail: b"tail!",
    };
    builder.push_suffix(b"bob", &long).expect("room");
    builder.finish(place_of(page)).expect("a leaf")
}

/// One row of each kind with a value it may have, in the order of their
/// keys: a meta record, the entry of a namespace that no element hosts,
/// the mark of a flat drop, the bound and one prefix of the high end of
/// the aux line, and a drop record.
pub fn rows() -> Vec<(Vec<u8>, Vec<u8>)> {
    let prefix = &PREFIX;
    let current = generation(7);
    let key = |row: Row<'_>| row.key().expect("a key");
    let aux = Columns::NONE.with(Column::Aux).expect("a column");
    // The Merk holds a record that no node links, which is a record of the
    // data column.
    let both = aux.with(Column::Data).expect("a column");
    let mut entry = Vec::new();
    let unhosted = Unhosted {
        root: Some(at(SPINE, 0)),
        own_value_pages: true,
    };
    NamespaceEntry {
        tree_type: 1,
        columns: both,
        unlinked: true,
        unhosted: Some(unhosted),
    }
    .write(&mut entry)
    .expect("an entry");
    let mut dropped = Vec::new();
    Dropped {
        tree_type: 1,
        columns: Columns::NONE,
        unlinked: false,
        merk: Unhosted {
            root: Some(at(SPINE, 2)),
            own_value_pages: false,
        },
    }
    .write(&mut dropped)
    .expect("a drop record");
    let mut above = Vec::new();
    Generations::write(&[generation(3), generation(5)], &mut above);
    let (line, end) = (Column::Aux, End::High);
    let record = Row::Record {
        column: Column::Meta,
        prefix,
        generation: current,
        key: b"m",
    };
    let namespace = Row::Namespace {
        prefix,
        generation: current,
    };
    let drop_record = Row::Drop {
        prefix,
        generation: generation(6),
    };
    vec![
        (key(record), b"meta".to_vec()),
        (key(namespace), entry),
        (key(Row::Mark { line, prefix }), Vec::new()),
        (key(Row::Bound { line, end }), vec![3; 32]),
        (key(Row::Fringe { line, end, prefix }), above),
        (key(drop_record), dropped),
    ]
}

/// The leaf of the flat tree that holds [`rows`].
pub fn flat_rows() -> Image {
    let page = number(FLAT_ROWS);
    let mut builder = FlatLeafBuilder::new(page, &[]).expect("a builder");
    for (key, value) in rows() {
        builder
            .push(&key, &EntryValue::Whole(&value))
            .expect("room");
    }
    builder.finish(place_of(page)).expect("a leaf")
}

/// The branch above the two leaves: the leaf of records, and from the meta
/// column on the leaf of the store's own rows.
pub fn flat_branch() -> Image {
    let page = number(FLAT_BRANCH);
    let mut builder = FlatBranchBuilder::new(page, 1, &[], number(FLAT_LEAF)).expect("a builder");
    builder
        .push(&[Column::Meta.code()], number(FLAT_ROWS))
        .expect("room");
    builder.finish(place_of(page)).expect("a branch")
}

/// The first page of the free map of file 1: the places 2, 9 and 4,000 are
/// free.
pub fn free_map() -> Image {
    let mut builder = FreeMapBuilder::new(1, 0).expect("a builder");
    for index in [2, 9, 4000] {
        builder
            .free(Place::new(1, index).expect("a place"))
            .expect("a place of the page");
    }
    builder.finish(table_place(2))
}

/// A journal file: a write-back, a pin that was made, and its release.
pub fn journal_file() -> Vec<u8> {
    let header = FileHeader::new(FileKind::Journal, 4).expect("a header");
    let mut out = Vec::new();
    journal::write_file_start(&header, &mut out).expect("a journal");
    let place = |index: u32| Place::new(1, index).expect("a place");
    let write_back = WriteBackParts {
        epoch: Epoch::new(31),
        covers: version(6200),
        counter: Counter::at(identity(900)),
        flat_root: Some(number(FLAT_BRANCH)),
        // The spine page has a new place, and the number of the value page
        // is given up.
        pages: &[
            PagePlace {
                page: number(SPINE),
                place: Some(place(70)),
            },
            PagePlace {
                page: number(VALUES_OWN),
                place: None,
            },
        ],
        freed: &[place(7), place(20)],
        adopted: &[Adopted {
            page: number(60),
            place: place(60),
        }],
        moved: &[Moved {
            identity: identity(11),
            place: at(SPINE, 0),
        }],
    };
    write_back.write(&mut out).expect("a record");
    let made = PinMadeParts {
        pin: PinParts {
            id: 6,
            epoch: Epoch::new(31),
            directory: &[table_place(1)],
        },
        taken_back: &[place(7)],
    };
    made.write(&mut out).expect("a record");
    journal::write_pin_released(6, &[place(7), table_place(1)], &mut out).expect("a record");
    out
}

/// A manifest: a base, a pin of the base, the pin the store stands on, and
/// five files.
pub fn manifest_file() -> Vec<u8> {
    let file_id = |raw: u32| FileId::new(raw).expect("a file id");
    let file = |kind, state, number, valid_len| {
        LiveFile::new(kind, state, number, valid_len).expect("a file")
    };
    let manifest = Manifest {
        last_log: Some(file_id(9)),
        last_journal: Some(file_id(4)),
        base: Base {
            epoch: Epoch::new(31),
            covers: version(6200),
            counter: Counter::at(identity(900)),
            flat_root: Some(number(FLAT_BRANCH)),
            pages: Some(number(2000)),
            log: Position {
                file: file_id(9),
                offset: 4_000,
            },
            journal: Position {
                file: file_id(4),
                offset: 20,
            },
            directory: vec![table_place(1)],
            free_map: vec![table_place(2), Place::new(1, 78).expect("a place")],
            moved: vec![Moved {
                identity: identity(11),
                place: at(SPINE, 0),
            }],
        },
        stands_on: Some(0x0A0B),
        pins: vec![ManifestPin {
            id: 6,
            epoch: Epoch::new(30),
            directory: vec![table_place(8)],
        }],
        files: vec![
            file(FileKind::Log, FileState::Closed, 8, 1 << 20),
            file(FileKind::Log, FileState::Open, 9, 45),
            file(FileKind::Pages, FileState::Inherited, 1, 4096 * 100),
            file(FileKind::Pages, FileState::Open, 2, 4096 * 10),
            file(FileKind::Journal, FileState::Open, 4, 20),
        ],
    };
    manifest.encode().expect("a manifest")
}

/// A log file: its start and the group of one commit, with an entry of
/// each kind.
pub fn log_file() -> Vec<u8> {
    let header = FileHeader::new(FileKind::Log, 9).expect("a header");
    let start = LogStart {
        base: 1 << 20,
        after: version(6199),
    };
    let mut out = Vec::new();
    log::write_file_start(&header, &start, &mut out).expect("a log");
    let mut writer = GroupWriter::new(version(6200), Counter::at(identity(900)), &mut out);
    // The Merk of the namespace that no element hosts, whose entry is
    // written below.
    writer
        .merk(MerkEntry::Unhosted(generation(7), &PREFIX))
        .expect("an entry");
    let merks = [LogMerk {
        tree_type: 5,
        generation: generation(8),
        root: Some((identity(40), Some(at(SPINE, 1)))),
        unlinked: false,
    }];
    let link = LogLink {
        child: identity(12),
        hint: Some(at(SPINE, 3)),
        key: b"a",
        hash: &HASH_B,
        heights: Heights { left: 1, right: 0 },
        aggregate: &[0],
    };
    let host = LogRecord {
        identity: identity(11),
        hint: Some(at(SPINE, 0)),
        key: b"m",
        left: Some(link),
        right: None,
        feature: &[0],
        value_hash: Some(&HASH_A),
        hosting: LogHosting::Merks(LogMerks::new(&merks).expect("one Merk")),
        value: LogValue::whole(b"a tree"),
    };
    writer.record(&host).expect("an entry");
    let item = LogRecord {
        identity: identity(13),
        hint: None,
        key: b"z",
        left: None,
        right: None,
        feature: &[0],
        value_hash: None,
        hosting: LogHosting::Nothing,
        value: LogValue::whole(b"an item"),
    };
    writer.record(&item).expect("an entry");
    let hash = Change {
        right_hash: Some(&HASH_C),
        ..Change::of(identity(10), Some(at(SPINE, 2)))
    };
    writer.change(&hash).expect("an entry");
    writer
        .removed(identity(14), None, b"gone")
        .expect("an entry");
    // The Merk that the first record hosts, and the base Merk.
    writer
        .merk(MerkEntry::Hosted(generation(8)))
        .expect("an entry");
    let hosted = Change {
        left_hash: Some(&HASH_A),
        ..Change::of(identity(40), Some(at(SPINE, 1)))
    };
    writer.change(&hosted).expect("an entry");
    writer
        .merk(MerkEntry::Base(generation(1)))
        .expect("an entry");
    let base = Change {
        value_hash: Some(&HASH_B),
        ..Change::of(identity(2), None)
    };
    writer.change(&base).expect("an entry");
    let rows = rows();
    for (key, value) in &rows {
        if !Row::of(key).expect("a row").has_own_entry() {
            writer.flat_put(key, value).expect("an entry");
        }
    }
    writer.flat_remove(&rows[0].0).expect("an entry");
    let namespace = LogNamespace {
        prefix: &PREFIX,
        generation: generation(7),
        tree_type: 1,
        columns: (Columns::NONE.with(Column::Data))
            .and_then(|columns| columns.with(Column::Aux))
            .expect("two columns"),
        unlinked: true,
        unhosted: Some(LogUnhosted {
            root: Some((identity(11), Some(at(SPINE, 0)))),
        }),
    };
    writer.namespace(&namespace).expect("an entry");
    let dropped = LogNamespace {
        generation: generation(6),
        columns: Columns::NONE,
        unlinked: false,
        unhosted: Some(LogUnhosted {
            root: Some((identity(15), None)),
        }),
        ..namespace
    };
    writer.dropped(&dropped).expect("an entry");
    let adopted = Adopted {
        page: number(60),
        place: Place::new(1, 60).expect("a place"),
    };
    writer.adopted(adopted).expect("an entry");
    writer.finish().expect("a group");
    out
}

/// Every file with the name of its golden file.
pub fn files() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("journal", journal_file()),
        ("manifest", manifest_file()),
        ("log", log_file()),
    ]
}

/// Every page with the name of its golden file and the place it lies at.
pub fn pages() -> Vec<(&'static str, Place, Image)> {
    vec![
        ("spine_page", place_of(number(SPINE)), spine_page()),
        (
            "value_page_own",
            place_of(number(VALUES_OWN)),
            value_page_own(),
        ),
        (
            "value_page_shared",
            place_of(number(VALUES_SHARED)),
            value_page_shared(),
        ),
        ("long_page", place_of(number(LONG[0])), long_page_of(0)),
        (
            "long_index_page",
            place_of(number(LONG_INDEX)),
            long_index(),
        ),
        ("table_page", table_place(0), table()),
        ("table_directory_page", table_place(1), table_directory()),
        ("flat_leaf", place_of(number(FLAT_LEAF)), flat_leaf()),
        ("flat_rows", place_of(number(FLAT_ROWS)), flat_rows()),
        ("flat_branch", place_of(number(FLAT_BRANCH)), flat_branch()),
        ("free_map_page", table_place(2), free_map()),
    ]
}
