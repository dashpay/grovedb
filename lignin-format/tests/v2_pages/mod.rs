//! The pages of the new store that the tests of the crate share: one of
//! each kind, written from fixed contents with the crate's own writers.

#![allow(dead_code)]

use lignin_format::v2::{
    long::LONG_ROOM, long_index_page, long_page, table_directory_page, table_page, EntryValue,
    Generation, Heights, HostedMerk, HostedMerks, Hosting, Identity, Image, Link, Node, NodePlace,
    PageList, PageNumber, Place, Slot, SpineBuilder, Value, ValueBuilder, ValueEntry, ValueKind,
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
/// and a long value with the numbers of its two pages and its tail.
pub fn value_page_own() -> Image {
    let (whole, long) = (outside_value(), long_value());
    let list = PageList::encode(&LONG.map(number));
    let mut builder = ValueBuilder::own(
        number(VALUES_OWN),
        Some(number(VALUES_OWN + 1)),
        Some(number(VALUES_OWN - 1)),
    )
    .expect("a value page");
    for entry in [
        ValueEntry {
            identity: identity(4),
            key: b"r",
            value: EntryValue::Whole(&whole),
        },
        ValueEntry {
            identity: identity(9),
            key: b"s",
            value: EntryValue::Long {
                len: long.len() as u32,
                level: 0,
                list: PageList::new(&list).expect("whole numbers"),
                tail: &long[2 * LONG_ROOM..],
            },
        },
    ] {
        builder.push(&entry).expect("the entries fit");
    }
    (builder.finish(place_of(number(VALUES_OWN)))).expect("a value page")
}

/// The shared value page: two values of two Merks, in no order of keys.
pub fn value_page_shared() -> Image {
    let (first, second) = (bytes(200, 5), bytes(129, 6));
    let mut builder = ValueBuilder::shared(number(VALUES_SHARED));
    for (raw, key, value) in [(6, &b"zeta"[..], &first), (5, &b"alpha"[..], &second)] {
        let entry = ValueEntry {
            identity: identity(raw),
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
    ]
}
