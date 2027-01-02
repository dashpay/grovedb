//! What the pieces of a read cost in a spine page and a value page of the
//! new store, in instructions, beside the same pieces on the record of the
//! layout lab that the page was measured with.
//!
//! ```text
//! v2_read_cost KIND LOOPS
//! ```
//!
//! The pages: 64 spine pages of 22 records each, a small Merk in each, laid
//! out as a fresh image has it (a node, then its children, level by level).
//! A record has a key of 32 bytes, a value of 60 bytes in the record, its
//! value hash and the links to its children. And one value page of a
//! Merk's own with eight values of 441 bytes.
//!
//! `RECORD_SHAPE` in the environment gives every record another shape:
//! `sum` writes its feature and aggregates out, as under a tree that sums,
//! and `outside` has its value in a value page. `plain`, or none, is the
//! shape above.
//!
//! The kinds, each one loop that does one thing `LOOPS` times:
//!
//! - `none`: the loop alone, which the others are read against: a page and
//!   a slot drawn before the loop.
//! - `page`: a page taken from an image that was opened before
//!   (`SpinePage::from_opened`), as a pool hands it out.
//! - `open`: a page opened from its bytes, with its checksum.
//! - `slot`: the record of a slot and its key (`SpinePage::record`).
//! - `key`: that, and its key compared with a key of the same length.
//! - `charge`: that, and the length of Merk's record of the node, which
//!   the record stores.
//! - `charge-arith`: that length by arithmetic on the record's own
//!   lengths, which is what the stored length is checked against.
//! - `walk`: from the page's first record towards a key by the links that
//!   stay in the page (`SpinePage::find`), which reads the key and one link
//!   of each record it passes.
//! - `walk-node`: the same way with the length of Merk's record taken of
//!   each record on it (`SpinePage::find_with`), as a read that is charged
//!   for each node does.
//! - `walk-arith`: the same way with that length made by arithmetic on
//!   each record's own lengths, which is what the walk cost before the
//!   record stored it.
//! - `value`: a value found by its identity in the value page.
//! - `lab-slot`, `lab-key`, `lab-charge`, `lab-walk`: the same pieces on
//!   the lab's lean record of the same nodes, read by the lab's own code.
//!
//! The cost of one piece is the difference of two runs with different
//! `LOOPS`, less the same difference of `none`, counted from outside
//! (`perf stat -e instructions:u`). A walk prints how many records it
//! passed, to divide by.

use std::{cmp::Ordering, hint::black_box};

use lignin_format::v2::{
    spine::SHORT_FEATURE, EntryValue, Found, Heights, Identity, Image, Link, MerkLen, Node,
    NodePlace, PageNumber, Place, Slot, SpineBuilder, SpinePage, SpineRecord, Value, ValueBuilder,
    ValueEntry, ValuePage, PAGE_SIZE,
};

const PAGES: usize = 64;
const RECORDS: usize = 22;
const KEY_LEN: usize = 32;
const VALUE_LEN: usize = 60;
const VALUES: usize = 8;
const LONG_VALUE_LEN: usize = 441;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn bytes<const N: usize>(&mut self) -> [u8; N] {
        std::array::from_fn(|_| self.next() as u8)
    }
}

/// One node of a page's Merk: its key, and the slots of its children.
struct Made {
    key: [u8; KEY_LEN],
    value: [u8; VALUE_LEN],
    value_hash: [u8; 32],
    children: [Option<usize>; 2],
    hashes: [[u8; 32]; 2],
}

/// The nodes of one page by slot: a balanced Merk over sorted keys, its
/// records in the order of a walk level by level from the root.
fn merk(rng: &mut Rng) -> Vec<Made> {
    let mut keys: Vec<[u8; KEY_LEN]> = (0..RECORDS).map(|_| rng.bytes()).collect();
    keys.sort_unstable();
    // The middle key of each range is its root. Slots go level by level.
    let mut nodes: Vec<Made> = Vec::new();
    let mut ranges = std::collections::VecDeque::from([(0, RECORDS, None::<(usize, usize)>)]);
    while let Some((low, high, parent)) = ranges.pop_front() {
        if low >= high {
            continue;
        }
        let middle = (low + high) / 2;
        let slot = nodes.len();
        if let Some((parent, side)) = parent {
            nodes[parent].children[side] = Some(slot);
        }
        nodes.push(Made {
            key: keys[middle],
            value: rng.bytes(),
            value_hash: rng.bytes(),
            children: [None; 2],
            hashes: [rng.bytes(), rng.bytes()],
        });
        ranges.push_back((low, middle, Some((slot, 0))));
        ranges.push_back((middle + 1, high, Some((slot, 1))));
    }
    nodes
}

fn place_of(page: usize) -> Place {
    Place::new(1, page as u32 + 1).expect("a place")
}

fn number_of(page: usize) -> PageNumber {
    PageNumber::new(page as u32 + 1).expect("a page number")
}

/// What the records of the spine pages are, by `RECORD_SHAPE`: `plain` (the
/// default), `sum` (a feature and aggregates written out, as under a sum
/// tree) or `outside` (the value in a value page).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    Plain,
    Sum,
    Outside,
}

/// A feature with a sum, and the aggregate of a link beside it.
const SUM: &[u8] = &[1, 0x80, 0x01];

fn spine_image(page: usize, nodes: &[Made], shape: Shape) -> Image {
    let own = number_of(page);
    let features = if shape == Shape::Sum {
        SUM
    } else {
        SHORT_FEATURE
    };
    let mut builder = SpineBuilder::new(own);
    for (slot, node) in nodes.iter().enumerate() {
        let link = |side: usize| {
            node.children[side].map(|child| Link {
                child: NodePlace::new(own, Slot::new(child).expect("a slot")),
                heights: Heights { left: 1, right: 1 },
                key_len: KEY_LEN as u8,
                hash: &node.hashes[side],
                aggregate: features,
            })
        };
        let record = Node {
            identity: Identity::new((page * RECORDS + slot) as u64 + 1).expect("an identity"),
            key: &node.key,
            left: link(0),
            right: link(1),
            feature: features,
            value_hash: Some(&node.value_hash),
            hosting: lignin_format::v2::Hosting::Nothing,
            value: match shape {
                Shape::Outside => Value::Outside {
                    page: PageNumber::new(1000).expect("a page number"),
                    len: LONG_VALUE_LEN as u32,
                    kind: lignin_format::v2::ValueKind([0, 0]),
                },
                _ => Value::Inline(&node.value),
            },
        };
        builder
            .push(Slot::new(slot).expect("a slot"), &record)
            .expect("22 records fit a page");
    }
    builder.finish(place_of(page)).expect("a page")
}

// The lab's page and its lean record, as the layout lab writes and reads
// them: a header of eight bytes, a directory of two-byte
// offsets, and for each node flags, key length, key, the length of Merk's
// record, two bytes of kind, the places of the children (six bytes each),
// the value hash and the children's hashes, the value behind its length,
// and the bytes of what a charge needs, which the lab's reader passes over.

const LAB_HEADER: usize = 8;
const LAB_HAS_LEFT: u8 = 1;
const LAB_HAS_RIGHT: u8 = 2;

fn merk_record_len(children: usize) -> u32 {
    (2 + children * (35 + KEY_LEN + 1) + 1 + 64 + VALUE_LEN) as u32
}

fn lab_image(page: usize, nodes: &[Made]) -> Image {
    let mut image = [0u8; PAGE_SIZE];
    image[..2].copy_from_slice(&(nodes.len() as u16).to_le_bytes());
    let mut at = LAB_HEADER + 2 * nodes.len();
    for (slot, node) in nodes.iter().enumerate() {
        image[LAB_HEADER + 2 * slot..][..2].copy_from_slice(&(at as u16).to_le_bytes());
        let mut record = Vec::new();
        let children = node.children.iter().flatten().count();
        let flags = if node.children[0].is_some() {
            LAB_HAS_LEFT
        } else {
            0
        } | if node.children[1].is_some() {
            LAB_HAS_RIGHT
        } else {
            0
        };
        record.extend_from_slice(&[flags, KEY_LEN as u8]);
        record.extend_from_slice(&node.key);
        record.extend_from_slice(&merk_record_len(children).to_le_bytes());
        record.extend_from_slice(&[1, 0]);
        for child in node.children.iter().flatten() {
            record.extend_from_slice(&(page as u32).to_le_bytes());
            record.extend_from_slice(&(*child as u16).to_le_bytes());
        }
        record.extend_from_slice(&node.value_hash);
        for (side, _) in node
            .children
            .iter()
            .enumerate()
            .filter(|(_, child)| child.is_some())
        {
            record.extend_from_slice(&node.hashes[side]);
        }
        record.extend_from_slice(&(VALUE_LEN as u16).to_le_bytes());
        record.extend_from_slice(&node.value);
        // Identity, the heights and aggregate of each link, the feature.
        record.resize(record.len() + 5 + 3 * children + 1, 0);
        image[at..at + record.len()].copy_from_slice(&record);
        at += record.len();
    }
    assert!(at <= PAGE_SIZE - 4, "the lab's records fit its page");
    image
}

#[derive(Clone, Copy)]
#[allow(dead_code)]
struct LabRecord {
    flags: u8,
    key: (usize, usize),
    record_len: u32,
    places: [Option<(u32, u16)>; 3],
    hashes: usize,
    value: (usize, usize),
}

fn u16_at(bytes: &[u8], at: usize) -> usize {
    usize::from(u16::from_le_bytes([bytes[at], bytes[at + 1]]))
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes"))
}

/// The lab's `record` for its lean record: the record in `slot` of the page
/// that begins at `start`.
#[inline]
fn lab_record(frames: &[u8], start: usize, slot: u16) -> LabRecord {
    let mut at = start + u16_at(frames, start + LAB_HEADER + 2 * usize::from(slot));
    let (flags, key_len) = (frames[at], usize::from(frames[at + 1]));
    let key = (at + 2, at + 2 + key_len);
    let record_len = u32_at(frames, key.1);
    at = key.1 + 4 + 2;
    let mut places = [None; 3];
    for (place, bit) in places.iter_mut().zip([LAB_HAS_LEFT, LAB_HAS_RIGHT, 4]) {
        if flags & bit != 0 {
            *place = Some((u32_at(frames, at), u16_at(frames, at + 4) as u16));
            at += 6;
        }
    }
    let children = usize::from(flags & LAB_HAS_LEFT != 0) + usize::from(flags & LAB_HAS_RIGHT != 0);
    at += 32 + 32 * children;
    let hashes = at - 32 - 32 * children;
    let len = u16_at(frames, at);
    LabRecord {
        flags,
        key,
        record_len,
        places,
        hashes,
        value: (at + 2, at + 2 + len),
    }
}

/// What one turn of the loop does.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Piece {
    None,
    Page,
    Open,
    Slot,
    Key,
    Charge,
    ChargeArith,
    Walk,
    WalkNode,
    WalkArith,
    Value,
    LabSlot,
    LabKey,
    LabCharge,
    LabWalk,
}

/// What the pieces read. Each piece is a function of its own that is not
/// inlined, so that no piece's code is shaped by another's; the loop and
/// the call are in `none` too.
struct Bench<'a> {
    images: &'a [Image],
    lab: &'a [u8],
    value_image: &'a Image,
}

type Key = [u8; KEY_LEN];

fn ended(found: Found) -> u64 {
    match found {
        Found::Here(slot) | Found::Nowhere(slot) => slot.index() as u64,
        Found::Elsewhere(place) => u64::from(place.page().get()),
    }
}

impl<'a> Bench<'a> {
    #[inline(always)]
    fn opened(&self, page: usize) -> SpinePage<'a> {
        SpinePage::from_opened(black_box(&self.images[page])).expect("a page")
    }

    #[inline(always)]
    fn record(&self, page: usize, slot: u16) -> SpineRecord<'a> {
        (self.opened(page))
            .record(Slot::new(usize::from(slot)).expect("a slot"))
            .expect("a record")
            .expect("in its slot")
    }

    #[inline(never)]
    fn none(&self, page: usize, slot: u16) -> (u64, u64) {
        (black_box(page as u64 + u64::from(slot)), 0)
    }

    #[inline(never)]
    fn page(&self, page: usize) -> (u64, u64) {
        (self.opened(page).slots() as u64, 0)
    }

    #[inline(never)]
    fn open(&self, page: usize) -> (u64, u64) {
        let opened = SpinePage::open(
            black_box(&self.images[page]),
            number_of(page),
            place_of(page),
        )
        .expect("a page");
        (opened.slots() as u64, 0)
    }

    #[inline(never)]
    fn slot(&self, page: usize, slot: u16) -> (u64, u64) {
        (
            self.record(page, slot).key().expect("a key").len() as u64,
            0,
        )
    }

    #[inline(never)]
    fn key(&self, page: usize, slot: u16, key: &Key) -> (u64, u64) {
        let found = self.record(page, slot).key().expect("a key");
        ((black_box(&key[..]).cmp(found) == Ordering::Less) as u64, 0)
    }

    #[inline(never)]
    fn charge(&self, page: usize, slot: u16) -> (u64, u64) {
        let record = self.record(page, slot);
        let key = record.key().expect("a key").len() as u64;
        (key + record.merk_record_len().expect("a record"), 0)
    }

    #[inline(never)]
    fn charge_arith(&self, page: usize, slot: u16) -> (u64, u64) {
        let record = self.record(page, slot);
        let key = record.key().expect("a key").len() as u64;
        let len = record.merk_record_len_by_arithmetic();
        (key + len.expect("a record"), 0)
    }

    #[inline(never)]
    fn walk(&self, page: usize, key: &Key) -> (u64, u64) {
        let found = (self.opened(page)).find(Slot::MIN, black_box(&key[..]));
        (ended(found.expect("a way")), 0)
    }

    #[inline(never)]
    fn walk_node(&self, page: usize, key: &Key) -> (u64, u64) {
        let (mut sum, mut passed) = (0, 0);
        let found = (self.opened(page)).find_with(Slot::MIN, black_box(&key[..]), |record| {
            passed += 1;
            sum += record.merk_record_len()?;
            Ok(())
        });
        (sum + ended(found.expect("a way")), passed)
    }

    #[inline(never)]
    fn walk_arith(&self, page: usize, key: &Key) -> (u64, u64) {
        let (mut sum, mut passed) = (0, 0);
        let found = (self.opened(page)).find_with(Slot::MIN, black_box(&key[..]), |record| {
            passed += 1;
            sum += record.merk_record_len_by_arithmetic()?;
            Ok(())
        });
        (sum + ended(found.expect("a way")), passed)
    }

    #[inline(never)]
    fn value(&self, slot: u16) -> (u64, u64) {
        let opened = ValuePage::from_opened(black_box(self.value_image)).expect("a page");
        let identity = Identity::new(u64::from(slot) % VALUES as u64 + 1).expect("one");
        let (position, entry) = opened.find(identity).expect("a page").expect("found");
        (position as u64 + entry.value.len() as u64, 0)
    }

    #[inline(never)]
    fn lab_slot(&self, page: usize, slot: u16) -> (u64, u64) {
        let record = lab_record(black_box(self.lab), page * PAGE_SIZE, slot);
        black_box(&record);
        ((record.key.1 - record.key.0) as u64, 0)
    }

    #[inline(never)]
    fn lab_key(&self, page: usize, slot: u16, key: &Key) -> (u64, u64) {
        let record = lab_record(black_box(self.lab), page * PAGE_SIZE, slot);
        black_box(&record);
        let found = &self.lab[record.key.0..record.key.1];
        ((black_box(&key[..]).cmp(found) == Ordering::Less) as u64, 0)
    }

    #[inline(never)]
    fn lab_charge(&self, page: usize, slot: u16) -> (u64, u64) {
        let record = lab_record(black_box(self.lab), page * PAGE_SIZE, slot);
        black_box(&record);
        (
            (record.key.1 - record.key.0) as u64 + u64::from(record.record_len),
            0,
        )
    }

    #[inline(never)]
    fn lab_walk(&self, page: usize, key: &Key) -> (u64, u64) {
        let (mut sum, mut passed) = (0, 0);
        let mut at = (page as u32, 0u16);
        loop {
            let record = lab_record(black_box(self.lab), at.0 as usize * PAGE_SIZE, at.1);
            passed += 1;
            sum += u64::from(record.record_len);
            let next = match black_box(&key[..]).cmp(&self.lab[record.key.0..record.key.1]) {
                Ordering::Equal => break,
                Ordering::Less => record.places[0],
                Ordering::Greater => record.places[1],
            };
            match next {
                Some(place) => at = place,
                None => break,
            }
        }
        (sum, passed)
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let kind = args.next().expect("KIND");
    let loops: u64 = (args.next().expect("LOOPS"))
        .parse()
        .expect("LOOPS is a number");
    let mut rng = Rng(0x12_03);
    let merks: Vec<Vec<Made>> = (0..PAGES).map(|_| merk(&mut rng)).collect();
    let shape = match std::env::var("RECORD_SHAPE").as_deref() {
        Ok("sum") => Shape::Sum,
        Ok("outside") => Shape::Outside,
        Ok("plain") | Err(_) => Shape::Plain,
        Ok(other) => panic!("unknown shape {other}"),
    };
    let images: Vec<Image> = (merks.iter().enumerate())
        .map(|(page, nodes)| spine_image(page, nodes, shape))
        .collect();
    let lab: Vec<u8> = (merks.iter().enumerate())
        .flat_map(|(page, nodes)| lab_image(page, nodes))
        .collect();
    // The value page.
    let values: Vec<([u8; KEY_LEN], [u8; LONG_VALUE_LEN])> = {
        let mut values: Vec<_> = (0..VALUES).map(|_| (rng.bytes(), rng.bytes())).collect();
        values.sort_unstable();
        values
    };
    let value_image = {
        let mut builder = ValueBuilder::own(number_of(0), None, None).expect("a page");
        for (index, (key, value)) in values.iter().enumerate() {
            builder
                .push(&ValueEntry {
                    identity: Identity::new(index as u64 + 1).expect("an identity"),
                    merk_len: MerkLen::of(
                        (2 + 2 * (35 + KEY_LEN + 1) + 1 + 64 + LONG_VALUE_LEN) as u64,
                    ),
                    key,
                    value: EntryValue::Whole(value),
                })
                .expect("eight values fit a page");
        }
        builder.finish(place_of(0)).expect("a page")
    };
    // What each turn of the loop asks for, drawn before the loop: a page, a
    // slot, and a key (half of them keys of the page).
    const DRAWN: usize = 4096;
    let drawn: Vec<(usize, u16, [u8; KEY_LEN])> = (0..DRAWN)
        .map(|_| {
            let page = (rng.next() % PAGES as u64) as usize;
            let slot = (rng.next() % RECORDS as u64) as usize;
            let key = match rng.next() % 2 {
                0 => merks[page][slot].key,
                _ => rng.bytes(),
            };
            (page, slot as u16, key)
        })
        .collect();

    // The kind is decided once: every turn of every kind pays the same for
    // choosing its piece.
    let piece = match kind.as_str() {
        "none" => Piece::None,
        "page" => Piece::Page,
        "open" => Piece::Open,
        "slot" => Piece::Slot,
        "key" => Piece::Key,
        "charge" => Piece::Charge,
        "charge-arith" => Piece::ChargeArith,
        "walk" => Piece::Walk,
        "walk-node" => Piece::WalkNode,
        "walk-arith" => Piece::WalkArith,
        "value" => Piece::Value,
        "lab-slot" => Piece::LabSlot,
        "lab-key" => Piece::LabKey,
        "lab-charge" => Piece::LabCharge,
        "lab-walk" => Piece::LabWalk,
        other => panic!("unknown kind {other}"),
    };
    let bench = Bench {
        images: &images,
        lab: &lab,
        value_image: &value_image,
    };
    let (mut sum, mut passed) = (0u64, 0u64);
    for turn in 0..loops {
        let (page, slot, key) = &drawn[(turn % DRAWN as u64) as usize];
        let (page, slot) = (*page, *slot);
        let (more, records) = match piece {
            Piece::None => bench.none(page, slot),
            Piece::Page => bench.page(page),
            Piece::Open => bench.open(page),
            Piece::Slot => bench.slot(page, slot),
            Piece::Key => bench.key(page, slot, key),
            Piece::Charge => bench.charge(page, slot),
            Piece::ChargeArith => bench.charge_arith(page, slot),
            Piece::Walk => bench.walk(page, key),
            Piece::WalkNode => bench.walk_node(page, key),
            Piece::WalkArith => bench.walk_arith(page, key),
            Piece::Value => bench.value(slot),
            Piece::LabSlot => bench.lab_slot(page, slot),
            Piece::LabKey => bench.lab_key(page, slot, key),
            Piece::LabCharge => bench.lab_charge(page, slot),
            Piece::LabWalk => bench.lab_walk(page, key),
        };
        sum += more;
        passed += records;
    }
    if piece == Piece::Walk {
        // The records a walk passes are those the walk that reads them whole
        // passes: count them apart, outside the measured loop's work.
        for turn in 0..loops.min(DRAWN as u64) {
            let (page, _, key) = &drawn[turn as usize];
            let opened = SpinePage::from_opened(&images[*page]).expect("a page");
            let mut at = Slot::MIN;
            loop {
                let node = opened.node(at).expect("a record").expect("in its slot");
                passed += 1;
                let next = match key[..].cmp(node.key) {
                    Ordering::Equal => break,
                    Ordering::Less => node.left,
                    Ordering::Greater => node.right,
                };
                match next {
                    Some(link) => at = link.child.slot(),
                    None => break,
                }
            }
        }
        println!(
            "records passed in the first {} walks: {passed}",
            loops.min(DRAWN as u64)
        );
    } else if passed > 0 {
        println!("records passed: {passed}");
    }
    println!("{kind} {loops} sum={sum}");
}
