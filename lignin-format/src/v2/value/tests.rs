use std::collections::HashMap;

use super::*;
use crate::{
    test_util::SplitMix64,
    v2::spine::tests::{number, place},
};

#[derive(Debug, Clone)]
enum OwnedValue {
    Whole(Vec<u8>),
    Long {
        len: u32,
        level: u8,
        list: Vec<u8>,
        tail: Vec<u8>,
    },
}

#[derive(Debug, Clone)]
struct Owned {
    identity: Identity,
    key: Vec<u8>,
    value: OwnedValue,
}

impl Owned {
    fn whole(identity: u64, key: &[u8], value: &[u8]) -> Self {
        Self {
            identity: Identity::new(identity).expect("an identity"),
            key: key.to_vec(),
            value: OwnedValue::Whole(value.to_vec()),
        }
    }

    fn entry(&self) -> ValueEntry<'_> {
        ValueEntry {
            identity: self.identity,
            key: &self.key,
            value: match &self.value {
                OwnedValue::Whole(value) => EntryValue::Whole(value),
                OwnedValue::Long {
                    len,
                    level,
                    list,
                    tail,
                } => EntryValue::Long {
                    len: *len,
                    level: *level,
                    list: PageList::new(list).expect("whole numbers"),
                    tail,
                },
            },
        }
    }
}

fn below(rng: &mut SplitMix64, bound: u64) -> u64 {
    rng.next_u64() % bound
}

fn numbers(rng: &mut SplitMix64, count: usize) -> Vec<u8> {
    let pages: Vec<_> = (0..count)
        .map(|_| number(rng.next_u64() as u32 | 1))
        .collect();
    PageList::encode(&pages)
}

/// A long value of `len` bytes under `key`, with a tail of at most
/// `most_tail` bytes.
fn long(rng: &mut SplitMix64, identity: u64, key: Vec<u8>, len: u32, most_tail: usize) -> Owned {
    let level = list_level(key.len(), len);
    let listed = |tail| {
        LongShape::of(len, tail, level)
            .expect("a shape")
            .listed(level) as usize
    };
    // The longest tail that still fits the entry with its list.
    let fixed = ENTRY_HEAD + key.len() + LONG_HEAD;
    let mut tail = most_tail.min(len as usize - 1);
    while fixed + PageNumber::ENCODED_LEN * listed(tail) + tail > MAX_ENTRY {
        tail -= 1;
    }
    Owned {
        identity: Identity::new(identity).expect("an identity"),
        key,
        value: OwnedValue::Long {
            len,
            level,
            list: numbers(rng, listed(tail)),
            tail: rng.bytes(tail),
        },
    }
}

fn any_entry(rng: &mut SplitMix64, identity: u64) -> Owned {
    let key_len = match below(rng, 12) {
        0 => 0,
        1 => 255,
        _ => 1 + below(rng, 40) as usize,
    };
    let key = rng.bytes(key_len);
    let most_whole = MAX_ENTRY - ENTRY_HEAD - key_len;
    match below(rng, 10) {
        0 => {
            let len = most_whole as u64 + 1 + below(rng, 200_000);
            let tail = below(rng, 300) as usize;
            long(rng, identity, key, len as u32, tail)
        }
        1 => {
            // Long enough for index pages of level 1 or 2.
            let len = match below(rng, 3) {
                0 => u32::MAX - below(rng, 1000) as u32,
                1 => 4_300_000 + below(rng, 1 << 30) as u32,
                _ => (most_whole as u32 + 1).max(below(rng, u64::from(u32::MAX)) as u32),
            };
            let tail = below(rng, 100) as usize;
            long(rng, identity, key, len, tail)
        }
        2 => Owned::whole(identity, &key, &rng.bytes(INLINE_VALUE_MAX + 1)),
        3 => Owned::whole(identity, &key, &rng.bytes(most_whole)),
        _ => {
            let len = INLINE_VALUE_MAX + 1 + below(rng, 500) as usize;
            Owned::whole(identity, &key, &rng.bytes(len.min(most_whole)))
        }
    }
}

/// A page of random entries: of a Merk's own with the keys in order, or
/// shared.
fn any_page(rng: &mut SplitMix64, own: PageNumber, is_own: bool) -> (ValueBuilder, Vec<Owned>) {
    let wanted = 1 + below(rng, 14) as usize;
    let mut entries: Vec<Owned> = (0..wanted)
        .map(|index| {
            let identity = 1 + index as u64 * 7 + below(rng, 7);
            any_entry(rng, identity)
        })
        .collect();
    let mut builder = if is_own {
        entries.sort_by(|a, b| a.key.cmp(&b.key));
        entries.dedup_by(|a, b| a.key == b.key);
        let other = |rng: &mut SplitMix64| {
            (below(rng, 3) != 0).then(|| number((rng.next_u64() as u32 | 1).max(own.get() + 1)))
        };
        ValueBuilder::own(own, other(rng), other(rng)).expect("no link to itself")
    } else {
        ValueBuilder::shared(own)
    };
    let mut taken = Vec::new();
    for entry in entries {
        match builder.push(&entry.entry()) {
            Ok(()) => taken.push(entry),
            Err(Error::PageFull) => continue,
            Err(error) => panic!("an entry of the generator is refused: {error}"),
        }
    }
    if taken.is_empty() {
        let entry = Owned::whole(1, b"k", &[7; 200]);
        builder.push(&entry.entry()).expect("fits an empty page");
        taken.push(entry);
    }
    (builder, taken)
}

#[test]
fn a_page_gives_back_every_entry_and_finds_each_by_its_identity() {
    let mut rng = SplitMix64::new(0x7A1E);
    let (mut entries, mut longs, mut levels) = (0, 0, [0; 3]);
    for round in 0..600 {
        let own = number(1 + below(&mut rng, 1 << 20) as u32);
        let is_own = round % 2 == 0;
        let (builder, taken) = any_page(&mut rng, own, is_own);
        assert_eq!(builder.count(), taken.len());
        let here = place(1 + (round % 63) as u8, 1 + round);
        let image = builder.finish(here).expect("a page");
        let page = ValuePage::open(&image, own, here).expect("the page at its place");
        assert_eq!(page.number(), own);
        assert_eq!(page.is_own(), is_own);
        assert_eq!(page.count(), taken.len());
        page.check()
            .expect("what the builder made is in its one form");
        for (position, entry) in taken.iter().enumerate() {
            assert_eq!(page.entry(position), Ok(Some(entry.entry())));
            assert_eq!(
                page.find(entry.identity),
                Ok(Some((position, entry.entry())))
            );
            assert!(!entry.entry().value.is_empty());
            if let OwnedValue::Long { len, level, .. } = &entry.value {
                assert_eq!(entry.entry().value.len(), *len as usize);
                longs += 1;
                levels[usize::from(*level)] += 1;
            }
        }
        assert_eq!(page.entry(taken.len()), Ok(None));
        assert_eq!(page.find(Identity::MAX), Ok(None));
        let listed: Vec<_> = page
            .entries()
            .collect::<Result<_, _>>()
            .expect("every entry");
        assert_eq!(listed.len(), taken.len());
        // The same bytes come out of a builder again.
        let mut again = match is_own {
            true => ValueBuilder::own(own, page.next(), page.before()).expect("no link to itself"),
            false => ValueBuilder::shared(own),
        };
        for entry in &listed {
            again.push(entry).expect("it fitted before");
        }
        assert_eq!(again.finish(here).expect("a page"), image);
        entries += taken.len();
    }
    assert!(
        entries > 2000 && longs > 200,
        "{entries} entries, {longs} long"
    );
    assert!(levels.iter().all(|&count| count > 20), "levels {levels:?}");
}

#[test]
fn the_bytes_of_a_small_page() {
    // Page 9 of a Merk's own at index 3 of file 2, with the next page 10
    // and the page before 8: the value of "a", 130 bytes, and the value of
    // "b", 10,000 bytes in two long pages and a tail.
    let own = number(9);
    let whole = Owned::whole(0x0201, b"a", &[0xAA; 130]);
    let tail = 10_000 - 2 * LONG_ROOM;
    let long = Owned {
        identity: Identity::new(0x0202).expect("an identity"),
        key: b"b".to_vec(),
        value: OwnedValue::Long {
            len: 10_000,
            level: 0,
            list: PageList::encode(&[number(50), number(51)]),
            tail: vec![0xBB; tail],
        },
    };
    let mut builder = ValueBuilder::own(own, Some(number(10)), Some(number(8))).expect("a page");
    assert_eq!(builder.room(), OWN_ROOM - 2);
    builder.push(&whole.entry()).expect("fits");
    builder.push(&long.entry()).expect("fits");
    let here = place(2, 3);
    let image = builder.finish(here).expect("a page");

    let whole_bytes: Vec<u8> = [&[1u8, 2, 0, 0, 0, 1][..], b"a", &[0xAA; 130]].concat();
    let long_bytes: Vec<u8> = [
        &[2u8, 2, 0, 0, 0, 1][..],
        b"b",
        &10_000u32.to_le_bytes(),
        &[2, 0],                     // two page numbers
        &[50, 0, 0, 0, 51, 0, 0, 0], // the long pages
        &vec![0xBB; tail],
    ]
    .concat();
    let whole_at = BODY_END - whole_bytes.len();
    let long_at = whole_at - long_bytes.len();
    let mut expected = vec![17, 2, 9, 0, 0, 0, 10, 0, 0, 0, 8, 0, 0, 0];
    expected.extend_from_slice(&(whole_at as u16).to_le_bytes());
    // The second entry's form, 1, in the bits above its offset.
    expected.extend_from_slice(&(long_at as u16 | 1 << 12).to_le_bytes());
    expected.resize(long_at, 0);
    expected.extend_from_slice(&long_bytes);
    expected.extend_from_slice(&whole_bytes);
    assert_eq!(image[..BODY_END], expected[..]);
    assert_eq!(
        image[BODY_END..],
        crate::Checksum::of(&[&here.encode(), &expected]).encode()
    );
    assert_eq!(tail, 1830);

    let page = ValuePage::open(&image, own, here).expect("the page");
    assert_eq!(page.next(), Some(number(10)));
    assert_eq!(page.before(), Some(number(8)));
    // A shared page has neither.
    let mut shared = ValueBuilder::shared(own);
    assert_eq!(shared.room(), SHARED_ROOM - 2);
    shared.push(&whole.entry()).expect("fits");
    assert_eq!(shared.used(), 2 + whole_bytes.len());
    let image = shared.finish(here).expect("a page");
    assert_eq!(image[..6], [18, 1, 9, 0, 0, 0]);
    let page = ValuePage::open(&image, own, here).expect("the page");
    assert_eq!((page.next(), page.before()), (None, None));
    assert!(!page.is_before(number(10)));
}

#[test]
fn where_a_value_is_whole_and_where_its_list_goes_to_index_pages() {
    assert_eq!(OWN_ROOM, 4078);
    assert_eq!(SHARED_ROOM, 4086);
    assert_eq!(MAX_ENTRY, 4076);
    // Whole up to the entry that alone fills a page of a Merk's own.
    assert!(is_whole(0, 4070));
    assert!(!is_whole(0, 4071));
    assert!(is_whole(255, 3815));
    assert!(!is_whole(255, 3816));
    // The list names the long pages while their numbers fit one entry.
    let room = |key_len: usize| (MAX_ENTRY - 6 - key_len - 6) / 4;
    assert_eq!((room(0), room(255)), (1016, 952));
    for key_len in [0, 1, 32, 255] {
        let direct = (room(key_len) * LONG_ROOM) as u32;
        assert_eq!(list_level(key_len, 4071), 0);
        assert_eq!(list_level(key_len, direct), 0);
        assert_eq!(list_level(key_len, direct + 1), 1);
        // Index pages of level 1 reach 4.2 GB under the shortest key, and
        // the longest value is longer: level 2 is there for the rest.
        let indexed = room(key_len) as u64 * INDEX_ENTRIES as u64 * LONG_ROOM as u64;
        let indexed = u32::try_from(indexed).expect("under 2^32");
        assert_eq!(list_level(key_len, indexed), 1);
        assert_eq!(list_level(key_len, indexed + 1), 2);
        assert_eq!(list_level(key_len, u32::MAX), 2);
    }
    // The largest value has an entry under the longest key.
    let mut rng = SplitMix64::new(1);
    let largest = long(&mut rng, 1, vec![1; 255], u32::MAX, 0);
    let len = largest.entry().encoded_len().expect("an entry");
    assert!(len <= MAX_ENTRY);
    assert!(matches!(
        largest.value,
        OwnedValue::Long { level: 2, ref list, .. } if list.len() == 4 * 2
    ));
}

#[test]
fn an_entry_that_is_not_in_its_form_is_refused_by_name() {
    let refused = |entry: &Owned, fault| {
        assert_eq!(entry.entry().encoded_len(), Err(fault));
        assert_eq!(
            ValueBuilder::shared(number(1)).push(&entry.entry()),
            Err(Error::Record { at: 0, fault })
        );
    };
    // A value that would lie in its record, and one that is a long value.
    refused(
        &Owned::whole(1, b"k", &[0; INLINE_VALUE_MAX]),
        Fault::ValueLength,
    );
    refused(&Owned::whole(1, b"k", &[]), Fault::ValueLength);
    refused(&Owned::whole(1, b"k", &[0; 4070]), Fault::ValueLength);
    assert!(Owned::whole(1, b"k", &[0; 4069])
        .entry()
        .encoded_len()
        .is_ok());
    refused(&Owned::whole(1, &[0; 256], &[0; 200]), Fault::KeyLength);
    let long_of = |len: u32, level: u8, pages: usize, tail: usize| Owned {
        identity: Identity::MIN,
        key: b"k".to_vec(),
        value: OwnedValue::Long {
            len,
            level,
            list: PageList::encode(&vec![number(3); pages]),
            tail: vec![0; tail],
        },
    };
    assert!(long_of(10_000, 0, 3, 0).entry().encoded_len().is_ok());
    assert!(long_of(10_000, 0, 2, 1830).entry().encoded_len().is_ok());
    // A value that is whole in a page is no long value.
    refused(&long_of(4069, 0, 1, 0), Fault::ValueLength);
    // The list does not hold the pages that the length and the tail ask for.
    refused(&long_of(10_000, 0, 2, 0), Fault::LongList);
    refused(&long_of(10_000, 0, 4, 0), Fault::LongList);
    refused(&long_of(10_000, 0, 3, 1830), Fault::LongList);
    refused(&long_of(10_000, 0, 0, 0), Fault::LongList);
    // A tail that is the whole value.
    refused(&long_of(4070, 0, 1, 4070), Fault::LongList);
    // Index pages where the long pages' numbers fit the entry, and a level
    // that is none.
    refused(&long_of(10_000, 1, 1, 0), Fault::LongList);
    refused(&long_of(10_000, 2, 1, 0), Fault::LongList);
    refused(&long_of(10_000, 3, 1, 0), Fault::LongList);
    // The long pages' numbers where they do not fit.
    refused(&long_of(5_000_000, 0, 1224, 0), Fault::LongList);
    assert!(long_of(5_000_000, 1, 2, 0).entry().encoded_len().is_ok());
    // A field of the list that is no page number.
    let mut no_page = long_of(10_000, 0, 3, 0);
    if let OwnedValue::Long { list, .. } = &mut no_page.value {
        list[4..8].fill(0);
    }
    refused(&no_page, Fault::NoPage);
}

#[test]
fn the_builder_keeps_the_order_and_says_when_the_page_is_full() {
    let own = number(4);
    assert_eq!(
        ValueBuilder::own(own, Some(own), None).map(|_| ()),
        Err(Error::Page(Fault::SelfLink))
    );
    assert_eq!(
        ValueBuilder::own(own, None, Some(own)).map(|_| ()),
        Err(Error::Page(Fault::SelfLink))
    );
    assert_eq!(
        ValueBuilder::shared(own).finish(place(1, 1)),
        Err(Error::Page(Fault::Empty))
    );
    let value = [5u8; 300];
    // In a page of a Merk's own the keys ascend.
    let mut builder = ValueBuilder::own(own, None, None).expect("a page");
    builder
        .push(&Owned::whole(1, b"m", &value).entry())
        .expect("fits");
    for key in [&b"m"[..], b"a", b"", b"lz"] {
        assert_eq!(
            builder.push(&Owned::whole(2, key, &value).entry()),
            Err(Error::Record {
                at: 1,
                fault: Fault::Order
            })
        );
    }
    builder
        .push(&Owned::whole(2, b"ma", &value).entry())
        .expect("fits");
    // No two entries with one identity, in either kind of page.
    assert_eq!(
        builder.push(&Owned::whole(1, b"z", &value).entry()),
        Err(Error::Record {
            at: 2,
            fault: Fault::Duplicate
        })
    );
    let mut shared = ValueBuilder::shared(own);
    shared
        .push(&Owned::whole(1, b"m", &value).entry())
        .expect("fits");
    // A shared page holds several Merks: their keys are in no order.
    shared
        .push(&Owned::whole(2, b"a", &value).entry())
        .expect("fits");
    assert_eq!(
        shared.push(&Owned::whole(2, b"b", &value).entry()),
        Err(Error::Record {
            at: 2,
            fault: Fault::Duplicate
        })
    );
    // Full: thirteen entries of 308 bytes and their directory fit, the
    // fourteenth does not, and the page stays as it was.
    let mut builder = ValueBuilder::shared(own);
    for index in 0..13u8 {
        let entry = Owned::whole(1 + u64::from(index), &[index], &value);
        assert_eq!(entry.entry().encoded_len(), Ok(307));
        builder.push(&entry.entry()).expect("fits");
    }
    assert_eq!(builder.used(), 13 * 309);
    assert_eq!(builder.room(), SHARED_ROOM - 13 * 309 - 2);
    let before = builder.clone().finish(place(1, 1)).expect("a page");
    assert_eq!(
        builder.push(&Owned::whole(99, b"z", &value).entry()),
        Err(Error::PageFull)
    );
    assert_eq!(builder.count(), 13);
    assert_eq!(builder.finish(place(1, 1)).expect("a page"), before);
}

/// A value page made of raw entry bytes with their forms: what a decoder
/// may be handed.
fn raw_page(kind: PageKind, own: PageNumber, here: Place, bodies: &[(&[u8], u16)]) -> Image {
    let header = match kind {
        PageKind::ValueOwn => OWN_HEADER,
        _ => SHARED_HEADER,
    };
    let mut image = [0u8; PAGE_SIZE];
    image[0] = kind.code();
    image[1] = bodies.len() as u8;
    image[2..6].copy_from_slice(&own.encode());
    let mut low = BODY_END;
    for (position, (body, form)) in bodies.iter().enumerate() {
        low -= body.len();
        image[low..low + body.len()].copy_from_slice(body);
        let field = low as u16 | (form << FORM_SHIFT);
        image[header + 2 * position..header + 2 * position + 2]
            .copy_from_slice(&field.to_le_bytes());
    }
    seal(&mut image, here);
    image
}

fn encoded(entry: &Owned) -> Vec<u8> {
    let mut out = vec![0; entry.entry().encoded_len().expect("an entry")];
    entry.entry().write(&mut out);
    out
}

fn fault_of(body: &[u8], form: u16) -> Result<(), Fault> {
    let (own, here) = (number(7), place(1, 1));
    let image = raw_page(PageKind::ValueShared, own, here, &[(body, form)]);
    let page = ValuePage::open(&image, own, here).expect("the page opens");
    match page.entry(0) {
        Ok(Some(_)) => Ok(()),
        Ok(None) => panic!("the page has an entry"),
        Err(Error::Record { at: 0, fault }) => Err(fault),
        Err(error) => panic!("another error: {error}"),
    }
}

#[test]
fn an_entry_that_is_cut_or_changed_is_refused() {
    let mut rng = SplitMix64::new(0xC07);
    let whole = encoded(&Owned::whole(1, b"key", &[9; 200]));
    assert_eq!(fault_of(&whole, 0), Ok(()));
    // Cut inside the identity or the key.
    for cut in 1..ENTRY_HEAD + 3 {
        assert_eq!(fault_of(&whole[..cut], 0), Err(Fault::Cut), "cut at {cut}");
    }
    // Cut inside the value: a value that is too short to lie in a page, or
    // a shorter value.
    for cut in ENTRY_HEAD + 3..ENTRY_HEAD + 3 + INLINE_VALUE_MAX + 1 {
        assert_eq!(fault_of(&whole[..cut], 0), Err(Fault::ValueLength));
    }
    assert_eq!(fault_of(&whole[..whole.len() - 1], 0), Ok(()));
    let mut no_identity = whole.clone();
    no_identity[..5].fill(0);
    assert_eq!(fault_of(&no_identity, 0), Err(Fault::NoIdentity));
    // The same bytes read as a long value are none.
    assert!(fault_of(&whole, 1).is_err());

    let entry = long(&mut rng, 2, b"key".to_vec(), 10_000, 1830);
    let bytes = encoded(&entry);
    assert_eq!(fault_of(&bytes, 1), Ok(()));
    let fixed = ENTRY_HEAD + 3 + LONG_HEAD + 8;
    for cut in 1..fixed {
        assert_eq!(fault_of(&bytes[..cut], 1), Err(Fault::Cut), "cut at {cut}");
    }
    // Cut inside the tail: the list no longer fits the length.
    for cut in fixed..bytes.len() {
        assert_eq!(
            fault_of(&bytes[..cut], 1),
            Err(Fault::LongList),
            "cut at {cut}"
        );
    }
    // Read at another level, or as a whole value, it is no entry.
    assert_eq!(fault_of(&bytes, 2), Err(Fault::LongList));
    assert_eq!(fault_of(&bytes, 3), Err(Fault::LongList));
    // As a whole value its bytes are a value of some length: the form is
    // what says that it is not.
    assert_eq!(fault_of(&bytes, 0), Ok(()));
    let mut no_page = bytes.clone();
    no_page[ENTRY_HEAD + 3 + LONG_HEAD..][..4].fill(0);
    assert_eq!(fault_of(&no_page, 1), Err(Fault::NoPage));
    let mut longer = bytes.clone();
    longer[ENTRY_HEAD + 3] ^= 0x80;
    assert_eq!(fault_of(&longer, 1), Err(Fault::LongList));
}

#[test]
fn a_page_is_refused_at_another_place_under_another_number_or_as_another_kind() {
    let (own, here) = (number(7), place(3, 5));
    let entry = Owned::whole(1, b"k", &[1; 200]);
    for is_own in [true, false] {
        let mut builder = match is_own {
            true => ValueBuilder::own(own, Some(number(8)), None).expect("a page"),
            false => ValueBuilder::shared(own),
        };
        builder.push(&entry.entry()).expect("fits");
        let image = builder.finish(here).expect("a page");
        assert!(ValuePage::open(&image, own, here).is_ok());
        assert!(matches!(
            ValuePage::open(&image, own, place(3, 6)),
            Err(Error::Checksum { .. })
        ));
        assert_eq!(
            ValuePage::open(&image, number(8), here).map(|_| ()),
            Err(Error::WrongNumber {
                found: 7,
                expected: 8
            })
        );
        assert_eq!(
            ValuePage::open(&image[..100], own, here).map(|_| ()),
            Err(Error::PageLength { len: 100 })
        );
        let with = |change: &dyn Fn(&mut Image)| {
            let mut image = image;
            change(&mut image);
            seal(&mut image, here);
            image
        };
        let spine = with(&|image| image[0] = PageKind::Spine.code());
        assert_eq!(
            ValuePage::open(&spine, own, here).map(|_| ()),
            Err(Error::WrongPageKind {
                found: PageKind::Spine,
                expected: PageKind::ValueOwn
            })
        );
        let old = with(&|image| image[0] = 2);
        assert_eq!(
            ValuePage::open(&old, own, here).map(|_| ()),
            Err(Error::OldPageKind { code: 2 })
        );
        let empty = with(&|image| image[1] = 0);
        assert_eq!(
            ValuePage::open(&empty, own, here).map(|_| ()),
            Err(Error::Page(Fault::Empty))
        );
        if is_own {
            for field in [6, 10] {
                let to_itself =
                    with(&|image| image[field..field + 4].copy_from_slice(&own.encode()));
                assert_eq!(
                    ValuePage::open(&to_itself, own, here).map(|_| ()),
                    Err(Error::Page(Fault::SelfLink))
                );
            }
        }
    }
}

#[test]
fn a_directory_that_lies_is_refused() {
    let (own, here) = (number(7), place(1, 1));
    let a = encoded(&Owned::whole(1, b"a", &[1; 200]));
    let b = encoded(&Owned::whole(2, b"b", &[2; 200]));
    let good = raw_page(PageKind::ValueOwn, own, here, &[(&a, 0), (&b, 0)]);
    let page = ValuePage::open(&good, own, here).expect("the page");
    page.check().expect("in its one form");
    let entry = |position: usize| OWN_HEADER + 2 * position;
    let with = |change: &dyn Fn(&mut Image)| {
        let mut image = good;
        change(&mut image);
        seal(&mut image, here);
        image
    };
    let refused = |image: &Image, at: usize, fault: Fault| {
        let page = ValuePage::open(image, own, here).expect("the page opens");
        let error = Error::Record {
            at: at as u8,
            fault,
        };
        assert_eq!(page.entry(at).map(|_| ()), Err(error));
        assert!(page.check().is_err());
        assert!(page.entries().any(|entry| entry.is_err()));
    };
    // An entry that is not in its form is not answered with by its
    // identity either: the form of the second entry says that a value which
    // is whole is long.
    let image = with(&|image| image[entry(1) + 1] |= 1 << (12 - 8));
    let page = ValuePage::open(&image, own, here).expect("the page opens");
    let found = page.find(Identity::new(2).expect("an identity"));
    assert_eq!(found.map(|_| ()), page.entry(1).map(|_| ()));
    assert!(found.is_err());
    // A reserved bit of a directory entry.
    for bit in [14, 15] {
        let image = with(&|image| image[entry(1) + 1] |= 1 << (bit - 8));
        refused(&image, 1, Fault::Reserved);
        let page = ValuePage::open(&image, own, here).expect("the page opens");
        assert_eq!(
            page.find(Identity::new(2).expect("an identity"))
                .map(|_| ()),
            Err(Error::Record {
                at: 1,
                fault: Fault::Reserved
            })
        );
    }
    // Into the header or the directory, and at the checksum.
    for low in [0u16, 5, 13, 17] {
        refused(
            &with(&|image| image[entry(0)..entry(0) + 2].copy_from_slice(&low.to_le_bytes())),
            0,
            Fault::Offset,
        );
    }
    refused(
        &with(&|image| {
            image[entry(0)..entry(0) + 2].copy_from_slice(&(BODY_END as u16).to_le_bytes())
        }),
        0,
        Fault::Offset,
    );
    // The second entry at or behind the first.
    let first = u16_at(&good, entry(0));
    refused(
        &with(&|image| image[entry(1)..entry(1) + 2].copy_from_slice(&first.to_le_bytes())),
        1,
        Fault::Offset,
    );
    refused(
        &with(&|image| image[entry(1)..entry(1) + 2].copy_from_slice(&(first + 9).to_le_bytes())),
        1,
        Fault::Offset,
    );
    // A byte between the directory and the entries.
    let padded = with(&|image| image[entry(2)] = 1);
    let page = ValuePage::open(&padded, own, here).expect("the page opens");
    assert_eq!(page.check(), Err(Error::Page(Fault::Padding)));

    // Keys out of order in a page of a Merk's own; in a shared page they
    // are in no order.
    let swapped = raw_page(PageKind::ValueOwn, own, here, &[(&b, 0), (&a, 0)]);
    let page = ValuePage::open(&swapped, own, here).expect("the page opens");
    assert_eq!(
        page.check(),
        Err(Error::Record {
            at: 1,
            fault: Fault::Order
        })
    );
    let shared = raw_page(PageKind::ValueShared, own, here, &[(&b, 0), (&a, 0)]);
    let page = ValuePage::open(&shared, own, here).expect("the page opens");
    assert_eq!(page.check(), Ok(()));
    // Two entries with one identity.
    let twin = encoded(&Owned::whole(1, b"c", &[3; 200]));
    for kind in [PageKind::ValueOwn, PageKind::ValueShared] {
        let image = raw_page(kind, own, here, &[(&a, 0), (&b, 0), (&twin, 0)]);
        let page = ValuePage::open(&image, own, here).expect("the page opens");
        assert_eq!(
            page.check(),
            Err(Error::Record {
                at: 2,
                fault: Fault::Duplicate
            })
        );
        // A search answers with the first.
        let found = page.find(Identity::MIN).expect("an entry").expect("found");
        assert_eq!((found.0, found.1.key), (0, &b"a"[..]));
    }
}

/// The pages of one Merk as a reader has them: by number, through one
/// view's table.
struct Chain {
    pages: HashMap<u32, Image>,
    here: Place,
}

impl Chain {
    fn new() -> Self {
        Self {
            pages: HashMap::new(),
            here: place(1, 1),
        }
    }

    /// Writes the page `own` with one entry under `key`.
    fn write(&mut self, own: u32, key: &[u8], next: Option<u32>, before: Option<u32>) {
        let mut builder =
            ValueBuilder::own(number(own), next.map(number), before.map(number)).expect("a page");
        builder
            .push(&Owned::whole(u64::from(own), key, &[own as u8; 200]).entry())
            .expect("fits");
        self.pages
            .insert(own, builder.finish(self.here).expect("a page"));
    }

    /// Writes `own` as a page that is no value page of a Merk's own: its
    /// number was given to something else.
    fn write_shared(&mut self, own: u32) {
        let mut builder = ValueBuilder::shared(number(own));
        builder
            .push(&Owned::whole(1, b"other", &[0; 200]).entry())
            .expect("fits");
        self.pages
            .insert(own, builder.finish(self.here).expect("a page"));
    }

    fn page(&self, own: u32) -> Option<ValuePage<'_>> {
        let image = self.pages.get(&own)?;
        ValuePage::open(image, number(own), self.here).ok()
    }

    /// The page before `from` as a reader finds it from the hint: the page
    /// the hint names if its next page is `from`; else, by the next pages
    /// from there, the page whose next page is `from`; else `None`, and
    /// the reader goes through the spine.
    fn before(&self, from: u32) -> Option<u32> {
        let mut at = self.page(from)?.before()?;
        for _ in 0..self.pages.len() {
            let page = self.page(at.get())?;
            if page.is_before(number(from)) {
                return Some(at.get());
            }
            at = page.next()?;
        }
        None
    }
}

#[test]
fn the_page_before_is_a_hint_that_is_held_to_the_next_page() {
    // Three pages of one Merk: 10, 20, 30.
    let mut chain = Chain::new();
    chain.write(10, b"a", Some(20), None);
    chain.write(20, b"m", Some(30), Some(10));
    chain.write(30, b"t", None, Some(20));
    assert_eq!(chain.before(30), Some(20));
    assert_eq!(chain.before(20), Some(10));
    assert_eq!(chain.before(10), None);
    assert!(chain.page(20).expect("a page").is_before(number(30)));
    assert!(!chain.page(10).expect("a page").is_before(number(30)));
}

#[test]
fn after_a_split_the_hint_names_the_lower_half_and_the_next_pages_lead_back() {
    let mut chain = Chain::new();
    chain.write(10, b"a", Some(20), None);
    chain.write(20, b"m", Some(30), Some(10));
    chain.write(30, b"t", None, Some(20));
    // 20 splits: it keeps its number for the lower half, the upper half is
    // the new page 25. Page 30 is not written for it and still names 20.
    chain.write(20, b"m", Some(25), Some(10));
    chain.write(25, b"p", Some(30), Some(20));
    let hinted = chain.page(30).expect("a page").before().expect("a hint");
    assert_eq!(hinted, number(20));
    assert!(!chain.page(20).expect("a page").is_before(number(30)));
    assert_eq!(chain.before(30), Some(25));
    assert_eq!(chain.before(25), Some(20));
}

#[test]
fn after_a_join_the_hint_fails_and_nothing_wrong_is_read() {
    let mut chain = Chain::new();
    chain.write(10, b"a", Some(20), None);
    chain.write(20, b"m", Some(30), Some(10));
    chain.write(30, b"t", None, Some(20));
    // 20 is joined away into the page before it, which is written again;
    // 30 is not, and names a number that no page has.
    chain.write(10, b"a", Some(30), None);
    chain.pages.remove(&20);
    assert_eq!(chain.page(30).expect("a page").before(), Some(number(20)));
    assert_eq!(chain.before(30), None);
    // The page that is before it says so itself.
    assert!(chain.page(10).expect("a page").is_before(number(30)));
}

#[test]
fn where_the_number_is_used_again_the_hint_fails() {
    let mut chain = Chain::new();
    chain.write(10, b"a", Some(30), None);
    chain.write(30, b"t", None, Some(20));
    // The number 20 was given to a shared page.
    chain.write_shared(20);
    assert_eq!(chain.before(30), None);
    // To a page of another Merk's own, whose next page is another.
    chain.write(20, b"x", Some(77), None);
    chain.write(77, b"y", None, Some(20));
    assert_eq!(chain.before(30), None);
    // To a page of another Merk's own with no next page.
    chain.write(20, b"x", None, None);
    assert_eq!(chain.before(30), None);
    // To a page that is no value page at all: it does not open as one.
    let mut other = *chain.pages.get(&10).expect("a page");
    other[0] = PageKind::Spine.code();
    other[2..6].copy_from_slice(&number(20).encode());
    seal(&mut other, chain.here);
    chain.pages.insert(20, other);
    assert!(chain.page(20).is_none());
    assert_eq!(chain.before(30), None);
}

#[test]
fn no_bytes_make_a_reader_panic_and_what_passes_the_check_has_one_form() {
    let mut rng = SplitMix64::new(0xFA23);
    let (mut passed, mut refused) = (0, 0);
    for round in 0..3000 {
        let own = number(1 + below(&mut rng, 50) as u32);
        let here = place(1, 1 + round);
        let is_own = round % 2 == 0;
        let (builder, _) = any_page(&mut rng, own, is_own);
        let mut image = builder.finish(here).expect("a page");
        let header = if is_own { OWN_HEADER } else { SHARED_HEADER };
        let low = header + 2 * usize::from(image[1]);
        for _ in 0..1 + below(&mut rng, 3) {
            let at = match below(&mut rng, 3) {
                0 => below(&mut rng, low as u64) as usize,
                _ => {
                    let start = (header..low)
                        .step_by(2)
                        .map(|entry| usize::from(u16_at(&image, entry) & OFFSET_BITS))
                        .filter(|&offset| offset >= low && offset < BODY_END)
                        .min()
                        .unwrap_or(low);
                    // Mostly the first bytes of an entry, where its fields are.
                    start + below(&mut rng, (BODY_END - start).min(40) as u64) as usize
                }
            };
            image[at] ^= 1 << below(&mut rng, 8);
        }
        seal(&mut image, here);
        let Ok(page) = ValuePage::open(&image, own, here) else {
            refused += 1;
            continue;
        };
        for position in 0..=page.count() {
            let _ = page.entry(position);
        }
        let _ = page.find(Identity::new(1 + below(&mut rng, 100)).expect("an identity"));
        if page.check().is_err() {
            refused += 1;
            continue;
        }
        let mut again = match page.is_own() {
            true => {
                ValueBuilder::own(own, page.next(), page.before()).expect("checked at the open")
            }
            false => ValueBuilder::shared(own),
        };
        for entry in page.entries() {
            again
                .push(&entry.expect("the check passed"))
                .expect("it fitted before");
        }
        assert_eq!(again.finish(here).expect("a page"), image);
        passed += 1;
    }
    assert!(
        passed > 100 && refused > 500,
        "{passed} passed, {refused} refused"
    );
}

#[test]
fn random_entries_never_panic_and_what_reads_writes_back() {
    let mut rng = SplitMix64::new(0x0BAD);
    let mut read = 0;
    for _ in 0..20_000 {
        let len = below(&mut rng, 400) as usize;
        let mut body = rng.bytes(len);
        let form = below(&mut rng, 4) as u16;
        if form != 0 && body.len() > 12 {
            // A count of the list that the entry can hold.
            let key_len = usize::from(body[5]);
            if let Some(count) = body.get_mut(6 + key_len + 4..6 + key_len + 6) {
                count.copy_from_slice(&[below(&mut rng, 3) as u8, 0]);
            }
        }
        let image = raw_page(
            PageKind::ValueShared,
            number(7),
            place(1, 1),
            &[(&body, form)],
        );
        let page = ValuePage::open(&image, number(7), place(1, 1)).expect("the page opens");
        if let Ok(Some(entry)) = page.entry(0) {
            assert_eq!(entry.encoded_len(), Ok(body.len()));
            let mut out = vec![0; body.len()];
            entry.write(&mut out);
            assert_eq!(out, body);
            read += 1;
        }
        let _ = page.check();
    }
    assert!(read > 1000, "{read} random entries were entries");
}

#[test]
fn an_image_that_was_opened_is_taken_again_without_its_checksum() {
    let (own, here) = (number(7), place(1, 5));
    let entry = Owned::whole(1, b"k", &[1; 200]);
    let mut builder = ValueBuilder::own(own, Some(number(8)), None).expect("a page");
    builder.push(&entry.entry()).expect("fits");
    let mut image = builder.finish(here).expect("a page");
    image[BODY_END] ^= 1;
    assert!(ValuePage::open(&image, own, here).is_err());
    let page = ValuePage::from_opened(&image).expect("the page");
    assert_eq!(page.number(), own);
    assert_eq!(page.find(entry.identity), Ok(Some((0, entry.entry()))));
    let mut other = image;
    other[2..6].fill(0);
    assert_eq!(
        ValuePage::from_opened(&other).map(|_| ()),
        Err(Error::Page(Fault::NoPage))
    );
    other = image;
    other[6..10].copy_from_slice(&own.encode());
    assert_eq!(
        ValuePage::from_opened(&other).map(|_| ()),
        Err(Error::Page(Fault::SelfLink))
    );
    let mut rng = SplitMix64::new(0x0BF);
    for round in 0..2000 {
        let mut bytes: Image = rng.bytes(PAGE_SIZE).try_into().expect("a page");
        bytes[0] = [PageKind::ValueOwn, PageKind::ValueShared][round % 2].code();
        let Ok(page) = ValuePage::from_opened(&bytes) else {
            continue;
        };
        for position in 0..=page.count() {
            let _ = page.entry(position);
        }
        let _ = page.find(Identity::MIN);
        let _ = page.check();
        let _ = (page.next(), page.before());
    }
}
