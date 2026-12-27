//! What a walk refuses, and the store in memory.

use lignin_format::v2::{
    long::{self, PageList},
    long_page,
    spine::{
        Heights, HostedMerk, HostedMerks, Hosting, Link, Node, Value, ValueKind, SHORT_FEATURE,
    },
    value::{EntryValue, ValueBuilder, ValueEntry},
    Generation, Identity, Image, MerkLen, NodePlace, PageKind, PageNumber, Place, Slot,
    SpineBuilder,
};

use lignin_format::CommitVersion;
use lignin_store::v2::{
    image::held, Error as StoreError, ImageFault, Load, Pages, Places, Refusal, WriteBack,
};

use crate::maker::{
    check::{top, CheckError, Walk},
    mem::MemStore,
};

const HASH: [u8; 32] = [9; 32];

fn id(raw: u64) -> Identity {
    Identity::new(raw).unwrap()
}

fn at(page: PageNumber, slot: usize) -> NodePlace {
    NodePlace::new(page, Slot::new(slot).unwrap())
}

fn leaf(raw: u64, key: &[u8]) -> Node<'_> {
    Node {
        identity: id(raw),
        key,
        left: None,
        right: None,
        feature: SHORT_FEATURE,
        value_hash: None,
        hosting: Hosting::Nothing,
        value: Value::Inline(b"v"),
    }
}

fn to(child: NodePlace, key_len: u8) -> Option<Link<'static>> {
    Some(Link {
        child,
        heights: Heights { left: 0, right: 0 },
        key_len,
        hash: &HASH,
        aggregate: SHORT_FEATURE,
    })
}

/// A leaf whose value of `len` bytes lies in the value page `page`. A
/// record that does not hold its value keeps the value's hash.
fn far(raw: u64, key: &[u8], page: PageNumber, len: u32) -> Node<'_> {
    Node {
        value_hash: Some(&HASH),
        value: Value::Outside {
            page,
            len,
            kind: ValueKind([0, 0]),
        },
        ..leaf(raw, key)
    }
}

/// Two numbers of pages that are not written yet.
fn two(store: &mut MemStore) -> (PageNumber, PageNumber) {
    (store.number().unwrap(), store.number().unwrap())
}

fn spine(store: &mut MemStore, number: PageNumber, records: &[(usize, Node<'_>)]) {
    let mut builder = SpineBuilder::new(number);
    for (slot, node) in records {
        builder.push(Slot::new(*slot).unwrap(), node).unwrap();
    }
    let place = store.place().unwrap();
    store
        .write(number, place, &builder.finish(place).unwrap())
        .unwrap();
}

fn values(
    store: &mut MemStore,
    mut builder: ValueBuilder,
    number: PageNumber,
    entries: &[(u64, &[u8], EntryValue<'_>)],
) {
    for (raw, key, value) in entries {
        builder
            .push(&ValueEntry {
                identity: id(*raw),
                merk_len: MerkLen::of(2 + 1 + 64 + value.len() as u64),
                key,
                value: *value,
            })
            .unwrap();
    }
    let place = store.place().unwrap();
    store
        .write(number, place, &builder.finish(place).unwrap())
        .unwrap();
}

fn refused(store: &MemStore, root: NodePlace, own: bool) -> CheckError {
    Walk::new(store).merk(root, own, &mut |_| {}).unwrap_err()
}

const LONG: [u8; 200] = [3; 200];

#[test]
fn a_link_that_names_no_record_or_no_page_is_refused() {
    let mut store = MemStore::new();
    let (a, b) = two(&mut store);
    spine(
        &mut store,
        a,
        &[(
            0,
            Node {
                left: to(at(b, 0), 1),
                ..leaf(1, b"m")
            },
        )],
    );
    // The page a link names is not in the table.
    let error = refused(&store, at(a, 0), false);
    assert!(
        matches!(&error, CheckError::Store(StoreError::NoPage { page }) if *page == b),
        "{error}"
    );
    assert_eq!(
        error.to_string(),
        format!("the page store: the table has no place for page {b}")
    );
    // It is, and the slot is free.
    spine(&mut store, b, &[(1, leaf(2, b"a"))]);
    let error = refused(&store, at(a, 0), false);
    assert!(
        matches!(error, CheckError::NoRecord(place) if place == at(b, 0)),
        "{error}"
    );
    assert!(error.to_string().starts_with("nothing lies at"));
    // A root in a slot beyond the page's.
    let error = refused(&store, at(a, 7), false);
    assert!(
        matches!(error, CheckError::NoRecord(place) if place == at(a, 7)),
        "{error}"
    );
}

#[test]
fn a_page_of_another_kind_than_its_link_says_is_refused() {
    let mut store = MemStore::new();
    let (a, b) = two(&mut store);
    spine(
        &mut store,
        a,
        &[(
            0,
            Node {
                left: to(at(b, 0), 1),
                ..leaf(1, b"m")
            },
        )],
    );
    values(
        &mut store,
        ValueBuilder::shared(b),
        b,
        &[(7, b"k", EntryValue::Whole(&LONG))],
    );
    let error = refused(&store, at(a, 0), false);
    assert!(
        matches!(error, CheckError::Page { page, .. } if page == b),
        "{error}"
    );
    assert!(error.to_string().starts_with(&format!("page {b}: ")));
    // A value page that is a spine page, and one that the walk met as
    // another kind before.
    let mut store = MemStore::new();
    let (a, b) = two(&mut store);
    spine(&mut store, a, &[(0, far(1, b"m", b, 200))]);
    spine(&mut store, b, &[(0, leaf(2, b"a"))]);
    let error = refused(&store, at(a, 0), false);
    assert!(
        matches!(error, CheckError::Page { page, .. } if page == b),
        "{error}"
    );
    let mut walk = Walk::new(&store);
    walk.merk(at(b, 0), false, &mut |_| {}).unwrap();
    let error = walk.merk(at(a, 0), false, &mut |_| {}).unwrap_err();
    assert!(
        matches!(error, CheckError::Page { page, .. } if page == b),
        "{error}"
    );
}

#[test]
fn a_node_with_two_records_and_links_that_go_round_are_refused() {
    // Both links of a record name one child.
    let mut store = MemStore::new();
    let a = store.number().unwrap();
    let both = Node {
        left: to(at(a, 1), 1),
        right: to(at(a, 1), 1),
        ..leaf(1, b"m")
    };
    spine(&mut store, a, &[(0, both), (1, leaf(2, b"a"))]);
    let error = refused(&store, at(a, 0), false);
    assert!(
        matches!(error, CheckError::TwoRecords(identity) if identity == id(2)),
        "{error}"
    );
    assert_eq!(error.to_string(), "the node 2 has two records");
    // Left links that lead from a page to another and back.
    let mut store = MemStore::new();
    let (a, b) = two(&mut store);
    spine(
        &mut store,
        a,
        &[(
            0,
            Node {
                left: to(at(b, 0), 1),
                ..leaf(1, b"m")
            },
        )],
    );
    spine(
        &mut store,
        b,
        &[(
            0,
            Node {
                left: to(at(a, 0), 1),
                ..leaf(2, b"a")
            },
        )],
    );
    let error = refused(&store, at(a, 0), false);
    assert!(matches!(error, CheckError::TooDeep(_)), "{error}");
    assert!(error.to_string().contains("deeper than a Merk is"));
}

#[test]
fn links_to_the_right_that_lead_deeper_than_a_merk_is_are_refused() {
    // A chain of 512 right-linked records reaches the walk's depth
    // limit. A chain of 513 exceeds it.
    const A_PAGE: usize = 50;
    for count in [512usize, 513] {
        let mut store = MemStore::new();
        let pages: Vec<PageNumber> = (0..count.div_ceil(A_PAGE))
            .map(|_| store.number().unwrap())
            .collect();
        let keys: Vec<[u8; 2]> = (0..count).map(|nth| (nth as u16).to_be_bytes()).collect();
        let place = |nth: usize| at(pages[nth / A_PAGE], nth % A_PAGE);
        for (page, &number) in pages.iter().enumerate() {
            let records: Vec<(usize, Node<'_>)> = (page * A_PAGE..count.min((page + 1) * A_PAGE))
                .map(|nth| {
                    let node = Node {
                        right: (nth + 1 < count).then(|| to(place(nth + 1), 2)).flatten(),
                        ..leaf(nth as u64 + 1, &keys[nth])
                    };
                    (nth % A_PAGE, node)
                })
                .collect();
            spine(&mut store, number, &records);
        }
        let mut seen = 0;
        let walked = Walk::new(&store).merk(place(0), false, &mut |_| seen += 1);
        match count {
            512 => {
                walked.unwrap();
                assert_eq!(seen, 512);
            }
            _ => {
                let error = walked.unwrap_err();
                assert!(
                    matches!(error, CheckError::TooDeep(deepest) if deepest == place(512)),
                    "{error}"
                );
            }
        }
    }
}

#[test]
fn keys_out_of_order_and_a_wrong_length_of_a_childs_key_are_refused() {
    for (left_key, right_key, key_len, expected) in [
        (&b"z"[..], &b"x"[..], 1, "order"),
        (b"a", b"b", 1, "order"),
        (b"a", b"xy", 1, "length"),
        (b"a", b"x", 1, ""),
    ] {
        let mut store = MemStore::new();
        let a = store.number().unwrap();
        let top = Node {
            left: to(at(a, 1), 1),
            right: to(at(a, 2), key_len),
            ..leaf(1, b"m")
        };
        spine(
            &mut store,
            a,
            &[(0, top), (1, leaf(2, left_key)), (2, leaf(3, right_key))],
        );
        let result = Walk::new(&store).merk(at(a, 0), false, &mut |_| {});
        match (expected, result) {
            ("", Ok(())) => {}
            ("order", Err(CheckError::KeyOrder(place))) => {
                assert!(CheckError::KeyOrder(place)
                    .to_string()
                    .contains("out of its Merk's order"));
            }
            ("length", Err(CheckError::ChildKey(place))) => {
                assert_eq!(place, at(a, 0));
                assert!(CheckError::ChildKey(place)
                    .to_string()
                    .contains("another length"));
            }
            (_, other) => panic!("{left_key:?} {right_key:?}: {other:?}"),
        }
    }
}

#[test]
fn a_value_that_is_not_where_its_record_says_is_refused() {
    let cases: [(&str, u64, &[u8], u32); 4] = [
        ("no entry of the node", 8, b"m", 200),
        ("another key", 1, b"n", 200),
        ("another length", 1, b"m", 201),
        ("", 1, b"m", 200),
    ];
    for (name, entry_of, entry_key, len) in cases {
        let mut store = MemStore::new();
        let (a, b) = two(&mut store);
        spine(&mut store, a, &[(0, far(1, b"m", b, len))]);
        values(
            &mut store,
            ValueBuilder::shared(b),
            b,
            &[(entry_of, entry_key, EntryValue::Whole(&LONG))],
        );
        let mut walk = Walk::new(&store);
        match (
            name,
            walk.merk(at(a, 0), false, &mut |seen| assert_eq!(seen.value, LONG)),
        ) {
            ("", Ok(())) => assert_eq!((walk.unnamed_values(), walk.census().outside), (0, 1)),
            (_, Err(CheckError::NoValue(place))) => {
                assert_eq!(place, at(a, 0), "{name}");
                assert!(CheckError::NoValue(place)
                    .to_string()
                    .contains("is not in the page it names"));
            }
            (_, other) => panic!("{name}: {other:?}"),
        }
    }
}

#[test]
fn a_node_with_two_values_and_a_value_that_nothing_names_are_found() {
    let mut store = MemStore::new();
    let a = store.number().unwrap();
    let (b, c) = two(&mut store);
    let top = Node {
        right: to(at(a, 1), 1),
        ..far(1, b"m", b, 200)
    };
    let right = far(2, b"x", c, 200);
    spine(&mut store, a, &[(0, top), (1, right)]);
    values(
        &mut store,
        ValueBuilder::shared(b),
        b,
        &[(1, b"m", EntryValue::Whole(&LONG))],
    );
    // The second page holds the second node's value, and one of a node
    // that has no record.
    let stray = [
        (2, &b"x"[..], EntryValue::Whole(&LONG)),
        (5, &b"q"[..], EntryValue::Whole(&LONG)),
    ];
    values(&mut store, ValueBuilder::shared(c), c, &stray);
    let mut walk = Walk::new(&store);
    walk.merk(at(a, 0), false, &mut |_| {}).unwrap();
    assert_eq!(walk.unnamed_values(), 1);
    assert_eq!(walk.lost(store.numbers()), Vec::new());
    // And now an entry of the first node again.
    store.give_up(c).unwrap();
    assert_eq!(store.number().unwrap(), c);
    let twice = [
        (2, &b"x"[..], EntryValue::Whole(&LONG)),
        (1, &b"m"[..], EntryValue::Whole(&LONG)),
    ];
    values(&mut store, ValueBuilder::shared(c), c, &twice);
    let error = refused(&store, at(a, 0), false);
    assert!(
        matches!(error, CheckError::TwoValues(identity) if identity == id(1)),
        "{error}"
    );
    assert_eq!(
        error.to_string(),
        "the node 1 has two entries in value pages"
    );
}

/// A Merk of two nodes with values in pages of its own: the first key's
/// in `first`, the second key's in `second`.
fn chained(
    store: &mut MemStore,
    pages: [PageNumber; 3],
    first: PageNumber,
    second: PageNumber,
) -> NodePlace {
    let top = Node {
        left: to(at(pages[0], 1), 1),
        ..far(2, b"m", second, 200)
    };
    let left = far(1, b"a", first, 200);
    spine(store, pages[0], &[(0, top), (1, left)]);
    at(pages[0], 0)
}

#[test]
fn value_pages_of_a_merks_own_are_held_to_their_chain() {
    fn entry(raw: u64, key: &[u8]) -> (u64, &[u8], EntryValue<'static>) {
        (raw, key, EntryValue::Whole(&LONG))
    }
    let numbers = |store: &mut MemStore| {
        let (a, b) = two(store);
        [a, b, store.number().unwrap()]
    };
    // As it has to be: the first page names the second.
    let mut store = MemStore::new();
    let pages = numbers(&mut store);
    let root = chained(&mut store, pages, pages[1], pages[2]);
    values(
        &mut store,
        ValueBuilder::own(pages[1], Some(pages[2]), None).unwrap(),
        pages[1],
        &[entry(1, b"a")],
    );
    values(
        &mut store,
        ValueBuilder::own(pages[2], None, Some(pages[1])).unwrap(),
        pages[2],
        &[entry(2, b"m")],
    );
    let mut walk = Walk::new(&store);
    walk.merk(root, true, &mut |_| {}).unwrap();
    assert_eq!(walk.reached()[&pages[1]], PageKind::ValueOwn);
    // The first page names no next one.
    let mut store = MemStore::new();
    let pages = numbers(&mut store);
    let root = chained(&mut store, pages, pages[1], pages[2]);
    values(
        &mut store,
        ValueBuilder::own(pages[1], None, None).unwrap(),
        pages[1],
        &[entry(1, b"a")],
    );
    values(
        &mut store,
        ValueBuilder::own(pages[2], None, None).unwrap(),
        pages[2],
        &[entry(2, b"m")],
    );
    let error = refused(&store, root, false);
    assert!(
        matches!(error, CheckError::Chain(page) if page == pages[2]),
        "{error}"
    );
    assert_eq!(
        error.to_string(),
        format!("the value page {} is out of its Merk's chain", pages[2])
    );
    // The last page names a next one.
    let mut store = MemStore::new();
    let pages = numbers(&mut store);
    let root = chained(&mut store, pages, pages[1], pages[1]);
    let both = [entry(1, b"a"), entry(2, b"m")];
    values(
        &mut store,
        ValueBuilder::own(pages[1], Some(pages[2]), None).unwrap(),
        pages[1],
        &both,
    );
    let error = refused(&store, root, false);
    assert!(
        matches!(error, CheckError::Chain(page) if page == pages[1]),
        "{error}"
    );
    // A page holds a value that the Merk's nodes do not come to.
    let mut store = MemStore::new();
    let pages = numbers(&mut store);
    let root = chained(&mut store, pages, pages[1], pages[1]);
    let more = [entry(1, b"a"), entry(2, b"m"), entry(3, b"z")];
    values(
        &mut store,
        ValueBuilder::own(pages[1], None, None).unwrap(),
        pages[1],
        &more,
    );
    let error = refused(&store, root, false);
    assert!(
        matches!(error, CheckError::Chain(page) if page == pages[1]),
        "{error}"
    );
    // The second key's value stands before the first's.
    let mut store = MemStore::new();
    let pages = numbers(&mut store);
    let root = chained(&mut store, pages, pages[2], pages[1]);
    values(
        &mut store,
        ValueBuilder::own(pages[1], Some(pages[2]), None).unwrap(),
        pages[1],
        &[entry(2, b"m")],
    );
    values(
        &mut store,
        ValueBuilder::own(pages[2], None, None).unwrap(),
        pages[2],
        &[entry(1, b"a")],
    );
    let error = refused(&store, root, false);
    assert!(
        matches!(error, CheckError::Chain(page) if page == pages[1]),
        "{error}"
    );
    // An entry between the Merk's two.
    let mut store = MemStore::new();
    let pages = numbers(&mut store);
    let root = chained(&mut store, pages, pages[1], pages[1]);
    let between = [entry(1, b"a"), entry(3, b"c"), entry(2, b"m")];
    values(
        &mut store,
        ValueBuilder::own(pages[1], None, None).unwrap(),
        pages[1],
        &between,
    );
    let error = refused(&store, root, false);
    assert!(
        matches!(error, CheckError::Chain(page) if page == pages[1]),
        "{error}"
    );
}

#[test]
fn the_flag_of_a_merks_own_pages_is_held_to_every_value() {
    // A value in its record.
    let mut store = MemStore::new();
    let a = store.number().unwrap();
    spine(&mut store, a, &[(0, leaf(1, b"m"))]);
    let error = refused(&store, at(a, 0), true);
    assert!(
        matches!(error, CheckError::NotOwn(place) if place == at(a, 0)),
        "{error}"
    );
    assert!(error
        .to_string()
        .contains("in no value page of its Merk's own"));
    // A value in a shared page, of a Merk that a node hosts.
    let mut store = MemStore::new();
    let (a, b) = two(&mut store);
    let merks = [HostedMerk {
        tree_type: 1,
        generation: Generation::new(4).unwrap(),
        root: Some(at(a, 1)),
        unlinked: false,
        own_value_pages: true,
    }];
    let host = Node {
        hosting: Hosting::Merks(HostedMerks::new(&merks).unwrap()),
        ..leaf(1, b"m")
    };
    let below = far(2, b"k", b, 200);
    spine(&mut store, a, &[(0, host), (1, below)]);
    values(
        &mut store,
        ValueBuilder::shared(b),
        b,
        &[(2, b"k", EntryValue::Whole(&LONG))],
    );
    let error = refused(&store, at(a, 0), false);
    assert!(
        matches!(error, CheckError::NotOwn(place) if place == at(a, 1)),
        "{error}"
    );
}

#[test]
fn the_pages_of_a_long_value_are_held_to_what_its_entry_says() {
    let room = long::LONG_ROOM;
    let bytes = vec![6u8; 2 * room];
    // What the first long page holds, whether both entries name the same
    // pages, and what is refused.
    for (first_len, shared, expected) in [
        (room, false, ""),
        (100, false, "long"),
        (room, true, "twice"),
    ] {
        let mut store = MemStore::new();
        let (a, b) = two(&mut store);
        let (c, d) = two(&mut store);
        let top = Node {
            right: to(at(a, 1), 1),
            ..far(1, b"m", b, 2 * room as u32)
        };
        let right = far(2, b"x", b, 2 * room as u32);
        spine(&mut store, a, &[(0, top), (1, right)]);
        let put_long = |store: &mut MemStore, number: PageNumber, len: usize| {
            let place = store.place().unwrap();
            store
                .write(
                    number,
                    place,
                    &long_page(number, &bytes[..len], place).unwrap(),
                )
                .unwrap();
        };
        put_long(&mut store, c, first_len);
        put_long(&mut store, d, room);
        let (e, f) = two(&mut store);
        put_long(&mut store, e, room);
        put_long(&mut store, f, room);
        let list = PageList::encode(&[c, d]);
        let other = PageList::encode(&if shared { [c, d] } else { [e, f] });
        fn long(list: &[u8]) -> EntryValue<'_> {
            EntryValue::Long {
                len: 2 * long::LONG_ROOM as u32,
                level: 0,
                list: PageList::new(list).unwrap(),
                tail: &[],
            }
        }
        let entries = [(1, &b"m"[..], long(&list)), (2, &b"x"[..], long(&other))];
        values(&mut store, ValueBuilder::shared(b), b, &entries);
        let mut walk = Walk::new(&store);
        match (
            expected,
            walk.merk(at(a, 0), false, &mut |seen| assert_eq!(seen.value, bytes)),
        ) {
            ("", Ok(())) => assert_eq!(walk.lost(store.numbers()), Vec::new()),
            ("long", Err(CheckError::LongValue(page))) => {
                assert_eq!(page, b);
                assert!(CheckError::LongValue(page)
                    .to_string()
                    .contains("do not hold it"));
            }
            ("twice", Err(CheckError::Twice(page))) => assert_eq!(page, c),
            (_, other) => panic!("{expected}: {other:?}"),
        }
    }
}

#[test]
fn a_page_that_nothing_names_is_lost() {
    let mut store = MemStore::new();
    let (a, b) = two(&mut store);
    spine(&mut store, a, &[(0, leaf(1, b"m"))]);
    spine(&mut store, b, &[(0, leaf(2, b"a"))]);
    let mut walk = Walk::new(&store);
    walk.merk(at(a, 0), false, &mut |_| {}).unwrap();
    assert_eq!(walk.lost(store.numbers()), vec![b]);
    assert_eq!(walk.census().records, 1);
    assert_eq!(walk.census().merks, 1);
}

#[test]
fn the_walk_of_the_top_refuses_what_is_no_spine() {
    let mut store = MemStore::new();
    let (a, b) = two(&mut store);
    spine(
        &mut store,
        a,
        &[(
            0,
            Node {
                left: to(at(b, 0), 1),
                ..leaf(1, b"m")
            },
        )],
    );
    assert_eq!(top(&store, at(a, 0), 1).unwrap(), vec![(a, 1)]);
    // The second level is named, and read only where a third is asked
    // for.
    assert_eq!(top(&store, at(a, 0), 2).unwrap(), vec![(a, 1), (b, 2)]);
    let error = top(&store, at(a, 0), 3).unwrap_err();
    assert!(
        matches!(error, CheckError::Store(StoreError::NoPage { page }) if page == b),
        "{error}"
    );
    values(
        &mut store,
        ValueBuilder::shared(b),
        b,
        &[(7, b"k", EntryValue::Whole(&LONG))],
    );
    let error = top(&store, at(a, 0), 3).unwrap_err();
    assert!(
        matches!(error, CheckError::Page { page, .. } if page == b),
        "{error}"
    );
}

#[test]
fn the_store_in_memory_gives_each_number_and_place_once_and_holds_an_image_to_both() {
    let mut store = MemStore::new();
    let (a, b) = two(&mut store);
    assert_eq!((a.get(), b.get()), (1, 2));
    let (first, second) = (store.place().unwrap(), store.place().unwrap());
    assert!(first.index() < second.index());
    assert_eq!(store.places(3).unwrap().len(), 3);
    assert_eq!(store.unwritten(), (2, 5));
    let image = |number: PageNumber, place: Place| -> Image {
        let mut builder = SpineBuilder::new(number);
        builder.push(Slot::MIN, &leaf(1, b"m")).unwrap();
        builder.finish(place).unwrap()
    };
    // An image for another place, and one of another number.
    let error = store.write(a, first, &image(a, second)).unwrap_err();
    assert!(
        matches!(
            error,
            StoreError::Refused(Refusal::Image { page, place, .. }) if page == a && place == first
        ),
        "{error}"
    );
    assert!(error
        .to_string()
        .starts_with("refused: the image given for page"));
    let error = store.write(b, second, &image(a, second)).unwrap_err();
    assert!(
        matches!(error, StoreError::Refused(Refusal::Image { .. })),
        "{error}"
    );
    // A write that is refused takes neither the number nor the place.
    assert!(store.is_empty());
    assert_eq!(store.unwritten(), (2, 5));
    // A number and a place that the store did not give.
    let stranger = PageNumber::new(77).unwrap();
    let nowhere = Place::new(first.file(), 77).unwrap();
    let error = store
        .write(stranger, first, &image(stranger, first))
        .unwrap_err();
    assert!(
        matches!(error, StoreError::Refused(Refusal::ForeignPage { page }) if page == stranger),
        "{error}"
    );
    let error = store.write(a, nowhere, &image(a, nowhere)).unwrap_err();
    assert!(
        matches!(error, StoreError::Refused(Refusal::ForeignPlace { place }) if place == nowhere),
        "{error}"
    );
    // A page that is written is read, with its place. Its number and its
    // place are written once.
    store.write(a, first, &image(a, first)).unwrap();
    assert_eq!(store.get(a).map(|found| found.0), Some(first));
    assert_eq!(store.writes(), &[(a, first)]);
    assert_eq!(store.unwritten(), (1, 4));
    let error = store.write(a, second, &image(a, second)).unwrap_err();
    assert!(
        matches!(error, StoreError::Refused(Refusal::PageTwice { page }) if page == a),
        "{error}"
    );
    let error = store.write(b, first, &image(b, first)).unwrap_err();
    assert!(
        matches!(error, StoreError::Refused(Refusal::PlaceTwice { place }) if place == first),
        "{error}"
    );
    assert_eq!(store.kinds().get(&PageKind::Spine.code()), Some(&1));
    assert_eq!(
        (store.len(), store.epoch().get(), store.moved(id(1))),
        (1, 0, None)
    );
    // A number that is given up is the next one given.
    store.give_up(a).unwrap();
    assert!(matches!(store.give_up(a), Err(StoreError::NoPage { .. })));
    assert!(matches!(store.page(a), Err(StoreError::NoPage { .. })));
    assert_eq!(store.number().unwrap(), a);
    // A page of the table is no page of a maker.
    let table = lignin_format::v2::table_page(1, &[Some(first)], first).unwrap();
    assert!(matches!(
        held(&table, a, first),
        Err(ImageFault::Unnumbered(PageKind::Table))
    ));
    assert_eq!(StoreError::NoNumber.to_string(), "no page number is left");
}

#[test]
fn the_store_in_memory_carries_a_write_back_out_or_changes_nothing() {
    let mut store = MemStore::new();
    let image = |number: PageNumber, place: Place, node: u64| -> Image {
        let mut builder = SpineBuilder::new(number);
        builder.push(Slot::MIN, &leaf(node, b"m")).unwrap();
        builder.finish(place).unwrap()
    };
    let back = |store: &mut MemStore| {
        let counter = lignin_format::v2::Counter::at(id(9));
        (
            WriteBack::new(CommitVersion::new(1).unwrap(), counter),
            store.place().unwrap(),
        )
    };
    // A load leaves two pages; the table is of the first epoch.
    let (a, b) = two(&mut store);
    for page in [a, b] {
        let place = store.place().unwrap();
        store.write(page, place, &image(page, place, 1)).unwrap();
    }
    let first = store.epoch();
    let before = store.clone();
    let same = |store: &MemStore| {
        store.epoch() == first
            && store.len() == 2
            && store.get(a).map(|found| found.0) == before.get(a).map(|found| found.0)
            && store.writes() == before.writes()
    };

    // A number the store never gave, and one it has that is given up twice.
    let stranger = PageNumber::new(77).unwrap();
    let (mut bad, place) = back(&mut store);
    bad.image(stranger, place, image(stranger, place, 2));
    let error = store.carry_out(&bad).unwrap_err();
    assert!(
        matches!(error, StoreError::Refused(Refusal::ForeignPage { page }) if page == stranger),
        "{error}"
    );
    let (mut bad, _) = back(&mut store);
    bad.give_up(stranger);
    let error = store.carry_out(&bad).unwrap_err();
    assert!(
        matches!(error, StoreError::NoPage { page } if page == stranger),
        "{error}"
    );
    // A place the store did not give, and one that is written.
    let nowhere = Place::new(place.file(), 4_000).unwrap();
    let (mut bad, _) = back(&mut store);
    bad.image(a, nowhere, image(a, nowhere, 2));
    let error = store.carry_out(&bad).unwrap_err();
    assert!(
        matches!(error, StoreError::Refused(Refusal::ForeignPlace { place }) if place == nowhere),
        "{error}"
    );
    let taken = before.get(b).unwrap().0;
    let (mut bad, _) = back(&mut store);
    bad.image(a, taken, image(a, taken, 2));
    let error = store.carry_out(&bad).unwrap_err();
    assert!(
        matches!(error, StoreError::Refused(Refusal::PlaceTwice { place }) if place == taken),
        "{error}"
    );
    // A page of the top and a flat root that the new table does not have.
    let (mut bad, _) = back(&mut store);
    bad.top(stranger, 1);
    let error = store.carry_out(&bad).unwrap_err();
    assert!(
        matches!(error, StoreError::NoPage { page } if page == stranger),
        "{error}"
    );
    let (mut bad, _) = back(&mut store);
    bad.set_flat_root(Some(stranger));
    let error = store.carry_out(&bad).unwrap_err();
    assert!(
        matches!(error, StoreError::NoPage { page } if page == stranger),
        "{error}"
    );
    // What the value's own check refuses is refused here.
    let (mut bad, place) = back(&mut store);
    bad.image(a, place, image(a, place, 2));
    bad.moved(id(2), at(b, 0));
    let error = store.carry_out(&bad).unwrap_err();
    assert!(
        matches!(error, StoreError::Refused(Refusal::MovedOutside { .. })),
        "{error}"
    );
    // None of them changed the table.
    assert!(same(&store));

    // One that holds: `a` again at a new place, `b` given up, a new page.
    let (mut good, place) = back(&mut store);
    let c = store.number().unwrap();
    let spare = store.number().unwrap();
    let further = store.place().unwrap();
    good.image(a, place, image(a, place, 2));
    good.image(c, further, image(c, further, 3));
    good.give_up(b);
    good.moved(id(2), at(a, 0));
    good.moved(id(3), at(c, 0));
    good.top(a, 1);
    good.top(c, 2);
    good.set_flat_root(Some(c));
    let epoch = store.carry_out(&good).unwrap();
    assert_eq!(Some(epoch), first.next());
    assert_eq!(store.epoch(), epoch);
    assert_eq!(store.numbers().collect::<Vec<_>>(), vec![a, c]);
    assert_eq!(store.get(a).map(|found| found.0), Some(place));
    assert!(matches!(store.page(b), Err(StoreError::NoPage { .. })));
    assert_eq!(store.moved(id(2)), Some(at(a, 0)));
    assert_eq!(store.moved(id(3)), Some(at(c, 0)));
    assert_eq!(store.moved(id(1)), None);
    assert_eq!(store.top(), &[(a, 1), (c, 2)]);
    assert_eq!(store.flat_root(), Some(c));
    // The number given up and the number that was given and not written
    // are given again, the lower first.
    let again = [store.number().unwrap(), store.number().unwrap()];
    let mut expected = [b, spare];
    expected.sort();
    assert_eq!(again, expected);
    // A place that was given and not written when a write-back was
    // carried out takes no image after it: its reservation ended there.
    let left = store.place().unwrap();
    let (nothing, _) = back(&mut store);
    store.carry_out(&nothing).unwrap();
    assert_eq!(store.unwritten(), (0, 0));
    let (mut late, _) = back(&mut store);
    late.image(a, left, image(a, left, 4));
    let error = store.carry_out(&late).unwrap_err();
    assert!(
        matches!(error, StoreError::Refused(Refusal::ForeignPlace { place }) if place == left),
        "{error}"
    );
}
