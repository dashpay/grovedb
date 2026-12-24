use super::*;
use crate::{
    test_util::SplitMix64,
    v2::page::{BODY_END, PAGE_SIZE},
};

pub(crate) fn number(raw: u32) -> PageNumber {
    PageNumber::new(raw).expect("a page number")
}

pub(crate) fn slot(index: usize) -> Slot {
    Slot::new(index).expect("a slot")
}

pub(crate) fn place(file: u8, index: u32) -> Place {
    Place::new(file, index).expect("a place")
}

fn at(page: u32, index: usize) -> NodePlace {
    NodePlace::new(number(page), slot(index))
}

#[derive(Debug, Clone)]
pub(crate) struct OwnedLink {
    pub(crate) child: NodePlace,
    pub(crate) heights: Heights,
    pub(crate) key_len: u8,
    pub(crate) hash: Hash,
    pub(crate) aggregate: Vec<u8>,
}

#[derive(Debug, Clone)]
pub(crate) enum OwnedValue {
    Inline(Vec<u8>),
    Outside {
        page: PageNumber,
        len: u32,
        kind: ValueKind,
    },
}

/// A node that owns its bytes, for the tests to make and keep.
#[derive(Debug, Clone)]
pub(crate) struct Owned {
    pub(crate) identity: Identity,
    pub(crate) key: Vec<u8>,
    pub(crate) left: Option<OwnedLink>,
    pub(crate) right: Option<OwnedLink>,
    pub(crate) feature: Vec<u8>,
    pub(crate) value_hash: Option<Hash>,
    pub(crate) hosting: Hosting,
    pub(crate) value: OwnedValue,
}

impl OwnedLink {
    fn link(&self) -> Link<'_> {
        Link {
            child: self.child,
            heights: self.heights,
            key_len: self.key_len,
            hash: &self.hash,
            aggregate: &self.aggregate,
        }
    }
}

impl Owned {
    pub(crate) fn leaf(identity: u64, key: &[u8], value: &[u8]) -> Self {
        Self {
            identity: Identity::new(identity).expect("an identity"),
            key: key.to_vec(),
            left: None,
            right: None,
            feature: SHORT_FEATURE.to_vec(),
            value_hash: Some([0x11; 32]),
            hosting: Hosting::Nothing,
            value: OwnedValue::Inline(value.to_vec()),
        }
    }

    pub(crate) fn node(&self) -> Node<'_> {
        Node {
            identity: self.identity,
            key: &self.key,
            left: self.left.as_ref().map(OwnedLink::link),
            right: self.right.as_ref().map(OwnedLink::link),
            feature: &self.feature,
            value_hash: self.value_hash.as_ref(),
            hosting: self.hosting,
            value: match &self.value {
                OwnedValue::Inline(value) => Value::Inline(value),
                OwnedValue::Outside { page, len, kind } => Value::Outside {
                    page: *page,
                    len: *len,
                    kind: *kind,
                },
            },
        }
    }
}

fn hash(rng: &mut SplitMix64) -> Hash {
    rng.bytes(32).try_into().expect("32 bytes")
}

fn below(rng: &mut SplitMix64, bound: u64) -> u64 {
    rng.next_u64() % bound
}

fn one_in(rng: &mut SplitMix64, n: u64) -> bool {
    below(rng, n) == 0
}

/// A place in the page `own` among `targets`, or in another page.
fn target(rng: &mut SplitMix64, own: PageNumber, targets: &[Slot]) -> NodePlace {
    if !targets.is_empty() && !one_in(rng, 4) {
        return NodePlace::new(own, targets[below(rng, targets.len() as u64) as usize]);
    }
    let mut page = rng.next_u64() as u32 | 1;
    if page == own.get() {
        page += 2;
    }
    NodePlace::new(number(page), slot(below(rng, 255) as usize))
}

fn heights(rng: &mut SplitMix64) -> Heights {
    let left = below(rng, 40) as u8;
    match below(rng, 10) {
        0..=3 => Heights { left, right: left },
        4..=6 => Heights {
            left: left + 1,
            right: left,
        },
        7..=8 => Heights {
            left,
            right: left + 1,
        },
        _ => Heights {
            left: rng.next_u64() as u8,
            right: rng.next_u64() as u8,
        },
    }
}

fn aggregate(rng: &mut SplitMix64, plain: bool) -> Vec<u8> {
    if plain {
        return SHORT_FEATURE.to_vec();
    }
    match below(rng, 8) {
        0 => Vec::new(),
        1 => vec![0],
        2 => rng.bytes(255),
        _ => {
            let len = 1 + below(rng, 27) as usize;
            rng.bytes(len)
        }
    }
}

fn link(rng: &mut SplitMix64, own: PageNumber, targets: &[Slot], plain: bool) -> OwnedLink {
    OwnedLink {
        child: target(rng, own, targets),
        heights: heights(rng),
        key_len: rng.next_u64() as u8,
        hash: hash(rng),
        aggregate: aggregate(rng, plain),
    }
}

fn hosted(rng: &mut SplitMix64, own: PageNumber, targets: &[Slot]) -> HostedMerk {
    HostedMerk {
        tree_type: rng.next_u64() as u8,
        generation: Generation::new((rng.next_u64() >> 24) | 1).expect("a generation"),
        root: (!one_in(rng, 3)).then(|| target(rng, own, targets)),
        unlinked: one_in(rng, 4),
        own_value_pages: one_in(rng, 4),
    }
}

/// A node of any shape the format has. Its links and roots that stay in
/// the page `own` name slots of `targets`.
pub(crate) fn any_node(rng: &mut SplitMix64, own: PageNumber, targets: &[Slot]) -> Owned {
    let plain = !one_in(rng, 3);
    let key_len = match below(rng, 10) {
        0 => 0,
        1 => 255,
        _ => 1 + below(rng, 40) as usize,
    };
    let value = match below(rng, 6) {
        0 => OwnedValue::Outside {
            page: number(rng.next_u64() as u32 | 1),
            len: match below(rng, 4) {
                0 => INLINE_VALUE_MAX as u32 + 1,
                1 => u32::MAX,
                _ => INLINE_VALUE_MAX as u32 + 1 + (rng.next_u64() >> below(rng, 40) >> 32) as u32,
            },
            kind: ValueKind(rng.bytes(KIND_LEN).try_into().expect("the kind")),
        },
        1 => OwnedValue::Inline(Vec::new()),
        2 => OwnedValue::Inline(rng.bytes(INLINE_VALUE_MAX)),
        _ => {
            let len = below(rng, 60) as usize;
            OwnedValue::Inline(rng.bytes(len))
        }
    };
    let inline = matches!(value, OwnedValue::Inline(_));
    Owned {
        identity: Identity::new((rng.next_u64() >> 24) | 1).expect("an identity"),
        key: rng.bytes(key_len),
        left: (!one_in(rng, 3)).then(|| link(rng, own, targets, plain)),
        right: (!one_in(rng, 3)).then(|| link(rng, own, targets, plain)),
        feature: aggregate(rng, plain),
        value_hash: (!inline || !one_in(rng, 3)).then(|| hash(rng)),
        hosting: match below(rng, 8) {
            0 => Hosting::Under,
            1..=2 => {
                let count = 1 + below(rng, MAX_HOSTED as u64) as usize;
                let merks: Vec<_> = (0..count).map(|_| hosted(rng, own, targets)).collect();
                Hosting::Merks(HostedMerks::new(&merks).expect("one to four"))
            }
            _ => Hosting::Nothing,
        },
        value,
    }
}

/// A page of random nodes at random slots, with the nodes by their slots.
/// Every link that stays in the page names another record of it.
pub(crate) fn any_page(
    rng: &mut SplitMix64,
    own: PageNumber,
) -> (SpineBuilder, Vec<(Slot, Owned)>) {
    let wanted = 1 + below(rng, 40) as usize;
    let mut slots = Vec::new();
    let mut next = 0;
    while slots.len() < wanted && next < Slot::PER_PAGE {
        slots.push(slot(next));
        next += 1 + if one_in(rng, 5) {
            below(rng, 6) as usize
        } else {
            0
        };
    }
    let mut builder = SpineBuilder::new(own);
    let mut nodes = Vec::new();
    for (position, &here) in slots.iter().enumerate() {
        let others: Vec<Slot> = slots
            .iter()
            .copied()
            .filter(|&other| other != here)
            .collect();
        let _ = position;
        let node = any_node(rng, own, &others);
        match builder.push(here, &node.node()) {
            Ok(()) => nodes.push((here, node)),
            Err(Error::PageFull) => break,
            Err(error) => panic!("a node of the generator is refused: {error}"),
        }
    }
    (builder, nodes)
}

/// The image of the nodes that were taken, with the slots that hold no
/// record taken out of the links that name them.
fn settle(own: PageNumber, nodes: &mut [(Slot, Owned)]) -> SpineBuilder {
    let used: Vec<Slot> = nodes.iter().map(|(slot, _)| *slot).collect();
    let fix = |place: &mut NodePlace, here: Slot| {
        if place.page() == own && (!used.contains(&place.slot()) || place.slot() == here) {
            let other = used.iter().copied().find(|&other| other != here);
            *place = match other {
                Some(other) => NodePlace::new(own, other),
                None => NodePlace::new(number(own.get() ^ 1 | 2), place.slot()),
            };
        }
    };
    let mut builder = SpineBuilder::new(own);
    for (here, node) in nodes.iter_mut() {
        for link in [&mut node.left, &mut node.right].into_iter().flatten() {
            fix(&mut link.child, *here);
        }
        if let Hosting::Merks(merks) = &mut node.hosting {
            let mut list = merks.as_slice().to_vec();
            for merk in &mut list {
                if let Some(root) = &mut merk.root {
                    fix(root, *here);
                }
            }
            *merks = HostedMerks::new(&list).expect("one to four");
        }
        builder
            .push(*here, &node.node())
            .expect("a link of one byte takes no more room than before");
    }
    builder
}

#[test]
fn a_page_gives_back_every_node_it_was_given() {
    let mut rng = SplitMix64::new(0x5B1E);
    let mut records = 0;
    for round in 0..400 {
        let own = number(1 + below(&mut rng, 1 << 20) as u32);
        let (_, mut nodes) = any_page(&mut rng, own);
        let builder = settle(own, &mut nodes);
        let here = place(1 + (round % 63) as u8, 1 + round);
        let image = builder.finish(here).expect("a page");
        let page = SpinePage::open(&image, own, here).expect("the page at its place");
        assert_eq!(page.number(), own);
        assert_eq!(page.slots(), nodes.last().expect("a record").0.index() + 1);
        page.check()
            .expect("what the builder made is in its one form");
        let mut next = 0;
        for (index, (here, node)) in nodes.iter().enumerate() {
            for free in next..here.index() {
                assert_eq!(page.node(slot(free)), Ok(None), "slot {free} is free");
            }
            next = here.index() + 1;
            assert_eq!(page.node(*here), Ok(Some(node.node())), "record {index}");
        }
        for beyond in next..Slot::PER_PAGE {
            assert_eq!(page.node(slot(beyond)), Ok(None));
        }
        let listed: Vec<_> = page.nodes().collect::<Result<_, _>>().expect("every node");
        assert_eq!(listed.len(), nodes.len());
        for ((listed_slot, listed_node), (here, node)) in listed.iter().zip(&nodes) {
            assert_eq!((listed_slot, listed_node), (here, &node.node()));
        }
        records += nodes.len();
    }
    assert!(records > 4000, "{records} records were read back");
}

#[test]
fn what_was_read_writes_back_to_the_same_bytes() {
    let mut rng = SplitMix64::new(0xB8);
    for round in 0..300 {
        let own = number(1 + below(&mut rng, 1000) as u32);
        let (_, mut nodes) = any_page(&mut rng, own);
        let here = place(2, 1 + round);
        let image = settle(own, &mut nodes).finish(here).expect("a page");
        let page = SpinePage::open(&image, own, here).expect("the page");
        let mut again = SpineBuilder::new(own);
        for entry in page.nodes() {
            let (slot, node) = entry.expect("a node");
            again.push(slot, &node).expect("it fitted before");
        }
        assert_eq!(again.finish(here).expect("a page"), image);
    }
}

#[test]
fn a_record_is_as_long_as_its_fields_say() {
    let own = number(7);
    let mut node = Owned::leaf(1, b"key", b"value");
    // flags, key length, identity, key, value hash, value.
    assert_eq!(node.node().encoded_len(own), Ok(2 + 5 + 3 + 32 + 5));
    node.value_hash = None;
    assert_eq!(node.node().encoded_len(own), Ok(2 + 5 + 3 + 5));
    node.left = Some(OwnedLink {
        child: at(7, 3),
        heights: Heights { left: 2, right: 1 },
        key_len: 9,
        hash: [3; 32],
        aggregate: SHORT_FEATURE.to_vec(),
    });
    // slot, heights, the child's key length, the child's hash.
    assert_eq!(node.node().encoded_len(own), Ok(15 + 1 + 1 + 1 + 32));
    // The same link from another page names the page too.
    assert_eq!(node.node().encoded_len(number(8)), Ok(15 + 5 + 1 + 1 + 32));
    // Heights that differ by more than one take two bytes more.
    node.left.as_mut().expect("a link").heights = Heights { left: 9, right: 1 };
    assert_eq!(node.node().encoded_len(own), Ok(15 + 1 + 3 + 1 + 32));
    node.left.as_mut().expect("a link").heights = Heights { left: 2, right: 1 };
    // A feature that is not the one byte zero brings a length byte for
    // itself and for every aggregate.
    node.feature = vec![3, 200, 1];
    assert_eq!(
        node.node().encoded_len(own),
        Ok(15 + 35 + (1 + 3) + (1 + 1))
    );
    node.feature = SHORT_FEATURE.to_vec();
    // A value outside: page number, length, kind.
    node.value_hash = Some([4; 32]);
    node.value = OwnedValue::Outside {
        page: number(99),
        len: 129,
        kind: ValueKind([0; KIND_LEN]),
    };
    assert_eq!(
        node.node().encoded_len(own),
        Ok(2 + 5 + 3 + 35 + 32 + 4 + 2 + KIND_LEN)
    );
    assert_eq!(node.node().value.len(), 129);
    assert!(!node.node().value.is_empty());
    assert!(Value::Inline(&[]).is_empty());
    // Hosting: one byte, the tree type, the generation, the root's slot.
    node.hosting = Hosting::Merks(
        HostedMerks::new(&[HostedMerk {
            tree_type: 2,
            generation: Generation::MIN,
            root: Some(at(7, 4)),
            unlinked: false,
            own_value_pages: false,
        }])
        .expect("one"),
    );
    assert_eq!(
        node.node().encoded_len(own),
        Ok(2 + 5 + 3 + 35 + 32 + (1 + 1 + 5 + 1) + 4 + 2 + KIND_LEN)
    );
    node.hosting = Hosting::Under;
    assert_eq!(
        node.node().encoded_len(own),
        Ok(2 + 5 + 3 + 35 + 32 + 1 + 4 + 2 + KIND_LEN)
    );
}

#[test]
fn the_bytes_of_a_small_page() {
    // Page 7 at index 9 of file 1: slot 0 holds the node "b" with a left
    // child in slot 2 and a value of two bytes whose hash is not kept; slot
    // 1 is free; slot 2 holds the leaf "a" with a value in page 40.
    let own = number(7);
    let mut parent = Owned::leaf(0x0102, b"b", &[0xAA, 0xBB]);
    parent.value_hash = None;
    parent.left = Some(OwnedLink {
        child: at(7, 2),
        heights: Heights { left: 0, right: 0 },
        key_len: 1,
        hash: [0x33; 32],
        aggregate: SHORT_FEATURE.to_vec(),
    });
    let mut child = Owned::leaf(0x0103, b"a", b"");
    child.value_hash = Some([0x44; 32]);
    child.value = OwnedValue::Outside {
        page: number(40),
        len: 300,
        kind: ValueKind([0; KIND_LEN]),
    };
    let mut builder = SpineBuilder::new(own);
    builder.push(slot(0), &parent.node()).expect("fits");
    builder.push(slot(2), &child.node()).expect("fits");
    assert_eq!(builder.slots(), 3);
    let here = place(1, 9);
    let image = builder.finish(here).expect("a page");

    let mut expected = vec![
        16, // kind: spine
        3,  // three slots
        7, 0, 0, 0, // page 7
    ];
    let parent_bytes: Vec<u8> = [
        &[0b0010_0001u8, 1][..], // left link in this page, value hash not kept; key length 1
        &[2, 1, 0, 0, 0],        // identity 0x0102
        b"b",
        &[2],          // the left child's slot
        &[0],          // its heights: 0 and 0
        &[1],          // its key is one byte long
        &[0x33; 32],   // its hash
        &[0xAA, 0xBB], // the value
    ]
    .concat();
    let child_bytes: Vec<u8> = [
        &[0b0001_0000u8, 1][..], // value outside; key length 1
        &[3, 1, 0, 0, 0],
        b"a",
        &[0x44; 32],    // the value hash
        &[40, 0, 0, 0], // the value's page
        &[0xAC, 0x02],  // its length, 300
        &[0; KIND_LEN], // the element's kind
    ]
    .concat();
    let parent_at = BODY_END - parent_bytes.len();
    let child_at = parent_at - child_bytes.len();
    expected.extend_from_slice(&(parent_at as u16).to_le_bytes());
    expected.extend_from_slice(&[0, 0]);
    expected.extend_from_slice(&(child_at as u16).to_le_bytes());
    expected.resize(child_at, 0);
    expected.extend_from_slice(&child_bytes);
    expected.extend_from_slice(&parent_bytes);
    assert_eq!(expected.len(), BODY_END);
    assert_eq!(image[..BODY_END], expected[..]);
    assert_eq!(
        image[BODY_END..],
        crate::Checksum::of(&[&here.encode(), &expected]).encode()
    );
    assert_eq!(parent_bytes.len(), 45);
    assert_eq!(child_bytes.len(), 48);
}

#[test]
fn heights_have_one_form() {
    for left in 0..=u8::MAX {
        for right in 0..=u8::MAX {
            let heights = Heights { left, right };
            let mut out = [0u8; 3];
            let len = heights.write(&mut out);
            assert_eq!(len, heights.encoded_len());
            let close = left.abs_diff(right) <= 1 && left.max(right) <= 63;
            assert_eq!(len, if close { 1 } else { 3 }, "{left} and {right}");
            let mut fields = Fields::new(&out[..len]);
            assert_eq!(Heights::read(&mut fields), Ok(heights));
            assert!(fields.is_empty());
        }
    }
    // Every first byte either is the heights it writes back to, or is
    // refused; the escape is taken only for a pair that has no short form.
    for byte in 0..=u8::MAX {
        for tail in [[0u8, 0], [5, 5], [5, 4], [64, 64], [9, 200]] {
            let bytes = [byte, tail[0], tail[1]];
            let mut fields = Fields::new(&bytes);
            match Heights::read(&mut fields) {
                Ok(heights) => {
                    let read = 3 - fields.rest().len();
                    let mut out = [0u8; 3];
                    assert_eq!(heights.write(&mut out), read);
                    assert_eq!(out[..read], bytes[..read]);
                }
                Err(fault) => assert_eq!(fault, Fault::Heights),
            }
        }
    }
    assert_eq!(
        Heights::read(&mut Fields::new(&[0b01])),
        Err(Fault::Heights)
    );
    assert_eq!(
        Heights::read(&mut Fields::new(&[0b10])),
        Err(Fault::Heights)
    );
    assert_eq!(
        Heights::read(&mut Fields::new(&[0b111, 9, 1])),
        Err(Fault::Heights)
    );
    assert_eq!(
        Heights::read(&mut Fields::new(&[3, 5, 5])),
        Err(Fault::Heights)
    );
    assert_eq!(Heights::read(&mut Fields::new(&[3, 5])), Err(Fault::Cut));
    assert_eq!(Heights::read(&mut Fields::new(&[])), Err(Fault::Cut));
}

#[test]
fn a_record_always_fits_an_empty_page() {
    let own = number(1);
    let link = || OwnedLink {
        child: at(2, 254),
        heights: Heights {
            left: 200,
            right: 0,
        },
        key_len: 255,
        hash: [1; 32],
        aggregate: vec![7; 255],
    };
    let merk = HostedMerk {
        tree_type: 1,
        generation: Generation::MAX,
        root: Some(at(2, 254)),
        unlinked: true,
        own_value_pages: true,
    };
    let largest = Owned {
        identity: Identity::MAX,
        key: vec![9; 255],
        left: Some(link()),
        right: Some(link()),
        feature: vec![8; 255],
        value_hash: Some([2; 32]),
        hosting: Hosting::Merks(HostedMerks::new(&[merk; MAX_HOSTED]).expect("four")),
        value: OwnedValue::Inline(vec![3; INLINE_VALUE_MAX]),
    };
    let len = largest.node().encoded_len(own).expect("a record");
    assert_eq!(len, 1320);
    assert!(len + SLOT_ENTRY <= ROOM);
    // Three of them fit one page, and the fourth is told that it does not.
    let mut builder = SpineBuilder::new(own);
    for index in 0..3 {
        builder.push(slot(index), &largest.node()).expect("fits");
    }
    assert_eq!(builder.used(), 3 * (len + SLOT_ENTRY));
    assert_eq!(
        builder.room_at(slot(3)),
        Some(ROOM - 3 * (len + SLOT_ENTRY) - SLOT_ENTRY)
    );
    assert_eq!(builder.push(slot(3), &largest.node()), Err(Error::PageFull));
    let here = place(1, 1);
    let image = builder.finish(here).expect("a page");
    let page = SpinePage::open(&image, own, here).expect("the page");
    page.check().expect("in its one form");
    assert_eq!(page.node(slot(2)), Ok(Some(largest.node())));
}

#[test]
fn a_full_page_says_so_and_stays_as_it_was() {
    let mut rng = SplitMix64::new(0xF011);
    let own = number(3);
    let mut builder = SpineBuilder::new(own);
    assert_eq!(builder.number(), own);
    assert_eq!(builder.room_at(slot(0)), Some(ROOM - SLOT_ENTRY));
    let mut taken = Vec::new();
    let mut refused = 0;
    for index in 0..Slot::PER_PAGE {
        let len = below(&mut rng, 120) as usize;
        let node = Owned::leaf(1 + index as u64, &rng.bytes(8), &rng.bytes(len));
        let before = builder.clone();
        match builder.push(slot(index), &node.node()) {
            Ok(()) => taken.push((slot(index), node)),
            Err(error) => {
                assert_eq!(error, Error::PageFull);
                let room = before.room_at(slot(index)).expect("the next slot");
                assert!(node.node().encoded_len(own).expect("a record") > room);
                assert_eq!(builder.used(), before.used());
                assert_eq!(builder.slots(), before.slots());
                refused += 1;
            }
        }
    }
    assert!(refused > 0 && taken.len() > 20);
    let here = place(1, 2);
    let image = builder.finish(here).expect("a page");
    let page = SpinePage::open(&image, own, here).expect("the page");
    page.check().expect("in its one form");
    assert_eq!(page.nodes().count(), taken.len());
    for (here, node) in &taken {
        assert_eq!(page.node(*here), Ok(Some(node.node())));
    }
}

#[test]
fn a_page_holds_255_records_and_no_more() {
    let own = number(5);
    let mut builder = SpineBuilder::new(own);
    for index in 0..Slot::PER_PAGE {
        let mut node = Owned::leaf(1 + index as u64, &[index as u8], b"");
        node.value_hash = None;
        builder
            .push(slot(index), &node.node())
            .expect("eight bytes each");
    }
    assert_eq!(builder.slots(), 255);
    assert_eq!(builder.used(), 255 * (8 + SLOT_ENTRY));
    let here = place(1, 3);
    let image = builder.finish(here).expect("a page");
    let page = SpinePage::open(&image, own, here).expect("the page");
    assert_eq!(page.slots(), 255);
    page.check().expect("in its one form");
    assert_eq!(page.nodes().count(), 255);
}

#[test]
fn the_builder_refuses_what_is_no_record() {
    let own = number(9);
    let fresh = || SpineBuilder::new(own);
    let refused = |node: &Owned, fault| {
        assert_eq!(node.node().encoded_len(own), Err(fault));
        assert_eq!(
            fresh().push(slot(4), &node.node()),
            Err(Error::Record { at: 4, fault })
        );
    };
    let mut node = Owned::leaf(1, &[0; 256], b"");
    refused(&node, Fault::KeyLength);
    node = Owned::leaf(1, b"k", &[0; INLINE_VALUE_MAX + 1]);
    refused(&node, Fault::ValueLength);
    node = Owned::leaf(1, b"k", b"");
    node.value = OwnedValue::Outside {
        page: number(2),
        len: INLINE_VALUE_MAX as u32,
        kind: ValueKind([0; KIND_LEN]),
    };
    refused(&node, Fault::ValueLength);
    node.value = OwnedValue::Outside {
        page: number(2),
        len: INLINE_VALUE_MAX as u32 + 1,
        kind: ValueKind([0; KIND_LEN]),
    };
    node.value_hash = None;
    refused(&node, Fault::ValueHash);
    node = Owned::leaf(1, b"k", b"");
    node.feature = vec![1; 256];
    refused(&node, Fault::Features);
    node = Owned::leaf(1, b"k", b"");
    node.right = Some(OwnedLink {
        child: at(9, 0),
        heights: Heights { left: 0, right: 0 },
        key_len: 1,
        hash: [0; 32],
        aggregate: vec![1; 256],
    });
    refused(&node, Fault::Features);

    // A slot at or below one that was given.
    let leaf = Owned::leaf(1, b"k", b"v");
    let mut builder = fresh();
    builder.push(slot(3), &leaf.node()).expect("fits");
    for index in 0..=3 {
        assert_eq!(builder.room_at(slot(index)), None);
        assert_eq!(
            builder.push(slot(index), &leaf.node()),
            Err(Error::Record {
                at: index as u8,
                fault: Fault::Order
            })
        );
    }
    // A link or a root to the record itself.
    let mut own_link = Owned::leaf(2, b"k", b"v");
    own_link.left = Some(OwnedLink {
        child: at(9, 5),
        heights: Heights { left: 0, right: 0 },
        key_len: 1,
        hash: [0; 32],
        aggregate: SHORT_FEATURE.to_vec(),
    });
    assert_eq!(
        builder.push(slot(5), &own_link.node()),
        Err(Error::Record {
            at: 5,
            fault: Fault::NoRecord
        })
    );
    // A link to a slot of the page that gets no record.
    builder
        .push(slot(6), &own_link.node())
        .expect("slot 5 may still come");
    assert_eq!(
        builder.finish(place(1, 1)),
        Err(Error::Page(Fault::NoRecord))
    );
    assert_eq!(fresh().finish(place(1, 1)), Err(Error::Page(Fault::Empty)));
    assert_eq!(HostedMerks::new(&[]), None);
    assert_eq!(HostedMerks::new(&[HostedMerk::NONE; MAX_HOSTED + 1]), None);
    let two = HostedMerks::new(&[HostedMerk::NONE; 2]).expect("two");
    assert_eq!(format!("{two:?}"), format!("{:?}", [HostedMerk::NONE; 2]));
}

/// A spine page made of raw record bytes, one for each slot, `None` for a
/// free slot: what a decoder may be handed.
fn raw_page(own: PageNumber, here: Place, bodies: &[Option<&[u8]>]) -> Image {
    let mut image = [0u8; PAGE_SIZE];
    image[0] = PageKind::Spine.code();
    image[1] = bodies.len() as u8;
    image[2..6].copy_from_slice(&own.encode());
    let mut low = BODY_END;
    for (index, body) in bodies.iter().enumerate() {
        let Some(body) = body else {
            continue;
        };
        low -= body.len();
        image[low..low + body.len()].copy_from_slice(body);
        image[HEADER + 2 * index..HEADER + 2 * index + 2]
            .copy_from_slice(&(low as u16).to_le_bytes());
    }
    seal(&mut image, here);
    image
}

fn fault_of(body: &[u8]) -> Result<(), Fault> {
    let (own, here) = (number(7), place(1, 1));
    let image = raw_page(own, here, &[Some(body)]);
    let page = SpinePage::open(&image, own, here).expect("the page opens");
    match page.node(slot(0)) {
        Ok(Some(_)) => Ok(()),
        Ok(None) => panic!("the slot holds a record"),
        Err(Error::Record { at: 0, fault }) => Err(fault),
        Err(error) => panic!("another error: {error}"),
    }
}

fn encoded(node: &Owned, own: PageNumber) -> Vec<u8> {
    let mut out = vec![0; node.node().encoded_len(own).expect("a record")];
    node.node().write(own, &mut out);
    out
}

#[test]
fn a_record_that_is_cut_anywhere_is_refused() {
    let mut rng = SplitMix64::new(0xC07);
    let own = number(7);
    let mut cut_inside = 0;
    for _ in 0..300 {
        let node = any_node(&mut rng, own, &[slot(1), slot(2)]);
        let whole = encoded(&node, own);
        assert_eq!(fault_of(&whole), Ok(()));
        let value_at = match &node.value {
            OwnedValue::Inline(value) => whole.len() - value.len(),
            OwnedValue::Outside { .. } => whole.len(),
        };
        for cut in 1..whole.len() {
            match fault_of(&whole[..cut]) {
                // A record whose value is its end reads a shorter value where
                // only the value is cut: the bytes do not say how long it was.
                Ok(()) => assert!(cut >= value_at, "cut at {cut} of {}", whole.len()),
                Err(fault) => {
                    assert_eq!(fault, Fault::Cut, "cut at {cut} of {}", whole.len());
                    cut_inside += 1;
                }
            }
        }
    }
    assert!(cut_inside > 10_000);
    // A record of no byte has no place in a page: its slot names where the
    // record before it begins.
    assert_eq!(fault_of(&[]), Err(Fault::Offset));
}

#[test]
fn each_field_that_is_not_in_its_form_is_refused_by_name() {
    let own = number(7);
    let base = Owned::leaf(1, b"k", b"v");
    let good = encoded(&base, own);
    assert_eq!(fault_of(&good), Ok(()));
    let with = |change: &dyn Fn(&mut Vec<u8>)| {
        let mut bytes = good.clone();
        change(&mut bytes);
        fault_of(&bytes)
    };
    // No identity.
    assert_eq!(with(&|b| b[2..7].fill(0)), Err(Fault::NoIdentity));
    // A link form that is none of the three.
    assert_eq!(with(&|b| b[0] |= 0b11), Err(Fault::LinkForm));
    assert_eq!(with(&|b| b[0] |= 0b11 << 2), Err(Fault::LinkForm));
    // The value hash left out with the value outside.
    assert_eq!(
        with(&|b| b[0] |= VALUE_OUTSIDE | NO_VALUE_HASH),
        Err(Fault::ValueHash)
    );

    let link = |child: NodePlace| OwnedLink {
        child,
        heights: Heights { left: 1, right: 1 },
        key_len: 3,
        hash: [5; 32],
        aggregate: SHORT_FEATURE.to_vec(),
    };
    // A link in the form for another page that names its own page, no page,
    // or no slot.
    let mut away = base.clone();
    away.left = Some(link(at(8, 2)));
    let bytes = encoded(&away, own);
    assert_eq!(bytes[8..13], [8, 0, 0, 0, 2]);
    let mut own_page = bytes.clone();
    own_page[8] = 7;
    assert_eq!(fault_of(&own_page), Err(Fault::OwnPage));
    let mut no_page = bytes.clone();
    no_page[8] = 0;
    assert_eq!(fault_of(&no_page), Err(Fault::NoPage));
    let mut no_slot = bytes.clone();
    no_slot[12] = 255;
    assert_eq!(fault_of(&no_slot), Err(Fault::NoSlot));
    let mut heights = bytes.clone();
    heights[13] = 0b01;
    assert_eq!(fault_of(&heights), Err(Fault::Heights));
    // The same for the right link, which lies behind the left one.
    let mut both = away.clone();
    both.right = Some(link(at(8, 3)));
    let bytes = encoded(&both, own);
    let right_at = 8 + 5 + 1 + 1 + 32;
    assert_eq!(bytes[right_at..right_at + 5], [8, 0, 0, 0, 3]);
    let mut own_page = bytes.clone();
    own_page[right_at] = 7;
    assert_eq!(fault_of(&own_page), Err(Fault::OwnPage));

    // A feature and aggregates written out though they have the short form.
    let mut long_form = Vec::new();
    long_form.extend_from_slice(&[FEATURES, 1, 1, 0, 0, 0, 0]);
    long_form.push(b'k');
    long_form.extend_from_slice(&[1, 0]);
    long_form.extend_from_slice(&[0x11; 32]);
    long_form.push(b'v');
    assert_eq!(fault_of(&long_form), Err(Fault::Features));
    long_form[9] = 1;
    assert_eq!(fault_of(&long_form), Ok(()));

    // A value in the record that is too long.
    let mut long_value = good.clone();
    long_value.extend_from_slice(&[0; INLINE_VALUE_MAX]);
    assert_eq!(fault_of(&long_value), Err(Fault::ValueLength));

    // A value outside: no page, a length that would lie in the record, a
    // length not in its shortest form, bytes behind the kind.
    let mut outside = base.clone();
    outside.value = OwnedValue::Outside {
        page: number(40),
        len: 300,
        kind: ValueKind([1; KIND_LEN]),
    };
    let bytes = encoded(&outside, own);
    let value_at = bytes.len() - 4 - 2 - KIND_LEN;
    assert_eq!(bytes[value_at..value_at + 6], [40, 0, 0, 0, 0xAC, 0x02]);
    let mut no_page = bytes.clone();
    no_page[value_at] = 0;
    assert_eq!(fault_of(&no_page), Err(Fault::NoPage));
    let mut short = bytes.clone();
    short[value_at + 4..value_at + 6].copy_from_slice(&[0x80, 0x01]);
    assert_eq!(fault_of(&short), Err(Fault::ValueLength));
    let mut loose = bytes.clone();
    loose[value_at + 4..value_at + 6].copy_from_slice(&[0x80, 0x00]);
    assert_eq!(fault_of(&loose), Err(Fault::Varint));
    let mut trailing = bytes.clone();
    trailing.push(0);
    assert_eq!(fault_of(&trailing), Err(Fault::Trailing));
}

#[test]
fn a_hosting_byte_that_is_not_in_its_form_is_refused_by_name() {
    let own = number(7);
    let merk = |root: Option<NodePlace>| HostedMerk {
        tree_type: 4,
        generation: Generation::new(77).expect("a generation"),
        root,
        unlinked: false,
        own_value_pages: false,
    };
    let mut host = Owned::leaf(1, b"k", b"v");
    host.hosting =
        Hosting::Merks(HostedMerks::new(&[merk(Some(at(8, 2))), merk(None)]).expect("two"));
    let good = encoded(&host, own);
    assert_eq!(fault_of(&good), Ok(()));
    // The hosting byte lies behind flags, key length, identity, key and
    // value hash.
    let hosting_at = 2 + 5 + 1 + 32;
    assert_eq!(
        good[hosting_at],
        2 | ((MERK_ROOT | MERK_AWAY) << FIRST_SHIFT)
    );
    let with = |change: &dyn Fn(&mut Vec<u8>)| {
        let mut bytes = good.clone();
        change(&mut bytes);
        fault_of(&bytes)
    };
    assert_eq!(with(&|b| b[hosting_at] = 0), Err(Fault::Hosting));
    assert_eq!(with(&|b| b[hosting_at] = 5), Err(Fault::Hosting));
    assert_eq!(with(&|b| b[hosting_at] = 7), Err(Fault::Hosting));
    // Something hangs under an element that is no tree, and a Merk is
    // counted: both cannot be.
    assert_eq!(with(&|b| b[hosting_at] |= HANGS), Err(Fault::Hosting));
    // A flag of the first Merk with no Merk counted.
    assert_eq!(
        with(&|b| b[hosting_at] = MERK_UNLINKED << FIRST_SHIFT),
        Err(Fault::Hosting)
    );
    // The root in another page where there is no root.
    assert_eq!(
        with(&|b| b[hosting_at] = 2 | (MERK_AWAY << FIRST_SHIFT)),
        Err(Fault::HostedFlags)
    );
    // No generation.
    assert_eq!(
        with(&|b| b[hosting_at + 2..hosting_at + 7].fill(0)),
        Err(Fault::NoGeneration)
    );
    // The root's page: its own, or none.
    assert_eq!(with(&|b| b[hosting_at + 7] = 7), Err(Fault::OwnPage));
    assert_eq!(with(&|b| b[hosting_at + 7] = 0), Err(Fault::NoPage));
    assert_eq!(with(&|b| b[hosting_at + 11] = 255), Err(Fault::NoSlot));
    // The second Merk's own flags.
    let second_at = hosting_at + 1 + 1 + 5 + 5;
    assert_eq!(good[second_at], 0);
    assert_eq!(with(&|b| b[second_at] = 1 << 4), Err(Fault::HostedFlags));
    assert_eq!(with(&|b| b[second_at] = MERK_AWAY), Err(Fault::HostedFlags));
    assert_eq!(
        with(&|b| b[second_at + 2..second_at + 7].fill(0)),
        Err(Fault::NoGeneration)
    );

    // The one byte of a node under which something hangs though its element
    // is no tree.
    let mut under = Owned::leaf(1, b"k", b"v");
    under.hosting = Hosting::Under;
    let bytes = encoded(&under, own);
    assert_eq!(bytes[hosting_at], HANGS);
    assert_eq!(
        bytes.len(),
        encoded(&Owned::leaf(1, b"k", b"v"), own).len() + 1
    );
    assert_eq!(fault_of(&bytes), Ok(()));
}

#[test]
fn every_flag_of_a_hosted_merk_comes_back() {
    let own = number(7);
    for bits in 0..16u8 {
        for position in 0..MAX_HOSTED {
            let merk = HostedMerk {
                tree_type: bits,
                generation: Generation::new(1 + u64::from(bits)).expect("a generation"),
                root: match bits & 0b11 {
                    0 => None,
                    1 => Some(at(7, 3)),
                    _ => Some(at(9, 3)),
                },
                unlinked: bits & 4 != 0,
                own_value_pages: bits & 8 != 0,
            };
            let mut merks = vec![HostedMerk::NONE; position];
            merks.push(merk);
            let mut host = Owned::leaf(1, b"k", b"v");
            host.hosting = Hosting::Merks(HostedMerks::new(&merks).expect("one to four"));
            let (here, mut child) = (place(1, 1), Owned::leaf(2, b"c", b""));
            child.value_hash = None;
            let mut builder = SpineBuilder::new(own);
            builder.push(slot(0), &host.node()).expect("fits");
            builder.push(slot(3), &child.node()).expect("fits");
            let image = builder.finish(here).expect("a page");
            let page = SpinePage::open(&image, own, here).expect("the page");
            page.check().expect("in its one form");
            assert_eq!(page.node(slot(0)), Ok(Some(host.node())));
        }
    }
}

#[test]
fn a_page_is_refused_at_another_place_under_another_number_or_as_another_kind() {
    let (own, here) = (number(7), place(1, 5));
    let leaf = Owned::leaf(1, b"k", b"v");
    let mut builder = SpineBuilder::new(own);
    builder.push(slot(0), &leaf.node()).expect("fits");
    let image = builder.finish(here).expect("a page");
    assert!(SpinePage::open(&image, own, here).is_ok());
    assert!(matches!(
        SpinePage::open(&image, own, place(1, 6)),
        Err(Error::Checksum { .. })
    ));
    assert!(matches!(
        SpinePage::open(&image, own, place(2, 5)),
        Err(Error::Checksum { .. })
    ));
    assert_eq!(
        SpinePage::open(&image, number(8), here).map(|_| ()),
        Err(Error::WrongNumber {
            found: 7,
            expected: 8
        })
    );
    assert_eq!(
        SpinePage::open(&image[..PAGE_SIZE - 1], own, here).map(|_| ()),
        Err(Error::PageLength { len: PAGE_SIZE - 1 })
    );
    let mut other = image;
    other[0] = PageKind::ValueShared.code();
    seal(&mut other, here);
    assert_eq!(
        SpinePage::open(&other, own, here).map(|_| ()),
        Err(Error::WrongPageKind {
            found: PageKind::ValueShared,
            expected: PageKind::Spine
        })
    );
    other[0] = 3;
    seal(&mut other, here);
    assert_eq!(
        SpinePage::open(&other, own, here).map(|_| ()),
        Err(Error::OldPageKind { code: 3 })
    );
    let mut empty = image;
    empty[1] = 0;
    seal(&mut empty, here);
    assert_eq!(
        SpinePage::open(&empty, own, here).map(|_| ()),
        Err(Error::Page(Fault::Empty))
    );
    // An image that was torn: the first half of a newer one over an older.
    let mut newer = SpineBuilder::new(own);
    newer
        .push(slot(0), &Owned::leaf(2, b"other", b"value").node())
        .expect("fits");
    let newer = newer.finish(here).expect("a page");
    let mut torn = image;
    torn[..2048].copy_from_slice(&newer[..2048]);
    assert!(matches!(
        SpinePage::open(&torn, own, here),
        Err(Error::Checksum { .. })
    ));
}

#[test]
fn a_directory_that_lies_is_refused() {
    let (own, here) = (number(7), place(1, 1));
    let a = encoded(&Owned::leaf(1, b"a", b"1"), own);
    let b = encoded(&Owned::leaf(2, b"b", b"2"), own);
    let good = raw_page(own, here, &[Some(&a), None, Some(&b)]);
    let page = SpinePage::open(&good, own, here).expect("the page");
    page.check().expect("in its one form");
    let entry = |index: usize| HEADER + 2 * index;
    let with = |change: &dyn Fn(&mut Image)| {
        let mut image = good;
        change(&mut image);
        seal(&mut image, here);
        image
    };
    let offset_fault = |image: &Image, at: usize| {
        let page = SpinePage::open(image, own, here).expect("the page opens");
        assert_eq!(
            page.node(slot(at)).map(|_| ()),
            Err(Error::Record {
                at: at as u8,
                fault: Fault::Offset
            })
        );
        assert!(page.check().is_err());
    };
    // Into the header or the directory.
    for low in [1u16, 5, 6, 11] {
        offset_fault(
            &with(&|image| image[entry(0)..entry(0) + 2].copy_from_slice(&low.to_le_bytes())),
            0,
        );
    }
    // At or behind the checksum.
    for high in [BODY_END as u16, PAGE_SIZE as u16, u16::MAX] {
        offset_fault(
            &with(&|image| image[entry(0)..entry(0) + 2].copy_from_slice(&high.to_le_bytes())),
            0,
        );
    }
    // The second record at or above the first: out of order.
    let first = u16_at(&good, entry(0));
    offset_fault(
        &with(&|image| image[entry(2)..entry(2) + 2].copy_from_slice(&first.to_le_bytes())),
        2,
    );
    offset_fault(
        &with(&|image| image[entry(2)..entry(2) + 2].copy_from_slice(&(first + 1).to_le_bytes())),
        2,
    );
    // A first record that begins behind the checksum is also the end of the
    // second: both are refused.
    let high =
        with(&|image| image[entry(0)..entry(0) + 2].copy_from_slice(&u16::MAX.to_le_bytes()));
    offset_fault(&high, 2);

    // The last slot free.
    let free_last = with(&|image| image[1] = 4);
    let page = SpinePage::open(&free_last, own, here).expect("the page opens");
    assert_eq!(page.node(slot(3)), Ok(None));
    assert_eq!(page.check(), Err(Error::Page(Fault::FreeLastSlot)));
    // A byte between the directory and the records.
    let padding = with(&|image| image[entry(3) + 1] = 1);
    let page = SpinePage::open(&padding, own, here).expect("the page opens");
    assert_eq!(page.check(), Err(Error::Page(Fault::Padding)));
    // A record that is not one, found by the whole check.
    let broken = with(&|image| {
        let at = usize::from(u16_at(image, entry(2)));
        image[at + 2..at + 7].fill(0);
    });
    let page = SpinePage::open(&broken, own, here).expect("the page opens");
    assert_eq!(page.node(slot(0)).map(|node| node.is_some()), Ok(true));
    assert_eq!(
        page.check(),
        Err(Error::Record {
            at: 2,
            fault: Fault::NoIdentity
        })
    );
    assert!(page.nodes().any(|node| node.is_err()));
}

fn linked(identity: u64, key: &[u8], left: Option<NodePlace>, right: Option<NodePlace>) -> Owned {
    let link = |child| OwnedLink {
        child,
        heights: Heights { left: 0, right: 0 },
        key_len: 1,
        hash: [identity as u8; 32],
        aggregate: SHORT_FEATURE.to_vec(),
    };
    let mut node = Owned::leaf(identity, key, b"");
    node.left = left.map(link);
    node.right = right.map(link);
    node
}

#[test]
fn links_inside_a_page_that_name_no_record_are_found_by_the_whole_check() {
    let (own, here) = (number(7), place(1, 1));
    let dangling = encoded(&linked(1, b"m", Some(at(7, 1)), None), own);
    let image = raw_page(own, here, &[Some(&dangling)]);
    let page = SpinePage::open(&image, own, here).expect("the page opens");
    assert_eq!(page.check(), Err(Error::Page(Fault::NoRecord)));
    assert_eq!(
        page.find(slot(0), b"a"),
        Err(Error::Record {
            at: 1,
            fault: Fault::NoRecord
        })
    );
    let to_itself = encoded(&linked(1, b"m", None, Some(at(7, 0))), own);
    let image = raw_page(own, here, &[Some(&to_itself)]);
    let page = SpinePage::open(&image, own, here).expect("the page opens");
    assert_eq!(
        page.check(),
        Err(Error::Record {
            at: 0,
            fault: Fault::NoRecord
        })
    );
    // A hosted root is held to the same.
    let mut host = Owned::leaf(1, b"m", b"");
    host.hosting = Hosting::Merks(
        HostedMerks::new(&[HostedMerk {
            root: Some(at(7, 4)),
            ..HostedMerk::NONE
        }])
        .expect("one"),
    );
    let image = raw_page(own, here, &[Some(&encoded(&host, own))]);
    let page = SpinePage::open(&image, own, here).expect("the page opens");
    assert_eq!(page.check(), Err(Error::Page(Fault::NoRecord)));
}

#[test]
fn a_key_is_found_by_the_links_that_stay_in_the_page() {
    // The Merk  d            with b's left child and f's right child in
    //          / \           other pages.
    //         b   f
    //        .\  / .
    //         c e
    let own = number(7);
    let nodes = [
        (0, linked(1, b"d", Some(at(7, 1)), Some(at(7, 4)))),
        (1, linked(2, b"b", Some(at(30, 9)), Some(at(7, 2)))),
        (2, linked(3, b"c", None, None)),
        (4, linked(4, b"f", Some(at(7, 6)), Some(at(31, 0)))),
        (6, linked(5, b"e", None, None)),
    ];
    let mut builder = SpineBuilder::new(own);
    for (index, node) in &nodes {
        builder.push(slot(*index), &node.node()).expect("fits");
    }
    let here = place(1, 1);
    let image = builder.finish(here).expect("a page");
    let page = SpinePage::open(&image, own, here).expect("the page");
    page.check().expect("in its one form");
    let root = slot(0);
    assert_eq!(page.find(root, b"d"), Ok(Found::Here(slot(0))));
    assert_eq!(page.find(root, b"b"), Ok(Found::Here(slot(1))));
    assert_eq!(page.find(root, b"c"), Ok(Found::Here(slot(2))));
    assert_eq!(page.find(root, b"f"), Ok(Found::Here(slot(4))));
    assert_eq!(page.find(root, b"e"), Ok(Found::Here(slot(6))));
    assert_eq!(page.find(root, b"a"), Ok(Found::Elsewhere(at(30, 9))));
    assert_eq!(page.find(root, b"g"), Ok(Found::Elsewhere(at(31, 0))));
    assert_eq!(page.find(root, b"bb"), Ok(Found::Nowhere(slot(2))));
    assert_eq!(page.find(root, b"cc"), Ok(Found::Nowhere(slot(2))));
    assert_eq!(page.find(root, b"dd"), Ok(Found::Nowhere(slot(6))));
    assert_eq!(page.find(root, b"ee"), Ok(Found::Nowhere(slot(6))));
    // From a record further down.
    assert_eq!(page.find(slot(4), b"e"), Ok(Found::Here(slot(6))));
    assert_eq!(page.find(slot(4), b"a"), Ok(Found::Nowhere(slot(6))));
    // From a slot that holds no record.
    for free in [3, 5, 7, 200] {
        assert_eq!(
            page.find(slot(free), b"d"),
            Err(Error::Record {
                at: free as u8,
                fault: Fault::NoRecord
            })
        );
    }
}

#[test]
fn a_search_ends_in_a_page_whose_links_go_round() {
    let (own, here) = (number(7), place(1, 1));
    let a = encoded(&linked(1, b"m", None, Some(at(7, 1))), own);
    let b = encoded(&linked(2, b"n", None, Some(at(7, 0))), own);
    let image = raw_page(own, here, &[Some(&a), Some(&b)]);
    let page = SpinePage::open(&image, own, here).expect("the page opens");
    assert_eq!(page.find(slot(0), b"z"), Err(Error::Page(Fault::Cycle)));
    assert_eq!(page.find(slot(0), b"m"), Ok(Found::Here(slot(0))));
    // A link form that is none of the three, on the side the search takes.
    let mut bad = encoded(&linked(1, b"m", None, None), own);
    bad[0] |= 0b11 << RIGHT_SHIFT;
    let image = raw_page(own, here, &[Some(&bad)]);
    let page = SpinePage::open(&image, own, here).expect("the page opens");
    assert_eq!(page.find(slot(0), b"a"), Ok(Found::Nowhere(slot(0))));
    assert_eq!(
        page.find(slot(0), b"z"),
        Err(Error::Record {
            at: 0,
            fault: Fault::LinkForm
        })
    );
    // A record that is cut inside its key.
    let image = raw_page(own, here, &[Some(&[0, 9, 1, 0, 0, 0, 0, b'k'])]);
    let page = SpinePage::open(&image, own, here).expect("the page opens");
    assert_eq!(
        page.find(slot(0), b"z"),
        Err(Error::Record {
            at: 0,
            fault: Fault::Cut
        })
    );
}

#[test]
fn a_search_agrees_with_the_keys_in_order() {
    // A Merk of one page, built as a balanced tree over sorted keys: every
    // key is found, and every other key ends at a record with no child on
    // its side.
    let mut rng = SplitMix64::new(0xF1D);
    for _ in 0..50 {
        let own = number(11);
        let count = 1 + below(&mut rng, 40) as usize;
        let mut keys: Vec<Vec<u8>> = (0..count)
            .map(|_| {
                let len = 1 + below(&mut rng, 6) as usize;
                rng.bytes(len)
            })
            .collect();
        keys.sort();
        keys.dedup();
        // Slot of the key at `index`, in the order of a walk from the middle.
        fn build(
            keys: &[Vec<u8>],
            low: usize,
            high: usize,
            own: PageNumber,
            out: &mut Vec<(usize, Owned)>,
        ) -> Option<NodePlace> {
            if low >= high {
                return None;
            }
            let middle = (low + high) / 2;
            let left = build(keys, low, middle, own, out);
            let right = build(keys, middle + 1, high, own, out);
            let mut node = linked(1 + middle as u64, &keys[middle], left, right);
            node.value_hash = None;
            out.push((middle, node));
            Some(NodePlace::new(own, Slot::new(middle).expect("a slot")))
        }
        let mut nodes = Vec::new();
        let root = build(&keys, 0, keys.len(), own, &mut nodes).expect("a key");
        nodes.sort_by_key(|(index, _)| *index);
        let mut builder = SpineBuilder::new(own);
        for (index, node) in &nodes {
            builder.push(slot(*index), &node.node()).expect("fits");
        }
        let here = place(1, 1);
        let image = builder.finish(here).expect("a page");
        let page = SpinePage::open(&image, own, here).expect("the page");
        page.check().expect("in its one form");
        for (index, key) in keys.iter().enumerate() {
            assert_eq!(page.find(root.slot(), key), Ok(Found::Here(slot(index))));
        }
        for _ in 0..100 {
            let len = 1 + below(&mut rng, 6) as usize;
            let key = rng.bytes(len);
            match keys.binary_search(&key) {
                Ok(index) => assert_eq!(page.find(root.slot(), &key), Ok(Found::Here(slot(index)))),
                Err(index) => {
                    let Ok(Found::Nowhere(end)) = page.find(root.slot(), &key) else {
                        panic!("a key the Merk does not hold");
                    };
                    // It ends at one of the two keys beside it.
                    assert!(end.index() + 1 == index || end.index() == index);
                }
            }
        }
    }
}

#[test]
fn no_bytes_make_a_reader_panic_and_what_passes_the_check_has_one_form() {
    let mut rng = SplitMix64::new(0xFA22);
    let (mut passed, mut refused) = (0, 0);
    for round in 0..3000 {
        let own = number(1 + below(&mut rng, 50) as u32);
        let here = place(1, 1 + round);
        let (_, mut nodes) = any_page(&mut rng, own);
        let mut image = settle(own, &mut nodes).finish(here).expect("a page");
        // Damage inside the header, the directory or the records, sealed
        // again so that only the decoder stands between it and a reader.
        let low = usize::from(image[1]) * 2 + HEADER;
        for _ in 0..1 + below(&mut rng, 3) {
            let at = match below(&mut rng, 3) {
                0 => below(&mut rng, low as u64) as usize,
                _ => {
                    // Anywhere from the lowest record the directory still
                    // names to the checksum.
                    let start = (HEADER..low)
                        .step_by(2)
                        .map(|entry| usize::from(u16_at(&image, entry)))
                        .filter(|&offset| offset != 0 && offset < BODY_END)
                        .min()
                        .unwrap_or(low);
                    start + below(&mut rng, (BODY_END - start) as u64) as usize
                }
            };
            image[at] ^= 1 << below(&mut rng, 8);
        }
        seal(&mut image, here);
        let Ok(page) = SpinePage::open(&image, own, here) else {
            refused += 1;
            continue;
        };
        for index in 0..Slot::PER_PAGE {
            let _ = page.node(slot(index));
            let _ = page.find(slot(index), &rng.bytes(3));
        }
        if page.check().is_err() {
            refused += 1;
            continue;
        }
        // In its one form: the same bytes come out of a builder again.
        let mut again = SpineBuilder::new(own);
        for entry in page.nodes() {
            let (slot, node) = entry.expect("the check passed");
            again.push(slot, &node).expect("it fitted before");
        }
        assert_eq!(again.finish(here).expect("a page"), image);
        passed += 1;
    }
    assert!(
        passed > 100 && refused > 1000,
        "{passed} passed, {refused} refused"
    );
}

#[test]
fn random_bytes_are_no_page_and_random_records_never_panic() {
    let mut rng = SplitMix64::new(0x0BAD);
    let (own, here) = (number(7), place(1, 1));
    for _ in 0..200 {
        let bytes = rng.bytes(PAGE_SIZE);
        assert!(matches!(
            SpinePage::open(&bytes, own, here),
            Err(Error::Checksum { .. })
        ));
    }
    let mut read = 0;
    for _ in 0..20_000 {
        let len = below(&mut rng, 200) as usize;
        let mut body = rng.bytes(len);
        if let Some(flags) = body.first_mut() {
            // Most random flag bytes name a link form that does not exist.
            *flags &= !(0b10 | (0b10 << RIGHT_SHIFT));
        }
        let image = raw_page(own, here, &[Some(&body)]);
        let page = SpinePage::open(&image, own, here).expect("the page opens");
        if let Ok(Some(node)) = page.node(slot(0)) {
            // What reads is in its one form: it writes back to its bytes.
            assert_eq!(node.encoded_len(own), Ok(body.len()));
            let mut out = vec![0; body.len()];
            node.write(own, &mut out);
            assert_eq!(out, body);
            read += 1;
        }
        let _ = page.find(slot(0), &body);
        let _ = page.check();
    }
    assert!(read > 50, "{read} random records were records");
}
