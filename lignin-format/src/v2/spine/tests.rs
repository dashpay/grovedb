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
    pub(crate) hosting: OwnedHosting,
    pub(crate) value: OwnedValue,
}

#[derive(Debug, Clone)]
pub(crate) enum OwnedHosting {
    Nothing,
    Under,
    Merks(Vec<HostedMerk>),
}

/// A hosted Merk with nothing set.
const NO_MERK: HostedMerk = HostedMerk {
    tree_type: 0,
    generation: Generation::MIN,
    root: None,
    unlinked: false,
    own_value_pages: false,
};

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
            hosting: OwnedHosting::Nothing,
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
            hosting: match &self.hosting {
                OwnedHosting::Nothing => Hosting::Nothing,
                OwnedHosting::Under => Hosting::Under,
                OwnedHosting::Merks(merks) => {
                    Hosting::Merks(HostedMerks::new(merks).expect("one to four"))
                }
            },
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
            0 => OwnedHosting::Under,
            1..=2 => {
                let count = 1 + below(rng, MAX_HOSTED as u64) as usize;
                OwnedHosting::Merks((0..count).map(|_| hosted(rng, own, targets)).collect())
            }
            _ => OwnedHosting::Nothing,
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
        if let OwnedHosting::Merks(merks) = &mut node.hosting {
            for merk in merks {
                if let Some(root) = &mut merk.root {
                    fix(root, *here);
                }
            }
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
fn the_records_of_a_page_go_into_another_image_of_it_in_runs_by_their_bytes() {
    let mut rng = SplitMix64::new(0xC0B1);
    let (mut copied, mut runs, mut gaps, mut elsewhere) = (0, 0, 0, 0);
    for round in 0..300 {
        let own = number(1 + below(&mut rng, 1000) as u32);
        let (_, mut nodes) = any_page(&mut rng, own);
        let here = place(2, 1 + round);
        let image = settle(own, &mut nodes).finish(here).expect("a page");
        let page = SpinePage::open(&image, own, here).expect("the page");
        let held: Vec<(Slot, Node<'_>)> = page.nodes().map(|node| node.expect("a node")).collect();
        // The records in runs of any length, by their bytes or each as
        // its node: the image is the one that the nodes gave, wherever
        // it will lie.
        for _ in 0..3 {
            let there = place(3, 7 + round);
            let mut again = SpineBuilder::new(own);
            let mut given = SpineBuilder::new(own);
            let mut at = 0;
            while at < held.len() {
                let end = (at + below(&mut rng, 9) as usize).min(held.len() - 1);
                let (first, last) = (held[at].0, held[end].0);
                if one_in(&mut rng, 4) {
                    for (slot, node) in &held[at..=end] {
                        again.push(*slot, node).expect("it fitted before");
                    }
                } else {
                    again
                        .push_records(&page, first, last)
                        .expect("they fitted before");
                    copied += end + 1 - at;
                    runs += 1;
                    gaps += usize::from(last.index() - first.index() > end - at);
                }
                for (slot, node) in &held[at..=end] {
                    given.push(*slot, node).expect("it fitted before");
                }
                assert_eq!((again.slots(), again.used()), (given.slots(), given.used()));
                at = end + 1;
            }
            assert_eq!(again.finish(there), given.finish(there));
        }
        // A run behind a record of another length lies elsewhere than it
        // lay in its page: each of its slots is told where its record
        // lies now.
        if held.len() >= 2 {
            let (first, node) = held[0];
            let other = Owned::leaf(77, b"another record", &[3; 9]);
            let (behind, last) = (held[1].0, held[held.len() - 1].0);
            let mut again = SpineBuilder::new(own);
            let mut given = SpineBuilder::new(own);
            again.push(first, &other.node()).expect("a leaf");
            given.push(first, &other.node()).expect("a leaf");
            let fits = (held[1..].iter()).try_for_each(|(slot, node)| given.push(*slot, node));
            match fits {
                Ok(()) => {
                    again
                        .push_records(&page, behind, last)
                        .expect("as much room as the nodes took");
                    let there = place(3, 9 + round);
                    assert_eq!(again.finish(there), given.finish(there));
                    let moved = other.node().encoded_len(own) != node.encoded_len(own);
                    elsewhere += usize::from(moved);
                }
                Err(error) => {
                    assert_eq!(error, Error::PageFull);
                    assert_eq!(
                        again.push_records(&page, behind, last),
                        Err(Error::PageFull)
                    );
                }
            }
        }
        // An image of a page with another number holds no record of this
        // one.
        let (first, last) = (held[0].0, held[held.len() - 1].0);
        let other = number(own.get() + 1);
        let mut builder = SpineBuilder::new(other);
        assert_eq!(
            builder.push_records(&page, first, last),
            Err(Error::WrongNumber {
                found: own.get(),
                expected: other.get()
            })
        );
        assert_eq!((builder.slots(), builder.used()), (0, 0));
        // A slot is given once, above those given before, and the last
        // of a run is not below its first.
        let mut builder = SpineBuilder::new(own);
        builder.push_records(&page, first, first).expect("a record");
        let before = builder.clone();
        for (from, to) in [(first, first), (first, last), (last, first)] {
            assert!(matches!(
                builder.push_records(&page, from, to),
                Err(Error::Record {
                    fault: Fault::Order,
                    ..
                })
            ));
            assert_eq!(builder.image, before.image);
            assert_eq!(
                (builder.slots(), builder.used()),
                (before.slots(), before.used())
            );
        }
        // A run begins and ends with a slot that holds a record.
        let free = (first.index()..Slot::PER_PAGE)
            .filter_map(Slot::new)
            .find(|slot| held.iter().all(|(used, _)| used != slot))
            .expect("a free slot");
        let mut builder = SpineBuilder::new(own);
        for (from, to) in [(free, free), (first, free)] {
            assert!(matches!(
                builder.push_records(&page, from, to),
                Err(Error::Record {
                    fault: Fault::NoRecord,
                    ..
                })
            ));
        }
        assert_eq!((builder.slots(), builder.used()), (0, 0));
    }
    assert!(
        copied > 4000 && runs > 500 && gaps > 50 && elsewhere > 200,
        "{copied} {runs} {gaps} {elsewhere}"
    );

    // A page that has no room for a run stays as it was.
    let own = number(7);
    let here = place(1, 9);
    let wide = Owned::leaf(1, b"a", &[7; INLINE_VALUE_MAX]);
    let mut full = SpineBuilder::new(own);
    let mut count = 0;
    while full.push(slot(count), &wide.node()).is_ok() {
        count += 1;
    }
    let image = full.finish(here).expect("a page");
    let page = SpinePage::open(&image, own, here).expect("the page");
    // The first record of this image is longer than the page's by more
    // than a record of the page: the page's other records have no room
    // behind it, and all but two of them have.
    let wider = Owned::leaf(1, &[b'a'; 255], &[7; INLINE_VALUE_MAX]);
    let mut builder = SpineBuilder::new(own);
    builder.push(slot(0), &wider.node()).expect("a record");
    let before = builder.clone();
    assert_eq!(
        builder.push_records(&page, slot(1), slot(count - 1)),
        Err(Error::PageFull)
    );
    assert_eq!(builder.image, before.image);
    assert_eq!(
        (builder.slots(), builder.used()),
        (before.slots(), before.used())
    );
    builder
        .push_records(&page, slot(1), slot(count - 3))
        .expect("two records less fit");

    // A record that names a slot of its page. A debug build reads the
    // slots that the records of a run name: the page is refused where
    // such a slot was given no record, as for a node that is put. A
    // release build does not look at the records.
    let (first, second) = (slot(0), slot(1));
    let hash = [9; 32];
    let child = Link {
        child: NodePlace::new(own, first),
        heights: Heights { left: 0, right: 0 },
        key_len: 1,
        hash: &hash,
        aggregate: SHORT_FEATURE,
    };
    let leaf = Node {
        identity: Identity::new(1).expect("an identity"),
        key: b"a",
        left: None,
        right: None,
        feature: SHORT_FEATURE,
        value_hash: None,
        hosting: Hosting::Nothing,
        value: Value::Inline(b"v"),
    };
    let mut builder = SpineBuilder::new(own);
    builder.push(first, &leaf).expect("a leaf");
    let above = Node {
        identity: Identity::new(2).expect("an identity"),
        key: b"b",
        left: Some(child),
        ..leaf
    };
    builder.push(second, &above).expect("a node above it");
    let image = builder.finish(here).expect("a page");
    let page = SpinePage::open(&image, own, here).expect("the page");
    let mut alone = SpineBuilder::new(own);
    alone
        .push_records(&page, second, second)
        .expect("the record");
    match cfg!(debug_assertions) {
        true => assert_eq!(alone.finish(here), Err(Error::Page(Fault::NoRecord))),
        false => assert!(alone.finish(here).is_ok()),
    }
}

#[test]
fn a_record_goes_into_an_image_by_its_bytes_with_other_places_and_hashes() {
    let mut rng = SplitMix64::new(0x9A7C);
    let (mut patched, mut nearer, mut farther, mut hashed, mut hosting) = (0, 0, 0, 0, 0);
    for round in 0..300 {
        let was = number(1 + below(&mut rng, 1000) as u32);
        let (_, mut nodes) = any_page(&mut rng, was);
        let here = place(2, 1 + round);
        let image = settle(was, &mut nodes).finish(here).expect("a page");
        let page = SpinePage::open(&image, was, here).expect("the page");
        for entry in page.nodes() {
            let (slot_was, node) = entry.expect("a node");
            let record = page.record(slot_was).expect("a slot").expect("a record");
            // The places that the record names, read in one pass, are
            // those that its node has.
            let mut names = [None; 2 + MAX_HOSTED];
            names[0] = node.left.map(|link| link.child);
            names[1] = node.right.map(|link| link.child);
            if let Hosting::Merks(held) = node.hosting {
                for (position, merk) in held.iter().enumerate() {
                    names[2 + position] = merk.root;
                }
            }
            assert_eq!(record.places(), Ok(names), "{node:?}");
            // The page that the record goes into, which may be its own,
            // its slot there, and for each record that it names a place:
            // in that page or in another.
            let own = match one_in(&mut rng, 2) {
                true => was,
                false => number(2000 + below(&mut rng, 1000) as u32),
            };
            let at = slot(below(&mut rng, 200) as usize);
            let anywhere = |rng: &mut SplitMix64| match one_in(rng, 2) {
                true => {
                    let other = (at.index() + 1 + below(rng, 250) as usize) % Slot::PER_PAGE;
                    NodePlace::new(own, slot(other))
                }
                false => NodePlace::new(
                    number(4000 + below(rng, 1000) as u32),
                    slot(below(rng, 255) as usize),
                ),
            };
            let hashes: [Hash; 3] = [hash(&mut rng), hash(&mut rng), hash(&mut rng)];
            let mut patch = Patch::default();
            let mut now = node;
            let sides = [
                (&mut now.left, &mut patch.left_hash),
                (&mut now.right, &mut patch.right_hash),
            ];
            for (side, (link, other)) in sides.into_iter().enumerate() {
                let Some(link) = link else {
                    continue;
                };
                let to = anywhere(&mut rng);
                nearer += usize::from(link.child.page() != was && to.page() == own);
                farther += usize::from(link.child.page() == was && to.page() != own);
                link.child = to;
                patch.places[side] = Some(to);
                if one_in(&mut rng, 2) {
                    link.hash = &hashes[side];
                    *other = Some(&hashes[side]);
                    hashed += 1;
                }
            }
            if now.value_hash.is_some() && one_in(&mut rng, 2) {
                now.value_hash = Some(&hashes[2]);
                patch.value_hash = Some(&hashes[2]);
            }
            let mut merks: Vec<HostedMerk> = Vec::new();
            if let Hosting::Merks(held) = node.hosting {
                for (position, mut merk) in held.iter().enumerate() {
                    if merk.root.is_some() {
                        let to = anywhere(&mut rng);
                        merk.root = Some(to);
                        patch.places[2 + position] = Some(to);
                        hosting += 1;
                    }
                    merks.push(merk);
                }
                now.hosting = Hosting::Merks(HostedMerks::new(&merks).expect("one to four"));
            }
            // What is written is what the node with those places and
            // hashes writes, behind a record that the page holds before.
            let mut again = SpineBuilder::new(own);
            let mut given = SpineBuilder::new(own);
            if at.index() > 0 && one_in(&mut rng, 2) {
                let before = Owned::leaf(9, b"before", b"it");
                again.push(slot(0), &before.node()).expect("a leaf");
                given.push(slot(0), &before.node()).expect("a leaf");
            }
            let fresh = again.clone();
            again
                .push_patched(at, &record, &patch)
                .expect("a record of a page fits an empty one");
            given
                .push(at, &now)
                .expect("a record of a page fits an empty one");
            assert_eq!(again.image, given.image, "{node:?} as {now:?}");
            assert_eq!((again.slots, again.low), (given.slots, given.low));
            assert_eq!((again.used.0, again.named.0), (given.used.0, given.named.0));
            patched += 1;

            // A patch that gives a place where the record names none, or
            // none where it names one, a hash for a link that it does not
            // have or for a value hash that it does not keep, or the
            // record's own slot as a place: each is refused, and the
            // builder stays as it was.
            let mut wrong: Vec<(Patch<'_>, Fault)> = Vec::new();
            for side in 0..2 {
                let (mut other, mut with_hash) = (patch, patch);
                other.places[side] = match patch.places[side] {
                    Some(_) => None,
                    None => Some(anywhere(&mut rng)),
                };
                [&mut other.left_hash, &mut other.right_hash][side].take();
                wrong.push((other, Fault::LinkForm));
                if patch.places[side].is_none() {
                    *[&mut with_hash.left_hash, &mut with_hash.right_hash][side] =
                        Some(&hashes[side]);
                    wrong.push((with_hash, Fault::LinkForm));
                } else {
                    let mut own_slot = patch;
                    own_slot.places[side] = Some(NodePlace::new(own, at));
                    wrong.push((own_slot, Fault::NoRecord));
                }
            }
            if node.value_hash.is_none() {
                let mut other = patch;
                other.value_hash = Some(&hashes[2]);
                wrong.push((other, Fault::ValueHash));
            }
            for position in 0..MAX_HOSTED {
                let mut other = patch;
                other.places[2 + position] = match patch.places[2 + position] {
                    Some(_) => None,
                    None => Some(anywhere(&mut rng)),
                };
                wrong.push((other, Fault::Hosting));
            }
            for (other, fault) in wrong {
                let mut builder = fresh.clone();
                assert_eq!(
                    builder.push_patched(at, &record, &other),
                    Err(Error::Record {
                        at: at.encode(),
                        fault
                    }),
                    "{node:?} with {other:?}"
                );
                assert_eq!(builder.image, fresh.image);
                assert_eq!((builder.slots, builder.low), (fresh.slots, fresh.low));
            }
            // A slot is given once, above those given before.
            let after = again.clone();
            assert!(matches!(
                again.push_patched(at, &record, &patch),
                Err(Error::Record {
                    fault: Fault::Order,
                    ..
                })
            ));
            assert_eq!(again.image, after.image);
        }
    }
    assert!(patched > 4000, "{patched} records were patched");
    assert!(
        nearer > 300 && farther > 300 && hashed > 1000 && hosting > 300,
        "{nearer} {farther} {hashed} {hosting}"
    );

    // A page that has no room for the record as it is now stays as it
    // was: a record that names another page is four bytes longer than
    // one that names its own.
    let (own, here) = (number(7), place(1, 9));
    let hash = [9; 32];
    let child = Link {
        child: NodePlace::new(own, slot(0)),
        heights: Heights { left: 0, right: 0 },
        key_len: 1,
        hash: &hash,
        aggregate: SHORT_FEATURE,
    };
    let leaf = Owned::leaf(1, b"a", b"v");
    let above = Owned::leaf(2, b"b", &[5; 60]);
    let mut above = above.node();
    above.left = Some(child);
    let mut builder = SpineBuilder::new(own);
    builder.push(slot(0), &leaf.node()).expect("a leaf");
    builder.push(slot(1), &above).expect("a node above it");
    let image = builder.finish(here).expect("a page");
    let page = SpinePage::open(&image, own, here).expect("the page");
    let record = page.record(slot(1)).expect("a slot").expect("a record");
    // A page that leaves the record two bytes more than it has: records
    // of 42 to 170 bytes, each with its slot, take the rest.
    let least = (Owned::leaf(3, b"c", &[]).node().encoded_len(own)).expect("a record");
    let (low, high) = (least + SLOT_ENTRY, least + INLINE_VALUE_MAX + SLOT_ENTRY);
    let mut full = SpineBuilder::new(own);
    let mut count = 0;
    let mut rest = full.room_at(slot(0)).expect("the first slot") - (record.bytes().len() + 2);
    while rest > 0 {
        let takes = match rest {
            _ if rest <= high => rest,
            _ if rest - high >= low => high,
            _ => rest - low,
        };
        let filler = Owned::leaf(3, b"c", &vec![1; takes - low]);
        full.push(slot(count), &filler.node()).expect("room for it");
        count += 1;
        rest -= takes;
    }
    assert_eq!(full.room_at(slot(count)), Some(record.bytes().len() + 2));
    let before = full.clone();
    let mut away = Patch::default();
    away.places[0] = Some(NodePlace::new(number(8), slot(0)));
    assert_eq!(
        full.push_patched(slot(count), &record, &away),
        Err(Error::PageFull)
    );
    assert_eq!(full.image, before.image);
    assert_eq!((full.slots, full.low), (before.slots, before.low));
    let mut near = Patch::default();
    near.places[0] = Some(NodePlace::new(own, slot(0)));
    full.push_patched(slot(count), &record, &near)
        .expect("the record as long as it was fits");
}

/// What became of a record that may be none on each way that takes a
/// record of a page by its bytes.
#[derive(Debug, PartialEq, Eq)]
struct Ways {
    /// The places it names, read in one pass.
    places: Result<[Option<NodePlace>; 2 + MAX_HOSTED], Fault>,
    /// Alone, and in a run between two records: whether it went.
    copied: Result<(), Fault>,
    run: Result<(), Fault>,
    /// Patched with the places `with`.
    patched: Result<(), Fault>,
}

/// The fault of an error that names a record or a page.
fn fault(error: Error) -> Fault {
    match error {
        Error::Record { fault, .. } | Error::Page(fault) => fault,
        other => panic!("another error: {other}"),
    }
}

/// Puts `body`, in a page with a right checksum, through each way that
/// takes a record by its bytes: copied alone, copied in a run between two
/// records `beside`, and patched with the places `with`, or with the
/// places it names where `with` is `None` and they can be read. Nothing
/// panics. A builder that refused is as it was, and what a builder took
/// lies in it byte for byte: also a record that was patched with the
/// places it names.
fn by_its_bytes(
    own: PageNumber,
    body: &[u8],
    beside: &[u8],
    with: Option<[Option<NodePlace>; 2 + MAX_HOSTED]>,
) -> Ways {
    let here = place(1, 1);
    let (first, last) = (slot(0), slot(2));
    // A builder that took a record is finished, or refused for a slot
    // that the record names and that holds none.
    let finishes = |builder: SpineBuilder| match builder.finish(here) {
        Ok(_) | Err(Error::Page(Fault::NoRecord)) => {}
        Err(other) => panic!("another error: {other}"),
    };
    let as_it_was = |builder: &SpineBuilder, before: &SpineBuilder| {
        assert_eq!(builder.image, before.image);
        assert_eq!((builder.slots, builder.low), (before.slots, before.low));
        assert_eq!(
            (builder.used.0, builder.named.0),
            (before.used.0, before.named.0)
        );
    };
    let image = raw_page(own, here, &[Some(body)]);
    let page = SpinePage::open(&image, own, here).expect("the checksum is right");
    let record = page.record(first);
    let places = match &record {
        Ok(Some(record)) => record.places().map_err(fault),
        Ok(None) => panic!("the slot holds a record"),
        Err(error) => Err(fault(*error)),
    };
    // Alone.
    let fresh = SpineBuilder::new(own);
    let mut builder = fresh.clone();
    let copied = builder.push_records(&page, first, first).map_err(fault);
    match copied {
        Ok(()) => {
            assert_eq!(&builder.image[builder.low..BODY_END], body);
            assert_eq!(builder.image[HEADER..HEADER + 2], image[HEADER..HEADER + 2]);
            finishes(builder);
        }
        Err(_) => as_it_was(&builder, &fresh),
    }
    // In a run.
    let three = raw_page(own, here, &[Some(beside), Some(body), Some(beside)]);
    let page = SpinePage::open(&three, own, here).expect("the checksum is right");
    let mut builder = fresh.clone();
    let run = builder.push_records(&page, first, last).map_err(fault);
    match run {
        Ok(()) => {
            assert_eq!(
                builder.image[builder.low..BODY_END],
                three[builder.low..BODY_END]
            );
            assert_eq!(builder.image[HEADER..HEADER + 6], three[HEADER..HEADER + 6]);
            assert_eq!(BODY_END - builder.low, 2 * beside.len() + body.len());
            finishes(builder);
        }
        Err(_) => as_it_was(&builder, &fresh),
    }
    // Patched.
    let mut builder = fresh.clone();
    let patched = match (&record, with.or(places.ok())) {
        (Ok(Some(record)), Some(given)) => {
            let patch = Patch {
                places: given,
                ..Patch::default()
            };
            let went = builder.push_patched(first, record, &patch).map_err(fault);
            match went {
                Ok(()) => {
                    // With the places it names the record lies as it
                    // was; with others it is as much longer or shorter
                    // as a place in the page is than one in another.
                    if places == Ok(given) {
                        assert_eq!(&builder.image[builder.low..BODY_END], body);
                    }
                    let now = BODY_END - builder.low;
                    assert_eq!(now.abs_diff(body.len()) % 4, 0);
                    assert!(now.abs_diff(body.len()) <= 4 * (2 + MAX_HOSTED));
                    finishes(builder);
                }
                Err(_) => as_it_was(&builder, &fresh),
            }
            went
        }
        (Ok(Some(_)), None) => Err(places.err().unwrap_or(Fault::Cut)),
        (Ok(None), _) => panic!("the slot holds a record"),
        (Err(error), _) => Err(fault(*error)),
    };
    Ways {
        places,
        copied,
        run,
        patched,
    }
}

#[test]
fn a_wrong_record_under_a_right_checksum_is_refused_or_goes_byte_for_byte() {
    // A page with a right checksum whose record is wrong comes from no
    // builder. A release build does not hold a record to its form where
    // it copies or patches it, so each field is made wrong in turn here,
    // and the record goes through each way that takes its bytes: it is
    // refused, or it lies in the new image byte for byte. Nothing panics
    // and nothing is written past what the record holds.
    let own = number(7);
    let debug = cfg!(debug_assertions);
    let beside = encoded(&Owned::leaf(9, b"beside", b"it"), own);
    let link = |child: NodePlace| OwnedLink {
        child,
        heights: Heights { left: 1, right: 1 },
        key_len: 3,
        hash: [5; 32],
        aggregate: SHORT_FEATURE.to_vec(),
    };
    let mut base = Owned::leaf(1, b"k", b"v");
    base.left = Some(link(at(8, 2)));
    let good = encoded(&base, own);
    assert_eq!(good[10..15], [8, 0, 0, 0, 2]);
    let names = {
        let mut names = [None; 2 + MAX_HOSTED];
        names[0] = Some(at(8, 2));
        names
    };
    let went = Ways {
        places: Ok(names),
        copied: Ok(()),
        run: Ok(()),
        patched: Ok(()),
    };
    assert_eq!(by_its_bytes(own, &good, &beside, None), went);
    let with = |change: &dyn Fn(&mut Vec<u8>)| {
        let mut bytes = good.clone();
        change(&mut bytes);
        by_its_bytes(own, &bytes, &beside, Some(names))
    };
    // A copy does not look at the record in a release build. A debug
    // build reads the slots that the record names, and refuses a record
    // of which it cannot.
    let copy = |fault: Fault| match debug {
        true => Err(fault),
        false => Ok(()),
    };
    let refused = |fault: Fault| Ways {
        places: Err(fault),
        copied: copy(fault),
        run: copy(fault),
        patched: Err(fault),
    };
    // The length of the key leads past the end of the record.
    assert_eq!(with(&|b| b[1] = 255), refused(Fault::Cut));
    // A link names no slot, and no page.
    assert_eq!(with(&|b| b[14] = 255), refused(Fault::NoSlot));
    assert_eq!(with(&|b| b[10..14].fill(0)), refused(Fault::NoPage));
    // A link in the form for another page names its own page: its places
    // are refused and a patch refuses it; a copy, which reads no more
    // than the slots that are named, takes the bytes.
    assert_eq!(
        with(&|b| b[10] = 7),
        Ways {
            places: Err(Fault::OwnPage),
            patched: Err(Fault::OwnPage),
            ..went
        }
    );
    // A record names its own slot. Alone it lies in the first slot, and
    // in the run in the second, where the slot it names holds a record.
    let mut loops = Owned::leaf(1, b"k", b"v");
    loops.left = Some(link(at(7, 3)));
    let round = with_byte(&encoded(&loops, own), 10, 0);
    assert_eq!(
        by_its_bytes(own, &round, &beside, None),
        Ways {
            places: Err(Fault::NoRecord),
            copied: copy(Fault::NoRecord),
            run: Ok(()),
            patched: Err(Fault::NoRecord),
        }
    );
    // A link form that is none of the three.
    assert_eq!(with(&|b| b[0] |= 0b11 << 2), refused(Fault::LinkForm));
    // Heights of no form, a stored length of Merk's record that the
    // record's lengths do not give, and no identity: none of them is
    // looked at, and the record goes as it is on every way.
    let as_it_is = Ways {
        places: Ok(names),
        copied: Ok(()),
        run: Ok(()),
        patched: Ok(()),
    };
    assert_eq!(fault_of(&with_byte(&good, 15, 0b01)), Err(Fault::Heights));
    assert_eq!(with(&|b| b[15] = 0b01), as_it_is);
    assert_eq!(with(&|b| b[7] ^= 1), as_it_is);
    assert_eq!(with(&|b| b[2..7].fill(0)), as_it_is);
    // A feature and aggregates that are written out though they have the
    // short form: as it is.
    let mut long_form = Vec::new();
    long_form.extend_from_slice(&[FEATURES, 1, 1, 0, 0, 0, 0]);
    long_form.extend_from_slice(&[68, 0]);
    long_form.push(b'k');
    long_form.extend_from_slice(&[1, 0]);
    long_form.extend_from_slice(&[0x11; 32]);
    long_form.push(b'v');
    assert_eq!(fault_of(&long_form), Err(Fault::Features));
    assert_eq!(
        by_its_bytes(own, &long_form, &beside, None),
        Ways {
            places: Ok([None; 2 + MAX_HOSTED]),
            ..went
        }
    );
    // The length of a feature leads past the end: the places are read
    // before it, the bytes are copied, and a patch refuses the record.
    long_form[10] = 200;
    assert_eq!(
        by_its_bytes(own, &long_form, &beside, None),
        Ways {
            places: Ok([None; 2 + MAX_HOSTED]),
            patched: Err(Fault::Cut),
            ..went
        }
    );
    // What hangs under the node has no form: no Merk, more than four, and
    // a root in the form for another page that names its own page.
    let mut hosting = Owned::leaf(1, b"k", b"v");
    hosting.hosting = OwnedHosting::Merks(vec![HostedMerk {
        root: Some(at(8, 2)),
        ..NO_MERK
    }]);
    let hosts = encoded(&hosting, own);
    let hosting_at = hosts.len() - 1 - (1 + 1 + Generation::ENCODED_LEN + NodePlace::ENCODED_LEN);
    assert_eq!(hosts[hosting_at] & HOSTED_COUNT, 1);
    assert_eq!(hosts[hosting_at + 7..hosting_at + 12], [8, 0, 0, 0, 2]);
    let mut root = [None; 2 + MAX_HOSTED];
    root[2] = Some(at(8, 2));
    assert_eq!(
        by_its_bytes(own, &hosts, &beside, None),
        Ways {
            places: Ok(root),
            ..went
        }
    );
    for (wrong, fault) in [
        (hosts[hosting_at] & !HOSTED_COUNT, Fault::Hosting),
        (hosts[hosting_at] | HOSTED_COUNT, Fault::Hosting),
    ] {
        let ways = by_its_bytes(
            own,
            &with_byte(&hosts, hosting_at, wrong),
            &beside,
            Some(root),
        );
        assert_eq!(
            ways,
            Ways {
                places: Err(fault),
                copied: copy(fault),
                run: copy(fault),
                patched: Err(fault)
            }
        );
    }
    let ways = by_its_bytes(
        own,
        &with_byte(&hosts, hosting_at + 7, 7),
        &beside,
        Some(root),
    );
    assert_eq!(ways, refused(Fault::OwnPage));
    let ways = by_its_bytes(
        own,
        &with_byte(&hosts, hosting_at + 11, 255),
        &beside,
        Some(root),
    );
    assert_eq!(ways, refused(Fault::NoSlot));
    // A root that a record hosts names the record's own slot: as for a
    // link that does.
    let mut hosts_here = Owned::leaf(1, b"k", b"v");
    hosts_here.hosting = OwnedHosting::Merks(vec![HostedMerk {
        root: Some(at(7, 3)),
        ..NO_MERK
    }]);
    let here = encoded(&hosts_here, own);
    let root_at = here.len() - 1 - Slot::ENCODED_LEN;
    assert_eq!(here[root_at], 3);
    assert_eq!(
        by_its_bytes(own, &with_byte(&here, root_at, 0), &beside, None),
        Ways {
            places: Err(Fault::NoRecord),
            copied: copy(Fault::NoRecord),
            run: Ok(()),
            patched: Err(Fault::NoRecord),
        }
    );

    // And every byte of records of every shape made another in turn, each
    // record cut anywhere, and each with bytes behind its end: whatever
    // comes of it, [`by_its_bytes`] holds what was said above.
    let mut rng = SplitMix64::new(0xBAD);
    let (mut tried, mut refusals, mut as_they_are) = (0u64, 0u64, 0u64);
    let mut count = |ways: Ways| {
        tried += 1;
        refusals += u64::from(ways.patched.is_err());
        as_they_are += u64::from(ways.patched.is_ok() && ways.places.is_ok());
    };
    for _ in 0..60 {
        let node = any_node(&mut rng, own, &[slot(1), slot(2)]);
        let whole = encoded(&node, own);
        for at in 0..whole.len() {
            // Past the first bytes of a long key or value, every third.
            if at > 120 && at % 3 != 0 {
                continue;
            }
            let was = whole[at];
            for wrong in [0, 0xFF, was ^ 1, was ^ 0x80, was.wrapping_add(1)] {
                if wrong != was {
                    count(by_its_bytes(
                        own,
                        &with_byte(&whole, at, wrong),
                        &beside,
                        None,
                    ));
                }
            }
        }
        for cut in 1..whole.len() {
            count(by_its_bytes(own, &whole[..cut], &beside, None));
        }
        for more in [1, 5, 300] {
            let longer = [&whole[..], &vec![0xAB; more][..]].concat();
            count(by_its_bytes(own, &longer, &beside, None));
        }
    }
    assert!(
        tried > 20_000 && refusals > 2_000 && as_they_are > 2_000,
        "{tried} {refusals} {as_they_are}"
    );
}

/// `bytes` with the byte at `at` made `byte`.
fn with_byte(bytes: &[u8], at: usize, byte: u8) -> Vec<u8> {
    let mut bytes = bytes.to_vec();
    bytes[at] = byte;
    bytes
}

#[test]
fn a_record_is_as_long_as_its_fields_say() {
    let own = number(7);
    let mut node = Owned::leaf(1, b"key", b"value");
    // flags, key length, identity, the length of Merk's record, key, value
    // hash, value.
    assert_eq!(node.node().encoded_len(own), Ok(2 + 5 + 2 + 3 + 32 + 5));
    node.value_hash = None;
    assert_eq!(node.node().encoded_len(own), Ok(2 + 5 + 2 + 3 + 5));
    node.left = Some(OwnedLink {
        child: at(7, 3),
        heights: Heights { left: 2, right: 1 },
        key_len: 9,
        hash: [3; 32],
        aggregate: SHORT_FEATURE.to_vec(),
    });
    // slot, heights, the child's key length, the child's hash.
    assert_eq!(node.node().encoded_len(own), Ok(17 + 1 + 1 + 1 + 32));
    // The same link from another page names the page too.
    assert_eq!(node.node().encoded_len(number(8)), Ok(17 + 5 + 1 + 1 + 32));
    // Heights that differ by more than one are written out: a byte for
    // the forms of the links, and two bytes of heights in each link.
    node.left.as_mut().expect("a link").heights = Heights { left: 9, right: 1 };
    assert_eq!(node.node().encoded_len(own), Ok(17 + 1 + (1 + 2 + 1 + 32)));
    node.left.as_mut().expect("a link").heights = Heights { left: 2, right: 1 };
    // A feature that is not the one byte zero brings a length byte for
    // itself and for every aggregate.
    node.feature = vec![3, 200, 1];
    assert_eq!(
        node.node().encoded_len(own),
        Ok(17 + 35 + (1 + 3) + (1 + 1))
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
        Ok(2 + 5 + 2 + 3 + 35 + 32 + 4 + 2 + KIND_LEN)
    );
    assert_eq!(node.node().value.len(), 129);
    assert!(!node.node().value.is_empty());
    assert!(Value::Inline(&[]).is_empty());
    // Hosting: one byte, the tree type, the generation, the root's slot.
    node.hosting = OwnedHosting::Merks(vec![HostedMerk {
        tree_type: 2,
        generation: Generation::MIN,
        root: Some(at(7, 4)),
        unlinked: false,
        own_value_pages: false,
    }]);
    assert_eq!(
        node.node().encoded_len(own),
        Ok(2 + 5 + 2 + 3 + 35 + 32 + (1 + 1 + 5 + 1) + 4 + 2 + KIND_LEN)
    );
    node.hosting = OwnedHosting::Under;
    assert_eq!(
        node.node().encoded_len(own),
        Ok(2 + 5 + 2 + 3 + 35 + 32 + 1 + 4 + 2 + KIND_LEN)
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
        &[106, 0],               // Merk's record: 2, a link of 35 + 1 + 1, 1, 64 and 2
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
        &[0x6F, 0x01], // Merk's record: 2, 1, 64 and 300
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
    assert_eq!(parent_bytes.len(), 47);
    assert_eq!(child_bytes.len(), 50);
}

#[test]
fn heights_that_differ_by_at_most_one_are_one_byte() {
    let mut short = 0;
    for left in 0..=u8::MAX {
        for right in 0..=u8::MAX {
            let heights = Heights { left, right };
            let close = left.abs_diff(right) <= 1 && left.max(right) <= 63;
            match heights.short() {
                Some(byte) => {
                    assert!(close, "{left} and {right}");
                    assert_eq!(Heights::of_short(byte), Some(heights));
                    short += 1;
                }
                None => assert!(!close, "{left} and {right}"),
            }
        }
    }
    // 64 equal pairs, and 63 of each that differ by one.
    assert_eq!(short, 64 + 2 * 63);
    // Every byte is the heights it is written from, or none.
    let mut read = 0;
    for byte in 0..=u8::MAX {
        if let Some(heights) = Heights::of_short(byte) {
            assert_eq!(heights.short(), Some(byte));
            read += 1;
        }
    }
    assert_eq!(read, short);
    for none in [0b01, 0b10, 0b11, 0b111, 0xFF] {
        assert_eq!(Heights::of_short(none), None);
    }
}

#[test]
fn heights_that_one_byte_cannot_say_are_written_out_for_the_whole_record() {
    let own = number(7);
    let link = |child, left, right| OwnedLink {
        child,
        heights: Heights { left, right },
        key_len: 4,
        hash: [6; 32],
        aggregate: SHORT_FEATURE.to_vec(),
    };
    let mut node = Owned::leaf(1, b"key", b"value");
    node.left = Some(link(at(7, 1), 3, 3));
    node.right = Some(link(at(9, 2), 3, 2));
    let short = encoded(&node, own);
    // flags, key length, identity, the length of Merk's record, key; a link
    // here and a link away with one byte of heights each; value hash; value.
    assert_eq!(short.len(), 2 + 5 + 2 + 3 + (1 + 34) + (5 + 34) + 32 + 5);
    assert_eq!(short[0] & 0b1111, LINK_HERE | (LINK_AWAY << RIGHT_SHIFT));
    // One pair that has no one byte: the forms move behind the key, and
    // both links write their heights out.
    for (left, right) in [(5, 3), (3, 5), (64, 64), (0, 255)] {
        node.right = Some(link(at(9, 2), left, right));
        let long = encoded(&node, own);
        assert_eq!(long.len(), short.len() + 1 + 2, "{left} and {right}");
        assert_eq!(long[0] & 0b1111, WRITTEN_OUT);
        assert_eq!(long[12], LINK_HERE | (LINK_AWAY << RIGHT_SHIFT));
        assert_eq!(long[13..16], [1, 3, 3]);
        assert_eq!(long[49..56], [9, 0, 0, 0, 2, left, right]);
        assert_eq!(fault_of(&long), Ok(()));
        let here = place(1, 1);
        let leaf = encoded(&Owned::leaf(2, b"c", b""), own);
        let image = raw_page(own, here, &[Some(&long), Some(&leaf)]);
        let page = SpinePage::open(&image, own, here).expect("the page");
        page.check().expect("in its one form");
        let record = page
            .record(slot(0))
            .expect("a record")
            .expect("in its slot");
        assert_eq!(record.node(), Ok(node.node()));
        assert_eq!(record.left_child(), Ok(Some(at(7, 1))));
        assert_eq!(record.right_child(), Ok(Some(at(9, 2))));
        assert_eq!(
            record.lengths(),
            Ok(Lengths {
                links: 2,
                child_keys: 8,
                aggregates: 2,
                feature: 1,
                value: 5
            })
        );
        assert_eq!(page.find(slot(0), b"c"), Ok(Found::Here(slot(1))));
        assert_eq!(page.find(slot(0), b"a"), Ok(Found::Nowhere(slot(1))));
        assert_eq!(page.find(slot(0), b"z"), Ok(Found::Elsewhere(at(9, 2))));
    }
    // Written out though every pair has one byte: not the one form.
    node.right = Some(link(at(9, 2), 5, 3));
    let mut loose = encoded(&node, own);
    loose[54..56].copy_from_slice(&[3, 3]);
    assert_eq!(fault_of(&loose), Err(Fault::Heights));
    // The byte of forms: a form that is none, and a bit that means nothing.
    let long = encoded(&node, own);
    for forms in [0b11, 0b1100, 0b1_0000, 0x80] {
        let mut bad = long.clone();
        bad[12] |= forms;
        assert_eq!(fault_of(&bad), Err(Fault::LinkForm), "{forms:#b}");
    }
    // The flags of such a record name no form for the right link.
    let mut bad = long.clone();
    bad[0] |= LINK_HERE << RIGHT_SHIFT;
    assert_eq!(fault_of(&bad), Err(Fault::LinkForm));
    // Cut at the byte of forms.
    assert_eq!(fault_of(&long[..12]), Err(Fault::Cut));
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
        hosting: OwnedHosting::Merks(vec![merk; MAX_HOSTED]),
        value: OwnedValue::Inline(vec![3; INLINE_VALUE_MAX]),
    };
    let len = largest.node().encoded_len(own).expect("a record");
    assert_eq!(len, 1321);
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
            .expect("ten bytes each");
    }
    assert_eq!(builder.slots(), 255);
    assert_eq!(builder.used(), 255 * (10 + SLOT_ENTRY));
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
    assert_eq!(HostedMerks::new(&[NO_MERK; MAX_HOSTED + 1]), None);
    let two = [NO_MERK; 2];
    let list = HostedMerks::new(&two).expect("two");
    assert_eq!(format!("{list:?}"), format!("{two:?}"));
    assert_eq!((list.len(), list.is_empty()), (2, false));
    assert_eq!(list.get(1), Some(NO_MERK));
    assert_eq!(list.get(2), None);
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
    ask_each_field(&page, slot(0));
    match page.node(slot(0)) {
        Ok(Some(_)) => Ok(()),
        Ok(None) => panic!("the slot holds a record"),
        Err(Error::Record { at: 0, fault }) => Err(fault),
        Err(error) => panic!("another error: {error}"),
    }
}

/// Gives the record `body` the stored length of Merk's record that its own
/// lengths give, where they can be read.
fn store_merk_len(own: PageNumber, body: &mut [u8]) {
    let here = place(1, 1);
    let image = raw_page(own, here, &[Some(body)]);
    let page = SpinePage::open(&image, own, here).expect("the page opens");
    let len = match page.record(slot(0)) {
        Ok(Some(record)) => record.merk_record_len_by_arithmetic().ok(),
        _ => None,
    };
    if let Some(len) = len {
        body[MERK_LEN_AT..HEAD].copy_from_slice(&stored_merk_len(len).to_le_bytes());
    }
}

/// The length of Merk's own record of `node`, from the node's fields.
fn merk_len(node: &Node<'_>) -> u64 {
    let links: usize = [node.left, node.right]
        .iter()
        .flatten()
        .map(|link| 35 + usize::from(link.key_len) + link.aggregate.len())
        .sum();
    (2 + links + node.feature.len() + 64 + node.value.len()) as u64
}

/// Asks the record in `at` for each of its fields. Nothing panics, the
/// two ways to the length of Merk's record agree, and where the whole
/// record reads, each field is the field of the whole.
fn ask_each_field(page: &SpinePage<'_>, at: Slot) {
    let Ok(Some(record)) = page.record(at) else {
        return;
    };
    let (identity, key) = (record.identity(), record.key());
    let (left, right) = (record.left(), record.right());
    let (left_child, right_child) = (record.left_child(), record.right_child());
    let (feature, value_hash) = (record.feature(), record.value_hash());
    let (hosting, value) = (record.hosting(), record.value());
    let (lengths, len) = (record.lengths(), record.merk_record_len_by_arithmetic());
    assert_eq!(lengths.map(|lengths| lengths.merk_record_len()), len);
    let stored = record.merk_record_len();
    let places = record.places();
    let Ok(node) = record.node() else {
        return;
    };
    // The places that the record names, read in one pass, are those of
    // the whole, unless the record names its own slot.
    if let Ok(places) = places {
        let mut named = [None; 2 + MAX_HOSTED];
        named[0] = node.left.map(|link| link.child);
        named[1] = node.right.map(|link| link.child);
        if let Hosting::Merks(merks) = node.hosting {
            for (name, merk) in named[2..].iter_mut().zip(merks.iter()) {
                *name = merk.root;
            }
        }
        assert_eq!(places, named);
    }
    // A record that reads whole stores the length its lengths give.
    assert_eq!(stored, len);
    assert_eq!(len, Ok(node.lengths().merk_record_len()));
    assert_eq!(identity, Ok(node.identity));
    assert_eq!(key, Ok(node.key));
    assert_eq!(left, Ok(node.left));
    assert_eq!(right, Ok(node.right));
    assert_eq!(left_child, Ok(node.left.map(|link| link.child)));
    assert_eq!(right_child, Ok(node.right.map(|link| link.child)));
    assert_eq!(feature, Ok(node.feature));
    assert_eq!(value_hash, Ok(node.value_hash));
    assert_eq!(hosting, Ok(node.hosting));
    assert_eq!(value, Ok(node.value));
    assert_eq!(len, Ok(merk_len(&node)));
}

fn encoded(node: &Owned, own: PageNumber) -> Vec<u8> {
    let mut out = vec![0; node.node().encoded_len(own).expect("a record")];
    node.node().write(own, &mut out);
    out
}

#[test]
fn the_length_of_merks_record_is_stored_by_the_builder_and_held_by_the_reader() {
    let own = number(7);
    let record_of = |body: &[u8], ask: &dyn Fn(&SpineRecord<'_>)| {
        let here = place(1, 1);
        let image = raw_page(own, here, &[Some(body)]);
        let page = SpinePage::open(&image, own, here).expect("the page opens");
        ask(&page
            .record(slot(0))
            .expect("a record")
            .expect("in its slot"));
    };
    let stored = |body: &[u8]| u64::from(u16::from_le_bytes([body[7], body[8]]));
    // The three shapes: a plain record, one with features written out, one
    // whose value is outside.
    let plain = Owned::leaf(1, b"key", b"value");
    let mut sums = plain.clone();
    sums.feature = vec![3, 200, 1];
    sums.left = Some(OwnedLink {
        child: at(7, 3),
        heights: Heights { left: 2, right: 1 },
        key_len: 9,
        hash: [3; 32],
        aggregate: vec![5, 130, 2],
    });
    let outside_of = |len: u32| {
        let mut node = Owned::leaf(1, b"key", b"");
        node.value = OwnedValue::Outside {
            page: number(40),
            len,
            kind: ValueKind([0; KIND_LEN]),
        };
        node
    };
    let shapes = [
        (plain, 2 + 1 + 64 + 5),
        (sums, 2 + (35 + 9 + 3) + 3 + 64 + 5),
        (outside_of(300), 2 + 1 + 64 + 300),
        // The border of what two bytes store: one byte under it, at it,
        // one over it, far over it.
        (outside_of(0xFFFE - 67), 0xFFFE),
        (outside_of(0xFFFF - 67), 0xFFFF),
        (outside_of(0x1_0000 - 67), 0x1_0000),
        (outside_of(u32::MAX), u64::from(u32::MAX) + 67),
    ];
    for (node, merk) in &shapes {
        let merk = *merk;
        assert_eq!(merk_len(&node.node()), merk);
        assert_eq!(node.node().lengths().merk_record_len(), merk);
        let good = encoded(node, own);
        // The builder stores the length, or 65,535 for every length from
        // there on, which the reader then makes from the record's lengths.
        assert_eq!(stored(&good), merk.min(0xFFFF));
        // They are the two bytes that an entry of a value page states the
        // same length in.
        assert_eq!(good[7..9], MerkLen::of(merk).encode());
        assert_eq!(MerkLen::of(merk).get(), (merk < 0xFFFF).then_some(merk));
        assert!(MerkLen::of(merk).fits_value(node.node().value.len()));
        assert_eq!(fault_of(&good), Ok(()));
        record_of(&good, &|record| {
            assert_eq!(record.merk_record_len(), Ok(merk));
            assert_eq!(record.merk_record_len_by_arithmetic(), Ok(merk));
        });
        // Any other two bytes are refused by name, and the reader that
        // trusts them is the one that does not ask for the whole record.
        let others = [
            0,
            1,
            66,
            merk.min(0xFFFF) - 1,
            merk.min(0xFFFF) + 1,
            0xFFFE,
            0xFFFF,
        ];
        for other in others {
            if other == merk.min(0xFFFF) || other > 0xFFFF {
                continue;
            }
            let mut wrong = good.clone();
            wrong[7..9].copy_from_slice(&(other as u16).to_le_bytes());
            assert_eq!(
                fault_of(&wrong),
                Err(Fault::MerkLength),
                "{other} for {merk}"
            );
            record_of(&wrong, &|record| {
                assert_eq!(record.merk_record_len_by_arithmetic(), Ok(merk));
                match other {
                    0xFFFF => assert_eq!(record.merk_record_len(), Ok(merk)),
                    other => assert_eq!(record.merk_record_len(), Ok(other)),
                }
            });
        }
    }
}

#[test]
fn a_record_that_is_cut_anywhere_is_refused() {
    let mut rng = SplitMix64::new(0xC07);
    let own = number(7);
    let (mut cut_inside, mut cut_in_the_value) = (0, 0);
    for _ in 0..300 {
        let node = any_node(&mut rng, own, &[slot(1), slot(2)]);
        let whole = encoded(&node, own);
        assert_eq!(fault_of(&whole), Ok(()));
        let value_at = match &node.value {
            OwnedValue::Inline(value) => whole.len() - value.len(),
            OwnedValue::Outside { .. } => whole.len(),
        };
        for cut in 1..whole.len() {
            // A record whose value is its end has no field that says where
            // the value ends: cut inside the value, it is found out by the
            // length of Merk's record that it stores.
            let expected = match cut >= value_at {
                true => Fault::MerkLength,
                false => Fault::Cut,
            };
            assert_eq!(
                fault_of(&whole[..cut]),
                Err(expected),
                "cut at {cut} of {}",
                whole.len()
            );
            cut_inside += usize::from(cut < value_at);
            cut_in_the_value += usize::from(cut >= value_at);
        }
    }
    assert!(cut_inside > 10_000 && cut_in_the_value > 1_000);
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
    assert_eq!(bytes[10..15], [8, 0, 0, 0, 2]);
    let mut own_page = bytes.clone();
    own_page[10] = 7;
    assert_eq!(fault_of(&own_page), Err(Fault::OwnPage));
    let mut no_page = bytes.clone();
    no_page[10] = 0;
    assert_eq!(fault_of(&no_page), Err(Fault::NoPage));
    let mut no_slot = bytes.clone();
    no_slot[14] = 255;
    assert_eq!(fault_of(&no_slot), Err(Fault::NoSlot));
    let mut heights = bytes.clone();
    heights[15] = 0b01;
    assert_eq!(fault_of(&heights), Err(Fault::Heights));
    // The same for the right link, which lies behind the left one.
    let mut both = away.clone();
    both.right = Some(link(at(8, 3)));
    let bytes = encoded(&both, own);
    let right_at = 10 + 5 + 1 + 1 + 32;
    assert_eq!(bytes[right_at..right_at + 5], [8, 0, 0, 0, 3]);
    let mut own_page = bytes.clone();
    own_page[right_at] = 7;
    assert_eq!(fault_of(&own_page), Err(Fault::OwnPage));

    // A feature and aggregates written out though they have the short form.
    let mut long_form = Vec::new();
    long_form.extend_from_slice(&[FEATURES, 1, 1, 0, 0, 0, 0]);
    // Merk's record: 2, a feature of one byte, 64 and a value of one byte.
    long_form.extend_from_slice(&[68, 0]);
    long_form.push(b'k');
    long_form.extend_from_slice(&[1, 0]);
    long_form.extend_from_slice(&[0x11; 32]);
    long_form.push(b'v');
    assert_eq!(fault_of(&long_form), Err(Fault::Features));
    long_form[11] = 1;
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
    host.hosting = OwnedHosting::Merks(vec![merk(Some(at(8, 2))), merk(None)]);
    let good = encoded(&host, own);
    assert_eq!(fault_of(&good), Ok(()));
    // The hosting byte lies behind flags, key length, identity, the length
    // of Merk's record, key and value hash.
    let hosting_at = 2 + 5 + 2 + 1 + 32;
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
    // A root in the form for another page that names the page it is in: the
    // page number stands behind the hosting byte, the tree type and the
    // generation.
    let root_at = hosting_at + 1 + 1 + 5;
    assert_eq!(good[root_at..root_at + 5], at(8, 2).encode());
    assert_eq!(
        with(&|b| b[root_at..root_at + 4].copy_from_slice(&own.encode())),
        Err(Fault::OwnPage)
    );
    // A record that does not read says so where it is printed.
    let image = raw_page(own, place(1, 1), &[Some(&good[..hosting_at + 3])]);
    let page = SpinePage::open(&image, own, place(1, 1)).expect("the page opens");
    let cut = page
        .record(slot(0))
        .expect("a record")
        .expect("in its slot");
    assert_eq!(
        format!("{cut:?}"),
        format!("{:?}", cut.node().expect_err("a cut record"))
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
    under.hosting = OwnedHosting::Under;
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
            let mut merks = vec![NO_MERK; position];
            merks.push(merk);
            let mut host = Owned::leaf(1, b"k", b"v");
            host.hosting = OwnedHosting::Merks(merks.clone());
            let (here, mut child) = (place(1, 1), Owned::leaf(2, b"c", b""));
            child.value_hash = None;
            let mut builder = SpineBuilder::new(own);
            builder.push(slot(0), &host.node()).expect("fits");
            builder.push(slot(3), &child.node()).expect("fits");
            let image = builder.finish(here).expect("a page");
            let page = SpinePage::open(&image, own, here).expect("the page");
            page.check().expect("in its one form");
            assert_eq!(page.node(slot(0)), Ok(Some(host.node())));
            // Read where they lie, the Merks are the ones that were given.
            let record = page
                .record(slot(0))
                .expect("a record")
                .expect("in its slot");
            let Ok(Hosting::Merks(read)) = record.hosting() else {
                panic!("the record hosts");
            };
            assert_eq!(read.len(), merks.len());
            assert_eq!(read.iter().collect::<Vec<_>>(), merks);
            assert_eq!(read.get(position), Some(merk));
            assert_eq!(read.get(merks.len()), None);
            assert_eq!(format!("{read:?}"), format!("{merks:?}"));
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
    host.hosting = OwnedHosting::Merks(vec![HostedMerk {
        root: Some(at(7, 4)),
        ..NO_MERK
    }]);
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
    // Each record on the way is shown once, in the order of the way, the
    // last one too, wherever the way ends.
    let shown = |from: usize, key: &[u8]| {
        let mut keys = Vec::new();
        let found = page.find_with(slot(from), key, |record| {
            keys.push(record.key()?.to_vec());
            Ok(())
        });
        assert_eq!(found, page.find(slot(from), key));
        keys.concat()
    };
    assert_eq!(shown(0, b"d"), b"d");
    assert_eq!(shown(0, b"c"), b"dbc");
    assert_eq!(shown(0, b"e"), b"dfe");
    assert_eq!(shown(0, b"a"), b"db");
    assert_eq!(shown(0, b"g"), b"df");
    assert_eq!(shown(0, b"cc"), b"dbc");
    assert_eq!(shown(4, b"a"), b"fe");
    // What the one who is shown refuses ends the way there.
    let mut seen = 0;
    let refused = page.find_with(root, b"c", |record| {
        seen += 1;
        match record.key()? {
            b"b" => Err(Error::PageFull),
            _ => Ok(()),
        }
    });
    assert_eq!((refused, seen), (Err(Error::PageFull), 2));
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
    // A record whose link names its own slot is the round of one record,
    // and no record under the key that the search is for.
    let own_slot = encoded(&linked(1, b"m", None, Some(at(7, 0))), own);
    let image = raw_page(own, here, &[Some(&own_slot)]);
    let page = SpinePage::open(&image, own, here).expect("the page opens");
    assert_eq!(page.find(slot(0), b"z"), Err(Error::Page(Fault::Cycle)));
    assert_eq!(page.find(slot(0), b"m"), Ok(Found::Here(slot(0))));
    assert_eq!(page.find(slot(0), b"a"), Ok(Found::Nowhere(slot(0))));
    // A link form that is none of the three, on the side the search takes.
    let mut bad = encoded(&linked(1, b"m", None, None), own);
    bad[0] |= 0b11 << RIGHT_SHIFT;
    let image = raw_page(own, here, &[Some(&bad)]);
    let page = SpinePage::open(&image, own, here).expect("the page opens");
    for key in [&b"a"[..], b"z"] {
        assert_eq!(
            page.find(slot(0), key),
            Err(Error::Record {
                at: 0,
                fault: Fault::LinkForm
            })
        );
    }
    assert_eq!(page.find(slot(0), b"m"), Ok(Found::Here(slot(0))));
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
            ask_each_field(&page, slot(index));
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
        // Two random bytes are the length of Merk's record one time in
        // 65,536: most records get the length their own lengths give.
        if below(&mut rng, 8) != 0 {
            store_merk_len(own, &mut body);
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
        ask_each_field(&page, slot(0));
        let _ = page.find(slot(0), &body);
        let _ = page.check();
    }
    assert!(read > 50, "{read} random records were records");
}

#[test]
fn an_image_that_was_opened_is_taken_again_without_its_checksum() {
    let (own, here) = (number(7), place(1, 5));
    let leaf = Owned::leaf(1, b"k", b"v");
    let mut builder = SpineBuilder::new(own);
    builder.push(slot(0), &leaf.node()).expect("fits");
    let mut image = builder.finish(here).expect("a page");
    let page = SpinePage::from_opened(&image).expect("the page");
    assert_eq!(page.number(), own);
    assert_eq!(page.node(slot(0)), Ok(Some(leaf.node())));
    // The checksum is not looked at: that was the open's.
    image[BODY_END] ^= 1;
    assert!(SpinePage::from_opened(&image).is_ok());
    assert!(SpinePage::open(&image, own, here).is_err());
    // Any other bytes are refused, or read as a page whose records are
    // checked when they are read.
    let mut other = image;
    other[0] = PageKind::Table.code();
    assert_eq!(
        SpinePage::from_opened(&other).map(|_| ()),
        Err(Error::WrongPageKind {
            found: PageKind::Table,
            expected: PageKind::Spine
        })
    );
    other = image;
    other[1] = 0;
    assert_eq!(
        SpinePage::from_opened(&other).map(|_| ()),
        Err(Error::Page(Fault::Empty))
    );
    other = image;
    other[2..6].fill(0);
    assert_eq!(
        SpinePage::from_opened(&other).map(|_| ()),
        Err(Error::Page(Fault::NoPage))
    );
    assert_eq!(
        SpinePage::from_opened(&[0; PAGE_SIZE]).map(|_| ()),
        Err(Error::UnknownPageKind { code: 0 })
    );
    let mut rng = SplitMix64::new(0x0BE);
    for _ in 0..2000 {
        let mut bytes: Image = rng.bytes(PAGE_SIZE).try_into().expect("a page");
        bytes[0] = PageKind::Spine.code();
        let Ok(page) = SpinePage::from_opened(&bytes) else {
            continue;
        };
        for index in 0..Slot::PER_PAGE {
            let _ = page.node(slot(index));
            let _ = page.find(slot(index), b"key");
        }
        let _ = page.check();
    }
}

#[test]
fn a_record_gives_each_field_where_it_lies() {
    let mut rng = SplitMix64::new(0x71E1D);
    let mut ways = [0; 2];
    for _ in 0..2000 {
        let own = number(7);
        let node = any_node(&mut rng, own, &[slot(1), slot(2)]);
        let here = place(1, 1);
        let mut builder = SpineBuilder::new(own);
        builder.push(slot(0), &node.node()).expect("fits");
        for index in [1, 2] {
            let mut leaf = Owned::leaf(100 + index as u64, &[index as u8], b"");
            leaf.value_hash = None;
            builder.push(slot(index), &leaf.node()).expect("fits");
        }
        let image = builder.finish(here).expect("a page");
        let page = SpinePage::open(&image, own, here).expect("the page");
        let record = page
            .record(slot(0))
            .expect("a record")
            .expect("in its slot");
        let given = node.node();
        assert_eq!(record.identity(), Ok(given.identity));
        assert_eq!(record.key(), Ok(given.key));
        assert_eq!(record.left(), Ok(given.left));
        assert_eq!(record.right(), Ok(given.right));
        assert_eq!(record.feature(), Ok(given.feature));
        assert_eq!(record.value_hash(), Ok(given.value_hash));
        assert_eq!(record.hosting(), Ok(given.hosting));
        assert_eq!(record.value(), Ok(given.value));
        assert_eq!(record.left_child(), Ok(given.left.map(|link| link.child)));
        assert_eq!(record.right_child(), Ok(given.right.map(|link| link.child)));
        let links = [given.left, given.right];
        assert_eq!(
            record.lengths(),
            Ok(Lengths {
                links: links.iter().flatten().count(),
                child_keys: (links.iter().flatten())
                    .map(|link| usize::from(link.key_len))
                    .sum(),
                aggregates: links
                    .iter()
                    .flatten()
                    .map(|link| link.aggregate.len())
                    .sum(),
                feature: given.feature.len(),
                value: given.value.len(),
            })
        );
        assert_eq!(record.merk_record_len(), Ok(merk_len(&given)));
        assert_eq!(record.merk_record_len_by_arithmetic(), Ok(merk_len(&given)));
        assert_eq!(given.lengths().merk_record_len(), merk_len(&given));
        // The short way to that length is the way of every record but one
        // whose heights are written out, that hosts more than one Merk or
        // what is no Merk, or whose value is of 16 KiB or more.
        let one_merk = match given.hosting {
            Hosting::Nothing => true,
            Hosting::Under => false,
            Hosting::Merks(merks) => merks.len() == 1,
        };
        let short_value = match given.value {
            Value::Inline(_) => true,
            Value::Outside { len, .. } => len < 1 << 14,
        };
        let short = given.heights_len() == 1 && one_merk && short_value;
        assert_eq!(
            record.short_merk_record_len(),
            short.then(|| merk_len(&given))
        );
        ways[usize::from(short)] += 1;
        assert_eq!(record.node(), Ok(given));
        // The fields are the page's own bytes.
        let inside =
            |bytes: &[u8]| bytes.is_empty() || image.as_ptr_range().contains(&bytes.as_ptr());
        assert!(inside(record.key().expect("a key")));
        if let Ok(Value::Inline(value)) = record.value() {
            assert!(inside(value));
        }
        if let Ok(Some(hash)) = record.value_hash() {
            assert!(inside(hash));
        }
        for link in [record.left(), record.right()]
            .into_iter()
            .flatten()
            .flatten()
        {
            assert!(inside(link.hash));
            assert!(link.aggregate == SHORT_FEATURE || inside(link.aggregate));
        }
        assert!(!format!("{record:?}").is_empty());
    }
    assert!(ways[0] > 100 && ways[1] > 1000, "{ways:?}");
    assert_eq!(
        SpinePage::open(&[0; 9], number(1), place(1, 1)).map(|_| ()),
        Err(Error::PageLength { len: 9 })
    );
}
