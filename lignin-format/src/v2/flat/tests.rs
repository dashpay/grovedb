use std::collections::BTreeMap;

use super::*;
use crate::{
    test_util::SplitMix64,
    v2::spine::tests::{number, place},
};

fn below(rng: &mut SplitMix64, bound: u64) -> u64 {
    rng.next_u64() % bound
}

/// Bytes of any length below `bound`.
fn any_bytes(rng: &mut SplitMix64, bound: u64) -> Vec<u8> {
    let len = below(rng, bound) as usize;
    rng.bytes(len)
}

/// A value of a leaf, owned.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Owned {
    Whole(Vec<u8>),
    Long {
        len: u32,
        level: u8,
        list: Vec<u8>,
        tail: Vec<u8>,
    },
}

impl Owned {
    fn value(&self) -> EntryValue<'_> {
        match self {
            Self::Whole(value) => EntryValue::Whole(value),
            Self::Long {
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
        }
    }

    fn of(value: &EntryValue<'_>) -> Self {
        match *value {
            EntryValue::Whole(value) => Self::Whole(value.to_vec()),
            EntryValue::Long {
                len,
                level,
                list,
                tail,
            } => Self::Long {
                len,
                level,
                list: list.as_bytes().to_vec(),
                tail: tail.to_vec(),
            },
        }
    }

    /// A long value of `len` bytes under a key of `key_len` bytes, with a
    /// tail of `tail` bytes and a list of the numbers from `first` on.
    fn long(key_len: usize, len: u32, tail: usize, first: u32) -> Self {
        let level = list_level(key_len, len);
        let shape = LongShape::of(len, tail, level).expect("a shape");
        let numbers: Vec<PageNumber> = (0..shape.listed(level))
            .map(|i| number(first + i))
            .collect();
        Self::Long {
            len,
            level,
            list: PageList::encode(&numbers),
            tail: vec![0x7A; tail],
        }
    }
}

/// A value for a key of `key_len` bytes: most are short, some empty, some
/// long.
fn any_value(rng: &mut SplitMix64, key_len: usize) -> Owned {
    match below(rng, 12) {
        0 => Owned::Whole(Vec::new()),
        1 => {
            let len = (MAX_ENTRY - SUFFIX_LEN - key_len + 1) as u32 + below(rng, 60_000) as u32;
            Owned::long(
                key_len,
                len,
                below(rng, 40) as usize,
                1 + below(rng, 1000) as u32,
            )
        }
        2 => {
            let len = below(rng, 400) as usize;
            Owned::Whole(rng.bytes(len))
        }
        _ => {
            let len = below(rng, 40) as usize;
            Owned::Whole(rng.bytes(len))
        }
    }
}

/// A prefix and keys that begin with it, ascending, none twice.
fn any_keys(rng: &mut SplitMix64, count: usize) -> (Vec<u8>, Vec<Vec<u8>>) {
    let prefix_len = match below(rng, 4) {
        0 => 0,
        _ => below(rng, 50) as usize,
    };
    let prefix = rng.bytes(prefix_len);
    let mut keys: Vec<Vec<u8>> = (0..count)
        .map(|_| {
            // Few byte values, so that keys share their first bytes and one
            // is the beginning of another.
            let len = below(rng, 12) as usize;
            let suffix: Vec<u8> = (0..len).map(|_| below(rng, 4) as u8).collect();
            [&prefix[..], &suffix].concat()
        })
        .collect();
    keys.sort();
    keys.dedup();
    (prefix, keys)
}

#[test]
fn a_leaf_gives_back_what_it_was_given() {
    let mut rng = SplitMix64::new(0xF1A7);
    let (mut pages, mut entries, mut long, mut full) = (0, 0, 0, 0);
    for round in 0..400 {
        let own = number(1 + below(&mut rng, 5000) as u32);
        let here = place(1 + below(&mut rng, 63) as u8, 1 + round);
        let wanted = 1 + below(&mut rng, 300) as usize;
        let (prefix, keys) = any_keys(&mut rng, wanted);
        let mut builder = FlatLeafBuilder::new(own, &prefix).expect("a builder");
        let mut given: BTreeMap<Vec<u8>, Owned> = BTreeMap::new();
        for key in &keys {
            let value = any_value(&mut rng, key.len());
            let before = (builder.count(), builder.used(), builder.room());
            match builder.push(key, &value.value()) {
                Ok(()) => {
                    assert_eq!(builder.count(), before.0 + 1);
                    given.insert(key.clone(), value);
                }
                Err(Error::PageFull) => {
                    // A leaf that is full is as it was.
                    assert_eq!((builder.count(), builder.used(), builder.room()), before);
                    full += 1;
                    break;
                }
                Err(other) => panic!("{other:?}"),
            }
        }
        if given.is_empty() {
            continue;
        }
        let image = builder.finish(here).expect("a page");
        let leaf = FlatLeaf::open(&image, own, here).expect("the leaf");
        leaf.check().expect("in its one form");
        assert_eq!((leaf.number(), leaf.count()), (own, given.len()));
        assert_eq!(leaf.prefix(), prefix);
        let read: Vec<(Vec<u8>, Owned)> = (leaf.entries())
            .map(|entry| {
                let entry = entry.expect("an entry");
                (
                    [leaf.prefix(), entry.suffix].concat(),
                    Owned::of(&entry.value),
                )
            })
            .collect();
        assert!(read
            .iter()
            .map(|(key, value)| (key, value))
            .eq(given.iter()));
        assert_eq!(leaf.entry(given.len()), Ok(None));
        // Every key is found where it lies, and every other key where it
        // would lie.
        for (position, (key, value)) in given.iter().enumerate() {
            assert_eq!(leaf.search(key), Ok(Ok(position)));
            assert_eq!(
                leaf.get(key).map(|found| found.map(|v| Owned::of(&v))),
                Ok(Some(value.clone()))
            );
            long += usize::from(matches!(value, Owned::Long { .. }));
        }
        for _ in 0..40 {
            let probe = match below(&mut rng, 3) {
                0 => any_bytes(&mut rng, 20),
                1 => {
                    let mut key = keys[below(&mut rng, keys.len() as u64) as usize].clone();
                    key.push(below(&mut rng, 4) as u8);
                    key
                }
                _ => {
                    let key = &keys[below(&mut rng, keys.len() as u64) as usize];
                    key[..below(&mut rng, key.len() as u64 + 1) as usize].to_vec()
                }
            };
            let expected = match given.keys().position(|key| *key >= probe) {
                Some(position) if given.keys().nth(position) == Some(&probe) => Ok(position),
                Some(position) => Err(position),
                None => Err(given.len()),
            };
            assert_eq!(leaf.search(&probe), Ok(expected), "{probe:?}");
            assert_eq!(
                leaf.get(&probe).map(|found| found.is_some()),
                Ok(expected.is_ok())
            );
        }
        // What was read writes back to the same bytes.
        let mut again = FlatLeafBuilder::new(own, leaf.prefix()).expect("a builder");
        for entry in leaf.entries() {
            let entry = entry.expect("an entry");
            again
                .push_suffix(entry.suffix, &entry.value)
                .expect("it fitted before");
        }
        assert_eq!(again.finish(here).expect("a page"), image);
        pages += 1;
        entries += given.len();
    }
    // The fixtures hold what the test is about.
    assert!(
        pages > 300 && entries > 20_000 && long > 500 && full > 50,
        "{pages} {entries} {long} {full}"
    );
}

#[test]
fn a_branch_gives_back_what_it_was_given() {
    let mut rng = SplitMix64::new(0xB2A9);
    let (mut pages, mut full) = (0, 0);
    for round in 0..400 {
        let own = number(1 + below(&mut rng, 5000) as u32);
        let here = place(1 + below(&mut rng, 63) as u8, 1 + round);
        let level = 1 + below(&mut rng, 255) as u8;
        let wanted = 1 + below(&mut rng, 900) as usize;
        let (prefix, keys) = any_keys(&mut rng, wanted);
        let child = |rng: &mut SplitMix64| number(5001 + below(rng, 1 << 20) as u32);
        let first = child(&mut rng);
        let mut builder = FlatBranchBuilder::new(own, level, &prefix, first).expect("a builder");
        let mut given: Vec<(Vec<u8>, PageNumber)> = Vec::new();
        for key in &keys {
            let below_it = child(&mut rng);
            let before = (builder.count(), builder.used(), builder.room());
            match builder.push(key, below_it) {
                Ok(()) => given.push((key.clone(), below_it)),
                Err(Error::PageFull) => {
                    assert_eq!((builder.count(), builder.used(), builder.room()), before);
                    full += 1;
                    break;
                }
                Err(other) => panic!("{other:?}"),
            }
        }
        let image = builder.finish(here).expect("a page");
        let branch = FlatBranch::open(&image, own, here).expect("the branch");
        branch.check().expect("in its one form");
        assert_eq!((branch.number(), branch.level()), (own, level));
        assert_eq!(
            (branch.count(), branch.prefix()),
            (given.len(), &prefix[..])
        );
        assert_eq!(branch.child(0), Ok(Some(first)));
        for (position, (key, below_it)) in given.iter().enumerate() {
            let (suffix, found) = branch
                .separator(position)
                .expect("an entry")
                .expect("there");
            assert_eq!(
                ([branch.prefix(), suffix].concat(), found),
                (key.clone(), *below_it)
            );
            assert_eq!(branch.child(position + 1), Ok(Some(*below_it)));
            // A key belongs under the child behind the last separator that
            // is not above it.
            assert_eq!(branch.child_index(key), Ok(position + 1));
            assert_eq!(branch.child_for(key), Ok(*below_it));
        }
        assert_eq!(branch.separator(given.len()), Ok(None));
        assert_eq!(branch.child(given.len() + 1), Ok(None));
        for _ in 0..40 {
            let probe = match below(&mut rng, 2) {
                0 => any_bytes(&mut rng, 20),
                _ => {
                    let mut key = keys[below(&mut rng, keys.len() as u64) as usize].clone();
                    match below(&mut rng, 2) {
                        0 => key.push(below(&mut rng, 4) as u8),
                        _ => key.truncate(below(&mut rng, key.len() as u64 + 1) as usize),
                    }
                    key
                }
            };
            let index = given.iter().filter(|(key, _)| *key <= probe).count();
            assert_eq!(branch.child_index(&probe), Ok(index), "{probe:?}");
            let expected = match index {
                0 => first,
                index => given[index - 1].1,
            };
            assert_eq!(branch.child_for(&probe), Ok(expected));
        }
        let mut again =
            FlatBranchBuilder::new(own, level, branch.prefix(), first).expect("a builder");
        for position in 0..branch.count() {
            let (suffix, below_it) = branch
                .separator(position)
                .expect("an entry")
                .expect("there");
            again
                .push_suffix(suffix, below_it)
                .expect("it fitted before");
        }
        assert_eq!(again.finish(here).expect("a page"), image);
        pages += 1;
    }
    assert!(pages == 400 && full > 30, "{pages} {full}");
}

/// The image of a flat page from its parts: the bytes before the
/// directory, the directory's fields and the entries, the first one last.
fn raw_page(head: &[u8], directory: &[u16], entries: &[u8], here: Place) -> Image {
    let mut image = [0u8; PAGE_SIZE];
    image[..head.len()].copy_from_slice(head);
    for (index, field) in directory.iter().enumerate() {
        let at = head.len() + 2 * index;
        image[at..at + 2].copy_from_slice(&field.to_le_bytes());
    }
    image[BODY_END - entries.len()..BODY_END].copy_from_slice(entries);
    seal(&mut image, here);
    image
}

#[test]
fn the_bytes_of_a_small_leaf_and_a_small_branch() {
    // Page 9, a leaf with the prefix "user/": "user/alice" with the value
    // "A1", "user/bob" with a value of 70,000 bytes, of which 30 are its
    // tail, and "user/carol" with no value.
    let (own, here) = (number(9), place(1, 9));
    let long = Owned::long(8, 70_000, 30, 100);
    let mut builder = FlatLeafBuilder::new(own, b"user/").expect("a builder");
    builder
        .push(b"user/alice", &EntryValue::Whole(b"A1"))
        .expect("fits");
    builder.push(b"user/bob", &long.value()).expect("fits");
    builder
        .push(b"user/carol", &EntryValue::Whole(b""))
        .expect("fits");
    let image = builder.finish(here).expect("a page");

    let alice = [&[5, 0][..], b"alice", b"A1"].concat();
    // 70,000 bytes less the tail are 18 long pages of 4,085 bytes: the
    // numbers 100 to 117.
    let mut bob = [&[3, 0][..], b"bob"].concat();
    bob.extend_from_slice(&70_000u32.to_le_bytes());
    bob.extend_from_slice(&18u16.to_le_bytes());
    (100u32..118).for_each(|page| bob.extend_from_slice(&page.to_le_bytes()));
    bob.extend_from_slice(&[0x7A; 30]);
    let carol = [&[5, 0][..], b"carol"].concat();
    let alice_at = BODY_END - alice.len();
    let bob_at = alice_at - bob.len();
    let carol_at = bob_at - carol.len();
    let head = [
        &[21, 0][..],  // kind: flat leaf; a zero
        &[3, 0],       // three entries
        &[9, 0, 0, 0], // page 9
        &[5, 0],       // a prefix of five bytes
        b"user/",
    ]
    .concat();
    // The second entry's value is long, with its pages in its list: form 1.
    let directory = [alice_at as u16, bob_at as u16 | 1 << 12, carol_at as u16];
    let expected = raw_page(&head, &directory, &[carol, bob, alice].concat(), here);
    assert_eq!(image[..], expected[..]);
    assert_eq!((alice_at, bob_at, carol_at), (4083, 3970, 3963));

    // Page 3, a branch one above the leaves with the prefix "user/", the
    // first child 7, and two separators: "user/b" with the child 9 and
    // "user/carol" with the child 12.
    let (own, here) = (number(3), place(1, 3));
    let mut builder = FlatBranchBuilder::new(own, 1, b"user/", number(7)).expect("a builder");
    builder.push(b"user/b", number(9)).expect("fits");
    builder.push(b"user/carol", number(12)).expect("fits");
    let image = builder.finish(here).expect("a page");
    let head = [
        &[22, 1][..],  // kind: flat branch; level 1
        &[2, 0],       // two separators
        &[3, 0, 0, 0], // page 3
        &[5, 0],       // a prefix of five bytes
        &[7, 0, 0, 0], // the first child: page 7
        b"user/",
    ]
    .concat();
    let entries = [&b"carol"[..], &[12, 0, 0, 0], b"b", &[9, 0, 0, 0]].concat();
    let expected = raw_page(&head, &[4087, 4078], &entries, here);
    assert_eq!(image[..], expected[..]);
}

#[test]
fn a_page_is_refused_at_another_place_under_another_number_or_as_another_kind() {
    let (own, here) = (number(9), place(1, 9));
    let mut leaf = FlatLeafBuilder::new(own, b"").expect("a builder");
    leaf.push(b"k", &EntryValue::Whole(b"v")).expect("fits");
    let leaf = leaf.finish(here).expect("a page");
    let mut branch = FlatBranchBuilder::new(own, 2, b"", number(7)).expect("a builder");
    branch.push(b"k", number(8)).expect("fits");
    let branch = branch.finish(here).expect("a page");
    for image in [&leaf, &branch] {
        // Another place, or a byte of the page changed.
        for other in [place(1, 10), place(2, 9)] {
            assert!(matches!(
                FlatLeaf::open(image, own, other),
                Err(Error::Checksum { .. })
            ));
            assert!(matches!(
                FlatBranch::open(image, own, other),
                Err(Error::Checksum { .. })
            ));
        }
        let mut torn = *image;
        torn[2000] ^= 1;
        assert!(matches!(
            FlatLeaf::open(&torn, own, here),
            Err(Error::Checksum { .. })
        ));
        assert!(matches!(
            FlatLeaf::open(&image[..4095], own, here),
            Err(Error::PageLength { len: 4095 })
        ));
    }
    // Another number than the one it was asked for by.
    let wrong = Err(Error::WrongNumber {
        found: 9,
        expected: 10,
    });
    assert_eq!(FlatLeaf::open(&leaf, number(10), here).map(|_| ()), wrong);
    assert_eq!(
        FlatBranch::open(&branch, number(10), here).map(|_| ()),
        wrong
    );
    // A leaf is no branch and a branch no leaf; a page of another kind and
    // a page of the store before are neither.
    assert_eq!(
        FlatBranch::open(&leaf, own, here).map(|_| ()),
        Err(Error::WrongPageKind {
            found: PageKind::FlatLeaf,
            expected: PageKind::FlatBranch
        })
    );
    assert_eq!(
        FlatLeaf::open(&branch, own, here).map(|_| ()),
        Err(Error::WrongPageKind {
            found: PageKind::FlatBranch,
            expected: PageKind::FlatLeaf
        })
    );
    let other = |kind: u8| {
        let mut image = leaf;
        image[0] = kind;
        seal(&mut image, here);
        FlatLeaf::open(&image, own, here).map(|_| ())
    };
    assert_eq!(
        other(16),
        Err(Error::WrongPageKind {
            found: PageKind::Spine,
            expected: PageKind::FlatLeaf
        })
    );
    assert_eq!(other(1), Err(Error::OldPageKind { code: 1 }));
    assert_eq!(other(99), Err(Error::UnknownPageKind { code: 99 }));
    // An image that was opened is taken again without its checksum.
    let mut image = leaf;
    image[BODY_END] ^= 1;
    assert!(FlatLeaf::from_opened(&image).is_ok());
}

#[test]
fn a_page_that_is_not_in_its_form_is_refused_by_name() {
    let (own, here) = (number(9), place(1, 9));
    let mut builder = FlatLeafBuilder::new(own, b"pre").expect("a builder");
    builder
        .push(b"pre-a", &EntryValue::Whole(b"one"))
        .expect("fits");
    builder
        .push(b"pre-b", &EntryValue::Whole(b""))
        .expect("fits");
    let good = builder.finish(here).expect("a page");
    let leaf = |change: &dyn Fn(&mut Image)| {
        let mut image = good;
        change(&mut image);
        seal(&mut image, here);
        let leaf = FlatLeaf::open(&image, own, here)?;
        // A search reads what it passes and never more than it must.
        let _ = leaf.search(b"pre-b");
        leaf.check()
    };
    let page = |fault| Err(Error::Page(fault));
    let entry = |at, fault| Err(Error::Entry { at, fault });
    assert_eq!(leaf(&|_| ()), Ok(()));
    // The header: a level in a leaf, no entry, no number, a prefix and a
    // directory that do not lie in the page.
    assert_eq!(leaf(&|i| i[1] = 1), page(Fault::Level));
    assert_eq!(leaf(&|i| i[2] = 0), page(Fault::Empty));
    assert_eq!(leaf(&|i| i[4..8].fill(0)), page(Fault::NoPage));
    assert_eq!(leaf(&|i| i[9] = 0x10), page(Fault::Offset));
    assert_eq!(leaf(&|i| i[3] = 0x10), page(Fault::Offset));
    // The directory lies behind the prefix: at 13 and 15.
    assert_eq!(leaf(&|i| i[14] |= 0x80), entry(0, Fault::Reserved));
    assert_eq!(leaf(&|i| i[14] |= 0x40), entry(0, Fault::Reserved));
    // An entry that begins in the directory, behind the entry before it, or
    // at the checksum.
    assert_eq!(
        leaf(&|i| i[13..15].copy_from_slice(&16u16.to_le_bytes())),
        entry(0, Fault::Offset)
    );
    assert_eq!(
        leaf(&|i| i[13..15].copy_from_slice(&4092u16.to_le_bytes())),
        entry(0, Fault::Offset)
    );
    assert_eq!(
        leaf(&|i| i[15..17].copy_from_slice(&4090u16.to_le_bytes())),
        entry(1, Fault::Offset)
    );
    // A suffix that is longer than its entry, an entry of one byte.
    let first_at = BODY_END - (2 + 2 + 3);
    assert_eq!(leaf(&|i| i[first_at] = 6), entry(0, Fault::Cut));
    assert_eq!(
        leaf(&|i| i[15..17].copy_from_slice(&(first_at as u16 - 1).to_le_bytes())),
        entry(1, Fault::Cut)
    );
    // Keys out of their order, and one twice.
    assert_eq!(leaf(&|i| i[first_at + 3] = b'c'), entry(1, Fault::Order));
    assert_eq!(leaf(&|i| i[first_at + 3] = b'b'), entry(1, Fault::Order));
    // Bytes between the directory and the entries that are not zero.
    assert_eq!(leaf(&|i| i[17] = 1), page(Fault::Padding));
    assert_eq!(leaf(&|i| i[first_at - 5] = 1), page(Fault::Padding));
    // A value in the form of a long one that is none: its list and its
    // length do not agree, or it would lie whole in a leaf.
    assert_eq!(leaf(&|i| i[14] |= 0x10), entry(0, Fault::Cut));

    let long = Owned::long(5, 70_000, 30, 100);
    let mut builder = FlatLeafBuilder::new(own, b"pre").expect("a builder");
    builder.push(b"pre-a", &long.value()).expect("fits");
    let good = builder.finish(here).expect("a page");
    let leaf = |change: &dyn Fn(&mut Image)| {
        let mut image = good;
        change(&mut image);
        seal(&mut image, here);
        FlatLeaf::open(&image, own, here)?.check()
    };
    let value_at = BODY_END - (30 + 18 * 4 + 6);
    assert_eq!(leaf(&|_| ()), Ok(()));
    // The length says another count of pages than the list has.
    assert_eq!(leaf(&|i| i[value_at + 2] = 2), entry(0, Fault::LongList));
    assert_eq!(leaf(&|i| i[value_at + 4] = 17), entry(0, Fault::LongList));
    assert_eq!(leaf(&|i| i[value_at + 4] = 60), entry(0, Fault::Cut));
    // A number of the list that is no page.
    assert_eq!(
        leaf(&|i| i[value_at + 6..value_at + 10].fill(0)),
        entry(0, Fault::NoPage)
    );
    // A length that a leaf holds whole, and a level that the length has
    // not.
    assert_eq!(
        leaf(&|i| i[value_at..value_at + 4].copy_from_slice(&900u32.to_le_bytes())),
        entry(0, Fault::ValueLength)
    );
    assert_eq!(
        leaf(&|i| i[14] = (i[14] & 0x0F) | 0x20),
        entry(0, Fault::LongList)
    );
    // The same bytes read as a whole value are longer than a leaf's entry
    // may be: only by the form does the reader know.
    assert_eq!(leaf(&|i| i[14] &= 0x0F), Ok(()));

    // A branch: no level, a first child that is no page or the branch
    // itself, a child that is, a form in its directory.
    let mut builder = FlatBranchBuilder::new(own, 1, b"pre", number(7)).expect("a builder");
    builder.push(b"pre-b", number(8)).expect("fits");
    builder.push(b"pre-d", number(10)).expect("fits");
    let good = builder.finish(here).expect("a page");
    let branch = |change: &dyn Fn(&mut Image)| {
        let mut image = good;
        change(&mut image);
        seal(&mut image, here);
        let branch = FlatBranch::open(&image, own, here)?;
        let _ = branch.child_for(b"pre-c");
        branch.check()
    };
    assert_eq!(branch(&|_| ()), Ok(()));
    assert_eq!(branch(&|i| i[1] = 0), page(Fault::Level));
    assert_eq!(branch(&|i| i[2] = 0), page(Fault::Empty));
    assert_eq!(branch(&|i| i[10..14].fill(0)), page(Fault::NoPage));
    assert_eq!(branch(&|i| i[10] = 9), page(Fault::SelfLink));
    assert_eq!(branch(&|i| i[BODY_END - 4] = 9), entry(0, Fault::SelfLink));
    assert_eq!(
        branch(&|i| i[BODY_END - 4..BODY_END].fill(0)),
        entry(0, Fault::NoPage)
    );
    assert_eq!(branch(&|i| i[18] |= 0x10), entry(0, Fault::Reserved));
    assert_eq!(branch(&|i| i[BODY_END - 5] = b'd'), entry(1, Fault::Order));
    assert_eq!(branch(&|i| i[BODY_END - 5] = b'e'), entry(1, Fault::Order));
    assert_eq!(branch(&|i| i[21] = 1), page(Fault::Padding));
    // An entry with no room for a child.
    assert_eq!(
        branch(&|i| i[17..19].copy_from_slice(&4090u16.to_le_bytes())),
        entry(0, Fault::Cut)
    );
}

#[test]
fn the_builders_refuse_what_is_no_entry() {
    let own = number(9);
    let entry = |at, fault| Err(Error::Entry { at, fault });
    let mut leaf = FlatLeafBuilder::new(own, b"pre").expect("a builder");
    // A key that does not begin with the prefix.
    assert_eq!(
        leaf.push(b"other", &EntryValue::Whole(b"")),
        entry(0, Fault::Prefix)
    );
    assert_eq!(
        leaf.push(b"pr", &EntryValue::Whole(b"")),
        entry(0, Fault::Prefix)
    );
    leaf.push(b"pre", &EntryValue::Whole(b"the prefix itself is a key"))
        .expect("fits");
    leaf.push(b"pre-b", &EntryValue::Whole(b"")).expect("fits");
    // Keys ascend, and none comes twice.
    assert_eq!(
        leaf.push(b"pre-a", &EntryValue::Whole(b"")),
        entry(2, Fault::Order)
    );
    assert_eq!(
        leaf.push(b"pre-b", &EntryValue::Whole(b"")),
        entry(2, Fault::Order)
    );
    // A key longer than a key may be.
    let long_key = [&b"pre-"[..], &[b'k'; MAX_KEY - 3]].concat();
    assert_eq!(long_key.len(), MAX_KEY + 1);
    assert_eq!(
        leaf.push(&long_key, &EntryValue::Whole(b"")),
        entry(2, Fault::KeyLength)
    );
    leaf.push(&long_key[..MAX_KEY], &EntryValue::Whole(b""))
        .expect("the longest key fits");
    // A whole value that no leaf holds whole, and a long one that a leaf
    // does.
    let key = b"pre-z";
    let most = MAX_ENTRY - SUFFIX_LEN - key.len();
    assert!(is_whole(key.len(), most) && !is_whole(key.len(), most + 1));
    assert_eq!(
        leaf.push(key, &EntryValue::Whole(&vec![1; most + 1])),
        entry(3, Fault::ValueLength)
    );
    let short = Owned::Long {
        len: most as u32,
        level: 0,
        list: PageList::encode(&[number(100)]),
        tail: Vec::new(),
    };
    assert_eq!(leaf.push(key, &short.value()), entry(3, Fault::ValueLength));
    // A long value whose list is not the one its length has, or of another
    // level, or with a field that is no page.
    let good = Owned::long(key.len(), 70_000, 30, 100);
    let Owned::Long {
        len,
        level,
        list,
        tail,
    } = good.clone()
    else {
        panic!("a long value");
    };
    let with = |len: u32, level: u8, list: &[u8], tail: &[u8]| Owned::Long {
        len,
        level,
        list: list.to_vec(),
        tail: tail.to_vec(),
    };
    assert_eq!(
        leaf.push(key, &with(len, level, &list[4..], &tail).value()),
        entry(3, Fault::LongList)
    );
    assert_eq!(
        leaf.push(key, &with(len, 1, &list, &tail).value()),
        entry(3, Fault::LongList)
    );
    assert_eq!(
        leaf.push(key, &with(len, 3, &list, &tail).value()),
        entry(3, Fault::LongList)
    );
    let mut no_page = list.clone();
    no_page[..4].fill(0);
    assert_eq!(
        leaf.push(key, &with(len, level, &no_page, &tail).value()),
        entry(3, Fault::NoPage)
    );
    // A tail of the whole value leaves no byte for a page.
    assert_eq!(
        leaf.push(key, &with(len, level, &[], &vec![0; len as usize]).value()),
        entry(3, Fault::LongList)
    );
    // The good one fits no more behind an entry that leaves it 51 bytes:
    // the leaf is full and as it was.
    leaf.push(b"pre-y", &EntryValue::Whole(&[7; 1950]))
        .expect("fits");
    let before = (leaf.count(), leaf.used(), leaf.room());
    assert_eq!(before, (4, LEAF_ROOM - 53, 51));
    assert_eq!(leaf.push(key, &good.value()), Err(Error::PageFull));
    assert_eq!((leaf.count(), leaf.used(), leaf.room()), before);
    leaf.push(key, &EntryValue::Whole(&[8; 47]))
        .expect("51 bytes");
    assert_eq!(leaf.room(), 0);

    // A page with no entry, a prefix that is longer than a key.
    let empty = FlatLeafBuilder::new(own, b"pre").expect("a builder");
    assert_eq!(
        empty.finish(place(1, 1)).map(|_| ()),
        Err(Error::Page(Fault::Empty))
    );
    assert!(matches!(
        FlatLeafBuilder::new(own, &[0; MAX_KEY + 1]),
        Err(Error::Page(Fault::KeyLength))
    ));
    assert!(FlatLeafBuilder::new(own, &[0; MAX_KEY]).is_ok());

    // A branch: no level, itself as a child, separators out of order.
    let page = |fault| Err(Error::Page(fault));
    let new =
        |level, first: u32| FlatBranchBuilder::new(own, level, b"pre", number(first)).map(|_| ());
    assert_eq!(new(0, 7), page(Fault::Level));
    assert_eq!(new(1, 9), page(Fault::SelfLink));
    let mut branch = FlatBranchBuilder::new(own, 3, b"pre", number(7)).expect("a builder");
    assert_eq!(branch.push(b"other", number(8)), entry(0, Fault::Prefix));
    assert_eq!(branch.push(b"pre-b", own), entry(0, Fault::SelfLink));
    assert_eq!(
        branch.clone().finish(place(1, 1)).map(|_| ()),
        page(Fault::Empty)
    );
    branch.push(b"pre-b", number(8)).expect("fits");
    assert_eq!(branch.push(b"pre-b", number(10)), entry(1, Fault::Order));
    assert_eq!(branch.push(b"pre-a", number(10)), entry(1, Fault::Order));
    assert_eq!(
        branch.push(&long_key, number(10)),
        entry(1, Fault::KeyLength)
    );
    branch.push(b"pre-c", number(10)).expect("fits");
    assert_eq!(
        (branch.count(), branch.used()),
        (2, 3 + 2 * 2 + 2 * (2 + 4))
    );
}

#[test]
fn the_longest_keys_and_entries_fit_as_the_constants_say() {
    assert_eq!(
        (LEAF_ROOM, BRANCH_ROOM, MAX_KEY, MAX_ENTRY),
        (4082, 4078, 2033, 4080)
    );
    let (own, here) = (number(9), place(1, 9));
    // Two separators of the longest key, with no prefix, fill a branch.
    let (low, high) = (vec![1u8; MAX_KEY], vec![2u8; MAX_KEY]);
    let mut branch = FlatBranchBuilder::new(own, 1, b"", number(7)).expect("a builder");
    branch.push(&low, number(8)).expect("fits");
    branch.push(&high, number(10)).expect("fits");
    assert_eq!(branch.room(), 0);
    assert_eq!(branch.push(&[3], number(11)), Err(Error::PageFull));
    let image = branch.finish(here).expect("a page");
    let read = FlatBranch::open(&image, own, here).expect("the branch");
    read.check().expect("in its one form");
    assert_eq!(read.child_for(&high), Ok(number(10)));
    // The longest whole entry fills a leaf alone, with or without a prefix.
    for prefix_len in [0, 1, 100, MAX_KEY] {
        let key = vec![5u8; MAX_KEY];
        let value = vec![6u8; MAX_ENTRY - SUFFIX_LEN - key.len()];
        let mut leaf = FlatLeafBuilder::new(own, &key[..prefix_len]).expect("a builder");
        leaf.push(&key, &EntryValue::Whole(&value)).expect("fits");
        // What the prefix takes, the suffix gives: the leaf is full.
        assert_eq!((leaf.used(), leaf.room()), (LEAF_ROOM, 0));
        let image = leaf.finish(here).expect("a page");
        let read = FlatLeaf::open(&image, own, here).expect("the leaf");
        read.check().expect("in its one form");
        assert_eq!(read.get(&key), Ok(Some(EntryValue::Whole(&value))));
    }
    // One byte more is a long value: a list of its pages and a tail.
    let key = [5u8; 40];
    let most = MAX_ENTRY - SUFFIX_LEN - key.len();
    for len in [
        most + 1,
        LONG_ROOM,
        LONG_ROOM + 1,
        1 << 20,
        u32::MAX as usize,
    ] {
        let level = list_level(key.len(), len as u32);
        // The list fits its entry at that level and at no lower one.
        let room = (MAX_ENTRY - SUFFIX_LEN - key.len() - LONG_HEAD) / 4;
        let pages = len.div_ceil(LONG_ROOM);
        let listed = [
            pages,
            pages.div_ceil(INDEX_ENTRIES),
            pages.div_ceil(INDEX_ENTRIES * INDEX_ENTRIES),
        ];
        assert!(listed[usize::from(level)] <= room, "{len}");
        assert!(level == 0 || listed[usize::from(level) - 1] > room, "{len}");
        let long = Owned::long(key.len(), len as u32, 0, 100);
        let mut leaf = FlatLeafBuilder::new(own, b"").expect("a builder");
        leaf.push(&key, &long.value()).expect("fits");
        let image = leaf.finish(here).expect("a page");
        let read = FlatLeaf::open(&image, own, here).expect("the leaf");
        read.check().expect("in its one form");
        assert_eq!(
            read.get(&key)
                .map(|value| value.map(|v| (v.len(), Owned::of(&v)))),
            Ok(Some((len, long)))
        );
    }
    // Behind a key of 40 bytes an entry has room for 1,008 numbers.
    assert_eq!(list_level(40, (LONG_ROOM * 1008) as u32), 0);
    assert_eq!(list_level(40, (LONG_ROOM * 1008 + 1) as u32), 1);
    assert_eq!(list_level(MAX_KEY, u32::MAX), 2);
}

#[test]
fn the_keys_of_flat_records_are_in_the_order_of_column_prefix_generation_and_key() {
    let mut rng = SplitMix64::new(0x4A3E);
    let generation = |raw: u64| Generation::new(raw).expect("a generation");
    let mut names: Vec<(u8, [u8; 32], u64, Vec<u8>)> = (0..2000)
        .map(|_| {
            let mut prefix = [0u8; 32];
            prefix[31] = below(&mut rng, 3) as u8;
            let raw = match below(&mut rng, 3) {
                0 => 1 + below(&mut rng, 3),
                1 => 255 + below(&mut rng, 3),
                _ => (1 << 40) - 1 - below(&mut rng, 3),
            };
            let key = any_bytes(&mut rng, 3);
            (below(&mut rng, 3) as u8, prefix, raw, key)
        })
        .collect();
    let key_of = |(column, prefix, raw, key): &(u8, [u8; 32], u64, Vec<u8>)| {
        [&name_head(*column, prefix, generation(*raw))[..], key].concat()
    };
    let mut keys: Vec<Vec<u8>> = names.iter().map(key_of).collect();
    names.sort();
    keys.sort();
    assert!(names.iter().map(key_of).eq(keys.iter().cloned()));
    for (name, key) in names.iter().zip(&keys) {
        let (column, prefix, found, own) = split_name(key).expect("a name");
        assert_eq!(
            (column, *prefix, found.get(), own),
            (name.0, name.1, name.2, &name.3[..])
        );
    }
    // The head: the column, the prefix, the generation with its highest
    // byte first.
    let head = name_head(2, &[7; 32], generation(0x0001_0203_0405));
    assert_eq!(head[0], 2);
    assert_eq!(head[1..33], [7; 32]);
    assert_eq!(head[33..], [1, 2, 3, 4, 5]);
    assert_eq!(NAME_HEAD, 38);
    // A key that is no name: too short, or with no generation.
    assert_eq!(split_name(&head[..37]), None);
    assert_eq!(split_name(&[0; 38]), None);
    assert!(split_name(&head).is_some_and(|name| name.3.is_empty()));
}

#[test]
fn a_separator_divides_the_keys_it_stands_between() {
    let mut rng = SplitMix64::new(0x5E9);
    for _ in 0..20_000 {
        let key = |rng: &mut SplitMix64| -> Vec<u8> {
            (0..below(rng, 6)).map(|_| below(rng, 3) as u8).collect()
        };
        let (a, b) = (key(&mut rng), key(&mut rng));
        let common = common_prefix_len(&a, &b);
        assert_eq!(a[..common], b[..common]);
        assert!(a.get(common) != b.get(common) || common == a.len().max(b.len()));
        if a >= b {
            continue;
        }
        // Above the left key and not above the right one, and no longer
        // than it needs to be.
        let separator = shortest_separator(&a, &b);
        assert!(a.as_slice() < separator && separator <= b.as_slice());
        assert!(separator.len() <= common + 1);
        assert!(b.starts_with(separator));
    }
}

#[test]
fn no_bytes_make_a_reader_panic_and_what_passes_the_check_has_one_form() {
    let mut rng = SplitMix64::new(0xBADF);
    let (own, here) = (number(9), place(1, 9));
    let (mut opened, mut checked) = (0, 0);
    for round in 0..3000 {
        // A page that was built, with bytes changed.
        let wanted = 1 + below(&mut rng, 40) as usize;
        let (prefix, keys) = any_keys(&mut rng, wanted);
        let leaf = round % 2 == 0;
        let mut image = if leaf {
            let mut builder = FlatLeafBuilder::new(own, &prefix).expect("a builder");
            for key in &keys {
                let value = any_value(&mut rng, key.len());
                if builder.push(key, &value.value()).is_err() {
                    break;
                }
            }
            builder.finish(here).expect("a page")
        } else {
            let mut builder =
                FlatBranchBuilder::new(own, 1, &prefix, number(7)).expect("a builder");
            for key in &keys {
                builder
                    .push(key, number(100 + below(&mut rng, 100) as u32))
                    .expect("fits");
            }
            builder.finish(here).expect("a page")
        };
        for _ in 0..below(&mut rng, 4) {
            // Mostly where the page holds something.
            let at = match below(&mut rng, 3) {
                0 => below(&mut rng, 80) as usize,
                1 => BODY_END - 1 - below(&mut rng, 300) as usize,
                _ => below(&mut rng, BODY_END as u64) as usize,
            };
            image[at] = match below(&mut rng, 2) {
                0 => rng.next_u64() as u8,
                _ => image[at] ^ (1 << below(&mut rng, 8)),
            };
        }
        seal(&mut image, here);
        let probe = any_bytes(&mut rng, 12);
        if let Ok(page) = FlatLeaf::open(&image, own, here) {
            opened += 1;
            let _ = page.search(&probe);
            let _ = page.get(&probe);
            let _ = page.entries().count();
            if page.check().is_ok() {
                // In its one form: what it holds writes the same bytes.
                let mut again = FlatLeafBuilder::new(own, page.prefix()).expect("a builder");
                for entry in page.entries() {
                    let entry = entry.expect("the check read it");
                    again
                        .push_suffix(entry.suffix, &entry.value)
                        .expect("it lay in a page");
                }
                assert_eq!(again.finish(here).expect("a page"), image, "round {round}");
                checked += 1;
            }
        }
        if let Ok(page) = FlatBranch::open(&image, own, here) {
            opened += 1;
            let _ = page.child_for(&probe);
            let _ = page.child_index(&probe);
            if page.check().is_ok() {
                let first = page.child(0).expect("a child").expect("the first");
                let mut again = FlatBranchBuilder::new(own, page.level(), page.prefix(), first)
                    .expect("a builder");
                for position in 0..page.count() {
                    let (suffix, child) = page.separator(position).expect("read").expect("there");
                    again.push_suffix(suffix, child).expect("it lay in a page");
                }
                assert_eq!(again.finish(here).expect("a page"), image, "round {round}");
                checked += 1;
            }
        }
    }
    assert!(opened > 2500 && checked > 800, "{opened} {checked}");
    // Any bytes behind a header of a flat page.
    for round in 0..2000 {
        let mut image: Image = rng.bytes(PAGE_SIZE).try_into().expect("a page");
        image[0] = 21 + (round % 2) as u8;
        image[1] = (round % 2) as u8;
        image[2..4].copy_from_slice(&(1 + below(&mut rng, 20) as u16).to_le_bytes());
        image[8..10].copy_from_slice(&(below(&mut rng, 30) as u16).to_le_bytes());
        seal(&mut image, here);
        let probe = any_bytes(&mut rng, 12);
        if let Ok(page) = FlatLeaf::from_opened(&image) {
            let _ = (page.search(&probe), page.check(), page.entries().count());
        }
        if let Ok(page) = FlatBranch::from_opened(&image) {
            let _ = (page.child_for(&probe), page.check());
        }
    }
}

#[test]
fn a_long_value_whose_tail_makes_its_entry_longer_than_a_leaf_holds_is_refused() {
    let mut leaf = FlatLeafBuilder::new(number(9), b"").expect("a builder");
    // A value of 10,000 bytes under a key of one byte: two long pages and
    // a tail. With a tail of 4,070 bytes the entry has 2 + 1 + 6 + 8 +
    // 4,070 = 4,087 bytes, seven more than the longest entry.
    let long = Owned::long(1, 10_000, 4_070, 100);
    assert_eq!(
        leaf.push(b"k", &long.value()),
        Err(Error::Entry {
            at: 0,
            fault: Fault::ValueLength
        })
    );
    assert_eq!(leaf.count(), 0);
    // With seven bytes less it is the longest entry, and fills the leaf.
    let long = Owned::long(1, 10_000, 4_063, 100);
    assert_eq!(leaf.push(b"k", &long.value()), Ok(()));
    assert_eq!(leaf.room(), 0);
}
